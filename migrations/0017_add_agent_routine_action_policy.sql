ALTER TABLE agent_routines ADD COLUMN action_policy TEXT NOT NULL DEFAULT 'internal_write'
    CHECK (action_policy IN ('read_only', 'internal_write', 'external_write', 'destructive'));

ALTER TABLE agent_runs ADD COLUMN action_policy TEXT NOT NULL DEFAULT 'internal_write'
    CHECK (action_policy IN ('read_only', 'internal_write', 'external_write', 'destructive'));

DROP TRIGGER agent_runs_identity_immutable;

CREATE TRIGGER agent_runs_identity_immutable
BEFORE UPDATE OF id, user_id, automation_id, automation_occurrence_id, model_alias,
    action_policy, goal_snapshot, context_json, scheduled_for_unix, timezone, created_at_unix
ON agent_runs
BEGIN
    SELECT RAISE(ABORT, 'agent run identity is immutable');
END;
