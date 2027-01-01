//! Slash commands for the moderation module: `/mod …` and `/case …`.

use chrono::TimeDelta;
use poise::serenity_prelude as serenity;
use serenity::{ChannelType, CreateEmbedFooter, Member, Permissions, User};

use crate::core::duration::parse_duration;
use crate::core::permissions::{
    cached_guild, ensure_target_hierarchy, guild_id_of, invoker_member, require_bot_permission,
};
use crate::core::responder;
use crate::db::cases::{self, NewCase};
use crate::db::models::EscalationRule;
use crate::modules::moderation::logging::{self, created_unix};
use crate::modules::moderation::service::{
    self, Actor, CaseAction, EscalationAction, MAX_DELETE_DAYS, MAX_REASON_CHARS, MAX_TEMPBAN_SECS,
};
use crate::{Context, Error};

/// Moderate members: ban, kick, timeout, warn, purge and escalation rules
#[poise::command(
    slash_command,
    rename = "mod",
    guild_only,
    subcommand_required,
    subcommands(
        "ban",
        "tempban",
        "unban",
        "kick",
        "timeout",
        "untimeout",
        "warn",
        "warns",
        "clearwarns",
        "purge",
        "escalation"
    )
)]
pub async fn mod_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Inspect moderation cases
#[poise::command(
    slash_command,
    rename = "case",
    guild_only,
    subcommand_required,
    subcommands("view", "list", "reason")
)]
pub async fn case_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

fn parse_lifetime(raw: &str) -> Result<TimeDelta, Error> {
    parse_duration(raw).map_err(|error| {
        Error::Usage(format!(
            "Invalid duration: {error}. Try `30m`, `12h`, `3d` or `1w`."
        ))
    })
}

async fn actor_of(ctx: Context<'_>) -> Result<Actor, Error> {
    let member = invoker_member(ctx).await?;
    Ok(Actor::from_user(&member.user))
}

fn mod_env<'a>(
    ctx: Context<'a>,
    guild_id: serenity::GuildId,
    actor: &'a Actor,
) -> service::ModEnv<'a> {
    service::ModEnv {
        http: ctx.http(),
        pool: &ctx.data().pool,
        guild_id,
        actor,
    }
}

async fn ensure_member_hierarchy_if_present(
    ctx: Context<'_>,
    user_id: serenity::UserId,
) -> Result<(), Error> {
    let mut member = {
        let guild = cached_guild(ctx)?;
        guild.members.get(&user_id).cloned()
    };
    if member.is_none() {
        // Members can be missing from cache; ask Discord before skipping the hierarchy check.
        let guild_id = guild_id_of(ctx)?;
        member = ctx.http().get_member(guild_id, user_id).await.ok();
    }
    if let Some(member) = member {
        ensure_target_hierarchy(ctx, &member).await?;
    }
    Ok(())
}

/// Ban a user from the server
#[poise::command(
    slash_command,
    guild_only,
    required_permissions = "BAN_MEMBERS",
    required_bot_permissions = "BAN_MEMBERS"
)]
pub async fn ban(
    ctx: Context<'_>,
    #[description = "User to ban"] user: User,
    #[description = "Delete this many days of their recent messages (0-7)"]
    #[min = 0]
    #[max = 7]
    delete_days: Option<u8>,
    #[description = "Reason for the ban"]
    #[max_length = 500]
    reason: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ensure_member_hierarchy_if_present(ctx, user.id).await?;
    let delete_days = delete_days.unwrap_or(0);
    if delete_days > MAX_DELETE_DAYS {
        return Err(Error::Usage(format!(
            "delete_days must be between 0 and {MAX_DELETE_DAYS}."
        )));
    }
    let reason = service::clean_reason(reason.as_deref(), "No reason provided");
    let actor = actor_of(ctx).await?;
    ctx.defer_ephemeral().await?;

    let case = service::ban(
        mod_env(ctx, guild_id, &actor),
        user.id,
        &user.name,
        &reason,
        delete_days,
    )
    .await?;
    responder::reply_ephemeral(ctx, logging::case_embed(&case)).await
}

