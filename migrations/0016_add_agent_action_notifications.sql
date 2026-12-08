CREATE TABLE migration_0016_delivery_outbox AS SELECT * FROM delivery_outbox;
CREATE TABLE migration_0016_delivery_attempts AS SELECT * FROM delivery_attempts;
CREATE TABLE migration_0016_terminal_inbox AS SELECT * FROM terminal_inbox;

DROP TRIGGER delivery_attempts_preserve_history;
DROP TABLE terminal_inbox;
DROP TABLE delivery_attempts;
DROP TABLE delivery_outbox;

CREATE TABLE delivery_outbox (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    delivery_transport TEXT NOT NULL CHECK (
        length(delivery_transport) BETWEEN 1 AND 64
        AND delivery_transport NOT GLOB '*[^a-z0-9_]*'
    ),
    delivery_address TEXT NOT NULL CHECK (
        length(trim(delivery_address)) > 0
        AND length(CAST(delivery_address AS BLOB)) <= 512
    ),
    payload_kind TEXT NOT NULL CHECK (payload_kind = 'text'),
    text_content TEXT NOT NULL CHECK (
        length(trim(text_content, char(9) || char(10) || char(11) || char(12) || char(13) || ' ')) > 0
        AND length(CAST(text_content AS BLOB)) <= 4096
    ),
    source_kind TEXT NOT NULL CHECK (
        source_kind IN ('reminder', 'automation_occurrence', 'proactive_run', 'agent_action')
    ),
    reminder_id TEXT CHECK (reminder_id IS NULL OR length(reminder_id) = 36),
    automation_occurrence_id TEXT CHECK (
        automation_occurrence_id IS NULL OR length(automation_occurrence_id) = 36
    ),
    proactive_run_id TEXT CHECK (proactive_run_id IS NULL OR length(proactive_run_id) = 36),
    agent_action_proposal_id TEXT CHECK (
        agent_action_proposal_id IS NULL OR length(agent_action_proposal_id) = 36
    ),
    purpose TEXT NOT NULL CHECK (purpose = 'notification'),
    status TEXT NOT NULL CHECK (status IN ('pending', 'sending', 'sent', 'dead', 'cancelled')),
    available_at_unix INTEGER NOT NULL,
    claim_token TEXT CHECK (claim_token IS NULL OR length(claim_token) = 36),
    claimed_at_unix INTEGER,
    created_at_unix INTEGER NOT NULL,
    sent_at_unix INTEGER,
    terminal_at_unix INTEGER,
    failure_kind TEXT CHECK (failure_kind IS NULL OR length(trim(failure_kind)) > 0),
    UNIQUE (id, user_id),
    FOREIGN KEY (reminder_id, user_id) REFERENCES reminders (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (automation_occurrence_id, user_id)
        REFERENCES automation_occurrences (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (proactive_run_id, user_id)
        REFERENCES proactive_runs (id, user_id) ON DELETE CASCADE,
    FOREIGN KEY (agent_action_proposal_id, user_id)
        REFERENCES agent_action_proposals (id, user_id) ON DELETE CASCADE,
    CHECK (
        (source_kind = 'reminder' AND reminder_id IS NOT NULL
            AND automation_occurrence_id IS NULL AND proactive_run_id IS NULL
            AND agent_action_proposal_id IS NULL)
        OR (source_kind = 'automation_occurrence' AND reminder_id IS NULL
            AND automation_occurrence_id IS NOT NULL AND proactive_run_id IS NULL
            AND agent_action_proposal_id IS NULL)
        OR (source_kind = 'proactive_run' AND reminder_id IS NULL
            AND automation_occurrence_id IS NULL AND proactive_run_id IS NOT NULL
            AND agent_action_proposal_id IS NULL)
        OR (source_kind = 'agent_action' AND reminder_id IS NULL
            AND automation_occurrence_id IS NULL AND proactive_run_id IS NULL
            AND agent_action_proposal_id IS NOT NULL)
    ),
    CHECK (available_at_unix >= created_at_unix),
    CHECK (claimed_at_unix IS NULL OR claimed_at_unix >= created_at_unix),
    CHECK (sent_at_unix IS NULL OR sent_at_unix >= created_at_unix),
    CHECK (terminal_at_unix IS NULL OR terminal_at_unix >= created_at_unix),
    CHECK (
        (status = 'pending' AND claim_token IS NULL AND claimed_at_unix IS NULL
            AND sent_at_unix IS NULL AND terminal_at_unix IS NULL AND failure_kind IS NULL)
        OR (status = 'sending' AND claim_token IS NOT NULL AND claimed_at_unix IS NOT NULL
            AND sent_at_unix IS NULL AND terminal_at_unix IS NULL AND failure_kind IS NULL)
        OR (status = 'sent' AND claim_token IS NULL AND claimed_at_unix IS NULL
            AND sent_at_unix IS NOT NULL AND terminal_at_unix = sent_at_unix
            AND failure_kind IS NULL)
        OR (status = 'dead' AND claim_token IS NULL AND claimed_at_unix IS NULL
            AND sent_at_unix IS NULL AND terminal_at_unix IS NOT NULL
            AND failure_kind IS NOT NULL)
        OR (status = 'cancelled' AND claim_token IS NULL AND claimed_at_unix IS NULL
            AND sent_at_unix IS NULL AND terminal_at_unix IS NOT NULL
            AND failure_kind IS NULL)
    )
) STRICT;

CREATE INDEX delivery_outbox_ready_idx
    ON delivery_outbox (status, available_at_unix, created_at_unix, id);
CREATE UNIQUE INDEX delivery_outbox_reminder_source_idx
    ON delivery_outbox (user_id, reminder_id, purpose) WHERE reminder_id IS NOT NULL;
CREATE UNIQUE INDEX delivery_outbox_automation_source_idx
    ON delivery_outbox (user_id, automation_occurrence_id, purpose)
    WHERE automation_occurrence_id IS NOT NULL;
CREATE UNIQUE INDEX delivery_outbox_proactive_source_idx
    ON delivery_outbox (user_id, proactive_run_id, purpose) WHERE proactive_run_id IS NOT NULL;
CREATE UNIQUE INDEX delivery_outbox_agent_action_source_idx
    ON delivery_outbox (user_id, agent_action_proposal_id, purpose)
    WHERE agent_action_proposal_id IS NOT NULL;

INSERT INTO delivery_outbox (
    id, user_id, delivery_transport, delivery_address, payload_kind, text_content,
    source_kind, reminder_id, automation_occurrence_id, proactive_run_id,
    agent_action_proposal_id, purpose, status, available_at_unix, claim_token,
    claimed_at_unix, created_at_unix, sent_at_unix, terminal_at_unix, failure_kind
)
SELECT id, user_id, delivery_transport, delivery_address, payload_kind, text_content,
    source_kind, reminder_id, automation_occurrence_id, proactive_run_id,
    NULL, purpose, status, available_at_unix, claim_token,
    claimed_at_unix, created_at_unix, sent_at_unix, terminal_at_unix, failure_kind
FROM migration_0016_delivery_outbox;

CREATE TRIGGER delivery_outbox_source_immutable
BEFORE UPDATE OF user_id, source_kind, reminder_id, automation_occurrence_id, proactive_run_id,
    agent_action_proposal_id, purpose, created_at_unix ON delivery_outbox
WHEN NEW.user_id != OLD.user_id OR NEW.source_kind != OLD.source_kind
    OR NEW.reminder_id IS NOT OLD.reminder_id
    OR NEW.automation_occurrence_id IS NOT OLD.automation_occurrence_id
    OR NEW.proactive_run_id IS NOT OLD.proactive_run_id
    OR NEW.agent_action_proposal_id IS NOT OLD.agent_action_proposal_id
    OR NEW.purpose != OLD.purpose OR NEW.created_at_unix != OLD.created_at_unix
BEGIN
    SELECT RAISE(ABORT, 'delivery outbox source is immutable');
END;

CREATE TRIGGER delivery_outbox_validate_reminder_insert
BEFORE INSERT ON delivery_outbox
WHEN NEW.source_kind = 'reminder' AND NOT EXISTS (
    SELECT 1 FROM reminders WHERE id = NEW.reminder_id AND user_id = NEW.user_id AND status = 'queued'
)
BEGIN SELECT RAISE(ABORT, 'outbox reminder source is invalid'); END;

CREATE TRIGGER delivery_outbox_validate_reminder_update
BEFORE UPDATE OF user_id, source_kind, reminder_id, automation_occurrence_id, proactive_run_id,
    agent_action_proposal_id, purpose, status ON delivery_outbox
WHEN NEW.source_kind = 'reminder' AND NEW.status = 'pending' AND NOT EXISTS (
    SELECT 1 FROM reminders WHERE id = NEW.reminder_id AND user_id = NEW.user_id AND status = 'queued'
)
BEGIN SELECT RAISE(ABORT, 'outbox reminder source is invalid'); END;

CREATE TRIGGER delivery_outbox_validate_automation_insert
BEFORE INSERT ON delivery_outbox
WHEN NEW.source_kind = 'automation_occurrence' AND NOT EXISTS (
    SELECT 1 FROM automation_occurrences
    WHERE id = NEW.automation_occurrence_id AND user_id = NEW.user_id AND status = 'queued'
)
BEGIN SELECT RAISE(ABORT, 'outbox automation occurrence source is invalid'); END;

CREATE TRIGGER delivery_outbox_validate_automation_update
BEFORE UPDATE OF user_id, source_kind, reminder_id, automation_occurrence_id, proactive_run_id,
    agent_action_proposal_id, purpose, status ON delivery_outbox
WHEN NEW.source_kind = 'automation_occurrence' AND NEW.status = 'pending' AND NOT EXISTS (
    SELECT 1 FROM automation_occurrences
    WHERE id = NEW.automation_occurrence_id AND user_id = NEW.user_id AND status = 'queued'
)
BEGIN SELECT RAISE(ABORT, 'outbox automation occurrence source is invalid'); END;

CREATE TRIGGER delivery_outbox_validate_proactive_insert
BEFORE INSERT ON delivery_outbox
WHEN NEW.source_kind = 'proactive_run' AND NOT EXISTS (
    SELECT 1 FROM proactive_runs
    JOIN user_identities ON user_identities.user_id = proactive_runs.user_id
        AND user_identities.transport = NEW.delivery_transport
        AND user_identities.external_id = NEW.delivery_address
    WHERE proactive_runs.id = NEW.proactive_run_id
        AND proactive_runs.user_id = NEW.user_id AND proactive_runs.status = 'queued'
)
BEGIN SELECT RAISE(ABORT, 'outbox proactive run source is invalid'); END;

CREATE TRIGGER delivery_outbox_validate_proactive_update
BEFORE UPDATE OF user_id, source_kind, reminder_id, automation_occurrence_id, proactive_run_id,
    agent_action_proposal_id, purpose, status ON delivery_outbox
WHEN NEW.source_kind = 'proactive_run' AND NEW.status = 'pending' AND NOT EXISTS (
    SELECT 1 FROM proactive_runs
    JOIN user_identities ON user_identities.user_id = proactive_runs.user_id
        AND user_identities.transport = NEW.delivery_transport
        AND user_identities.external_id = NEW.delivery_address
    WHERE proactive_runs.id = NEW.proactive_run_id
        AND proactive_runs.user_id = NEW.user_id AND proactive_runs.status = 'queued'
)
BEGIN SELECT RAISE(ABORT, 'outbox proactive run source is invalid'); END;

CREATE TRIGGER delivery_outbox_validate_agent_action_insert
BEFORE INSERT ON delivery_outbox
WHEN NEW.source_kind = 'agent_action' AND NOT EXISTS (
    SELECT 1 FROM agent_action_proposals
    WHERE id = NEW.agent_action_proposal_id AND user_id = NEW.user_id
        AND delivery_transport = NEW.delivery_transport
        AND delivery_address = NEW.delivery_address
        AND status IN ('succeeded', 'failed', 'rejected', 'expired', 'cancelled', 'outcome_unknown')
)
BEGIN SELECT RAISE(ABORT, 'outbox agent action source is invalid'); END;

CREATE TRIGGER delivery_outbox_validate_agent_action_update
BEFORE UPDATE OF user_id, source_kind, reminder_id, automation_occurrence_id, proactive_run_id,
    agent_action_proposal_id, purpose, status ON delivery_outbox
WHEN NEW.source_kind = 'agent_action' AND NEW.status = 'pending' AND NOT EXISTS (
    SELECT 1 FROM agent_action_proposals
    WHERE id = NEW.agent_action_proposal_id AND user_id = NEW.user_id
        AND delivery_transport = NEW.delivery_transport
        AND delivery_address = NEW.delivery_address
        AND status IN ('succeeded', 'failed', 'rejected', 'expired', 'cancelled', 'outcome_unknown')
)
BEGIN SELECT RAISE(ABORT, 'outbox agent action source is invalid'); END;

CREATE TABLE delivery_attempts (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    outbox_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    attempt_number INTEGER NOT NULL CHECK (attempt_number BETWEEN 1 AND 5),
    claim_token TEXT NOT NULL CHECK (length(claim_token) = 36),
    status TEXT NOT NULL CHECK (
        status IN ('running', 'succeeded', 'retryable_failed', 'terminal_failed', 'interrupted')
    ),
    started_at_unix INTEGER NOT NULL,
    finished_at_unix INTEGER,
    failure_kind TEXT CHECK (failure_kind IS NULL OR length(trim(failure_kind)) > 0),
    UNIQUE (outbox_id, attempt_number),
    UNIQUE (outbox_id, claim_token),
    FOREIGN KEY (outbox_id, user_id) REFERENCES delivery_outbox (id, user_id) ON DELETE CASCADE,
    CHECK (finished_at_unix IS NULL OR finished_at_unix >= started_at_unix),
    CHECK (
        (status = 'running' AND finished_at_unix IS NULL AND failure_kind IS NULL)
        OR (status = 'succeeded' AND finished_at_unix IS NOT NULL AND failure_kind IS NULL)
        OR (status IN ('retryable_failed', 'terminal_failed', 'interrupted')
            AND finished_at_unix IS NOT NULL AND failure_kind IS NOT NULL)
    )
) STRICT;

CREATE INDEX delivery_attempts_outbox_idx
    ON delivery_attempts (user_id, outbox_id, attempt_number);

INSERT INTO delivery_attempts (
    id, outbox_id, user_id, attempt_number, claim_token, status,
    started_at_unix, finished_at_unix, failure_kind
)
SELECT id, outbox_id, user_id, attempt_number, claim_token, status,
    started_at_unix, finished_at_unix, failure_kind
FROM migration_0016_delivery_attempts;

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

INSERT INTO terminal_inbox (
    id, user_id, delivery_transport, delivery_address, content, status,
    created_at_unix, read_at_unix
)
SELECT id, user_id, delivery_transport, delivery_address, content, status,
    created_at_unix, read_at_unix
FROM migration_0016_terminal_inbox;

CREATE TRIGGER delivery_attempts_terminal_immutable
BEFORE UPDATE ON delivery_attempts WHEN OLD.status != 'running'
BEGIN SELECT RAISE(ABORT, 'terminal delivery attempt is immutable'); END;

CREATE TRIGGER delivery_attempts_validate_insert
BEFORE INSERT ON delivery_attempts
WHEN NEW.status != 'running' OR NOT EXISTS (
    SELECT 1 FROM delivery_outbox WHERE id = NEW.outbox_id AND user_id = NEW.user_id
        AND status = 'sending' AND claim_token = NEW.claim_token
)
BEGIN SELECT RAISE(ABORT, 'delivery attempt claim is invalid'); END;

CREATE TRIGGER delivery_attempts_validate_finish
BEFORE UPDATE OF status, finished_at_unix, failure_kind ON delivery_attempts
WHEN NEW.status != 'running' AND NOT EXISTS (
    SELECT 1 FROM delivery_outbox
    WHERE id = NEW.outbox_id AND user_id = NEW.user_id AND (
        (NEW.status = 'succeeded' AND status = 'sent')
        OR (NEW.status = 'retryable_failed' AND status = 'pending')
        OR (NEW.status = 'terminal_failed' AND status = 'dead')
        OR (NEW.status = 'interrupted' AND status IN ('pending', 'cancelled'))
    )
)
BEGIN SELECT RAISE(ABORT, 'delivery attempt result does not match outbox'); END;

CREATE TRIGGER delivery_attempts_identity_immutable
BEFORE UPDATE OF id, outbox_id, user_id, attempt_number, claim_token, started_at_unix
ON delivery_attempts
BEGIN SELECT RAISE(ABORT, 'delivery attempt identity is immutable'); END;

CREATE TRIGGER delivery_attempts_preserve_history
BEFORE DELETE ON delivery_attempts
WHEN EXISTS (SELECT 1 FROM delivery_outbox WHERE id = OLD.outbox_id AND user_id = OLD.user_id)
BEGIN SELECT RAISE(ABORT, 'delivery attempts cannot be deleted'); END;

CREATE TRIGGER agent_action_proposals_queue_terminal_notification
AFTER UPDATE OF status ON agent_action_proposals
WHEN NEW.status != OLD.status
    AND NEW.status IN ('succeeded', 'failed', 'rejected', 'expired', 'cancelled', 'outcome_unknown')
    AND EXISTS (SELECT 1 FROM users WHERE id = NEW.user_id AND status = 'active')
BEGIN
    INSERT INTO delivery_outbox (
        id, user_id, delivery_transport, delivery_address, payload_kind, text_content,
        source_kind, reminder_id, automation_occurrence_id, proactive_run_id,
        agent_action_proposal_id, purpose, status, available_at_unix, claim_token,
        claimed_at_unix, created_at_unix, sent_at_unix, terminal_at_unix, failure_kind
    ) VALUES (
        lower(hex(randomblob(4))) || '-' || lower(hex(randomblob(2))) || '-' ||
            lower(hex(randomblob(2))) || '-' || lower(hex(randomblob(2))) || '-' ||
            lower(hex(randomblob(6))),
        NEW.user_id, NEW.delivery_transport, NEW.delivery_address, 'text',
        CASE NEW.status
            WHEN 'succeeded' THEN 'Routine action succeeded.'
            WHEN 'failed' THEN 'Routine action failed.'
            WHEN 'rejected' THEN 'Routine action rejected.'
            WHEN 'expired' THEN 'Routine action expired.'
            WHEN 'cancelled' THEN 'Routine action cancelled.'
            ELSE 'Routine action outcome is unknown; it will not be retried automatically.'
        END || char(10) || 'ID: ' || NEW.id || char(10) ||
            'Inspect: /routine action show ' || NEW.id,
        'agent_action', NULL, NULL, NULL, NEW.id, 'notification', 'pending',
        NEW.state_changed_at_unix, NULL, NULL, NEW.state_changed_at_unix, NULL, NULL, NULL
    );
END;

DROP TABLE migration_0016_terminal_inbox;
DROP TABLE migration_0016_delivery_attempts;
DROP TABLE migration_0016_delivery_outbox;
