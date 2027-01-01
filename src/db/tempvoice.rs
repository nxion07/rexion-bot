//! Temp Voice storage: per-guild hub configuration and active temporary channels.

use poise::serenity_prelude::{ChannelId, GuildId, MessageId, UserId};
use sqlx::SqlitePool;

use crate::core::duration::now_db;
use crate::db::models::{TempVoiceChannel, TempVoiceSettings};
use crate::db::settings;

/// Default template used when a guild has not customized its channel naming.
pub const DEFAULT_NAME_TEMPLATE: &str = "{user}'s channel";

// ---------------------------------------------------------------------------------------------
// Guild configuration
// ---------------------------------------------------------------------------------------------

/// Loads the guild's Temp Voice settings, creating the default row on first use.
pub async fn get_settings(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<TempVoiceSettings, sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    sqlx::query(
        "INSERT INTO tempvoice_settings (guild_id, name_template, updated_at) VALUES (?, ?, ?) \
         ON CONFLICT(guild_id) DO NOTHING",
    )
    .bind(guild_id.get().to_string())
    .bind(DEFAULT_NAME_TEMPLATE)
    .bind(now_db())
    .execute(pool)
    .await?;

    sqlx::query_as(
        "SELECT guild_id, creator_channel_id, category_id, name_template, user_limit, updated_at \
         FROM tempvoice_settings WHERE guild_id = ?",
    )
    .bind(guild_id.get().to_string())
    .fetch_one(pool)
    .await
}

/// Persists the editable Temp Voice configuration for a guild.
pub async fn save_settings(pool: &SqlitePool, row: &TempVoiceSettings) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE tempvoice_settings SET creator_channel_id = ?, category_id = ?, \
             name_template = ?, user_limit = ?, updated_at = ? \
         WHERE guild_id = ?",
    )
    .bind(&row.creator_channel_id)
    .bind(&row.category_id)
    .bind(&row.name_template)
    .bind(row.user_limit)
    .bind(now_db())
    .bind(&row.guild_id)
    .execute(pool)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Active temporary channels
// ---------------------------------------------------------------------------------------------

