CREATE UNIQUE INDEX reminders_id_owner_idx ON reminders (id, user_id);

CREATE TABLE todos (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(id) = 36
        AND id GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
    ),
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    title TEXT NOT NULL CHECK (
        length(trim(title, char(9) || char(10) || char(11) || char(12) || char(13) || ' ')) > 0
        AND length(CAST(title AS BLOB)) <= 512
    ),
    notes TEXT CHECK (
        notes IS NULL OR (
            length(trim(notes, char(9) || char(10) || char(11) || char(12) || char(13) || ' ')) > 0
            AND length(CAST(notes AS BLOB)) <= 4096
        )
    ),
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'completed', 'cancelled')),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    priority TEXT NOT NULL DEFAULT 'none' CHECK (priority IN ('none', 'low', 'medium', 'high')),
    due_at_unix INTEGER,
    created_at_unix INTEGER NOT NULL,
    updated_at_unix INTEGER NOT NULL,
    UNIQUE (id, user_id),
    CHECK (updated_at_unix >= created_at_unix)
) STRICT;

CREATE INDEX todos_owner_list_idx
    ON todos (user_id, status, due_at_unix, updated_at_unix DESC, id);

CREATE TRIGGER todos_immutable_identity
BEFORE UPDATE OF id, user_id ON todos
WHEN NEW.id != OLD.id OR NEW.user_id != OLD.user_id
BEGIN
    SELECT RAISE(ABORT, 'todo identity is immutable');
END;

CREATE TRIGGER todos_require_next_revision
BEFORE UPDATE ON todos
WHEN NEW.revision != OLD.revision + 1
BEGIN
    SELECT RAISE(ABORT, 'todo revision must increment by one');
END;

CREATE TRIGGER todos_validate_status_transition
BEFORE UPDATE OF status ON todos
WHEN NEW.status != OLD.status AND NOT (
    (OLD.status = 'open' AND NEW.status IN ('completed', 'cancelled'))
    OR (OLD.status IN ('completed', 'cancelled') AND NEW.status = 'open')
)
BEGIN
    SELECT RAISE(ABORT, 'invalid todo status transition');
END;

CREATE TABLE todo_status_history (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    todo_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    from_status TEXT CHECK (from_status IS NULL OR from_status IN ('open', 'completed', 'cancelled')),
    to_status TEXT NOT NULL CHECK (to_status IN ('open', 'completed', 'cancelled')),
    changed_at_unix INTEGER NOT NULL,
    FOREIGN KEY (todo_id, user_id) REFERENCES todos (id, user_id) ON DELETE CASCADE,
    CHECK (
        (from_status IS NULL AND to_status = 'open')
        OR (from_status = 'open' AND to_status IN ('completed', 'cancelled'))
        OR (from_status IN ('completed', 'cancelled') AND to_status = 'open')
    )
) STRICT;

CREATE INDEX todo_status_history_owner_idx
    ON todo_status_history (user_id, todo_id, sequence);

CREATE TRIGGER todos_record_initial_status
AFTER INSERT ON todos
BEGIN
    INSERT INTO todo_status_history (
        todo_id, user_id, from_status, to_status, changed_at_unix
    ) VALUES (NEW.id, NEW.user_id, NULL, NEW.status, NEW.created_at_unix);
END;

CREATE TRIGGER todos_record_status_change
AFTER UPDATE OF status ON todos
WHEN NEW.status != OLD.status
BEGIN
    INSERT INTO todo_status_history (
        todo_id, user_id, from_status, to_status, changed_at_unix
    ) VALUES (NEW.id, NEW.user_id, OLD.status, NEW.status, NEW.updated_at_unix);
END;

CREATE TRIGGER todo_status_history_append_only_update
BEFORE UPDATE ON todo_status_history
BEGIN
    SELECT RAISE(ABORT, 'todo status history is append-only');
END;

CREATE TRIGGER todo_status_history_append_only_delete
BEFORE DELETE ON todo_status_history
WHEN EXISTS (SELECT 1 FROM todos WHERE id = OLD.todo_id AND user_id = OLD.user_id)
BEGIN
    SELECT RAISE(ABORT, 'todo status history is append-only');
END;

