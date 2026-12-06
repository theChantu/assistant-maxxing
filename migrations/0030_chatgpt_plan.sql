ALTER TABLE model_providers RENAME COLUMN kind TO previous_kind;
ALTER TABLE model_providers ADD COLUMN kind TEXT NOT NULL DEFAULT 'openai_compatible'
    CHECK (kind IN ('openrouter','openai_compatible','chatgpt'));
UPDATE model_providers SET kind = previous_kind;
ALTER TABLE model_providers DROP COLUMN previous_kind;

CREATE TABLE chatgpt_model_cache (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    fetched_at INTEGER NOT NULL,
    models TEXT NOT NULL CHECK (json_valid(models))
) STRICT;
