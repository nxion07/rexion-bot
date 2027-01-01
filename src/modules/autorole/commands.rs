//! Slash commands for auto roles: `/autorole config` and `/autorole status`.

use poise::serenity_prelude as serenity;
use serenity::{Permissions, Role};

use crate::core::permissions::{
    bot_member, cached_guild, guild_id_of, require_user_permission, top_position,
};
use crate::core::responder;
use crate::db::autorole as store;
use crate::db::models::AutoroleSettings;
use crate::modules::autorole::service::is_role_assignable;
use crate::{Context, Error};

const MANAGE_ROLES_LABEL: &str = "Manage Roles";

fn on_off(value: bool) -> &'static str {
    if value {
        "Yes"
    } else {
        "No"
    }
}

fn role_label(role_id: Option<&str>) -> String {
    role_id
        .map(|id| format!("<@&{id}>"))
        .unwrap_or_else(|| "Not set".to_owned())
}

fn validate_role(ctx: Context<'_>, role: &Role) -> Result<(), Error> {
    let guild = cached_guild(ctx)?;
    let bot = bot_member(ctx)?;
    let bot_top = top_position(&guild, &bot);
    let is_everyone = role.id.get() == guild.id.get();
    is_role_assignable(role.position, role.managed, is_everyone, bot_top).map_err(Error::Usage)
}

fn summary(row: &AutoroleSettings) -> String {
    format!(
        "**New members:** {}\n**New bots:** {}\n**Enabled:** {}",
        role_label(row.member_role_id.as_deref()),
        role_label(row.bot_role_id.as_deref()),
        on_off(row.is_enabled())
    )
}

/// Automatically give roles to new members and bots
#[poise::command(
    slash_command,
    rename = "autorole",
    guild_only,
    subcommand_required,
    subcommands("autorole_config", "autorole_status")
)]
pub async fn autorole_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Set the auto role for new members, new bots, or turn auto roles on/off
#[poise::command(
    slash_command,
    guild_only,
    rename = "config",
    required_permissions = "MANAGE_ROLES"
)]
pub async fn autorole_config(
    ctx: Context<'_>,
    #[description = "Role given to new human members"] member_role: Option<Role>,
    #[description = "Role given to new bots"] bot_role: Option<Role>,
    #[description = "Turn auto roles on or off"] enabled: Option<bool>,
    #[description = "Remove the human member auto role"] clear_member: Option<bool>,
    #[description = "Remove the bot auto role"] clear_bot: Option<bool>,
) -> Result<(), Error> {
    require_user_permission(ctx, Permissions::MANAGE_ROLES, MANAGE_ROLES_LABEL).await?;

    if member_role.is_none()
        && bot_role.is_none()
        && enabled.is_none()
        && clear_member.is_none()
        && clear_bot.is_none()
    {
        return Err(Error::Usage(
            "Provide at least one of member_role, bot_role, enabled, clear_member or clear_bot."
                .to_owned(),
        ));
    }
    if member_role.is_some() && clear_member == Some(true) {
        return Err(Error::Usage(
            "Pass either member_role or clear_member, not both.".to_owned(),
        ));
    }
    if bot_role.is_some() && clear_bot == Some(true) {
        return Err(Error::Usage(
            "Pass either bot_role or clear_bot, not both.".to_owned(),
        ));
    }
    if let Some(role) = member_role.as_ref() {
        validate_role(ctx, role)?;
    }
    if let Some(role) = bot_role.as_ref() {
        validate_role(ctx, role)?;
    }

    ctx.defer_ephemeral().await?;
    let guild_id = guild_id_of(ctx)?;
    let pool = &ctx.data().pool;
    let mut row = store::ensure_autorole(pool, guild_id).await?;

    if let Some(role) = member_role.as_ref() {
        row.member_role_id = Some(role.id.get().to_string());
    }
    if let Some(role) = bot_role.as_ref() {
        row.bot_role_id = Some(role.id.get().to_string());
    }
    if clear_member == Some(true) {
        row.member_role_id = None;
    }
    if clear_bot == Some(true) {
        row.bot_role_id = None;
    }
    if let Some(value) = enabled {
        row.enabled = i64::from(value);
    }
    store::save_autorole(pool, &row).await?;

    let embed = responder::ok_embed("Auto role updated", summary(&row)).footer(
        serenity::CreateEmbedFooter::new(
            "I need Manage Roles and my highest role must sit above each auto role.",
        ),
    );
    responder::reply_ephemeral(ctx, embed).await
}

/// Show the current auto role configuration
#[poise::command(slash_command, guild_only, rename = "status")]
pub async fn autorole_status(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer_ephemeral().await?;
    let guild_id = guild_id_of(ctx)?;
    let row = store::ensure_autorole(&ctx.data().pool, guild_id).await?;
    let embed = responder::embed("Auto role status", summary(&row), responder::COLOR_BRAND).footer(
        serenity::CreateEmbedFooter::new(
            "New human members receive the member role; new bots receive the bot role.",
        ),
    );
    responder::reply_ephemeral(ctx, embed).await
}
