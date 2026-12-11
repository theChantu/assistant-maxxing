-- Embedding vectors for searching by meaning: one per memory, moment and conversation message.
-- They are derived from the text, so they are never exported; the index worker rebuilds any that
-- are missing, belong to another model, or are older than their source row.
--
-- `vector` holds little-endian f32 values of unit length. Deleting the source row (or the owner)
-- deletes its vector.

CREATE TABLE memory_embeddings (
    memory_id TEXT PRIMARY KEY NOT NULL REFERENCES memories (id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    model TEXT NOT NULL CHECK (length(model) BETWEEN 1 AND 128),
    -- The memory's updated_at_unix when it was embedded; a later edit makes the vector stale.
    source_updated_at_unix INTEGER NOT NULL,
    vector BLOB NOT NULL CHECK (length(vector) > 0 AND length(vector) % 4 = 0)
) STRICT;

CREATE INDEX memory_embeddings_by_user_idx ON memory_embeddings (user_id);

-- A memory that is no longer active is never recalled, so its vector goes too.
CREATE TRIGGER memory_embeddings_drop_inactive
AFTER UPDATE OF lifecycle_status ON memories
WHEN NEW.lifecycle_status <> 'active'
BEGIN
    DELETE FROM memory_embeddings WHERE memory_id = NEW.id;
END;

CREATE TABLE moment_embeddings (
    moment_id TEXT PRIMARY KEY NOT NULL REFERENCES moments (id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    model TEXT NOT NULL CHECK (length(model) BETWEEN 1 AND 128),
    source_updated_at_unix INTEGER NOT NULL,
    vector BLOB NOT NULL CHECK (length(vector) > 0 AND length(vector) % 4 = 0)
) STRICT;

CREATE INDEX moment_embeddings_by_user_idx ON moment_embeddings (user_id);

-- Only the owner's and the assistant's words are embedded; messages are never edited.
CREATE TABLE message_embeddings (
    message_id TEXT PRIMARY KEY NOT NULL REFERENCES messages (id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    model TEXT NOT NULL CHECK (length(model) BETWEEN 1 AND 128),
    vector BLOB NOT NULL CHECK (length(vector) > 0 AND length(vector) % 4 = 0)
) STRICT;

CREATE INDEX message_embeddings_by_user_idx ON message_embeddings (user_id);
