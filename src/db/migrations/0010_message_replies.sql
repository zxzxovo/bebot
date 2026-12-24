-- Migration 0010: quoted/replied-to message snapshot on outbound messages

ALTER TABLE messages ADD COLUMN reply_to_json TEXT;
