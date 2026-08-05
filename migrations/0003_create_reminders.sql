CREATE TABLE reminders (
    id TEXT PRIMARY KEY NOT NULL,
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    chat_id INTEGER NOT NULL,
    content TEXT NOT NULL CHECK (length(trim(content)) > 0),
    due_at_unix INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'processing', 'delivered', 'cancelled')),
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    next_attempt_at_unix INTEGER NOT NULL,
    claimed_at_unix INTEGER,
    last_error TEXT,
    created_at_unix INTEGER NOT NULL,
    delivered_at_unix INTEGER,
    cancelled_at_unix INTEGER
) STRICT;

CREATE INDEX reminders_due_idx
    ON reminders (status, next_attempt_at_unix);

CREATE INDEX reminders_user_idx
    ON reminders (user_id, status, due_at_unix);
