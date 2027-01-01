//! Invite tracker storage: per-invite snapshots, attributed joins and per-inviter totals.

use poise::serenity_prelude::GuildId;
use sqlx::SqlitePool;

use crate::core::duration::now_db;
use crate::db::models::{InviteJoin, InviteSnapshot, InviteStat};
use crate::db::settings;

// ---------------------------------------------------------------------------------------------
// Snapshots of the guild's current invites
// ---------------------------------------------------------------------------------------------

pub async fn list_invite_snapshots(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<Vec<InviteSnapshot>, sqlx::Error> {
    sqlx::query_as(
        "SELECT guild_id, code, inviter_id, uses, max_uses, observed_at \
         FROM invite_snapshots WHERE guild_id = ? ORDER BY code ASC",
    )
    .bind(guild_id.get().to_string())
    .fetch_all(pool)
    .await
}

/// Replaces every stored snapshot for the guild with `snapshots` in one transaction.
pub async fn replace_invite_snapshots(
    pool: &SqlitePool,
    guild_id: GuildId,
    snapshots: &[InviteSnapshot],
) -> Result<(), sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    let guild_key = guild_id.get().to_string();
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM invite_snapshots WHERE guild_id = ?")
        .bind(&guild_key)
        .execute(&mut *tx)
        .await?;
    for snapshot in snapshots {
        sqlx::query(
            "INSERT INTO invite_snapshots (guild_id, code, inviter_id, uses, max_uses, observed_at) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&guild_key)
        .bind(&snapshot.code)
        .bind(&snapshot.inviter_id)
        .bind(snapshot.uses)
        .bind(snapshot.max_uses)
        .bind(if snapshot.observed_at.is_empty() {
            now_db()
        } else {
            snapshot.observed_at.clone()
        })
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn upsert_invite_snapshot(
    pool: &SqlitePool,
    snapshot: &InviteSnapshot,
) -> Result<(), sqlx::Error> {
    let guild_id = snapshot
        .guild_id
        .parse::<u64>()
        .map(GuildId::new)
        .map_err(|_| sqlx::Error::Protocol("invalid guild id in invite snapshot".to_owned()))?;
    settings::ensure_guild(pool, guild_id).await?;
    sqlx::query(
        "INSERT INTO invite_snapshots (guild_id, code, inviter_id, uses, max_uses, observed_at) \
         VALUES (?, ?, ?, ?, ?, ?) \
         ON CONFLICT(guild_id, code) DO UPDATE SET \
             inviter_id = excluded.inviter_id, uses = excluded.uses, \
             max_uses = excluded.max_uses, observed_at = excluded.observed_at",
    )
    .bind(&snapshot.guild_id)
    .bind(&snapshot.code)
    .bind(&snapshot.inviter_id)
    .bind(snapshot.uses)
    .bind(snapshot.max_uses)
    .bind(&snapshot.observed_at)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn remove_invite_snapshot(
    pool: &SqlitePool,
    guild_id: GuildId,
    code: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM invite_snapshots WHERE guild_id = ? AND code = ?")
        .bind(guild_id.get().to_string())
        .bind(code)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

// ---------------------------------------------------------------------------------------------
// Attributed joins and stats
// ---------------------------------------------------------------------------------------------

/// Records an attributed join and bumps the inviter's join total. Returns the join row id.
pub async fn record_invite_join(
    pool: &SqlitePool,
    guild_id: GuildId,
    user_id: &str,
    inviter_id: &str,
    code: &str,
    joined_at: &str,
) -> Result<i64, sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    let guild_key = guild_id.get().to_string();
    let mut tx = pool.begin().await?;
    let result = sqlx::query(
        "INSERT INTO invite_joins (guild_id, user_id, inviter_id, code, active, joined_at) \
         VALUES (?, ?, ?, ?, 1, ?)",
    )
    .bind(&guild_key)
    .bind(user_id)
    .bind(inviter_id)
    .bind(code)
    .bind(joined_at)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO invite_stats (guild_id, user_id, joins, leaves, updated_at) \
         VALUES (?, ?, 1, 0, ?) \
         ON CONFLICT(guild_id, user_id) DO UPDATE SET \
             joins = joins + 1, updated_at = excluded.updated_at",
    )
    .bind(&guild_key)
    .bind(inviter_id)
    .bind(joined_at)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(result.last_insert_rowid())
}

/// Closes the member's most recent active join and bumps the inviter's leave total.
/// Returns the inviter id of the closed join, or `None` when there was nothing to close.
pub async fn record_invite_leave(
    pool: &SqlitePool,
    guild_id: GuildId,
    user_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    let guild_key = guild_id.get().to_string();
    let mut tx = pool.begin().await?;
    let latest: Option<(i64, String)> = sqlx::query_as(
        "SELECT id, inviter_id FROM invite_joins \
         WHERE guild_id = ? AND user_id = ? AND active = 1 \
         ORDER BY id DESC LIMIT 1",
    )
    .bind(&guild_key)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some((join_id, inviter_id)) = latest else {
        tx.rollback().await?;
        return Ok(None);
    };

    sqlx::query("UPDATE invite_joins SET active = 0 WHERE id = ?")
        .bind(join_id)
        .execute(&mut *tx)
        .await?;

    if !inviter_id.is_empty() {
        sqlx::query(
            "INSERT INTO invite_stats (guild_id, user_id, joins, leaves, updated_at) \
             VALUES (?, ?, 0, 1, ?) \
             ON CONFLICT(guild_id, user_id) DO UPDATE SET \
                 leaves = leaves + 1, updated_at = excluded.updated_at",
        )
        .bind(&guild_key)
        .bind(&inviter_id)
        .bind(now_db())
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(Some(inviter_id))
}

pub async fn get_invite_stat(
    pool: &SqlitePool,
    guild_id: GuildId,
    user_id: &str,
) -> Result<Option<InviteStat>, sqlx::Error> {
    sqlx::query_as(
        "SELECT guild_id, user_id, joins, leaves, updated_at \
         FROM invite_stats WHERE guild_id = ? AND user_id = ?",
    )
    .bind(guild_id.get().to_string())
    .bind(user_id)
    .fetch_optional(pool)
    .await
}

/// Top inviters ordered by total joins, then fewest leaves, then user id.
pub async fn invite_leaderboard(
    pool: &SqlitePool,
    guild_id: GuildId,
    limit: i64,
) -> Result<Vec<InviteStat>, sqlx::Error> {
    sqlx::query_as(
        "SELECT guild_id, user_id, joins, leaves, updated_at \
         FROM invite_stats WHERE guild_id = ? AND joins > 0 \
         ORDER BY joins DESC, leaves ASC, user_id ASC LIMIT ?",
    )
    .bind(guild_id.get().to_string())
    .bind(limit.clamp(1, 100))
    .fetch_all(pool)
    .await
}

/// Most recent attributed joins, newest first.
pub async fn recent_invite_joins(
    pool: &SqlitePool,
    guild_id: GuildId,
    limit: i64,
) -> Result<Vec<InviteJoin>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, guild_id, user_id, inviter_id, code, active, joined_at \
         FROM invite_joins WHERE guild_id = ? \
         ORDER BY id DESC LIMIT ?",
    )
    .bind(guild_id.get().to_string())
    .bind(limit.clamp(1, 100))
    .fetch_all(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    fn guild() -> GuildId {
        GuildId::new(21)
    }

    fn snapshot(code: &str, inviter: &str, uses: i64) -> InviteSnapshot {
        InviteSnapshot {
            guild_id: guild().get().to_string(),
            code: code.to_owned(),
            inviter_id: inviter.to_owned(),
            uses,
            max_uses: 0,
            observed_at: "2026-01-01T00:00:00Z".to_owned(),
        }
    }

    #[tokio::test]
    async fn snapshots_replace_upsert_remove() {
        let pool = db::init_memory().await.expect("memory database");
        replace_invite_snapshots(
            &pool,
            guild(),
            &[snapshot("abc", "1", 3), snapshot("xyz", "2", 0)],
        )
        .await
        .unwrap();
        let stored = list_invite_snapshots(&pool, guild()).await.unwrap();
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[0].code, "abc");
        assert_eq!(stored[0].uses, 3);
        assert_eq!(stored[1].code, "xyz");

        // Upsert updates uses in place.
        upsert_invite_snapshot(&pool, &snapshot("abc", "1", 5))
            .await
            .unwrap();
        let stored = list_invite_snapshots(&pool, guild()).await.unwrap();
        assert_eq!(stored[0].uses, 5);

        // Replace removes codes no longer present.
        replace_invite_snapshots(&pool, guild(), &[snapshot("xyz", "2", 1)])
            .await
            .unwrap();
        let stored = list_invite_snapshots(&pool, guild()).await.unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].code, "xyz");

        assert!(remove_invite_snapshot(&pool, guild(), "xyz").await.unwrap());
        assert!(!remove_invite_snapshot(&pool, guild(), "xyz").await.unwrap());
        // Snapshots are guild scoped.
        replace_invite_snapshots(&pool, guild(), &[snapshot("abc", "1", 1)])
            .await
            .unwrap();
        assert!(list_invite_snapshots(&pool, GuildId::new(99))
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn join_leave_stats_and_leaderboard() {
        let pool = db::init_memory().await.expect("memory database");
        record_invite_join(
            &pool,
            guild(),
            "100",
            "alice",
            "code1",
            "2026-01-01T00:00:01Z",
        )
        .await
        .unwrap();
        record_invite_join(
            &pool,
            guild(),
            "101",
            "alice",
            "code1",
            "2026-01-01T00:00:02Z",
        )
        .await
        .unwrap();
        record_invite_join(
            &pool,
            guild(),
            "102",
            "bob",
            "code2",
            "2026-01-01T00:00:03Z",
        )
        .await
        .unwrap();

        let alice = get_invite_stat(&pool, guild(), "alice")
            .await
            .unwrap()
            .expect("alice stats");
        assert_eq!((alice.joins, alice.leaves), (2, 0));
        assert_eq!(alice.current(), 2);
        assert!(get_invite_stat(&pool, guild(), "nobody")
            .await
            .unwrap()
            .is_none());

        // Member 100 leaves: closes their join and bumps alice's leave counter.
        assert_eq!(
            record_invite_leave(&pool, guild(), "100").await.unwrap(),
            Some("alice".to_owned())
        );
        // A second leave from the same member finds nothing active.
        assert_eq!(
            record_invite_leave(&pool, guild(), "100").await.unwrap(),
            None
        );
        // A member who was never attributed has nothing to close.
        assert_eq!(
            record_invite_leave(&pool, guild(), "999").await.unwrap(),
            None
        );

        let alice = get_invite_stat(&pool, guild(), "alice")
            .await
            .unwrap()
            .unwrap();
        assert_eq!((alice.joins, alice.leaves), (2, 1));
        assert_eq!(alice.current(), 1);

        // Bob also gets a second join and then a leave, so alice stays on top.
        record_invite_join(
            &pool,
            guild(),
            "103",
            "bob",
            "code2",
            "2026-01-01T00:00:04Z",
        )
        .await
        .unwrap();
        assert_eq!(
            record_invite_leave(&pool, guild(), "102").await.unwrap(),
            Some("bob".to_owned())
        );

        let board = invite_leaderboard(&pool, guild(), 10).await.unwrap();
        assert_eq!(board.len(), 2);
        assert_eq!(board[0].user_id, "alice");
        assert_eq!(board[1].user_id, "bob");
        assert_eq!((board[1].joins, board[1].leaves), (2, 1));

        let recent = recent_invite_joins(&pool, guild(), 2).await.unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].user_id, "103");
        assert_eq!(recent[0].inviter_id, "bob");
        let all = recent_invite_joins(&pool, guild(), 10).await.unwrap();
        assert_eq!(all.len(), 4);
        let left = all.iter().find(|join| join.user_id == "100").unwrap();
        assert_eq!(left.active, 0);
        assert_eq!(left.code, "code1");
        // Guild scoping.
        assert!(invite_leaderboard(&pool, GuildId::new(99), 10)
            .await
            .unwrap()
            .is_empty());
        assert!(recent_invite_joins(&pool, GuildId::new(99), 10)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn upsert_rejects_bad_guild_id() {
        let pool = db::init_memory().await.expect("memory database");
        let bad = InviteSnapshot {
            guild_id: "not-a-number".to_owned(),
            ..snapshot("abc", "1", 0)
        };
        assert!(upsert_invite_snapshot(&pool, &bad).await.is_err());
    }
}
