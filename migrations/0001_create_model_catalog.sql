CREATE TABLE model_providers (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE CHECK (length(trim(name)) > 0),
    kind TEXT NOT NULL CHECK (kind IN ('openrouter', 'openai_compatible')),
    base_url TEXT NOT NULL CHECK (length(trim(base_url)) > 0),
    api_key_env TEXT,
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at_unix INTEGER NOT NULL,
    updated_at_unix INTEGER NOT NULL
) STRICT;

CREATE TABLE model_profiles (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    alias TEXT NOT NULL UNIQUE CHECK (length(trim(alias)) > 0),
    provider_id INTEGER NOT NULL REFERENCES model_providers (id) ON DELETE RESTRICT,
    model_id TEXT NOT NULL CHECK (length(trim(model_id)) > 0),
    supports_tools INTEGER NOT NULL DEFAULT 0 CHECK (supports_tools IN (0, 1)),
    supports_vision INTEGER NOT NULL DEFAULT 0 CHECK (supports_vision IN (0, 1)),
    supports_structured_output INTEGER NOT NULL DEFAULT 0
        CHECK (supports_structured_output IN (0, 1)),
    supports_streaming INTEGER NOT NULL DEFAULT 0 CHECK (supports_streaming IN (0, 1)),
    supports_parallel_tools INTEGER NOT NULL DEFAULT 0
        CHECK (supports_parallel_tools IN (0, 1)),
    supports_tool_choice INTEGER NOT NULL DEFAULT 0 CHECK (supports_tool_choice IN (0, 1)),
    context_window INTEGER NOT NULL CHECK (context_window > 0),
    max_output_tokens INTEGER NOT NULL CHECK (
        max_output_tokens > 0 AND max_output_tokens < context_window
    ),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at_unix INTEGER NOT NULL,
    updated_at_unix INTEGER NOT NULL,
    UNIQUE (provider_id, model_id)
) STRICT;

CREATE TABLE model_catalog_settings (
    id INTEGER PRIMARY KEY NOT NULL CHECK (id = 1),
    default_model_profile_id INTEGER NOT NULL
        REFERENCES model_profiles (id) ON DELETE RESTRICT,
    updated_at_unix INTEGER NOT NULL
) STRICT;

CREATE INDEX model_profiles_provider_idx
    ON model_profiles (provider_id, enabled);
