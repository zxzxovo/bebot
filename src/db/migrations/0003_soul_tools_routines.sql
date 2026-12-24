-- Migration 0003: Soul persona, group participation policies, tool toggles, and routines

CREATE TABLE IF NOT EXISTS soul_config (
    id TEXT PRIMARY KEY CHECK (id = 'default'),
    bot_name TEXT NOT NULL,
    persona TEXT NOT NULL,
    speaking_style TEXT NOT NULL,
    boundaries TEXT NOT NULL,
    quiet_hours_start TEXT,
    quiet_hours_end TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS group_policies (
    conversation_id TEXT PRIMARY KEY REFERENCES conversations(id) ON DELETE CASCADE,
    reply_mode TEXT NOT NULL DEFAULT 'mention_only'
        CHECK (reply_mode IN ('mention_only', 'smart', 'active', 'muted')),
    cooldown_seconds INTEGER NOT NULL DEFAULT 120,
    daily_proactive_limit INTEGER NOT NULL DEFAULT 20,
    quiet_hours_start TEXT,
    quiet_hours_end TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS tool_settings (
    name TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL DEFAULT 1,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS routines (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    schedule_kind TEXT NOT NULL CHECK (schedule_kind IN ('once', 'daily', 'weekly', 'interval')),
    schedule_spec TEXT NOT NULL,
    prompt TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    last_run_at TEXT,
    next_run_at TEXT,
    last_status TEXT NOT NULL DEFAULT 'idle' CHECK (last_status IN ('idle', 'ok', 'error')),
    last_error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_routines_due
    ON routines(enabled, next_run_at);
