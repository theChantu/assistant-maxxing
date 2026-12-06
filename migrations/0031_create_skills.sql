-- Owner-scoped reusable procedures. `skills` holds the identity and current revision;
-- `skill_revisions` holds every approved version, so history and rollback never lose text.
CREATE TABLE skills (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (
        length(name) BETWEEN 1 AND 64
        AND name NOT GLOB '*[^a-z0-9-]*'
        AND name NOT GLOB '-*'
        AND name NOT GLOB '*-'
    ),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    created_at_unix INTEGER NOT NULL CHECK (created_at_unix >= 0),
    updated_at_unix INTEGER NOT NULL CHECK (updated_at_unix >= created_at_unix),
    UNIQUE (user_id, name),
    UNIQUE (id, user_id)
) STRICT;

CREATE TRIGGER skills_immutable_identity
BEFORE UPDATE OF id, user_id, name ON skills
WHEN NEW.id != OLD.id OR NEW.user_id != OLD.user_id OR NEW.name != OLD.name
BEGIN
    SELECT RAISE(ABORT, 'skill identity is immutable');
END;

CREATE TRIGGER skills_require_next_revision
BEFORE UPDATE ON skills
WHEN NEW.revision != OLD.revision + 1
BEGIN
    SELECT RAISE(ABORT, 'skill revision must increment by one');
END;

CREATE TABLE skill_revisions (
    skill_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 1),
    description TEXT NOT NULL CHECK (
        length(trim(description)) > 0 AND length(CAST(description AS BLOB)) <= 1024
    ),
    instructions TEXT NOT NULL CHECK (
        length(trim(instructions)) > 0 AND length(CAST(instructions AS BLOB)) <= 12288
    ),
    restored_from INTEGER CHECK (restored_from IS NULL OR restored_from BETWEEN 1 AND revision - 1),
    idempotency_key_sha256 TEXT NOT NULL CHECK (length(idempotency_key_sha256) = 64),
    payload_sha256 TEXT NOT NULL CHECK (length(payload_sha256) = 64),
    created_at_unix INTEGER NOT NULL CHECK (created_at_unix >= 0),
    PRIMARY KEY (skill_id, revision),
    UNIQUE (user_id, idempotency_key_sha256),
    FOREIGN KEY (skill_id, user_id) REFERENCES skills (id, user_id) ON DELETE CASCADE
) STRICT;

CREATE TRIGGER skill_revisions_immutable
BEFORE UPDATE ON skill_revisions
BEGIN
    SELECT RAISE(ABORT, 'skill revisions are immutable');
END;

ALTER TABLE user_data_restore_receipts
    ADD COLUMN skill_count INTEGER NOT NULL DEFAULT 0 CHECK (skill_count >= 0);

-- A routine may pin one skill revision. Pins are by name and revision rather than ID,
-- so they survive export and restore, which recreates the same revision numbers.
ALTER TABLE agent_routines ADD COLUMN skill_name TEXT CHECK (
    skill_name IS NULL OR length(skill_name) BETWEEN 1 AND 64
);
ALTER TABLE agent_routines ADD COLUMN skill_revision INTEGER CHECK (
    (skill_name IS NULL AND skill_revision IS NULL)
    OR (skill_name IS NOT NULL AND skill_revision >= 1)
);

-- Each run copies the pinned instructions when it is created, so later edits or deletion
-- never change queued work. A pin whose revision was gone leaves instructions NULL,
-- and the run fails as skill_unavailable instead of running without the skill.
ALTER TABLE agent_runs ADD COLUMN skill_name TEXT CHECK (
    skill_name IS NULL OR length(skill_name) BETWEEN 1 AND 64
);
ALTER TABLE agent_runs ADD COLUMN skill_revision INTEGER CHECK (
    (skill_name IS NULL AND skill_revision IS NULL)
    OR (skill_name IS NOT NULL AND skill_revision >= 1)
);
ALTER TABLE agent_runs ADD COLUMN skill_instructions TEXT CHECK (
    skill_instructions IS NULL
    OR (skill_name IS NOT NULL AND length(CAST(skill_instructions AS BLOB)) <= 12288)
);
