CREATE TABLE web_daily_usage (
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    utc_day_start_unix INTEGER NOT NULL CHECK (utc_day_start_unix % 86400 = 0),
    operation TEXT NOT NULL CHECK (operation IN ('search', 'fetch')),
    request_count INTEGER NOT NULL CHECK (request_count >= 1),
    updated_at_unix INTEGER NOT NULL,
    PRIMARY KEY (user_id, utc_day_start_unix, operation)
) STRICT;

CREATE TABLE web_fetch_authorizations (
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    url_sha256 BLOB NOT NULL CHECK (length(url_sha256) = 32),
    authorized_at_unix INTEGER NOT NULL,
    expires_at_unix INTEGER NOT NULL CHECK (expires_at_unix > authorized_at_unix),
    PRIMARY KEY (user_id, url_sha256)
) STRICT;

CREATE INDEX web_fetch_authorizations_expiry_idx
    ON web_fetch_authorizations (expires_at_unix);
