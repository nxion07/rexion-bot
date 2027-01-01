//! Giveaway storage: giveaway rows, entries and winner history.

use chrono::{DateTime, Utc};
use poise::serenity_prelude::{ChannelId, GuildId, MessageId, RoleId, UserId};
use sqlx::SqlitePool;

use crate::core::duration::{now_db, parse_db};
use crate::db::models::{Giveaway, GiveawayEntry, GiveawayWinner};
use crate::db::settings;

// SQLx 0.9 requires `&'static str` queries, so the column list is composed at compile time.
macro_rules! select_giveaway {
    ($where_clause:literal) => {
        concat!(
            "SELECT id, guild_id, channel_id, message_id, host_id, prize, description, ",
            "winners_count, required_role_id, min_account_age_days, ends_at, status, task_id, ",
            "announced, created_at, updated_at FROM giveaways ",
            $where_clause
        )
    };
}

/// Fields required to create a new active giveaway.
#[derive(Debug, Clone)]
pub struct NewGiveaway<'a> {
    pub guild_id: GuildId,
    pub channel_id: ChannelId,
    pub host_id: UserId,
    pub prize: &'a str,
    pub description: &'a str,
    pub winners_count: i64,
    pub required_role_id: Option<&'a str>,
    pub min_account_age_days: i64,
    pub ends_at: &'a str,
}

/// Inserts an active giveaway row and returns its id.
pub async fn create_giveaway(pool: &SqlitePool, new: &NewGiveaway<'_>) -> Result<i64, sqlx::Error> {
    settings::ensure_guild(pool, new.guild_id).await?;
    let now = now_db();
    let result = sqlx::query(
        "INSERT INTO giveaways \
             (guild_id, channel_id, host_id, prize, description, winners_count, \
              required_role_id, min_account_age_days, ends_at, status, announced, created_at, \
              updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'active', 0, ?, ?)",
    )
    .bind(new.guild_id.get().to_string())
    .bind(new.channel_id.get().to_string())
    .bind(new.host_id.get().to_string())
    .bind(new.prize)
    .bind(new.description)
    .bind(new.winners_count)
    .bind(new.required_role_id)
    .bind(new.min_account_age_days)
    .bind(new.ends_at)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(result.last_insert_rowid())
}

