CREATE TABLE user_data_restore_receipts (
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    idempotency_key_sha256 TEXT NOT NULL CHECK (
        length(idempotency_key_sha256) = 64
        AND idempotency_key_sha256 NOT GLOB '*[^0-9a-f]*'
    ),
    archive_sha256 TEXT NOT NULL CHECK (
        length(archive_sha256) = 64
        AND archive_sha256 NOT GLOB '*[^0-9a-f]*'
    ),
    conversation_count INTEGER NOT NULL CHECK (conversation_count >= 0),
    memory_count INTEGER NOT NULL CHECK (memory_count >= 0),
    reminder_count INTEGER NOT NULL CHECK (reminder_count >= 0),
    todo_count INTEGER NOT NULL CHECK (todo_count >= 0),
    automation_count INTEGER NOT NULL CHECK (automation_count >= 0),
    restored_at_unix INTEGER NOT NULL,
    PRIMARY KEY (user_id, idempotency_key_sha256)
) STRICT;
