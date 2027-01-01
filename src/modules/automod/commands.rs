//! Slash commands for the AutoMod module: `/automod …`.

use chrono::{TimeDelta, Utc};
use poise::serenity_prelude as serenity;
use serenity::{ChannelType, CreateEmbed, CreateEmbedFooter, GuildChannel, Permissions, Role};

use crate::core::duration::{format_duration, parse_duration};
use crate::core::permissions::{
    bot_member, cached_guild, guild_id_of, invoker_member, top_position,
};
use crate::core::responder;
use crate::core::scheduler;
use crate::db::automod;
use crate::db::models::{AutomodSettings, RaidSettings, VerificationSettings};
use crate::modules::automod::{service, verify};
use crate::modules::moderation::service as moderation;
use crate::{Context, Error};

/// Maximum blocked words stored per guild.
pub const MAX_BLOCKED_WORDS: usize = 500;
/// Maximum words rendered in the `/automod words list` output.
const MAX_LISTED_WORDS: usize = 100;
/// Maximum exemptions rendered per list field.
const MAX_LISTED_EXEMPTIONS: usize = 30;

/// Content filters toggled by `/automod filter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, poise::ChoiceParameter)]
pub enum FilterChoice {
    #[name = "invites"]
    Invites,
    #[name = "links"]
    Links,
    #[name = "caps"]
    Caps,
    #[name = "duplicates"]
    Duplicates,
}

impl FilterChoice {
    const fn label(self) -> &'static str {
        match self {
            FilterChoice::Invites => "Invite links",
            FilterChoice::Links => "External links",
            FilterChoice::Caps => "Excessive caps",
            FilterChoice::Duplicates => "Duplicate messages",
        }
    }
}

/// Action applied after AutoMod deletes an offending message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, poise::ChoiceParameter)]
pub enum ActionChoice {
    #[name = "delete"]
    Delete,
    #[name = "timeout"]
    Timeout,
    #[name = "warn"]
    Warn,
}

impl ActionChoice {
    pub const fn as_str(self) -> &'static str {
        match self {
            ActionChoice::Delete => "delete",
            ActionChoice::Timeout => "timeout",
            ActionChoice::Warn => "warn",
        }
    }
}

/// Configure automatic moderation, raid protection and verification
#[poise::command(
    slash_command,
    rename = "automod",
    guild_only,
    subcommand_required,
    subcommands(
        "status",
        "filter",
        "action",
        "caps",
        "duplicates",
        "mentions",
        "spam",
        "words",
        "exempt",
        "raid",
        "verify"
    )
)]
pub async fn automod_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

fn on_off(value: bool) -> &'static str {
    if value {
        "On"
    } else {
        "Off"
    }
}

fn action_label(settings: &AutomodSettings) -> String {
    match settings.action.as_str() {
        "timeout" => format!(
            "Delete + timeout for {}",
            format_duration(TimeDelta::seconds(settings.timeout_secs))
        ),
        "warn" => "Delete + warn".to_owned(),
        _ => "Delete only".to_owned(),
    }
}

fn raid_summary(raid: &RaidSettings) -> String {
    if !raid.is_enabled() {
        return "Off".to_owned();
    }
    format!(
        "On — {} joins / {}s, accounts under {}h old removed while locked, lock lasts {}m",
        raid.join_threshold, raid.window_secs, raid.min_account_age_hours, raid.lock_minutes
    )
}

fn lockdown_line(raid: &RaidSettings) -> String {
    let now = Utc::now();
    if !raid.lockdown_active(now) {
        return "Inactive".to_owned();
    }
    match raid.lockdown_until_dt() {
        Some(until) => format!(
            "**Active** — unlocks <t:{}:R> (<t:{}:f>)",
            until.timestamp(),
            until.timestamp()
        ),
        None => "**Active** (no scheduled unlock)".to_owned(),
    }
}

