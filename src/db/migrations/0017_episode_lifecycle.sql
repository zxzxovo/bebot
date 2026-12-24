-- Migration 0017: three-state topic lifecycle
-- Rebuild the table because SQLite cannot alter an existing CHECK constraint.
CREATE TABLE episodes_v17 (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    scope_label TEXT NOT NULL,
    channel TEXT NOT NULL CHECK (channel IN ('web', 'telegram', 'qq')),
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'stale', 'resolved')),
    summary TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    conversation_id TEXT
);

INSERT INTO episodes_v17 (
    id, title, scope_label, channel, status, summary, created_at, updated_at, conversation_id
)
SELECT id, title, scope_label, channel, status, summary, created_at, updated_at, conversation_id
FROM episodes;

DROP TABLE episodes;
ALTER TABLE episodes_v17 RENAME TO episodes;

CREATE INDEX IF NOT EXISTS idx_episodes_status_updated
    ON episodes(status, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_episodes_conversation
    ON episodes(conversation_id);
