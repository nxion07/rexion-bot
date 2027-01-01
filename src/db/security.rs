//! Security & backup storage: anti-nuke settings, whitelist, incidents and server backups.

use chrono::{DateTime, Utc};
use poise::serenity_prelude::{GuildId, UserId};
use sqlx::SqlitePool;

use crate::core::duration::{now_db, to_db};
use crate::db::models::{SecurityIncident, SecuritySettings, SecurityWhitelistEntry, ServerBackup};
use crate::db::settings;

// SQLx 0.9 requires `&'static str` queries, so the column list is composed at compile time.
macro_rules! select_settings {
    () => {
        "SELECT guild_id, antinuke_enabled, window_secs, channel_delete_limit, \
                role_delete_limit, ban_limit, kick_limit, lockdown, lockdown_until, \
                lockdown_state_json, backup_interval_hours, updated_at \
         FROM security_settings WHERE guild_id = ?"
    };
}

/// Fields required to record an anti-nuke incident.
#[derive(Debug, Clone)]
pub struct NewIncident<'a> {
    pub guild_id: GuildId,
    pub executor_id: UserId,
    pub executor_tag: &'a str,
    pub action: &'a str,
    pub triggers: i64,
    pub roles_removed: i64,
    pub detail: &'a str,
}

/// Fields required to store a server backup.
#[derive(Debug, Clone)]
pub struct NewBackup<'a> {
    pub guild_id: GuildId,
    pub name: &'a str,
    pub kind: &'a str,
    pub snapshot_json: &'a str,
    pub roles_count: i64,
    pub channels_count: i64,
    pub created_by: &'a str,
}

/// Loads the guild's security settings, creating the default row on first use.
pub async fn get_settings(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<SecuritySettings, sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    let id = guild_id.get().to_string();
    sqlx::query(
        "INSERT INTO security_settings (guild_id, updated_at) VALUES (?, ?) \
         ON CONFLICT(guild_id) DO NOTHING",
    )
    .bind(&id)
    .bind(now_db())
    .execute(pool)
    .await?;

    sqlx::query_as(select_settings!())
        .bind(&id)
        .fetch_one(pool)
        .await
}

