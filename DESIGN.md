# aumn-cal 统一大日历与个人 Todo 系统设计（DESIGN.md）

> **一句话定位**：运行在东京主力机（`tokyo`）上的纯确定性统一大日历与个人 Todo 独立服务——以本地 SQLite（`cal.db`）为唯一事实源，在服务内部后台自闭环双向同步 **Google Calendar** 与 **Google Tasks**，并通过**单二进制三形态（本机 UDS/REST + `.ics` + 同二进制 CLI + `/mcp`）**支撑 [aumn-agent](../aumn-agent/DESIGN.md)、Bash Hooks、Codex 沙箱与手机/桌面客户端。

---

## 0. 背景与职责边界

1. **为什么独立为单独服务（与 `aumn-hub`、`aumn-agent` 解耦）？**
   - `aumn-hub` 是无外部凭据的纯只追加消息收件箱；而大日历与个人 Todo 涉及有状态的乐观锁状态机、OAuth Refresh Token 轮转、Google Webhook `watch` 续期与冲突防回环。
   - 独立为 `~/projects/Self/aumn-cal`（独占 `cal.db` 与 `/run/aumn-cal/cald.sock`）后，外部同步状态与消息收件、Agent 提示词实验互不牵连。
2. **本地唯一事实源 + 异步后台镜像（`<5ms` 本地响应）**：
   - 所有来自 `aumn-agent`、CLI 或自研客户端的读写只操作本地 `cal.db` 并顺手记一条 `sync_outbox`（`<5ms` 瞬时返回），绝不让 Google API 的网络抖动阻塞聊天窗口或按钮回调。
   - 后台同步协程异步消费 `sync_outbox` 推送至 Google，并通过 Webhook / 自适应轮询拉回你在手机 Google 日历 / Google Tasks 原生客户端里的改动。
3. **单二进制三形态输出**：
   - **本机 UDS `/run/aumn-cal/cald.sock` + HTTP REST（`:18082`）+ `.ics` 订阅**：供 `aumn-agent` 极薄原生工具 `cal` 一步秒调（免加载 Skill，0 Prefix Cache 抖动）及手机系统日历订阅；
   - **同二进制薄 CLI**（`aumn-cal agenda / todos / add / propose / confirm / complete --json`）：供 `aumn-agent` 的临期提醒 Bash Hook 与 Codex 沙箱直接调用；
   - **无状态 `POST /mcp`**：供桌面端 Claude Code / Antigravity 等外部客户端直连（`aumn-agent` 自身不挂载该 MCP）。

---

## 1. Google Calendar API vs. Google Tasks API 能力对齐与分流策略

针对两个官方 API 的底层约束，在服务内部采用**按时间语义分流镜像 + 未确认隔离**：

| 维度 | Google Calendar API v3 | Google Tasks API v1（Google Todo） | `aumn-cal` 同步设计对策 |
| :--- | :--- | :--- | :--- |
| **变更通知** | 支持 **`events.watch` Webhook**（变更几秒内向 `POST /webhooks/google-cal` 发空包唤醒，通道约 7 天过期）。 | **无 Webhook / 无推送**。 | Calendar 走 Webhook 秒级唤醒 + 后台每 5 天自动续期 `watch`；Tasks 走后台自适应轮询（活跃期 2~5m，夜间/静默期降频）。 |
| **增量机制** | 原生 **`syncToken`**（返回增量变更与 `"status": "cancelled"` 删除墓碑；过期返 `410 Gone`）。 | **无 `syncToken`**，仅支持 `updatedMin=<RFC3339>`。 | Calendar 存 `nextSyncToken`（遇 `410` 自动清空回退全量重拉）；Tasks 传 `updatedMin` + `showCompleted=true&showHidden=true&showDeleted=true` 并配合低频全量对账。 |
| **时间精度限制** | 支持带时区 `dateTime`、全天 `date`（左闭右开）与标准 `RRULE`。 | **`due` 字段强行抹除时分秒**（官方仅存 `YYYY-MM-DDT00:00:00Z`），且仅支持 1 层 `parent` 子任务。 | **核心分流规则**：<br>① 凡占时间段的日程（`span`）与**精确到时分秒的截止点/排期块** ⇄ 同步至 **Google Calendar**（保留精确提醒）；<br>② 纯日期或无日期的待办清单（`todos`）⇄ 同步至 **Google Tasks**（双向同步勾选完成状态）。 |
| **防回环与溯源** | 支持 `etag` 与隐藏 KV **`extendedProperties.private`**。 | 支持 `etag`，无隐藏自定义字段。 | 本地维护 `sync_bindings(local_id, remote_id, last_etag)`，Calendar 额外写入 `private: {aumn_id, aumn_ver}`；收到远端变更若 `etag` 与上次推送返回值一致则直接静默跳过（Echo Suppression）。 |
| **防污染门禁** | — | — | Agent 从群聊被动提炼的 **`tentative`（待确认提案）仅存本地 `cal.db`**（推 TG 确认卡），用户点确认转为 `confirmed` / `todo` 后才写入 `sync_outbox` 同步上云。 |

