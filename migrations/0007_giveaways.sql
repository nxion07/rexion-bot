-- Giveaways: scheduled draws with entry requirements, entries and winner history.

CREATE TABLE IF NOT EXISTS giveaways (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    guild_id TEXT NOT NULL REFERENCES guilds(guild_id) ON DELETE CASCADE,
    channel_id TEXT NOT NULL,
    message_id TEXT,
    host_id TEXT NOT NULL,
    prize TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    winners_count INTEGER NOT NULL DEFAULT 1 CHECK (winners_count BETWEEN 1 AND 20),
    required_role_id TEXT,
    min_account_age_days INTEGER NOT NULL DEFAULT 0
        CHECK (min_account_age_days BETWEEN 0 AND 365),
    ends_at TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'active'
        CHECK (status IN ('active', 'ended', 'cancelled')),
    task_id INTEGER,
    announced INTEGER NOT NULL DEFAULT 0 CHECK (announced IN (0, 1)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_giveaways_guild_status ON giveaways (guild_id, status);

CREATE TABLE IF NOT EXISTS giveaway_entries (
    giveaway_id INTEGER NOT NULL REFERENCES giveaways(id) ON DELETE CASCADE,
    guild_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    entered_at TEXT NOT NULL,
    PRIMARY KEY (giveaway_id, user_id)
);

CREATE INDEX IF NOT EXISTS idx_giveaway_entries_guild ON giveaway_entries (guild_id, user_id);

CREATE TABLE IF NOT EXISTS giveaway_winners (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    giveaway_id INTEGER NOT NULL REFERENCES giveaways(id) ON DELETE CASCADE,
    guild_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    won_at TEXT NOT NULL,
    rerolled INTEGER NOT NULL DEFAULT 0 CHECK (rerolled IN (0, 1))
);

CREATE INDEX IF NOT EXISTS idx_giveaway_winners_giveaway
    ON giveaway_winners (giveaway_id, rerolled);
