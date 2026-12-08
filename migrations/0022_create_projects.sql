CREATE TABLE projects (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    name TEXT NOT NULL CHECK (
        length(trim(name, char(9) || char(10) || char(11) || char(12) || char(13) || char(32))) > 0
        AND length(CAST(name AS BLOB)) <= 120
    ),
    status TEXT NOT NULL CHECK (status IN ('active', 'archived')),
    created_at_unix INTEGER NOT NULL CHECK (created_at_unix >= 0),
    updated_at_unix INTEGER NOT NULL CHECK (updated_at_unix >= created_at_unix),
    archived_at_unix INTEGER,
    UNIQUE (id, user_id),
    CHECK (
        (status = 'active' AND archived_at_unix IS NULL)
        OR (status = 'archived' AND archived_at_unix IS NOT NULL
            AND archived_at_unix >= created_at_unix)
    )
) STRICT;

CREATE INDEX projects_user_status_idx
    ON projects (user_id, status, updated_at_unix DESC, id);

CREATE TRIGGER projects_immutable_identity
BEFORE UPDATE OF id, user_id ON projects
WHEN NEW.id != OLD.id OR NEW.user_id != OLD.user_id
BEGIN
    SELECT RAISE(ABORT, 'project identity is immutable');
END;

CREATE TRIGGER projects_require_next_revision
BEFORE UPDATE ON projects
WHEN NEW.revision != OLD.revision + 1
BEGIN
    SELECT RAISE(ABORT, 'project revision must increment by one');
END;

CREATE TRIGGER projects_archived_immutable
BEFORE UPDATE ON projects
WHEN OLD.status = 'archived'
BEGIN
    SELECT RAISE(ABORT, 'archived project is immutable');
END;

CREATE TABLE project_todos (
    project_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    todo_id TEXT NOT NULL,
    attached_at_unix INTEGER NOT NULL,
    PRIMARY KEY (project_id, todo_id),
    UNIQUE (user_id, todo_id),
    FOREIGN KEY (project_id, user_id) REFERENCES projects (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (todo_id, user_id) REFERENCES todos (id, user_id) ON DELETE CASCADE
) STRICT;

CREATE TABLE project_reminders (
    project_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    reminder_id TEXT NOT NULL,
    attached_at_unix INTEGER NOT NULL,
    PRIMARY KEY (project_id, reminder_id),
    UNIQUE (user_id, reminder_id),
    FOREIGN KEY (project_id, user_id) REFERENCES projects (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (reminder_id, user_id) REFERENCES reminders (id, user_id) ON DELETE CASCADE
) STRICT;

CREATE TABLE project_memories (
    project_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    memory_id TEXT NOT NULL,
    attached_at_unix INTEGER NOT NULL,
    PRIMARY KEY (project_id, memory_id),
    UNIQUE (user_id, memory_id),
    FOREIGN KEY (project_id, user_id) REFERENCES projects (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (memory_id, user_id) REFERENCES memories (id, user_id) ON DELETE CASCADE
) STRICT;

CREATE TABLE project_routines (
    project_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    automation_id TEXT NOT NULL,
    attached_at_unix INTEGER NOT NULL,
    PRIMARY KEY (project_id, automation_id),
    UNIQUE (user_id, automation_id),
    FOREIGN KEY (project_id, user_id) REFERENCES projects (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (automation_id, user_id) REFERENCES agent_routines (automation_id, user_id) ON DELETE CASCADE
) STRICT;

CREATE TABLE project_mutation_receipts (
    user_id INTEGER NOT NULL,
    key_hash TEXT NOT NULL CHECK (length(key_hash) = 64 AND key_hash NOT GLOB '*[^0-9a-f]*'),
    payload_hash TEXT NOT NULL CHECK (length(payload_hash) = 64 AND payload_hash NOT GLOB '*[^0-9a-f]*'),
    action TEXT NOT NULL CHECK (action IN ('create', 'rename', 'archive', 'attach', 'detach', 'note')),
    project_id TEXT NOT NULL,
    resulting_revision INTEGER NOT NULL CHECK (resulting_revision >= 1),
    created_at_unix INTEGER NOT NULL,
    PRIMARY KEY (user_id, key_hash),
    FOREIGN KEY (project_id, user_id) REFERENCES projects (id, user_id) ON DELETE CASCADE
) STRICT;

CREATE INDEX project_mutation_receipts_project_idx
    ON project_mutation_receipts (user_id, project_id, created_at_unix);

CREATE TRIGGER project_mutation_receipts_immutable
BEFORE UPDATE ON project_mutation_receipts
BEGIN
    SELECT RAISE(ABORT, 'project mutation receipt is immutable');
END;

ALTER TABLE user_data_restore_receipts
    ADD COLUMN project_count INTEGER NOT NULL DEFAULT 0 CHECK (project_count >= 0);
