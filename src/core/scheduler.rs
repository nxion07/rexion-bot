//! Persistent task scheduler.
//!
//! Timed work (tempban expiry, giveaway ends, announcements, backup schedules, raid unlocks)
//! is stored as a row in `scheduled_tasks`. A single background loop polls for due rows every
//! five seconds, claims each one, and runs the handler registered for its `kind`.
//!
//! Rows are owned by whoever claims them (`status = 'running'`). On startup any row still in
//! `running` is returned to `pending`, so an interrupted process never loses tasks. Failed
//! tasks are retried with exponential backoff until `max_attempts` is reached.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::{DateTime, TimeDelta, Utc};
use poise::serenity_prelude::{GuildId, Http};
use serde::de::DeserializeOwned;
use sqlx::SqlitePool;
use tokio::task::JoinHandle;

use crate::core::duration::{now_db, to_db};
use crate::core::error::BotError;
use crate::db::models::ScheduledTask;

const POLL_INTERVAL: StdDuration = StdDuration::from_secs(5);
const BATCH_SIZE: i64 = 50;
const CLEANUP_EVERY_TICKS: u64 = 720;
const FINISHED_RETENTION_HOURS: i64 = 24 * 7;
const BASE_BACKOFF_SECS: i64 = 30;
const MAX_BACKOFF_SECS: i64 = 30 * 60;

pub type TaskFuture = Pin<Box<dyn Future<Output = Result<(), BotError>> + Send + 'static>>;
pub type TaskHandler = Arc<dyn Fn(TaskContext) -> TaskFuture + Send + Sync>;

/// Everything a task handler needs while running.
#[derive(Clone)]
pub struct TaskContext {
    pub pool: SqlitePool,
    pub http: Arc<Http>,
    pub task: ScheduledTask,
}

impl TaskContext {
    pub fn guild_id(&self) -> Option<GuildId> {
        self.task
            .guild_id
            .as_deref()
            .and_then(|raw| raw.parse::<u64>().ok())
            .map(GuildId::new)
    }

    /// Deserializes the task's JSON payload into a typed value.
    pub fn payload<T: DeserializeOwned>(&self) -> Result<T, BotError> {
        Ok(serde_json::from_str(&self.task.payload_json)?)
    }
}

/// Immutable map from task `kind` to handler.
#[derive(Clone, Default)]
pub struct TaskRegistry {
    handlers: Arc<HashMap<String, TaskHandler>>,
}

impl TaskRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a new registry with `handler` registered for `kind`.
    pub fn with_handler<F>(self, kind: impl Into<String>, handler: F) -> Self
    where
        F: Fn(TaskContext) -> TaskFuture + Send + Sync + 'static,
    {
        let mut handlers = (*self.handlers).clone();
        handlers.insert(kind.into(), Arc::new(handler));
        Self {
            handlers: Arc::new(handlers),
        }
    }

    pub fn get(&self, kind: &str) -> Option<TaskHandler> {
        self.handlers.get(kind).cloned()
    }

    pub fn kinds(&self) -> Vec<&str> {
        self.handlers.keys().map(String::as_str).collect()
    }
}

/// Inserts a pending task and returns its row id.
pub async fn enqueue_task(
    pool: &SqlitePool,
    guild_id: Option<GuildId>,
    kind: &str,
    payload: &serde_json::Value,
    run_at: DateTime<Utc>,
) -> Result<i64, sqlx::Error> {
    let now = now_db();
    let result = sqlx::query(
        "INSERT INTO scheduled_tasks \
             (guild_id, kind, payload_json, run_at, status, created_at, updated_at) \
         VALUES (?, ?, ?, ?, 'pending', ?, ?)",
    )
    .bind(guild_id.map(|id| id.get().to_string()))
    .bind(kind)
    .bind(payload.to_string())
    .bind(to_db(run_at))
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(result.last_insert_rowid())
}