CREATE TABLE todo_due_notifications (
    todo_id TEXT PRIMARY KEY NOT NULL,
    user_id INTEGER NOT NULL,
    reminder_id TEXT NOT NULL UNIQUE,
    FOREIGN KEY (todo_id, user_id) REFERENCES todos (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (reminder_id, user_id) REFERENCES reminders (id, user_id) ON DELETE CASCADE
) STRICT;

CREATE INDEX todo_due_notifications_owner_idx
    ON todo_due_notifications (user_id, todo_id);

CREATE TRIGGER todo_due_notifications_validate_due_insert
BEFORE INSERT ON todo_due_notifications
WHEN NOT EXISTS (
    SELECT 1
    FROM todos
    JOIN reminders ON reminders.id = NEW.reminder_id AND reminders.user_id = NEW.user_id
    WHERE todos.id = NEW.todo_id
        AND todos.user_id = NEW.user_id
        AND todos.status = 'open'
        AND todos.due_at_unix IS NOT NULL
        AND todos.due_at_unix = reminders.due_at_unix
        AND reminders.status = 'pending'
)
BEGIN
    SELECT RAISE(ABORT, 'todo notification due time mismatch');
END;

CREATE TRIGGER todo_due_notifications_validate_due_update
BEFORE UPDATE OF todo_id, user_id, reminder_id ON todo_due_notifications
WHEN NOT EXISTS (
    SELECT 1
    FROM todos
    JOIN reminders ON reminders.id = NEW.reminder_id AND reminders.user_id = NEW.user_id
    WHERE todos.id = NEW.todo_id
        AND todos.user_id = NEW.user_id
        AND todos.status = 'open'
        AND todos.due_at_unix IS NOT NULL
        AND todos.due_at_unix = reminders.due_at_unix
        AND reminders.status = 'pending'
)
BEGIN
    SELECT RAISE(ABORT, 'todo notification due time mismatch');
END;

CREATE TRIGGER reminders_delete_finished_todo_notification
AFTER UPDATE OF status ON reminders
WHEN NEW.status != OLD.status AND NEW.status IN ('delivered', 'failed', 'cancelled')
BEGIN
    UPDATE todos
    SET revision = revision + 1,
        updated_at_unix = MAX(
            updated_at_unix,
            COALESCE(
                NEW.delivered_at_unix,
                NEW.failed_at_unix,
                NEW.cancelled_at_unix,
                updated_at_unix
            )
        )
    WHERE (id, user_id) IN (
        SELECT todo_id, user_id
        FROM todo_due_notifications
        WHERE reminder_id = NEW.id AND user_id = NEW.user_id
    );

    DELETE FROM todo_due_notifications
    WHERE reminder_id = NEW.id AND user_id = NEW.user_id;
END;

CREATE TRIGGER todos_require_notification_removed_before_terminal_status
BEFORE UPDATE OF status ON todos
WHEN NEW.status != OLD.status
    AND NEW.status IN ('completed', 'cancelled')
    AND EXISTS (
        SELECT 1
        FROM todo_due_notifications
        WHERE todo_id = OLD.id AND user_id = OLD.user_id
    )
BEGIN
    SELECT RAISE(ABORT, 'todo notification must be removed before terminal status');
END;

CREATE TRIGGER todos_preserve_notification_due
BEFORE UPDATE OF due_at_unix ON todos
WHEN EXISTS (
    SELECT 1
    FROM todo_due_notifications
    JOIN reminders ON reminders.id = todo_due_notifications.reminder_id
        AND reminders.user_id = todo_due_notifications.user_id
    WHERE todo_due_notifications.todo_id = OLD.id
        AND todo_due_notifications.user_id = OLD.user_id
        AND (NEW.due_at_unix IS NULL OR reminders.due_at_unix != NEW.due_at_unix)
)
BEGIN
    SELECT RAISE(ABORT, 'linked todo notification must be replaced first');
END;

CREATE TABLE todo_mutation_receipts (
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    idempotency_key_sha256 TEXT NOT NULL CHECK (
        length(idempotency_key_sha256) = 64
        AND idempotency_key_sha256 NOT GLOB '*[^0-9a-f]*'
    ),
    payload_sha256 TEXT NOT NULL CHECK (
        length(payload_sha256) = 64
        AND payload_sha256 NOT GLOB '*[^0-9a-f]*'
    ),
    action TEXT NOT NULL CHECK (action IN ('create', 'update', 'complete', 'reopen', 'cancel')),
    todo_id TEXT NOT NULL,
    resulting_revision INTEGER NOT NULL CHECK (resulting_revision >= 1),
    handled_at_unix INTEGER NOT NULL,
    PRIMARY KEY (user_id, idempotency_key_sha256),
    FOREIGN KEY (todo_id, user_id) REFERENCES todos (id, user_id) ON DELETE CASCADE
) STRICT;

CREATE INDEX todo_mutation_receipts_todo_idx
    ON todo_mutation_receipts (user_id, todo_id, handled_at_unix);
