CREATE TABLE memories (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(id) = 36
        AND id GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
    ),
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    current_origin TEXT NOT NULL CHECK (current_origin IN ('explicit', 'inferred')),
    created_origin TEXT NOT NULL CHECK (created_origin IN ('explicit', 'inferred')),
    category TEXT NOT NULL CHECK (
        category IN ('preference', 'relationship', 'goal', 'fact', 'other')
    ),
    content TEXT NOT NULL CHECK (
        length(trim(content, char(9) || char(10) || char(11) || char(12) || char(13) || ' ')) > 0
        AND length(CAST(content AS BLOB)) <= 4096
    ),
    normalized_content_sha256 TEXT NOT NULL CHECK (
        length(normalized_content_sha256) = 64
        AND normalized_content_sha256 NOT GLOB '*[^0-9a-f]*'
    ),
    lifecycle_status TEXT NOT NULL DEFAULT 'active' CHECK (
        lifecycle_status IN ('active', 'superseded')
    ),
    confidence_millis INTEGER,
    extractor_version TEXT,
    extractor_model_alias TEXT,
    source_memory_id TEXT,
    superseded_by_memory_id TEXT,
    expires_at_unix INTEGER,
    created_at_unix INTEGER NOT NULL,
    updated_at_unix INTEGER NOT NULL,
    UNIQUE (id, user_id),
    UNIQUE (user_id, id),
    FOREIGN KEY (source_memory_id)
        REFERENCES memory_sources (memory_id)
        ON DELETE SET NULL DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY (superseded_by_memory_id, user_id)
        REFERENCES memories (id, user_id)
        ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
    CHECK (current_origin = 'explicit' OR created_origin = 'inferred'),
    CHECK (current_origin = 'explicit' OR source_memory_id = id),
    CHECK (
        (created_origin = 'inferred'
            AND confidence_millis BETWEEN 0 AND 1000
            AND extractor_version IS NOT NULL
            AND length(trim(extractor_version)) BETWEEN 1 AND 128
            AND extractor_model_alias IS NOT NULL
            AND length(trim(extractor_model_alias)) BETWEEN 1 AND 128)
        OR
        (created_origin = 'explicit'
            AND confidence_millis IS NULL
            AND extractor_version IS NULL
            AND extractor_model_alias IS NULL)
    ),
    CHECK (source_memory_id IS NULL OR source_memory_id = id),
    CHECK (
        (lifecycle_status = 'active' AND superseded_by_memory_id IS NULL)
        OR (lifecycle_status = 'superseded' AND superseded_by_memory_id IS NOT NULL
            AND superseded_by_memory_id != id)
    ),
    CHECK (expires_at_unix IS NULL OR expires_at_unix > created_at_unix),
    CHECK (updated_at_unix >= created_at_unix)
) STRICT;

CREATE UNIQUE INDEX memories_current_explicit_content_idx
    ON memories (user_id, normalized_content_sha256)
    WHERE current_origin = 'explicit' AND lifecycle_status = 'active';

CREATE INDEX memories_user_order_idx
    ON memories (user_id, updated_at_unix DESC, created_at_unix DESC, id);

CREATE INDEX memories_inferred_content_idx
    ON memories (user_id, normalized_content_sha256, confidence_millis DESC, updated_at_unix DESC)
    WHERE current_origin = 'inferred' AND lifecycle_status = 'active';

CREATE INDEX memories_expiration_idx
    ON memories (user_id, lifecycle_status, expires_at_unix)
    WHERE expires_at_unix IS NOT NULL;

CREATE INDEX memories_supersession_idx
    ON memories (user_id, superseded_by_memory_id)
    WHERE superseded_by_memory_id IS NOT NULL;

