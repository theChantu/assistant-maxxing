CREATE TABLE agent_action_proposals (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL,
    agent_run_id TEXT NOT NULL CHECK (length(agent_run_id) = 36),
    ordinal INTEGER NOT NULL CHECK (ordinal BETWEEN 0 AND 1),
    provider_tool_call_id TEXT NOT NULL CHECK (
        length(trim(provider_tool_call_id)) > 0
        AND length(CAST(provider_tool_call_id AS BLOB)) <= 256
    ),
    tool_name TEXT NOT NULL CHECK (
        length(tool_name) BETWEEN 1 AND 64 AND tool_name NOT GLOB '*[^a-z0-9_]*'
    ),
    tool_version INTEGER NOT NULL CHECK (tool_version > 0),
    risk TEXT NOT NULL CHECK (risk IN ('internal_write', 'external_write', 'destructive')),
    arguments_json TEXT NOT NULL CHECK (length(CAST(arguments_json AS BLOB)) <= 16384),
    arguments_sha256 TEXT NOT NULL CHECK (
        length(arguments_sha256) = 64 AND arguments_sha256 NOT GLOB '*[^0-9a-f]*'
    ),
    approval_summary TEXT NOT NULL CHECK (
        length(trim(approval_summary)) > 0
        AND length(CAST(approval_summary AS BLOB)) <= 2048
    ),
    delivery_transport TEXT NOT NULL CHECK (
        length(trim(delivery_transport)) > 0
        AND length(CAST(delivery_transport AS BLOB)) <= 64
    ),
    delivery_address TEXT NOT NULL CHECK (
        length(trim(delivery_address)) > 0
        AND length(CAST(delivery_address AS BLOB)) <= 512
    ),
    timezone TEXT NOT NULL CHECK (
        length(trim(timezone)) > 0
        AND length(CAST(timezone AS BLOB)) <= 64
    ),
    idempotency_key TEXT NOT NULL CHECK (
        length(trim(idempotency_key)) > 0
        AND length(CAST(idempotency_key AS BLOB)) <= 512
    ),
    status TEXT NOT NULL CHECK (status IN (
        'pending_decision', 'pending_execution', 'running', 'retry_wait',
        'succeeded', 'failed', 'rejected', 'expired', 'cancelled', 'outcome_unknown'
    )),
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count BETWEEN 0 AND 5),
    next_attempt_at_unix INTEGER,
    claim_token TEXT CHECK (claim_token IS NULL OR length(claim_token) = 36),
    claimed_at_unix INTEGER,
    expires_at_unix INTEGER NOT NULL,
    decision TEXT CHECK (decision IS NULL OR decision IN ('approved', 'rejected')),
    decided_by_identity_id TEXT,
    decision_transport TEXT,
    decision_method TEXT,
    decided_at_unix INTEGER,
    failure_kind TEXT CHECK (
        failure_kind IS NULL OR length(trim(failure_kind)) BETWEEN 1 AND 64
    ),
    created_at_unix INTEGER NOT NULL,
    state_changed_at_unix INTEGER NOT NULL,
    terminal_at_unix INTEGER,
    UNIQUE (agent_run_id, ordinal),
    UNIQUE (user_id, idempotency_key),
    UNIQUE (id, user_id),
    FOREIGN KEY (agent_run_id, user_id) REFERENCES agent_runs (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (decided_by_identity_id, user_id, decision_transport)
        REFERENCES user_identities (id, user_id, transport) ON DELETE RESTRICT,
    CHECK (expires_at_unix > created_at_unix),
    CHECK (state_changed_at_unix >= created_at_unix),
    CHECK (
        (status = 'pending_decision' AND attempt_count = 0 AND next_attempt_at_unix IS NULL
            AND claim_token IS NULL AND claimed_at_unix IS NULL AND decision IS NULL
            AND decided_by_identity_id IS NULL AND decision_transport IS NULL
            AND decision_method IS NULL AND decided_at_unix IS NULL
            AND failure_kind IS NULL AND terminal_at_unix IS NULL)
        OR (status IN ('pending_execution', 'retry_wait') AND attempt_count BETWEEN 0 AND 4
            AND next_attempt_at_unix IS NOT NULL AND claim_token IS NULL AND claimed_at_unix IS NULL
            AND decision = 'approved' AND decided_by_identity_id IS NOT NULL
            AND decision_transport IS NOT NULL AND decision_method IS NOT NULL
            AND decided_at_unix IS NOT NULL AND terminal_at_unix IS NULL)
        OR (status = 'running' AND attempt_count BETWEEN 1 AND 5
            AND next_attempt_at_unix IS NULL AND claim_token IS NOT NULL AND claimed_at_unix IS NOT NULL
            AND decision = 'approved' AND decided_by_identity_id IS NOT NULL
            AND decision_transport IS NOT NULL AND decision_method IS NOT NULL
            AND decided_at_unix IS NOT NULL AND failure_kind IS NULL AND terminal_at_unix IS NULL)
        OR (status IN ('succeeded', 'failed', 'outcome_unknown') AND attempt_count BETWEEN 1 AND 5
            AND next_attempt_at_unix IS NULL AND claim_token IS NULL AND claimed_at_unix IS NULL
            AND decision = 'approved' AND decided_by_identity_id IS NOT NULL
            AND decision_transport IS NOT NULL AND decision_method IS NOT NULL
            AND decided_at_unix IS NOT NULL AND terminal_at_unix IS NOT NULL
            AND ((status = 'succeeded' AND failure_kind IS NULL)
                OR (status IN ('failed', 'outcome_unknown') AND failure_kind IS NOT NULL)))
        OR (status = 'rejected' AND attempt_count = 0 AND next_attempt_at_unix IS NULL
            AND claim_token IS NULL AND claimed_at_unix IS NULL AND decision = 'rejected'
            AND decided_by_identity_id IS NOT NULL AND decision_transport IS NOT NULL
            AND decision_method IS NOT NULL AND decided_at_unix IS NOT NULL
            AND failure_kind IS NULL AND terminal_at_unix IS NOT NULL)
        OR (status = 'expired' AND attempt_count = 0
            AND next_attempt_at_unix IS NULL AND claim_token IS NULL AND claimed_at_unix IS NULL
            AND decision IS NULL AND decided_by_identity_id IS NULL AND decision_transport IS NULL
            AND decision_method IS NULL AND decided_at_unix IS NULL
            AND failure_kind IS NULL AND terminal_at_unix IS NOT NULL)
        OR (status = 'cancelled' AND attempt_count BETWEEN 0 AND 4
            AND next_attempt_at_unix IS NULL AND claim_token IS NULL AND claimed_at_unix IS NULL
            AND failure_kind IS NULL AND terminal_at_unix IS NOT NULL
            AND ((decision IS NULL AND attempt_count = 0 AND decided_by_identity_id IS NULL
                    AND decision_transport IS NULL AND decision_method IS NULL
                    AND decided_at_unix IS NULL)
                OR (decision = 'approved' AND decided_by_identity_id IS NOT NULL
                    AND decision_transport IS NOT NULL AND decision_method IS NOT NULL
                    AND decided_at_unix IS NOT NULL)))
    )
) STRICT;