> **GCP OAuth 长期凭据配置要点**：Google Cloud 项目的 OAuth 同意屏幕若处于 `Testing` 状态，Refresh Token 会在 **7 天后强制失效**（报 `invalid_grant`）。初始化时须在 GCP 控制台点击 **Publish App 切换至 `In production`**（个人自用无需提交官方应用审核，首次浏览器授权点“高级 -> 继续前往”即可签发长期有效的 Refresh Token，通过 `aumn-cal auth login` 独立落盘并加 `flock` 锁保护）。

---

## 2. 项目目录结构

```text
~/projects/Self/aumn-cal/
├── Cargo.toml                   # edition = "2024"，依赖 axum / tokio / clap / rusqlite / reqwest / jiff / uuid
├── DESIGN.md                    # 本设计文档
├── PLAN.md                      # 落地执行计划
├── config/
│   └── cal.example.toml         # 监听端口、UDS 路径、时区、Google OAuth 与目标日历/任务列表映射
├── migrations/
│   └── 0001_init.sql            # cal.db 初始化 Schema
└── src/
    ├── main.rs                  # clap 入口：`aumn-cal serve` + `auth` + `agenda/todos/add/propose/confirm/...` CLI
    ├── lib.rs                   # 应用组装入口
    ├── config.rs                # cal.toml 解析
    ├── error.rs                 # 统一结构化错误响应
    ├── auth.rs                  # Scoped Bearer Token 鉴权（human / agent / ics_feed / google_webhook）
    ├── db.rs                    # rusqlite(bundled) WAL 封装
    ├── events.rs                # 日程/精确 DDL CRUD、rrule 窗口展开、version 乐观锁、快照与 /restore
    ├── todos.rs                 # 个人 Todo CRUD、勾选流转、单层子任务、排期时间块关联
    ├── ics.rs                   # RFC 5545 .ics 订阅流输出与幂等导入（兼容 ~/infra/calendar/renewals.ics）
    ├── sync/
    │   ├── mod.rs               # SyncOutbox 异步推送器与防回环协调器
    │   ├── oauth.rs             # Google OAuth 2.0 授权与 Refresh Token 持久化刷新
    │   ├── google_cal.rs        # Calendar v3：events.watch 续期、Webhook 唤醒、syncToken 增量同步
    │   └── google_tasks.rs      # Tasks v1：updatedMin 自适应轮询与低频全量对账
    ├── mcp.rs                   # 无状态 POST /mcp（供桌面端 Claude Code / Antigravity 外部接入）
    └── cli.rs                   # 同二进制薄 CLI 客户端
```

---

## 3. SQLite Schema 设计（`cal.db`）

```sql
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
```

---

## 4. 接口契约（REST / UDS / CLI / MCP）

### 4.1 REST & Webhook 端点（`127.0.0.1:18082` + `/run/aumn-cal/cald.sock`）

