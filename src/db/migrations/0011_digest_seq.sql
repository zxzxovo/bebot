-- Migration 0011: stable message sequence for forward digest paging and atomic cursors

ALTER TABLE messages ADD COLUMN seq INTEGER;

-- Existing rows keep their insertion order as a stable, persistent sequence.
UPDATE messages SET seq = rowid;

CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_seq
    ON messages(seq);

ALTER TABLE conversations ADD COLUMN last_digest_msg_seq INTEGER;
