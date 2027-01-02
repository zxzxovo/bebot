-- Existing routines keep their original behavior. An empty list means the target conversation only.
ALTER TABLE routines ADD COLUMN history_yesterday INTEGER NOT NULL DEFAULT 0 CHECK (history_yesterday IN (0, 1));
ALTER TABLE routines ADD COLUMN history_sources_json TEXT NOT NULL DEFAULT '[]';
