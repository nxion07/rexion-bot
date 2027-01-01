//! Storage for per-guild auto roles assigned on member join.

use poise::serenity_prelude::GuildId;
use sqlx::SqlitePool;

use crate::core::duration::now_db;
use crate::db::models::AutoroleSettings;
use crate::db::settings;

/// Loads the auto-role row, creating a disabled-by-absence default when missing.
pub async fn ensure_autorole(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<AutoroleSettings, sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    sqlx::query(
        "INSERT INTO autorole_settings (guild_id, updated_at) VALUES (?, ?) \
         ON CONFLICT(guild_id) DO NOTHING",
    )
    .bind(guild_id.get().to_string())
    .bind(now_db())
    .execute(pool)
    .await?;
    get_autorole(pool, guild_id)
        .await?
        .ok_or(sqlx::Error::RowNotFound)
}

/// Loads the auto-role row for a guild, if configured.
pub async fn get_autorole(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<Option<AutoroleSettings>, sqlx::Error> {
    sqlx::query_as(
        "SELECT guild_id, member_role_id, bot_role_id, enabled, updated_at \
         FROM autorole_settings WHERE guild_id = ?",
    )
    .bind(guild_id.get().to_string())
    .fetch_optional(pool)
    .await
}

/// Persists both role ids and the enabled switch.
pub async fn save_autorole(pool: &SqlitePool, row: &AutoroleSettings) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE autorole_settings SET member_role_id = ?, bot_role_id = ?, enabled = ?, \
             updated_at = ? WHERE guild_id = ?",
    )
    .bind(&row.member_role_id)
    .bind(&row.bot_role_id)
    .bind(row.enabled)
    .bind(now_db())
    .bind(&row.guild_id)
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[tokio::test]
    async fn autorole_settings_round_trip() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(502);

        assert!(get_autorole(&pool, guild).await.expect("missing").is_none());
        let mut row = ensure_autorole(&pool, guild).await.expect("ensure");
        assert_eq!(row.member_role_id, None);
        assert_eq!(row.bot_role_id, None);
        assert!(row.is_enabled());

        row.member_role_id = Some("700".to_owned());
        row.bot_role_id = Some("701".to_owned());
        row.enabled = 0;
        save_autorole(&pool, &row).await.expect("save");

        let stored = get_autorole(&pool, guild)
            .await
            .expect("load")
            .expect("row");
        assert_eq!(stored.member_role_id.as_deref(), Some("700"));
        assert_eq!(stored.bot_role_id.as_deref(), Some("701"));
        assert!(!stored.is_enabled());
    }
}
