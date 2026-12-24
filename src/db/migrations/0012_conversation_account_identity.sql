-- Migration 0012: external conversation identity becomes channel + channel_account_id + external_id
--
-- The legacy table declared UNIQUE(channel, external_id), so two accounts of the same kind
-- (two QQ or two Telegram bots) sharing an external chat were forced onto one conversation.
-- SQLite cannot drop a table-level UNIQUE constraint, so the table is rebuilt with every row
-- copied verbatim: same ids, same messages/quotes/routines/memory links, same
-- channel_account_id. Legacy external rows whose owner is unknown stay NULL and are not
-- guessed or copied onto any account.

PRAGMA foreign_keys = OFF;

BEGIN;

CREATE TABLE conversations_v12 (
    id TEXT PRIMARY KEY,
    channel TEXT NOT NULL CHECK (channel IN ('web', 'telegram', 'qq')),
    external_id TEXT,
    title TEXT NOT NULL,
    is_group INTEGER NOT NULL DEFAULT 0,
    participants_json TEXT NOT NULL DEFAULT '[]',
    last_message_preview TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    channel_account_id TEXT,
    last_digest_at TEXT,
    last_digest_msg_created_at TEXT,
    last_digest_msg_seq INTEGER
);

INSERT INTO conversations_v12 (
    id, channel, external_id, title, is_group, participants_json, last_message_preview,
    created_at, updated_at, channel_account_id, last_digest_at, last_digest_msg_created_at,
    last_digest_msg_seq
)
SELECT
    id, channel, external_id, title, is_group, participants_json, last_message_preview,
    created_at, updated_at, channel_account_id, last_digest_at, last_digest_msg_created_at,
    last_digest_msg_seq
FROM conversations;

DROP TABLE conversations;
ALTER TABLE conversations_v12 RENAME TO conversations;

CREATE INDEX IF NOT EXISTS idx_conversations_updated
    ON conversations(updated_at DESC);

-- Explicit NULL semantics: an unowned legacy row and an empty-string owner are the same ''
-- identity slot, so unowned rows stay unique per external chat and never collide with a real
-- account id. Web conversations carry external_id = id and owner 'ch-web', so any number of
-- independent web conversations coexist.
CREATE UNIQUE INDEX IF NOT EXISTS idx_conversations_external_identity
    ON conversations(channel, COALESCE(channel_account_id, ''), external_id)
    WHERE external_id IS NOT NULL;

COMMIT;

PRAGMA foreign_keys = ON;