/// Cancels a pending task. Returns `true` when a row was cancelled.
pub async fn cancel_task(pool: &SqlitePool, task_id: i64) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE scheduled_tasks SET status = 'cancelled', updated_at = ? \
         WHERE id = ? AND status = 'pending'",
    )
    .bind(now_db())
    .bind(task_id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Cancels every pending task of `kind` belonging to `guild_id`.
/// Returns how many rows were cancelled.
pub async fn cancel_pending_for_guild(
    pool: &SqlitePool,
    guild_id: GuildId,
    kind: &str,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE scheduled_tasks SET status = 'cancelled', updated_at = ? \
         WHERE guild_id = ? AND kind = ? AND status = 'pending'",
    )
    .bind(now_db())
    .bind(guild_id.get().to_string())
    .bind(kind)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// Spawns the scheduler loop. Call once, after the database is migrated.
pub fn spawn_scheduler(
    pool: SqlitePool,
    http: Arc<Http>,
    registry: TaskRegistry,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        if let Err(error) = recover_running(&pool).await {
            tracing::error!(%error, "scheduler: failed to recover interrupted tasks");
        }

        let mut ticker = tokio::time::interval(POLL_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut ticks: u64 = 0;

        loop {
            ticker.tick().await;
            ticks = ticks.wrapping_add(1);

            if let Err(error) = process_due(&pool, &http, &registry).await {
                tracing::error!(%error, "scheduler: polling failed");
            }
            if ticks % CLEANUP_EVERY_TICKS == 0 {
                if let Err(error) = cleanup_finished(&pool).await {
                    tracing::warn!(%error, "scheduler: cleanup failed");
                }
            }
        }
    })
}

/// Re-queues rows that were claimed by a previous process which stopped mid-run.
async fn recover_running(pool: &SqlitePool) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE scheduled_tasks SET status = 'pending', updated_at = ? WHERE status = 'running'",
    )
    .bind(now_db())
    .execute(pool)
    .await?;
    if result.rows_affected() > 0 {
        tracing::warn!(
            count = result.rows_affected(),
            "scheduler: re-queued tasks interrupted by shutdown"
        );
    }
    Ok(result.rows_affected())
}

async fn process_due(
    pool: &SqlitePool,
    http: &Arc<Http>,
    registry: &TaskRegistry,
) -> Result<(), sqlx::Error> {
    let due: Vec<ScheduledTask> = sqlx::query_as(
        "SELECT id, guild_id, kind, payload_json, run_at, status, attempts, max_attempts, \
                last_error, created_at, updated_at \
         FROM scheduled_tasks \
         WHERE status = 'pending' AND run_at <= ? \
         ORDER BY run_at ASC, id ASC \
         LIMIT ?",
    )
    .bind(now_db())
    .bind(BATCH_SIZE)
    .fetch_all(pool)
    .await?;

    for task in due {
        let claimed = sqlx::query(
            "UPDATE scheduled_tasks SET status = 'running', updated_at = ? \
             WHERE id = ? AND status = 'pending'",
        )
        .bind(now_db())
        .bind(task.id)
        .execute(pool)
        .await?
        .rows_affected()
            == 1;
        if !claimed {
            continue;
        }

        let pool = pool.clone();
        let http = Arc::clone(http);
        let registry = registry.clone();
        tokio::spawn(async move {
            run_claimed_task(pool, http, registry, task).await;
        });
    }
    Ok(())
}

async fn run_claimed_task(
    pool: SqlitePool,
    http: Arc<Http>,
    registry: TaskRegistry,
    task: ScheduledTask,
) {
    let Some(handler) = registry.get(&task.kind) else {
        let message = format!("no handler registered for task kind `{}`", task.kind);
        tracing::error!(task_id = task.id, kind = %task.kind, "{message}");
        if let Err(error) = fail_task(&pool, &task, &message).await {
            tracing::error!(task_id = task.id, %error, "scheduler: failed to record task failure");
        }
        return;
    };

    let context = TaskContext {
        pool: pool.clone(),
        http,
        task: task.clone(),
    };

    match handler(context).await {
        Ok(()) => {
            let result = sqlx::query(
                "UPDATE scheduled_tasks SET status = 'done', updated_at = ? WHERE id = ?",
            )
            .bind(now_db())
            .bind(task.id)
            .execute(&pool)
            .await;
            if let Err(error) = result {
                tracing::error!(task_id = task.id, %error, "scheduler: failed to mark task done");
            }
        }
        Err(error) => {
            let message = error.to_string();
            tracing::warn!(
                task_id = task.id,
                kind = %task.kind,
                error = %message,
                "scheduler: task failed"
            );
            if let Err(db_error) = fail_task(&pool, &task, &message).await {
                tracing::error!(
                    task_id = task.id,
                    error = %db_error,
                    "scheduler: failed to record task failure"
                );
            }
        }
    }
}

