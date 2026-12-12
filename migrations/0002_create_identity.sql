CREATE TABLE users (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    role TEXT NOT NULL CHECK (role IN ('admin', 'member')),
    status TEXT NOT NULL CHECK (status IN ('active', 'disabled')),
    created_at_unix INTEGER NOT NULL,
    updated_at_unix INTEGER NOT NULL
) STRICT;

CREATE TABLE user_identities (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    transport TEXT NOT NULL CHECK (length(trim(transport)) > 0),
    external_id TEXT NOT NULL CHECK (length(trim(external_id)) > 0),
    created_at_unix INTEGER NOT NULL,
    UNIQUE (transport, external_id),
    UNIQUE (user_id, transport),
    UNIQUE (id, transport),
    UNIQUE (id, user_id, transport)
) STRICT;

CREATE TABLE api_tokens (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    user_identity_id TEXT NOT NULL,
    transport TEXT NOT NULL DEFAULT 'http' CHECK (transport = 'http'),
    label TEXT NOT NULL CHECK (length(trim(label)) BETWEEN 1 AND 100),
    secret_hash BLOB NOT NULL CHECK (length(secret_hash) = 32),
    created_at_unix INTEGER NOT NULL,
    expires_at_unix INTEGER NOT NULL,
    revoked_at_unix INTEGER,
    FOREIGN KEY (user_identity_id, user_id, transport)
        REFERENCES user_identities (id, user_id, transport) ON DELETE CASCADE,
    CHECK (expires_at_unix > created_at_unix),
    CHECK (revoked_at_unix IS NULL OR revoked_at_unix >= created_at_unix)
) STRICT;

CREATE INDEX api_tokens_user_active_idx
    ON api_tokens (user_id, revoked_at_unix, expires_at_unix);

CREATE TABLE execution_receipts (
    identity_id TEXT NOT NULL,
    identity_transport TEXT NOT NULL CHECK (length(trim(identity_transport)) > 0),
    idempotency_key_sha256 TEXT NOT NULL CHECK (
        length(idempotency_key_sha256) = 64
        AND idempotency_key_sha256 NOT GLOB '*[^0-9a-f]*'
    ),
    payload_sha256 TEXT NOT NULL CHECK (
        length(payload_sha256) = 64
        AND payload_sha256 NOT GLOB '*[^0-9a-f]*'
    ),
    command_class TEXT NOT NULL CHECK (command_class IN ('read', 'turn', 'mutation')),
    status TEXT NOT NULL CHECK (status IN ('running', 'completed', 'failed')),
    started_at_unix INTEGER NOT NULL,
    terminal_at_unix INTEGER,
    PRIMARY KEY (identity_id, idempotency_key_sha256),
    FOREIGN KEY (identity_id, identity_transport)
        REFERENCES user_identities (id, transport) ON DELETE CASCADE,
    CHECK (terminal_at_unix IS NULL OR terminal_at_unix >= started_at_unix),
    CHECK (
        (status = 'running' AND terminal_at_unix IS NULL)
        OR (status IN ('completed', 'failed') AND terminal_at_unix IS NOT NULL)
    )
) STRICT;

CREATE TABLE user_settings (
    user_id INTEGER PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    timezone TEXT NOT NULL,
    selected_model_profile_id INTEGER
        REFERENCES model_profiles (id) ON DELETE RESTRICT,
    memory_inference_enabled INTEGER NOT NULL DEFAULT 0
        CHECK (memory_inference_enabled IN (0, 1)),
    memory_inference_changed_at_unix INTEGER NOT NULL DEFAULT 0,
    companion_profile TEXT NOT NULL DEFAULT 'balanced'
        CHECK (companion_profile IN ('balanced', 'warm', 'direct')),
    low_energy_until_unix INTEGER,
    -- The model the owner lets see their photos, and the one that transcribes their voice notes.
    vision_model_profile_id INTEGER
        REFERENCES model_profiles (id) ON DELETE RESTRICT,
    transcription_provider_id INTEGER
        REFERENCES model_providers (id) ON DELETE RESTRICT,
    transcription_model_id TEXT
        CHECK (transcription_model_id IS NULL
            OR length(transcription_model_id) BETWEEN 1 AND 128),
    created_at_unix INTEGER NOT NULL,
    updated_at_unix INTEGER NOT NULL,
    CHECK (low_energy_until_unix IS NULL OR low_energy_until_unix > created_at_unix),
    CHECK ((transcription_provider_id IS NULL) = (transcription_model_id IS NULL))
) STRICT;

CREATE INDEX user_settings_selected_model_idx
    ON user_settings (selected_model_profile_id);

CREATE TABLE invite_codes (
    id TEXT PRIMARY KEY NOT NULL,
    token_hash BLOB NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    created_by_user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE RESTRICT,
    expires_at_unix INTEGER NOT NULL,
    redeemed_by_user_id INTEGER REFERENCES users (id) ON DELETE RESTRICT,
    redeemed_at_unix INTEGER,
    created_at_unix INTEGER NOT NULL,
    CHECK (expires_at_unix > created_at_unix)
) STRICT;
