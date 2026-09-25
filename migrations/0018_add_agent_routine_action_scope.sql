ALTER TABLE agent_routines ADD COLUMN action_scope TEXT NOT NULL DEFAULT 'all'
    CHECK (action_scope IN (
        'todos', 'reminders', 'todos,reminders', 'automations',
        'todos,automations', 'reminders,automations', 'all'
    ));

ALTER TABLE agent_runs ADD COLUMN action_scope TEXT NOT NULL DEFAULT 'all'
    CHECK (action_scope IN (
        'todos', 'reminders', 'todos,reminders', 'automations',
        'todos,automations', 'reminders,automations', 'all'
    ));

DROP TRIGGER agent_runs_identity_immutable;

CREATE TRIGGER agent_runs_identity_immutable
BEFORE UPDATE OF id, user_id, automation_id, automation_occurrence_id, model_alias,
    action_policy, action_scope, goal_snapshot, context_json, scheduled_for_unix, timezone,
    created_at_unix
ON agent_runs
BEGIN
    SELECT RAISE(ABORT, 'agent run identity is immutable');
END;
