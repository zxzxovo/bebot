-- Migration 0015: per-tool default configuration stored on each built-in tool setting row

ALTER TABLE tool_settings ADD COLUMN config_json TEXT NOT NULL DEFAULT '{}';