CREATE INDEX agent_action_proposals_owner_idx
    ON agent_action_proposals (user_id, status, created_at_unix, id);

CREATE INDEX agent_action_proposals_claim_idx
    ON agent_action_proposals (status, next_attempt_at_unix, created_at_unix, id);

CREATE TABLE agent_action_events (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    proposal_id TEXT NOT NULL CHECK (length(proposal_id) = 36),
    user_id INTEGER NOT NULL,
    event_kind TEXT NOT NULL CHECK (event_kind IN (
        'created', 'approved', 'rejected', 'claimed', 'retry_wait',
        'succeeded', 'failed', 'expired', 'cancelled', 'outcome_unknown'
    )),
    attempt_number INTEGER NOT NULL CHECK (attempt_number BETWEEN 0 AND 5),
    failure_kind TEXT,
    created_at_unix INTEGER NOT NULL,
    FOREIGN KEY (proposal_id, user_id)
        REFERENCES agent_action_proposals (id, user_id) ON DELETE CASCADE,
    CHECK (failure_kind IS NULL OR event_kind IN ('retry_wait', 'failed', 'outcome_unknown'))
) STRICT;

CREATE INDEX agent_action_events_owner_idx
    ON agent_action_events (user_id, created_at_unix DESC, sequence DESC);

