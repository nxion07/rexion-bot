//! Slash commands for the custom messages module: `/embed …`, `/messages …`,
//! `/autoresponse …`, `/customcmd …` and `/announce …`.

use poise::serenity_prelude as serenity;
use serenity::{CreateEmbed, CreateMessage, GuildChannel};

use crate::core::duration::{format_duration, parse_db, parse_duration};
use crate::core::permissions::guild_id_of;
use crate::core::responder::{self, no_mentions};
use crate::db::messages as store;
use crate::db::models::AutoResponse;
use crate::modules::messages::service::{
    self, MAX_AUTO_RESPONSES, MAX_CUSTOM_COMMANDS, MAX_SAVED_MESSAGES,
};
use crate::{Context, Error};

/// Maximum rows rendered in any list embed.
const MAX_LISTED: usize = 25;

/// How an auto-response trigger is compared against a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, poise::ChoiceParameter)]
pub enum MatchModeChoice {
    #[name = "contains"]
    Contains,
    #[name = "exact"]
    Exact,
    #[name = "starts"]
    Starts,
}

impl MatchModeChoice {
    const fn as_str(self) -> &'static str {
        match self {
            MatchModeChoice::Contains => "contains",
            MatchModeChoice::Exact => "exact",
            MatchModeChoice::Starts => "starts",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            MatchModeChoice::Contains => "contains",
            MatchModeChoice::Exact => "exact match",
            MatchModeChoice::Starts => "starts with",
        }
    }
}

fn on_off(value: bool) -> &'static str {
    if value {
        "On"
    } else {
        "Off"
    }
}

fn color_from_option(raw: Option<&str>) -> Result<u32, Error> {
    match raw {
        Some(value) => service::parse_color(value).ok_or_else(|| {
            Error::Usage(
                "Unknown color. Use `#RRGGBB` or a name like `brand`, `green`, `red`, `yellow` or `blue`."
                    .to_owned(),
            )
        }),
        None => Ok(responder::COLOR_BRAND),
    }
}

fn check_sendable(channel: &GuildChannel) -> Result<(), Error> {
    if service::is_sendable_channel(channel.kind) {
        Ok(())
    } else {
        Err(Error::Usage(
            "I can only post in text, announcement, voice, stage or thread channels.".to_owned(),
        ))
    }
}

fn preview(text: &str, max_chars: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        flat
    } else {
        let mut out: String = flat.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn mode_label(mode: &str) -> &'static str {
    match mode {
        "exact" => "exact",
        "starts" => "starts with",
        _ => "contains",
    }
}

// ---------------------------------------------------------------------------------------------
// /embed
// ---------------------------------------------------------------------------------------------

/// Send styled embeds and manage saved messages
#[poise::command(
    slash_command,
    rename = "embed",
    guild_only,
    subcommand_required,
    subcommands("embed_send")
)]
pub async fn embed_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Post an embed in a channel
#[poise::command(
    slash_command,
    guild_only,
    rename = "send",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn embed_send(
    ctx: Context<'_>,
    #[description = "Channel to post the embed in"] channel: GuildChannel,
    #[description = "Embed title"]
    #[max_length = 256]
    title: String,
    #[description = "Embed description (up to 4000 characters)"]
    #[max_length = 4000]
    description: String,
    #[description = "Accent color: #RRGGBB or brand, purple, green, red, yellow, blue, pink, white, black"]
    #[max_length = 16]
    color: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    check_sendable(&channel)?;
    let title = service::validate_title(&title).map_err(Error::Usage)?;
    if title.is_empty() {
        return Err(Error::Usage("The embed title cannot be empty.".to_owned()));
    }
    let description = service::validate_body(&description).map_err(Error::Usage)?;
    let color = color_from_option(color.as_deref())?;

    ctx.defer_ephemeral().await?;
    let embed = responder::embed(title, description, color);
    let outbound = CreateMessage::new()
        .embed(embed)
        .allowed_mentions(no_mentions());
    let sent = channel.id.send_message(ctx.http(), outbound).await?;
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Embed sent",
            format!(
                "Posted in <#{}> · [jump](https://discord.com/channels/{}/{}/{})",
                channel.id, guild_id, channel.id, sent.id
            ),
        ),
    )
    .await
}

// ---------------------------------------------------------------------------------------------
// /messages
// ---------------------------------------------------------------------------------------------