- `GET /healthz` — 服务与 Google 同步健康状态
- `GET /v1/agenda?from_ms=&to_ms=&include_todos=1` — **聚合日程视图**（展开时间窗内 `rrule` 日程 + 当日到期/未完成 Todos，供早报与日常一步快查）
- `GET /v1/reminders/due?within_mins=20` — 临期提醒快查接口（供 `aumn-agent` 提醒 Hook 每分钟 `<0.2ms` 探测）
- `GET /v1/events`、`POST /v1/events`、`POST /v1/events/proposals`（强制 `tentative`）、`PATCH /v1/events/:id`（`version` 乐观锁）
- `POST /v1/events/:id/{confirm,dismiss,cancel,restore}` — 状态流转与前置快照一键撤回
- `GET /v1/todos`、`POST /v1/todos`、`POST /v1/todos/proposals`、`PATCH /v1/todos/:id`、`POST /v1/todos/:id/{confirm,complete,reopen,cancel}`
- `GET /v1/sync?updated_since_ms=<cursor>` — 手机/看板客户端离线增量同步接口
- `POST /v1/import/ics`、`GET /ics/:feed_token/calendar.ics` — `.ics` 幂等导入与只读日历订阅流
- `POST /webhooks/google-cal` — 接收 Google Calendar `events.watch` 空包推送通知（校验 `X-Goog-Channel-ID` 与 `X-Goog-Channel-Token`，防抖 2s 后触发 `syncToken` 增量拉取）
- `POST /mcp` — 无状态 Streamable HTTP MCP（供桌面端外部客户端使用）

### 4.2 同二进制 CLI 子命令（强制显式目标，供 Bash Hooks 与 Codex Worker 直接调用）

```bash
aumn-cal --profile personal init --listen 127.0.0.1:18082
aumn-cal --profile personal serve
aumn-cal --profile personal auth login                # 完成该 Profile 独立的 Google OAuth 授权
aumn-cal --profile personal agenda --today --json     # 一步查看今日日程 + 到期待办（也可 export AUMN_CAL_PROFILE=personal）
aumn-cal --profile personal reminders --within-mins 15 --json
aumn-cal --profile personal todos --status todo --json
aumn-cal --profile personal add-event --title "组会" --start "2026-12-08 20:00" --end "2026-12-08 21:00" --json
aumn-cal --profile personal add-todo --title "交实验报告" --due "2026-12-11" --json
aumn-cal --profile personal propose --kind event --title "美赛答辩" --start "..." --source-ref "aumn-hub:1024" --json
aumn-cal --profile personal confirm <id> / complete <todo_id> / restore <event_id>
aumn-cal --profile personal sync now                  # 手动立即触发一次 Google 双向同步对账
```

---

## 5. 东京 `tokyo` 多 Profile 部署约定

- 自包含目录：线上统一位于 `/var/lib/aumn-cal/profiles/<profile>/`（本机默认 `~/.aumn/cal/profiles/<profile>/`，可由 `AUMN_CAL_PROFILES_DIR` / `--profiles-dir` 指定），目录内聚合 `cal.toml`、`secrets.env`（`0600`）、`cal.db`、`cald.sock`（`0660`）、`google_oauth.json`（`0600`）与 `backups/`；无任何隐式全局配置或默认端口回退。
- 服务模板：`aumn-cal@<profile>.service` 与 `aumn-cal-backup@<profile>.timer`（`ReadWritePaths=/var/lib/aumn-cal/profiles/%i` 隔离每个进程的可写边界）。
- 多域名 Web 绑定：不同 Profile 监听不同回环端口（如 `127.0.0.1:18082`、`127.0.0.1:18083`），由 Caddy 将不同域名分别反代到对应端口；前端采用同源相对路径请求，登录态采用 Host-only 的 `__Host-aumn_cal_session` Cookie，多域名天然隔离。
- 备份：每个 Profile 每 6 小时独立执行 `VACUUM INTO` + `zstd` 快照（`cal-<profile>-*.db.zst`），保留本地 14 天并可同步至各自异地前缀。
