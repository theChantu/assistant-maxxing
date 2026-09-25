ALTER TABLE agent_runs ADD COLUMN model_request_count INTEGER NOT NULL DEFAULT 0
    CHECK (model_request_count BETWEEN 0 AND 2);

ALTER TABLE agent_runs ADD COLUMN tool_call_count INTEGER NOT NULL DEFAULT 0
    CHECK (tool_call_count BETWEEN 0 AND 2);

CREATE TRIGGER agent_runs_validate_budgets
BEFORE UPDATE OF status, model_request_count, tool_call_count ON agent_runs
WHEN NOT (
    (NEW.status IN ('pending', 'running', 'cancelled', 'failed')
        AND NEW.model_request_count = 0 AND NEW.tool_call_count = 0)
    OR (NEW.status IN ('queued', 'delivered', 'failed', 'cancelled')
        AND NEW.model_request_count BETWEEN 1 AND 2
        AND NEW.tool_call_count BETWEEN 0 AND 2
        AND (NEW.tool_call_count = 0 OR NEW.model_request_count = 2))
)
BEGIN
    SELECT RAISE(ABORT, 'invalid agent run budget state');
END;