fn verification_line(verification: &VerificationSettings) -> String {
    if !verification.is_enabled() {
        return "Off — set up with `/automod verify setup`".to_owned();
    }
    match verification.role() {
        Some(role_id) => format!("On — grants <@&{}>", role_id.get()),
        None => "On — role missing".to_owned(),
    }
}

fn status_embed(
    settings: &AutomodSettings,
    word_count: usize,
    exempt_channels: usize,
    exempt_roles: usize,
    raid: &RaidSettings,
    verification: &VerificationSettings,
) -> CreateEmbed {
    let mentions = if settings.mention_limit > 0 {
        format!("{} per message", settings.mention_limit)
    } else {
        "Off".to_owned()
    };
    let flood = if settings.spam_on() {
        format!(
            "On — {} messages / {}s",
            settings.spam_threshold, settings.spam_window_secs
        )
    } else {
        "Off".to_owned()
    };
    let filters = format!(
        "**Invites:** {}\n**Links:** {}\n**Caps:** {} (≥{}% uppercase, 10+ letters)\n**Duplicates:** {} ({} identical in a row)\n**Mass mentions:** {}\n**Flood:** {}\n**Blocked words:** {}",
        on_off(settings.blocks_invites()),
        on_off(settings.blocks_links()),
        on_off(settings.blocks_caps()),
        settings.caps_percent,
        on_off(settings.blocks_duplicates()),
        settings.duplicate_threshold,
        mentions,
        flood,
        word_count,
    );
    CreateEmbed::new()
        .title("AutoMod & Anti-Spam")
        .color(responder::COLOR_BRAND)
        .field("Filters", filters, false)
        .field("Action", action_label(settings), true)
        .field(
            "Exemptions",
            format!("{exempt_channels} channel(s), {exempt_roles} role(s)"),
            true,
        )
        .field("Raid protection", raid_summary(raid), false)
        .field("Lockdown", lockdown_line(raid), false)
        .field("Verification", verification_line(verification), false)
        .footer(CreateEmbedFooter::new(
            "Staff with Manage Messages and exempt roles/channels bypass every filter.",
        ))
}

fn check_range(name: &str, value: Option<u16>, min: u16, max: u16) -> Result<Option<i64>, Error> {
    match value {
        None => Ok(None),
        Some(raw) if (min..=max).contains(&raw) => Ok(Some(i64::from(raw))),
        Some(_) => Err(Error::Usage(format!(
            "{name} must be between {min} and {max}."
        ))),
    }
}

fn normalize_word(raw: &str) -> Result<String, Error> {
    let normalized = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if normalized.is_empty() {
        return Err(Error::Usage("The word cannot be empty.".to_owned()));
    }
    if normalized.chars().count() > 100 {
        return Err(Error::Usage(
            "Blocked words and phrases can be at most 100 characters.".to_owned(),
        ));
    }
    Ok(normalized)
}

fn format_word(word: &str, whole_word: i64) -> String {
    let safe = word.replace('`', "'");
    if whole_word != 0 {
        format!("`{safe}` (whole word)")
    } else {
        format!("`{safe}`")
    }
}

/// Show the current AutoMod configuration and status
#[poise::command(slash_command, guild_only, required_permissions = "MANAGE_GUILD")]
pub async fn status(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let settings = automod::get_automod_settings(pool, guild_id).await?;
    let words = automod::list_blocked_words(pool, guild_id).await?;
    let channels = automod::list_exempt_channels(pool, guild_id).await?;
    let roles = automod::list_exempt_roles(pool, guild_id).await?;
    let raid = automod::get_raid_settings(pool, guild_id).await?;
    let verification = automod::get_verification(pool, guild_id).await?;
    let embed = status_embed(
        &settings,
        words.len(),
        channels.len(),
        roles.len(),
        &raid,
        &verification,
    );
    responder::reply_ephemeral(ctx, embed).await
}