/// Temporarily ban a user; the ban is lifted automatically when the duration ends
#[poise::command(
    slash_command,
    guild_only,
    required_permissions = "BAN_MEMBERS",
    required_bot_permissions = "BAN_MEMBERS"
)]
pub async fn tempban(
    ctx: Context<'_>,
    #[description = "User to ban"] user: User,
    #[description = "How long until the ban is lifted, e.g. 2h, 3d, 1w"]
    #[max_length = 32]
    duration: String,
    #[description = "Delete this many days of their recent messages (0-7)"]
    #[min = 0]
    #[max = 7]
    delete_days: Option<u8>,
    #[description = "Reason for the ban"]
    #[max_length = 500]
    reason: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ensure_member_hierarchy_if_present(ctx, user.id).await?;
    let duration = parse_lifetime(&duration)?;
    if duration.num_seconds() > MAX_TEMPBAN_SECS {
        return Err(Error::Usage(
            "Temporary bans can last at most 5 years.".to_owned(),
        ));
    }
    let delete_days = delete_days.unwrap_or(0);
    if delete_days > MAX_DELETE_DAYS {
        return Err(Error::Usage(format!(
            "delete_days must be between 0 and {MAX_DELETE_DAYS}."
        )));
    }
    let reason = service::clean_reason(reason.as_deref(), "No reason provided");
    let actor = actor_of(ctx).await?;
    ctx.defer_ephemeral().await?;

    let case = service::tempban(
        mod_env(ctx, guild_id, &actor),
        user.id,
        &user.name,
        &reason,
        duration,
        delete_days,
    )
    .await?;
    responder::reply_ephemeral(ctx, logging::case_embed(&case)).await
}

/// Unban a user and close any open temporary ban cases
#[poise::command(
    slash_command,
    guild_only,
    required_permissions = "BAN_MEMBERS",
    required_bot_permissions = "BAN_MEMBERS"
)]
pub async fn unban(
    ctx: Context<'_>,
    #[description = "User to unban"] user: User,
    #[description = "Reason for the unban"]
    #[max_length = 500]
    reason: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let reason = service::clean_reason(reason.as_deref(), "No reason provided");
    let actor = actor_of(ctx).await?;
    ctx.defer_ephemeral().await?;

    let case = service::unban(mod_env(ctx, guild_id, &actor), user.id, &user.name, &reason).await?;
    responder::reply_ephemeral(ctx, logging::case_embed(&case)).await
}

/// Kick a member from the server
#[poise::command(
    slash_command,
    guild_only,
    required_permissions = "KICK_MEMBERS",
    required_bot_permissions = "KICK_MEMBERS"
)]
pub async fn kick(
    ctx: Context<'_>,
    #[description = "Member to kick"] member: Member,
    #[description = "Reason for the kick"]
    #[max_length = 500]
    reason: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ensure_target_hierarchy(ctx, &member).await?;
    let reason = service::clean_reason(reason.as_deref(), "No reason provided");
    let actor = actor_of(ctx).await?;
    ctx.defer_ephemeral().await?;

    let case = service::kick(
        mod_env(ctx, guild_id, &actor),
        member.user.id,
        &member.user.name,
        &reason,
    )
    .await?;
    responder::reply_ephemeral(ctx, logging::case_embed(&case)).await
}

/// Time a member out for a duration (up to 28 days)
#[poise::command(
    slash_command,
    guild_only,
    required_permissions = "MODERATE_MEMBERS",
    required_bot_permissions = "MODERATE_MEMBERS"
)]
pub async fn timeout(
    ctx: Context<'_>,
    #[description = "Member to time out"] member: Member,
    #[description = "How long the timeout lasts, e.g. 10m, 1h, 7d"]
    #[max_length = 32]
    duration: String,
    #[description = "Reason for the timeout"]
    #[max_length = 500]
    reason: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ensure_target_hierarchy(ctx, &member).await?;
    let duration = parse_lifetime(&duration)?;
    let reason = service::clean_reason(reason.as_deref(), "No reason provided");
    let actor = actor_of(ctx).await?;
    ctx.defer_ephemeral().await?;

    let case = service::timeout(
        mod_env(ctx, guild_id, &actor),
        member.user.id,
        &member.user.name,
        &reason,
        duration,
    )
    .await?;
    responder::reply_ephemeral(ctx, logging::case_embed(&case)).await
}

