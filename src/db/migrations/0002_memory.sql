-- Migration 0002: Three-layer companion memory (People, Group Lore, Episodes)

CREATE TABLE IF NOT EXISTS people (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    nickname TEXT,
    relationship TEXT NOT NULL DEFAULT '常驻群友',
    summary TEXT NOT NULL DEFAULT '',
    traits_json TEXT NOT NULL DEFAULT '[]',
    last_seen_at TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS person_identities (
    id TEXT PRIMARY KEY,
    person_id TEXT NOT NULL REFERENCES people(id) ON DELETE CASCADE,
    channel TEXT NOT NULL CHECK (channel IN ('web', 'telegram', 'qq')),
    handle TEXT NOT NULL,
    display_name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(channel, handle)
);

CREATE TABLE IF NOT EXISTS group_lore (
    id TEXT PRIMARY KEY,
    group_name TEXT NOT NULL,
    channel TEXT NOT NULL CHECK (channel IN ('web', 'telegram', 'qq')),
    phrase TEXT NOT NULL,
    meaning TEXT NOT NULL,
    origin TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS episodes (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    scope_label TEXT NOT NULL,
    channel TEXT NOT NULL CHECK (channel IN ('web', 'telegram', 'qq')),
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'resolved')),
    summary TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_person_identities_person
    ON person_identities(person_id);

CREATE INDEX IF NOT EXISTS idx_person_identities_lookup
    ON person_identities(channel, handle);

CREATE INDEX IF NOT EXISTS idx_group_lore_group
    ON group_lore(group_name, updated_at DESC);

CREATE INDEX IF NOT EXISTS idx_episodes_status_updated
    ON episodes(status, updated_at DESC);
