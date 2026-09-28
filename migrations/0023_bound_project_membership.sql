CREATE TRIGGER project_todos_limit
BEFORE INSERT ON project_todos
WHEN (SELECT COUNT(*) FROM project_todos WHERE project_id = NEW.project_id) >= 100
BEGIN
    SELECT RAISE(ABORT, 'project resource limit reached');
END;

CREATE TRIGGER project_reminders_limit
BEFORE INSERT ON project_reminders
WHEN (SELECT COUNT(*) FROM project_reminders WHERE project_id = NEW.project_id) >= 100
BEGIN
    SELECT RAISE(ABORT, 'project resource limit reached');
END;

CREATE TRIGGER project_memories_limit
BEFORE INSERT ON project_memories
WHEN (SELECT COUNT(*) FROM project_memories WHERE project_id = NEW.project_id) >= 100
BEGIN
    SELECT RAISE(ABORT, 'project resource limit reached');
END;

CREATE TRIGGER project_routines_limit
BEFORE INSERT ON project_routines
WHEN (SELECT COUNT(*) FROM project_routines WHERE project_id = NEW.project_id) >= 100
BEGIN
    SELECT RAISE(ABORT, 'project resource limit reached');
END;
