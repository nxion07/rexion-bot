-- Security & backups: anti-nuke limits, whitelist, incident history, server backups.

CREATE TABLE IF NOT EXISTS security_settings (
    guild_id TEXT PRIMARY KEY REFERENCES guilds(guild_id) ON DELETE CASCADE,
    antinuke_enabled INTEGER NOT NULL DEFAULT 0 CHECK (antinuke_enabled IN (0, 1)),
    window_secs INTEGER NOT NULL DEFAULT 60 CHECK (window_secs BETWEEN 10 AND 600),
    channel_delete_limit INTEGER NOT NULL DEFAULT 3 CHECK (channel_delete_limit BETWEEN 1 AND 50),
    role_delete_limit INTEGER NOT NULL DEFAULT 3 CHECK (role_delete_limit BETWEEN 1 AND 50),
    ban_limit INTEGER NOT NULL DEFAULT 5 CHECK (ban_limit BETWEEN 1 AND 50),
    kick_limit INTEGER NOT NULL DEFAULT 5 CHECK (kick_limit BETWEEN 1 AND 50),
    lockdown INTEGER NOT NULL DEFAULT 0 CHECK (lockdown IN (0, 1)),
    lockdown_until TEXT,
    lockdown_state_json TEXT,
    backup_interval_hours INTEGER NOT NULL DEFAULT 0 CHECK (backup_interval_hours BETWEEN 0 AND 168),
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS security_whitelist (
    guild_id TEXT NOT NULL REFERENCES guilds(guild_id) ON DELETE CASCADE,
    user_id TEXT NOT NULL,
    added_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (guild_id, user_id)
);

CREATE TABLE IF NOT EXISTS security_incidents (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    guild_id TEXT NOT NULL REFERENCES guilds(guild_id) ON DELETE CASCADE,
    executor_id TEXT NOT NULL,
    executor_tag TEXT NOT NULL DEFAULT '',
    action TEXT NOT NULL,
    triggers INTEGER NOT NULL DEFAULT 0,
    roles_removed INTEGER NOT NULL DEFAULT 0,
    detail TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_security_incidents_guild
    ON security_incidents (guild_id, created_at DESC);

CREATE TABLE IF NOT EXISTS server_backups (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    guild_id TEXT NOT NULL REFERENCES guilds(guild_id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'manual' CHECK (kind IN ('manual', 'auto')),
    snapshot_json TEXT NOT NULL,
    roles_count INTEGER NOT NULL DEFAULT 0,
    channels_count INTEGER NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_server_backups_guild
    ON server_backups (guild_id, created_at DESC);