/// Turn a message filter on or off
#[poise::command(slash_command, guild_only, required_permissions = "MANAGE_GUILD")]
pub async fn filter(
    ctx: Context<'_>,
    #[description = "Filter to toggle"] filter: FilterChoice,
    #[description = "Whether the filter is active"] enabled: bool,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let mut settings = automod::get_automod_settings(pool, guild_id).await?;
    let flag = i64::from(enabled);
    match filter {
        FilterChoice::Invites => settings.block_invites = flag,
        FilterChoice::Links => settings.block_links = flag,
        FilterChoice::Caps => settings.block_caps = flag,
        FilterChoice::Duplicates => settings.block_duplicates = flag,
    }
    automod::save_automod_settings(pool, &settings).await?;

    let detail = match filter {
        FilterChoice::Caps => format!(
            " (threshold {}% uppercase, minimum 10 letters)",
            settings.caps_percent
        ),
        FilterChoice::Duplicates => format!(
            " ({} identical messages in a row)",
            settings.duplicate_threshold
        ),
        _ => String::new(),
    };
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "AutoMod filter updated",
            format!("**{}:** {}{detail}", filter.label(), on_off(enabled)),
        ),
    )
    .await
}

/// Choose what happens after AutoMod deletes a message
#[poise::command(slash_command, guild_only, required_permissions = "MANAGE_GUILD")]
pub async fn action(
    ctx: Context<'_>,
    #[description = "Action applied after deletion"] action: ActionChoice,
    #[description = "Timeout duration for the timeout action, e.g. 10m (max 28d)"]
    #[max_length = 32]
    timeout: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    if timeout.is_some() && action != ActionChoice::Timeout {
        return Err(Error::Usage(
            "The timeout duration only applies to the timeout action.".to_owned(),
        ));
    }
    let timeout_secs = match timeout.as_deref() {
        Some(raw) => {
            let duration = parse_duration(raw).map_err(|error| {
                Error::Usage(format!(
                    "Invalid timeout duration: {error}. Try `10m`, `1h` or `1d`."
                ))
            })?;
            let secs = duration.num_seconds();
            if secs <= 0 || secs > moderation::MAX_TIMEOUT_SECS {
                return Err(Error::Usage(
                    "Timeouts must be longer than zero and at most 28 days.".to_owned(),
                ));
            }
            Some(secs)
        }
        None => None,
    };
    if action == ActionChoice::Timeout {
        crate::core::permissions::require_bot_permission(
            ctx,
            Permissions::MODERATE_MEMBERS,
            "Moderate Members",
        )?;
    }

    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let mut settings = automod::get_automod_settings(pool, guild_id).await?;
    settings.action = action.as_str().to_owned();
    if let Some(secs) = timeout_secs {
        settings.timeout_secs = secs;
    }
    automod::save_automod_settings(pool, &settings).await?;

    let mut detail = format!(
        "Offending messages are deleted, then: **{}**.",
        action_label(&settings)
    );
    if action == ActionChoice::Warn {
        detail.push_str(" Warning escalation rules still apply.");
    }
    responder::reply_ephemeral(ctx, responder::ok_embed("AutoMod action updated", detail)).await
}

/// Set the uppercase ratio that triggers the caps filter
#[poise::command(slash_command, guild_only, required_permissions = "MANAGE_GUILD")]
pub async fn caps(
    ctx: Context<'_>,
    #[description = "Uppercase percentage between 50 and 100"]
    #[min = 50]
    #[max = 100]
    percent: u8,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let mut settings = automod::get_automod_settings(pool, guild_id).await?;
    settings.caps_percent = i64::from(percent);
    automod::save_automod_settings(pool, &settings).await?;
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Caps threshold updated",
            format!(
                "Messages with at least 10 letters and **{percent}%** or more uppercase letters are filtered while the caps filter is on."
            ),
        ),
    )
    .await
}

/// Set how many identical messages in a row trigger the duplicate filter
#[poise::command(slash_command, guild_only, required_permissions = "MANAGE_GUILD")]
pub async fn duplicates(
    ctx: Context<'_>,
    #[description = "Identical messages in a row between 2 and 10"]
    #[min = 2]
    #[max = 10]
    messages: u8,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let mut settings = automod::get_automod_settings(pool, guild_id).await?;
    settings.duplicate_threshold = i64::from(messages);
    automod::save_automod_settings(pool, &settings).await?;
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Duplicate threshold updated",
            format!("**{messages}** identical messages in a row now trigger the duplicate filter."),
        ),
    )
    .await
}

