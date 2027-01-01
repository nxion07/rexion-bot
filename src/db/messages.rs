//! Custom message storage: message settings, saved messages, auto-responses, custom commands
//! and scheduled announcements.

use poise::serenity_prelude::GuildId;
use sqlx::SqlitePool;

use crate::core::duration::now_db;
use crate::db::models::{Announcement, AutoResponse, CustomCommand, MessageSettings, SavedMessage};
use crate::db::settings;

// ---------------------------------------------------------------------------------------------
// Message settings
// ---------------------------------------------------------------------------------------------

/// Loads the guild's message settings, creating the default row on first use.
pub async fn get_message_settings(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<MessageSettings, sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    sqlx::query(
        "INSERT INTO message_settings (guild_id, updated_at) VALUES (?, ?) \
         ON CONFLICT(guild_id) DO NOTHING",
    )
    .bind(guild_id.get().to_string())
    .bind(now_db())
    .execute(pool)
    .await?;

    sqlx::query_as(
        "SELECT guild_id, command_prefix, custom_commands_enabled, auto_responses_enabled, \
                updated_at \
         FROM message_settings WHERE guild_id = ?",
    )
    .bind(guild_id.get().to_string())
    .fetch_one(pool)
    .await
}

/// Persists the prefix and the two feature toggles.
pub async fn save_message_settings(
    pool: &SqlitePool,
    row: &MessageSettings,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE message_settings SET command_prefix = ?, custom_commands_enabled = ?, \
             auto_responses_enabled = ?, updated_at = ? \
         WHERE guild_id = ?",
    )
    .bind(&row.command_prefix)
    .bind(row.custom_commands_enabled)
    .bind(row.auto_responses_enabled)
    .bind(now_db())
    .bind(&row.guild_id)
    .execute(pool)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Saved messages
// ---------------------------------------------------------------------------------------------

pub async fn list_saved_messages(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<Vec<SavedMessage>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, guild_id, name, title, body, color, created_at, updated_at \
         FROM saved_messages WHERE guild_id = ? ORDER BY name ASC",
    )
    .bind(guild_id.get().to_string())
    .fetch_all(pool)
    .await
}

pub async fn get_saved_message(
    pool: &SqlitePool,
    guild_id: GuildId,
    name: &str,
) -> Result<Option<SavedMessage>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, guild_id, name, title, body, color, created_at, updated_at \
         FROM saved_messages WHERE guild_id = ? AND name = ?",
    )
    .bind(guild_id.get().to_string())
    .bind(name)
    .fetch_optional(pool)
    .await
}

pub async fn count_saved_messages(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COUNT(*) FROM saved_messages WHERE guild_id = ?")
        .bind(guild_id.get().to_string())
        .fetch_one(pool)
        .await
}

/// Inserts a saved message or replaces the content of an existing one with the same name.
pub async fn upsert_saved_message(
    pool: &SqlitePool,
    guild_id: GuildId,
    name: &str,
    title: &str,
    body: &str,
    color: u32,
) -> Result<(), sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    let now = now_db();
    sqlx::query(
        "INSERT INTO saved_messages (guild_id, name, title, body, color, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(guild_id, name) DO UPDATE SET \
             title = excluded.title, body = excluded.body, color = excluded.color, \
             updated_at = excluded.updated_at",
    )
    .bind(guild_id.get().to_string())
    .bind(name)
    .bind(title)
    .bind(body)
    .bind(i64::from(color))
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete_saved_message(
    pool: &SqlitePool,
    guild_id: GuildId,
    name: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM saved_messages WHERE guild_id = ? AND name = ?")
        .bind(guild_id.get().to_string())
        .bind(name)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

// ---------------------------------------------------------------------------------------------
// Auto-responses
// ---------------------------------------------------------------------------------------------

pub async fn list_auto_responses(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<Vec<AutoResponse>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, guild_id, trigger, match_mode, response, delete_trigger, enabled, \
                created_at, updated_at \
         FROM auto_responses WHERE guild_id = ? ORDER BY id ASC",
    )
    .bind(guild_id.get().to_string())
    .fetch_all(pool)
    .await
}

pub async fn count_auto_responses(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COUNT(*) FROM auto_responses WHERE guild_id = ?")
        .bind(guild_id.get().to_string())
        .fetch_one(pool)
        .await
}

