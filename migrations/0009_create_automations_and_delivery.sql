CREATE TABLE automations (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    content TEXT NOT NULL CHECK (
        length(trim(content, char(9) || char(10) || char(11) || char(12) || char(13) || ' ')) > 0
        AND length(CAST(content AS BLOB)) <= 1500
    ),
    delivery_transport TEXT NOT NULL CHECK (
        length(delivery_transport) BETWEEN 1 AND 64
        AND delivery_transport NOT GLOB '*[^a-z0-9_]*'
    ),
    delivery_address TEXT NOT NULL CHECK (
        length(trim(delivery_address)) > 0
        AND length(CAST(delivery_address AS BLOB)) <= 512
    ),
    timezone TEXT NOT NULL CHECK (length(trim(timezone)) > 0),
    recurrence_kind TEXT NOT NULL CHECK (recurrence_kind IN ('daily', 'weekly')),
    local_time TEXT NOT NULL CHECK (
        local_time GLOB '[0-2][0-9]:[0-5][0-9]:[0-5][0-9]'
        AND substr(local_time, 1, 2) BETWEEN '00' AND '23'
    ),
    weekdays_mask INTEGER NOT NULL CHECK (weekdays_mask BETWEEN 1 AND 127),
    status TEXT NOT NULL CHECK (status IN ('active', 'paused', 'needs_attention', 'cancelled')),
    next_local_date TEXT CHECK (
        next_local_date IS NULL OR (
            next_local_date GLOB '[0-9][0-9][0-9][0-9]-[0-1][0-9]-[0-3][0-9]'
            AND substr(next_local_date, 6, 2) BETWEEN '01' AND '12'
            AND substr(next_local_date, 9, 2) BETWEEN '01' AND '31'
            AND date(next_local_date, '+0 days') = next_local_date
        )
    ),
    next_run_at_unix INTEGER,
    attention_local_date TEXT CHECK (
        attention_local_date IS NULL OR (
            attention_local_date GLOB '[0-9][0-9][0-9][0-9]-[0-1][0-9]-[0-3][0-9]'
            AND substr(attention_local_date, 6, 2) BETWEEN '01' AND '12'
            AND substr(attention_local_date, 9, 2) BETWEEN '01' AND '31'
            AND date(attention_local_date, '+0 days') = attention_local_date
        )
    ),
    attention_reason TEXT CHECK (
        attention_reason IS NULL OR attention_reason IN ('ambiguous', 'nonexistent')
    ),
    created_at_unix INTEGER NOT NULL,
    updated_at_unix INTEGER NOT NULL,
    paused_at_unix INTEGER,
    cancelled_at_unix INTEGER,
    UNIQUE (id, user_id),
    FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE,
    CHECK (
        (recurrence_kind = 'daily' AND weekdays_mask = 127)
        OR recurrence_kind = 'weekly'
    ),
    CHECK (updated_at_unix >= created_at_unix),
    CHECK (
        (status = 'active' AND next_local_date IS NOT NULL AND next_run_at_unix IS NOT NULL
            AND attention_local_date IS NULL AND attention_reason IS NULL
            AND paused_at_unix IS NULL AND cancelled_at_unix IS NULL)
        OR (status = 'needs_attention' AND next_local_date IS NULL AND next_run_at_unix IS NULL
            AND attention_local_date IS NOT NULL AND attention_reason IS NOT NULL
            AND paused_at_unix IS NULL AND cancelled_at_unix IS NULL)
        OR (status = 'paused' AND next_local_date IS NULL AND next_run_at_unix IS NULL
            AND attention_local_date IS NULL AND attention_reason IS NULL
            AND paused_at_unix IS NOT NULL AND cancelled_at_unix IS NULL)
        OR (status = 'cancelled' AND next_local_date IS NULL AND next_run_at_unix IS NULL
            AND attention_local_date IS NULL AND attention_reason IS NULL
            AND paused_at_unix IS NULL AND cancelled_at_unix IS NOT NULL)
    )
) STRICT;

