# aumn-cal

以 SQLite 为本地事实源的日历与个人待办服务。所有 REST、UDS、CLI 和 MCP 写入先完成本地事务，Google 同步随后在后台执行。

## 本机启动与多 Profile

`aumn-cal` 没有隐式全局默认路径或默认端口：所有命令都必须通过 `--profile <name>`（`AUMN_CAL_PROFILE`）或 `--config <path>`（`AUMN_CAL_CONFIG`；纯客户端命令也可直接传 `--socket` / `--url`）显式指定目标。每个 Profile 是位于 `~/.aumn/cal/profiles/<name>/`（可通过 `--profiles-dir` 或 `AUMN_CAL_PROFILES_DIR` 覆盖）下的自包含目录，内含各自的 `cal.toml`、`secrets.env`、`cal.db`、`cald.sock` 与 `google_oauth.json`。

前端在 `web/`（React + Vite + TypeScript + Motion），构建产物 `web/dist/` 会被编进二进制，所以编译 Rust 之前先构建一次前端：

```bash
(cd web && npm ci && npm run build)
cargo build --locked --release

# 初始化并启动一个自包含 Profile（自动生成 cal.toml 与 0600 的 secrets.env）
target/release/aumn-cal --profile dev init --listen 127.0.0.1:18082
AUMN_CAL_LOCAL_DEV=1 target/release/aumn-cal --profile dev serve
```

线上网页通过 Cloudflare Access OIDC 验证授权邮箱，回调后签发 30 天持久化 `HttpOnly` 会话 Cookie（服务端落库 SHA-256 哈希，刷新或重开浏览器直接进入，主动退出立即吊销）；本机回环开发设 `AUMN_CAL_LOCAL_DEV=1` 后可直接打开 `http://127.0.0.1:18082/` 免密调试。网页面向桌面：左侧是「现在 / 下一个」、三合一侧栏（`待办 / 跟踪 / 目标`，支持子任务、列表筛选、优先级与跨实体跳转）和小月历，右侧可在日 / 周 / 月日历与全宽 **事项跟踪面板**、**目标面板** 之间即时切换；日程、带日期的待办和 Agent 提案都显示在同一张日历上，提案可在原位确认或忽略。在空白处拖动新建日程，把待办拖到日历上即排期。快捷键：`T` 今天、`←/→` 翻页、`D/W/M` 日历视图、`K` 跟踪面板、`G` 目标面板、`N` 新建当前视图条目、`C` 新建待办。页面和字标随二进制提供。前端开发时运行 `cd web && npm run dev`，Vite 会把 `/v1` 与 `/auth` 代理到 `127.0.0.1:18082`。

显式指定 `--profile`（或导出 `export AUMN_CAL_PROFILE=dev`）后即可运行 CLI（会自动读取该 Profile 目录下的 `cald.sock` 与 `secrets.env`）；跨机或无本地 Profile 时也可显式传 `--url` / `--socket` 并配合 `AUMN_CAL_TOKEN`（涉及本地时间字符串解析时加 `--timezone`）：

```bash
export AUMN_CAL_PROFILE=dev
aumn-cal agenda --today --json
aumn-cal add-event --title "会议" --start "2026-12-08 20:00" --end "2026-12-08 21:00" --remind-mins 15 --json
aumn-cal add-todo --title "实验报告" --due "2026-12-11" --json
aumn-cal add-goal --title "美赛冲刺" --horizon quarter --target-date "2027-02-10" --json
aumn-cal add-tracking --title "报名通道跟进" --goal-id <goal-id> --state "等待学院通知" --json
aumn-cal track-update <tracking-id> --state "周五晚开放缴费" --json
aumn-cal propose --kind todo --title "核对课表" --source-ref "aumn-hub:1024" --json
aumn-cal confirm <id> --version 1 --json
aumn-cal complete <todo-id> --version 2 --json
aumn-cal reminders --within-mins 20 --json
aumn-cal import-ics ~/infra/calendar/renewals.ics --source infra_renewal
```

## 数据契约

