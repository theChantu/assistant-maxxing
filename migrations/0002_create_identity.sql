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
    UNIQUE (id, user_id, transport)
) STRICT;

CREATE TABLE user_settings (
    user_id INTEGER PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    timezone TEXT NOT NULL,
    selected_model_profile_id INTEGER
        REFERENCES model_profiles (id) ON DELETE RESTRICT,
    created_at_unix INTEGER NOT NULL,
    updated_at_unix INTEGER NOT NULL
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
