CREATE TABLE calendar_sync_schedules (
    source_id TEXT PRIMARY KEY NOT NULL,
    user_id INTEGER NOT NULL,
    cadence TEXT NOT NULL CHECK (cadence IN ('hourly', 'six_hourly', 'daily')),
    status TEXT NOT NULL CHECK (status IN ('scheduled', 'claimed', 'retry_wait', 'degraded')),
    next_refresh_at_unix INTEGER,
    attempt INTEGER NOT NULL DEFAULT 0 CHECK (attempt BETWEEN 0 AND 5),
    occurrence_id TEXT NOT NULL CHECK (length(occurrence_id) = 36),
    expected_revision INTEGER NOT NULL CHECK (expected_revision >= 1),
    claim_token TEXT,
    claimed_at_unix INTEGER,
    last_error TEXT CHECK (last_error IS NULL OR last_error IN (
        'interrupted', 'source_unavailable', 'feed_too_large', 'invalid_feed',
        'event_limit', 'revision_conflict', 'internal'
    )),
    updated_at_unix INTEGER NOT NULL CHECK (updated_at_unix >= 0),
    FOREIGN KEY (source_id, user_id) REFERENCES calendar_sources (id, user_id) ON DELETE CASCADE,
    CHECK (
        (status = 'claimed' AND claim_token IS NOT NULL AND claimed_at_unix IS NOT NULL)
        OR (status != 'claimed' AND claim_token IS NULL AND claimed_at_unix IS NULL)
    ),
    CHECK (
        (status = 'degraded' AND next_refresh_at_unix IS NULL)
        OR (status != 'degraded' AND next_refresh_at_unix IS NOT NULL)
    )
) STRICT;

CREATE INDEX calendar_sync_due_idx
    ON calendar_sync_schedules (status, next_refresh_at_unix, updated_at_unix, source_id);

ALTER TABLE calendar_mutation_receipts RENAME TO calendar_mutation_receipts_old;

CREATE TABLE calendar_mutation_receipts (
    user_id INTEGER NOT NULL,
    key_hash TEXT NOT NULL CHECK (length(key_hash) = 64 AND key_hash NOT GLOB '*[^0-9a-f]*'),
    payload_hash TEXT NOT NULL CHECK (length(payload_hash) = 64 AND payload_hash NOT GLOB '*[^0-9a-f]*'),
    action TEXT NOT NULL CHECK (action IN ('add', 'refresh', 'remove', 'sync')),
    source_id TEXT NOT NULL CHECK (length(source_id) = 36),
    resulting_revision INTEGER NOT NULL CHECK (resulting_revision >= 1),
    event_count INTEGER NOT NULL DEFAULT 0 CHECK (event_count >= 0),
    created_at_unix INTEGER NOT NULL CHECK (created_at_unix >= 0),
    PRIMARY KEY (user_id, key_hash)
) STRICT;

INSERT INTO calendar_mutation_receipts
SELECT user_id, key_hash, payload_hash, action, source_id, resulting_revision, event_count,
    created_at_unix
FROM calendar_mutation_receipts_old;

DROP TABLE calendar_mutation_receipts_old;

CREATE TRIGGER calendar_mutation_receipts_immutable
BEFORE UPDATE ON calendar_mutation_receipts
BEGIN
    SELECT RAISE(ABORT, 'calendar mutation receipt is immutable');
END;