- 时间窗左闭右开。时刻用 UTC epoch ms，全天用 `start_date/end_date`，结束日期不包含在事件中。`agenda` 默认返回当天确认的日程、未完成待办和当天到期的已完成待办。
- `GET /v1/free-slots?from_ms=1801386000000&to_ms=1801414800000&min_mins=45` 或 MCP 工具 `free_slots` 查询指定时间窗（必填，最长 366 天）里的连续空档。`min_mins` 默认 30、范围 1–1440；返回的 `slots` 按时间排序，每段为左闭右开的 `start_at_ms` / `end_at_ms`。只扣除已确认且有时长的日程（含重复实例、全天与只读镜像），不扣除待办、提案和零时长提醒。结果仅反映当前日历记录，不预订时间，也不保证本人有空。
- 提案走 `/v1/events/proposals` 和 `/v1/todos/proposals`。写入时可带 `external_id` 或 `Idempotency-Key`，按来源和资源类型去重。
- PATCH 及状态切换需要当前 `version`。确认可附带 `patch`，所见字段与状态在同一事务生效。`/restore` 恢复当前版本产生前的日程快照，自己生成一个新版本。过期写入返回 HTTP 409 和当前版本。
- 日程 PATCH 和状态切换可带 `Idempotency-Key`。同一身份用同一个键重试同一请求时，服务返回第一次成功提交的响应。复用该键提交不同请求时返回 HTTP 409。
- `GET /v1/goals`、`POST /v1/goals`、`GET|PATCH /v1/goals/:id` 与 `POST /v1/goals/:id/{complete,pause,reopen,archive,toggle_milestone}` 管理长期目标及关键里程碑，读取时自动汇总里程碑、关联待办与关联跟踪项的推进度（`stats.computed_progress_pct`）。
- `GET /v1/tracking`、`POST /v1/tracking`、`GET|PATCH /v1/tracking/:id`、`POST /v1/tracking/:id/updates` 与 `POST /v1/tracking/:id/{complete,pause,reopen,cancel}` 维护跨会话开放问题账本与按 `(effective_at_ms DESC, seq DESC)` 排序的可补录时间线；`POST /v1/tracking/sync` 供 `aumn-agent` 幂等镜像同步。
- `GET /v1/sync?updated_since_ms=0` 返回日程、待办、目标、跟踪项与进展记录及 `cursor_ms`。后续使用响应中的游标。取消和忽略的记录保留状态，客户端可据此更新自己的副本。
- `recurrence_overrides` 按重复日程 ID 返回例外列表。收到某个 ID 时应替换该系列的完整列表，空数组表示清空。`original_at_ms` 指定应从重复规则中排除的原时刻，`event_id` 指向独立实例，值为 `null` 时该时刻没有实例。独立实例只在其本身与所属系列均已确认时展示。
- `GET /v1/sync/stream` 接受 Bearer 凭据或网页会话 Cookie 提供 SSE。帧名为 `change`，`id` 和 JSON 的 `cursor_ms` 都是已提交的 SQLite 游标。后台同步和 REST 写入共用通知，密集提交可能合并为最新游标。重连可带 `Last-Event-ID` 或 `updated_since_ms`。浏览器据此重新读取当前视图，维护离线副本的调用方可以读取 `/v1/sync`。
- `POST /v1/import/ics?source=infra_renewal` 可直接发送 `text/calendar`。采用 UID 去重，支持全天、IANA 时区、基础重复规则和提前提醒。重复实例例外在导出流中用 EXDATE 和独立事件表示。订阅用 `/ics/<feed-token>/calendar.ics`，应将整个链接视为凭据。
- `POST /mcp` 接受带 Bearer 的 Streamable HTTP JSON-RPC。用 `tools/list` 获取工具契约，带 `Origin` 的请求须匹配配置中的 `mcp_origins`。
- `/healthz` 公共响应提供服务与 Google 状态，Bearer 请求可读取队列和同步通道状态。`aumn-cal sync now` 需要 human 凭据。

## Google 镜像

配置 Calendar ID 和 Tasks 列表映射，在 Google Cloud 项目启用 Calendar API v3 与 Tasks API v1，使用 Desktop OAuth 客户端和已发布的同意屏幕。设置 `AUMN_CAL_GOOGLE_CLIENT_ID` 和 `AUMN_CAL_GOOGLE_CLIENT_SECRET` 后运行 `aumn-cal auth login`，在浏览器完成一次授权。随后启用 `google.enabled`。同步错误可通过 `aumn-cal sync status` 检查。

日程和精确截止待办走 Calendar，日期或无截止日期的待办走 Tasks。待办的 `list_slug` 必须是 `google.task_lists` 里配置过的列表，新建或移入未配置的列表返回 HTTP 400 并列出可用列表；已存在的旧记录只要不换列表仍可编辑。精确待办的勾选在本地处理，Google Calendar 镜像随之调整提醒。Task 创建时短暂携带一个备注首行标记，用于在创建成功但 HTTP 响应丢失时找到同一条记录。Calendar 使用确定的远端创建 ID。

待办跨列表或跨服务迁移时，目标副本确认写入后才清理源副本。清理期间两边可能同时显示该待办，目标端的后续编辑可以拉回本地。Google Calendar 保留原有提醒配置，日程的提醒规则有变化时才同步修改。

`google.readonly_calendars` 列出只下行镜像的日历（如 `zh-cn.china#holiday@group.v.calendar.google.com` 中国节假日），沿用现有授权。这些日程的来源记为 `google_readonly`，每 6 小时增量拉取一次，全天日期按服务时区落位，从不推回 Google。REST、MCP 与网页对它们的修改和删除返回 HTTP 409。

## 法定放假与调休上班

启用 `[workdays]` 后，服务每 12 小时按 [holiday-cn](https://github.com/NateScarlet/holiday-cn) 格式拉取当年与次年的国务院放假通知（次年未发布时返回 404，属正常情况），整年替换后只存放假日与调休上班日这些例外，其余日期按周一至周五上班的规则推算。请求遵循 `HTTPS_PROXY`。`GET /v1/workdays?from=YYYY-MM-DD&to=YYYY-MM-DD`（左闭右开，可省略）返回 `{date, off_day, name}`。网页在日、周、月视图和小月历上标出「休」「班」，并按实际是否上班给日期列铺底色。

用 CLI 查询某天是否上班，或统计一段时间内的工作日数。日期区间为 `[from, to)`，最多 366 天：

```bash
aumn-cal workdays --date 2027-01-31
aumn-cal workdays --from 2027-01-01 --to 2027-02-01 --json
```

结果包含 `working_days`、`days_off` 和逐日明细 `days`。命中例外的日期标为 `source: "notice"`，其余标为 `"weekday_fallback"`，按周一至周五上班推算。`fallback_days` 是推算的天数；接口不区分「该日无例外」与「当年通知尚未加载」，不能把推算值当成官方确认。

东京部署、备份和 Agent 配置见 [deploy/README.md](deploy/README.md)。

## 许可

本项目采用 [MIT 许可](LICENSE)。
