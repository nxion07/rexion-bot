//! Auto-role delivery: assigns the configured member or bot role when a member joins.

use poise::serenity_prelude as serenity;
use serenity::{Cache, Http, Member, RoleId};
use sqlx::SqlitePool;

use crate::core::error::BotError;
use crate::core::module::Module;
use crate::core::permissions::top_position;
use crate::db::autorole as store;
use crate::db::models::AutoroleSettings;
use crate::db::settings;

/// Checks whether the bot may assign a role with these properties.
///
/// Discord requires the bot's highest role to sit strictly above the target role, and
/// integration-managed or `@everyone` roles can never be assigned manually.
pub fn is_role_assignable(
    role_position: u16,
    managed: bool,
    is_everyone: bool,
    bot_top: u16,
) -> Result<(), String> {
    if is_everyone {
        return Err("@everyone cannot be used as an auto role.".to_owned());
    }
    if managed {
        return Err("Integration-managed roles cannot be assigned manually.".to_owned());
    }
    if role_position >= bot_top {
        return Err(format!(
            "That role sits at or above my highest role (position {bot_top}). Move my role above it first."
        ));
    }
    Ok(())
}

fn configured_role_id(settings_row: &AutoroleSettings, is_bot: bool) -> Option<RoleId> {
    let raw = if is_bot {
        settings_row.bot_role_id.as_deref()
    } else {
        settings_row.member_role_id.as_deref()
    };
    raw.and_then(|value| value.parse::<u64>().ok())
        .map(RoleId::new)
}

/// Assigns the configured auto role to a joining member (human or bot).
///
/// Missing roles, hierarchy mismatches and Discord failures are logged and skipped so a
/// misconfigured role never blocks other join handlers.
pub async fn handle_member_join(
    http: &Http,
    cache: &Cache,
    pool: &SqlitePool,
    member: &Member,
) -> Result<(), BotError> {
    let guild_id = member.guild_id;
    if !settings::is_module_enabled(pool, guild_id, Module::Autorole).await? {
        return Ok(());
    }
    let Some(settings_row) = store::get_autorole(pool, guild_id).await? else {
        return Ok(());
    };
    if !settings_row.is_enabled() {
        return Ok(());
    }
    let Some(role_id) = configured_role_id(&settings_row, member.user.bot) else {
        return Ok(());
    };
    let (role_position, role_managed, is_everyone, bot_top) = {
        let Some(guild) = cache.guild(guild_id) else {
            tracing::warn!(guild_id = guild_id.get(), "autorole: guild is not cached");
            return Ok(());
        };
        let Some(role) = guild.roles.get(&role_id) else {
            tracing::warn!(
                guild_id = guild_id.get(),
                role_id = role_id.get(),
                "autorole: configured role no longer exists"
            );
            return Ok(());
        };
        let bot_id = cache.current_user().id;
        let Some(bot_member) = guild.members.get(&bot_id) else {
            tracing::warn!(
                guild_id = guild_id.get(),
                "autorole: bot member is not cached"
            );
            return Ok(());
        };
        (
            role.position,
            role.managed,
            role.id.get() == guild_id.get(),
            top_position(&guild, bot_member),
        )
    };
    if let Err(reason) = is_role_assignable(role_position, role_managed, is_everyone, bot_top) {
        tracing::warn!(
            guild_id = guild_id.get(),
            role_id = role_id.get(),
            %reason,
            "autorole: skipped role"
        );
        return Ok(());
    }
    if let Err(error) = member.add_role(http, role_id).await {
        tracing::warn!(
            %error,
            guild_id = guild_id.get(),
            user_id = member.user.id.get(),
            role_id = role_id.get(),
            "autorole: assigning role failed"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_policy_requires_role_below_bot() {
        assert_eq!(is_role_assignable(3, false, false, 5), Ok(()));
        assert!(is_role_assignable(5, false, false, 5).is_err());
        assert!(is_role_assignable(6, false, false, 5).is_err());
        assert!(is_role_assignable(0, false, true, 5).is_err());
        assert!(is_role_assignable(1, true, false, 5).is_err());
    }

    #[test]
    fn configured_role_respects_member_and_bot_kinds() {
        let row = AutoroleSettings {
            guild_id: "1".to_owned(),
            member_role_id: Some("10".to_owned()),
            bot_role_id: Some("20".to_owned()),
            enabled: 1,
            updated_at: String::new(),
        };
        assert_eq!(configured_role_id(&row, false), Some(RoleId::new(10)));
        assert_eq!(configured_role_id(&row, true), Some(RoleId::new(20)));
        let empty = AutoroleSettings {
            member_role_id: None,
            bot_role_id: None,
            ..row
        };
        assert_eq!(configured_role_id(&empty, false), None);
        assert_eq!(configured_role_id(&empty, true), None);
    }
}