/// Save, send and manage reusable messages
#[poise::command(
    slash_command,
    rename = "messages",
    guild_only,
    subcommand_required,
    subcommands(
        "messages_save",
        "messages_send",
        "messages_list",
        "messages_delete",
        "messages_prefix",
        "messages_toggles"
    )
)]
pub async fn messages_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Save a reusable message (or update one with the same name)
#[poise::command(
    slash_command,
    guild_only,
    rename = "save",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn messages_save(
    ctx: Context<'_>,
    #[description = "Short name used to send it later"]
    #[max_length = 32]
    name: String,
    #[description = "Embed title (optional)"]
    #[max_length = 256]
    title: Option<String>,
    #[description = "Message body (up to 4000 characters)"]
    #[max_length = 4000]
    body: String,
    #[description = "Accent color: #RRGGBB or a palette name"]
    #[max_length = 16]
    color: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let name = service::validate_name(&name).map_err(Error::Usage)?;
    let title = match title.as_deref() {
        Some(raw) => service::validate_title(raw).map_err(Error::Usage)?,
        None => String::new(),
    };
    let body = service::validate_body(&body).map_err(Error::Usage)?;
    let color = color_from_option(color.as_deref())?;

    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let existing = store::get_saved_message(pool, guild_id, &name).await?;
    if existing.is_none()
        && store::count_saved_messages(pool, guild_id).await? >= MAX_SAVED_MESSAGES as i64
    {
        return Err(Error::Usage(format!(
            "This server already has {MAX_SAVED_MESSAGES} saved messages. Delete one first."
        )));
    }
    store::upsert_saved_message(pool, guild_id, &name, &title, &body, color).await?;

    let verb = if existing.is_some() {
        "updated"
    } else {
        "saved"
    };
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Saved message",
            format!("`{name}` was {verb}. Send it with `/messages send name:{name}`."),
        ),
    )
    .await
}

/// Send a saved message to a channel
#[poise::command(
    slash_command,
    guild_only,
    rename = "send",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn messages_send(
    ctx: Context<'_>,
    #[description = "Name of the saved message"]
    #[max_length = 32]
    name: String,
    #[description = "Channel to post in (defaults to this channel)"] channel: Option<GuildChannel>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let target = match channel.as_ref() {
        Some(channel) => {
            check_sendable(channel)?;
            channel.id
        }
        None => ctx.channel_id(),
    };
    let name = service::validate_name(&name).map_err(Error::Usage)?;

    ctx.defer_ephemeral().await?;
    let saved = store::get_saved_message(&ctx.data().pool, guild_id, &name)
        .await?
        .ok_or_else(|| {
            Error::NotFound(format!(
                "No saved message named `{name}`. Create one with `/messages save`."
            ))
        })?;
    let mut embed = CreateEmbed::new()
        .description(&saved.body)
        .color(saved.color_u32());
    if !saved.title.is_empty() {
        embed = embed.title(&saved.title);
    }
    let outbound = CreateMessage::new()
        .embed(embed)
        .allowed_mentions(no_mentions());
    let sent = target.send_message(ctx.http(), outbound).await?;
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Message sent",
            format!(
                "Posted `{name}` in <#{}> · [jump](https://discord.com/channels/{}/{}/{})",
                target, guild_id, target, sent.id
            ),
        ),
    )
    .await
}

/// List saved messages
#[poise::command(
    slash_command,
    guild_only,
    rename = "list",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn messages_list(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let saved = store::list_saved_messages(&ctx.data().pool, guild_id).await?;
    if saved.is_empty() {
        return responder::reply_ephemeral(
            ctx,
            responder::info_embed(
                "Saved messages",
                "No saved messages yet. Create one with `/messages save`.",
            ),
        )
        .await;
    }

    let lines: Vec<String> = saved
        .iter()
        .take(MAX_LISTED)
        .map(|message| {
            let title = if message.title.is_empty() {
                "(plain)".to_owned()
            } else {
                preview(&message.title, 60)
            };
            format!(
                "`{}` — {title} · {}",
                message.name,
                preview(&message.body, 50)
            )
        })
        .collect();
    let mut body = lines.join("\n");
    if saved.len() > MAX_LISTED {
        body.push_str(&format!("\n…and {} more.", saved.len() - MAX_LISTED));
    }
    responder::reply_ephemeral(
        ctx,
        responder::embed(
            format!("Saved messages ({})", saved.len()),
            body,
            responder::COLOR_BRAND,
        ),
    )
    .await
}

