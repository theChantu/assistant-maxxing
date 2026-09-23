CREATE TABLE agent_routines (
    automation_id TEXT PRIMARY KEY NOT NULL CHECK (length(automation_id) = 36),
    user_id INTEGER NOT NULL,
    model_alias TEXT NOT NULL CHECK (
        length(trim(model_alias)) > 0 AND length(CAST(model_alias AS BLOB)) <= 128
    ),
    created_at_unix INTEGER NOT NULL,
    UNIQUE (automation_id, user_id),
    FOREIGN KEY (automation_id, user_id)
        REFERENCES automations (id, user_id) ON DELETE CASCADE
) STRICT;

CREATE INDEX agent_routines_user_idx
    ON agent_routines (user_id, created_at_unix, automation_id);

CREATE TABLE agent_runs (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL,
    automation_id TEXT NOT NULL CHECK (length(automation_id) = 36),
    automation_occurrence_id TEXT NOT NULL UNIQUE CHECK (length(automation_occurrence_id) = 36),
    model_alias TEXT NOT NULL CHECK (
        length(trim(model_alias)) > 0 AND length(CAST(model_alias AS BLOB)) <= 128
    ),
    goal_snapshot TEXT NOT NULL CHECK (
        length(trim(goal_snapshot)) > 0 AND length(CAST(goal_snapshot AS BLOB)) <= 1500
    ),
    context_json TEXT NOT NULL CHECK (length(CAST(context_json AS BLOB)) <= 16384),
    scheduled_for_unix INTEGER NOT NULL,
    timezone TEXT NOT NULL CHECK (length(trim(timezone)) > 0),
    status TEXT NOT NULL CHECK (
        status IN ('pending', 'running', 'queued', 'delivered', 'failed', 'cancelled')
    ),
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count BETWEEN 0 AND 5),
    next_retry_at_unix INTEGER,
    claim_token TEXT CHECK (claim_token IS NULL OR length(claim_token) = 36),
    claimed_at_unix INTEGER,
    requested_model_id TEXT CHECK (
        requested_model_id IS NULL OR (
            length(trim(requested_model_id)) > 0
            AND length(CAST(requested_model_id AS BLOB)) <= 512
        )
    ),
    failure_kind TEXT CHECK (
        failure_kind IS NULL OR length(trim(failure_kind)) BETWEEN 1 AND 64
    ),
    created_at_unix INTEGER NOT NULL,
    queued_at_unix INTEGER,
    terminal_at_unix INTEGER,
    UNIQUE (id, user_id),
    FOREIGN KEY (automation_id, user_id)
        REFERENCES agent_routines (automation_id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (automation_occurrence_id, user_id)
        REFERENCES automation_occurrences (id, user_id) ON DELETE CASCADE,
    CHECK (claimed_at_unix IS NULL OR claimed_at_unix >= created_at_unix),
    CHECK (queued_at_unix IS NULL OR queued_at_unix >= created_at_unix),
    CHECK (terminal_at_unix IS NULL OR terminal_at_unix >= created_at_unix),
    CHECK (
        (status = 'pending' AND attempt_count BETWEEN 0 AND 4
            AND claim_token IS NULL AND claimed_at_unix IS NULL
            AND next_retry_at_unix IS NOT NULL AND requested_model_id IS NULL
            AND queued_at_unix IS NULL AND terminal_at_unix IS NULL)
        OR (status = 'running' AND attempt_count BETWEEN 1 AND 5
            AND claim_token IS NOT NULL AND claimed_at_unix IS NOT NULL
            AND next_retry_at_unix IS NULL AND requested_model_id IS NULL
            AND failure_kind IS NULL AND queued_at_unix IS NULL AND terminal_at_unix IS NULL)
        OR (status = 'queued' AND attempt_count BETWEEN 1 AND 5
            AND claim_token IS NULL AND claimed_at_unix IS NULL
            AND next_retry_at_unix IS NULL AND requested_model_id IS NOT NULL
            AND failure_kind IS NULL AND queued_at_unix IS NOT NULL AND terminal_at_unix IS NULL)
        OR (status = 'delivered' AND attempt_count BETWEEN 1 AND 5
            AND claim_token IS NULL AND claimed_at_unix IS NULL
            AND next_retry_at_unix IS NULL AND requested_model_id IS NOT NULL
            AND failure_kind IS NULL AND queued_at_unix IS NOT NULL AND terminal_at_unix IS NOT NULL)
        OR (status IN ('failed', 'cancelled') AND claim_token IS NULL
            AND claimed_at_unix IS NULL AND next_retry_at_unix IS NULL
            AND terminal_at_unix IS NOT NULL
            AND ((status = 'failed' AND failure_kind IS NOT NULL
                    AND ((queued_at_unix IS NULL AND requested_model_id IS NULL)
                        OR (queued_at_unix IS NOT NULL AND requested_model_id IS NOT NULL)))
                OR (status = 'cancelled' AND failure_kind IS NULL)))
    )
) STRICT;

