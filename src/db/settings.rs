//! Guild registry, module toggles and per-guild settings.

use poise::serenity_prelude::{ChannelId, GuildId};
use sqlx::SqlitePool;

use crate::core::duration::now_db;
use crate::core::module::{LogSlot, Module};
use crate::db::models::{GuildSettingsRow, ModuleSettingRow};

/// Registers a guild if it is not known yet. Safe to call repeatedly.
pub async fn ensure_guild(pool: &SqlitePool, guild_id: GuildId) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO guilds (guild_id, created_at) VALUES (?, ?) \
         ON CONFLICT(guild_id) DO NOTHING",
    )
    .bind(guild_id.get().to_string())
    .bind(now_db())
    .execute(pool)
    .await?;
    Ok(())
}

/// Returns whether `module` is enabled in this guild. Modules default to enabled.
pub async fn is_module_enabled(
    pool: &SqlitePool,
    guild_id: GuildId,
    module: Module,
) -> Result<bool, sqlx::Error> {
    let row: Option<(i64,)> =
        sqlx::query_as("SELECT enabled FROM module_settings WHERE guild_id = ? AND module = ?")
            .bind(guild_id.get().to_string())
            .bind(module.as_str())
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|(enabled,)| enabled != 0).unwrap_or(true))
}

/// Enables or disables a module for this guild.
pub async fn set_module_enabled(
    pool: &SqlitePool,
    guild_id: GuildId,
    module: Module,
    enabled: bool,
) -> Result<(), sqlx::Error> {
    ensure_guild(pool, guild_id).await?;
    sqlx::query(
        "INSERT INTO module_settings (guild_id, module, enabled, updated_at) \
         VALUES (?, ?, ?, ?) \
         ON CONFLICT(guild_id, module) \
         DO UPDATE SET enabled = excluded.enabled, updated_at = excluded.updated_at",
    )
    .bind(guild_id.get().to_string())
    .bind(module.as_str())
    .bind(if enabled { 1_i64 } else { 0_i64 })
    .bind(now_db())
    .execute(pool)
    .await?;
    Ok(())
}

/// Module states in display order, with defaults applied.
pub async fn module_states(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<Vec<(Module, bool)>, sqlx::Error> {
    let rows: Vec<ModuleSettingRow> = sqlx::query_as(
        "SELECT guild_id, module, enabled, updated_at FROM module_settings WHERE guild_id = ?",
    )
    .bind(guild_id.get().to_string())
    .fetch_all(pool)
    .await?;

    let states = Module::ALL
        .into_iter()
        .map(|module| {
            let enabled = rows
                .iter()
                .find(|row| row.module == module.as_str())
                .map(|row| row.enabled != 0)
                .unwrap_or(true);
            (module, enabled)
        })
        .collect();
    Ok(states)
}

/// Typed view of a guild's `guild_settings` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildSettings {
    pub mod_log_channel: Option<ChannelId>,
    pub message_log_channel: Option<ChannelId>,
    pub member_log_channel: Option<ChannelId>,
    pub join_log_channel: Option<ChannelId>,
    pub dm_on_action: bool,
}

impl GuildSettings {
    pub fn channel_for(&self, slot: LogSlot) -> Option<ChannelId> {
        match slot {
            LogSlot::Mod => self.mod_log_channel,
            LogSlot::Message => self.message_log_channel,
            LogSlot::Member => self.member_log_channel,
            LogSlot::Join => self.join_log_channel,
        }
    }
}

impl From<GuildSettingsRow> for GuildSettings {
    fn from(row: GuildSettingsRow) -> Self {
        Self {
            mod_log_channel: parse_channel(row.mod_log_channel.as_deref()),
            message_log_channel: parse_channel(row.message_log_channel.as_deref()),
            member_log_channel: parse_channel(row.member_log_channel.as_deref()),
            join_log_channel: parse_channel(row.join_log_channel.as_deref()),
            dm_on_action: row.dm_on_action != 0,
        }
    }
}

fn parse_channel(raw: Option<&str>) -> Option<ChannelId> {
    raw.and_then(|value| value.parse::<u64>().ok())
        .map(ChannelId::new)
}