/// Set the per-message mention limit (0 turns mass-mention filtering off)
#[poise::command(slash_command, guild_only, required_permissions = "MANAGE_GUILD")]
pub async fn mentions(
    ctx: Context<'_>,
    #[description = "Maximum mentions per message between 0 and 50 (0 = off)"]
    #[min = 0]
    #[max = 50]
    limit: u8,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let mut settings = automod::get_automod_settings(pool, guild_id).await?;
    settings.mention_limit = i64::from(limit);
    automod::save_automod_settings(pool, &settings).await?;
    let body = if limit == 0 {
        "Mass-mention filtering is **off**.".to_owned()
    } else {
        format!("Messages with more than **{limit}** mentions (users, roles, @everyone, @here) are filtered.")
    };
    responder::reply_ephemeral(ctx, responder::ok_embed("Mention limit updated", body)).await
}

/// Configure flood protection
#[poise::command(slash_command, guild_only, required_permissions = "MANAGE_GUILD")]
pub async fn spam(
    ctx: Context<'_>,
    #[description = "Whether flood protection is active"] enabled: bool,
    #[description = "Messages allowed per window between 2 and 30"] threshold: Option<u8>,
    #[description = "Window length in seconds between 2 and 60"] window_secs: Option<u16>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    if let Some(value) = threshold {
        if !(2..=30).contains(&value) {
            return Err(Error::Usage(
                "threshold must be between 2 and 30.".to_owned(),
            ));
        }
    }
    if let Some(value) = window_secs {
        if !(2..=60).contains(&value) {
            return Err(Error::Usage(
                "window_secs must be between 2 and 60.".to_owned(),
            ));
        }
    }

    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let mut settings = automod::get_automod_settings(pool, guild_id).await?;
    settings.spam_enabled = i64::from(enabled);
    if let Some(value) = threshold {
        settings.spam_threshold = i64::from(value);
    }
    if let Some(value) = window_secs {
        settings.spam_window_secs = i64::from(value);
    }
    automod::save_automod_settings(pool, &settings).await?;

    let body = if enabled {
        format!(
            "Flood protection is **on**: more than {} messages in {}s triggers the filter.",
            settings.spam_threshold - 1,
            settings.spam_window_secs
        )
    } else {
        "Flood protection is **off**.".to_owned()
    };
    responder::reply_ephemeral(ctx, responder::ok_embed("Flood protection updated", body)).await
}

/// Manage the blocked words list
#[poise::command(
    slash_command,
    guild_only,
    subcommand_required,
    subcommands("words_list", "words_add", "words_remove", "words_clear")
)]
pub async fn words(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// List blocked words
#[poise::command(
    slash_command,
    guild_only,
    rename = "list",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn words_list(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let words = automod::list_blocked_words(&ctx.data().pool, guild_id).await?;
    if words.is_empty() {
        return responder::reply_ephemeral(
            ctx,
            responder::info_embed(
                "Blocked words",
                "No blocked words configured. Add one with `/automod words add`.",
            ),
        )
        .await;
    }

    let shown: Vec<String> = words
        .iter()
        .take(MAX_LISTED_WORDS)
        .map(|word| format_word(&word.word, word.whole_word))
        .collect();
    let mut body = shown.join("\n");
    if words.len() > MAX_LISTED_WORDS {
        body.push_str(&format!("\n…and {} more.", words.len() - MAX_LISTED_WORDS));
    }
    responder::reply_ephemeral(
        ctx,
        responder::embed(
            format!("Blocked words ({})", words.len()),
            body,
            responder::COLOR_BRAND,
        ),
    )
    .await
}

/// Add or update a blocked word or phrase
#[poise::command(
    slash_command,
    guild_only,
    rename = "add",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn words_add(
    ctx: Context<'_>,
    #[description = "Word or phrase to block (case-insensitive)"]
    #[max_length = 100]
    word: String,
    #[description = "Only match as a whole word (default: off)"] whole_word: Option<bool>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let normalized = normalize_word(&word)?;
    let whole_word = whole_word.unwrap_or(false);

    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let existing = automod::get_blocked_word(pool, guild_id, &normalized).await?;
    if existing.is_none() {
        let count = automod::list_blocked_words(pool, guild_id).await?.len();
        if count >= MAX_BLOCKED_WORDS {
            return Err(Error::Usage(format!(
                "The blocked words list is full ({MAX_BLOCKED_WORDS} entries). Remove one first."
            )));
        }
    }
    automod::add_blocked_word(pool, guild_id, &normalized, whole_word).await?;

    let verb = if existing.is_some() {
        "Updated"
    } else {
        "Added"
    };
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            format!("Blocked word {verb}"),
            format!(
                "{} — whole word matching: **{}**.",
                format_word(&normalized, i64::from(whole_word)),
                on_off(whole_word)
            ),
        ),
    )
    .await
}

