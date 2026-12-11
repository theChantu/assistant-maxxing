-- Embedding vectors for searching by meaning: one per memory, moment and conversation message.
-- They are derived from the text, so they are never exported; the index worker rebuilds any that
-- are missing, belong to another model, or are older than their source row.
--
-- Vectors are little-endian f32 values of unit length. Deleting the source row (or the owner)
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

-- Only the owner's and the assistant's words are embedded; messages are never edited. History
-- can grow to hundreds of thousands of messages, so their vectors live in a sqlite-vec `vec0`
-- table, which finds the nearest ones inside SQLite (about 18x faster than reading every vector
-- out at 100,000 messages). Its rowid is the message's rowid.
--
-- `message_embeddings` records which messages have a vector and from which model; it cascades
-- with its message like the tables above, and the index worker finds unembedded messages through
-- it without probing the virtual table.
CREATE TABLE message_embeddings (
    message_id TEXT PRIMARY KEY NOT NULL REFERENCES messages (id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    model TEXT NOT NULL CHECK (length(model) BETWEEN 1 AND 128)
) STRICT;

CREATE INDEX message_embeddings_by_user_idx ON message_embeddings (user_id);

-- float[384] is the size of the current model's vectors; a model of another size needs this
-- table changed.
CREATE VIRTUAL TABLE message_vectors USING vec0(
    user_id integer partition key,
    created_at_unix integer,
    embedding float[384] distance_metric=cosine
);

-- A virtual table cannot have foreign keys, so this does the cascade's job: deleting a message,
-- its conversation or its owner deletes its vector.
CREATE TRIGGER message_vectors_drop
AFTER DELETE ON messages
BEGIN
    DELETE FROM message_vectors WHERE rowid = OLD.rowid;
END;
