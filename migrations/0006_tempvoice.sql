-- Temp Voice: join-to-create hub configuration and active temporary channels.

CREATE TABLE IF NOT EXISTS tempvoice_settings (
    guild_id TEXT PRIMARY KEY REFERENCES guilds(guild_id) ON DELETE CASCADE,
    creator_channel_id TEXT,
    category_id TEXT,
    name_template TEXT NOT NULL DEFAULT '{user}''s channel',
    user_limit INTEGER NOT NULL DEFAULT 0 CHECK (user_limit BETWEEN 0 AND 99),
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS temp_voice_channels (
    channel_id TEXT PRIMARY KEY,
    guild_id TEXT NOT NULL REFERENCES guilds(guild_id) ON DELETE CASCADE,
    owner_id TEXT NOT NULL,
    control_message_id TEXT,
    locked INTEGER NOT NULL DEFAULT 0 CHECK (locked IN (0, 1)),
    hidden INTEGER NOT NULL DEFAULT 0 CHECK (hidden IN (0, 1)),
    user_limit INTEGER NOT NULL DEFAULT 0 CHECK (user_limit BETWEEN 0 AND 99),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_temp_voice_channels_guild ON temp_voice_channels (guild_id, owner_id);
