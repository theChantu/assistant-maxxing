-- Moments worth remembering, such as "hiked Mount Tam with Sam", each on the local date it
-- happened. The owner saves them with /moment, or the companion proposes one and the owner
-- approves it. Full-text search finds them again weeks later.
CREATE TABLE moments (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    happened_on TEXT NOT NULL CHECK (
        length(happened_on) = 10 AND date(happened_on) IS NOT NULL
        AND date(happened_on) = happened_on
    ),
    text TEXT NOT NULL CHECK (
        length(trim(text)) > 0 AND length(CAST(text AS BLOB)) <= 300
        AND instr(text, char(10)) = 0
    ),
    source TEXT NOT NULL CHECK (source IN ('owner', 'companion')),
    idempotency_key TEXT NOT NULL CHECK (length(idempotency_key) BETWEEN 1 AND 512),
    created_at_unix INTEGER NOT NULL CHECK (created_at_unix >= 0),
    updated_at_unix INTEGER NOT NULL CHECK (updated_at_unix >= created_at_unix),
    UNIQUE (user_id, idempotency_key)
) STRICT;

CREATE INDEX moments_by_date_idx ON moments (user_id, happened_on DESC, created_at_unix DESC);

CREATE TRIGGER moments_limit
BEFORE INSERT ON moments
WHEN (SELECT COUNT(*) FROM moments WHERE user_id = NEW.user_id) >= 500
BEGIN
    SELECT RAISE(ABORT, 'moment limit reached');
END;

CREATE VIRTUAL TABLE moments_fts USING fts5(
    text,
    content = 'moments',
    content_rowid = 'rowid',
    tokenize = 'unicode61'
);

CREATE TRIGGER moments_fts_insert
AFTER INSERT ON moments
BEGIN
    INSERT INTO moments_fts (rowid, text) VALUES (NEW.rowid, NEW.text);
END;

CREATE TRIGGER moments_fts_delete
AFTER DELETE ON moments
BEGIN
    INSERT INTO moments_fts (moments_fts, rowid, text) VALUES ('delete', OLD.rowid, OLD.text);
END;

CREATE TRIGGER moments_fts_update
AFTER UPDATE OF text ON moments
BEGIN
    INSERT INTO moments_fts (moments_fts, rowid, text) VALUES ('delete', OLD.rowid, OLD.text);
    INSERT INTO moments_fts (rowid, text) VALUES (NEW.rowid, NEW.text);
END;
