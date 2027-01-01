//! Dashboard persistence: OAuth login states, browser sessions and cached guild profiles.

use chrono::{TimeDelta, Utc};
use poise::serenity_prelude::GuildId;
use sqlx::SqlitePool;

use crate::core::duration::{now_db, to_db};
use crate::db::models::{DashboardSession, GuildProfile};

// ---------------------------------------------------------------------------------------------
// OAuth login states
// ---------------------------------------------------------------------------------------------

/// Stores a single-use login state hash for `ttl`, pruning expired states first.
pub async fn insert_oauth_state(
    pool: &SqlitePool,
    state_hash: &str,
    ttl: TimeDelta,
) -> Result<(), sqlx::Error> {
    let now = Utc::now();
    sqlx::query("DELETE FROM oauth_states WHERE expires_at <= ?")
        .bind(to_db(now))
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO oauth_states (state_hash, created_at, expires_at) VALUES (?, ?, ?)")
        .bind(state_hash)
        .bind(to_db(now))
        .bind(to_db(now + ttl))
        .execute(pool)
        .await?;
    Ok(())
}

/// Atomically consumes a login state. Returns `false` when it is missing, expired or reused.
pub async fn consume_oauth_state(pool: &SqlitePool, state_hash: &str) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM oauth_states WHERE state_hash = ? AND expires_at > ?")
        .bind(state_hash)
        .bind(now_db())
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

// ---------------------------------------------------------------------------------------------
// Dashboard sessions
// ---------------------------------------------------------------------------------------------

/// Fields needed to create a new browser session. `token_hash` is the SHA-256 of the cookie value.
pub struct NewDashboardSession<'a> {
    pub token_hash: &'a str,
    pub user_id: &'a str,
    pub username: &'a str,
    pub global_name: Option<&'a str>,
    pub avatar: Option<&'a str>,
    pub csrf_token: &'a str,
    pub admin_guilds_json: &'a str,
    pub ttl: TimeDelta,
}

