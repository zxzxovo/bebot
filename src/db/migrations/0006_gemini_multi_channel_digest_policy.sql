-- Migration 0006: Gemini protocol, multi-account channels, message sender_handle,
-- conversation digest cursors, and extended per-chat policy fields.

PRAGMA foreign_keys = OFF;

BEGIN;

-- 1. Extend providers.protocol CHECK constraint to allow 'gemini'
CREATE TABLE providers_v6 (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    protocol TEXT NOT NULL CHECK (protocol IN ('openai_completions', 'openai_responses', 'anthropic', 'gemini')),
    base_url TEXT NOT NULL,
    api_key TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'unverified',
    models_json TEXT NOT NULL DEFAULT '[]',
    model_configs_json TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

INSERT INTO providers_v6 (id, name, protocol, base_url, api_key, status, models_json, model_configs_json, created_at, updated_at)
SELECT id, name, protocol, base_url, api_key, status, models_json, model_configs_json, created_at, updated_at
FROM providers;

DROP TABLE providers;
ALTER TABLE providers_v6 RENAME TO providers;

-- 2. Allow multiple accounts per channel kind (remove UNIQUE on channels.kind)
--    and separate proxy_url / last_error from summary
CREATE TABLE channels_v6 (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN ('web', 'telegram', 'qq')),
    name TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'disconnected',
    account_label TEXT NOT NULL DEFAULT '',
    summary TEXT NOT NULL DEFAULT '',
    secret_or_endpoint TEXT NOT NULL DEFAULT '',
    secondary_label TEXT,
    secondary_value TEXT,
    proxy_url TEXT,
    last_error TEXT,
    updated_at TEXT NOT NULL
);

INSERT INTO channels_v6 (
    id, kind, name, enabled, status, account_label, summary,
    secret_or_endpoint, secondary_label, secondary_value, proxy_url, last_error, updated_at
)
SELECT
    id, kind, name, enabled, status, account_label, summary,
    secret_or_endpoint, secondary_label, secondary_value, NULL, NULL, updated_at
FROM channels;

DROP TABLE channels;
ALTER TABLE channels_v6 RENAME TO channels;

CREATE INDEX IF NOT EXISTS idx_channels_kind ON channels(kind);

-- 3. Track channel account binding and memory digest cursors on conversations
ALTER TABLE conversations ADD COLUMN channel_account_id TEXT;
ALTER TABLE conversations ADD COLUMN last_digest_at TEXT;
ALTER TABLE conversations ADD COLUMN last_digest_msg_created_at TEXT;

-- 4. Store sender_handle on messages so batch memory digest can identify multiple speakers
ALTER TABLE messages ADD COLUMN sender_handle TEXT;

-- 5. Extend chat_policies with rich per-chat controls
ALTER TABLE chat_policies ADD COLUMN trigger_keywords TEXT NOT NULL DEFAULT '';
ALTER TABLE chat_policies ADD COLUMN context_history_limit INTEGER NOT NULL DEFAULT 24;
ALTER TABLE chat_policies ADD COLUMN reply_length TEXT NOT NULL DEFAULT 'global';
ALTER TABLE chat_policies ADD COLUMN custom_instruction TEXT NOT NULL DEFAULT '';
ALTER TABLE chat_policies ADD COLUMN allow_tools INTEGER NOT NULL DEFAULT 1;
ALTER TABLE chat_policies ADD COLUMN allow_image_gen INTEGER NOT NULL DEFAULT 1;
ALTER TABLE chat_policies ADD COLUMN allow_routine_tools INTEGER NOT NULL DEFAULT 1;
ALTER TABLE chat_policies ADD COLUMN enable_memory_digest INTEGER NOT NULL DEFAULT 1;
ALTER TABLE chat_policies ADD COLUMN allow_cross_chat_memory INTEGER NOT NULL DEFAULT 1;

COMMIT;

PRAGMA foreign_keys = ON;
