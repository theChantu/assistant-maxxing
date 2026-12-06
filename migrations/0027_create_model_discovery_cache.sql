CREATE TABLE model_discovery_cache (
    provider_name TEXT PRIMARY KEY REFERENCES model_providers(name) ON DELETE CASCADE,
    fetched_at INTEGER NOT NULL,
    models TEXT NOT NULL CHECK (json_valid(models))
) STRICT;