CREATE TRIGGER agent_action_proposals_identity_immutable
BEFORE UPDATE OF id, user_id, agent_run_id, ordinal, provider_tool_call_id, tool_name,
    tool_version, risk, arguments_json, arguments_sha256, approval_summary,
    delivery_transport, delivery_address, timezone, idempotency_key, expires_at_unix,
    created_at_unix ON agent_action_proposals
BEGIN
    SELECT RAISE(ABORT, 'agent action proposal identity is immutable');
END;

CREATE TRIGGER agent_action_proposals_terminal_immutable
BEFORE UPDATE ON agent_action_proposals
WHEN OLD.status IN ('succeeded', 'failed', 'rejected', 'expired', 'cancelled', 'outcome_unknown')
BEGIN
    SELECT RAISE(ABORT, 'terminal agent action proposal is immutable');
END;

CREATE TRIGGER agent_action_proposals_validate_transition
BEFORE UPDATE OF status ON agent_action_proposals
WHEN NEW.status != OLD.status AND NOT (
    (OLD.status = 'pending_decision' AND NEW.status IN ('pending_execution', 'rejected', 'expired', 'cancelled'))
    OR (OLD.status = 'pending_execution' AND NEW.status IN ('running', 'expired', 'cancelled'))
    OR (OLD.status = 'retry_wait' AND NEW.status IN ('running', 'cancelled'))
    OR (OLD.status = 'running' AND NEW.status IN ('retry_wait', 'succeeded', 'failed', 'outcome_unknown'))
)
BEGIN
    SELECT RAISE(ABORT, 'invalid agent action proposal transition');
END;

CREATE TRIGGER agent_action_proposals_audit_create
AFTER INSERT ON agent_action_proposals
BEGIN
    INSERT INTO agent_action_events (
        proposal_id, user_id, event_kind, attempt_number, failure_kind, created_at_unix
    ) VALUES (NEW.id, NEW.user_id, 'created', 0, NULL, NEW.created_at_unix);
END;

CREATE TRIGGER agent_action_proposals_audit_transition
AFTER UPDATE OF status ON agent_action_proposals
WHEN NEW.status != OLD.status
BEGIN
    INSERT INTO agent_action_events (
        proposal_id, user_id, event_kind, attempt_number, failure_kind, created_at_unix
    ) VALUES (
        NEW.id, NEW.user_id,
        CASE
            WHEN NEW.status = 'pending_execution' THEN 'approved'
            WHEN NEW.status = 'running' THEN 'claimed'
            ELSE NEW.status
        END,
        NEW.attempt_count,
        CASE WHEN NEW.status IN ('retry_wait', 'failed', 'outcome_unknown')
            THEN NEW.failure_kind ELSE NULL END,
        NEW.state_changed_at_unix
    );
END;

CREATE TRIGGER automations_cancel_agent_action_proposals
AFTER UPDATE OF status ON automations
WHEN NEW.status = 'cancelled' AND OLD.status != 'cancelled'
BEGIN
    UPDATE agent_action_proposals
    SET status = 'outcome_unknown', claim_token = NULL, claimed_at_unix = NULL,
        failure_kind = 'routine_cancelled', state_changed_at_unix = NEW.cancelled_at_unix,
        terminal_at_unix = NEW.cancelled_at_unix
    WHERE user_id = NEW.user_id
        AND agent_run_id IN (
            SELECT id FROM agent_runs
            WHERE automation_id = NEW.id AND user_id = NEW.user_id
        )
        AND status = 'running';

    UPDATE agent_action_proposals
    SET status = 'cancelled', next_attempt_at_unix = NULL,
        state_changed_at_unix = NEW.cancelled_at_unix,
        terminal_at_unix = NEW.cancelled_at_unix
    WHERE user_id = NEW.user_id
        AND agent_run_id IN (
            SELECT id FROM agent_runs
            WHERE automation_id = NEW.id AND user_id = NEW.user_id
        )
        AND status IN ('pending_decision', 'pending_execution', 'retry_wait');
END;
