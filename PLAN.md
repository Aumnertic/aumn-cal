# aumn-cal 执行计划（PLAN.md）

> 对应系统设计：[DESIGN.md](DESIGN.md) · 兄弟消息网关：[../aumn-hub/PLAN.md](../aumn-hub/PLAN.md) · 下游助理项目：[../aumn-agent/TODO.md](../aumn-agent/TODO.md)

---

## Phase 1：本地统一大日历 & Todo 核心底座（SQLite + REST/UDS + `.ics` + CLI + `/mcp`）

- [x] **1.1 初始化 `aumn-cal` 单二进制工程**
  - 建立 `~/projects/Self/aumn-cal` Git 仓库（`edition = "2024"`），引入 `axum`、`tokio`、`clap`、`rusqlite (bundled)`、`reqwest`、`jiff`、`uuid` 与统一错误模型。
- [x] **1.2 `cal.db` 核心表与乐观锁状态机**
  - 落地 `migrations/0001_init.sql`（`calendar_events`、`calendar_event_revisions`、`todos`、`sync_channels`、`sync_bindings`、`sync_outbox`）；
  - 实现 `tentative -> confirmed` 防污染状态流转、`version` 乐观锁更新、前置快照留存与 `/restore` 一键撤回。
- [x] **1.3 聚合视图、`.ics`、同二进制 CLI 与 `/mcp`**
  - 实现 `/v1/agenda`（含基础 `rrule` 展开 + 待办聚合）、`/v1/reminders/due`、`/v1/events/*`、`/v1/todos/*`；
  - 实现 `.ics` 幂等导入（兼容 `~/infra/calendar/renewals.ics`）与 `/ics/:feed_token/calendar.ics` 只读订阅；
  - 实现同二进制 CLI（`aumn-cal agenda / reminders / todos / add-* / propose / confirm / complete`）与无状态 `POST /mcp`。

**验收标准**：本地集成测试全绿（`409` 乐观锁冲突、`/restore` 回滚、`tentative` 隔离、`.ics` 导入导出）；CLI `aumn-cal agenda --today --json` `<5ms` 响应。

本机 release 以 1,000 条历史日程和 20 条待办运行 200 次，agenda CLI p95 为 4.295 ms（含启动）。复用 UDS 连接的提醒接口 p95 为 0.098 ms。

---

## Phase 2：Google Calendar & Google Tasks 双向同步引擎

- [ ] **2.1 Google OAuth 2.0 长期凭据管理**
  - GCP 项目配置 Calendar API v3 与 Tasks API v1，OAuth 同意屏幕发布为 `In production`（免审核个人自用，规避 `Testing` 7 天过期）；
  - 已实现 `aumn-cal auth login` 和带 `flock` 的 Token 自动刷新器，已用本机 OAuth 替身验证 PKCE、state 和 Refresh Token 轮转。GCP 项目配置与真实授权待实机联调。
- [x] **2.2 `SyncOutbox` 异步上行推送与 `etag` 防回环**
  - 本地 `confirmed` 日程/精确时刻事项与 `todo/done` 待办变更自动入队 `sync_outbox`；
  - 后台协程按分流规则推送至 Google Calendar（携带 `extendedProperties.private` `aumn_id/aumn_ver`）或 Google Tasks，落库最新 `etag` 至 `sync_bindings`。
- [x] **2.3 Google Calendar 下行实时同步（`events.watch` + `syncToken`）**
  - 实现 `POST /webhooks/google-cal` 空包唤醒处理器（校验 `X-Goog-Channel-ID` / `Token` + 2s 防抖合并）；
  - 实现 `syncToken` 增量拉取、`410 Gone` 全量重同步回退，以及后台每 5 天自动续期 `watch` 通道。
- [x] **2.4 Google Tasks 下行自适应轮询同步**
  - 实现 `updatedMin` + `showCompleted=true&showHidden=true&showDeleted=true` 增量轮询与每日低频全量对账，双向同步勾选状态与纯日期 `due_date`。

