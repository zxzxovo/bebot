-- Migration 0009: message image attachments

ALTER TABLE messages ADD COLUMN attachments_json TEXT NOT NULL DEFAULT '[]';
