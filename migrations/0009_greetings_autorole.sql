-- Welcome / goodbye messages with custom GIFs, and member / bot auto roles.

CREATE TABLE IF NOT EXISTS greeting_settings (
    guild_id TEXT NOT NULL REFERENCES guilds(guild_id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('welcome', 'goodbye')),
    channel_id TEXT,
    message TEXT NOT NULL DEFAULT '',
    color INTEGER NOT NULL DEFAULT 9133302,
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    gif_data BLOB,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (guild_id, kind)
);

CREATE TABLE IF NOT EXISTS autorole_settings (
    guild_id TEXT PRIMARY KEY REFERENCES guilds(guild_id) ON DELETE CASCADE,
    member_role_id TEXT,
    bot_role_id TEXT,
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    updated_at TEXT NOT NULL
);