/// Creates a session and prunes expired sessions first.
pub async fn create_dashboard_session(
    pool: &SqlitePool,
    session: &NewDashboardSession<'_>,
) -> Result<(), sqlx::Error> {
    let now = Utc::now();
    sqlx::query("DELETE FROM dashboard_sessions WHERE expires_at <= ?")
        .bind(to_db(now))
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO dashboard_sessions \
             (token_hash, user_id, username, global_name, avatar, csrf_token, admin_guilds_json, \
              created_at, expires_at, last_seen_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(session.token_hash)
    .bind(session.user_id)
    .bind(session.username)
    .bind(session.global_name)
    .bind(session.avatar)
    .bind(session.csrf_token)
    .bind(session.admin_guilds_json)
    .bind(to_db(now))
    .bind(to_db(now + session.ttl))
    .bind(to_db(now))
    .execute(pool)
    .await?;
    Ok(())
}

/// Loads a non-expired session by token hash.
pub async fn get_dashboard_session(
    pool: &SqlitePool,
    token_hash: &str,
) -> Result<Option<DashboardSession>, sqlx::Error> {
    sqlx::query_as(
        "SELECT token_hash, user_id, username, global_name, avatar, csrf_token, \
                admin_guilds_json, created_at, expires_at, last_seen_at \
         FROM dashboard_sessions WHERE token_hash = ? AND expires_at > ?",
    )
    .bind(token_hash)
    .bind(now_db())
    .fetch_optional(pool)
    .await
}

pub async fn touch_dashboard_session(
    pool: &SqlitePool,
    token_hash: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE dashboard_sessions SET last_seen_at = ? WHERE token_hash = ?")
        .bind(now_db())
        .bind(token_hash)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn delete_dashboard_session(
    pool: &SqlitePool,
    token_hash: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM dashboard_sessions WHERE token_hash = ?")
        .bind(token_hash)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Removes expired sessions and login states.
pub async fn prune_dashboard(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let now = now_db();
    sqlx::query("DELETE FROM dashboard_sessions WHERE expires_at <= ?")
        .bind(&now)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM oauth_states WHERE expires_at <= ?")
        .bind(&now)
        .execute(pool)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Guild profiles
// ---------------------------------------------------------------------------------------------

/// Creates or updates the cached guild name and icon hash shown in the dashboard.
pub async fn update_guild_profile(
    pool: &SqlitePool,
    guild_id: GuildId,
    name: &str,
    icon: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO guilds (guild_id, name, icon, created_at) VALUES (?, ?, ?, ?) \
         ON CONFLICT(guild_id) DO UPDATE SET name = excluded.name, icon = excluded.icon",
    )
    .bind(guild_id.get().to_string())
    .bind(name)
    .bind(icon)
    .bind(now_db())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_guild_profile(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<Option<GuildProfile>, sqlx::Error> {
    sqlx::query_as("SELECT guild_id, name, icon FROM guilds WHERE guild_id = ?")
        .bind(guild_id.get().to_string())
        .fetch_optional(pool)
        .await
}

pub async fn list_guild_profiles(pool: &SqlitePool) -> Result<Vec<GuildProfile>, sqlx::Error> {
    sqlx::query_as("SELECT guild_id, name, icon FROM guilds ORDER BY guild_id ASC")
        .fetch_all(pool)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[tokio::test]
    async fn oauth_state_is_single_use_and_expires() {
        let pool = db::init_memory().await.expect("memory database");

        insert_oauth_state(&pool, "hash-a", TimeDelta::minutes(10))
            .await
            .expect("insert");
        assert!(consume_oauth_state(&pool, "hash-a").await.expect("consume"));
        assert!(!consume_oauth_state(&pool, "hash-a").await.expect("replay"));

        insert_oauth_state(&pool, "hash-b", TimeDelta::seconds(-5))
            .await
            .expect("insert expired");
        assert!(!consume_oauth_state(&pool, "hash-b").await.expect("expired"));
        assert!(!consume_oauth_state(&pool, "missing")
            .await
            .expect("missing"));
    }

    #[tokio::test]
    async fn dashboard_session_lifecycle() {
        let pool = db::init_memory().await.expect("memory database");
        let session = NewDashboardSession {
            token_hash: "token-hash",
            user_id: "42",
            username: "operator",
            global_name: Some("Operator"),
            avatar: Some("abc"),
            csrf_token: "csrf-1",
            admin_guilds_json: "[\"1\",\"2\"]",
            ttl: TimeDelta::days(7),
        };
        create_dashboard_session(&pool, &session)
            .await
            .expect("create");

        let loaded = get_dashboard_session(&pool, "token-hash")
            .await
            .expect("load")
            .expect("exists");
        assert_eq!(loaded.user_id, "42");
        assert_eq!(loaded.username, "operator");
        assert_eq!(loaded.global_name.as_deref(), Some("Operator"));
        assert_eq!(loaded.csrf_token, "csrf-1");
        assert_eq!(loaded.admin_guilds_json, "[\"1\",\"2\"]");
        assert!(get_dashboard_session(&pool, "other")
            .await
            .expect("missing")
            .is_none());

        // Expired sessions are invisible and pruned.
        let expired = NewDashboardSession {
            token_hash: "expired-hash",
            ttl: TimeDelta::seconds(-10),
            ..session
        };
        create_dashboard_session(&pool, &expired)
            .await
            .expect("create expired");
        assert!(get_dashboard_session(&pool, "expired-hash")
            .await
            .expect("expired lookup")
            .is_none());

        touch_dashboard_session(&pool, "token-hash")
            .await
            .expect("touch");
        assert!(delete_dashboard_session(&pool, "token-hash")
            .await
            .expect("delete"));
        assert!(!delete_dashboard_session(&pool, "token-hash")
            .await
            .expect("delete again"));
        assert!(get_dashboard_session(&pool, "token-hash")
            .await
            .expect("gone")
            .is_none());

        prune_dashboard(&pool).await.expect("prune");
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM dashboard_sessions")
            .fetch_one(&pool)
            .await
            .expect("count");
        assert_eq!(remaining, 0);
    }

    #[tokio::test]
    async fn guild_profiles_upsert_and_list() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(10);

        assert!(get_guild_profile(&pool, guild)
            .await
            .expect("missing")
            .is_none());
        update_guild_profile(&pool, guild, "Alpha", Some("icon-a"))
            .await
            .expect("insert");
        let created = get_guild_profile(&pool, guild)
            .await
            .expect("load")
            .expect("exists");
        assert_eq!(created.name, "Alpha");
        assert_eq!(created.icon.as_deref(), Some("icon-a"));

        update_guild_profile(&pool, guild, "Alpha Renamed", None)
            .await
            .expect("update");
        let updated = get_guild_profile(&pool, guild)
            .await
            .expect("reload")
            .expect("exists");
        assert_eq!(updated.name, "Alpha Renamed");
        assert_eq!(updated.icon, None);

        update_guild_profile(&pool, GuildId::new(20), "Beta", None)
            .await
            .expect("second guild");
        let profiles = list_guild_profiles(&pool).await.expect("list");
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0].guild_id, "10");
        assert_eq!(profiles[1].guild_id, "20");
    }
}
