CREATE TABLE tool_runs (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL,
    conversation_id TEXT NOT NULL,
    model_invocation_id TEXT NOT NULL,
    model_invocation_round_id TEXT NOT NULL,
    message_tool_call_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL CHECK (ordinal BETWEEN 0 AND 3),
    tool_name TEXT NOT NULL CHECK (length(trim(tool_name)) > 0),
    tool_version INTEGER NOT NULL CHECK (tool_version > 0),
    risk TEXT NOT NULL CHECK (
        risk IN ('read_only', 'internal_write', 'external_write', 'destructive', 'financial')
    ),
    arguments_sha256 TEXT NOT NULL CHECK (length(arguments_sha256) = 64),
    idempotency_key TEXT NOT NULL CHECK (length(trim(idempotency_key)) > 0),
    status TEXT NOT NULL CHECK (
        status IN (
            'awaiting_approval', 'running', 'succeeded', 'failed',
            'rejected', 'expired', 'outcome_unknown'
        )
    ),
    result_json TEXT CHECK (length(result_json) <= 32768),
    failure_kind TEXT,
    created_at_unix INTEGER NOT NULL,
    started_at_unix INTEGER,
    completed_at_unix INTEGER,
    FOREIGN KEY (model_invocation_id, user_id, conversation_id)
        REFERENCES model_invocations (id, user_id, conversation_id) ON DELETE CASCADE,
    FOREIGN KEY (
        model_invocation_round_id, user_id, conversation_id, model_invocation_id
    ) REFERENCES model_invocation_rounds (
        id, user_id, conversation_id, model_invocation_id
    ) ON DELETE CASCADE,
    FOREIGN KEY (message_tool_call_id, user_id, conversation_id)
        REFERENCES message_tool_calls (id, user_id, conversation_id) ON DELETE CASCADE,
    UNIQUE (message_tool_call_id),
    UNIQUE (user_id, idempotency_key),
    UNIQUE (id, user_id, conversation_id),
    CHECK (
        (status = 'awaiting_approval' AND started_at_unix IS NULL
            AND completed_at_unix IS NULL AND result_json IS NULL AND failure_kind IS NULL)
        OR
        (status = 'running' AND started_at_unix IS NOT NULL
            AND completed_at_unix IS NULL AND result_json IS NULL AND failure_kind IS NULL)
        OR
        (status = 'succeeded' AND started_at_unix IS NOT NULL
            AND completed_at_unix IS NOT NULL AND result_json IS NOT NULL AND failure_kind IS NULL)
        OR
        (status IN ('failed', 'outcome_unknown') AND started_at_unix IS NOT NULL
            AND completed_at_unix IS NOT NULL AND result_json IS NOT NULL AND failure_kind IS NOT NULL)
        OR
        (status IN ('rejected', 'expired') AND completed_at_unix IS NOT NULL
            AND result_json IS NOT NULL AND failure_kind IS NULL)
    )
) STRICT;

CREATE INDEX tool_runs_user_rate_idx
    ON tool_runs (user_id, created_at_unix DESC);

CREATE TABLE approvals (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL,
    conversation_id TEXT NOT NULL,
    model_invocation_id TEXT NOT NULL,
    tool_run_id TEXT NOT NULL,
    provider_tool_call_id TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    tool_version INTEGER NOT NULL CHECK (tool_version > 0),
    risk TEXT NOT NULL CHECK (
        risk IN ('internal_write', 'external_write', 'destructive', 'financial')
    ),
    arguments_json TEXT NOT NULL CHECK (length(arguments_json) <= 16384),
    arguments_sha256 TEXT NOT NULL CHECK (length(arguments_sha256) = 64),
    approval_summary TEXT NOT NULL CHECK (
        length(trim(approval_summary)) > 0 AND length(CAST(approval_summary AS BLOB)) <= 2048
    ),
    idempotency_key TEXT NOT NULL CHECK (length(trim(idempotency_key)) > 0),
    expires_at_unix INTEGER NOT NULL,
    created_at_unix INTEGER NOT NULL,
    FOREIGN KEY (model_invocation_id, user_id, conversation_id)
        REFERENCES model_invocations (id, user_id, conversation_id) ON DELETE CASCADE,
    FOREIGN KEY (tool_run_id, user_id, conversation_id)
        REFERENCES tool_runs (id, user_id, conversation_id) ON DELETE CASCADE,
    UNIQUE (tool_run_id),
    UNIQUE (user_id, idempotency_key),
    UNIQUE (id, user_id),
    CHECK (expires_at_unix > created_at_unix)
) STRICT;

CREATE INDEX approvals_pending_user_idx
    ON approvals (user_id, expires_at_unix);

CREATE TABLE approval_decisions (
    approval_id TEXT PRIMARY KEY NOT NULL,
    user_id INTEGER NOT NULL,
    decision TEXT NOT NULL CHECK (decision IN ('approved', 'rejected', 'expired')),
    decided_by_identity_id TEXT,
    decision_transport TEXT NOT NULL CHECK (length(trim(decision_transport)) > 0),
    decision_method TEXT NOT NULL CHECK (length(trim(decision_method)) > 0),
    decided_at_unix INTEGER NOT NULL,
    FOREIGN KEY (approval_id, user_id)
        REFERENCES approvals (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (decided_by_identity_id, user_id, decision_transport)
        REFERENCES user_identities (id, user_id, transport) ON DELETE RESTRICT,
    CHECK (
        (decision = 'expired' AND decided_by_identity_id IS NULL
            AND decision_transport = 'system')
        OR (decision IN ('approved', 'rejected') AND decided_by_identity_id IS NOT NULL
            AND decision_transport != 'system')
    )
) STRICT;
