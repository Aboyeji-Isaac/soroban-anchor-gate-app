-- 000004_dlq_events.down.sql
DROP INDEX IF EXISTS idx_dlq_events_status_created;
DROP INDEX IF EXISTS idx_dlq_events_event_id_pending;
DROP TABLE IF EXISTS dlq_events;
