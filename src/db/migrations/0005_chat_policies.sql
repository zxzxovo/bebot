-- Migration 0005: Upgrade group_policies to unified chat_policies and add manual access lists

CREATE TABLE IF NOT EXISTS chat_policies (
    channel TEXT NOT NULL CHECK (channel IN ('telegram', 'qq')),
    external_id TEXT NOT NULL,
    is_group INTEGER NOT NULL DEFAULT 1,
    reply_mode TEXT NOT NULL DEFAULT 'mention_only'
        CHECK (reply_mode IN ('mention_only', 'smart', 'active', 'muted')),
    cooldown_seconds INTEGER NOT NULL DEFAULT 120,
    daily_proactive_limit INTEGER NOT NULL DEFAULT 20,
    quiet_hours_start TEXT,
    quiet_hours_end TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (channel, external_id)
);

-- Migrate existing group_policies rows seamlessly without losing user settings
INSERT OR IGNORE INTO chat_policies (
    channel, external_id, is_group, reply_mode,
    cooldown_seconds, daily_proactive_limit,
    quiet_hours_start, quiet_hours_end, updated_at
)
SELECT
    c.channel,
    c.external_id,
    c.is_group,
    gp.reply_mode,
    gp.cooldown_seconds,
    gp.daily_proactive_limit,
    gp.quiet_hours_start,
    gp.quiet_hours_end,
    gp.updated_at
FROM group_policies gp
JOIN conversations c ON c.id = gp.conversation_id
WHERE c.channel IN ('telegram', 'qq')
  AND c.external_id IS NOT NULL
  AND trim(c.external_id) <> '';

DROP TABLE IF EXISTS group_policies;

CREATE TABLE IF NOT EXISTS chat_access_lists (
    id TEXT PRIMARY KEY,
    list_mode TEXT NOT NULL CHECK (list_mode IN ('whitelist', 'blacklist')),
    channel TEXT NOT NULL CHECK (channel IN ('telegram', 'qq')),
    external_id TEXT NOT NULL,
    is_group INTEGER NOT NULL DEFAULT 1,
    label TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    UNIQUE(list_mode, channel, external_id)
);

CREATE INDEX IF NOT EXISTS idx_chat_access_lists_lookup
    ON chat_access_lists(list_mode, channel, external_id);