/// Adds an auto-response or updates the existing entry for the same trigger.
pub async fn upsert_auto_response(
    pool: &SqlitePool,
    guild_id: GuildId,
    trigger: &str,
    match_mode: &str,
    response: &str,
    delete_trigger: bool,
) -> Result<(), sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    let now = now_db();
    sqlx::query(
        "INSERT INTO auto_responses \
             (guild_id, trigger, match_mode, response, delete_trigger, enabled, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, 1, ?, ?) \
         ON CONFLICT(guild_id, trigger) DO UPDATE SET \
             match_mode = excluded.match_mode, response = excluded.response, \
             delete_trigger = excluded.delete_trigger, updated_at = excluded.updated_at",
    )
    .bind(guild_id.get().to_string())
    .bind(trigger)
    .bind(match_mode)
    .bind(response)
    .bind(if delete_trigger { 1_i64 } else { 0_i64 })
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn remove_auto_response(
    pool: &SqlitePool,
    guild_id: GuildId,
    trigger: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM auto_responses WHERE guild_id = ? AND trigger = ?")
        .bind(guild_id.get().to_string())
        .bind(trigger)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn clear_auto_responses(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query("DELETE FROM auto_responses WHERE guild_id = ?")
        .bind(guild_id.get().to_string())
        .execute(pool)
        .await?;
    Ok(result.rows_affected())
}

// ---------------------------------------------------------------------------------------------
// Custom commands
// ---------------------------------------------------------------------------------------------

pub async fn list_custom_commands(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<Vec<CustomCommand>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, guild_id, name, response, embed_title, delete_trigger, enabled, uses, \
                created_at, updated_at \
         FROM custom_commands WHERE guild_id = ? ORDER BY name ASC",
    )
    .bind(guild_id.get().to_string())
    .fetch_all(pool)
    .await
}

pub async fn get_custom_command(
    pool: &SqlitePool,
    guild_id: GuildId,
    name: &str,
) -> Result<Option<CustomCommand>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, guild_id, name, response, embed_title, delete_trigger, enabled, uses, \
                created_at, updated_at \
         FROM custom_commands WHERE guild_id = ? AND name = ?",
    )
    .bind(guild_id.get().to_string())
    .bind(name)
    .fetch_optional(pool)
    .await
}

pub async fn count_custom_commands(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COUNT(*) FROM custom_commands WHERE guild_id = ?")
        .bind(guild_id.get().to_string())
        .fetch_one(pool)
        .await
}

/// Adds a custom command or updates the existing one, preserving its use counter.
pub async fn upsert_custom_command(
    pool: &SqlitePool,
    guild_id: GuildId,
    name: &str,
    response: &str,
    embed_title: Option<&str>,
    delete_trigger: bool,
) -> Result<(), sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    let now = now_db();
    sqlx::query(
        "INSERT INTO custom_commands \
             (guild_id, name, response, embed_title, delete_trigger, enabled, uses, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, 1, 0, ?, ?) \
         ON CONFLICT(guild_id, name) DO UPDATE SET \
             response = excluded.response, embed_title = excluded.embed_title, \
             delete_trigger = excluded.delete_trigger, updated_at = excluded.updated_at",
    )
    .bind(guild_id.get().to_string())
    .bind(name)
    .bind(response)
    .bind(embed_title)
    .bind(if delete_trigger { 1_i64 } else { 0_i64 })
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn remove_custom_command(
    pool: &SqlitePool,
    guild_id: GuildId,
    name: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM custom_commands WHERE guild_id = ? AND name = ?")
        .bind(guild_id.get().to_string())
        .bind(name)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn clear_custom_commands(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query("DELETE FROM custom_commands WHERE guild_id = ?")
        .bind(guild_id.get().to_string())
        .execute(pool)
        .await?;
    Ok(result.rows_affected())
}

pub async fn increment_custom_command_uses(pool: &SqlitePool, id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE custom_commands SET uses = uses + 1 WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Announcements
// ---------------------------------------------------------------------------------------------

/// Stores a pending announcement and returns its id.
pub async fn create_announcement(
    pool: &SqlitePool,
    guild_id: GuildId,
    channel_id: &str,
    content: &str,
    run_at: &str,
    created_by: &str,
) -> Result<i64, sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    let result = sqlx::query(
        "INSERT INTO announcements \
             (guild_id, channel_id, content, run_at, status, created_by, created_at) \
         VALUES (?, ?, ?, ?, 'pending', ?, ?)",
    )
    .bind(guild_id.get().to_string())
    .bind(channel_id)
    .bind(content)
    .bind(run_at)
    .bind(created_by)
    .bind(now_db())
    .execute(pool)
    .await?;
    Ok(result.last_insert_rowid())
}

pub async fn set_announcement_task(
    pool: &SqlitePool,
    id: i64,
    task_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE announcements SET task_id = ? WHERE id = ?")
        .bind(task_id)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn get_announcement(
    pool: &SqlitePool,
    id: i64,
) -> Result<Option<Announcement>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, guild_id, channel_id, content, run_at, status, created_by, created_at, \
                sent_at, task_id \
         FROM announcements WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn list_pending_announcements(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<Vec<Announcement>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, guild_id, channel_id, content, run_at, status, created_by, created_at, \
                sent_at, task_id \
         FROM announcements WHERE guild_id = ? AND status = 'pending' \
         ORDER BY run_at ASC, id ASC",
    )
    .bind(guild_id.get().to_string())
    .fetch_all(pool)
    .await
}

pub async fn count_pending_announcements(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM announcements WHERE guild_id = ? AND status = 'pending'",
    )
    .bind(guild_id.get().to_string())
    .fetch_one(pool)
    .await
}

