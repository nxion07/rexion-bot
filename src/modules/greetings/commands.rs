//! Slash commands for welcome and goodbye messages: `/welcome config|preview` and
//! `/goodbye config|preview`.

use poise::serenity_prelude as serenity;
use poise::CreateReply;
use serenity::{Attachment, GuildChannel, Permissions};

use crate::core::permissions::{guild_id_of, invoker_member, require_user_permission};
use crate::core::responder::{self, no_mentions};
use crate::db::greetings as store;
use crate::modules::greetings::service::{self, GreetingKind, GreetingValues};
use crate::modules::messages::service::parse_color;
use crate::{Context, Error};

const MANAGE_GUILD_LABEL: &str = "Manage Server";

fn parse_color_option(raw: Option<&str>) -> Result<Option<u32>, Error> {
    match raw {
        Some(value) => parse_color(value).map(Some).ok_or_else(|| {
            Error::Usage(
                "Unknown color. Use `#RRGGBB` or a name like `brand`, `green`, `red`, `yellow` or `blue`."
                    .to_owned(),
            )
        }),
        None => Ok(None),
    }
}

async fn fetch_gif(attachment: &Attachment) -> Result<Vec<u8>, Error> {
    if attachment.size as usize > service::MAX_GIF_BYTES {
        return Err(Error::Usage(format!(
            "GIF files can be at most {} MB.",
            service::MAX_GIF_BYTES / (1024 * 1024)
        )));
    }
    let bytes = attachment.download().await?;
    service::validate_gif(&bytes).map_err(Error::Usage)?;
    Ok(bytes)
}

fn config_summary(row: &crate::db::models::GreetingSettings, kind: GreetingKind) -> String {
    let channel = row
        .channel_id
        .as_deref()
        .map(|id| format!("<#{id}>"))
        .unwrap_or_else(|| "Not set — messages will not post".to_owned());
    let template = service::effective_template(kind, row).replace('`', "'");
    format!(
        "**Channel:** {channel}\n**Message:** {}\n**Custom GIF:** {}\n**Color:** `#{:06X}`\n**Enabled:** {}",
        service::truncate_chars(&template, 300),
        if row.has_gif() { "Attached" } else { "None" },
        row.color_u32(),
        if row.is_enabled() { "Yes" } else { "No" }
    )
}

#[allow(clippy::too_many_arguments)]
async fn configure(
    ctx: Context<'_>,
    kind: GreetingKind,
    channel: Option<GuildChannel>,
    message: Option<String>,
    gif: Option<Attachment>,
    color: Option<String>,
    enabled: Option<bool>,
    remove_gif: Option<bool>,
) -> Result<(), Error> {
    require_user_permission(ctx, Permissions::MANAGE_GUILD, MANAGE_GUILD_LABEL).await?;

    if remove_gif == Some(true) && gif.is_some() {
        return Err(Error::Usage(
            "Pass either a new GIF or remove_gif, not both.".to_owned(),
        ));
    }
    if let Some(target) = channel.as_ref() {
        if !crate::modules::messages::service::is_sendable_channel(target.kind) {
            return Err(Error::Usage(
                "Greeting messages can only be posted in text, announcement, voice, stage or thread channels."
                    .to_owned(),
            ));
        }
    }
    let validated_message = match message.as_deref() {
        Some(raw) => Some(service::validate_template(raw).map_err(Error::Usage)?),
        None => None,
    };
    let parsed_color = parse_color_option(color.as_deref())?;

    ctx.defer_ephemeral().await?;
    let gif_bytes = match gif.as_ref() {
        Some(attachment) => Some(fetch_gif(attachment).await?),
        None => None,
    };
    let guild_id = guild_id_of(ctx)?;
    let pool = &ctx.data().pool;
    let mut row = store::ensure_greeting(pool, guild_id, kind.as_str()).await?;

    if let Some(target) = channel.as_ref() {
        row.channel_id = Some(target.id.get().to_string());
    }
    if let Some(validated) = validated_message {
        row.message = validated;
    }
    if let Some(value) = parsed_color {
        row.color = i64::from(value);
    }
    if let Some(value) = enabled {
        row.enabled = i64::from(value);
    }
    if remove_gif == Some(true) {
        store::set_greeting_gif(pool, guild_id, kind.as_str(), None).await?;
        row.has_gif = 0;
    }
    if let Some(bytes) = gif_bytes.as_deref() {
        store::set_greeting_gif(pool, guild_id, kind.as_str(), Some(bytes)).await?;
        row.has_gif = 1;
    }
    store::save_greeting(pool, &row).await?;

    let title = format!("{} message updated", kind.label());
    let body = config_summary(&row, kind);
    responder::reply_ephemeral(ctx, responder::ok_embed(title, body)).await
}

