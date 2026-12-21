-- 000004_dlq_events.up.sql
-- Dead-letter queue for anchor payouts that failed with network or 5xx errors.
CREATE TABLE IF NOT EXISTS dlq_events (
    id            BIGSERIAL PRIMARY KEY,
    event_id      TEXT NOT NULL,
    event_type    TEXT NOT NULL,
    payload       TEXT NOT NULL,
    error_trace   TEXT NOT NULL,
    attempt_count INTEGER NOT NULL DEFAULT 1,
    status        TEXT NOT NULL DEFAULT 'pending',
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_dlq_events_event_id_pending
    ON dlq_events (event_id) WHERE status = 'pending';
CREATE INDEX IF NOT EXISTS idx_dlq_events_status_created
    ON dlq_events (status, created_at);