CREATE INDEX automations_user_status_idx
    ON automations (user_id, status, next_run_at_unix, created_at_unix, id);

CREATE INDEX automations_due_idx
    ON automations (status, next_run_at_unix, created_at_unix, id);

CREATE TRIGGER automations_identity_immutable
BEFORE UPDATE OF id, user_id, created_at_unix ON automations
BEGIN
    SELECT RAISE(ABORT, 'automation identity is immutable');
END;

CREATE TRIGGER automations_revision_increments
BEFORE UPDATE OF revision ON automations
WHEN NEW.revision != OLD.revision + 1
BEGIN
    SELECT RAISE(ABORT, 'automation revision must increment by one');
END;

CREATE TABLE automation_occurrences (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL,
    automation_id TEXT NOT NULL CHECK (length(automation_id) = 36),
    scheduled_for_unix INTEGER NOT NULL,
    scheduled_local_date TEXT NOT NULL CHECK (
        scheduled_local_date GLOB '[0-9][0-9][0-9][0-9]-[0-1][0-9]-[0-3][0-9]'
        AND substr(scheduled_local_date, 6, 2) BETWEEN '01' AND '12'
        AND substr(scheduled_local_date, 9, 2) BETWEEN '01' AND '31'
        AND date(scheduled_local_date, '+0 days') = scheduled_local_date
    ),
    utc_offset_seconds INTEGER NOT NULL CHECK (utc_offset_seconds BETWEEN -86400 AND 86400),
    coalesced_missed_count INTEGER NOT NULL DEFAULT 0 CHECK (coalesced_missed_count >= 0),
    status TEXT NOT NULL CHECK (status IN ('queued', 'delivered', 'failed', 'cancelled')),
    created_at_unix INTEGER NOT NULL,
    delivered_at_unix INTEGER,
    failed_at_unix INTEGER,
    cancelled_at_unix INTEGER,
    UNIQUE (id, user_id),
    UNIQUE (user_id, automation_id, scheduled_for_unix),
    FOREIGN KEY (automation_id, user_id) REFERENCES automations (id, user_id) ON DELETE CASCADE,
    CHECK (
        (status = 'queued' AND delivered_at_unix IS NULL
            AND failed_at_unix IS NULL AND cancelled_at_unix IS NULL)
        OR (status = 'delivered' AND delivered_at_unix IS NOT NULL
            AND failed_at_unix IS NULL AND cancelled_at_unix IS NULL)
        OR (status = 'failed' AND delivered_at_unix IS NULL
            AND failed_at_unix IS NOT NULL AND cancelled_at_unix IS NULL)
        OR (status = 'cancelled' AND delivered_at_unix IS NULL
            AND failed_at_unix IS NULL AND cancelled_at_unix IS NOT NULL)
    )
) STRICT;

CREATE INDEX automation_occurrences_automation_idx
    ON automation_occurrences (user_id, automation_id, scheduled_for_unix DESC);

CREATE TRIGGER automation_occurrences_identity_immutable
BEFORE UPDATE OF id, user_id, automation_id, scheduled_for_unix, scheduled_local_date,
    utc_offset_seconds, coalesced_missed_count, created_at_unix ON automation_occurrences
BEGIN
    SELECT RAISE(ABORT, 'automation occurrence identity is immutable');
END;

CREATE TRIGGER automation_occurrences_terminal_immutable
BEFORE UPDATE ON automation_occurrences
WHEN OLD.status IN ('delivered', 'failed', 'cancelled')
BEGIN
    SELECT RAISE(ABORT, 'terminal automation occurrence is immutable');
END;