async fn preview(ctx: Context<'_>, kind: GreetingKind) -> Result<(), Error> {
    require_user_permission(ctx, Permissions::MANAGE_GUILD, MANAGE_GUILD_LABEL).await?;
    ctx.defer_ephemeral().await?;

    let guild_id = guild_id_of(ctx)?;
    let pool = &ctx.data().pool;
    let row = store::ensure_greeting(pool, guild_id, kind.as_str()).await?;
    let member = invoker_member(ctx).await?;
    let (server_name, member_count) = ctx
        .guild()
        .map(|guild| (guild.name.clone(), guild.member_count))
        .unwrap_or_else(|| ("this server".to_owned(), 0));
    let display_name = member
        .nick
        .clone()
        .or_else(|| member.user.global_name.clone())
        .unwrap_or_else(|| member.user.name.clone());
    let values = GreetingValues {
        user_id: member.user.id,
        display_name,
        username: member.user.name.clone(),
        server_name,
        member_count,
    };
    let template = service::effective_template(kind, &row);
    let mut embed = service::build_embed(kind, template, row.color_u32(), &values, row.has_gif());
    embed = embed.footer(serenity::CreateEmbedFooter::new(
        "Preview only — nothing was posted.",
    ));
    let mut reply = CreateReply::default()
        .embed(embed)
        .ephemeral(true)
        .allowed_mentions(no_mentions());
    if row.has_gif() {
        if let Some(gif) = store::get_greeting_gif(pool, guild_id, kind.as_str()).await? {
            reply = reply.attachment(service::build_attachment(kind, &gif));
        }
    }
    ctx.send(reply).await?;
    Ok(())
}

/// Configure or preview the welcome message with an optional custom GIF
#[poise::command(
    slash_command,
    rename = "welcome",
    guild_only,
    subcommand_required,
    subcommands("welcome_config", "welcome_preview")
)]
pub async fn welcome_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Set the welcome channel, message, GIF, color or enabled state
#[poise::command(
    slash_command,
    guild_only,
    rename = "config",
    required_permissions = "MANAGE_GUILD"
)]
#[allow(clippy::too_many_arguments)]
pub async fn welcome_config(
    ctx: Context<'_>,
    #[description = "Channel that receives welcome messages"] channel: Option<GuildChannel>,
    #[description = "Template: {user} {name} {username} {server} {count}"]
    #[max_length = 1500]
    message: Option<String>,
    #[description = "Custom GIF shown in the welcome embed (max 8 MB)"] gif: Option<Attachment>,
    #[description = "Embed accent: #RRGGBB or brand, green, red, yellow, blue, pink"]
    #[max_length = 16]
    color: Option<String>,
    #[description = "Turn welcome messages on or off"] enabled: Option<bool>,
    #[description = "Remove the stored custom GIF"] remove_gif: Option<bool>,
) -> Result<(), Error> {
    configure(
        ctx,
        GreetingKind::Welcome,
        channel,
        message,
        gif,
        color,
        enabled,
        remove_gif,
    )
    .await
}

/// Preview the current welcome message privately
#[poise::command(
    slash_command,
    guild_only,
    rename = "preview",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn welcome_preview(ctx: Context<'_>) -> Result<(), Error> {
    preview(ctx, GreetingKind::Welcome).await
}

/// Configure or preview the goodbye message with an optional custom GIF
#[poise::command(
    slash_command,
    rename = "goodbye",
    guild_only,
    subcommand_required,
    subcommands("goodbye_config", "goodbye_preview")
)]
pub async fn goodbye_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Set the goodbye channel, message, GIF, color or enabled state
#[poise::command(
    slash_command,
    guild_only,
    rename = "config",
    required_permissions = "MANAGE_GUILD"
)]
#[allow(clippy::too_many_arguments)]
pub async fn goodbye_config(
    ctx: Context<'_>,
    #[description = "Channel that receives goodbye messages"] channel: Option<GuildChannel>,
    #[description = "Template: {user} {name} {username} {server} {count}"]
    #[max_length = 1500]
    message: Option<String>,
    #[description = "Custom GIF shown in the goodbye embed (max 8 MB)"] gif: Option<Attachment>,
    #[description = "Embed accent: #RRGGBB or brand, green, red, yellow, blue, pink"]
    #[max_length = 16]
    color: Option<String>,
    #[description = "Turn goodbye messages on or off"] enabled: Option<bool>,
    #[description = "Remove the stored custom GIF"] remove_gif: Option<bool>,
) -> Result<(), Error> {
    configure(
        ctx,
        GreetingKind::Goodbye,
        channel,
        message,
        gif,
        color,
        enabled,
        remove_gif,
    )
    .await
}

/// Preview the current goodbye message privately
#[poise::command(
    slash_command,
    guild_only,
    rename = "preview",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn goodbye_preview(ctx: Context<'_>) -> Result<(), Error> {
    preview(ctx, GreetingKind::Goodbye).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_options_use_palette_and_hex() {
        assert_eq!(parse_color_option(None).unwrap(), None);
        assert_eq!(parse_color_option(Some("green")).unwrap(), Some(0x22C55E));
        assert_eq!(parse_color_option(Some("#123456")).unwrap(), Some(0x123456));
        assert!(parse_color_option(Some("nope")).is_err());
    }
}