CREATE TABLE memory_sources (
    memory_id TEXT PRIMARY KEY NOT NULL,
    user_id INTEGER NOT NULL,
    conversation_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    created_at_unix INTEGER NOT NULL,
    UNIQUE (memory_id, user_id),
    FOREIGN KEY (memory_id, user_id)
        REFERENCES memories (id, user_id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY (message_id, user_id, conversation_id)
        REFERENCES messages (id, user_id, conversation_id) ON DELETE CASCADE
) STRICT;

CREATE INDEX memory_sources_message_idx
    ON memory_sources (user_id, conversation_id, message_id);

CREATE TRIGGER memories_validate_inferred_source_insert
AFTER INSERT ON memories
WHEN NEW.current_origin = 'inferred' AND NOT EXISTS (
    SELECT 1
    FROM memory_sources
    JOIN messages ON messages.id = memory_sources.message_id
        AND messages.user_id = memory_sources.user_id
        AND messages.conversation_id = memory_sources.conversation_id
    WHERE memory_sources.memory_id = NEW.id
        AND memory_sources.user_id = NEW.user_id
        AND messages.role = 'user'
)
BEGIN
    SELECT RAISE(ABORT, 'inferred memory source must be a user message');
END;

CREATE TRIGGER memories_validate_inferred_source_update
AFTER UPDATE OF current_origin, source_memory_id ON memories
WHEN NEW.current_origin = 'inferred' AND NOT EXISTS (
    SELECT 1
    FROM memory_sources
    JOIN messages ON messages.id = memory_sources.message_id
        AND messages.user_id = memory_sources.user_id
        AND messages.conversation_id = memory_sources.conversation_id
    WHERE memory_sources.memory_id = NEW.id
        AND memory_sources.user_id = NEW.user_id
        AND messages.role = 'user'
)
BEGIN
    SELECT RAISE(ABORT, 'inferred memory source must be a user message');
END;

CREATE TRIGGER memory_sources_validate_inferred_update
AFTER UPDATE OF user_id, conversation_id, message_id ON memory_sources
WHEN EXISTS (
    SELECT 1 FROM memories
    WHERE memories.id = NEW.memory_id AND memories.current_origin = 'inferred'
) AND NOT EXISTS (
    SELECT 1 FROM messages
    WHERE messages.id = NEW.message_id
        AND messages.user_id = NEW.user_id
        AND messages.conversation_id = NEW.conversation_id
        AND messages.role = 'user'
)
BEGIN
    SELECT RAISE(ABORT, 'inferred memory source must be a user message');
END;

CREATE TRIGGER messages_preserve_inferred_source_role
BEFORE UPDATE OF role ON messages
WHEN NEW.role != 'user' AND EXISTS (
    SELECT 1
    FROM memory_sources
    JOIN memories ON memories.id = memory_sources.memory_id
    WHERE memory_sources.message_id = OLD.id
        AND memory_sources.user_id = OLD.user_id
        AND memory_sources.conversation_id = OLD.conversation_id
        AND memories.current_origin = 'inferred'
)
BEGIN
    SELECT RAISE(ABORT, 'inferred memory source must remain a user message');
END;

CREATE TRIGGER messages_delete_current_inferred_memories
BEFORE DELETE ON messages
BEGIN
    DELETE FROM memories
    WHERE current_origin = 'inferred'
        AND EXISTS (
            SELECT 1
            FROM memory_sources
            WHERE memory_sources.memory_id = memories.id
                AND memory_sources.user_id = OLD.user_id
                AND memory_sources.conversation_id = OLD.conversation_id
                AND memory_sources.message_id = OLD.id
        );
END;

CREATE TABLE memory_creation_receipts (
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    idempotency_key_sha256 TEXT NOT NULL CHECK (
        length(idempotency_key_sha256) = 64
        AND idempotency_key_sha256 NOT GLOB '*[^0-9a-f]*'
    ),
    payload_sha256 TEXT NOT NULL CHECK (
        length(payload_sha256) = 64
        AND payload_sha256 NOT GLOB '*[^0-9a-f]*'
    ),
    memory_id TEXT REFERENCES memories (id) ON DELETE SET NULL,
    handled_at_unix INTEGER NOT NULL,
    PRIMARY KEY (user_id, idempotency_key_sha256)
) STRICT;

CREATE INDEX memory_creation_receipts_memory_idx
    ON memory_creation_receipts (memory_id) WHERE memory_id IS NOT NULL;

CREATE TRIGGER memory_creation_receipts_validate_owner_insert
BEFORE INSERT ON memory_creation_receipts
WHEN NEW.memory_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM memories WHERE id = NEW.memory_id AND user_id = NEW.user_id
)
BEGIN
    SELECT RAISE(ABORT, 'memory receipt owner mismatch');