CREATE TABLE automation_mutation_receipts (
    user_id INTEGER NOT NULL,
    idempotency_key_sha256 TEXT NOT NULL CHECK (
        length(idempotency_key_sha256) = 64
        AND idempotency_key_sha256 NOT GLOB '*[^0-9a-f]*'
    ),
    payload_sha256 TEXT NOT NULL CHECK (
        length(payload_sha256) = 64
        AND payload_sha256 NOT GLOB '*[^0-9a-f]*'
    ),
    action TEXT NOT NULL CHECK (action IN ('create', 'pause', 'resume', 'cancel')),
    automation_id TEXT NOT NULL CHECK (length(automation_id) = 36),
    resulting_revision INTEGER NOT NULL CHECK (resulting_revision >= 1),
    handled_at_unix INTEGER NOT NULL,
    PRIMARY KEY (user_id, idempotency_key_sha256),
    FOREIGN KEY (automation_id, user_id) REFERENCES automations (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE
) STRICT;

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
    source_kind TEXT NOT NULL CHECK (source_kind IN ('reminder', 'automation_occurrence')),
    reminder_id TEXT CHECK (reminder_id IS NULL OR length(reminder_id) = 36),
    automation_occurrence_id TEXT CHECK (
        automation_occurrence_id IS NULL OR length(automation_occurrence_id) = 36
    ),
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
    FOREIGN KEY (reminder_id, user_id) REFERENCES reminders (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (automation_occurrence_id, user_id)
        REFERENCES automation_occurrences (id, user_id) ON DELETE CASCADE,
    CHECK (
        (source_kind = 'reminder' AND reminder_id IS NOT NULL
            AND automation_occurrence_id IS NULL)
        OR (source_kind = 'automation_occurrence' AND reminder_id IS NULL
            AND automation_occurrence_id IS NOT NULL)
    ),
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

CREATE UNIQUE INDEX delivery_outbox_reminder_source_idx
    ON delivery_outbox (user_id, reminder_id, purpose)
    WHERE reminder_id IS NOT NULL;

CREATE UNIQUE INDEX delivery_outbox_automation_source_idx
    ON delivery_outbox (user_id, automation_occurrence_id, purpose)
    WHERE automation_occurrence_id IS NOT NULL;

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
    WHERE id = NEW.reminder_id AND user_id = NEW.user_id AND status = 'queued'
)
BEGIN
    SELECT RAISE(ABORT, 'outbox reminder source is invalid');
END;

CREATE TRIGGER delivery_outbox_validate_reminder_update
BEFORE UPDATE OF user_id, source_kind, reminder_id, automation_occurrence_id, purpose, status
ON delivery_outbox
WHEN NEW.source_kind = 'reminder' AND NEW.status = 'pending' AND NOT EXISTS (
    SELECT 1 FROM reminders
    WHERE id = NEW.reminder_id AND user_id = NEW.user_id AND status = 'queued'
)
BEGIN
    SELECT RAISE(ABORT, 'outbox reminder source is invalid');
END;

CREATE TRIGGER delivery_outbox_validate_automation_insert
BEFORE INSERT ON delivery_outbox
WHEN NEW.source_kind = 'automation_occurrence' AND NOT EXISTS (
    SELECT 1 FROM automation_occurrences
    WHERE id = NEW.automation_occurrence_id AND user_id = NEW.user_id AND status = 'queued'
)
BEGIN
    SELECT RAISE(ABORT, 'outbox automation occurrence source is invalid');
END;

CREATE TRIGGER delivery_outbox_validate_automation_update
BEFORE UPDATE OF user_id, source_kind, reminder_id, automation_occurrence_id, purpose, status
ON delivery_outbox
WHEN NEW.source_kind = 'automation_occurrence' AND NEW.status = 'pending' AND NOT EXISTS (
    SELECT 1 FROM automation_occurrences
    WHERE id = NEW.automation_occurrence_id AND user_id = NEW.user_id AND status = 'queued'
)
BEGIN
    SELECT RAISE(ABORT, 'outbox automation occurrence source is invalid');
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
