-- The companion's owner-approved self: its name, traits, interests, and the short
-- "about me" / "about you" notes. Every change appends a revision, so history, provenance,
-- and undo never lose text. The current self is the owner's highest revision; an owner with
-- no revisions has the empty self.
CREATE TABLE companion_self_revisions (
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK (revision >= 1),
    name TEXT CHECK (
        name IS NULL OR (length(trim(name)) BETWEEN 1 AND 32 AND instr(name, char(10)) = 0)
    ),
    traits_json TEXT NOT NULL CHECK (
        json_valid(traits_json) AND json_type(traits_json) = 'array'
        AND json_array_length(traits_json) <= 5
    ),
    interests_json TEXT NOT NULL CHECK (
        json_valid(interests_json) AND json_type(interests_json) = 'array'
        AND json_array_length(interests_json) <= 5
    ),
    about_me TEXT CHECK (
        about_me IS NULL
        OR (length(trim(about_me)) > 0 AND length(CAST(about_me AS BLOB)) <= 400)
    ),
    about_you TEXT CHECK (
        about_you IS NULL
        OR (length(trim(about_you)) > 0 AND length(CAST(about_you AS BLOB)) <= 600)
    ),
    -- Who made the change: the owner with a command, or the companion through an approved
    -- proposal. A restore copies an earlier revision (0 is the empty self).
    source TEXT NOT NULL CHECK (source IN ('owner', 'companion')),
    restored_from INTEGER CHECK (restored_from IS NULL OR restored_from BETWEEN 0 AND revision - 1),
    idempotency_key_sha256 TEXT NOT NULL CHECK (length(idempotency_key_sha256) = 64),
    payload_sha256 TEXT NOT NULL CHECK (length(payload_sha256) = 64),
    created_at_unix INTEGER NOT NULL CHECK (created_at_unix >= 0),
    PRIMARY KEY (user_id, revision),
    UNIQUE (user_id, idempotency_key_sha256)
) STRICT;

CREATE TRIGGER companion_self_revisions_immutable
BEFORE UPDATE ON companion_self_revisions
BEGIN
    SELECT RAISE(ABORT, 'companion self revisions are immutable');
END;

CREATE TRIGGER companion_self_revisions_in_order
BEFORE INSERT ON companion_self_revisions
WHEN NEW.revision != coalesce(
    (SELECT max(revision) FROM companion_self_revisions WHERE user_id = NEW.user_id), 0
) + 1
BEGIN
    SELECT RAISE(ABORT, 'companion self revisions must be consecutive');
END;