/// Remove an active timeout from a member
#[poise::command(
    slash_command,
    guild_only,
    required_permissions = "MODERATE_MEMBERS",
    required_bot_permissions = "MODERATE_MEMBERS"
)]
pub async fn untimeout(
    ctx: Context<'_>,
    #[description = "Member whose timeout should be removed"] member: Member,
    #[description = "Reason for removing the timeout"]
    #[max_length = 500]
    reason: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ensure_target_hierarchy(ctx, &member).await?;
    let reason = service::clean_reason(reason.as_deref(), "No reason provided");
    let actor = actor_of(ctx).await?;
    ctx.defer_ephemeral().await?;

    let case = service::untimeout(
        mod_env(ctx, guild_id, &actor),
        member.user.id,
        &member.user.name,
        &reason,
    )
    .await?;
    responder::reply_ephemeral(ctx, logging::case_embed(&case)).await
}

/// Warn a member; may trigger an escalation rule
#[poise::command(
    slash_command,
    guild_only,
    required_permissions = "MODERATE_MEMBERS",
    required_bot_permissions = "MODERATE_MEMBERS"
)]
pub async fn warn(
    ctx: Context<'_>,
    #[description = "Member to warn"] member: Member,
    #[description = "Reason for the warning"]
    #[max_length = 500]
    reason: String,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let reason = service::require_reason(&reason)?;
    ensure_target_hierarchy(ctx, &member).await?;
    let actor = actor_of(ctx).await?;
    let escalation_actor = Actor::escalation(ctx.cache().current_user().id);
    ctx.defer_ephemeral().await?;

    let outcome = service::warn(
        mod_env(ctx, guild_id, &actor),
        &escalation_actor,
        member.user.id,
        &member.user.name,
        &reason,
    )
    .await?;

    let mut body = format!(
        "<@{}> (`{}`) received warning **#{}**.\n**Active warnings:** {}\n**Reason:** {}",
        member.user.id, member.user.name, outcome.case.id, outcome.warn_count, reason
    );
    if outcome.escalation.is_some() {
        body.push_str(&format!(
            "\nThe escalation threshold was reached, so warnings were reset ({} remaining).",
            outcome.remaining_warns
        ));
    }
    let mut embed = responder::warn_embed("Warning issued", body);

    if let Some(escalation) = &outcome.escalation {
        match (&escalation.case, &escalation.error) {
            (Some(case), _) => {
                embed = embed.field(
                    "Escalation applied",
                    format!(
                        "Rule at {} warning(s): **{}**\nCase #{}",
                        escalation.rule.warn_count,
                        service::escalation_rule_label(&escalation.rule),
                        case.id
                    ),
                    false,
                );
            }
            (None, Some(error)) => {
                embed = embed.field(
                    "Escalation failed",
                    format!(
                        "Rule at {} warning(s) could not run: {error}",
                        escalation.rule.warn_count
                    ),
                    false,
                );
            }
            (None, None) => {}
        }
    } else if let Some(next) = &outcome.next_rule {
        embed = embed.field(
            "Next escalation",
            format!(
                "At **{}** warning(s): {}",
                next.warn_count,
                service::escalation_rule_label(next)
            ),
            false,
        );
    }

    responder::reply_ephemeral(ctx, embed).await
}

/// Show a member's active warnings and the server escalation rules
#[poise::command(slash_command, guild_only, required_permissions = "MODERATE_MEMBERS")]
pub async fn warns(
    ctx: Context<'_>,
    #[description = "Member to inspect"] member: Member,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let total = cases::count_active_warns(pool, guild_id, member.user.id.get()).await?;
    let warns = cases::list_active_warns(pool, guild_id, member.user.id.get(), 20).await?;
    let rules = cases::list_escalation_rules(pool, guild_id).await?;

    let mut description = format!("**{total}** active warning(s).");
    if total > warns.len() as i64 {
        description.push_str(&format!(" Showing the oldest {}.", warns.len()));
    }
    let mut embed =
        responder::info_embed(format!("Warnings for {}", member.user.name), description);
    if warns.is_empty() {
        embed = embed.description("No active warnings.");
    } else {
        for case in &warns {
            embed = embed.field(
                format!("Warning #{}", case.id),
                format!(
                    "**Reason:** {}\n**By:** <@{}> · <t:{}:R>",
                    case.reason,
                    case.moderator_id,
                    created_unix(case)
                ),
                false,
            );
        }
    }
    embed = embed.field("Escalation rules", rules_summary(&rules), false);
    responder::reply_ephemeral(ctx, embed).await
}