/// Delete a saved message
#[poise::command(
    slash_command,
    guild_only,
    rename = "delete",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn messages_delete(
    ctx: Context<'_>,
    #[description = "Name of the saved message to delete"]
    #[max_length = 32]
    name: String,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let name = service::validate_name(&name).map_err(Error::Usage)?;
    ctx.defer_ephemeral().await?;
    let removed = store::delete_saved_message(&ctx.data().pool, guild_id, &name).await?;
    if !removed {
        return Err(Error::NotFound(format!("No saved message named `{name}`.")));
    }
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed("Saved message deleted", format!("`{name}` was removed.")),
    )
    .await
}

/// Change the prefix used for custom commands
#[poise::command(
    slash_command,
    guild_only,
    rename = "prefix",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn messages_prefix(
    ctx: Context<'_>,
    #[description = "New prefix, 1-3 characters (for example ! or ?)"]
    #[max_length = 16]
    prefix: String,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let prefix = service::validate_prefix(&prefix).map_err(Error::Usage)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let mut settings = store::get_message_settings(pool, guild_id).await?;
    settings.command_prefix = prefix.clone();
    store::save_message_settings(pool, &settings).await?;
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Command prefix updated",
            format!("Custom commands now start with `{prefix}` (for example `{prefix}rules`)."),
        ),
    )
    .await
}

/// Turn custom commands or auto-responses on or off
#[poise::command(
    slash_command,
    guild_only,
    rename = "toggles",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn messages_toggles(
    ctx: Context<'_>,
    #[description = "Enable or disable prefix custom commands"] custom_commands: Option<bool>,
    #[description = "Enable or disable trigger auto-responses"] auto_responses: Option<bool>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    if custom_commands.is_none() && auto_responses.is_none() {
        return Err(Error::Usage(
            "Provide at least one of custom_commands or auto_responses.".to_owned(),
        ));
    }
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let mut settings = store::get_message_settings(pool, guild_id).await?;
    if let Some(value) = custom_commands {
        settings.custom_commands_enabled = i64::from(value);
    }
    if let Some(value) = auto_responses {
        settings.auto_responses_enabled = i64::from(value);
    }
    store::save_message_settings(pool, &settings).await?;
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Custom messages updated",
            format!(
                "**Custom commands:** {}\n**Auto-responses:** {}",
                on_off(settings.custom_commands_on()),
                on_off(settings.auto_responses_on())
            ),
        ),
    )
    .await
}

// ---------------------------------------------------------------------------------------------
// /autoresponse
// ---------------------------------------------------------------------------------------------

/// Automatic replies when a message contains a trigger word or phrase
#[poise::command(
    slash_command,
    rename = "autoresponse",
    guild_only,
    subcommand_required,
    subcommands("ar_add", "ar_remove", "ar_list", "ar_clear")
)]
pub async fn autoresponse_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Add or update an auto-response
#[poise::command(
    slash_command,
    guild_only,
    rename = "add",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn ar_add(
    ctx: Context<'_>,
    #[description = "Text to look for (case-insensitive)"]
    #[max_length = 100]
    trigger: String,
    #[description = "Reply posted when the trigger matches"]
    #[max_length = 1500]
    response: String,
    #[description = "How the trigger is matched (default: contains)"] match_mode: Option<
        MatchModeChoice,
    >,
    #[description = "Delete the message that triggered the reply (default: off)"]
    delete_trigger: Option<bool>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let trigger = service::validate_trigger(&trigger).map_err(Error::Usage)?;
    let response = service::validate_response(&response).map_err(Error::Usage)?;
    let mode = match_mode.unwrap_or(MatchModeChoice::Contains);
    let delete_trigger = delete_trigger.unwrap_or(false);

    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let existing = store::list_auto_responses(pool, guild_id).await?;
    let is_update = existing.iter().any(|row| row.trigger == trigger);
    if !is_update && existing.len() >= MAX_AUTO_RESPONSES {
        return Err(Error::Usage(format!(
            "This server already has {MAX_AUTO_RESPONSES} auto-responses. Remove one first."
        )));
    }
    store::upsert_auto_response(
        pool,
        guild_id,
        &trigger,
        mode.as_str(),
        &response,
        delete_trigger,
    )
    .await?;

    let verb = if is_update { "updated" } else { "added" };
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            format!("Auto-response {verb}"),
            format!(
                "**Trigger:** `{trigger}` ({})\n**Deletes trigger message:** {}\n**Reply:** {}",
                mode.label(),
                on_off(delete_trigger),
                preview(&response, 200)
            ),
        ),
    )
    .await
}