/// Remove a blocked word or phrase
#[poise::command(
    slash_command,
    guild_only,
    rename = "remove",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn words_remove(
    ctx: Context<'_>,
    #[description = "Word or phrase to remove"]
    #[max_length = 100]
    word: String,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let normalized = normalize_word(&word)?;
    ctx.defer_ephemeral().await?;
    let removed = automod::remove_blocked_word(&ctx.data().pool, guild_id, &normalized).await?;
    if !removed {
        return Err(Error::NotFound(format!(
            "`{normalized}` is not on the blocked words list."
        )));
    }
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Blocked word removed",
            format!("`{normalized}` is no longer filtered."),
        ),
    )
    .await
}

/// Remove every blocked word
#[poise::command(
    slash_command,
    guild_only,
    rename = "clear",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn words_clear(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let removed = automod::clear_blocked_words(&ctx.data().pool, guild_id).await?;
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Blocked words cleared",
            format!("Removed **{removed}** blocked word(s)."),
        ),
    )
    .await
}

/// Manage channels and roles that bypass AutoMod
#[poise::command(
    slash_command,
    guild_only,
    subcommand_required,
    subcommands(
        "exempt_add_channel",
        "exempt_remove_channel",
        "exempt_add_role",
        "exempt_remove_role",
        "exempt_list"
    )
)]
pub async fn exempt(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Exempt a channel from AutoMod
#[poise::command(
    slash_command,
    guild_only,
    rename = "add_channel",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn exempt_add_channel(
    ctx: Context<'_>,
    #[description = "Channel to exempt"] channel: GuildChannel,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let added = automod::add_exempt_channel(&ctx.data().pool, guild_id, channel.id).await?;
    let body = if added {
        format!("<#{}> is now exempt from AutoMod.", channel.id)
    } else {
        format!("<#{}> was already exempt.", channel.id)
    };
    responder::reply_ephemeral(ctx, responder::ok_embed("Channel exemption", body)).await
}

/// Remove a channel exemption
#[poise::command(
    slash_command,
    guild_only,
    rename = "remove_channel",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn exempt_remove_channel(
    ctx: Context<'_>,
    #[description = "Exempt channel to restore"] channel: GuildChannel,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let removed = automod::remove_exempt_channel(&ctx.data().pool, guild_id, channel.id).await?;
    if !removed {
        return Err(Error::NotFound(format!(
            "<#{}> is not an exempt channel.",
            channel.id
        )));
    }
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Channel exemption removed",
            format!("<#{}> is filtered again.", channel.id),
        ),
    )
    .await
}