/// Marks a pending announcement as cancelled. Returns `true` when a row changed.
pub async fn cancel_announcement(
    pool: &SqlitePool,
    guild_id: GuildId,
    id: i64,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE announcements SET status = 'cancelled' \
         WHERE id = ? AND guild_id = ? AND status = 'pending'",
    )
    .bind(id)
    .bind(guild_id.get().to_string())
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Marks a pending announcement as sent. Returns `true` when a row changed.
pub async fn mark_announcement_sent(
    pool: &SqlitePool,
    id: i64,
    sent_at: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE announcements SET status = 'sent', sent_at = ? \
         WHERE id = ? AND status = 'pending'",
    )
    .bind(sent_at)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Marks a pending announcement as failed. Returns `true` when a row changed.
pub async fn mark_announcement_failed(pool: &SqlitePool, id: i64) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE announcements SET status = 'failed' WHERE id = ? AND status = 'pending'",
    )
    .bind(id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    fn guild() -> GuildId {
        GuildId::new(11)
    }

    #[tokio::test]
    async fn settings_defaults_and_save() {
        let pool = db::init_memory().await.expect("memory database");
        let initial = get_message_settings(&pool, guild())
            .await
            .expect("settings");
        assert_eq!(initial.command_prefix, "!");
        assert!(initial.custom_commands_on());
        assert!(initial.auto_responses_on());

        let mut changed = initial.clone();
        changed.command_prefix = "?".to_owned();
        changed.custom_commands_enabled = 0;
        changed.auto_responses_enabled = 0;
        save_message_settings(&pool, &changed).await.expect("save");

        let reloaded = get_message_settings(&pool, guild()).await.expect("reload");
        assert_eq!(reloaded.command_prefix, "?");
        assert!(!reloaded.custom_commands_on());
        assert!(!reloaded.auto_responses_on());
    }

    #[tokio::test]
    async fn saved_messages_crud_and_upsert() {
        let pool = db::init_memory().await.expect("memory database");
        assert_eq!(count_saved_messages(&pool, guild()).await.unwrap(), 0);

        upsert_saved_message(
            &pool,
            guild(),
            "rules",
            "Server rules",
            "Be nice.",
            0x112233,
        )
        .await
        .expect("insert");
        let stored = get_saved_message(&pool, guild(), "rules")
            .await
            .expect("get")
            .expect("exists");
        assert_eq!(stored.title, "Server rules");
        assert_eq!(stored.body, "Be nice.");
        assert_eq!(stored.color_u32(), 0x112233);

        // Upsert replaces content and keeps a single row.
        upsert_saved_message(&pool, guild(), "rules", "", "Updated rules.", 0x445566)
            .await
            .expect("update");
        let stored = get_saved_message(&pool, guild(), "rules")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.title, "");
        assert_eq!(stored.body, "Updated rules.");
        assert_eq!(stored.color_u32(), 0x445566);
        assert_eq!(count_saved_messages(&pool, guild()).await.unwrap(), 1);

        upsert_saved_message(&pool, guild(), "links", "Links", "https://example.com", 1)
            .await
            .unwrap();
        let names: Vec<String> = list_saved_messages(&pool, guild())
            .await
            .unwrap()
            .into_iter()
            .map(|message| message.name)
            .collect();
        assert_eq!(names, vec!["links".to_owned(), "rules".to_owned()]);

        assert!(delete_saved_message(&pool, guild(), "rules").await.unwrap());
        assert!(!delete_saved_message(&pool, guild(), "rules").await.unwrap());
        assert!(get_saved_message(&pool, guild(), "rules")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn auto_responses_upsert_list_remove_clear() {
        let pool = db::init_memory().await.expect("memory database");
        upsert_auto_response(&pool, guild(), "hello", "contains", "Hi there!", false)
            .await
            .unwrap();
        upsert_auto_response(&pool, guild(), "pricing", "contains", "See #pricing.", true)
            .await
            .unwrap();
        assert_eq!(count_auto_responses(&pool, guild()).await.unwrap(), 2);

        // Upserting the same trigger updates the row rather than adding another.
        upsert_auto_response(&pool, guild(), "hello", "exact", "Hello!", true)
            .await
            .unwrap();
        let rows = list_auto_responses(&pool, guild()).await.unwrap();
        assert_eq!(rows.len(), 2);
        let hello = rows
            .iter()
            .find(|row| row.trigger == "hello")
            .expect("hello row");
        assert_eq!(hello.match_mode, "exact");
        assert_eq!(hello.response, "Hello!");
        assert!(hello.deletes_trigger());
        assert!(hello.is_enabled());

        assert!(remove_auto_response(&pool, guild(), "hello").await.unwrap());
        assert!(!remove_auto_response(&pool, guild(), "hello").await.unwrap());
        assert_eq!(clear_auto_responses(&pool, guild()).await.unwrap(), 1);
        assert_eq!(count_auto_responses(&pool, guild()).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn custom_commands_upsert_uses_and_clear() {
        let pool = db::init_memory().await.expect("memory database");
        upsert_custom_command(
            &pool,
            guild(),
            "rules",
            "Read the rules.",
            Some("Rules"),
            false,
        )
        .await
        .unwrap();
        let stored = get_custom_command(&pool, guild(), "rules")
            .await
            .unwrap()
            .expect("exists");
        assert_eq!(stored.embed_title.as_deref(), Some("Rules"));
        assert_eq!(stored.uses, 0);

        increment_custom_command_uses(&pool, stored.id)
            .await
            .unwrap();
        increment_custom_command_uses(&pool, stored.id)
            .await
            .unwrap();

        // Updating preserves the use counter and clears the embed title when omitted.
        upsert_custom_command(&pool, guild(), "rules", "New text.", None, true)
            .await
            .unwrap();
        let updated = get_custom_command(&pool, guild(), "rules")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.response, "New text.");
        assert_eq!(updated.embed_title, None);
        assert!(updated.deletes_trigger());
        assert_eq!(updated.uses, 2);
        assert_eq!(count_custom_commands(&pool, guild()).await.unwrap(), 1);

        upsert_custom_command(&pool, guild(), "socials", "Follow us.", None, false)
            .await
            .unwrap();
        let names: Vec<String> = list_custom_commands(&pool, guild())
            .await
            .unwrap()
            .into_iter()
            .map(|command| command.name)
            .collect();
        assert_eq!(names, vec!["rules".to_owned(), "socials".to_owned()]);

        assert!(remove_custom_command(&pool, guild(), "rules")
            .await
            .unwrap());
        assert!(!remove_custom_command(&pool, guild(), "rules")
            .await
            .unwrap());
        assert_eq!(clear_custom_commands(&pool, guild()).await.unwrap(), 1);
        assert_eq!(count_custom_commands(&pool, guild()).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn announcement_lifecycle() {
        let pool = db::init_memory().await.expect("memory database");
        let run_at = "2026-01-01T00:00:00Z";
        let first = create_announcement(&pool, guild(), "100", "Hello", run_at, "42")
            .await
            .unwrap();
        let second =
            create_announcement(&pool, guild(), "100", "Later", "2026-02-01T00:00:00Z", "42")
                .await
                .unwrap();
        set_announcement_task(&pool, first, 900).await.unwrap();

        assert_eq!(
            count_pending_announcements(&pool, guild()).await.unwrap(),
            2
        );
        let pending = list_pending_announcements(&pool, guild()).await.unwrap();
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].id, first);
        assert_eq!(pending[0].task_id, Some(900));
        assert_eq!(pending[0].created_by, "42");
        assert!(pending[0].is_pending());

        // Sending only works on pending rows and records the timestamp once.
        assert!(mark_announcement_sent(&pool, first, "2026-01-01T00:00:05Z")
            .await
            .unwrap());
        assert!(
            !mark_announcement_sent(&pool, first, "2026-01-01T00:00:06Z")
                .await
                .unwrap()
        );
        let sent = get_announcement(&pool, first).await.unwrap().unwrap();
        assert_eq!(sent.status, "sent");
        assert_eq!(sent.sent_at.as_deref(), Some("2026-01-01T00:00:05Z"));

        // Cancelling works on pending rows only and is guild scoped.
        assert!(!cancel_announcement(&pool, GuildId::new(99), second)
            .await
            .unwrap());
        assert!(cancel_announcement(&pool, guild(), second).await.unwrap());
        assert!(!cancel_announcement(&pool, guild(), second).await.unwrap());

        // A failed row is no longer pending and cannot be marked sent afterwards.
        let third = create_announcement(&pool, guild(), "100", "Oops", run_at, "42")
            .await
            .unwrap();
        assert!(mark_announcement_failed(&pool, third).await.unwrap());
        assert!(!mark_announcement_failed(&pool, third).await.unwrap());
        assert!(!mark_announcement_sent(&pool, third, run_at).await.unwrap());
        let failed = get_announcement(&pool, third).await.unwrap().unwrap();
        assert_eq!(failed.status, "failed");
        assert_eq!(
            count_pending_announcements(&pool, guild()).await.unwrap(),
            0
        );
    }
}
