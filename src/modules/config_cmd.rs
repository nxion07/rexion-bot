//! `/config` — per-guild module toggles, log channels and DM preference.

use poise::serenity_prelude as serenity;
use serenity::{ChannelType, Permissions};

use crate::core::module::{LogSlot, Module};
use crate::core::permissions::{guild_id_of, require_user_permission};
use crate::core::responder;
use crate::db::settings;
use crate::{Context, Error};

const MANAGE_GUILD_LABEL: &str = "Manage Server";

/// Configure REXION Bot for this server
#[poise::command(
    slash_command,
    guild_only,
    subcommand_required,
    default_member_permissions = "MANAGE_GUILD",
    subcommands("show", "module", "logs", "dm")
)]
pub async fn config(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Show the bot configuration for this server
#[poise::command(slash_command, guild_only)]
pub async fn show(ctx: Context<'_>) -> Result<(), Error> {
    require_user_permission(ctx, Permissions::MANAGE_GUILD, MANAGE_GUILD_LABEL).await?;
    ctx.defer_ephemeral().await?;

    let guild_id = guild_id_of(ctx)?;
    let pool = &ctx.data().pool;
    let guild_settings = settings::get_guild_settings(pool, guild_id).await?;
    let states = settings::module_states(pool, guild_id).await?;

    let modules = states
        .iter()
        .map(|(module, enabled)| {
            let state = if *enabled { "Enabled" } else { "Disabled" };
            format!("**{}** — {state}\n{}", module.title(), module.description())
        })
        .collect::<Vec<_>>()
        .join("\n");

    let channel_label = |channel: Option<serenity::ChannelId>| {
        channel
            .map(|id| format!("<#{id}>"))
            .unwrap_or_else(|| "Not set".to_owned())
    };
    let logs = format!(
        "**Moderation:** {}\n**Messages:** {}\n**Members:** {}\n**Joins/leaves:** {}",
        channel_label(guild_settings.mod_log_channel),
        channel_label(guild_settings.message_log_channel),
        channel_label(guild_settings.member_log_channel),
        channel_label(guild_settings.join_log_channel),
    );
    let dm_state = if guild_settings.dm_on_action {
        "Enabled — members receive a DM with the reason when moderated"
    } else {
        "Disabled"
    };

    let embed = responder::embed(
        "Server Configuration",
        "Module switches, log channels and DM behaviour for this server.",
        responder::COLOR_BRAND,
    )
    .field("Modules", modules, false)
    .field("Log channels", logs, false)
    .field("DM on moderation", dm_state, false);

    responder::reply_ephemeral(ctx, embed).await
}

/// Enable or disable a feature module for this server
#[poise::command(slash_command, guild_only)]
pub async fn module(
    ctx: Context<'_>,
    #[description = "Module to change"] name: Module,
    #[description = "Enable or disable the module"] enabled: bool,
) -> Result<(), Error> {
    require_user_permission(ctx, Permissions::MANAGE_GUILD, MANAGE_GUILD_LABEL).await?;
    ctx.defer_ephemeral().await?;

    let guild_id = guild_id_of(ctx)?;
    settings::set_module_enabled(&ctx.data().pool, guild_id, name, enabled).await?;

    let embed = if enabled {
        responder::ok_embed(
            "Module updated",
            format!(
                "**{}** is now **enabled**.\n{}",
                name.title(),
                name.description()
            ),
        )
    } else {
        responder::warn_embed(
            "Module updated",
            format!(
                "**{}** is now **disabled**. Its commands will reply that the module is off until you enable it again.",
                name.title()
            ),
        )
    };
    responder::reply_ephemeral(ctx, embed).await
}

/// Set or clear a log channel (omit the channel to clear it)
#[poise::command(slash_command, guild_only)]
pub async fn logs(
    ctx: Context<'_>,
    #[description = "Which log to configure"] kind: LogSlot,
    #[description = "Text channel for this log (omit to clear)"] channel: Option<
        serenity::ChannelId,
    >,
) -> Result<(), Error> {
    require_user_permission(ctx, Permissions::MANAGE_GUILD, MANAGE_GUILD_LABEL).await?;
    ctx.defer_ephemeral().await?;

    let guild_id = guild_id_of(ctx)?;
    if let Some(channel_id) = channel {
        let guild = ctx.guild().ok_or_else(|| {
            Error::Other("the server is not cached yet; try again in a moment".to_owned())
        })?;
        let Some(target) = guild.channels.get(&channel_id) else {
            return Err(Error::Usage(
                "That channel does not belong to this server.".to_owned(),
            ));
        };
        if !matches!(target.kind, ChannelType::Text | ChannelType::News) {
            return Err(Error::Usage(
                "Log channels must be regular text channels.".to_owned(),
            ));
        }
    }

    settings::set_log_channel(&ctx.data().pool, guild_id, kind, channel).await?;

    let embed = match channel {
        Some(id) => responder::ok_embed(
            "Log channel updated",
            format!("**{}** will now be sent to <#{id}>.", kind.title()),
        ),
        None => responder::ok_embed(
            "Log channel cleared",
            format!("**{}** is no longer being sent.", kind.title()),
        ),
    };
    responder::reply_ephemeral(ctx, embed).await
}

/// Enable or disable DM notices for moderation actions
#[poise::command(slash_command, guild_only)]
pub async fn dm(
    ctx: Context<'_>,
    #[description = "DM members the reason when they are moderated"] enabled: bool,
) -> Result<(), Error> {
    require_user_permission(ctx, Permissions::MANAGE_GUILD, MANAGE_GUILD_LABEL).await?;
    ctx.defer_ephemeral().await?;

    let guild_id = guild_id_of(ctx)?;
    settings::set_dm_on_action(&ctx.data().pool, guild_id, enabled).await?;

    let body = if enabled {
        "Members will be DMed the reason when moderation actions are taken against them."
    } else {
        "Moderation actions will no longer send DMs. Reasons are still recorded on each case."
    };
    responder::reply_ephemeral(ctx, responder::ok_embed("DM setting updated", body)).await
}