/// Loads guild settings, creating the row with defaults if needed.
pub async fn get_guild_settings(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<GuildSettings, sqlx::Error> {
    ensure_guild(pool, guild_id).await?;
    sqlx::query(
        "INSERT INTO guild_settings (guild_id, dm_on_action, updated_at) VALUES (?, 1, ?) \
         ON CONFLICT(guild_id) DO NOTHING",
    )
    .bind(guild_id.get().to_string())
    .bind(now_db())
    .execute(pool)
    .await?;

    let row: GuildSettingsRow = sqlx::query_as(
        "SELECT guild_id, mod_log_channel, message_log_channel, member_log_channel, \
                join_log_channel, dm_on_action, updated_at \
         FROM guild_settings WHERE guild_id = ?",
    )
    .bind(guild_id.get().to_string())
    .fetch_one(pool)
    .await?;
    Ok(GuildSettings::from(row))
}

/// Sets or clears the log channel for one slot.
pub async fn set_log_channel(
    pool: &SqlitePool,
    guild_id: GuildId,
    slot: LogSlot,
    channel: Option<ChannelId>,
) -> Result<(), sqlx::Error> {
    get_guild_settings(pool, guild_id).await?;
    let sql = match slot {
        LogSlot::Mod => {
            "UPDATE guild_settings SET mod_log_channel = ?, updated_at = ? WHERE guild_id = ?"
        }
        LogSlot::Message => {
            "UPDATE guild_settings SET message_log_channel = ?, updated_at = ? WHERE guild_id = ?"
        }
        LogSlot::Member => {
            "UPDATE guild_settings SET member_log_channel = ?, updated_at = ? WHERE guild_id = ?"
        }
        LogSlot::Join => {
            "UPDATE guild_settings SET join_log_channel = ?, updated_at = ? WHERE guild_id = ?"
        }
    };
    sqlx::query(sql)
        .bind(channel.map(|id| id.get().to_string()))
        .bind(now_db())
        .bind(guild_id.get().to_string())
        .execute(pool)
        .await?;
    Ok(())
}

/// Replaces every editable guild setting (log channels and DM preference) in one statement.
pub async fn save_guild_settings(
    pool: &SqlitePool,
    guild_id: GuildId,
    settings: &GuildSettings,
) -> Result<(), sqlx::Error> {
    get_guild_settings(pool, guild_id).await?;
    sqlx::query(
        "UPDATE guild_settings SET mod_log_channel = ?, message_log_channel = ?, \
             member_log_channel = ?, join_log_channel = ?, dm_on_action = ?, updated_at = ? \
         WHERE guild_id = ?",
    )
    .bind(settings.mod_log_channel.map(|id| id.get().to_string()))
    .bind(settings.message_log_channel.map(|id| id.get().to_string()))
    .bind(settings.member_log_channel.map(|id| id.get().to_string()))
    .bind(settings.join_log_channel.map(|id| id.get().to_string()))
    .bind(if settings.dm_on_action { 1_i64 } else { 0_i64 })
    .bind(now_db())
    .bind(guild_id.get().to_string())
    .execute(pool)
    .await?;
    Ok(())
}

/// Toggles DM notifications for moderation actions.
pub async fn set_dm_on_action(
    pool: &SqlitePool,
    guild_id: GuildId,
    enabled: bool,
) -> Result<(), sqlx::Error> {
    get_guild_settings(pool, guild_id).await?;
    sqlx::query("UPDATE guild_settings SET dm_on_action = ?, updated_at = ? WHERE guild_id = ?")
        .bind(if enabled { 1_i64 } else { 0_i64 })
        .bind(now_db())
        .bind(guild_id.get().to_string())
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[tokio::test]
    async fn modules_default_on_and_toggle() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(100);

        assert!(is_module_enabled(&pool, guild, Module::Moderation)
            .await
            .expect("default"));
        set_module_enabled(&pool, guild, Module::Moderation, false)
            .await
            .expect("disable");
        assert!(!is_module_enabled(&pool, guild, Module::Moderation)
            .await
            .expect("disabled"));

        let states = module_states(&pool, guild).await.expect("states");
        assert_eq!(states.len(), Module::ALL.len());
        assert!(states
            .iter()
            .any(|(module, enabled)| *module == Module::Moderation && !*enabled));
        assert!(states
            .iter()
            .any(|(module, enabled)| *module == Module::Giveaways && *enabled));

        set_module_enabled(&pool, guild, Module::Moderation, true)
            .await
            .expect("enable");
        assert!(is_module_enabled(&pool, guild, Module::Moderation)
            .await
            .expect("enabled"));
    }

    #[tokio::test]
    async fn guild_settings_defaults_and_updates() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(200);
        let channel = ChannelId::new(300);

        let defaults = get_guild_settings(&pool, guild).await.expect("defaults");
        assert_eq!(defaults.mod_log_channel, None);
        assert_eq!(defaults.message_log_channel, None);
        assert_eq!(defaults.member_log_channel, None);
        assert_eq!(defaults.join_log_channel, None);
        assert!(defaults.dm_on_action);

        set_log_channel(&pool, guild, LogSlot::Mod, Some(channel))
            .await
            .expect("set log");
        set_dm_on_action(&pool, guild, false).await.expect("dm off");

        let updated = get_guild_settings(&pool, guild).await.expect("updated");
        assert_eq!(updated.mod_log_channel, Some(channel));
        assert_eq!(updated.channel_for(LogSlot::Mod), Some(channel));
        assert_eq!(updated.channel_for(LogSlot::Join), None);
        assert!(!updated.dm_on_action);

        set_log_channel(&pool, guild, LogSlot::Mod, None)
            .await
            .expect("clear log");
        let cleared = get_guild_settings(&pool, guild).await.expect("cleared");
        assert_eq!(cleared.mod_log_channel, None);
    }

    #[tokio::test]
    async fn ensure_guild_is_idempotent() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(400);
        ensure_guild(&pool, guild).await.expect("first");
        ensure_guild(&pool, guild).await.expect("second");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM guilds WHERE guild_id = ?")
            .bind("400")
            .fetch_one(&pool)
            .await
            .expect("count");
        assert_eq!(count, 1);
    }
}
