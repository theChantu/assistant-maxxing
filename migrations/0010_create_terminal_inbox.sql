CREATE TABLE terminal_inbox (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL,
    delivery_transport TEXT NOT NULL DEFAULT 'terminal' CHECK (delivery_transport = 'terminal'),
    delivery_address TEXT NOT NULL CHECK (
        length(trim(delivery_address)) > 0
        AND length(CAST(delivery_address AS BLOB)) <= 512
    ),
    content TEXT NOT NULL CHECK (
        length(trim(content, char(9) || char(10) || char(11) || char(12) || char(13) || ' ')) > 0
        AND length(CAST(content AS BLOB)) <= 16384
    ),
    status TEXT NOT NULL DEFAULT 'unread' CHECK (status IN ('unread', 'read')),
    created_at_unix INTEGER NOT NULL,
    read_at_unix INTEGER,
    UNIQUE (id, user_id),
    FOREIGN KEY (id, user_id) REFERENCES delivery_outbox (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (user_id, delivery_transport, delivery_address)
        REFERENCES user_identities (user_id, transport, external_id) ON DELETE RESTRICT,
    CHECK (
        (status = 'unread' AND read_at_unix IS NULL)
        OR (status = 'read' AND read_at_unix IS NOT NULL AND read_at_unix >= created_at_unix)
    )
) STRICT;

CREATE INDEX terminal_inbox_user_status_idx
    ON terminal_inbox (user_id, status, created_at_unix DESC, id DESC);
