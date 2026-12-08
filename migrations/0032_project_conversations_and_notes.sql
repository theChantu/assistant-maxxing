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

-- Owner-approved notes about a project's decisions, suggestions, disagreements, and open
-- questions. Each cites the message it came from; deleting that message deletes the note.
-- Notes are never edited: a later decision settles an earlier note, and statuses are derived.
CREATE TABLE project_notes (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL,
    project_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('decision', 'suggestion', 'disagreement', 'open_question')),
    content TEXT NOT NULL CHECK (
        length(trim(content, char(9) || char(10) || char(11) || char(12) || char(13) || char(32))) > 0
        AND length(CAST(content AS BLOB)) <= 500
    ),
    source_conversation_id TEXT NOT NULL,
    source_message_id TEXT NOT NULL,
    settles_note_id TEXT REFERENCES project_notes (id) ON DELETE SET NULL,
    settlement TEXT CHECK (settlement IN ('superseded', 'accepted', 'rejected', 'resolved')),
    created_at_unix INTEGER NOT NULL,
    UNIQUE (id, user_id),
    FOREIGN KEY (project_id, user_id) REFERENCES projects (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (source_message_id, user_id, source_conversation_id)
        REFERENCES messages (id, user_id, conversation_id) ON DELETE CASCADE,
    CHECK (settlement IS NOT NULL OR settles_note_id IS NULL),
    CHECK (settlement IS NULL OR kind = 'decision'),
    CHECK (settles_note_id IS NULL OR settles_note_id != id)
) STRICT;

CREATE UNIQUE INDEX project_notes_settled_once_idx
    ON project_notes (settles_note_id)
    WHERE settles_note_id IS NOT NULL;

CREATE INDEX project_notes_project_idx
    ON project_notes (user_id, project_id, created_at_unix, id);

CREATE INDEX project_notes_source_idx
    ON project_notes (source_message_id);

CREATE TRIGGER project_notes_limit
BEFORE INSERT ON project_notes
WHEN (SELECT COUNT(*) FROM project_notes WHERE project_id = NEW.project_id) >= 200
BEGIN
    SELECT RAISE(ABORT, 'project note limit reached');
END;

CREATE TRIGGER project_notes_immutable
BEFORE UPDATE OF id, user_id, project_id, kind, content, source_conversation_id,
    source_message_id, settlement, created_at_unix ON project_notes
BEGIN
    SELECT RAISE(ABORT, 'project notes are immutable');
END;