pub async fn get_giveaway(pool: &SqlitePool, id: i64) -> Result<Option<Giveaway>, sqlx::Error> {
    sqlx::query_as(select_giveaway!("WHERE id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await
}

pub async fn get_in_guild(
    pool: &SqlitePool,
    guild_id: GuildId,
    id: i64,
) -> Result<Option<Giveaway>, sqlx::Error> {
    sqlx::query_as(select_giveaway!("WHERE id = ? AND guild_id = ?"))
        .bind(id)
        .bind(guild_id.get().to_string())
        .fetch_optional(pool)
        .await
}

/// Active giveaways in a guild, soonest-ending first.
pub async fn list_active(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<Vec<Giveaway>, sqlx::Error> {
    sqlx::query_as(select_giveaway!(
        "WHERE guild_id = ? AND status = 'active' ORDER BY ends_at ASC, id ASC"
    ))
    .bind(guild_id.get().to_string())
    .fetch_all(pool)
    .await
}

/// Newest giveaways (any status) in a guild, capped at `limit`.
pub async fn list_recent(
    pool: &SqlitePool,
    guild_id: GuildId,
    limit: i64,
) -> Result<Vec<Giveaway>, sqlx::Error> {
    sqlx::query_as(select_giveaway!(
        "WHERE guild_id = ? ORDER BY created_at DESC, id DESC LIMIT ?"
    ))
    .bind(guild_id.get().to_string())
    .bind(limit.clamp(1, 100))
    .fetch_all(pool)
    .await
}

pub async fn count_active(pool: &SqlitePool, guild_id: GuildId) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COUNT(*) FROM giveaways WHERE guild_id = ? AND status = 'active'")
        .bind(guild_id.get().to_string())
        .fetch_one(pool)
        .await
}

pub async fn set_message_id(
    pool: &SqlitePool,
    id: i64,
    message_id: MessageId,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE giveaways SET message_id = ?, updated_at = ? WHERE id = ?")
        .bind(message_id.get().to_string())
        .bind(now_db())
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn set_task_id(pool: &SqlitePool, id: i64, task_id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE giveaways SET task_id = ?, updated_at = ? WHERE id = ?")
        .bind(task_id)
        .bind(now_db())
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn delete_giveaway(pool: &SqlitePool, id: i64) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM giveaways WHERE id = ? AND status = 'active'")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Marks an active giveaway cancelled. Returns `false` when it was not active.
pub async fn set_cancelled(pool: &SqlitePool, id: i64) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE giveaways SET status = 'cancelled', updated_at = ? \
         WHERE id = ? AND status = 'active'",
    )
    .bind(now_db())
    .bind(id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn mark_announced(pool: &SqlitePool, id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE giveaways SET announced = 1, updated_at = ? WHERE id = ?")
        .bind(now_db())
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Entries
// ---------------------------------------------------------------------------------------------

/// Records an entry. Returns `false` when the user had already entered.
pub async fn add_entry(
    pool: &SqlitePool,
    giveaway_id: i64,
    guild_id: GuildId,
    user_id: UserId,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "INSERT OR IGNORE INTO giveaway_entries (giveaway_id, guild_id, user_id, entered_at) \
         VALUES (?, ?, ?, ?)",
    )
    .bind(giveaway_id)
    .bind(guild_id.get().to_string())
    .bind(user_id.get().to_string())
    .bind(now_db())
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn list_entries(
    pool: &SqlitePool,
    giveaway_id: i64,
) -> Result<Vec<GiveawayEntry>, sqlx::Error> {
    sqlx::query_as(
        "SELECT giveaway_id, guild_id, user_id, entered_at FROM giveaway_entries \
         WHERE giveaway_id = ? ORDER BY entered_at ASC, user_id ASC",
    )
    .bind(giveaway_id)
    .fetch_all(pool)
    .await
}

pub async fn count_entries(pool: &SqlitePool, giveaway_id: i64) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COUNT(*) FROM giveaway_entries WHERE giveaway_id = ?")
        .bind(giveaway_id)
        .fetch_one(pool)
        .await
}

/// Entries that have never won this giveaway (any winner row, including rerolled ones).
pub async fn list_entries_excluding_winners(
    pool: &SqlitePool,
    giveaway_id: i64,
) -> Result<Vec<GiveawayEntry>, sqlx::Error> {
    sqlx::query_as(
        "SELECT e.giveaway_id, e.guild_id, e.user_id, e.entered_at FROM giveaway_entries e \
         WHERE e.giveaway_id = ? \
           AND NOT EXISTS ( \
               SELECT 1 FROM giveaway_winners w \
               WHERE w.giveaway_id = e.giveaway_id AND w.user_id = e.user_id \
           ) \
         ORDER BY e.entered_at ASC, e.user_id ASC",
    )
    .bind(giveaway_id)
    .fetch_all(pool)
    .await
}

// ---------------------------------------------------------------------------------------------
// Winners
// ---------------------------------------------------------------------------------------------

/// Marks a giveaway ended and stores `winners` in one transaction.
/// Returns `false` when the giveaway was no longer active (already ended or cancelled).
pub async fn end_giveaway(
    pool: &SqlitePool,
    id: i64,
    winners: &[UserId],
) -> Result<bool, sqlx::Error> {
    let now = now_db();
    let mut tx = pool.begin().await?;
    let result = sqlx::query(
        "UPDATE giveaways SET status = 'ended', updated_at = ? \
         WHERE id = ? AND status = 'active'",
    )
    .bind(&now)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() != 1 {
        tx.rollback().await?;
        return Ok(false);
    }
    for winner in winners {
        sqlx::query(
            "INSERT INTO giveaway_winners (giveaway_id, guild_id, user_id, won_at, rerolled) \
             SELECT id, guild_id, ?, ?, 0 FROM giveaways WHERE id = ?",
        )
        .bind(winner.get().to_string())
        .bind(&now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// Replaces the active winners of an ended giveaway with `new_winners`.
/// Returns `false` when the giveaway is missing or not in the `ended` state.
pub async fn reroll_winners(
    pool: &SqlitePool,
    id: i64,
    new_winners: &[UserId],
) -> Result<bool, sqlx::Error> {
    let now = now_db();
    let mut tx = pool.begin().await?;
    let status: Option<String> = sqlx::query_scalar("SELECT status FROM giveaways WHERE id = ?")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    if status.as_deref() != Some("ended") {
        tx.rollback().await?;
        return Ok(false);
    }
    sqlx::query("UPDATE giveaway_winners SET rerolled = 1 WHERE giveaway_id = ? AND rerolled = 0")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    for winner in new_winners {
        sqlx::query(
            "INSERT INTO giveaway_winners (giveaway_id, guild_id, user_id, won_at, rerolled) \
             SELECT id, guild_id, ?, ?, 0 FROM giveaways WHERE id = ?",
        )
        .bind(winner.get().to_string())
        .bind(&now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("UPDATE giveaways SET updated_at = ? WHERE id = ?")
        .bind(&now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// Current (non-rerolled) winners of a giveaway, oldest first.
pub async fn list_winners(
    pool: &SqlitePool,
    giveaway_id: i64,
) -> Result<Vec<GiveawayWinner>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, giveaway_id, guild_id, user_id, won_at, rerolled \
         FROM giveaway_winners WHERE giveaway_id = ? AND rerolled = 0 ORDER BY id ASC",
    )
    .bind(giveaway_id)
    .fetch_all(pool)
    .await
}

// ---------------------------------------------------------------------------------------------
// Row helpers
// ---------------------------------------------------------------------------------------------

impl Giveaway {
    pub fn guild(&self) -> Option<GuildId> {
        self.guild_id.parse::<u64>().ok().map(GuildId::new)
    }

    pub fn channel(&self) -> Option<ChannelId> {
        self.channel_id.parse::<u64>().ok().map(ChannelId::new)
    }

    pub fn message(&self) -> Option<MessageId> {
        self.message_id
            .as_deref()
            .and_then(|raw| raw.parse::<u64>().ok())
            .map(MessageId::new)
    }

    pub fn host(&self) -> Option<UserId> {
        self.host_id.parse::<u64>().ok().map(UserId::new)
    }

    pub fn required_role(&self) -> Option<RoleId> {
        self.required_role_id
            .as_deref()
            .and_then(|raw| raw.parse::<u64>().ok())
            .map(RoleId::new)
    }

    pub fn ends_at_ts(&self) -> Option<DateTime<Utc>> {
        parse_db(&self.ends_at).ok()
    }

    pub fn is_active(&self) -> bool {
        self.status == "active"
    }

    pub fn is_ended(&self) -> bool {
        self.status == "ended"
    }

    pub fn is_cancelled(&self) -> bool {
        self.status == "cancelled"
    }

    pub fn is_announced(&self) -> bool {
        self.announced != 0
    }
}

impl GiveawayEntry {
    pub fn user(&self) -> Option<UserId> {
        self.user_id.parse::<u64>().ok().map(UserId::new)
    }
}

impl GiveawayWinner {
    pub fn user(&self) -> Option<UserId> {
        self.user_id.parse::<u64>().ok().map(UserId::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::duration::to_db;
    use crate::db;
    use chrono::TimeDelta;

    fn sample_new(guild: GuildId, channel: ChannelId, host: UserId) -> NewGiveaway<'static> {
        NewGiveaway {
            guild_id: guild,
            channel_id: channel,
            host_id: host,
            prize: "Nitro",
            description: "One month",
            winners_count: 2,
            required_role_id: Some("555"),
            min_account_age_days: 7,
            ends_at: "2030-01-01T00:00:00Z",
        }
    }

    fn future_stamp() -> String {
        to_db(Utc::now() + TimeDelta::days(1))
    }

    #[tokio::test]
    async fn create_and_fetch_round_trip() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(1);
        let channel = ChannelId::new(100);
        let host = UserId::new(900);

        let mut new = sample_new(guild, channel, host);
        let ends = future_stamp();
        new.ends_at = &ends;
        let id = create_giveaway(&pool, &new).await.expect("create");
        assert_eq!(count_active(&pool, guild).await.unwrap(), 1);

        let row = get_giveaway(&pool, id).await.unwrap().expect("row");
        assert_eq!(row.guild(), Some(guild));
        assert_eq!(row.channel(), Some(channel));
        assert_eq!(row.host(), Some(host));
        assert_eq!(row.required_role(), Some(RoleId::new(555)));
        assert_eq!(row.prize, "Nitro");
        assert_eq!(row.description, "One month");
        assert_eq!(row.winners_count, 2);
        assert_eq!(row.min_account_age_days, 7);
        assert!(row.is_active());
        assert!(row.ends_at_ts().is_some());
        assert!(get_in_guild(&pool, GuildId::new(2), id)
            .await
            .unwrap()
            .is_none());

        set_message_id(&pool, id, MessageId::new(777))
            .await
            .expect("message id");
        set_task_id(&pool, id, 42).await.expect("task id");
        let row = get_giveaway(&pool, id).await.unwrap().expect("row");
        assert_eq!(row.message(), Some(MessageId::new(777)));
        assert_eq!(row.task_id, Some(42));
    }

    #[tokio::test]
    async fn active_lists_are_scoped_and_ordered() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(1);
        let other = GuildId::new(2);
        let host = UserId::new(900);

        let early = future_stamp();
        let mut first = sample_new(guild, ChannelId::new(100), host);
        first.ends_at = &early;
        let id1 = create_giveaway(&pool, &first).await.unwrap();

        let late = to_db(Utc::now() + TimeDelta::days(3));
        let mut second = sample_new(guild, ChannelId::new(100), host);
        second.ends_at = &late;
        let id2 = create_giveaway(&pool, &second).await.unwrap();

        let mut elsewhere = sample_new(other, ChannelId::new(200), host);
        elsewhere.ends_at = &early;
        let id3 = create_giveaway(&pool, &elsewhere).await.unwrap();

        let active = list_active(&pool, guild).await.unwrap();
        let ids: Vec<i64> = active.iter().map(|row| row.id).collect();
        assert_eq!(ids, vec![id1, id2]);
        assert_eq!(count_active(&pool, guild).await.unwrap(), 2);
        assert_eq!(count_active(&pool, other).await.unwrap(), 1);

        let recent = list_recent(&pool, guild, 1).await.unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].id, id2);

        assert!(set_cancelled(&pool, id1).await.unwrap());
        assert!(!set_cancelled(&pool, id1).await.unwrap());
        assert!(get_giveaway(&pool, id1)
            .await
            .unwrap()
            .unwrap()
            .is_cancelled());
        assert_eq!(count_active(&pool, guild).await.unwrap(), 1);

        assert!(delete_giveaway(&pool, id3).await.unwrap());
        assert!(!delete_giveaway(&pool, id3).await.unwrap());
        assert!(get_giveaway(&pool, id3).await.unwrap().is_none());
        assert_eq!(count_active(&pool, other).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn entries_are_unique_per_giveaway() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(1);
        let ends = future_stamp();
        let mut new = sample_new(guild, ChannelId::new(100), UserId::new(900));
        new.ends_at = &ends;
        let id = create_giveaway(&pool, &new).await.unwrap();

        assert!(add_entry(&pool, id, guild, UserId::new(10)).await.unwrap());
        assert!(!add_entry(&pool, id, guild, UserId::new(10)).await.unwrap());
        assert!(add_entry(&pool, id, guild, UserId::new(11)).await.unwrap());
        assert_eq!(count_entries(&pool, id).await.unwrap(), 2);

        let entries = list_entries(&pool, id).await.unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].user(), Some(UserId::new(10)));
        assert_eq!(entries[1].user(), Some(UserId::new(11)));
    }

    #[tokio::test]
    async fn end_and_reroll_keep_winner_history() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(1);
        let ends = future_stamp();
        let mut new = sample_new(guild, ChannelId::new(100), UserId::new(900));
        new.ends_at = &ends;
        let id = create_giveaway(&pool, &new).await.unwrap();
        for user in 10..14_u64 {
            assert!(add_entry(&pool, id, guild, UserId::new(user))
                .await
                .unwrap());
        }

        assert!(end_giveaway(&pool, id, &[UserId::new(10), UserId::new(11)])
            .await
            .unwrap());
        // Ending twice is a no-op, so scheduler retries cannot duplicate winners.
        assert!(!end_giveaway(&pool, id, &[UserId::new(12)]).await.unwrap());
        let row = get_giveaway(&pool, id).await.unwrap().unwrap();
        assert!(row.is_ended());
        let winners = list_winners(&pool, id).await.unwrap();
        let ids: Vec<Option<UserId>> = winners.iter().map(GiveawayWinner::user).collect();
        assert_eq!(ids, vec![Some(UserId::new(10)), Some(UserId::new(11))]);

        // Reroll rejects active giveaways and replaces the current winners.
        let remaining: Vec<UserId> = list_entries_excluding_winners(&pool, id)
            .await
            .unwrap()
            .iter()
            .filter_map(GiveawayEntry::user)
            .collect();
        assert_eq!(remaining, vec![UserId::new(12), UserId::new(13)]);

        assert!(reroll_winners(&pool, id, &[UserId::new(12)]).await.unwrap());
        let winners = list_winners(&pool, id).await.unwrap();
        assert_eq!(winners.len(), 1);
        assert_eq!(winners[0].user(), Some(UserId::new(12)));

        let after: Vec<UserId> = list_entries_excluding_winners(&pool, id)
            .await
            .unwrap()
            .iter()
            .filter_map(GiveawayEntry::user)
            .collect();
        assert_eq!(after, vec![UserId::new(13)]);

        assert!(mark_announced(&pool, id).await.is_ok());
        assert!(get_giveaway(&pool, id)
            .await
            .unwrap()
            .unwrap()
            .is_announced());
    }

    #[tokio::test]
    async fn reroll_requires_ended_giveaway() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(1);
        let ends = future_stamp();
        let mut new = sample_new(guild, ChannelId::new(100), UserId::new(900));
        new.ends_at = &ends;
        let id = create_giveaway(&pool, &new).await.unwrap();

        assert!(!reroll_winners(&pool, id, &[UserId::new(10)]).await.unwrap());
        assert!(!reroll_winners(&pool, 9999, &[UserId::new(10)])
            .await
            .unwrap());
        assert!(list_winners(&pool, id).await.unwrap().is_empty());
    }
}
