CREATE TABLE IF NOT EXISTS person_memories (
    id TEXT PRIMARY KEY,
    person_id TEXT NOT NULL REFERENCES people(id) ON DELETE CASCADE,
    event_date TEXT NOT NULL,
    event_text TEXT NOT NULL,
    source_label TEXT,
    conversation_id TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_person_memories_person
    ON person_memories(person_id, event_date, created_at);
