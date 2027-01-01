//! Storage for welcome / goodbye messages and their custom GIF bytes.

use poise::serenity_prelude::GuildId;
use sqlx::SqlitePool;

use crate::core::duration::now_db;
use crate::db::models::GreetingSettings;
use crate::db::settings;

/// Loads the greeting row for `kind` (`welcome` or `goodbye`), if it exists.
pub async fn get_greeting(
    pool: &SqlitePool,
    guild_id: GuildId,
    kind: &str,
) -> Result<Option<GreetingSettings>, sqlx::Error> {
    sqlx::query_as(
        "SELECT guild_id, kind, channel_id, message, color, enabled, \
                CASE WHEN gif_data IS NULL THEN 0 ELSE 1 END AS has_gif, updated_at \
         FROM greeting_settings WHERE guild_id = ? AND kind = ?",
    )
    .bind(guild_id.get().to_string())
    .bind(kind)
    .fetch_optional(pool)
    .await
}

/// Loads the greeting row, creating a default one when it does not exist yet.
pub async fn ensure_greeting(
    pool: &SqlitePool,
    guild_id: GuildId,
    kind: &str,
) -> Result<GreetingSettings, sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    sqlx::query(
        "INSERT INTO greeting_settings (guild_id, kind, updated_at) VALUES (?, ?, ?) \
         ON CONFLICT(guild_id, kind) DO NOTHING",
    )
    .bind(guild_id.get().to_string())
    .bind(kind)
    .bind(now_db())
    .execute(pool)
    .await?;
    get_greeting(pool, guild_id, kind)
        .await?
        .ok_or(sqlx::Error::RowNotFound)
}

/// Persists channel, template, color and enabled state for an existing greeting row.
pub async fn save_greeting(pool: &SqlitePool, row: &GreetingSettings) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE greeting_settings SET channel_id = ?, message = ?, color = ?, enabled = ?, \
             updated_at = ? WHERE guild_id = ? AND kind = ?",
    )
    .bind(&row.channel_id)
    .bind(&row.message)
    .bind(row.color)
    .bind(row.enabled)
    .bind(now_db())
    .bind(&row.guild_id)
    .bind(&row.kind)
    .execute(pool)
    .await?;
    Ok(())
}

/// Stores or clears the custom GIF bytes for a greeting row, creating it if needed.
pub async fn set_greeting_gif(
    pool: &SqlitePool,
    guild_id: GuildId,
    kind: &str,
    data: Option<&[u8]>,
) -> Result<(), sqlx::Error> {
    ensure_greeting(pool, guild_id, kind).await?;
    sqlx::query(
        "UPDATE greeting_settings SET gif_data = ?, updated_at = ? WHERE guild_id = ? AND kind = ?",
    )
    .bind(data)
    .bind(now_db())
    .bind(guild_id.get().to_string())
    .bind(kind)
    .execute(pool)
    .await?;
    Ok(())
}

/// Loads the stored custom GIF bytes for a greeting row.
pub async fn get_greeting_gif(
    pool: &SqlitePool,
    guild_id: GuildId,
    kind: &str,
) -> Result<Option<Vec<u8>>, sqlx::Error> {
    let row: Option<(Option<Vec<u8>>,)> =
        sqlx::query_as("SELECT gif_data FROM greeting_settings WHERE guild_id = ? AND kind = ?")
            .bind(guild_id.get().to_string())
            .bind(kind)
            .fetch_optional(pool)
            .await?;
    Ok(row.and_then(|(data,)| data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[tokio::test]
    async fn greeting_rows_and_gif_round_trip() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(501);

        assert!(get_greeting(&pool, guild, "welcome")
            .await
            .expect("missing")
            .is_none());

        let mut row = ensure_greeting(&pool, guild, "welcome")
            .await
            .expect("created");
        assert_eq!(row.channel_id, None);
        assert_eq!(row.message, "");
        assert!(row.is_enabled());
        assert!(!row.has_gif());

        row.channel_id = Some("600".to_owned());
        row.message = "Hi {user}".to_owned();
        row.color = 0x112233;
        row.enabled = 0;
        save_greeting(&pool, &row).await.expect("save");

        let stored = get_greeting(&pool, guild, "welcome")
            .await
            .expect("load")
            .expect("row");
        assert_eq!(stored.channel_id.as_deref(), Some("600"));
        assert_eq!(stored.message, "Hi {user}");
        assert_eq!(stored.color, 0x112233);
        assert!(!stored.is_enabled());
        assert!(!stored.has_gif());

        let gif = b"GIF89a fake gif bytes".to_vec();
        set_greeting_gif(&pool, guild, "welcome", Some(&gif))
            .await
            .expect("set gif");
        let reloaded = get_greeting(&pool, guild, "welcome")
            .await
            .expect("load gif row")
            .expect("row");
        assert!(reloaded.has_gif());
        assert_eq!(
            get_greeting_gif(&pool, guild, "welcome")
                .await
                .expect("get gif"),
            Some(gif)
        );

        set_greeting_gif(&pool, guild, "welcome", None)
            .await
            .expect("clear gif");
        assert_eq!(
            get_greeting_gif(&pool, guild, "welcome")
                .await
                .expect("cleared gif"),
            None
        );
        // Goodbye is tracked independently.
        let goodbye = ensure_greeting(&pool, guild, "goodbye")
            .await
            .expect("goodbye");
        assert_eq!(goodbye.channel_id, None);
        assert!(goodbye.is_enabled());
    }
}
