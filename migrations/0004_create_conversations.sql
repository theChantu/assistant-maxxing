CREATE TABLE conversations (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    status TEXT NOT NULL CHECK (status IN ('active', 'archived')),
    created_at_unix INTEGER NOT NULL,
    updated_at_unix INTEGER NOT NULL,
    UNIQUE (id, user_id)
) STRICT;

CREATE UNIQUE INDEX conversations_active_scope_idx
    ON conversations (user_id)
    WHERE status = 'active';

CREATE INDEX conversations_history_idx
    ON conversations (user_id, updated_at_unix DESC, id);

CREATE TABLE messages (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL,
    conversation_id TEXT NOT NULL,
    model_invocation_id TEXT,
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    role TEXT NOT NULL CHECK (role IN ('user', 'assistant', 'tool')),
    content TEXT,
    tool_call_id TEXT,
    source_transport TEXT,
    source_scope TEXT,
    source_operation_id TEXT,
    source_payload_sha256 TEXT CHECK (
        source_payload_sha256 IS NULL OR length(source_payload_sha256) = 64
    ),
    created_at_unix INTEGER NOT NULL,
    FOREIGN KEY (conversation_id, user_id)
        REFERENCES conversations (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (model_invocation_id, user_id, conversation_id)
        REFERENCES model_invocations (id, user_id, conversation_id) ON DELETE CASCADE,
    UNIQUE (id, user_id, conversation_id),
    UNIQUE (conversation_id, sequence),
    UNIQUE (model_invocation_id, tool_call_id),
    CHECK (
        (role = 'user' AND model_invocation_id IS NULL
            AND content IS NOT NULL AND length(trim(content)) > 0
            AND tool_call_id IS NULL AND source_transport IS NOT NULL
            AND source_scope IS NOT NULL AND source_operation_id IS NOT NULL
            AND source_payload_sha256 IS NOT NULL)
        OR
        (role = 'assistant' AND model_invocation_id IS NOT NULL
            AND (content IS NULL OR length(trim(content)) > 0)
            AND tool_call_id IS NULL AND source_transport IS NULL
            AND source_scope IS NULL AND source_operation_id IS NULL
            AND source_payload_sha256 IS NULL)
        OR
        (role = 'tool' AND model_invocation_id IS NOT NULL
            AND content IS NOT NULL AND length(trim(content)) > 0
            AND tool_call_id IS NOT NULL AND length(trim(tool_call_id)) > 0
            AND source_transport IS NULL AND source_scope IS NULL
            AND source_operation_id IS NULL AND source_payload_sha256 IS NULL)
    )
) STRICT;

CREATE UNIQUE INDEX messages_source_idx
    ON messages (user_id, source_transport, source_scope, source_operation_id)
    WHERE source_operation_id IS NOT NULL;

CREATE INDEX messages_context_idx
    ON messages (user_id, conversation_id, sequence DESC);

CREATE TABLE conversation_summaries (
    conversation_id TEXT PRIMARY KEY NOT NULL,
    user_id INTEGER NOT NULL,
    version INTEGER NOT NULL CHECK (version > 0),
    through_sequence INTEGER NOT NULL CHECK (through_sequence > 0),
    content TEXT NOT NULL CHECK (
        length(trim(content)) > 0 AND length(CAST(content AS BLOB)) <= 8192
    ),
    model_alias TEXT NOT NULL CHECK (length(trim(model_alias)) BETWEEN 1 AND 128),
    requested_model_id TEXT NOT NULL CHECK (
        length(trim(requested_model_id)) BETWEEN 1 AND 512
    ),
    created_at_unix INTEGER NOT NULL,
    updated_at_unix INTEGER NOT NULL,
    FOREIGN KEY (conversation_id, user_id)
        REFERENCES conversations (id, user_id) ON DELETE CASCADE,
    UNIQUE (conversation_id, user_id),
    CHECK (updated_at_unix >= created_at_unix)
) STRICT;

CREATE TABLE conversation_summary_jobs (
    conversation_id TEXT PRIMARY KEY NOT NULL,
    user_id INTEGER NOT NULL,
    requested_through_sequence INTEGER NOT NULL CHECK (requested_through_sequence > 0),
    claimed_through_sequence INTEGER CHECK (claimed_through_sequence > 0),
    status TEXT NOT NULL CHECK (status IN ('pending', 'running', 'retry_wait', 'failed')),
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count BETWEEN 0 AND 5),
    claim_token TEXT CHECK (claim_token IS NULL OR length(claim_token) = 36),
    claimed_at_unix INTEGER,
    next_retry_at_unix INTEGER,
    failure_kind TEXT CHECK (
        failure_kind IS NULL OR length(trim(failure_kind)) BETWEEN 1 AND 128
    ),
    created_at_unix INTEGER NOT NULL,
    updated_at_unix INTEGER NOT NULL,
    FOREIGN KEY (conversation_id, user_id)
        REFERENCES conversations (id, user_id) ON DELETE CASCADE,
    UNIQUE (conversation_id, user_id),
    CHECK (updated_at_unix >= created_at_unix),
    CHECK (
        (status = 'pending' AND attempt_count = 0 AND claim_token IS NULL
            AND claimed_through_sequence IS NULL AND claimed_at_unix IS NULL
            AND next_retry_at_unix IS NOT NULL AND failure_kind IS NULL)
        OR
        (status = 'running' AND attempt_count BETWEEN 1 AND 5 AND claim_token IS NOT NULL
            AND claimed_through_sequence IS NOT NULL AND claimed_at_unix IS NOT NULL
            AND next_retry_at_unix IS NULL AND failure_kind IS NULL)
        OR
        (status = 'retry_wait' AND attempt_count BETWEEN 1 AND 4 AND claim_token IS NULL
            AND claimed_through_sequence IS NULL AND claimed_at_unix IS NULL
            AND next_retry_at_unix IS NOT NULL AND failure_kind IS NOT NULL)
        OR
        (status = 'failed' AND attempt_count BETWEEN 1 AND 5 AND claim_token IS NULL
            AND claimed_through_sequence IS NULL AND claimed_at_unix IS NULL
            AND next_retry_at_unix IS NULL AND failure_kind IS NOT NULL)
    )
) STRICT;