/// Remove an auto-response
#[poise::command(
    slash_command,
    guild_only,
    rename = "remove",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn ar_remove(
    ctx: Context<'_>,
    #[description = "Trigger of the auto-response to remove"]
    #[max_length = 100]
    trigger: String,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let trigger = service::validate_trigger(&trigger).map_err(Error::Usage)?;
    ctx.defer_ephemeral().await?;
    let removed = store::remove_auto_response(&ctx.data().pool, guild_id, &trigger).await?;
    if !removed {
        return Err(Error::NotFound(format!(
            "No auto-response has the trigger `{trigger}`."
        )));
    }
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Auto-response removed",
            format!("`{trigger}` no longer gets a reply."),
        ),
    )
    .await
}

/// List auto-responses
#[poise::command(
    slash_command,
    guild_only,
    rename = "list",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn ar_list(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let rows = store::list_auto_responses(&ctx.data().pool, guild_id).await?;
    if rows.is_empty() {
        return responder::reply_ephemeral(
            ctx,
            responder::info_embed(
                "Auto-responses",
                "No auto-responses configured. Add one with `/autoresponse add`.",
            ),
        )
        .await;
    }
    let embed = responder::embed(
        format!("Auto-responses ({})", rows.len()),
        "Replies are rate limited to one per channel every 10 seconds per trigger.",
        responder::COLOR_BRAND,
    );
    let body = auto_response_lines(&rows);
    responder::reply_ephemeral(ctx, embed.description(body)).await
}

fn auto_response_lines(rows: &[AutoResponse]) -> String {
    let mut lines: Vec<String> = rows
        .iter()
        .take(MAX_LISTED)
        .map(|row| {
            let flags = if row.deletes_trigger() {
                format!("{} · deletes trigger", mode_label(&row.match_mode))
            } else {
                mode_label(&row.match_mode).to_owned()
            };
            format!(
                "`{}` → {} _({flags})_",
                row.trigger,
                preview(&row.response, 60)
            )
        })
        .collect();
    if rows.len() > MAX_LISTED {
        lines.push(format!("…and {} more.", rows.len() - MAX_LISTED));
    }
    lines.join("\n")
}

/// Remove every auto-response
#[poise::command(
    slash_command,
    guild_only,
    rename = "clear",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn ar_clear(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let removed = store::clear_auto_responses(&ctx.data().pool, guild_id).await?;
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Auto-responses cleared",
            format!("Removed **{removed}** auto-response(s)."),
        ),
    )
    .await
}

// ---------------------------------------------------------------------------------------------
// /customcmd
// ---------------------------------------------------------------------------------------------

/// Prefix commands that post a saved response
#[poise::command(
    slash_command,
    rename = "customcmd",
    guild_only,
    subcommand_required,
    subcommands("cc_add", "cc_remove", "cc_list", "cc_clear")
)]
pub async fn customcmd_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Add or update a custom command
#[poise::command(
    slash_command,
    guild_only,
    rename = "add",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn cc_add(
    ctx: Context<'_>,
    #[description = "Command name typed after the prefix (letters, numbers, - and _)"]
    #[max_length = 32]
    name: String,
    #[description = "Reply text (up to 1500 characters)"]
    #[max_length = 1500]
    response: String,
    #[description = "Post the reply as an embed with this title (optional)"]
    #[max_length = 256]
    embed_title: Option<String>,
    #[description = "Delete the command message after replying (default: off)"]
    delete_trigger: Option<bool>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let name = service::validate_name(&name).map_err(Error::Usage)?;
    let response = service::validate_response(&response).map_err(Error::Usage)?;
    let embed_title = match embed_title.as_deref() {
        Some(raw) => {
            let title = service::validate_title(raw).map_err(Error::Usage)?;
            if title.is_empty() {
                None
            } else {
                Some(title)
            }
        }
        None => None,
    };
    let delete_trigger = delete_trigger.unwrap_or(false);

    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let existing = store::get_custom_command(pool, guild_id, &name).await?;
    if existing.is_none()
        && store::count_custom_commands(pool, guild_id).await? >= MAX_CUSTOM_COMMANDS as i64
    {
        return Err(Error::Usage(format!(
            "This server already has {MAX_CUSTOM_COMMANDS} custom commands. Remove one first."
        )));
    }
    store::upsert_custom_command(
        pool,
        guild_id,
        &name,
        &response,
        embed_title.as_deref(),
        delete_trigger,
    )
    .await?;
    let settings = store::get_message_settings(pool, guild_id).await?;

    let verb = if existing.is_some() {
        "updated"
    } else {
        "added"
    };
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            format!("Custom command {verb}"),
            format!(
                "Typing `{}{}` in chat posts the reply.\n**Embed title:** {}\n**Deletes trigger message:** {}",
                settings.command_prefix,
                name,
                embed_title.as_deref().unwrap_or("None (plain text)"),
                on_off(delete_trigger)
            ),
        ),
    )
    .await
}

