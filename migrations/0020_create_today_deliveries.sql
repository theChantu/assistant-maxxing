CREATE TABLE today_deliveries (
    user_id INTEGER PRIMARY KEY,
    automation_id TEXT NOT NULL UNIQUE CHECK (length(automation_id) = 36),
    created_at_unix INTEGER NOT NULL,
    FOREIGN KEY (automation_id, user_id) REFERENCES automations (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE
) STRICT;

CREATE TRIGGER today_deliveries_validate_insert
BEFORE INSERT ON today_deliveries
WHEN EXISTS (
    SELECT 1 FROM agent_routines
    WHERE automation_id = NEW.automation_id AND user_id = NEW.user_id
)
BEGIN
    SELECT RAISE(ABORT, 'today delivery cannot be an agent routine');
END;

CREATE TRIGGER agent_routines_reject_today_delivery
BEFORE INSERT ON agent_routines
WHEN EXISTS (
    SELECT 1 FROM today_deliveries
    WHERE automation_id = NEW.automation_id AND user_id = NEW.user_id
)
BEGIN
    SELECT RAISE(ABORT, 'agent routine cannot be a today delivery');
END;
