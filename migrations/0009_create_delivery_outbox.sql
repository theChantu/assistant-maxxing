CREATE TABLE delivery_outbox (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    delivery_transport TEXT NOT NULL CHECK (
        length(delivery_transport) BETWEEN 1 AND 64
        AND delivery_transport NOT GLOB '*[^a-z0-9_]*'
    ),
    delivery_address TEXT NOT NULL CHECK (
        length(trim(delivery_address)) > 0
        AND length(CAST(delivery_address AS BLOB)) <= 512
    ),
    payload_kind TEXT NOT NULL CHECK (payload_kind = 'text'),
    text_content TEXT NOT NULL CHECK (
        length(trim(text_content, char(9) || char(10) || char(11) || char(12) || char(13) || ' ')) > 0
        AND length(CAST(text_content AS BLOB)) <= 4096
    ),
    source_kind TEXT NOT NULL CHECK (source_kind = 'reminder'),
    source_id TEXT NOT NULL CHECK (length(source_id) = 36),
    purpose TEXT NOT NULL CHECK (purpose = 'notification'),
    status TEXT NOT NULL CHECK (status IN ('pending', 'sending', 'sent', 'dead', 'cancelled')),
    available_at_unix INTEGER NOT NULL,
    claim_token TEXT CHECK (claim_token IS NULL OR length(claim_token) = 36),
    claimed_at_unix INTEGER,
    created_at_unix INTEGER NOT NULL,
    sent_at_unix INTEGER,
    terminal_at_unix INTEGER,
    failure_kind TEXT CHECK (failure_kind IS NULL OR length(trim(failure_kind)) > 0),
    UNIQUE (id, user_id),
    UNIQUE (user_id, source_kind, source_id, purpose),
    FOREIGN KEY (source_id, user_id) REFERENCES reminders (id, user_id) ON DELETE CASCADE,
    CHECK (available_at_unix >= created_at_unix),
    CHECK (claimed_at_unix IS NULL OR claimed_at_unix >= created_at_unix),
    CHECK (sent_at_unix IS NULL OR sent_at_unix >= created_at_unix),
    CHECK (terminal_at_unix IS NULL OR terminal_at_unix >= created_at_unix),
    CHECK (
        (status = 'pending' AND claim_token IS NULL AND claimed_at_unix IS NULL
            AND sent_at_unix IS NULL AND terminal_at_unix IS NULL AND failure_kind IS NULL)
        OR (status = 'sending' AND claim_token IS NOT NULL AND claimed_at_unix IS NOT NULL
            AND sent_at_unix IS NULL AND terminal_at_unix IS NULL AND failure_kind IS NULL)
        OR (status = 'sent' AND claim_token IS NULL AND claimed_at_unix IS NULL
            AND sent_at_unix IS NOT NULL AND terminal_at_unix = sent_at_unix
            AND failure_kind IS NULL)
        OR (status = 'dead' AND claim_token IS NULL AND claimed_at_unix IS NULL
            AND sent_at_unix IS NULL AND terminal_at_unix IS NOT NULL
            AND failure_kind IS NOT NULL)
        OR (status = 'cancelled' AND claim_token IS NULL AND claimed_at_unix IS NULL
            AND sent_at_unix IS NULL AND terminal_at_unix IS NOT NULL
            AND failure_kind IS NULL)
    )
) STRICT;

CREATE INDEX delivery_outbox_ready_idx
    ON delivery_outbox (status, available_at_unix, created_at_unix, id);

