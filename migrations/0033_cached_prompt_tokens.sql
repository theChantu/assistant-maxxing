-- Prompt tokens the provider served from its prompt cache, when it reports them.
ALTER TABLE model_invocation_rounds ADD COLUMN cached_prompt_tokens INTEGER
    CHECK (cached_prompt_tokens IS NULL OR cached_prompt_tokens >= 0);
