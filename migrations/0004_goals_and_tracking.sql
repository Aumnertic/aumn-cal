-- 1. Long-horizon Goals (Muse-style goals with milestones & cross-entity progress rollups)
CREATE TABLE goals (
  id               TEXT PRIMARY KEY,
  source           TEXT NOT NULL DEFAULT 'manual',
  external_id      TEXT,
  source_ref       TEXT,
  title            TEXT NOT NULL,
  summary          TEXT NOT NULL DEFAULT '',
  category         TEXT NOT NULL DEFAULT 'general'
                     CHECK (category IN ('class', 'deadline', 'meeting', 'contest', 'personal', 'infra', 'general')),
  horizon          TEXT NOT NULL DEFAULT 'quarter'
                     CHECK (horizon IN ('short', 'quarter', 'semester', 'year', 'long_term')),
  target_date      TEXT,
  milestones_json  TEXT NOT NULL DEFAULT '[]',
  progress_pct     INTEGER CHECK (progress_pct IS NULL OR (progress_pct BETWEEN 0 AND 100)),
  status           TEXT NOT NULL DEFAULT 'active'
                     CHECK (status IN ('active', 'paused', 'completed', 'archived')),
  status_reason    TEXT,
  priority         INTEGER NOT NULL DEFAULT 2 CHECK (priority BETWEEN 0 AND 3),
  completed_at_ms  INTEGER,
  version          INTEGER NOT NULL DEFAULT 1,
  created_at_ms    INTEGER NOT NULL,
  updated_at_ms    INTEGER NOT NULL
);

CREATE UNIQUE INDEX idx_goals_idempotent
  ON goals(source, external_id)
  WHERE external_id IS NOT NULL;

CREATE INDEX idx_goals_status
  ON goals(status, priority DESC, updated_at_ms DESC);

CREATE INDEX idx_goals_updated
  ON goals(updated_at_ms);

-- 2. Cross-session Tracked Items ledger (aligned with aumn-agent tracked_items)
CREATE TABLE tracked_items (
  id                      TEXT PRIMARY KEY,
  source                  TEXT NOT NULL DEFAULT 'manual',
  external_id             TEXT,
  source_ref              TEXT,
  title                   TEXT NOT NULL,
  background              TEXT NOT NULL DEFAULT '',
  current_state           TEXT NOT NULL DEFAULT '',
  status                  TEXT NOT NULL DEFAULT 'active'
                            CHECK (status IN ('active', 'paused', 'completed', 'cancelled')),
  status_reason           TEXT,
  goal_id                 TEXT REFERENCES goals(id) ON DELETE SET NULL,
  event_id                TEXT REFERENCES calendar_events(id) ON DELETE SET NULL,
  todo_id                 TEXT REFERENCES todos(id) ON DELETE SET NULL,
  refs_json               TEXT NOT NULL DEFAULT '[]',
  priority                INTEGER NOT NULL DEFAULT 2 CHECK (priority BETWEEN 0 AND 3),
  completed_at_ms         INTEGER,
  external_updated_at_ms  INTEGER,
  version                 INTEGER NOT NULL DEFAULT 1,
  created_at_ms           INTEGER NOT NULL,
  updated_at_ms           INTEGER NOT NULL
);

CREATE UNIQUE INDEX idx_tracked_items_idempotent
  ON tracked_items(source, external_id)
  WHERE external_id IS NOT NULL;

CREATE INDEX idx_tracked_items_status
  ON tracked_items(status, updated_at_ms DESC);

CREATE INDEX idx_tracked_items_goal
  ON tracked_items(goal_id)
  WHERE goal_id IS NOT NULL;

CREATE INDEX idx_tracked_items_updated
  ON tracked_items(updated_at_ms);

-- 3. Append-only chronological timeline for Tracked Items (supports historical out-of-order backfill)
CREATE TABLE tracked_item_updates (
  id               TEXT PRIMARY KEY,
  item_id          TEXT NOT NULL REFERENCES tracked_items(id) ON DELETE CASCADE,
  seq              INTEGER NOT NULL,
  title            TEXT NOT NULL,
  current_state    TEXT NOT NULL,
  description      TEXT NOT NULL DEFAULT '',
  effective_at_ms  INTEGER NOT NULL,
  created_at_ms    INTEGER NOT NULL,
  updated_at_ms    INTEGER NOT NULL,
  source_kind      TEXT,
  source_event_id  TEXT,
  source_ref       TEXT,
  notified         INTEGER NOT NULL DEFAULT 0 CHECK (notified IN (0, 1))
);

CREATE INDEX idx_tracked_updates_timeline
  ON tracked_item_updates(item_id, effective_at_ms DESC, seq DESC);

CREATE UNIQUE INDEX idx_tracked_updates_dedup
  ON tracked_item_updates(item_id, source_kind, source_event_id)
  WHERE source_kind IS NOT NULL AND source_event_id IS NOT NULL;

CREATE INDEX idx_tracked_updates_updated
  ON tracked_item_updates(updated_at_ms);

-- 4. Link Todos to Goals and Tracked Items
ALTER TABLE todos ADD COLUMN goal_id TEXT REFERENCES goals(id) ON DELETE SET NULL;
ALTER TABLE todos ADD COLUMN tracked_item_id TEXT REFERENCES tracked_items(id) ON DELETE SET NULL;

CREATE INDEX idx_todos_goal ON todos(goal_id) WHERE goal_id IS NOT NULL;
CREATE INDEX idx_todos_tracked_item ON todos(tracked_item_id) WHERE tracked_item_id IS NOT NULL;
