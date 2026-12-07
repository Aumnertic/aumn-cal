-- A transfer keeps both bindings until the destination is durable and the source is retired.
ALTER TABLE sync_bindings RENAME TO sync_bindings_v1;
CREATE TABLE sync_bindings (
  local_kind          TEXT NOT NULL CHECK (local_kind IN ('event', 'todo')),
  local_id            TEXT NOT NULL,
  provider            TEXT NOT NULL CHECK (provider IN ('google_cal', 'google_tasks')),
  remote_container    TEXT NOT NULL,
  remote_id           TEXT NOT NULL,
  remote_parent_id    TEXT,
  last_etag           TEXT,
  last_local_version  INTEGER NOT NULL,
  updated_at_ms       INTEGER NOT NULL,
  last_push_id        INTEGER,
  task_marker         TEXT,
  PRIMARY KEY (local_kind, local_id, provider, remote_container),
  UNIQUE (provider, remote_container, remote_id)
);
INSERT INTO sync_bindings (
  local_kind, local_id, provider, remote_container, remote_id, remote_parent_id,
  last_etag, last_local_version, updated_at_ms
)
SELECT local_kind, local_id, provider, remote_container, remote_id, remote_parent_id,
       last_etag, last_local_version, updated_at_ms
FROM sync_bindings_v1;
DROP TABLE sync_bindings_v1;
CREATE INDEX idx_sync_binding_parent ON sync_bindings(provider, remote_container, remote_parent_id);

ALTER TABLE sync_creates ADD COLUMN sent_version INTEGER;

-- Series visibility and exclusions must survive removal of the Google binding.
ALTER TABLE sync_occurrence_overrides ADD COLUMN series_event_id TEXT REFERENCES calendar_events(id);
UPDATE sync_occurrence_overrides AS overrides
SET series_event_id = coalesce(
  (
    SELECT b.local_id FROM sync_bindings b
    WHERE b.provider = 'google_cal' AND b.local_kind = 'event'
      AND b.remote_container = overrides.remote_container AND b.remote_id = overrides.series_id
  ),
  (
    SELECT e.id FROM calendar_events e
    WHERE e.source = 'google_cal'
      AND e.external_id = length(CAST(overrides.remote_container AS BLOB))
                          || ':' || overrides.remote_container || overrides.series_id
  ),
  (
    SELECT e.id FROM calendar_events e
    WHERE length(overrides.series_id) = 65 AND substr(overrides.series_id, 1, 1) = 'a'
      AND replace(e.id, '-', '') = substr(overrides.series_id, 2, 32)
  )
);
CREATE INDEX idx_sync_override_local_series ON sync_occurrence_overrides(series_event_id, original_at_ms);
CREATE INDEX idx_sync_override_local_event ON sync_occurrence_overrides(local_event_id);

-- Existing clients should receive the new occurrence relationships at their next cursor.
UPDATE change_clock SET at_ms=at_ms+1
WHERE EXISTS (SELECT 1 FROM sync_occurrence_overrides WHERE series_event_id IS NOT NULL);
UPDATE calendar_events SET updated_at_ms=(SELECT at_ms FROM change_clock)
WHERE id IN (SELECT series_event_id FROM sync_occurrence_overrides);

INSERT OR IGNORE INTO sync_outbox(local_kind, local_id, op, next_retry_at_ms, created_at_ms)
SELECT DISTINCT 'event', child.local_id, 'delete', 0, (SELECT at_ms FROM change_clock)
FROM sync_occurrence_overrides occurrence
JOIN calendar_events series ON series.id=occurrence.series_event_id
JOIN sync_bindings child ON child.local_kind='event' AND child.local_id=occurrence.local_event_id
WHERE series.status <> 'confirmed';

CREATE VIEW visible_calendar_events AS
SELECT event.* FROM calendar_events event
WHERE NOT EXISTS (
  SELECT 1 FROM sync_occurrence_overrides occurrence
  JOIN calendar_events series ON series.id = occurrence.series_event_id
  WHERE occurrence.local_event_id = event.id AND series.status <> 'confirmed'
);

CREATE TABLE calendar_mutation_receipts (
  actor          TEXT NOT NULL,
  request_key    TEXT NOT NULL,
  fingerprint    TEXT NOT NULL,
  response_json  TEXT NOT NULL,
  PRIMARY KEY (actor, request_key)
);
