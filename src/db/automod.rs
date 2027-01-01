//! AutoMod storage: message filter settings, blocked words, exemptions, raid state and
//! verification panel configuration.

use chrono::{DateTime, TimeDelta, Utc};
use poise::serenity_prelude::{ChannelId, GuildId, MessageId, RoleId};
use sqlx::SqlitePool;

use crate::core::duration::{now_db, parse_db, to_db};
use crate::db::models::{AutomodSettings, BlockedWord, RaidSettings, VerificationSettings};
use crate::db::settings;

// ---------------------------------------------------------------------------------------------
// Filter settings
// ---------------------------------------------------------------------------------------------

/// Loads the guild's AutoMod settings, creating the default row on first use.
pub async fn get_automod_settings(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<AutomodSettings, sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    sqlx::query(
        "INSERT INTO automod_settings (guild_id, updated_at) VALUES (?, ?) \
         ON CONFLICT(guild_id) DO NOTHING",
    )
    .bind(guild_id.get().to_string())
    .bind(now_db())
    .execute(pool)
    .await?;

    sqlx::query_as(
        "SELECT guild_id, block_invites, block_links, block_caps, caps_percent, \
                block_duplicates, duplicate_threshold, mention_limit, spam_enabled, \
                spam_threshold, spam_window_secs, action, timeout_secs, updated_at \
         FROM automod_settings WHERE guild_id = ?",
    )
    .bind(guild_id.get().to_string())
    .fetch_one(pool)
    .await
}

/// Persists every editable AutoMod setting for a guild.
pub async fn save_automod_settings(
    pool: &SqlitePool,
    settings_row: &AutomodSettings,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE automod_settings SET block_invites = ?, block_links = ?, block_caps = ?, \
             caps_percent = ?, block_duplicates = ?, duplicate_threshold = ?, mention_limit = ?, \
             spam_enabled = ?, spam_threshold = ?, spam_window_secs = ?, action = ?, \
             timeout_secs = ?, updated_at = ? \
         WHERE guild_id = ?",
    )
    .bind(settings_row.block_invites)
    .bind(settings_row.block_links)
    .bind(settings_row.block_caps)
    .bind(settings_row.caps_percent)
    .bind(settings_row.block_duplicates)
    .bind(settings_row.duplicate_threshold)
    .bind(settings_row.mention_limit)
    .bind(settings_row.spam_enabled)
    .bind(settings_row.spam_threshold)
    .bind(settings_row.spam_window_secs)
    .bind(&settings_row.action)
    .bind(settings_row.timeout_secs)
    .bind(now_db())
    .bind(&settings_row.guild_id)
    .execute(pool)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Blocked words
// ---------------------------------------------------------------------------------------------

pub async fn list_blocked_words(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<Vec<BlockedWord>, sqlx::Error> {
    sqlx::query_as(
        "SELECT guild_id, word, whole_word, created_at FROM automod_blocked_words \
         WHERE guild_id = ? ORDER BY word ASC",
    )
    .bind(guild_id.get().to_string())
    .fetch_all(pool)
    .await
}

pub async fn get_blocked_word(
    pool: &SqlitePool,
    guild_id: GuildId,
    word: &str,
) -> Result<Option<BlockedWord>, sqlx::Error> {
    sqlx::query_as(
        "SELECT guild_id, word, whole_word, created_at FROM automod_blocked_words \
         WHERE guild_id = ? AND word = ?",
    )
    .bind(guild_id.get().to_string())
    .bind(word)
    .fetch_optional(pool)
    .await
}

/// Adds a blocked word or updates its `whole_word` flag.
pub async fn add_blocked_word(
    pool: &SqlitePool,
    guild_id: GuildId,
    word: &str,
    whole_word: bool,
) -> Result<(), sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    sqlx::query(
        "INSERT INTO automod_blocked_words (guild_id, word, whole_word, created_at) \
         VALUES (?, ?, ?, ?) \
         ON CONFLICT(guild_id, word) DO UPDATE SET whole_word = excluded.whole_word",
    )
    .bind(guild_id.get().to_string())
    .bind(word)
    .bind(if whole_word { 1_i64 } else { 0_i64 })
    .bind(now_db())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn remove_blocked_word(
    pool: &SqlitePool,
    guild_id: GuildId,
    word: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM automod_blocked_words WHERE guild_id = ? AND word = ?")
        .bind(guild_id.get().to_string())
        .bind(word)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn clear_blocked_words(pool: &SqlitePool, guild_id: GuildId) -> Result<u64, sqlx::Error> {
    let result = sqlx::query("DELETE FROM automod_blocked_words WHERE guild_id = ?")
        .bind(guild_id.get().to_string())
        .execute(pool)
        .await?;
    Ok(result.rows_affected())
}

// ---------------------------------------------------------------------------------------------
// Exemptions
// ---------------------------------------------------------------------------------------------

pub async fn list_exempt_channels(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<Vec<ChannelId>, sqlx::Error> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT channel_id FROM automod_exempt_channels WHERE guild_id = ? ORDER BY channel_id",
    )
    .bind(guild_id.get().to_string())
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(raw,)| raw.parse::<u64>().ok().map(ChannelId::new))
        .collect())
}