CREATE TABLE delivery_attempts (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    outbox_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    attempt_number INTEGER NOT NULL CHECK (attempt_number BETWEEN 1 AND 5),
    claim_token TEXT NOT NULL CHECK (length(claim_token) = 36),
    status TEXT NOT NULL CHECK (
        status IN ('running', 'succeeded', 'retryable_failed', 'terminal_failed', 'interrupted')
    ),
    started_at_unix INTEGER NOT NULL,
    finished_at_unix INTEGER,
    failure_kind TEXT CHECK (failure_kind IS NULL OR length(trim(failure_kind)) > 0),
    UNIQUE (outbox_id, attempt_number),
    UNIQUE (outbox_id, claim_token),
    FOREIGN KEY (outbox_id, user_id) REFERENCES delivery_outbox (id, user_id) ON DELETE CASCADE,
    CHECK (finished_at_unix IS NULL OR finished_at_unix >= started_at_unix),
    CHECK (
        (status = 'running' AND finished_at_unix IS NULL AND failure_kind IS NULL)
        OR (status = 'succeeded' AND finished_at_unix IS NOT NULL AND failure_kind IS NULL)
        OR (status IN ('retryable_failed', 'terminal_failed', 'interrupted')
            AND finished_at_unix IS NOT NULL AND failure_kind IS NOT NULL)
    )
) STRICT;

CREATE INDEX delivery_attempts_outbox_idx
    ON delivery_attempts (user_id, outbox_id, attempt_number);

CREATE TRIGGER delivery_outbox_validate_reminder_insert
BEFORE INSERT ON delivery_outbox
WHEN NEW.source_kind = 'reminder' AND NOT EXISTS (
    SELECT 1 FROM reminders
    WHERE id = NEW.source_id AND user_id = NEW.user_id AND status = 'queued'
)
BEGIN
    SELECT RAISE(ABORT, 'outbox reminder source is invalid');
END;

CREATE TRIGGER delivery_outbox_validate_reminder_update
BEFORE UPDATE OF user_id, source_kind, source_id, purpose, status ON delivery_outbox
WHEN NEW.source_kind = 'reminder' AND NEW.status = 'pending' AND NOT EXISTS (
    SELECT 1 FROM reminders
    WHERE id = NEW.source_id AND user_id = NEW.user_id AND status = 'queued'
)
BEGIN
    SELECT RAISE(ABORT, 'outbox reminder source is invalid');
END;

CREATE TRIGGER delivery_attempts_terminal_immutable
BEFORE UPDATE ON delivery_attempts
WHEN OLD.status != 'running'
BEGIN
    SELECT RAISE(ABORT, 'terminal delivery attempt is immutable');
END;

CREATE TRIGGER delivery_attempts_validate_insert
BEFORE INSERT ON delivery_attempts
WHEN NEW.status != 'running' OR NOT EXISTS (
    SELECT 1 FROM delivery_outbox
    WHERE id = NEW.outbox_id AND user_id = NEW.user_id
        AND status = 'sending' AND claim_token = NEW.claim_token
)
BEGIN
    SELECT RAISE(ABORT, 'delivery attempt claim is invalid');
END;

CREATE TRIGGER delivery_attempts_validate_finish
BEFORE UPDATE OF status, finished_at_unix, failure_kind ON delivery_attempts
WHEN NEW.status != 'running' AND NOT EXISTS (
    SELECT 1 FROM delivery_outbox
    WHERE id = NEW.outbox_id AND user_id = NEW.user_id AND (
        (NEW.status = 'succeeded' AND status = 'sent')
        OR (NEW.status = 'retryable_failed' AND status = 'pending')
        OR (NEW.status = 'terminal_failed' AND status = 'dead')
        OR (NEW.status = 'interrupted' AND status IN ('pending', 'cancelled'))
    )
)
BEGIN
    SELECT RAISE(ABORT, 'delivery attempt result does not match outbox');
END;

CREATE TRIGGER delivery_attempts_identity_immutable
BEFORE UPDATE OF id, outbox_id, user_id, attempt_number, claim_token, started_at_unix
ON delivery_attempts
BEGIN
    SELECT RAISE(ABORT, 'delivery attempt identity is immutable');
END;

CREATE TRIGGER delivery_attempts_preserve_history
BEFORE DELETE ON delivery_attempts
WHEN EXISTS (SELECT 1 FROM delivery_outbox WHERE id = OLD.outbox_id AND user_id = OLD.user_id)
BEGIN
    SELECT RAISE(ABORT, 'delivery attempts cannot be deleted');
END;
