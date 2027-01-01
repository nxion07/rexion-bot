//! Case history and escalation rule storage for the moderation module.

use poise::serenity_prelude::GuildId;
use sqlx::SqlitePool;

use crate::core::duration::now_db;
use crate::db::models::{CaseRecord, EscalationRule};

/// Fields required to open a new moderation case.
#[derive(Debug, Clone)]
pub struct NewCase<'a> {
    pub guild_id: GuildId,
    pub action: &'a str,
    pub target_id: u64,
    pub target_tag: &'a str,
    pub moderator_id: u64,
    pub moderator_tag: &'a str,
    pub reason: &'a str,
    pub duration_secs: Option<i64>,
    pub task_id: Option<i64>,
}

/// Inserts a case and returns the stored row (with its generated id).
pub async fn create_case(pool: &SqlitePool, new: &NewCase<'_>) -> Result<CaseRecord, sqlx::Error> {
    let result = sqlx::query(
        "INSERT INTO cases \
             (guild_id, action, target_id, target_tag, moderator_id, moderator_tag, reason, \
              duration_secs, task_id, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(new.guild_id.get().to_string())
    .bind(new.action)
    .bind(new.target_id.to_string())
    .bind(new.target_tag)
    .bind(new.moderator_id.to_string())
    .bind(new.moderator_tag)
    .bind(new.reason)
    .bind(new.duration_secs)
    .bind(new.task_id)
    .bind(now_db())
    .execute(pool)
    .await?;

    let id = result.last_insert_rowid();
    get_case(pool, new.guild_id, id)
        .await?
        .ok_or(sqlx::Error::RowNotFound)
}

pub async fn get_case(
    pool: &SqlitePool,
    guild_id: GuildId,
    id: i64,
) -> Result<Option<CaseRecord>, sqlx::Error> {
    sqlx::query_as::<_, CaseRecord>(
        "SELECT id, guild_id, action, target_id, target_tag, moderator_id, moderator_tag, \
                reason, duration_secs, task_id, revoked, resolved_at, created_at \
         FROM cases WHERE guild_id = ? AND id = ?",
    )
    .bind(guild_id.get().to_string())
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// Lists cases for a guild, newest first, optionally filtered by target and action.
pub async fn list_cases(
    pool: &SqlitePool,
    guild_id: GuildId,
    target_id: Option<u64>,
    action: Option<&str>,
    limit: i64,
) -> Result<Vec<CaseRecord>, sqlx::Error> {
    let target = target_id.map(|id| id.to_string());
    sqlx::query_as::<_, CaseRecord>(
        "SELECT id, guild_id, action, target_id, target_tag, moderator_id, moderator_tag, \
                reason, duration_secs, task_id, revoked, resolved_at, created_at \
         FROM cases \
         WHERE guild_id = ? \
           AND (? IS NULL OR target_id = ?) \
           AND (? IS NULL OR action = ?) \
         ORDER BY id DESC LIMIT ?",
    )
    .bind(guild_id.get().to_string())
    .bind(target.as_deref())
    .bind(target.as_deref())
    .bind(action)
    .bind(action)
    .bind(limit.clamp(1, 100))
    .fetch_all(pool)
    .await
}

pub async fn update_case_reason(
    pool: &SqlitePool,
    guild_id: GuildId,
    id: i64,
    reason: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("UPDATE cases SET reason = ? WHERE guild_id = ? AND id = ?")
        .bind(reason)
        .bind(guild_id.get().to_string())
        .bind(id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn set_case_task(pool: &SqlitePool, id: i64, task_id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE cases SET task_id = ? WHERE id = ?")
        .bind(task_id)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Marks a case as resolved (tempban expired or manually lifted). Returns `true` if it changed.
pub async fn mark_case_resolved(
    pool: &SqlitePool,
    guild_id: GuildId,
    id: i64,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE cases SET resolved_at = ? WHERE guild_id = ? AND id = ? AND resolved_at IS NULL",
    )
    .bind(now_db())
    .bind(guild_id.get().to_string())
    .bind(id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Resolves every open tempban case for a user (used when the user is unbanned manually).
/// Returns the cases that were open before this call.
pub async fn resolve_open_tempbans(
    pool: &SqlitePool,
    guild_id: GuildId,
    target_id: u64,
) -> Result<Vec<CaseRecord>, sqlx::Error> {
    let guild = guild_id.get().to_string();
    let target = target_id.to_string();
    let mut open: Vec<CaseRecord> = sqlx::query_as(
        "SELECT id, guild_id, action, target_id, target_tag, moderator_id, moderator_tag, \
                reason, duration_secs, task_id, revoked, resolved_at, created_at \
         FROM cases \
         WHERE guild_id = ? AND target_id = ? AND action = 'tempban' AND resolved_at IS NULL \
         ORDER BY id ASC",
    )
    .bind(&guild)
    .bind(&target)
    .fetch_all(pool)
    .await?;
    if open.is_empty() {
        return Ok(open);
    }

    let now = now_db();
    sqlx::query(
        "UPDATE cases SET resolved_at = ? \
         WHERE guild_id = ? AND target_id = ? AND action = 'tempban' AND resolved_at IS NULL",
    )
    .bind(&now)
    .bind(&guild)
    .bind(&target)
    .execute(pool)
    .await?;

    for case in &mut open {
        case.resolved_at = Some(now.clone());
    }
    Ok(open)
}

/// Marks all active warnings for a member as revoked and returns how many were cleared.
pub async fn revoke_warns(
    pool: &SqlitePool,
    guild_id: GuildId,
    target_id: u64,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE cases SET revoked = 1 \
         WHERE guild_id = ? AND target_id = ? AND action = 'warn' AND revoked = 0",
    )
    .bind(guild_id.get().to_string())
    .bind(target_id.to_string())
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

pub async fn count_active_warns(
    pool: &SqlitePool,
    guild_id: GuildId,
    target_id: u64,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM cases \
         WHERE guild_id = ? AND target_id = ? AND action = 'warn' AND revoked = 0",
    )
    .bind(guild_id.get().to_string())
    .bind(target_id.to_string())
    .fetch_one(pool)
    .await
}

/// Active warnings for a member, oldest first.
pub async fn list_active_warns(
    pool: &SqlitePool,
    guild_id: GuildId,
    target_id: u64,
    limit: i64,
) -> Result<Vec<CaseRecord>, sqlx::Error> {
    sqlx::query_as::<_, CaseRecord>(
        "SELECT id, guild_id, action, target_id, target_tag, moderator_id, moderator_tag, \
                reason, duration_secs, task_id, revoked, resolved_at, created_at \
         FROM cases \
         WHERE guild_id = ? AND target_id = ? AND action = 'warn' AND revoked = 0 \
         ORDER BY id ASC LIMIT ?",
    )
    .bind(guild_id.get().to_string())
    .bind(target_id.to_string())
    .bind(limit.clamp(1, 100))
    .fetch_all(pool)
    .await
}

/// All escalation rules for a guild, lowest threshold first.
pub async fn list_escalation_rules(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<Vec<EscalationRule>, sqlx::Error> {
    sqlx::query_as::<_, EscalationRule>(
        "SELECT guild_id, warn_count, action, duration_secs, created_at \
         FROM escalation_rules WHERE guild_id = ? ORDER BY warn_count ASC",
    )
    .bind(guild_id.get().to_string())
    .fetch_all(pool)
    .await
}

pub async fn upsert_escalation_rule(
    pool: &SqlitePool,
    guild_id: GuildId,
    warn_count: i64,
    action: &str,
    duration_secs: Option<i64>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO escalation_rules (guild_id, warn_count, action, duration_secs, created_at) \
         VALUES (?, ?, ?, ?, ?) \
         ON CONFLICT(guild_id, warn_count) DO UPDATE SET \
             action = excluded.action, duration_secs = excluded.duration_secs",
    )
    .bind(guild_id.get().to_string())
    .bind(warn_count)
    .bind(action)
    .bind(duration_secs)
    .bind(now_db())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn remove_escalation_rule(
    pool: &SqlitePool,
    guild_id: GuildId,
    warn_count: i64,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM escalation_rules WHERE guild_id = ? AND warn_count = ?")
        .bind(guild_id.get().to_string())
        .bind(warn_count)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    fn new_case<'a>(guild_id: GuildId, action: &'a str, target_id: u64) -> NewCase<'a> {
        NewCase {
            guild_id,
            action,
            target_id,
            target_tag: "target",
            moderator_id: 99,
            moderator_tag: "moderator",
            reason: "test reason",
            duration_secs: None,
            task_id: None,
        }
    }

    #[tokio::test]
    async fn cases_round_trip_and_filter() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(1);
        let other = GuildId::new(2);

        let first = create_case(&pool, &new_case(guild, "warn", 10))
            .await
            .expect("warn");
        let mut ban = new_case(guild, "ban", 20);
        ban.duration_secs = Some(3600);
        ban.task_id = Some(55);
        let second = create_case(&pool, &ban).await.expect("ban");
        let _other_guild = create_case(&pool, &new_case(other, "warn", 10))
            .await
            .expect("other guild");

        assert_eq!(first.id + 1, second.id);
        assert_eq!(second.duration_secs, Some(3600));
        assert_eq!(second.task_id, Some(55));
        assert_eq!(second.revoked, 0);
        assert!(second.resolved_at.is_none());

        let fetched = get_case(&pool, guild, first.id)
            .await
            .expect("fetch")
            .expect("exists");
        assert_eq!(fetched.action, "warn");
        assert!(get_case(&pool, other, first.id)
            .await
            .expect("cross")
            .is_none());

        let all = list_cases(&pool, guild, None, None, 10).await.expect("all");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, second.id);

        let by_target = list_cases(&pool, guild, Some(10), None, 10)
            .await
            .expect("by target");
        assert_eq!(by_target.len(), 1);
        assert_eq!(by_target[0].id, first.id);

        let by_action = list_cases(&pool, guild, None, Some("ban"), 10)
            .await
            .expect("by action");
        assert_eq!(by_action.len(), 1);
        assert_eq!(by_action[0].id, second.id);

        assert!(update_case_reason(&pool, guild, first.id, "updated")
            .await
            .expect("update"));
        let updated = get_case(&pool, guild, first.id)
            .await
            .expect("fetch")
            .expect("exists");
        assert_eq!(updated.reason, "updated");
        assert!(!update_case_reason(&pool, other, first.id, "nope")
            .await
            .expect("other guild"));
    }

    #[tokio::test]
    async fn warnings_revoke_and_count() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(1);

        for _ in 0..3 {
            create_case(&pool, &new_case(guild, "warn", 7))
                .await
                .expect("warn");
        }
        create_case(&pool, &new_case(guild, "warn", 8))
            .await
            .expect("other target");
        create_case(&pool, &new_case(guild, "note", 7))
            .await
            .expect("note");
        assert_eq!(count_active_warns(&pool, guild, 7).await.expect("count"), 3);
        assert_eq!(
            list_active_warns(&pool, guild, 7, 25).await.unwrap().len(),
            3
        );

        assert_eq!(revoke_warns(&pool, guild, 7).await.expect("revoke"), 3);
        assert_eq!(count_active_warns(&pool, guild, 7).await.expect("count"), 0);
        assert_eq!(
            count_active_warns(&pool, guild, 8)
                .await
                .expect("untouched"),
            1
        );
    }

    #[tokio::test]
    async fn tempbans_resolve_once() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(1);

        let mut tempban = new_case(guild, "tempban", 33);
        tempban.duration_secs = Some(600);
        tempban.task_id = Some(4);
        let open = create_case(&pool, &tempban).await.expect("tempban");
        create_case(&pool, &new_case(guild, "tempban", 34))
            .await
            .expect("other target");

        let resolved = resolve_open_tempbans(&pool, guild, 33)
            .await
            .expect("resolve");
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].id, open.id);
        assert!(resolved[0].resolved_at.is_some());

        let again = resolve_open_tempbans(&pool, guild, 33)
            .await
            .expect("resolve again");
        assert!(again.is_empty());

        assert!(!mark_case_resolved(&pool, guild, open.id)
            .await
            .expect("already resolved"));
        let still_open = get_case(&pool, guild, resolved[0].id)
            .await
            .expect("fetch")
            .expect("exists");
        assert!(still_open.resolved_at.is_some());
    }

    #[tokio::test]
    async fn escalation_rules_upsert_and_remove() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(1);

        upsert_escalation_rule(&pool, guild, 3, "timeout", Some(3600))
            .await
            .expect("insert");
        upsert_escalation_rule(&pool, guild, 5, "kick", None)
            .await
            .expect("insert");
        upsert_escalation_rule(&pool, guild, 3, "ban", None)
            .await
            .expect("update");

        let rules = list_escalation_rules(&pool, guild).await.expect("rules");
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].warn_count, 3);
        assert_eq!(rules[0].action, "ban");
        assert_eq!(rules[0].duration_secs, None);
        assert_eq!(rules[1].warn_count, 5);
        assert_eq!(rules[1].action, "kick");

        assert!(remove_escalation_rule(&pool, guild, 5)
            .await
            .expect("remove"));
        assert!(!remove_escalation_rule(&pool, guild, 5)
            .await
            .expect("remove again"));
        assert_eq!(list_escalation_rules(&pool, guild).await.unwrap().len(), 1);
    }
}