/// Exempt a role from AutoMod
#[poise::command(
    slash_command,
    guild_only,
    rename = "add_role",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn exempt_add_role(
    ctx: Context<'_>,
    #[description = "Role whose members bypass AutoMod"] role: Role,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let added = automod::add_exempt_role(&ctx.data().pool, guild_id, role.id).await?;
    let body = if added {
        format!("Members with <@&{}> now bypass AutoMod.", role.id)
    } else {
        format!("<@&{}> was already exempt.", role.id)
    };
    responder::reply_ephemeral(ctx, responder::ok_embed("Role exemption", body)).await
}

/// Remove a role exemption
#[poise::command(
    slash_command,
    guild_only,
    rename = "remove_role",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn exempt_remove_role(
    ctx: Context<'_>,
    #[description = "Exempt role to restore"] role: Role,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let removed = automod::remove_exempt_role(&ctx.data().pool, guild_id, role.id).await?;
    if !removed {
        return Err(Error::NotFound(format!(
            "<@&{}> is not an exempt role.",
            role.id
        )));
    }
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Role exemption removed",
            format!("Members with <@&{}> are filtered again.", role.id),
        ),
    )
    .await
}

/// List AutoMod exemptions
#[poise::command(
    slash_command,
    guild_only,
    rename = "list",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn exempt_list(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let channels = automod::list_exempt_channels(pool, guild_id).await?;
    let roles = automod::list_exempt_roles(pool, guild_id).await?;

    let channel_text = if channels.is_empty() {
        "None".to_owned()
    } else {
        let mut lines: Vec<String> = channels
            .iter()
            .take(MAX_LISTED_EXEMPTIONS)
            .map(|channel| format!("<#{}>", channel.get()))
            .collect();
        if channels.len() > MAX_LISTED_EXEMPTIONS {
            lines.push(format!(
                "…and {} more.",
                channels.len() - MAX_LISTED_EXEMPTIONS
            ));
        }
        lines.join("\n")
    };
    let role_text = if roles.is_empty() {
        "None".to_owned()
    } else {
        let mut lines: Vec<String> = roles
            .iter()
            .take(MAX_LISTED_EXEMPTIONS)
            .map(|role| format!("<@&{}>", role.get()))
            .collect();
        if roles.len() > MAX_LISTED_EXEMPTIONS {
            lines.push(format!(
                "…and {} more.",
                roles.len() - MAX_LISTED_EXEMPTIONS
            ));
        }
        lines.join("\n")
    };

    let embed = responder::embed(
        "AutoMod exemptions",
        "Exempt channels and roles bypass every content filter.",
        responder::COLOR_BRAND,
    )
    .field(format!("Channels ({})", channels.len()), channel_text, true)
    .field(format!("Roles ({})", roles.len()), role_text, true);
    responder::reply_ephemeral(ctx, embed).await
}