END;

CREATE TRIGGER memory_creation_receipts_validate_owner_update
BEFORE UPDATE OF memory_id, user_id ON memory_creation_receipts
WHEN NEW.memory_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM memories WHERE id = NEW.memory_id AND user_id = NEW.user_id
)
BEGIN
    SELECT RAISE(ABORT, 'memory receipt owner mismatch');
END;

CREATE VIRTUAL TABLE memories_fts USING fts5(
    content,
    content = 'memories',
    content_rowid = 'rowid',
    tokenize = 'unicode61'
);

CREATE TRIGGER memories_fts_insert
AFTER INSERT ON memories
BEGIN
    INSERT INTO memories_fts (rowid, content) VALUES (NEW.rowid, NEW.content);
END;

CREATE TRIGGER memories_fts_delete
AFTER DELETE ON memories
BEGIN
    INSERT INTO memories_fts (memories_fts, rowid, content)
    VALUES ('delete', OLD.rowid, OLD.content);
END;

CREATE TRIGGER memories_fts_update
AFTER UPDATE OF content ON memories
BEGIN
    INSERT INTO memories_fts (memories_fts, rowid, content)
    VALUES ('delete', OLD.rowid, OLD.content);
    INSERT INTO memories_fts (rowid, content) VALUES (NEW.rowid, NEW.content);
END;

CREATE TABLE model_invocation_memory_pins (
    model_invocation_id TEXT PRIMARY KEY NOT NULL,
    user_id INTEGER NOT NULL,
    conversation_id TEXT NOT NULL,
    selected_count INTEGER NOT NULL CHECK (selected_count BETWEEN 0 AND 10),
    pinned_at_unix INTEGER NOT NULL,
    UNIQUE (model_invocation_id, user_id, conversation_id),
    FOREIGN KEY (model_invocation_id, user_id, conversation_id)
        REFERENCES model_invocations (id, user_id, conversation_id) ON DELETE CASCADE
) STRICT;

CREATE TABLE model_invocation_memories (
    model_invocation_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    conversation_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL CHECK (ordinal BETWEEN 0 AND 9),
    memory_id TEXT NOT NULL,
    content_snapshot TEXT NOT NULL CHECK (
        length(trim(content_snapshot, char(9) || char(10) || char(11) || char(12) || char(13) || ' ')) > 0
        AND length(CAST(content_snapshot AS BLOB)) <= 4096
    ),
    origin TEXT NOT NULL CHECK (origin IN ('explicit', 'inferred')),
    category TEXT NOT NULL CHECK (
        category IN ('preference', 'relationship', 'goal', 'fact', 'other')
    ),
    rank REAL NOT NULL,
    -- Snapshot of the memory's scope and why it was selected, for "why did this apply?".
    scope_project_id TEXT,
    reason TEXT NOT NULL CHECK (reason IN ('matched', 'project')),
    pinned_at_unix INTEGER NOT NULL,
    PRIMARY KEY (model_invocation_id, ordinal),
    UNIQUE (model_invocation_id, memory_id),
    FOREIGN KEY (model_invocation_id, user_id, conversation_id)
        REFERENCES model_invocation_memory_pins
            (model_invocation_id, user_id, conversation_id) ON DELETE CASCADE,
    FOREIGN KEY (memory_id, user_id)
        REFERENCES memories (id, user_id) ON DELETE CASCADE
) STRICT;

CREATE INDEX model_invocation_memories_owner_idx
    ON model_invocation_memories (user_id, model_invocation_id, ordinal);