CREATE INDEX conversation_summary_jobs_claim_idx
    ON conversation_summary_jobs (status, next_retry_at_unix, updated_at_unix);

CREATE TABLE model_invocations (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL,
    conversation_id TEXT NOT NULL,
    input_message_id TEXT NOT NULL,
    output_message_id TEXT,
    attempt_number INTEGER NOT NULL CHECK (attempt_number > 0),
    status TEXT NOT NULL CHECK (
        status IN ('running', 'awaiting_approval', 'succeeded', 'failed')
    ),
    selected_model_alias TEXT NOT NULL CHECK (length(trim(selected_model_alias)) > 0),
    requested_model_id TEXT NOT NULL CHECK (length(trim(requested_model_id)) > 0),
    context_window_tokens INTEGER NOT NULL CHECK (context_window_tokens > 0),
    estimated_input_tokens INTEGER NOT NULL CHECK (estimated_input_tokens > 0),
    requested_output_tokens INTEGER NOT NULL CHECK (requested_output_tokens > 0),
    included_message_count INTEGER NOT NULL CHECK (included_message_count > 0),
    origin_transport TEXT NOT NULL CHECK (length(trim(origin_transport)) > 0),
    origin_scope TEXT NOT NULL CHECK (length(trim(origin_scope)) > 0),
    origin_operation_id TEXT NOT NULL CHECK (length(trim(origin_operation_id)) > 0),
    origin_payload_sha256 TEXT NOT NULL CHECK (length(origin_payload_sha256) = 64),
    delivery_transport TEXT NOT NULL CHECK (length(trim(delivery_transport)) > 0),
    delivery_address TEXT NOT NULL CHECK (length(trim(delivery_address)) > 0),
    timezone TEXT NOT NULL CHECK (length(trim(timezone)) > 0),
    total_rounds INTEGER NOT NULL DEFAULT 0 CHECK (total_rounds BETWEEN 0 AND 4),
    total_tool_calls INTEGER NOT NULL DEFAULT 0 CHECK (total_tool_calls BETWEEN 0 AND 8),
    failure_kind TEXT,
    started_at_unix INTEGER NOT NULL,
    completed_at_unix INTEGER,
    FOREIGN KEY (conversation_id, user_id)
        REFERENCES conversations (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (input_message_id, user_id, conversation_id)
        REFERENCES messages (id, user_id, conversation_id) ON DELETE CASCADE,
    FOREIGN KEY (output_message_id, user_id, conversation_id)
        REFERENCES messages (id, user_id, conversation_id) ON DELETE CASCADE,
    UNIQUE (id, user_id, conversation_id),
    UNIQUE (input_message_id, attempt_number),
    CHECK (
        (status IN ('running', 'awaiting_approval')
            AND output_message_id IS NULL AND failure_kind IS NULL AND completed_at_unix IS NULL)
        OR
        (status = 'succeeded' AND output_message_id IS NOT NULL
            AND failure_kind IS NULL AND completed_at_unix IS NOT NULL)
        OR
        (status = 'failed' AND output_message_id IS NULL
            AND failure_kind IS NOT NULL AND completed_at_unix IS NOT NULL)
    )
) STRICT;

CREATE INDEX model_invocations_conversation_idx
    ON model_invocations (user_id, conversation_id, started_at_unix DESC);

CREATE UNIQUE INDEX model_invocations_running_input_idx
    ON model_invocations (input_message_id)
    WHERE status IN ('running', 'awaiting_approval');

CREATE INDEX model_invocations_usage_idx
    ON model_invocations (user_id, started_at_unix DESC);

CREATE INDEX model_invocations_admin_usage_idx
    ON model_invocations (started_at_unix DESC);

CREATE TABLE model_invocation_summaries (
    model_invocation_id TEXT PRIMARY KEY NOT NULL,
    user_id INTEGER NOT NULL,
    conversation_id TEXT NOT NULL,
    through_sequence INTEGER NOT NULL CHECK (through_sequence > 0),
    version INTEGER NOT NULL CHECK (version > 0),
    content_snapshot TEXT NOT NULL CHECK (
        length(trim(content_snapshot)) > 0
        AND length(CAST(content_snapshot AS BLOB)) <= 8192
    ),
    FOREIGN KEY (model_invocation_id, user_id, conversation_id)
        REFERENCES model_invocations (id, user_id, conversation_id) ON DELETE CASCADE,
    UNIQUE (model_invocation_id, user_id, conversation_id)
) STRICT;

CREATE TABLE model_invocation_rounds (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL,
    conversation_id TEXT NOT NULL,
    model_invocation_id TEXT NOT NULL,
    round_number INTEGER NOT NULL CHECK (round_number BETWEEN 1 AND 4),
    status TEXT NOT NULL CHECK (status IN ('running', 'succeeded', 'failed')),
    assistant_message_id TEXT,
    actual_provider_model_id TEXT,
    provider_request_id TEXT,
    finish_reason TEXT CHECK (
        finish_reason IN ('stop', 'tool_calls', 'length', 'content_filter', 'error', 'other')
    ),
    prompt_tokens INTEGER CHECK (prompt_tokens >= 0),
    completion_tokens INTEGER CHECK (completion_tokens >= 0),
    total_tokens INTEGER CHECK (total_tokens >= 0),
    provider_cost REAL CHECK (provider_cost >= 0),
    failure_kind TEXT,
    http_status INTEGER CHECK (http_status BETWEEN 100 AND 599),
    started_at_unix INTEGER NOT NULL,
    started_at_unix_ms INTEGER NOT NULL,
    completed_at_unix INTEGER,
    completed_at_unix_ms INTEGER,
    FOREIGN KEY (model_invocation_id, user_id, conversation_id)
        REFERENCES model_invocations (id, user_id, conversation_id) ON DELETE CASCADE,
    FOREIGN KEY (assistant_message_id, user_id, conversation_id)
        REFERENCES messages (id, user_id, conversation_id) ON DELETE CASCADE,
    UNIQUE (model_invocation_id, round_number),
    UNIQUE (id, user_id, conversation_id, model_invocation_id),
    CHECK (
        (status = 'running' AND assistant_message_id IS NULL
            AND failure_kind IS NULL AND completed_at_unix IS NULL
            AND completed_at_unix_ms IS NULL)
        OR
        (status = 'succeeded' AND assistant_message_id IS NOT NULL
            AND failure_kind IS NULL AND completed_at_unix IS NOT NULL
            AND completed_at_unix_ms IS NOT NULL)
        OR
        (status = 'failed' AND assistant_message_id IS NULL
            AND failure_kind IS NOT NULL AND completed_at_unix IS NOT NULL
            AND completed_at_unix_ms IS NOT NULL)
    ),
    CHECK (started_at_unix_ms / 1000 = started_at_unix),
    CHECK (
        completed_at_unix_ms IS NULL
        OR completed_at_unix_ms / 1000 = completed_at_unix
    ),
    CHECK (completed_at_unix_ms IS NULL OR completed_at_unix_ms >= started_at_unix_ms)
) STRICT;

CREATE TABLE message_tool_calls (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL,
    conversation_id TEXT NOT NULL,
    model_invocation_id TEXT NOT NULL,
    assistant_message_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL CHECK (ordinal BETWEEN 0 AND 3),
    provider_tool_call_id TEXT NOT NULL CHECK (length(trim(provider_tool_call_id)) > 0),
    tool_name TEXT NOT NULL CHECK (length(trim(tool_name)) > 0),
    arguments_json TEXT NOT NULL CHECK (length(arguments_json) <= 16384),
    created_at_unix INTEGER NOT NULL,
    FOREIGN KEY (model_invocation_id, user_id, conversation_id)
        REFERENCES model_invocations (id, user_id, conversation_id) ON DELETE CASCADE,
    FOREIGN KEY (assistant_message_id, user_id, conversation_id)
        REFERENCES messages (id, user_id, conversation_id) ON DELETE CASCADE,
    UNIQUE (assistant_message_id, ordinal),
    UNIQUE (assistant_message_id, provider_tool_call_id),
    UNIQUE (id, user_id, conversation_id)
) STRICT;

CREATE TRIGGER model_invocations_validate_input
BEFORE INSERT ON model_invocations
WHEN NOT EXISTS (
    SELECT 1 FROM messages
    WHERE id = NEW.input_message_id
        AND user_id = NEW.user_id
        AND conversation_id = NEW.conversation_id
        AND role = 'user'
)
BEGIN
    SELECT RAISE(ABORT, 'model invocation input must be a user message');
END;

CREATE TRIGGER model_invocations_validate_output
BEFORE UPDATE OF output_message_id ON model_invocations
WHEN NEW.output_message_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM messages
    WHERE id = NEW.output_message_id
        AND user_id = NEW.user_id
        AND conversation_id = NEW.conversation_id
        AND role = 'assistant'
)
BEGIN
    SELECT RAISE(ABORT, 'model invocation output must be an assistant message');
END;

CREATE TRIGGER message_tool_calls_validate_assistant
BEFORE INSERT ON message_tool_calls
WHEN NOT EXISTS (
    SELECT 1 FROM messages
    WHERE id = NEW.assistant_message_id
        AND user_id = NEW.user_id
        AND conversation_id = NEW.conversation_id
        AND model_invocation_id = NEW.model_invocation_id
        AND role = 'assistant'
)
BEGIN
    SELECT RAISE(ABORT, 'tool call must belong to an assistant message');
END;