/// Raid protection: join-rate lockdowns and new-account removal
#[poise::command(
    slash_command,
    guild_only,
    subcommand_required,
    subcommands("raid_status", "raid_config", "raid_start", "raid_end")
)]
pub async fn raid(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Show raid protection settings and lockdown state
#[poise::command(
    slash_command,
    guild_only,
    rename = "status",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn raid_status(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let raid = automod::get_raid_settings(&ctx.data().pool, guild_id).await?;
    let embed = responder::embed(
        "Raid protection",
        raid_summary(&raid),
        responder::COLOR_BRAND,
    )
    .field("Enabled", on_off(raid.is_enabled()), true)
    .field(
        "Join threshold",
        format!("{} joins", raid.join_threshold),
        true,
    )
    .field("Window", format!("{}s", raid.window_secs), true)
    .field(
        "Minimum account age",
        format!("{}h", raid.min_account_age_hours),
        true,
    )
    .field("Lockdown length", format!("{}m", raid.lock_minutes), true)
    .field("Lockdown", lockdown_line(&raid), false);
    responder::reply_ephemeral(ctx, embed).await
}

/// Update raid protection settings
#[poise::command(
    slash_command,
    guild_only,
    rename = "config",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn raid_config(
    ctx: Context<'_>,
    #[description = "Whether raid protection is active"] enabled: bool,
    #[description = "Joins within the window that trigger lockdown (3-200)"] threshold: Option<u16>,
    #[description = "Counting window in seconds (10-600)"] window_secs: Option<u16>,
    #[description = "Minimum account age in hours while locked (0-8760, 0 = never remove)"]
    min_age_hours: Option<u16>,
    #[description = "How long a triggered lockdown lasts in minutes (1-1440)"] lock_minutes: Option<
        u16,
    >,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let threshold = check_range("threshold", threshold, 3, 200)?;
    let window_secs = check_range("window_secs", window_secs, 10, 600)?;
    let min_age_hours = check_range("min_age_hours", min_age_hours, 0, 8760)?;
    let lock_minutes = check_range("lock_minutes", lock_minutes, 1, 1440)?;

    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let mut raid = automod::get_raid_settings(pool, guild_id).await?;
    let was_enabled = raid.is_enabled();
    raid.enabled = i64::from(enabled);
    if let Some(value) = threshold {
        raid.join_threshold = value;
    }
    if let Some(value) = window_secs {
        raid.window_secs = value;
    }
    if let Some(value) = min_age_hours {
        raid.min_account_age_hours = value;
    }
    if let Some(value) = lock_minutes {
        raid.lock_minutes = value;
    }
    automod::save_raid_settings(pool, &raid).await?;

    let mut notes = Vec::new();
    if enabled && !was_enabled {
        automod::clear_joins(pool, guild_id).await?;
        notes.push("Join history was reset for the fresh start.");
    }
    if !enabled {
        automod::set_lockdown(pool, guild_id, false, None).await?;
        scheduler::cancel_pending_for_guild(pool, guild_id, service::RAID_TASK).await?;
        automod::clear_joins(pool, guild_id).await?;
        notes.push("Any active lockdown was lifted and join history cleared.");
    }

    let mut body = raid_summary(&raid);
    if !notes.is_empty() {
        body.push('\n');
        body.push_str(&notes.join("\n"));
    }
    if enabled {
        body.push_str(
            "\nThe bot needs **Kick Members** above the roles of joining accounts to remove new accounts during a lockdown.",
        );
    }
    responder::reply_ephemeral(ctx, responder::ok_embed("Raid protection updated", body)).await
}

/// Manually start (or extend) a raid lockdown
#[poise::command(
    slash_command,
    guild_only,
    rename = "start",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn raid_start(
    ctx: Context<'_>,
    #[description = "Lockdown length in minutes (defaults to the configured length)"]
    minutes: Option<u16>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let override_minutes = check_range("minutes", minutes, 1, 1440)?;
    let actor = invoker_member(ctx).await?.user.name;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let raid = automod::get_raid_settings(pool, guild_id).await?;
    let lock_minutes = override_minutes.unwrap_or(raid.lock_minutes);
    let trigger = format!("Manual lockdown by {actor}");
    let until =
        service::activate_lockdown(ctx.http(), pool, guild_id, lock_minutes, &trigger).await?;
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Raid lockdown enabled",
            format!(
                "New accounts under **{}h** old are removed until <t:{}:R> (<t:{}:f>).",
                raid.min_account_age_hours,
                until.timestamp(),
                until.timestamp()
            ),
        ),
    )
    .await
}

/// Lift an active raid lockdown
#[poise::command(
    slash_command,
    guild_only,
    rename = "end",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn raid_end(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let actor = invoker_member(ctx).await?.user.name;
    ctx.defer_ephemeral().await?;
    let trigger = format!("Manual unlock by {actor}");
    let was_active =
        service::deactivate_lockdown(ctx.http(), &ctx.data().pool, guild_id, &trigger).await?;
    let embed = if was_active {
        responder::ok_embed(
            "Raid lockdown lifted",
            "New accounts are no longer removed automatically.",
        )
    } else {
        responder::info_embed("No lockdown active", "Raid lockdown is already off.")
    };
    responder::reply_ephemeral(ctx, embed).await
}