pub async fn set_antinuke(
    pool: &SqlitePool,
    guild_id: GuildId,
    enabled: bool,
) -> Result<(), sqlx::Error> {
    get_settings(pool, guild_id).await?;
    sqlx::query(
        "UPDATE security_settings SET antinuke_enabled = ?, updated_at = ? WHERE guild_id = ?",
    )
    .bind(i64::from(enabled))
    .bind(now_db())
    .bind(guild_id.get().to_string())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn set_limits(
    pool: &SqlitePool,
    guild_id: GuildId,
    window_secs: i64,
    channel_delete_limit: i64,
    role_delete_limit: i64,
    ban_limit: i64,
    kick_limit: i64,
) -> Result<(), sqlx::Error> {
    get_settings(pool, guild_id).await?;
    sqlx::query(
        "UPDATE security_settings \
         SET window_secs = ?, channel_delete_limit = ?, role_delete_limit = ?, \
             ban_limit = ?, kick_limit = ?, updated_at = ? \
         WHERE guild_id = ?",
    )
    .bind(window_secs)
    .bind(channel_delete_limit)
    .bind(role_delete_limit)
    .bind(ban_limit)
    .bind(kick_limit)
    .bind(now_db())
    .bind(guild_id.get().to_string())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn set_backup_interval(
    pool: &SqlitePool,
    guild_id: GuildId,
    hours: i64,
) -> Result<(), sqlx::Error> {
    get_settings(pool, guild_id).await?;
    sqlx::query(
        "UPDATE security_settings SET backup_interval_hours = ?, updated_at = ? WHERE guild_id = ?",
    )
    .bind(hours)
    .bind(now_db())
    .bind(guild_id.get().to_string())
    .execute(pool)
    .await?;
    Ok(())
}

/// Marks the guild lockdown active until `until` and stores the pre-lockdown overwrite state.
pub async fn set_lockdown(
    pool: &SqlitePool,
    guild_id: GuildId,
    until: DateTime<Utc>,
    state_json: &str,
) -> Result<(), sqlx::Error> {
    get_settings(pool, guild_id).await?;
    sqlx::query(
        "UPDATE security_settings \
         SET lockdown = 1, lockdown_until = ?, lockdown_state_json = ?, updated_at = ? \
         WHERE guild_id = ?",
    )
    .bind(to_db(until))
    .bind(state_json)
    .bind(now_db())
    .bind(guild_id.get().to_string())
    .execute(pool)
    .await?;
    Ok(())
}

/// Clears the guild lockdown flags and stored overwrite state.
pub async fn clear_lockdown(pool: &SqlitePool, guild_id: GuildId) -> Result<(), sqlx::Error> {
    get_settings(pool, guild_id).await?;
    sqlx::query(
        "UPDATE security_settings \
         SET lockdown = 0, lockdown_until = NULL, lockdown_state_json = NULL, updated_at = ? \
         WHERE guild_id = ?",
    )
    .bind(now_db())
    .bind(guild_id.get().to_string())
    .execute(pool)
    .await?;
    Ok(())
}

/// Returns `true` when `user_id` is on the guild's anti-nuke whitelist.
pub async fn is_whitelisted(
    pool: &SqlitePool,
    guild_id: GuildId,
    user_id: UserId,
) -> Result<bool, sqlx::Error> {
    let row: Option<(i64,)> =
        sqlx::query_as("SELECT 1 FROM security_whitelist WHERE guild_id = ? AND user_id = ?")
            .bind(guild_id.get().to_string())
            .bind(user_id.get().to_string())
            .fetch_optional(pool)
            .await?;
    Ok(row.is_some())
}

/// Adds a user to the whitelist. Returns `false` when they were already listed.
pub async fn add_whitelist(
    pool: &SqlitePool,
    guild_id: GuildId,
    user_id: UserId,
    added_by: UserId,
) -> Result<bool, sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    let result = sqlx::query(
        "INSERT INTO security_whitelist (guild_id, user_id, added_by, created_at) \
         VALUES (?, ?, ?, ?) ON CONFLICT(guild_id, user_id) DO NOTHING",
    )
    .bind(guild_id.get().to_string())
    .bind(user_id.get().to_string())
    .bind(added_by.get().to_string())
    .bind(now_db())
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Removes a user from the whitelist. Returns `false` when they were not listed.
pub async fn remove_whitelist(
    pool: &SqlitePool,
    guild_id: GuildId,
    user_id: UserId,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM security_whitelist WHERE guild_id = ? AND user_id = ?")
        .bind(guild_id.get().to_string())
        .bind(user_id.get().to_string())
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Whitelisted users, oldest entry first. Capped at 200 rows.
pub async fn list_whitelist(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<Vec<SecurityWhitelistEntry>, sqlx::Error> {
    sqlx::query_as(
        "SELECT guild_id, user_id, added_by, created_at FROM security_whitelist \
         WHERE guild_id = ? ORDER BY created_at ASC, user_id ASC LIMIT 200",
    )
    .bind(guild_id.get().to_string())
    .fetch_all(pool)
    .await
}

pub async fn count_whitelist(pool: &SqlitePool, guild_id: GuildId) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COUNT(*) FROM security_whitelist WHERE guild_id = ?")
        .bind(guild_id.get().to_string())
        .fetch_one(pool)
        .await
}

/// Records an anti-nuke incident and returns its id.
pub async fn insert_incident(pool: &SqlitePool, new: &NewIncident<'_>) -> Result<i64, sqlx::Error> {
    settings::ensure_guild(pool, new.guild_id).await?;
    let result = sqlx::query(
        "INSERT INTO security_incidents \
             (guild_id, executor_id, executor_tag, action, triggers, roles_removed, detail, \
              created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(new.guild_id.get().to_string())
    .bind(new.executor_id.get().to_string())
    .bind(new.executor_tag)
    .bind(new.action)
    .bind(new.triggers)
    .bind(new.roles_removed)
    .bind(new.detail)
    .bind(now_db())
    .execute(pool)
    .await?;
    Ok(result.last_insert_rowid())
}

/// Newest incidents first, capped at `limit` (1-100).
pub async fn list_incidents(
    pool: &SqlitePool,
    guild_id: GuildId,
    limit: i64,
) -> Result<Vec<SecurityIncident>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, guild_id, executor_id, executor_tag, action, triggers, roles_removed, \
                detail, created_at \
         FROM security_incidents WHERE guild_id = ? ORDER BY id DESC LIMIT ?",
    )
    .bind(guild_id.get().to_string())
    .bind(limit.clamp(1, 100))
    .fetch_all(pool)
    .await
}

pub async fn count_incidents(pool: &SqlitePool, guild_id: GuildId) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COUNT(*) FROM security_incidents WHERE guild_id = ?")
        .bind(guild_id.get().to_string())
        .fetch_one(pool)
        .await
}

/// Stores a server backup snapshot and returns its id.
pub async fn insert_backup(pool: &SqlitePool, new: &NewBackup<'_>) -> Result<i64, sqlx::Error> {
    settings::ensure_guild(pool, new.guild_id).await?;
    let result = sqlx::query(
        "INSERT INTO server_backups \
             (guild_id, name, kind, snapshot_json, roles_count, channels_count, created_by, \
              created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(new.guild_id.get().to_string())
    .bind(new.name)
    .bind(new.kind)
    .bind(new.snapshot_json)
    .bind(new.roles_count)
    .bind(new.channels_count)
    .bind(new.created_by)
    .bind(now_db())
    .execute(pool)
    .await?;
    Ok(result.last_insert_rowid())
}

pub async fn get_backup(
    pool: &SqlitePool,
    guild_id: GuildId,
    id: i64,
) -> Result<Option<ServerBackup>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, guild_id, name, kind, snapshot_json, roles_count, channels_count, \
                created_by, created_at \
         FROM server_backups WHERE id = ? AND guild_id = ?",
    )
    .bind(id)
    .bind(guild_id.get().to_string())
    .fetch_optional(pool)
    .await
}