/// Remove a custom command
#[poise::command(
    slash_command,
    guild_only,
    rename = "remove",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn cc_remove(
    ctx: Context<'_>,
    #[description = "Name of the custom command to remove"]
    #[max_length = 32]
    name: String,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let name = service::validate_name(&name).map_err(Error::Usage)?;
    ctx.defer_ephemeral().await?;
    let removed = store::remove_custom_command(&ctx.data().pool, guild_id, &name).await?;
    if !removed {
        return Err(Error::NotFound(format!(
            "No custom command named `{name}`."
        )));
    }
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Custom command removed",
            format!("`{name}` is no longer available."),
        ),
    )
    .await
}

/// List custom commands
#[poise::command(
    slash_command,
    guild_only,
    rename = "list",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn cc_list(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let rows = store::list_custom_commands(pool, guild_id).await?;
    if rows.is_empty() {
        return responder::reply_ephemeral(
            ctx,
            responder::info_embed(
                "Custom commands",
                "No custom commands configured. Add one with `/customcmd add`.",
            ),
        )
        .await;
    }
    let settings = store::get_message_settings(pool, guild_id).await?;
    let mut lines: Vec<String> = rows
        .iter()
        .take(MAX_LISTED)
        .map(|row| {
            let kind = if row.embed_title.is_some() {
                "embed"
            } else {
                "text"
            };
            format!(
                "`{}{}` — {} use(s) · {kind} · {}",
                settings.command_prefix,
                row.name,
                row.uses,
                preview(&row.response, 60)
            )
        })
        .collect();
    if rows.len() > MAX_LISTED {
        lines.push(format!("…and {} more.", rows.len() - MAX_LISTED));
    }
    let embed = responder::embed(
        format!("Custom commands ({})", rows.len()),
        lines.join("\n"),
        responder::COLOR_BRAND,
    )
    .footer(serenity::CreateEmbedFooter::new(format!(
        "Prefix: `{}` · Custom commands: {}",
        settings.command_prefix,
        on_off(settings.custom_commands_on())
    )));
    responder::reply_ephemeral(ctx, embed).await
}

/// Remove every custom command
#[poise::command(
    slash_command,
    guild_only,
    rename = "clear",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn cc_clear(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let removed = store::clear_custom_commands(&ctx.data().pool, guild_id).await?;
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Custom commands cleared",
            format!("Removed **{removed}** custom command(s)."),
        ),
    )
    .await
}

// ---------------------------------------------------------------------------------------------
// /announce
// ---------------------------------------------------------------------------------------------

/// Send announcements now or schedule them for later
#[poise::command(
    slash_command,
    rename = "announce",
    guild_only,
    subcommand_required,
    subcommands(
        "announce_send",
        "announce_schedule",
        "announce_list",
        "announce_cancel"
    )
)]
pub async fn announce_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Post an announcement immediately
#[poise::command(
    slash_command,
    guild_only,
    rename = "send",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn announce_send(
    ctx: Context<'_>,
    #[description = "Channel to post in"] channel: GuildChannel,
    #[description = "Announcement text"]
    #[max_length = 2000]
    message: String,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    check_sendable(&channel)?;
    let content = service::validate_announcement(&message).map_err(Error::Usage)?;
    ctx.defer_ephemeral().await?;
    let outbound = CreateMessage::new()
        .content(&content)
        .allowed_mentions(no_mentions());
    let sent = channel.id.send_message(ctx.http(), outbound).await?;
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Announcement sent",
            format!(
                "Posted in <#{}> · [jump](https://discord.com/channels/{}/{}/{})",
                channel.id, guild_id, channel.id, sent.id
            ),
        ),
    )
    .await
}