/// Button verification panel
#[poise::command(
    slash_command,
    guild_only,
    subcommand_required,
    subcommands("verify_setup", "verify_disable", "verify_status")
)]
pub async fn verify(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Post the Verify button panel and choose the role it grants
#[poise::command(
    slash_command,
    guild_only,
    rename = "setup",
    required_permissions = "MANAGE_GUILD",
    required_bot_permissions = "MANAGE_ROLES"
)]
pub async fn verify_setup(
    ctx: Context<'_>,
    #[description = "Role granted when a member clicks Verify"] role: Role,
    #[description = "Channel for the panel (defaults to this channel)"] channel: Option<
        GuildChannel,
    >,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    if role.id.get() == guild_id.get() {
        return Err(Error::Usage(
            "The @everyone role cannot be used for verification.".to_owned(),
        ));
    }
    let target = match channel {
        Some(channel) => {
            if !matches!(
                channel.kind,
                ChannelType::Text | ChannelType::News | ChannelType::Voice
            ) {
                return Err(Error::Usage(
                    "The verification panel needs a text, announcement or voice-channel text chat."
                        .to_owned(),
                ));
            }
            channel.id
        }
        None => ctx.channel_id(),
    };

    {
        let guild = cached_guild(ctx)?;
        let bot = bot_member(ctx)?;
        if top_position(&guild, &bot) <= role.position {
            return Err(Error::Denied(
                "The verification role must be below my highest role.".to_owned(),
            ));
        }
    }

    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let previous = automod::get_verification(pool, guild_id).await?;
    let new_panel = verify::post_panel(ctx.http(), pool, guild_id, target, role.id).await?;

    if let (Some(old_channel), Some(old_message), Some(new_message)) =
        (previous.channel(), previous.message(), new_panel.message())
    {
        if old_message != new_message {
            if let Err(error) = ctx
                .http()
                .delete_message(old_channel, old_message, None)
                .await
            {
                tracing::warn!(%error, "verify: could not delete the previous verification panel");
            }
        }
    }

    let message_id = new_panel.message().map(|id| id.get()).unwrap_or(0);
    let link = format!(
        "https://discord.com/channels/{}/{}/{}",
        guild_id.get(),
        target.get(),
        message_id
    );
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Verification panel posted",
            format!(
                "Members who click **Verify** in <#{}> receive <@&{}>.\n[Open the panel]({link})",
                target.get(),
                role.id.get()
            ),
        ),
    )
    .await
}

/// Remove the verification panel
#[poise::command(
    slash_command,
    guild_only,
    rename = "disable",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn verify_disable(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let was_configured = verify::disable_panel(ctx.http(), &ctx.data().pool, guild_id).await?;
    let embed = if was_configured {
        responder::ok_embed(
            "Verification disabled",
            "The panel was removed and the granted role is no longer configured.",
        )
    } else {
        responder::info_embed("Verification already off", "No panel was configured.")
    };
    responder::reply_ephemeral(ctx, embed).await
}

/// Show the verification configuration
#[poise::command(
    slash_command,
    guild_only,
    rename = "status",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn verify_status(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let config = automod::get_verification(&ctx.data().pool, guild_id).await?;
    let embed = if !config.is_enabled() {
        responder::info_embed(
            "Verification",
            "Not configured. Run `/automod verify setup` to post the Verify panel.",
        )
    } else {
        let role = config
            .role()
            .map(|id| format!("<@&{}>", id.get()))
            .unwrap_or_else(|| "Missing".to_owned());
        let mut embed = responder::embed(
            "Verification",
            "Clicking **Verify** assigns the configured role after a successful attempt.",
            responder::COLOR_BRAND,
        )
        .field("Role", role, true);
        if let (Some(channel), Some(message)) = (config.channel(), config.message()) {
            embed = embed.field(
                "Panel",
                format!(
                    "<#{}> · [jump](https://discord.com/channels/{}/{}/{})",
                    channel.get(),
                    guild_id.get(),
                    channel.get(),
                    message.get()
                ),
                true,
            );
        }
        embed
    };
    responder::reply_ephemeral(ctx, embed).await
}
