-- 1. 大日历事件表（时间段日程、精确到分钟的 DDL、定点提醒）
CREATE TABLE calendar_events (
  id              TEXT PRIMARY KEY,                   -- UUIDv7
  ics_uid         TEXT NOT NULL UNIQUE,               -- RFC 5545 UID
  source          TEXT NOT NULL,                      -- 'manual' | 'agent' | 'google_cal' | 'school_ics' | 'infra_renewal'
  external_id     TEXT,                               -- 外部幂等键
  source_ref      TEXT,                               -- 松耦合跨服务溯源引用（如 'aumn-hub:1024'，无跨库外键）
  title           TEXT NOT NULL,
  description     TEXT NOT NULL DEFAULT '',
  location        TEXT,
  category        TEXT NOT NULL DEFAULT 'general'
                    CHECK (category IN ('class', 'deadline', 'meeting', 'contest', 'personal', 'infra', 'general')),
  event_kind      TEXT NOT NULL DEFAULT 'span'
                    CHECK (event_kind IN ('span', 'deadline', 'reminder')),
  all_day         INTEGER NOT NULL DEFAULT 0 CHECK (all_day IN (0, 1)),
  start_at_ms     INTEGER NOT NULL,                   -- UTC epoch ms
  end_at_ms       INTEGER NOT NULL,                   -- UTC epoch ms
  start_date      TEXT,                               -- 全天事件 'YYYY-MM-DD'
  end_date        TEXT,                               -- 全天事件 'YYYY-MM-DD'（左闭右开）
  timezone        TEXT NOT NULL DEFAULT 'Asia/Shanghai',
  rrule           TEXT,                               -- 可选 RFC 5545 重复规则
  status          TEXT NOT NULL
                    CHECK (status IN ('tentative', 'confirmed', 'cancelled', 'dismissed')),
  priority        INTEGER NOT NULL DEFAULT 2 CHECK (priority BETWEEN 0 AND 3),
  confidence      REAL,
  max_reminder_min INTEGER NOT NULL DEFAULT 0,
  reminders_json  TEXT NOT NULL DEFAULT '[]',         -- 提前提醒分钟数组，如 [15]
  created_by      TEXT NOT NULL,                      -- 'me' | 'agent' | 'sync:google_cal' | 'sync:ics'
  version         INTEGER NOT NULL DEFAULT 1,
  created_at_ms   INTEGER NOT NULL,
  updated_at_ms   INTEGER NOT NULL
);

CREATE UNIQUE INDEX idx_cal_idempotent
  ON calendar_events(source, external_id)
  WHERE external_id IS NOT NULL;

CREATE INDEX idx_cal_active_window
  ON calendar_events(status, start_at_ms, end_at_ms)
  WHERE status IN ('confirmed', 'tentative');

-- 2. 日程变更审计与前置快照表（支撑一键 /restore 精准撤回）
CREATE TABLE calendar_event_revisions (
  id                   TEXT PRIMARY KEY,              -- UUIDv7
  event_id             TEXT NOT NULL REFERENCES calendar_events(id),
  actor                TEXT NOT NULL,
  action               TEXT NOT NULL,                 -- 'created'|'confirmed'|'edited'|'cancelled'|'dismissed'|'restored'
  to_version           INTEGER NOT NULL,
  from_status          TEXT,
  to_status            TEXT,
  before_snapshot_json TEXT,
  note                 TEXT,
  created_at_ms        INTEGER NOT NULL
);

-- 3. 个人待办清单表（Todos）
CREATE TABLE todos (
  id                 TEXT PRIMARY KEY,                -- UUIDv7
  list_slug          TEXT NOT NULL DEFAULT 'inbox',   -- 待办列表分组（映射 Google TaskList）
  parent_id          TEXT REFERENCES todos(id),       -- 最多 1 层子任务（兼容 Google Tasks 限制）
  source             TEXT NOT NULL DEFAULT 'manual',  -- 'manual' | 'agent' | 'google_tasks'
  external_id        TEXT,
  source_ref         TEXT,                            -- 如 'aumn-hub:1058'
  title              TEXT NOT NULL,
  notes              TEXT NOT NULL DEFAULT '',
  due_date           TEXT,                            -- 纯日期截止 'YYYY-MM-DD'（双向同步 Google Tasks）
  due_at_ms          INTEGER,                         -- 可选精确截止时刻（若存在则按策略镜像至 Google Calendar）
  scheduled_event_id TEXT REFERENCES calendar_events(id), -- 可选 Time-blocking 排期关联事件
  status             TEXT NOT NULL DEFAULT 'todo'
                       CHECK (status IN ('tentative', 'todo', 'done', 'cancelled', 'dismissed')),
  priority           INTEGER NOT NULL DEFAULT 2 CHECK (priority BETWEEN 0 AND 3),
  completed_at_ms    INTEGER,
  version            INTEGER NOT NULL DEFAULT 1,
  created_at_ms      INTEGER NOT NULL,
  updated_at_ms      INTEGER NOT NULL
);

CREATE INDEX idx_todos_active ON todos(status, due_date, priority);