/// Schedule an announcement for later
#[poise::command(
    slash_command,
    guild_only,
    rename = "schedule",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn announce_schedule(
    ctx: Context<'_>,
    #[description = "Channel to post in"] channel: GuildChannel,
    #[description = "How long from now, e.g. 30m, 2h, 1d"]
    #[max_length = 32]
    delay: String,
    #[description = "Announcement text"]
    #[max_length = 2000]
    message: String,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    check_sendable(&channel)?;
    let duration = parse_duration(&delay).map_err(|error| {
        Error::Usage(format!("Invalid delay: {error}. Try `30m`, `2h` or `1d`."))
    })?;

    ctx.defer_ephemeral().await?;
    let created_by = ctx.author().id.get().to_string();
    let (announcement_id, run_at) = service::schedule_announcement(
        &ctx.data().pool,
        guild_id,
        channel.id,
        &message,
        duration.num_seconds(),
        &created_by,
    )
    .await?;

    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Announcement scheduled",
            format!(
                "**ID:** `{announcement_id}`\n**Channel:** <#{}>\n**Posts:** <t:{}:R> (<t:{}:f>) — in {}",
                channel.id,
                run_at.timestamp(),
                run_at.timestamp(),
                format_duration(duration)
            ),
        ),
    )
    .await
}

/// List pending announcements
#[poise::command(
    slash_command,
    guild_only,
    rename = "list",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn announce_list(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let rows = store::list_pending_announcements(&ctx.data().pool, guild_id).await?;
    if rows.is_empty() {
        return responder::reply_ephemeral(
            ctx,
            responder::info_embed(
                "Scheduled announcements",
                "No announcements are scheduled. Create one with `/announce schedule`.",
            ),
        )
        .await;
    }
    let lines: Vec<String> = rows
        .iter()
        .take(MAX_LISTED)
        .map(|row| {
            let due = parse_db(&row.run_at)
                .map(|when| format!("<t:{}:R>", when.timestamp()))
                .unwrap_or_else(|_| row.run_at.clone());
            format!(
                "`#{}` · <#{}> · {due} · {}",
                row.id,
                row.channel_id,
                preview(&row.content, 80)
            )
        })
        .collect();
    responder::reply_ephemeral(
        ctx,
        responder::embed(
            format!("Scheduled announcements ({})", rows.len()),
            lines.join("\n"),
            responder::COLOR_BRAND,
        ),
    )
    .await
}

/// Cancel a pending scheduled announcement
#[poise::command(
    slash_command,
    guild_only,
    rename = "cancel",
    required_permissions = "MANAGE_MESSAGES"
)]
pub async fn announce_cancel(
    ctx: Context<'_>,
    #[description = "ID shown by /announce list"] id: i64,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let missing = || Error::NotFound(format!("No pending announcement with ID `{id}`."));
    if !service::cancel_scheduled_announcement(&ctx.data().pool, guild_id, id).await? {
        return Err(missing());
    }
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Announcement cancelled",
            format!("Announcement `#{id}` will not be posted."),
        ),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_flattens_and_truncates() {
        assert_eq!(preview("hello   world", 20), "hello world");
        let cut = preview("abcdefghij", 5);
        assert_eq!(cut.chars().count(), 5);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn match_mode_labels_and_names() {
        assert_eq!(MatchModeChoice::Contains.as_str(), "contains");
        assert_eq!(MatchModeChoice::Exact.as_str(), "exact");
        assert_eq!(MatchModeChoice::Starts.as_str(), "starts");
        assert_eq!(mode_label("exact"), "exact");
        assert_eq!(mode_label("starts"), "starts with");
        assert_eq!(mode_label("contains"), "contains");
        assert_eq!(mode_label("anything"), "contains");
    }

    #[test]
    fn color_option_defaults_to_brand() {
        assert_eq!(color_from_option(None).unwrap(), responder::COLOR_BRAND);
        assert_eq!(
            color_from_option(Some("red")).unwrap(),
            responder::COLOR_ERROR
        );
        assert!(color_from_option(Some("nope")).is_err());
    }
}
