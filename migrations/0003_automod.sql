-- AutoMod & anti-spam: filter settings, blocked words, exemptions, raid protection, verification.

CREATE TABLE IF NOT EXISTS automod_settings (
    guild_id TEXT PRIMARY KEY REFERENCES guilds(guild_id) ON DELETE CASCADE,
    block_invites INTEGER NOT NULL DEFAULT 0 CHECK (block_invites IN (0, 1)),
    block_links INTEGER NOT NULL DEFAULT 0 CHECK (block_links IN (0, 1)),
    block_caps INTEGER NOT NULL DEFAULT 0 CHECK (block_caps IN (0, 1)),
    caps_percent INTEGER NOT NULL DEFAULT 70 CHECK (caps_percent BETWEEN 50 AND 100),
    block_duplicates INTEGER NOT NULL DEFAULT 0 CHECK (block_duplicates IN (0, 1)),
    duplicate_threshold INTEGER NOT NULL DEFAULT 3 CHECK (duplicate_threshold BETWEEN 2 AND 10),
    mention_limit INTEGER NOT NULL DEFAULT 0 CHECK (mention_limit BETWEEN 0 AND 50),
    spam_enabled INTEGER NOT NULL DEFAULT 0 CHECK (spam_enabled IN (0, 1)),
    spam_threshold INTEGER NOT NULL DEFAULT 5 CHECK (spam_threshold BETWEEN 2 AND 30),
    spam_window_secs INTEGER NOT NULL DEFAULT 5 CHECK (spam_window_secs BETWEEN 2 AND 60),
    action TEXT NOT NULL DEFAULT 'delete' CHECK (action IN ('delete', 'timeout', 'warn')),
    timeout_secs INTEGER NOT NULL DEFAULT 600 CHECK (timeout_secs BETWEEN 1 AND 2419200),
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS automod_blocked_words (
    guild_id TEXT NOT NULL REFERENCES guilds(guild_id) ON DELETE CASCADE,
    word TEXT NOT NULL,
    whole_word INTEGER NOT NULL DEFAULT 0 CHECK (whole_word IN (0, 1)),
    created_at TEXT NOT NULL,
    PRIMARY KEY (guild_id, word)
);

CREATE TABLE IF NOT EXISTS automod_exempt_channels (
    guild_id TEXT NOT NULL REFERENCES guilds(guild_id) ON DELETE CASCADE,
    channel_id TEXT NOT NULL,
    PRIMARY KEY (guild_id, channel_id)
);

CREATE TABLE IF NOT EXISTS automod_exempt_roles (
    guild_id TEXT NOT NULL REFERENCES guilds(guild_id) ON DELETE CASCADE,
    role_id TEXT NOT NULL,
    PRIMARY KEY (guild_id, role_id)
);

CREATE TABLE IF NOT EXISTS automod_raid (
    guild_id TEXT PRIMARY KEY REFERENCES guilds(guild_id) ON DELETE CASCADE,
    enabled INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0, 1)),
    join_threshold INTEGER NOT NULL DEFAULT 10 CHECK (join_threshold BETWEEN 3 AND 200),
    window_secs INTEGER NOT NULL DEFAULT 60 CHECK (window_secs BETWEEN 10 AND 600),
    min_account_age_hours INTEGER NOT NULL DEFAULT 24 CHECK (min_account_age_hours BETWEEN 0 AND 8760),
    lock_minutes INTEGER NOT NULL DEFAULT 30 CHECK (lock_minutes BETWEEN 1 AND 1440),
    lockdown INTEGER NOT NULL DEFAULT 0 CHECK (lockdown IN (0, 1)),
    lockdown_until TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS automod_joins (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    guild_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    joined_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_automod_joins_guild_time ON automod_joins (guild_id, joined_at);

CREATE TABLE IF NOT EXISTS automod_verification (
    guild_id TEXT PRIMARY KEY REFERENCES guilds(guild_id) ON DELETE CASCADE,
    enabled INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0, 1)),
    role_id TEXT,
    channel_id TEXT,
    message_id TEXT,
    updated_at TEXT NOT NULL
);
