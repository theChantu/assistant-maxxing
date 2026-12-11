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
    -- Each archive section's name and how many records it restored, as a JSON array of pairs.
    counts_json TEXT NOT NULL CHECK (json_valid(counts_json)),
    restored_at_unix INTEGER NOT NULL,
    PRIMARY KEY (user_id, idempotency_key_sha256)
) STRICT;
