-- Migration 0004: Distinguish OpenAI Completions vs Responses & store detailed per-model configs

PRAGMA foreign_keys = OFF;

BEGIN;

CREATE TABLE providers_new (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    protocol TEXT NOT NULL CHECK (protocol IN ('openai_completions', 'openai_responses', 'anthropic')),
    base_url TEXT NOT NULL,
    api_key TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'unverified',
    models_json TEXT NOT NULL DEFAULT '[]',
    model_configs_json TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

INSERT INTO providers_new (id, name, protocol, base_url, api_key, status, models_json, model_configs_json, created_at, updated_at)
SELECT
    id,
    name,
    CASE
        WHEN protocol = 'anthropic' THEN 'anthropic'
        WHEN protocol = 'openai_responses' THEN 'openai_responses'
        ELSE 'openai_completions'
    END,
    base_url,
    api_key,
    status,
    models_json,
    '[]',
    created_at,
    updated_at
FROM providers;

DROP TABLE providers;
ALTER TABLE providers_new RENAME TO providers;

COMMIT;

PRAGMA foreign_keys = ON;