/// Clear all active warnings for a member
#[poise::command(
    slash_command,
    guild_only,
    required_permissions = "MODERATE_MEMBERS",
    required_bot_permissions = "MODERATE_MEMBERS"
)]
pub async fn clearwarns(
    ctx: Context<'_>,
    #[description = "Member whose warnings should be cleared"] member: Member,
    #[description = "Reason for clearing the warnings"]
    #[max_length = 500]
    reason: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ensure_target_hierarchy(ctx, &member).await?;
    let reason = service::clean_reason(reason.as_deref(), "No reason provided");
    let actor = actor_of(ctx).await?;
    ctx.defer_ephemeral().await?;

    match service::clear_warns(
        mod_env(ctx, guild_id, &actor),
        member.user.id,
        &member.user.name,
        &reason,
    )
    .await?
    {
        Some(case) => responder::reply_ephemeral(ctx, logging::case_embed(&case)).await,
        None => {
            responder::reply_ephemeral(
                ctx,
                responder::info_embed(
                    "No warnings",
                    format!("<@{}> has no active warnings to clear.", member.user.id),
                ),
            )
            .await
        }
    }
}

/// Delete recent messages in this channel (pinned messages are kept)
#[poise::command(
    slash_command,
    guild_only,
    required_permissions = "MANAGE_MESSAGES",
    required_bot_permissions = "MANAGE_MESSAGES"
)]
pub async fn purge(
    ctx: Context<'_>,
    #[description = "How many recent messages to scan (1-100)"]
    #[min = 1]
    #[max = 100]
    count: u8,
    #[description = "Only delete messages from this user"] user: Option<User>,
    #[description = "Only delete messages containing this text"]
    #[max_length = 100]
    contains: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let channel_id = ctx.channel_id();
    let (channel_name, channel_kind) = {
        let guild = cached_guild(ctx)?;
        let Some(channel) = guild.channels.get(&channel_id) else {
            return Err(Error::Usage(
                "This channel is not cached yet; try again in a moment.".to_owned(),
            ));
        };
        (channel.name.clone(), channel.kind)
    };
    if !matches!(channel_kind, ChannelType::Text | ChannelType::News) {
        return Err(Error::Usage(
            "Purge only works in regular text channels.".to_owned(),
        ));
    }

    let actor = actor_of(ctx).await?;
    let audit_reason = format!("Purge by {}", actor.tag);
    ctx.defer_ephemeral().await?;

    let result = service::purge_messages(
        ctx.http(),
        channel_id,
        count,
        user.as_ref().map(|user| user.id),
        contains.as_deref(),
        &audit_reason,
    )
    .await?;

    if result.matched == 0 {
        return responder::reply_ephemeral(
            ctx,
            responder::info_embed(
                "Nothing to purge",
                format!("No messages among the last {count} matched your filters."),
            ),
        )
        .await;
    }

    let mut filter_parts = Vec::new();
    if let Some(user) = &user {
        filter_parts.push(format!("user {}", user.name));
    }
    if let Some(text) = contains
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        filter_parts.push(format!("contains \"{text}\""));
    }
    let filter_note = if filter_parts.is_empty() {
        String::new()
    } else {
        format!(" Filters: {}.", filter_parts.join(", "))
    };
    let case_reason = service::truncate_chars(
        &format!(
            "Purged {} message(s) in #{} (scanned {count}).{filter_note}",
            result.deleted, channel_name
        ),
        MAX_REASON_CHARS,
    );
    let target_tag = format!("#{channel_name}");
    let case = cases::create_case(
        &ctx.data().pool,
        &NewCase {
            guild_id,
            action: CaseAction::Purge.as_str(),
            target_id: channel_id.get(),
            target_tag: &target_tag,
            moderator_id: actor.id.get(),
            moderator_tag: &actor.tag,
            reason: &case_reason,
            duration_secs: None,
            task_id: None,
        },
    )
    .await?;
    logging::send_mod_log(ctx.http(), &ctx.data().pool, guild_id, &case).await;

    let mut summary = format!("Scanned the last {count} message(s) in <#{channel_id}>.");
    if let Some(user) = &user {
        summary.push_str(&format!(
            "\n**User filter:** <@{}> (`{}`)",
            user.id, user.name
        ));
    }
    if let Some(text) = contains
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        summary.push_str(&format!("\n**Contains:** `{}`", text.replace('`', "'")));
    }
    let mut embed = responder::ok_embed("Purge complete", summary)
        .field("Deleted", result.deleted.to_string(), true)
        .field("Failed", result.failed.to_string(), true)
        .field("Case", format!("#{}", case.id), true);
    if result.failed > 0 {
        embed = embed.field(
            "Note",
            "Messages older than 14 days are deleted one at a time; older, locked or already-deleted messages can fail.",
            false,
        );
    }
    responder::reply_ephemeral(ctx, embed).await
}

