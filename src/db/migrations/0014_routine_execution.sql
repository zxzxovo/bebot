-- Migration 0014: routine claim identity, versioned write-back and crash-recovery state (P1-12).
--
-- A routine run is claimed before it starts. `claim_token` stamps the claimed period,
-- `claimed_at` is the claim time and the origin of the lease, and `run_version` is bumped by
-- every claim, edit, toggle and completion. Completion writes back with a compare-and-swap on
-- (claim_token, run_version), so a stale snapshot can never overwrite a newer routine:
-- disabling, editing or deleting a routine while a run is in flight makes that run's
-- write-back lose. The disabled row stays disabled, the new schedule stays, a deleted row is
-- never resurrected. The message the run already produced keeps its real delivery result.
--
-- last_status gains 'unknown': the attempt happened but its result is unconfirmed (the process
-- died mid-run, or the platform outcome could not be confirmed). 'error' stays the explicit
-- failure. An unknown delivery is never resent automatically; recovery advances the schedule
-- past the interrupted period instead.
--
-- SQLite cannot relax a CHECK constraint, so the table is rebuilt with every row copied
-- verbatim: same ids, same plan fields, same last_status / last_error.

PRAGMA foreign_keys = OFF;

BEGIN;

CREATE TABLE routines_v14 (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    schedule_kind TEXT NOT NULL CHECK (schedule_kind IN ('once', 'daily', 'weekly', 'interval')),
    schedule_spec TEXT NOT NULL,
    prompt TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    last_run_at TEXT,
    next_run_at TEXT,
    last_status TEXT NOT NULL DEFAULT 'idle'
        CHECK (last_status IN ('idle', 'ok', 'error', 'unknown')),
    last_error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    run_version INTEGER NOT NULL DEFAULT 0,
    claim_token TEXT,
    claimed_at TEXT
);

INSERT INTO routines_v14 (
    id, name, conversation_id, schedule_kind, schedule_spec, prompt, enabled,
    last_run_at, next_run_at, last_status, last_error, created_at, updated_at,
    run_version, claim_token, claimed_at
)
SELECT
    id, name, conversation_id, schedule_kind, schedule_spec, prompt, enabled,
    last_run_at, next_run_at, last_status, last_error, created_at, updated_at,
    0, NULL, NULL
FROM routines;

DROP TABLE routines;
ALTER TABLE routines_v14 RENAME TO routines;

CREATE INDEX IF NOT EXISTS idx_routines_due
    ON routines(enabled, next_run_at);

COMMIT;

PRAGMA foreign_keys = ON;
