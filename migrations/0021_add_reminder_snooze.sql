CREATE TABLE reminder_snooze_receipts (
    user_id INTEGER NOT NULL,
    idempotency_key TEXT NOT NULL CHECK (
        length(trim(idempotency_key, char(9) || char(10) || char(11) || char(12) || char(13) || char(32))) > 0
        AND length(CAST(idempotency_key AS BLOB)) <= 512
    ),
    payload_hash TEXT NOT NULL CHECK (
        length(payload_hash) = 64
        AND payload_hash NOT GLOB '*[^0-9a-f]*'
    ),
    reminder_id TEXT NOT NULL,
    replacement_reminder_id TEXT NOT NULL,
    snoozed_until_unix INTEGER NOT NULL,
    created_at_unix INTEGER NOT NULL,
    PRIMARY KEY (user_id, idempotency_key),
    FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE,
    FOREIGN KEY (reminder_id, user_id) REFERENCES reminders (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (replacement_reminder_id, user_id) REFERENCES reminders (id, user_id) ON DELETE CASCADE,
    CHECK (reminder_id != replacement_reminder_id),
    CHECK (snoozed_until_unix > created_at_unix)
) STRICT;

CREATE INDEX reminder_snooze_receipts_reminder_idx
    ON reminder_snooze_receipts (user_id, reminder_id, created_at_unix);

CREATE TRIGGER reminder_snooze_receipts_key_action_conflict
BEFORE INSERT ON reminder_snooze_receipts
WHEN EXISTS (
    SELECT 1 FROM reminders
    WHERE user_id = NEW.user_id
        AND (creation_idempotency_key = NEW.idempotency_key
            OR cancellation_idempotency_key = NEW.idempotency_key)
)
BEGIN
    SELECT RAISE(ABORT, 'reminder idempotency key action conflict');
END;

CREATE TRIGGER reminders_creation_key_snooze_conflict
BEFORE INSERT ON reminders
WHEN EXISTS (
    SELECT 1 FROM reminder_snooze_receipts
    WHERE user_id = NEW.user_id AND idempotency_key = NEW.creation_idempotency_key
)
BEGIN
    SELECT RAISE(ABORT, 'reminder idempotency key action conflict');
END;

CREATE TRIGGER reminders_cancellation_key_snooze_conflict
BEFORE UPDATE OF cancellation_idempotency_key ON reminders
WHEN NEW.cancellation_idempotency_key IS NOT NULL AND EXISTS (
    SELECT 1 FROM reminder_snooze_receipts
    WHERE user_id = NEW.user_id AND idempotency_key = NEW.cancellation_idempotency_key
)
BEGIN
    SELECT RAISE(ABORT, 'reminder idempotency key action conflict');
END;