fn rules_summary(rules: &[EscalationRule]) -> String {
    if rules.is_empty() {
        return "No escalation rules configured.".to_owned();
    }
    rules
        .iter()
        .map(|rule| {
            format!(
                "**{} warning(s)** → {}",
                rule.warn_count,
                service::escalation_rule_label(rule)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Configure automatic actions for warning thresholds
#[poise::command(
    slash_command,
    guild_only,
    subcommand_required,
    subcommands("list_rules", "set_rule", "remove_rule")
)]
pub async fn escalation(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// List the warning escalation rules for this server
#[poise::command(
    slash_command,
    guild_only,
    rename = "list",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn list_rules(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let rules = cases::list_escalation_rules(&ctx.data().pool, guild_id).await?;
    let body = if rules.is_empty() {
        "No escalation rules configured. Add one with `/mod escalation set`.".to_owned()
    } else {
        rules_summary(&rules)
    };
    responder::reply_ephemeral(
        ctx,
        responder::embed("Warning escalation rules", body, responder::COLOR_BRAND),
    )
    .await
}

/// Add or replace a warning escalation rule
#[poise::command(
    slash_command,
    guild_only,
    rename = "set",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn set_rule(
    ctx: Context<'_>,
    #[description = "Number of active warnings that triggers the action"]
    #[min = 1]
    #[max = 100]
    warns: u8,
    #[description = "Action applied when the threshold is reached"] action: EscalationAction,
    #[description = "Timeout duration (only for the timeout action), e.g. 1h, 1d"]
    #[max_length = 32]
    duration: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let duration_secs = match action {
        EscalationAction::Timeout => {
            let raw = duration.as_deref().ok_or_else(|| {
                Error::Usage("The timeout action needs a duration, e.g. `1h` or `1d`.".to_owned())
            })?;
            let secs = parse_lifetime(raw)?.num_seconds();
            if secs > service::MAX_TIMEOUT_SECS {
                return Err(Error::Usage(
                    "Discord timeouts can last at most 28 days.".to_owned(),
                ));
            }
            require_bot_permission(ctx, Permissions::MODERATE_MEMBERS, "Moderate Members")?;
            Some(secs)
        }
        EscalationAction::Kick => {
            require_bot_permission(ctx, Permissions::KICK_MEMBERS, "Kick Members")?;
            None
        }
        EscalationAction::Ban => {
            require_bot_permission(ctx, Permissions::BAN_MEMBERS, "Ban Members")?;
            None
        }
    };

    let pool = &ctx.data().pool;
    cases::upsert_escalation_rule(
        pool,
        guild_id,
        i64::from(warns),
        action.as_str(),
        duration_secs,
    )
    .await?;
    let rules = cases::list_escalation_rules(pool, guild_id).await?;
    let chosen = rules
        .iter()
        .find(|rule| rule.warn_count == i64::from(warns))
        .map(service::escalation_rule_label)
        .unwrap_or_else(|| action.as_str().to_owned());

    ctx.defer_ephemeral().await?;
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Escalation rule saved",
            format!("At **{warns}** active warning(s) the server will apply: **{chosen}**."),
        ),
    )
    .await
}

/// Remove a warning escalation rule
#[poise::command(
    slash_command,
    guild_only,
    rename = "remove",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn remove_rule(
    ctx: Context<'_>,
    #[description = "Threshold of the rule to remove"]
    #[min = 1]
    #[max = 100]
    warns: u8,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let removed =
        cases::remove_escalation_rule(&ctx.data().pool, guild_id, i64::from(warns)).await?;
    if !removed {
        return Err(Error::NotFound(format!(
            "There is no escalation rule at {warns} warning(s)."
        )));
    }
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Escalation rule removed",
            format!("The rule at **{warns}** warning(s) was removed."),
        ),
    )
    .await
}

