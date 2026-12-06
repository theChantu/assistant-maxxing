-- The bootstrap provider used to be called "default" even for the public OpenRouter endpoint.
-- Profiles reference its stable integer ID. Only the discovery cache references its name.
PRAGMA defer_foreign_keys = ON;

UPDATE model_providers
SET name = 'openrouter'
WHERE name = 'default'
  AND rtrim(base_url, '/') = 'https://openrouter.ai/api/v1'
  AND NOT EXISTS (SELECT 1 FROM model_providers WHERE name = 'openrouter');

UPDATE model_discovery_cache
SET provider_name = 'openrouter'
WHERE provider_name = 'default'
  AND NOT EXISTS (SELECT 1 FROM model_providers WHERE name = 'default');
