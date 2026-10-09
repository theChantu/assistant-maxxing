CREATE TABLE game_advice_invocations (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    status TEXT NOT NULL CHECK (status IN ('succeeded', 'failed')),
    selected_model_alias TEXT,
    actual_provider_model_id TEXT,
    failure_kind TEXT,
    prompt_tokens INTEGER CHECK (prompt_tokens IS NULL OR prompt_tokens >= 0),
    completion_tokens INTEGER CHECK (completion_tokens IS NULL OR completion_tokens >= 0),
    total_tokens INTEGER CHECK (total_tokens IS NULL OR total_tokens >= 0),
    provider_cost REAL CHECK (provider_cost IS NULL OR provider_cost >= 0),
    latency_ms INTEGER NOT NULL CHECK (latency_ms >= 0),
    started_at_unix INTEGER NOT NULL,
    completed_at_unix INTEGER NOT NULL,
    CHECK (completed_at_unix >= started_at_unix),
    CHECK (
        (status = 'succeeded' AND selected_model_alias IS NOT NULL AND failure_kind IS NULL)
        OR (status = 'failed' AND failure_kind IS NOT NULL)
    )
) STRICT;

CREATE INDEX game_advice_invocations_user_time_idx
    ON game_advice_invocations (user_id, started_at_unix DESC);

CREATE INDEX game_advice_invocations_system_time_idx
    ON game_advice_invocations (started_at_unix DESC);
