ALTER TABLE agent_runs ADD COLUMN trigger_kind TEXT NOT NULL DEFAULT 'scheduled'
    CHECK (trigger_kind IN ('scheduled', 'manual'));

DROP TRIGGER agent_runs_identity_immutable;

CREATE TRIGGER agent_runs_identity_immutable
BEFORE UPDATE OF id, user_id, automation_id, automation_occurrence_id, model_alias,
    action_policy, action_scope, trigger_kind, goal_snapshot, context_json, scheduled_for_unix,
    timezone, created_at_unix
ON agent_runs
BEGIN
    SELECT RAISE(ABORT, 'agent run identity is immutable');
END;
