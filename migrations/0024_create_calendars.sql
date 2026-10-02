CREATE TABLE calendar_sources (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    name TEXT NOT NULL CHECK (
        length(trim(name, char(9) || char(10) || char(11) || char(12) || char(13) || char(32))) > 0
        AND length(CAST(name AS BLOB)) <= 120
    ),
    source_kind TEXT NOT NULL CHECK (source_kind IN ('file', 'https')),
    locator TEXT NOT NULL CHECK (length(CAST(locator AS BLOB)) BETWEEN 1 AND 2048),
    status TEXT NOT NULL CHECK (status IN ('active', 'removed')),
    created_at_unix INTEGER NOT NULL CHECK (created_at_unix >= 0),
    updated_at_unix INTEGER NOT NULL CHECK (updated_at_unix >= created_at_unix),
    refreshed_at_unix INTEGER,
    removed_at_unix INTEGER,
    UNIQUE (id, user_id),
    UNIQUE (user_id, name),
    CHECK (
        (status = 'active' AND removed_at_unix IS NULL)
        OR (status = 'removed' AND removed_at_unix IS NOT NULL)
    )
) STRICT;

CREATE INDEX calendar_sources_user_status_idx
    ON calendar_sources (user_id, status, name, id);

CREATE TABLE calendar_events (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    source_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    event_key TEXT NOT NULL CHECK (length(CAST(event_key AS BLOB)) BETWEEN 1 AND 512),
    title TEXT NOT NULL CHECK (length(CAST(title AS BLOB)) BETWEEN 1 AND 512),
    location TEXT CHECK (location IS NULL OR length(CAST(location AS BLOB)) <= 512),
    starts_at_unix INTEGER NOT NULL CHECK (starts_at_unix >= 0),
    ends_at_unix INTEGER NOT NULL CHECK (ends_at_unix > starts_at_unix),
    all_day INTEGER NOT NULL CHECK (all_day IN (0, 1)),
    UNIQUE (source_id, event_key),
    FOREIGN KEY (source_id, user_id) REFERENCES calendar_sources (id, user_id) ON DELETE CASCADE
) STRICT;

CREATE INDEX calendar_events_user_time_idx
    ON calendar_events (user_id, starts_at_unix, ends_at_unix, id);

CREATE TABLE calendar_mutation_receipts (
    user_id INTEGER NOT NULL,
    key_hash TEXT NOT NULL CHECK (length(key_hash) = 64 AND key_hash NOT GLOB '*[^0-9a-f]*'),
    payload_hash TEXT NOT NULL CHECK (length(payload_hash) = 64 AND payload_hash NOT GLOB '*[^0-9a-f]*'),
    action TEXT NOT NULL CHECK (action IN ('add', 'refresh', 'remove')),
    source_id TEXT NOT NULL CHECK (length(source_id) = 36),
    resulting_revision INTEGER NOT NULL CHECK (resulting_revision >= 1),
    event_count INTEGER NOT NULL DEFAULT 0 CHECK (event_count >= 0),
    created_at_unix INTEGER NOT NULL CHECK (created_at_unix >= 0),
    PRIMARY KEY (user_id, key_hash)
) STRICT;

CREATE TRIGGER calendar_sources_immutable_identity
BEFORE UPDATE OF id, user_id, source_kind, locator ON calendar_sources
WHEN NEW.id != OLD.id OR NEW.user_id != OLD.user_id
    OR NEW.source_kind != OLD.source_kind OR NEW.locator != OLD.locator
BEGIN
    SELECT RAISE(ABORT, 'calendar source identity is immutable');
END;

CREATE TRIGGER calendar_sources_require_next_revision
BEFORE UPDATE ON calendar_sources
WHEN NEW.revision != OLD.revision + 1
BEGIN
    SELECT RAISE(ABORT, 'calendar source revision must increment by one');
END;

CREATE TRIGGER calendar_sources_removed_immutable
BEFORE UPDATE ON calendar_sources
WHEN OLD.status = 'removed'
BEGIN
    SELECT RAISE(ABORT, 'removed calendar source is immutable');
END;

CREATE TRIGGER calendar_mutation_receipts_immutable
BEFORE UPDATE ON calendar_mutation_receipts
BEGIN
    SELECT RAISE(ABORT, 'calendar mutation receipt is immutable');
END;

ALTER TABLE user_data_restore_receipts
    ADD COLUMN calendar_source_count INTEGER NOT NULL DEFAULT 0 CHECK (calendar_source_count >= 0);