pub async fn insert_channel(pool: &SqlitePool, row: &TempVoiceChannel) -> Result<(), sqlx::Error> {
    if let Ok(guild_id) = row.guild_id.parse::<u64>() {
        settings::ensure_guild(pool, GuildId::new(guild_id)).await?;
    }
    let now = now_db();
    sqlx::query(
        "INSERT INTO temp_voice_channels \
             (channel_id, guild_id, owner_id, control_message_id, locked, hidden, user_limit, \
              created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.channel_id)
    .bind(&row.guild_id)
    .bind(&row.owner_id)
    .bind(&row.control_message_id)
    .bind(row.locked)
    .bind(row.hidden)
    .bind(row.user_limit)
    .bind(if row.created_at.is_empty() {
        &now
    } else {
        &row.created_at
    })
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_channel(
    pool: &SqlitePool,
    channel_id: &str,
) -> Result<Option<TempVoiceChannel>, sqlx::Error> {
    sqlx::query_as(
        "SELECT channel_id, guild_id, owner_id, control_message_id, locked, hidden, user_limit, \
                created_at, updated_at \
         FROM temp_voice_channels WHERE channel_id = ?",
    )
    .bind(channel_id)
    .fetch_optional(pool)
    .await
}

/// Returns the oldest tracked channel owned by `owner_id` in this guild.
pub async fn get_owned(
    pool: &SqlitePool,
    guild_id: GuildId,
    owner_id: UserId,
) -> Result<Option<TempVoiceChannel>, sqlx::Error> {
    sqlx::query_as(
        "SELECT channel_id, guild_id, owner_id, control_message_id, locked, hidden, user_limit, \
                created_at, updated_at \
         FROM temp_voice_channels \
         WHERE guild_id = ? AND owner_id = ? \
         ORDER BY created_at ASC, channel_id ASC LIMIT 1",
    )
    .bind(guild_id.get().to_string())
    .bind(owner_id.get().to_string())
    .fetch_optional(pool)
    .await
}

pub async fn list_active(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<Vec<TempVoiceChannel>, sqlx::Error> {
    sqlx::query_as(
        "SELECT channel_id, guild_id, owner_id, control_message_id, locked, hidden, user_limit, \
                created_at, updated_at \
         FROM temp_voice_channels WHERE guild_id = ? \
         ORDER BY created_at ASC, channel_id ASC",
    )
    .bind(guild_id.get().to_string())
    .fetch_all(pool)
    .await
}

pub async fn count_active(pool: &SqlitePool, guild_id: GuildId) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COUNT(*) FROM temp_voice_channels WHERE guild_id = ?")
        .bind(guild_id.get().to_string())
        .fetch_one(pool)
        .await
}

pub async fn update_control_message(
    pool: &SqlitePool,
    channel_id: &str,
    message_id: Option<MessageId>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE temp_voice_channels SET control_message_id = ?, updated_at = ? \
         WHERE channel_id = ?",
    )
    .bind(message_id.map(|id| id.get().to_string()))
    .bind(now_db())
    .bind(channel_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Updates the lock/hidden flags and user limit of a tracked channel.
pub async fn update_state(
    pool: &SqlitePool,
    channel_id: &str,
    locked: bool,
    hidden: bool,
    user_limit: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE temp_voice_channels SET locked = ?, hidden = ?, user_limit = ?, updated_at = ? \
         WHERE channel_id = ?",
    )
    .bind(if locked { 1_i64 } else { 0_i64 })
    .bind(if hidden { 1_i64 } else { 0_i64 })
    .bind(user_limit)
    .bind(now_db())
    .bind(channel_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn update_owner(
    pool: &SqlitePool,
    channel_id: &str,
    owner_id: UserId,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE temp_voice_channels SET owner_id = ?, updated_at = ? WHERE channel_id = ?")
        .bind(owner_id.get().to_string())
        .bind(now_db())
        .bind(channel_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn delete_channel(pool: &SqlitePool, channel_id: &str) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM temp_voice_channels WHERE channel_id = ?")
        .bind(channel_id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Removes every tracked channel row for a guild and returns how many were removed.
pub async fn delete_for_guild(pool: &SqlitePool, guild_id: GuildId) -> Result<u64, sqlx::Error> {
    let result = sqlx::query("DELETE FROM temp_voice_channels WHERE guild_id = ?")
        .bind(guild_id.get().to_string())
        .execute(pool)
        .await?;
    Ok(result.rows_affected())
}

// ---------------------------------------------------------------------------------------------
// Row helpers
// ---------------------------------------------------------------------------------------------

impl TempVoiceSettings {
    pub fn creator_channel(&self) -> Option<ChannelId> {
        self.creator_channel_id
            .as_deref()
            .and_then(|raw| raw.parse::<u64>().ok())
            .map(ChannelId::new)
    }

    pub fn category(&self) -> Option<ChannelId> {
        self.category_id
            .as_deref()
            .and_then(|raw| raw.parse::<u64>().ok())
            .map(ChannelId::new)
    }
}

impl TempVoiceChannel {
    pub fn channel(&self) -> Option<ChannelId> {
        self.channel_id.parse::<u64>().ok().map(ChannelId::new)
    }

    pub fn guild(&self) -> Option<GuildId> {
        self.guild_id.parse::<u64>().ok().map(GuildId::new)
    }

    pub fn owner(&self) -> Option<UserId> {
        self.owner_id.parse::<u64>().ok().map(UserId::new)
    }

    pub fn control_message(&self) -> Option<MessageId> {
        self.control_message_id
            .as_deref()
            .and_then(|raw| raw.parse::<u64>().ok())
            .map(MessageId::new)
    }

    pub fn is_locked(&self) -> bool {
        self.locked != 0
    }

    pub fn is_hidden(&self) -> bool {
        self.hidden != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    fn sample_channel(channel: u64, guild: GuildId, owner: UserId) -> TempVoiceChannel {
        TempVoiceChannel {
            channel_id: channel.to_string(),
            guild_id: guild.get().to_string(),
            owner_id: owner.get().to_string(),
            control_message_id: None,
            locked: 0,
            hidden: 0,
            user_limit: 0,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[tokio::test]
    async fn settings_defaults_and_round_trip() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(1);

        let defaults = get_settings(&pool, guild).await.expect("defaults");
        assert!(defaults.creator_channel().is_none());
        assert!(defaults.category().is_none());
        assert_eq!(defaults.name_template, DEFAULT_NAME_TEMPLATE);
        assert_eq!(defaults.user_limit, 0);

        let mut changed = defaults.clone();
        changed.creator_channel_id = Some("100".to_owned());
        changed.category_id = Some("200".to_owned());
        changed.name_template = "{user} room".to_owned();
        changed.user_limit = 12;
        save_settings(&pool, &changed).await.expect("save");

        let loaded = get_settings(&pool, guild).await.expect("reload");
        assert_eq!(loaded.creator_channel(), Some(ChannelId::new(100)));
        assert_eq!(loaded.category(), Some(ChannelId::new(200)));
        assert_eq!(loaded.name_template, "{user} room");
        assert_eq!(loaded.user_limit, 12);
    }

    #[tokio::test]
    async fn channel_rows_are_scoped_per_guild_and_owner() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(1);
        let other = GuildId::new(2);
        let owner = UserId::new(10);

        insert_channel(&pool, &sample_channel(1000, guild, owner))
            .await
            .expect("insert first");
        insert_channel(&pool, &sample_channel(1001, guild, owner))
            .await
            .expect("insert second");
        insert_channel(&pool, &sample_channel(2000, other, owner))
            .await
            .expect("insert other guild");

        assert_eq!(count_active(&pool, guild).await.unwrap(), 2);
        assert_eq!(count_active(&pool, other).await.unwrap(), 1);

        let owned = get_owned(&pool, guild, owner)
            .await
            .unwrap()
            .expect("owned");
        assert_eq!(owned.channel(), Some(ChannelId::new(1000)));
        assert!(get_owned(&pool, guild, UserId::new(11))
            .await
            .unwrap()
            .is_none());

        let active = list_active(&pool, guild).await.unwrap();
        assert_eq!(active.len(), 2);
        assert_eq!(active[0].channel_id, "1000");
        assert_eq!(active[1].channel_id, "1001");

        update_state(&pool, "1000", true, true, 5)
            .await
            .expect("update state");
        update_control_message(&pool, "1000", Some(MessageId::new(77)))
            .await
            .expect("update control message");
        update_owner(&pool, "1000", UserId::new(11))
            .await
            .expect("update owner");

        let changed = get_channel(&pool, "1000").await.unwrap().expect("reload");
        assert!(changed.is_locked());
        assert!(changed.is_hidden());
        assert_eq!(changed.user_limit, 5);
        assert_eq!(changed.owner(), Some(UserId::new(11)));
        assert_eq!(changed.control_message(), Some(MessageId::new(77)));
        assert_eq!(changed.guild(), Some(guild));

        // The original owner still has the second channel as their oldest row.
        let still_owned = get_owned(&pool, guild, owner)
            .await
            .unwrap()
            .expect("owned");
        assert_eq!(still_owned.channel(), Some(ChannelId::new(1001)));

        assert!(delete_channel(&pool, "1000").await.unwrap());
        assert!(!delete_channel(&pool, "1000").await.unwrap());
        assert!(get_channel(&pool, "1000").await.unwrap().is_none());

        assert_eq!(delete_for_guild(&pool, guild).await.unwrap(), 1);
        assert!(list_active(&pool, guild).await.unwrap().is_empty());
        assert_eq!(list_active(&pool, other).await.unwrap().len(), 1);
    }
}
