-- A light record of how the owner has been feeling: a level and an optional short note, logged
-- by the owner with /mood or proposed by the companion and approved. Private to the owner; used
-- only to make the companion gentler, never to pressure.
CREATE TABLE mood_entries (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    level TEXT NOT NULL CHECK (level IN ('great', 'good', 'okay', 'low', 'rough')),
    note TEXT CHECK (
        note IS NULL
        OR (length(trim(note)) > 0 AND length(CAST(note AS BLOB)) <= 200
            AND instr(note, char(10)) = 0)
    ),
    local_date TEXT NOT NULL CHECK (
        length(local_date) = 10 AND date(local_date) = local_date
    ),
    source TEXT NOT NULL CHECK (source IN ('owner', 'companion')),
    idempotency_key TEXT NOT NULL CHECK (length(idempotency_key) BETWEEN 1 AND 512),
    logged_at_unix INTEGER NOT NULL CHECK (logged_at_unix >= 0),
    UNIQUE (user_id, idempotency_key)
) STRICT;

CREATE INDEX mood_entries_by_time_idx ON mood_entries (user_id, logged_at_unix DESC);

CREATE TRIGGER mood_entries_daily_limit
BEFORE INSERT ON mood_entries
WHEN (
    SELECT COUNT(*) FROM mood_entries
    WHERE user_id = NEW.user_id AND local_date = NEW.local_date
) >= 3
BEGIN
    SELECT RAISE(ABORT, 'mood daily limit reached');
END;
