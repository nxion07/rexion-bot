-- Moderation: case history and warning escalation rules.

CREATE TABLE IF NOT EXISTS cases (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    guild_id TEXT NOT NULL,
    action TEXT NOT NULL,
    target_id TEXT NOT NULL,
    target_tag TEXT NOT NULL,
    moderator_id TEXT NOT NULL,
    moderator_tag TEXT NOT NULL,
    reason TEXT NOT NULL,
    duration_secs INTEGER,
    task_id INTEGER,
    revoked INTEGER NOT NULL DEFAULT 0 CHECK (revoked IN (0, 1)),
    resolved_at TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_cases_guild ON cases (guild_id, id DESC);
CREATE INDEX IF NOT EXISTS idx_cases_target ON cases (guild_id, target_id, id DESC);
CREATE INDEX IF NOT EXISTS idx_cases_action ON cases (guild_id, action, id DESC);

CREATE TABLE IF NOT EXISTS escalation_rules (
    guild_id TEXT NOT NULL,
    warn_count INTEGER NOT NULL CHECK (warn_count BETWEEN 1 AND 100),
    action TEXT NOT NULL CHECK (action IN ('timeout', 'kick', 'ban')),
    duration_secs INTEGER,
    created_at TEXT NOT NULL,
    PRIMARY KEY (guild_id, warn_count)
);
