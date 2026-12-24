-- Preserve exact source conversation IDs independently of conversation lifetime.
-- Legacy rows remain unassociated (NULL); no name-based backfill is safe.
ALTER TABLE group_lore ADD COLUMN conversation_id TEXT;
ALTER TABLE episodes ADD COLUMN conversation_id TEXT;

CREATE INDEX IF NOT EXISTS idx_group_lore_conversation
    ON group_lore(conversation_id);
CREATE INDEX IF NOT EXISTS idx_episodes_conversation
    ON episodes(conversation_id);
