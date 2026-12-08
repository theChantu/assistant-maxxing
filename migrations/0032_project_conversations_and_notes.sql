CREATE TABLE project_conversations (
    project_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    conversation_id TEXT NOT NULL,
    attached_at_unix INTEGER NOT NULL,
    PRIMARY KEY (project_id, conversation_id),
    UNIQUE (user_id, conversation_id),
    FOREIGN KEY (project_id, user_id) REFERENCES projects (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (conversation_id, user_id) REFERENCES conversations (id, user_id) ON DELETE CASCADE
) STRICT;

CREATE TRIGGER project_conversations_limit
BEFORE INSERT ON project_conversations
WHEN (SELECT COUNT(*) FROM project_conversations WHERE project_id = NEW.project_id) >= 100
BEGIN
    SELECT RAISE(ABORT, 'project resource limit reached');
END;