CREATE TABLE memory_extraction_jobs (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL,
    conversation_id TEXT NOT NULL,
    source_message_id TEXT NOT NULL,
    extractor_version TEXT NOT NULL CHECK (
        length(trim(extractor_version)) BETWEEN 1 AND 128
    ),
    status TEXT NOT NULL CHECK (
        status IN ('pending', 'running', 'completed', 'failed', 'cancelled')
    ),
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    claim_token TEXT CHECK (
        claim_token IS NULL OR (
            length(claim_token) = 36
            AND claim_token GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
        )
    ),
    created_at_unix INTEGER NOT NULL,
    claimed_at_unix INTEGER,
    next_retry_at_unix INTEGER,
    terminal_at_unix INTEGER,
    failure_kind TEXT CHECK (
        failure_kind IN (
            'transient', 'permanent', 'invalid_output', 'secret_detected', 'interrupted',
            'input_too_large'
        )
    ),
    FOREIGN KEY (source_message_id, user_id, conversation_id)
        REFERENCES messages (id, user_id, conversation_id) ON DELETE CASCADE,
    UNIQUE (source_message_id, extractor_version),
    UNIQUE (id, user_id),
    CHECK (claimed_at_unix IS NULL OR claimed_at_unix >= created_at_unix),
    CHECK (next_retry_at_unix IS NULL OR next_retry_at_unix >= created_at_unix),
    CHECK (terminal_at_unix IS NULL OR terminal_at_unix >= created_at_unix),
    CHECK (terminal_at_unix IS NULL OR claimed_at_unix IS NULL OR terminal_at_unix >= claimed_at_unix),
    CHECK (
        (status = 'pending' AND claim_token IS NULL AND claimed_at_unix IS NULL
            AND next_retry_at_unix IS NOT NULL AND terminal_at_unix IS NULL)
        OR (status = 'running' AND claim_token IS NOT NULL AND claimed_at_unix IS NOT NULL
            AND next_retry_at_unix IS NULL AND terminal_at_unix IS NULL
            AND failure_kind IS NULL)
        OR (status = 'completed' AND claim_token IS NULL AND claimed_at_unix IS NOT NULL
            AND next_retry_at_unix IS NULL AND terminal_at_unix IS NOT NULL
            AND failure_kind IS NULL)
        OR (status = 'failed' AND claim_token IS NULL AND claimed_at_unix IS NOT NULL
            AND next_retry_at_unix IS NULL AND terminal_at_unix IS NOT NULL
            AND failure_kind IS NOT NULL)
        OR (status = 'cancelled' AND claim_token IS NULL AND next_retry_at_unix IS NULL
            AND terminal_at_unix IS NOT NULL AND failure_kind IS NULL)
    )
) STRICT;

CREATE INDEX memory_extraction_jobs_global_claim_idx
    ON memory_extraction_jobs (status, next_retry_at_unix, created_at_unix, id);

CREATE INDEX memory_extraction_jobs_user_idx
    ON memory_extraction_jobs (user_id, status, created_at_unix, id);

CREATE TRIGGER memory_extraction_jobs_validate_source_insert
BEFORE INSERT ON memory_extraction_jobs
WHEN NOT EXISTS (
    SELECT 1 FROM messages
    WHERE id = NEW.source_message_id
        AND user_id = NEW.user_id
        AND conversation_id = NEW.conversation_id
        AND role = 'user'
)
BEGIN
    SELECT RAISE(ABORT, 'memory extraction source must be a user message');
END;

CREATE TRIGGER memory_extraction_jobs_validate_source_update
BEFORE UPDATE OF source_message_id, user_id, conversation_id ON memory_extraction_jobs
WHEN NOT EXISTS (
    SELECT 1 FROM messages
    WHERE id = NEW.source_message_id
        AND user_id = NEW.user_id
        AND conversation_id = NEW.conversation_id
        AND role = 'user'
)
BEGIN
    SELECT RAISE(ABORT, 'memory extraction source must be a user message');
END;