/// Marks a channel as exempt. Returns `true` when it was newly added.
pub async fn add_exempt_channel(
    pool: &SqlitePool,
    guild_id: GuildId,
    channel_id: ChannelId,
) -> Result<bool, sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    let result = sqlx::query(
        "INSERT INTO automod_exempt_channels (guild_id, channel_id) VALUES (?, ?) \
         ON CONFLICT(guild_id, channel_id) DO NOTHING",
    )
    .bind(guild_id.get().to_string())
    .bind(channel_id.get().to_string())
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn remove_exempt_channel(
    pool: &SqlitePool,
    guild_id: GuildId,
    channel_id: ChannelId,
) -> Result<bool, sqlx::Error> {
    let result =
        sqlx::query("DELETE FROM automod_exempt_channels WHERE guild_id = ? AND channel_id = ?")
            .bind(guild_id.get().to_string())
            .bind(channel_id.get().to_string())
            .execute(pool)
            .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn list_exempt_roles(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<Vec<RoleId>, sqlx::Error> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT role_id FROM automod_exempt_roles WHERE guild_id = ? ORDER BY role_id",
    )
    .bind(guild_id.get().to_string())
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(raw,)| raw.parse::<u64>().ok().map(RoleId::new))
        .collect())
}

/// Marks a role as exempt. Returns `true` when it was newly added.
pub async fn add_exempt_role(
    pool: &SqlitePool,
    guild_id: GuildId,
    role_id: RoleId,
) -> Result<bool, sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    let result = sqlx::query(
        "INSERT INTO automod_exempt_roles (guild_id, role_id) VALUES (?, ?) \
         ON CONFLICT(guild_id, role_id) DO NOTHING",
    )
    .bind(guild_id.get().to_string())
    .bind(role_id.get().to_string())
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn remove_exempt_role(
    pool: &SqlitePool,
    guild_id: GuildId,
    role_id: RoleId,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM automod_exempt_roles WHERE guild_id = ? AND role_id = ?")
        .bind(guild_id.get().to_string())
        .bind(role_id.get().to_string())
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

// ---------------------------------------------------------------------------------------------
// Raid protection
// ---------------------------------------------------------------------------------------------

pub async fn get_raid_settings(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<RaidSettings, sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    sqlx::query(
        "INSERT INTO automod_raid (guild_id, updated_at) VALUES (?, ?) \
         ON CONFLICT(guild_id) DO NOTHING",
    )
    .bind(guild_id.get().to_string())
    .bind(now_db())
    .execute(pool)
    .await?;

    sqlx::query_as(
        "SELECT guild_id, enabled, join_threshold, window_secs, min_account_age_hours, \
                lock_minutes, lockdown, lockdown_until, updated_at \
         FROM automod_raid WHERE guild_id = ?",
    )
    .bind(guild_id.get().to_string())
    .fetch_one(pool)
    .await
}

/// Persists the raid configuration. Does not touch the live lockdown state.
pub async fn save_raid_settings(
    pool: &SqlitePool,
    raid_row: &RaidSettings,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE automod_raid SET enabled = ?, join_threshold = ?, window_secs = ?, \
             min_account_age_hours = ?, lock_minutes = ?, updated_at = ? \
         WHERE guild_id = ?",
    )
    .bind(raid_row.enabled)
    .bind(raid_row.join_threshold)
    .bind(raid_row.window_secs)
    .bind(raid_row.min_account_age_hours)
    .bind(raid_row.lock_minutes)
    .bind(now_db())
    .bind(&raid_row.guild_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Sets or clears the active lockdown state.
pub async fn set_lockdown(
    pool: &SqlitePool,
    guild_id: GuildId,
    active: bool,
    until: Option<DateTime<Utc>>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE automod_raid SET lockdown = ?, lockdown_until = ?, updated_at = ? \
         WHERE guild_id = ?",
    )
    .bind(if active { 1_i64 } else { 0_i64 })
    .bind(until.map(to_db))
    .bind(now_db())
    .bind(guild_id.get().to_string())
    .execute(pool)
    .await?;
    Ok(())
}

/// Records a join and returns how many joins that guild saw within the last `window_secs`.
pub async fn record_join(
    pool: &SqlitePool,
    guild_id: GuildId,
    user_id: u64,
    window_secs: i64,
) -> Result<i64, sqlx::Error> {
    let now = Utc::now();
    let cutoff = to_db(now - TimeDelta::seconds(window_secs.clamp(1, 3_600)));
    let guild = guild_id.get().to_string();

    sqlx::query("INSERT INTO automod_joins (guild_id, user_id, joined_at) VALUES (?, ?, ?)")
        .bind(&guild)
        .bind(user_id.to_string())
        .bind(to_db(now))
        .execute(pool)
        .await?;

    sqlx::query("DELETE FROM automod_joins WHERE guild_id = ? AND joined_at < ?")
        .bind(&guild)
        .bind(&cutoff)
        .execute(pool)
        .await?;

    sqlx::query_scalar("SELECT COUNT(*) FROM automod_joins WHERE guild_id = ? AND joined_at >= ?")
        .bind(&guild)
        .bind(&cutoff)
        .fetch_one(pool)
        .await
}

/// Drops join history for a guild (used when raid protection is turned off).
pub async fn clear_joins(pool: &SqlitePool, guild_id: GuildId) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM automod_joins WHERE guild_id = ?")
        .bind(guild_id.get().to_string())
        .execute(pool)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Verification panel
// ---------------------------------------------------------------------------------------------

pub async fn get_verification(
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<VerificationSettings, sqlx::Error> {
    settings::ensure_guild(pool, guild_id).await?;
    sqlx::query(
        "INSERT INTO automod_verification (guild_id, updated_at) VALUES (?, ?) \
         ON CONFLICT(guild_id) DO NOTHING",
    )
    .bind(guild_id.get().to_string())
    .bind(now_db())
    .execute(pool)
    .await?;

    sqlx::query_as(
        "SELECT guild_id, enabled, role_id, channel_id, message_id, updated_at \
         FROM automod_verification WHERE guild_id = ?",
    )
    .bind(guild_id.get().to_string())
    .fetch_one(pool)
    .await
}

pub async fn save_verification(
    pool: &SqlitePool,
    verification_row: &VerificationSettings,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE automod_verification SET enabled = ?, role_id = ?, channel_id = ?, \
             message_id = ?, updated_at = ? \
         WHERE guild_id = ?",
    )
    .bind(verification_row.enabled)
    .bind(&verification_row.role_id)
    .bind(&verification_row.channel_id)
    .bind(&verification_row.message_id)
    .bind(now_db())
    .bind(&verification_row.guild_id)
    .execute(pool)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Row helpers
// ---------------------------------------------------------------------------------------------

impl AutomodSettings {
    pub fn blocks_invites(&self) -> bool {
        self.block_invites != 0
    }

    pub fn blocks_links(&self) -> bool {
        self.block_links != 0
    }

    pub fn blocks_caps(&self) -> bool {
        self.block_caps != 0
    }

    pub fn blocks_duplicates(&self) -> bool {
        self.block_duplicates != 0
    }

    pub fn spam_on(&self) -> bool {
        self.spam_enabled != 0
    }
}

impl RaidSettings {
    pub fn is_enabled(&self) -> bool {
        self.enabled != 0
    }

    pub fn lockdown_until_dt(&self) -> Option<DateTime<Utc>> {
        self.lockdown_until
            .as_deref()
            .and_then(|raw| parse_db(raw).ok())
    }

    /// True while the lockdown is flagged on and its deadline has not passed.
    pub fn lockdown_active(&self, now: DateTime<Utc>) -> bool {
        if self.lockdown == 0 {
            return false;
        }
        match self.lockdown_until_dt() {
            Some(until) => until > now,
            None => true,
        }
    }
}

impl VerificationSettings {
    pub fn is_enabled(&self) -> bool {
        self.enabled != 0
    }

    pub fn role(&self) -> Option<RoleId> {
        self.role_id
            .as_deref()
            .and_then(|raw| raw.parse::<u64>().ok())
            .map(RoleId::new)
    }

    pub fn channel(&self) -> Option<ChannelId> {
        self.channel_id
            .as_deref()
            .and_then(|raw| raw.parse::<u64>().ok())
            .map(ChannelId::new)
    }

    pub fn message(&self) -> Option<MessageId> {
        self.message_id
            .as_deref()
            .and_then(|raw| raw.parse::<u64>().ok())
            .map(MessageId::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[tokio::test]
    async fn automod_settings_defaults_and_round_trip() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(1);

        let defaults = get_automod_settings(&pool, guild).await.expect("defaults");
        assert!(!defaults.blocks_invites());
        assert!(!defaults.blocks_links());
        assert!(!defaults.blocks_caps());
        assert_eq!(defaults.caps_percent, 70);
        assert!(!defaults.blocks_duplicates());
        assert_eq!(defaults.duplicate_threshold, 3);
        assert_eq!(defaults.mention_limit, 0);
        assert!(!defaults.spam_on());
        assert_eq!(defaults.spam_threshold, 5);
        assert_eq!(defaults.spam_window_secs, 5);
        assert_eq!(defaults.action, "delete");
        assert_eq!(defaults.timeout_secs, 600);

        let mut changed = defaults.clone();
        changed.block_invites = 1;
        changed.block_caps = 1;
        changed.caps_percent = 85;
        changed.mention_limit = 6;
        changed.spam_enabled = 1;
        changed.action = "timeout".to_owned();
        changed.timeout_secs = 1_800;
        save_automod_settings(&pool, &changed).await.expect("save");

        let loaded = get_automod_settings(&pool, guild).await.expect("reload");
        assert!(loaded.blocks_invites());
        assert!(loaded.blocks_caps());
        assert_eq!(loaded.caps_percent, 85);
        assert_eq!(loaded.mention_limit, 6);
        assert!(loaded.spam_on());
        assert_eq!(loaded.action, "timeout");
        assert_eq!(loaded.timeout_secs, 1_800);
    }

    #[tokio::test]
    async fn blocked_words_crud_is_per_guild() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(1);
        let other = GuildId::new(2);

        add_blocked_word(&pool, guild, "scam", false)
            .await
            .expect("add");
        add_blocked_word(&pool, guild, "spam", true)
            .await
            .expect("add");
        add_blocked_word(&pool, other, "scam", false)
            .await
            .expect("other add");

        let words = list_blocked_words(&pool, guild).await.expect("list");
        assert_eq!(words.len(), 2);
        assert_eq!(words[0].word, "scam");
        assert_eq!(words[0].whole_word, 0);
        assert_eq!(words[1].word, "spam");
        assert_eq!(words[1].whole_word, 1);

        // Re-adding updates the whole-word flag instead of duplicating.
        add_blocked_word(&pool, guild, "scam", true)
            .await
            .expect("update");
        let scam = get_blocked_word(&pool, guild, "scam")
            .await
            .expect("get")
            .expect("exists");
        assert_eq!(scam.whole_word, 1);
        assert_eq!(
            list_blocked_words(&pool, guild).await.expect("list").len(),
            2
        );

        assert!(remove_blocked_word(&pool, guild, "scam")
            .await
            .expect("remove"));
        assert!(!remove_blocked_word(&pool, guild, "scam")
            .await
            .expect("remove again"));
        assert_eq!(clear_blocked_words(&pool, guild).await.expect("clear"), 1);
        assert!(list_blocked_words(&pool, guild).await.unwrap().is_empty());
        assert_eq!(list_blocked_words(&pool, other).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn exemptions_toggle() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(1);
        let channel = ChannelId::new(100);
        let role = RoleId::new(200);

        assert!(add_exempt_channel(&pool, guild, channel)
            .await
            .expect("add channel"));
        assert!(!add_exempt_channel(&pool, guild, channel)
            .await
            .expect("add channel again"));
        assert_eq!(
            list_exempt_channels(&pool, guild).await.expect("channels"),
            vec![channel]
        );
        assert!(remove_exempt_channel(&pool, guild, channel)
            .await
            .expect("remove channel"));
        assert!(list_exempt_channels(&pool, guild).await.unwrap().is_empty());

        assert!(add_exempt_role(&pool, guild, role).await.expect("add role"));
        assert!(!add_exempt_role(&pool, guild, role)
            .await
            .expect("add role again"));
        assert_eq!(
            list_exempt_roles(&pool, guild).await.expect("roles"),
            vec![role]
        );
        assert!(remove_exempt_role(&pool, guild, role)
            .await
            .expect("remove role"));
        assert!(list_exempt_roles(&pool, guild).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn raid_join_counting_and_lockdown_state() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(1);

        let defaults = get_raid_settings(&pool, guild).await.expect("defaults");
        assert!(!defaults.is_enabled());
        assert_eq!(defaults.join_threshold, 10);
        assert_eq!(defaults.window_secs, 60);
        assert_eq!(defaults.min_account_age_hours, 24);
        assert_eq!(defaults.lock_minutes, 30);
        assert!(!defaults.lockdown_active(Utc::now()));

        let first = record_join(&pool, guild, 10, 60).await.expect("join 1");
        let second = record_join(&pool, guild, 11, 60).await.expect("join 2");
        let third = record_join(&pool, guild, 12, 60).await.expect("join 3");
        assert_eq!((first, second, third), (1, 2, 3));
        // Other guilds do not count toward this guild's joins.
        assert_eq!(
            record_join(&pool, GuildId::new(2), 10, 60).await.unwrap(),
            1
        );

        clear_joins(&pool, guild).await.expect("clear");
        assert_eq!(record_join(&pool, guild, 13, 60).await.unwrap(), 1);

        let mut changed = defaults.clone();
        changed.enabled = 1;
        changed.join_threshold = 5;
        changed.window_secs = 30;
        save_raid_settings(&pool, &changed).await.expect("save");
        let loaded = get_raid_settings(&pool, guild).await.expect("reload");
        assert!(loaded.is_enabled());
        assert_eq!(loaded.join_threshold, 5);
        assert_eq!(loaded.window_secs, 30);

        let until = Utc::now() + TimeDelta::minutes(10);
        set_lockdown(&pool, guild, true, Some(until))
            .await
            .expect("lock");
        let locked = get_raid_settings(&pool, guild).await.expect("locked");
        assert!(locked.lockdown_active(Utc::now()));
        let past = get_raid_settings(&pool, guild).await.unwrap();
        assert!(!past.lockdown_active(Utc::now() + TimeDelta::hours(1)));

        set_lockdown(&pool, guild, false, None)
            .await
            .expect("unlock");
        let open = get_raid_settings(&pool, guild).await.expect("open");
        assert!(!open.lockdown_active(Utc::now()));
        assert!(open.lockdown_until.is_none());
    }

    #[tokio::test]
    async fn verification_round_trip_and_parsers() {
        let pool = db::init_memory().await.expect("memory database");
        let guild = GuildId::new(1);

        let initial = get_verification(&pool, guild).await.expect("initial");
        assert!(!initial.is_enabled());
        assert!(initial.role().is_none());
        assert!(initial.channel().is_none());
        assert!(initial.message().is_none());

        let saved = VerificationSettings {
            guild_id: guild.get().to_string(),
            enabled: 1,
            role_id: Some("55".to_owned()),
            channel_id: Some("66".to_owned()),
            message_id: Some("77".to_owned()),
            updated_at: String::new(),
        };
        save_verification(&pool, &saved).await.expect("save");
        let loaded = get_verification(&pool, guild).await.expect("reload");
        assert!(loaded.is_enabled());
        assert_eq!(loaded.role(), Some(RoleId::new(55)));
        assert_eq!(loaded.channel(), Some(ChannelId::new(66)));
        assert_eq!(loaded.message(), Some(MessageId::new(77)));
    }
}
