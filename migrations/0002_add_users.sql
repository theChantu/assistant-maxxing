CREATE TABLE users (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    role TEXT NOT NULL CHECK (role IN ('admin', 'member')),
    status TEXT NOT NULL CHECK (status IN ('active', 'disabled')),
    created_at_unix INTEGER NOT NULL,
    updated_at_unix INTEGER NOT NULL
) STRICT;

CREATE TABLE user_identities (
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    provider TEXT NOT NULL CHECK (provider IN ('telegram')),
    external_id TEXT NOT NULL,
    created_at_unix INTEGER NOT NULL,
    PRIMARY KEY (provider, external_id),
    UNIQUE (user_id, provider)
) STRICT;

CREATE TABLE user_settings (
    user_id INTEGER PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    timezone TEXT NOT NULL,
    created_at_unix INTEGER NOT NULL,
    updated_at_unix INTEGER NOT NULL
) STRICT;

CREATE TABLE invite_codes (
    id TEXT PRIMARY KEY NOT NULL,
    token_hash BLOB NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    created_by_user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE RESTRICT,
    expires_at_unix INTEGER NOT NULL,
    redeemed_by_user_id INTEGER REFERENCES users (id) ON DELETE RESTRICT,
    redeemed_at_unix INTEGER,
    created_at_unix INTEGER NOT NULL,
    CHECK (expires_at_unix > created_at_unix)
) STRICT;

-- Existing reminders could only have been created for the configured owner. The owner is promoted
-- and assigned the configured timezone during application bootstrap.
INSERT INTO users (id, role, status, created_at_unix, updated_at_unix)
SELECT DISTINCT chat_id, 'member', 'disabled', unixepoch(), unixepoch()
FROM reminders;

INSERT INTO user_identities (user_id, provider, external_id, created_at_unix)
SELECT id, 'telegram', CAST(id AS TEXT), unixepoch()
FROM users;

INSERT INTO user_settings (user_id, timezone, created_at_unix, updated_at_unix)
SELECT id, 'UTC', unixepoch(), unixepoch()
FROM users;

DROP INDEX reminders_due_idx;
ALTER TABLE reminders RENAME TO reminders_legacy;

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

INSERT INTO reminders (
    id,
    user_id,
    chat_id,
    content,
    due_at_unix,
    status,
    attempt_count,
    next_attempt_at_unix,
    claimed_at_unix,
    last_error,
    created_at_unix,
    delivered_at_unix,
    cancelled_at_unix
)
SELECT
    id,
    chat_id,
    chat_id,
    content,
    due_at_unix,
    status,
    attempt_count,
    next_attempt_at_unix,
    claimed_at_unix,
    last_error,
    created_at_unix,
    delivered_at_unix,
    cancelled_at_unix
FROM reminders_legacy;

DROP TABLE reminders_legacy;

CREATE INDEX reminders_due_idx
    ON reminders (status, next_attempt_at_unix);

CREATE INDEX reminders_user_idx
    ON reminders (user_id, status, due_at_unix);