CREATE INDEX agent_runs_claim_idx
    ON agent_runs (status, next_retry_at_unix, created_at_unix, id);

CREATE INDEX agent_runs_routine_idx
    ON agent_runs (user_id, automation_id, scheduled_for_unix DESC);

CREATE UNIQUE INDEX agent_runs_one_nonterminal_routine_idx
    ON agent_runs (user_id, automation_id)
    WHERE status IN ('pending', 'running', 'queued');

CREATE TRIGGER agent_runs_identity_immutable
BEFORE UPDATE OF id, user_id, automation_id, automation_occurrence_id, model_alias,
    goal_snapshot, context_json, scheduled_for_unix, timezone, created_at_unix ON agent_runs
BEGIN
    SELECT RAISE(ABORT, 'agent run identity is immutable');
END;

CREATE TRIGGER agent_runs_terminal_immutable
BEFORE UPDATE ON agent_runs
WHEN OLD.status IN ('delivered', 'failed', 'cancelled')
BEGIN
    SELECT RAISE(ABORT, 'terminal agent run is immutable');
END;

CREATE TABLE agent_run_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id TEXT NOT NULL CHECK (length(run_id) = 36),
    user_id INTEGER NOT NULL,
    event_kind TEXT NOT NULL CHECK (
        event_kind IN ('created', 'claimed', 'retry_wait', 'queued', 'delivered', 'failed', 'cancelled')
    ),
    attempt_number INTEGER NOT NULL CHECK (attempt_number BETWEEN 0 AND 5),
    failure_kind TEXT CHECK (
        failure_kind IS NULL OR length(trim(failure_kind)) BETWEEN 1 AND 64
    ),
    created_at_unix INTEGER NOT NULL,
    FOREIGN KEY (run_id, user_id) REFERENCES agent_runs (id, user_id) ON DELETE CASCADE,
    CHECK ((event_kind IN ('retry_wait', 'failed')) OR failure_kind IS NULL)
) STRICT;

CREATE INDEX agent_run_events_owner_idx
    ON agent_run_events (user_id, created_at_unix DESC, id DESC);

CREATE TRIGGER agent_runs_audit_create
AFTER INSERT ON agent_runs
BEGIN
    INSERT INTO agent_run_events (
        run_id, user_id, event_kind, attempt_number, failure_kind, created_at_unix
    ) VALUES (NEW.id, NEW.user_id, 'created', 0, NULL, NEW.created_at_unix);
END;

CREATE TRIGGER agent_runs_audit_transition
AFTER UPDATE OF status ON agent_runs
WHEN NEW.status != OLD.status
BEGIN
    INSERT INTO agent_run_events (
        run_id, user_id, event_kind, attempt_number, failure_kind, created_at_unix
    ) VALUES (
        NEW.id,
        NEW.user_id,
        CASE
            WHEN NEW.status = 'running' THEN 'claimed'
            WHEN NEW.status = 'pending' THEN 'retry_wait'
            ELSE NEW.status
        END,
        NEW.attempt_count,
        CASE WHEN NEW.status IN ('pending', 'failed') THEN NEW.failure_kind ELSE NULL END,
        COALESCE(NEW.terminal_at_unix, NEW.queued_at_unix, NEW.claimed_at_unix, NEW.next_retry_at_unix)
    );
END;

CREATE TRIGGER agent_runs_validate_transition
BEFORE UPDATE OF status ON agent_runs
WHEN NEW.status != OLD.status AND NOT (
    (OLD.status = 'pending' AND NEW.status IN ('running', 'failed', 'cancelled'))
    OR (OLD.status = 'running' AND NEW.status IN ('pending', 'queued', 'failed', 'cancelled'))
    OR (OLD.status = 'queued' AND NEW.status IN ('delivered', 'failed', 'cancelled'))
)
BEGIN
    SELECT RAISE(ABORT, 'invalid agent run transition');
END;

CREATE TRIGGER automation_occurrence_reconciles_agent_run
AFTER UPDATE OF status ON automation_occurrences
WHEN NEW.status IN ('delivered', 'failed', 'cancelled')
BEGIN
    UPDATE agent_runs
    SET status = NEW.status,
        terminal_at_unix = COALESCE(NEW.delivered_at_unix, NEW.failed_at_unix, NEW.cancelled_at_unix),
        failure_kind = CASE WHEN NEW.status = 'failed' THEN 'delivery_failed' ELSE NULL END,
        claim_token = NULL,
        claimed_at_unix = NULL,
        next_retry_at_unix = NULL,
        queued_at_unix = CASE WHEN NEW.status = 'cancelled' THEN NULL ELSE queued_at_unix END,
        requested_model_id = CASE WHEN NEW.status = 'cancelled' THEN NULL ELSE requested_model_id END
    WHERE automation_occurrence_id = NEW.id AND user_id = NEW.user_id
        AND status IN ('pending', 'running', 'queued');
END;
