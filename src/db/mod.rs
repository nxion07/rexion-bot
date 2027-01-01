//! SQLite pool setup and embedded migrations.

pub mod automod;
pub mod autorole;
pub mod cases;
pub mod dashboard;
pub mod giveaways;
pub mod greetings;
pub mod invites;
pub mod messages;
pub mod models;
pub mod security;
pub mod settings;
pub mod tempvoice;

use std::path::Path;
use std::time::Duration;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;

use crate::core::error::BotError;

/// Opens (creating if needed) the SQLite database at `path`, applies migrations, and returns
/// a connection pool configured for WAL-mode concurrent access.
pub async fn init(path: &Path) -> Result<SqlitePool, BotError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5))
        .synchronous(SqliteSynchronous::Normal);

    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(options)
        .await?;

    sqlx::migrate!("./migrations").run(&pool).await?;
    tracing::info!(path = %path.display(), "database ready");
    Ok(pool)
}

/// Single-connection in-memory database with all migrations applied (used by tests).
pub async fn init_memory() -> Result<SqlitePool, BotError> {
    let options = SqliteConnectOptions::new()
        .in_memory(true)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    sqlx::migrate!("./migrations").run(&pool).await?;
    Ok(pool)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_database_is_created_and_migrated() {
        let dir = std::env::temp_dir().join(format!("rexion-bot-test-{}", std::process::id()));
        let path = dir.join("nested").join("rexion.db");
        let _ = std::fs::remove_dir_all(&dir);

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let pool = init(&path).await.expect("init file database");
            let tables: Vec<String> = sqlx::query_scalar(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .fetch_all(&pool)
            .await
            .expect("list tables");
            assert!(tables.contains(&"guilds".to_owned()));
            assert!(tables.contains(&"module_settings".to_owned()));
            assert!(tables.contains(&"guild_settings".to_owned()));
            assert!(tables.contains(&"scheduled_tasks".to_owned()));

            let guild = poise::serenity_prelude::GuildId::new(7);
            settings::ensure_guild(&pool, guild).await.expect("ensure guild");
            let row: (String,) = sqlx::query_as("SELECT guild_id FROM guilds WHERE guild_id = ?")
                .bind("7")
                .fetch_one(&pool)
                .await
                .expect("guild row");
            assert_eq!(row.0, "7");
            pool.close().await;
        });

        let _ = std::fs::remove_dir_all(&dir);
    }
}