async fn fail_task(
    pool: &SqlitePool,
    task: &ScheduledTask,
    error: &str,
) -> Result<(), sqlx::Error> {
    let attempts = task.attempts + 1;
    let now = Utc::now();

    if attempts >= task.max_attempts {
        sqlx::query(
            "UPDATE scheduled_tasks \
             SET status = 'failed', attempts = ?, last_error = ?, updated_at = ? \
             WHERE id = ?",
        )
        .bind(attempts)
        .bind(error)
        .bind(to_db(now))
        .bind(task.id)
        .execute(pool)
        .await?;
    } else {
        let run_at = now + TimeDelta::seconds(retry_backoff_secs(attempts));
        sqlx::query(
            "UPDATE scheduled_tasks \
             SET status = 'pending', attempts = ?, last_error = ?, run_at = ?, updated_at = ? \
             WHERE id = ?",
        )
        .bind(attempts)
        .bind(error)
        .bind(to_db(run_at))
        .bind(to_db(now))
        .bind(task.id)
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// Backoff before retry number `attempt` (1-based): 30s, 60s, 120s, ... capped at 30 minutes.
fn retry_backoff_secs(attempt: i64) -> i64 {
    let exponent = (attempt - 1).clamp(0, 10) as u32;
    BASE_BACKOFF_SECS
        .saturating_mul(1i64 << exponent)
        .min(MAX_BACKOFF_SECS)
}

async fn cleanup_finished(pool: &SqlitePool) -> Result<u64, sqlx::Error> {
    let cutoff = to_db(Utc::now() - TimeDelta::hours(FINISHED_RETENTION_HOURS));
    let result = sqlx::query(
        "DELETE FROM scheduled_tasks \
         WHERE status IN ('done', 'cancelled') AND updated_at < ?",
    )
    .bind(cutoff)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(retry_backoff_secs(1), 30);
        assert_eq!(retry_backoff_secs(2), 60);
        assert_eq!(retry_backoff_secs(3), 120);
        assert_eq!(retry_backoff_secs(7), 1_800);
        assert_eq!(retry_backoff_secs(50), 1_800);
        assert_eq!(retry_backoff_secs(0), 30);
    }

    #[tokio::test]
    async fn enqueue_and_cancel_task() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(42);
        let run_at = Utc::now() + TimeDelta::seconds(60);
        let id = enqueue_task(
            &pool,
            Some(guild),
            "tempban_expire",
            &serde_json::json!({"case": 7}),
            run_at,
        )
        .await
        .expect("enqueue");

        let task: ScheduledTask = sqlx::query_as(
            "SELECT id, guild_id, kind, payload_json, run_at, status, attempts, max_attempts, \
                    last_error, created_at, updated_at \
             FROM scheduled_tasks WHERE id = ?",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .expect("fetch task");
        assert_eq!(task.status, "pending");
        assert_eq!(task.kind, "tempban_expire");
        assert_eq!(task.guild_id.as_deref(), Some("42"));
        assert_eq!(task.payload_json, r#"{"case":7}"#);
        assert_eq!(task.attempts, 0);
        assert_eq!(task.max_attempts, 5);
        assert_eq!(task.run_at, to_db(run_at));

        assert!(cancel_task(&pool, id).await.expect("cancel"));
        assert!(!cancel_task(&pool, id).await.expect("second cancel"));
        let status: String = sqlx::query_scalar("SELECT status FROM scheduled_tasks WHERE id = ?")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("status");
        assert_eq!(status, "cancelled");
    }

    #[tokio::test]
    async fn cancel_pending_for_guild_only_touches_matching_rows() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(42);
        let other_guild = GuildId::new(43);
        let run_at = Utc::now() + TimeDelta::seconds(60);
        let payload = serde_json::json!({});

        let first = enqueue_task(&pool, Some(guild), "automod.raid_end", &payload, run_at)
            .await
            .expect("first");
        let second = enqueue_task(&pool, Some(guild), "automod.raid_end", &payload, run_at)
            .await
            .expect("second");
        let other_kind = enqueue_task(&pool, Some(guild), "mod.tempban_expire", &payload, run_at)
            .await
            .expect("other kind");
        let other_guild_task = enqueue_task(
            &pool,
            Some(other_guild),
            "automod.raid_end",
            &payload,
            run_at,
        )
        .await
        .expect("other guild");

        let cancelled = cancel_pending_for_guild(&pool, guild, "automod.raid_end")
            .await
            .expect("cancel");
        assert_eq!(cancelled, 2);

        let status_of = |id: i64| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, String>("SELECT status FROM scheduled_tasks WHERE id = ?")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .expect("status")
            }
        };
        assert_eq!(status_of(first).await, "cancelled");
        assert_eq!(status_of(second).await, "cancelled");
        assert_eq!(status_of(other_kind).await, "pending");
        assert_eq!(status_of(other_guild_task).await, "pending");

        // Nothing left to cancel the second time around.
        assert_eq!(
            cancel_pending_for_guild(&pool, guild, "automod.raid_end")
                .await
                .expect("cancel again"),
            0
        );
    }
}