/// Newest backups first, capped at `limit` (1-100).
pub async fn list_backups(
    pool: &SqlitePool,
    guild_id: GuildId,
    limit: i64,
) -> Result<Vec<ServerBackup>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, guild_id, name, kind, snapshot_json, roles_count, channels_count, \
                created_by, created_at \
         FROM server_backups WHERE guild_id = ? ORDER BY id DESC LIMIT ?",
    )
    .bind(guild_id.get().to_string())
    .bind(limit.clamp(1, 100))
    .fetch_all(pool)
    .await
}

/// Deletes a backup owned by the guild. Returns `false` when no row matched.
pub async fn delete_backup(
    pool: &SqlitePool,
    guild_id: GuildId,
    id: i64,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM server_backups WHERE id = ? AND guild_id = ?")
        .bind(id)
        .bind(guild_id.get().to_string())
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn count_backups(pool: &SqlitePool, guild_id: GuildId) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COUNT(*) FROM server_backups WHERE guild_id = ?")
        .bind(guild_id.get().to_string())
        .fetch_one(pool)
        .await
}

/// Keeps only the newest `keep` backups for a guild and deletes the rest.
pub async fn prune_backups(
    pool: &SqlitePool,
    guild_id: GuildId,
    keep: i64,
) -> Result<u64, sqlx::Error> {
    let keep = keep.max(1);
    let id = guild_id.get().to_string();
    let result = sqlx::query(
        "DELETE FROM server_backups \
         WHERE guild_id = ? AND id NOT IN ( \
             SELECT id FROM server_backups WHERE guild_id = ? ORDER BY id DESC LIMIT ? \
         )",
    )
    .bind(&id)
    .bind(&id)
    .bind(keep)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[tokio::test]
    async fn settings_defaults_and_updates_persist() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(10);

        let settings = get_settings(&pool, guild).await.expect("defaults");
        assert!(!settings.antinuke_on());
        assert!(!settings.lockdown_on());
        assert_eq!(settings.window_secs, 60);
        assert_eq!(settings.channel_delete_limit, 3);
        assert_eq!(settings.role_delete_limit, 3);
        assert_eq!(settings.ban_limit, 5);
        assert_eq!(settings.kick_limit, 5);
        assert_eq!(settings.backup_interval_hours, 0);
        assert!(settings.lockdown_until.is_none());
        assert!(settings.lockdown_state_json.is_none());

        set_antinuke(&pool, guild, true).await.expect("antinuke");
        set_limits(&pool, guild, 30, 2, 2, 4, 6)
            .await
            .expect("limits");
        set_backup_interval(&pool, guild, 24)
            .await
            .expect("interval");

        let settings = get_settings(&pool, guild).await.expect("reload");
        assert!(settings.antinuke_on());
        assert_eq!(settings.window_secs, 30);
        assert_eq!(settings.channel_delete_limit, 2);
        assert_eq!(settings.role_delete_limit, 2);
        assert_eq!(settings.ban_limit, 4);
        assert_eq!(settings.kick_limit, 6);
        assert_eq!(settings.backup_interval_hours, 24);
    }

    #[tokio::test]
    async fn lockdown_state_round_trips_and_clears() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(11);
        get_settings(&pool, guild).await.expect("ensure row");

        let until = Utc::now() + chrono::TimeDelta::minutes(30);
        let state = r#"{"123":{"present":true,"allow":0,"deny":2048}}"#;
        set_lockdown(&pool, guild, until, state).await.expect("set");

        let settings = get_settings(&pool, guild).await.expect("reload");
        assert!(settings.lockdown_on());
        // Storage uses whole-second UTC timestamps, matching the scheduler format.
        assert_eq!(
            settings.lockdown_until_ts().map(|ts| ts.timestamp()),
            Some(until.timestamp())
        );
        assert_eq!(settings.lockdown_state_json.as_deref(), Some(state));

        clear_lockdown(&pool, guild).await.expect("clear");
        let settings = get_settings(&pool, guild).await.expect("reload");
        assert!(!settings.lockdown_on());
        assert!(settings.lockdown_until.is_none());
        assert!(settings.lockdown_state_json.is_none());
    }

    #[tokio::test]
    async fn whitelist_is_idempotent_and_scoped() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(12);
        let other = GuildId::new(13);
        let user = UserId::new(500);
        let admin = UserId::new(501);

        assert!(!is_whitelisted(&pool, guild, user).await.unwrap());
        assert!(add_whitelist(&pool, guild, user, admin).await.unwrap());
        assert!(!add_whitelist(&pool, guild, user, admin).await.unwrap());
        assert!(is_whitelisted(&pool, guild, user).await.unwrap());
        assert!(!is_whitelisted(&pool, other, user).await.unwrap());
        assert_eq!(count_whitelist(&pool, guild).await.unwrap(), 1);

        let entries = list_whitelist(&pool, guild).await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].user_id, "500");
        assert_eq!(entries[0].added_by, "501");

        assert!(remove_whitelist(&pool, guild, user).await.unwrap());
        assert!(!remove_whitelist(&pool, guild, user).await.unwrap());
        assert!(!is_whitelisted(&pool, guild, user).await.unwrap());
    }

    #[tokio::test]
    async fn incidents_are_newest_first() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(14);
        let other = GuildId::new(15);

        let base = NewIncident {
            guild_id: guild,
            executor_id: UserId::new(42),
            executor_tag: "nuker",
            action: "channel_delete",
            triggers: 3,
            roles_removed: 1,
            detail: "Removed roles: Admin",
        };
        insert_incident(&pool, &base).await.expect("first");
        let second = NewIncident {
            action: "ban",
            triggers: 5,
            ..base
        };
        insert_incident(&pool, &second).await.expect("second");
        let other_incident = NewIncident {
            guild_id: other,
            ..base
        };
        insert_incident(&pool, &other_incident)
            .await
            .expect("other");

        assert_eq!(count_incidents(&pool, guild).await.unwrap(), 2);
        let rows = list_incidents(&pool, guild, 10).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].action, "ban");
        assert_eq!(rows[0].triggers, 5);
        assert_eq!(rows[0].executor_id, "42");
        assert_eq!(rows[1].action, "channel_delete");
        assert_eq!(rows[1].detail, "Removed roles: Admin");
        assert_eq!(list_incidents(&pool, guild, 1).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn backups_can_be_stored_listed_deleted_and_pruned() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(16);
        let other = GuildId::new(17);

        let mut ids = Vec::new();
        for index in 0..4 {
            let name = format!("Backup {index}");
            let new = NewBackup {
                guild_id: guild,
                name: &name,
                kind: if index % 2 == 0 { "manual" } else { "auto" },
                snapshot_json: r#"{"version":1}"#,
                roles_count: 5,
                channels_count: 9,
                created_by: "100",
            };
            ids.push(insert_backup(&pool, &new).await.expect("insert"));
        }
        let other_backup = NewBackup {
            guild_id: other,
            name: "Other",
            kind: "manual",
            snapshot_json: "{}",
            roles_count: 0,
            channels_count: 0,
            created_by: "100",
        };
        let other_id = insert_backup(&pool, &other_backup).await.expect("other");

        assert_eq!(count_backups(&pool, guild).await.unwrap(), 4);
        let listed = list_backups(&pool, guild, 10).await.unwrap();
        assert_eq!(listed.len(), 4);
        assert_eq!(listed[0].id, ids[3]);
        assert_eq!(listed[0].kind, "auto");

        let row = get_backup(&pool, guild, ids[0])
            .await
            .unwrap()
            .expect("row");
        assert_eq!(row.name, "Backup 0");
        assert_eq!(row.roles_count, 5);
        assert_eq!(row.channels_count, 9);
        assert!(row.created_at_ts().is_some());
        assert!(get_backup(&pool, other, ids[0]).await.unwrap().is_none());

        let pruned = prune_backups(&pool, guild, 2).await.expect("prune");
        assert_eq!(pruned, 2);
        let remaining = list_backups(&pool, guild, 10).await.unwrap();
        assert_eq!(remaining.len(), 2);
        assert_eq!(remaining[0].id, ids[3]);
        assert_eq!(remaining[1].id, ids[2]);
        assert_eq!(count_backups(&pool, other).await.unwrap(), 1);

        assert!(delete_backup(&pool, guild, ids[3]).await.unwrap());
        assert!(!delete_backup(&pool, guild, ids[3]).await.unwrap());
        assert!(!delete_backup(&pool, guild, other_id).await.unwrap());
        assert_eq!(count_backups(&pool, guild).await.unwrap(), 1);
    }
}