-- 4. 外部同步通道状态与游标表
CREATE TABLE sync_channels (
  channel_key        TEXT PRIMARY KEY,                -- 如 'gcal:primary' | 'gtasks:@default'
  provider           TEXT NOT NULL CHECK (provider IN ('google_cal', 'google_tasks')),
  remote_container   TEXT NOT NULL,                   -- calendarId 或 tasklistId
  sync_cursor        TEXT,                            -- Calendar nextSyncToken 或 Tasks RFC3339 updatedMin
  watch_channel_id   TEXT,                            -- Google Calendar watch UUID
  watch_resource_id  TEXT,                            -- Google 返回的 X-Goog-Resource-ID
  watch_token_hash   TEXT,                            -- 校验 X-Goog-Channel-Token 防伪造唤醒
  watch_expires_ms   INTEGER,
  last_full_sync_ms  INTEGER,
  updated_at_ms      INTEGER NOT NULL
);

-- 5. 本地实体 ⇄ Google 远端实体双向绑定表（防回环核心）
CREATE TABLE sync_bindings (
  local_kind         TEXT NOT NULL CHECK (local_kind IN ('event', 'todo')),
  local_id           TEXT NOT NULL,
  provider           TEXT NOT NULL CHECK (provider IN ('google_cal', 'google_tasks')),
  remote_container   TEXT NOT NULL,
  remote_id          TEXT NOT NULL,
  remote_parent_id   TEXT,
  last_etag          TEXT,                            -- 最近一次同步成功的 Google etag
  last_local_version INTEGER NOT NULL,
  updated_at_ms      INTEGER NOT NULL,
  PRIMARY KEY (local_kind, local_id, provider),
  UNIQUE (provider, remote_container, remote_id)
);

-- 6. 本地变更异步推送队列（Outbox）
CREATE TABLE sync_outbox (
  id                 INTEGER PRIMARY KEY AUTOINCREMENT,
  local_kind         TEXT NOT NULL CHECK (local_kind IN ('event', 'todo')),
  local_id           TEXT NOT NULL,
  op                 TEXT NOT NULL CHECK (op IN ('upsert', 'delete')),
  attempts           INTEGER NOT NULL DEFAULT 0,
  next_retry_at_ms   INTEGER NOT NULL,
  last_error         TEXT,
  created_at_ms      INTEGER NOT NULL
);

CREATE INDEX idx_sync_outbox_due ON sync_outbox(next_retry_at_ms ASC, id ASC);

CREATE UNIQUE INDEX idx_cal_revision_version ON calendar_event_revisions(event_id, to_version);
CREATE UNIQUE INDEX idx_todo_idempotent ON todos(source, external_id) WHERE external_id IS NOT NULL;
CREATE INDEX idx_todo_parent ON todos(parent_id);
CREATE INDEX idx_todo_due_at ON todos(due_at_ms) WHERE status='todo' AND due_at_ms IS NOT NULL;
CREATE INDEX idx_todo_due_date ON todos(due_date) WHERE status='todo' AND due_date IS NOT NULL;
CREATE INDEX idx_event_updated ON calendar_events(updated_at_ms);
CREATE INDEX idx_todo_updated ON todos(updated_at_ms);
CREATE INDEX idx_event_confirmed_end ON calendar_events(end_at_ms, start_at_ms)
  WHERE rrule IS NULL AND status='confirmed';
CREATE INDEX idx_event_reminder_lead ON calendar_events(max_reminder_min)
  WHERE status='confirmed';
CREATE INDEX idx_event_recurring ON calendar_events(start_at_ms)
  WHERE rrule IS NOT NULL AND status IN ('confirmed', 'tentative');
CREATE INDEX idx_sync_binding_parent ON sync_bindings(provider,remote_container,remote_parent_id);
CREATE UNIQUE INDEX idx_sync_outbox_item ON sync_outbox(local_kind, local_id);

-- A monotonic change cursor keeps writes with equal wall times visible to clients.
CREATE TABLE change_clock (singleton INTEGER PRIMARY KEY CHECK (singleton = 1), at_ms INTEGER NOT NULL);
INSERT INTO change_clock VALUES (1, 0);

-- The creation intent survives a lost HTTP response or a newer local write.
CREATE TABLE sync_creates (
  local_kind TEXT NOT NULL,
  local_id TEXT NOT NULL,
  provider TEXT NOT NULL,
  remote_container TEXT NOT NULL,
  create_key TEXT NOT NULL,
  sent_at_ms INTEGER,
  PRIMARY KEY (local_kind, local_id, provider, remote_container)
);

-- Retain previous watch channels through renewal because Google overlaps them.
CREATE TABLE sync_watches (
  id TEXT PRIMARY KEY,
  channel_key TEXT NOT NULL REFERENCES sync_channels(channel_key),
  resource_id TEXT,
  token_hash TEXT NOT NULL,
  expires_ms INTEGER NOT NULL
);

-- Google sends moved and cancelled occurrences separately from their master.
CREATE TABLE sync_occurrence_overrides (
  remote_container TEXT NOT NULL,
  remote_id TEXT NOT NULL,
  series_id TEXT NOT NULL,
  original_at_ms INTEGER NOT NULL,
  local_event_id TEXT REFERENCES calendar_events(id),
  PRIMARY KEY (remote_container, remote_id)
);
CREATE INDEX idx_sync_override_series ON sync_occurrence_overrides(remote_container, series_id, original_at_ms);