/// Show a single moderation case
#[poise::command(slash_command, guild_only, required_permissions = "MODERATE_MEMBERS")]
pub async fn view(ctx: Context<'_>, #[description = "Case number"] id: i64) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let case = cases::get_case(&ctx.data().pool, guild_id, id)
        .await?
        .ok_or_else(|| Error::NotFound(format!("Case #{id} does not exist in this server.")))?;
    responder::reply_ephemeral(ctx, logging::case_embed(&case)).await
}

/// List recent moderation cases, optionally filtered
#[poise::command(slash_command, guild_only, required_permissions = "MODERATE_MEMBERS")]
pub async fn list(
    ctx: Context<'_>,
    #[description = "Only show cases for this user"] user: Option<User>,
    #[description = "Only show cases with this action"] action: Option<CaseAction>,
    #[description = "How many cases to show (1-25)"]
    #[min = 1]
    #[max = 25]
    limit: Option<u8>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let limit = i64::from(limit.unwrap_or(10).clamp(1, 25));
    let rows = cases::list_cases(
        &ctx.data().pool,
        guild_id,
        user.as_ref().map(|user| user.id.get()),
        action.map(CaseAction::as_str),
        limit,
    )
    .await?;
    if rows.is_empty() {
        return responder::reply_ephemeral(
            ctx,
            responder::info_embed("Cases", "No cases match those filters."),
        )
        .await;
    }

    let mut lines = Vec::new();
    for case in &rows {
        lines.push(format!(
            "**#{}** · **{}** · target <@{}> (`{}`) · by <@{}>\n<t:{}:R> — {}",
            case.id,
            service::action_label(&case.action),
            case.target_id,
            case.target_tag,
            case.moderator_id,
            created_unix(case),
            case.reason
        ));
    }
    let description = service::truncate_chars(&lines.join("\n\n"), 4000);
    let embed = responder::embed("Moderation cases", description, responder::COLOR_BRAND).footer(
        CreateEmbedFooter::new(format!("Showing {} case(s)", rows.len())),
    );
    responder::reply_ephemeral(ctx, embed).await
}

/// Change the recorded reason on a case
#[poise::command(slash_command, guild_only, required_permissions = "MANAGE_GUILD")]
pub async fn reason(
    ctx: Context<'_>,
    #[description = "Case number"] id: i64,
    #[description = "New reason text"]
    #[max_length = 500]
    reason: String,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let reason = service::require_reason(&reason)?;
    let actor = actor_of(ctx).await?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;

    let updated = cases::update_case_reason(pool, guild_id, id, &reason).await?;
    if !updated {
        return Err(Error::NotFound(format!(
            "Case #{id} does not exist in this server."
        )));
    }
    let case = cases::get_case(pool, guild_id, id)
        .await?
        .ok_or_else(|| Error::NotFound(format!("Case #{id} does not exist in this server.")))?;
    logging::send_case_update_log(
        ctx.http(),
        pool,
        guild_id,
        &case,
        actor.id.get(),
        &actor.tag,
    )
    .await;
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Case updated",
            format!("The reason on case #{} was updated.", case.id),
        ),
    )
    .await
}
