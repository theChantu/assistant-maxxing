CREATE TABLE approval_executions (
    approval_id TEXT PRIMARY KEY NOT NULL CHECK (length(approval_id) = 36),
    user_id INTEGER NOT NULL,
    tool_run_id TEXT NOT NULL UNIQUE CHECK (length(tool_run_id) = 36),
    status TEXT NOT NULL CHECK (
        status IN ('pending', 'running', 'retry_wait', 'succeeded', 'failed', 'outcome_unknown')
    ),
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count BETWEEN 0 AND 5),
    claim_token TEXT CHECK (claim_token IS NULL OR length(claim_token) = 36),
    claimed_at_unix INTEGER,
    next_retry_at_unix INTEGER,
    failure_kind TEXT CHECK (
        failure_kind IS NULL OR length(trim(failure_kind)) BETWEEN 1 AND 128
    ),
    created_at_unix INTEGER NOT NULL,
    updated_at_unix INTEGER NOT NULL,
    terminal_at_unix INTEGER,
    FOREIGN KEY (approval_id, user_id)
        REFERENCES approvals (id, user_id) ON DELETE CASCADE,
    CHECK (updated_at_unix >= created_at_unix),
    CHECK (terminal_at_unix IS NULL OR terminal_at_unix >= created_at_unix),
    CHECK (
        (status = 'pending' AND attempt_count = 0 AND claim_token IS NULL
            AND claimed_at_unix IS NULL AND next_retry_at_unix IS NULL
            AND failure_kind IS NULL AND terminal_at_unix IS NULL)
        OR (status = 'running' AND attempt_count BETWEEN 1 AND 5 AND claim_token IS NOT NULL
            AND claimed_at_unix IS NOT NULL AND next_retry_at_unix IS NULL
            AND failure_kind IS NULL AND terminal_at_unix IS NULL)
        OR (status = 'retry_wait' AND attempt_count BETWEEN 1 AND 4 AND claim_token IS NULL
            AND claimed_at_unix IS NULL AND next_retry_at_unix IS NOT NULL
            AND failure_kind IS NOT NULL AND terminal_at_unix IS NULL)
        OR (status IN ('succeeded', 'failed', 'outcome_unknown')
            AND attempt_count BETWEEN 1 AND 5 AND claim_token IS NULL
            AND claimed_at_unix IS NULL AND next_retry_at_unix IS NULL
            AND terminal_at_unix IS NOT NULL
            AND ((status = 'succeeded' AND failure_kind IS NULL)
                OR (status IN ('failed', 'outcome_unknown') AND failure_kind IS NOT NULL)))
    )
) STRICT;

CREATE INDEX approval_executions_claim_idx
    ON approval_executions (status, next_retry_at_unix, updated_at_unix);

CREATE TABLE approval_events (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    approval_id TEXT NOT NULL CHECK (length(approval_id) = 36),
    user_id INTEGER NOT NULL,
    tool_run_id TEXT NOT NULL CHECK (length(tool_run_id) = 36),
    model_invocation_id TEXT NOT NULL CHECK (length(model_invocation_id) = 36),
    event_type TEXT NOT NULL CHECK (
        event_type IN (
            'created', 'approved', 'rejected', 'expired', 'execution_started',
            'retry_scheduled', 'execution_succeeded', 'execution_failed',
            'outcome_unknown', 'invocation_resumed'
        )
    ),
    actor_identity_id TEXT CHECK (actor_identity_id IS NULL OR length(actor_identity_id) = 36),
    actor_transport TEXT NOT NULL CHECK (length(trim(actor_transport)) BETWEEN 1 AND 64),
    actor_method TEXT NOT NULL CHECK (length(trim(actor_method)) BETWEEN 1 AND 512),
    attempt_number INTEGER CHECK (attempt_number BETWEEN 1 AND 5),
    failure_kind TEXT CHECK (
        failure_kind IS NULL OR length(trim(failure_kind)) BETWEEN 1 AND 128
    ),
    occurred_at_unix INTEGER NOT NULL,
    FOREIGN KEY (user_id)
        REFERENCES users (id) ON DELETE CASCADE,
    CHECK (
        (actor_transport = 'system' AND actor_identity_id IS NULL)
        OR (actor_transport != 'system' AND actor_identity_id IS NOT NULL)
    )
) STRICT;

CREATE INDEX approval_events_owner_time_idx
    ON approval_events (user_id, occurred_at_unix DESC, sequence DESC);

CREATE INDEX approval_events_system_time_idx
    ON approval_events (occurred_at_unix DESC, sequence DESC);