**验收标准**：本地确认一条新日程/Todo 后 3 秒内出现在手机 Google 日历 / Google Tasks；在手机 Google 客户端修改时间或打勾完成后，本地 `cal.db` 自动更新且不触发反向回环推送；`tentative` 提案在未确认前绝不污染 Google 端。

Google API 替身已验证 3 秒内推送、改期和勾选回流、回声抑制、watch 续期和 Tasks 全量对账。手机端验收暂缓。

故障注入验证了 Tasks 拉取挂起时 Calendar 仍能推送和处理 Webhook，以及待办在旧请求飞行期间切换镜像时最终只保留一个有效远端副本。Calendar 的 `410` 全量回退会清理已消失的重复实例例外并恢复原始实例。

回归用例还覆盖了目标列表返回 `403` 时保留源待办、旧副本清理期间通过增量拉取接收手机改动、只改标题时保留 Google 提醒，以及整组取消和恢复后议程、订阅与增量副本的例外处理。

---

## Phase 3：东京 `tokyo` 部署与 `aumn-agent` 联调

- [ ] **3.1 部署东京 `tokyo`（经 `rex -S gcp`）**
  - 配置 `/etc/aumn-cal`、`/var/lib/aumn-cal`、`aumn-cal.service` 与 6 小时在线备份；
  - 配置 `cal.aumnertic.top -> 35.213.32.212`（灰云 `DNS only`）与 Caddy 反代。
  - 已在本机交叉构建并校验 Linux x86_64 静态发布包，包含 systemd、Caddy、备份脚本和 [部署说明](deploy/README.md)。示例配置已验证回环 REST、`0660` UDS 和 Agent 调用，在线备份与恢复也已在本机验证。发布包的目标机启动、东京上线和异地备份目标待实机联调。
- [ ] **3.2 对接 `aumn-agent` 原生 `cal` 工具与提醒 Hook**
  - 接通本机 `/run/aumn-cal/cald.sock`，验证 TG 快查快记、0-Token 确认卡片与临期提醒 Hook 闭环，同步更新 `~/infra`。
  - 已在真实本机 UDS 上验证 Agent 原生工具、日程/Todo 卡片和 Bash 提醒 Hook。日程卡片在忽略或撤回已经提交但响应丢失时可以继续更新卡片，过期版本仍会拒绝。模型和 Telegram 走替身，东京与真实 Telegram 验收暂缓。

---

## 后续待办

- [x] **将网页登录迁移到 Cloudflare Access 并持久化会话**
  - 仅允许授权邮箱登录，用 Access OIDC（保持 `cal.aumnertic.top` 灰云直连东京）保护网页及其调用的 `/v1` API（含实时同步 SSE），回调签发 30 天持久化 `HttpOnly` 会话 Cookie（服务端落库 SHA-256 哈希），移除手动输入 Token 的登录入口和前端 Bearer Token 鉴权。
  - 同一浏览器刷新页面或关闭后重开时，会话有效即可直接进入。主动退出立即吊销会话并在下次登录强制 `prompt=login`，会话到期后需重新登录。
  - 切换时验证 CLI、Agent、MCP、Google Calendar Webhook 和 `.ics` 订阅仍可正常访问。
- [x] **升级 Todo 面板并加入跨会话 `Tracking` 与长期 `Goal` 面板（对齐 `aumn-agent`）**
  - 落地 `migrations/0004_goals_and_tracking.sql`（`goals`、`tracked_items`、`tracked_item_updates` 及 `todos.goal_id / tracked_item_id` 关联），仅限本地事实源推进 `change_clock` 与 `/v1/sync` / SSE，不污染 Google Calendar / Google Tasks 上行队列。
  - 提供 `/v1/goals*`、`/v1/tracking*`（支持生效时间乱序补录、来源幂等去重、游标翻页与 `POST /v1/tracking/sync` Agent 双向无回环镜像），同步补齐 CLI 与 `/mcp` 工具。
  - 桌面网页端升级三栏侧边快速切换（`待办 | 跟踪 | 目标`）、单层子任务/优先级/列表筛选/目标归属展示，并新增主工作区全宽 **事项跟踪面板（`K`）** 与 **目标面板（`G`）**。
