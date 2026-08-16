CREATE TABLE reminders (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(id)) > 0),
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    delivery_transport TEXT NOT NULL CHECK (length(trim(delivery_transport)) > 0),
    delivery_address TEXT NOT NULL CHECK (length(trim(delivery_address)) > 0),
    content TEXT NOT NULL
        CHECK (length(trim(content, char(9) || char(10) || char(11) || char(12) || char(13) || char(32))) > 0)
        CHECK (length(CAST(content AS BLOB)) <= 1500),
    creation_idempotency_key TEXT NOT NULL
        CHECK (length(trim(creation_idempotency_key, char(9) || char(10) || char(11) || char(12) || char(13) || char(32))) > 0)
        CHECK (length(CAST(creation_idempotency_key AS BLOB)) <= 512),
    cancellation_idempotency_key TEXT
        CHECK (cancellation_idempotency_key IS NULL OR (
            length(trim(cancellation_idempotency_key, char(9) || char(10) || char(11) || char(12) || char(13) || char(32))) > 0
            AND length(CAST(cancellation_idempotency_key AS BLOB)) <= 512
        )),
    due_at_unix INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'processing', 'delivered', 'cancelled')),
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    next_attempt_at_unix INTEGER NOT NULL,
    claimed_at_unix INTEGER,
    last_error TEXT CHECK (last_error IS NULL OR length(trim(last_error)) > 0),
    created_at_unix INTEGER NOT NULL CHECK (created_at_unix >= 0),
    delivered_at_unix INTEGER,
    cancelled_at_unix INTEGER,
    CHECK (next_attempt_at_unix >= due_at_unix),
    CHECK (due_at_unix > created_at_unix),
    CHECK (claimed_at_unix IS NULL OR claimed_at_unix >= created_at_unix),
    CHECK (delivered_at_unix IS NULL OR (
        delivered_at_unix >= created_at_unix AND delivered_at_unix >= due_at_unix
    )),
    CHECK (cancelled_at_unix IS NULL OR cancelled_at_unix >= created_at_unix),
    CHECK (
        (status = 'pending'
            AND claimed_at_unix IS NULL
            AND delivered_at_unix IS NULL
            AND cancelled_at_unix IS NULL
            AND cancellation_idempotency_key IS NULL)
        OR (status = 'processing'
            AND attempt_count > 0
            AND claimed_at_unix IS NOT NULL
            AND delivered_at_unix IS NULL
            AND cancelled_at_unix IS NULL
            AND cancellation_idempotency_key IS NULL)
        OR (status = 'delivered'
            AND attempt_count > 0
            AND claimed_at_unix IS NULL
            AND last_error IS NULL
            AND delivered_at_unix IS NOT NULL
            AND cancelled_at_unix IS NULL
            AND cancellation_idempotency_key IS NULL)
        OR (status = 'cancelled'
            AND claimed_at_unix IS NULL
            AND last_error IS NULL
            AND delivered_at_unix IS NULL
            AND cancelled_at_unix IS NOT NULL
            AND cancellation_idempotency_key IS NOT NULL)
    )
) STRICT;

CREATE UNIQUE INDEX reminders_creation_idempotency_idx
    ON reminders (user_id, creation_idempotency_key);

CREATE UNIQUE INDEX reminders_cancellation_idempotency_idx
    ON reminders (user_id, cancellation_idempotency_key)
    WHERE cancellation_idempotency_key IS NOT NULL;

CREATE TRIGGER reminders_creation_key_action_conflict
BEFORE INSERT ON reminders
WHEN EXISTS (
    SELECT 1
    FROM reminders
    WHERE user_id = NEW.user_id
        AND cancellation_idempotency_key = NEW.creation_idempotency_key
)
BEGIN
    SELECT RAISE(ABORT, 'reminder idempotency key action conflict');
END;

CREATE TRIGGER reminders_cancellation_key_action_conflict
BEFORE UPDATE OF cancellation_idempotency_key ON reminders
WHEN NEW.cancellation_idempotency_key IS NOT NULL AND EXISTS (
    SELECT 1
    FROM reminders
    WHERE user_id = NEW.user_id
        AND creation_idempotency_key = NEW.cancellation_idempotency_key
)
BEGIN
    SELECT RAISE(ABORT, 'reminder idempotency key action conflict');
END;

CREATE INDEX reminders_due_idx
    ON reminders (status, next_attempt_at_unix);

CREATE INDEX reminders_user_idx
    ON reminders (user_id, due_at_unix, created_at_unix, id);
