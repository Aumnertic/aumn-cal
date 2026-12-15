# 东京部署（自包含多 Profile）

`aumn-cal` 采用**进程级多实例 + 自包含单目录 Profile** 部署模型，没有任何隐式全局配置或默认端口假设。每个 Profile 拥有独立的配置、密钥、SQLite 数据库、UDS 套接字、回环端口、Google OAuth 凭据与备份目录，可将不同 Profile 的 Web 端分别绑定到不同域名。

## 目录结构与服务模板

线上统一以 `/var/lib/aumn-cal/profiles/<profile>/` 作为自包含根目录（目录权限 `0710`，属主 `aumn-cal:aumn-cal`）：

```text
/var/lib/aumn-cal/profiles/
├── personal/
│   ├── cal.toml            # listen = "127.0.0.1:18082"、redirect_uri = "https://cal.aumnertic.top/auth/callback"
│   ├── secrets.env         # 0600，本 Profile 专属的 3 个 Bearer Token、Access OIDC 与 Google OAuth 凭据
│   ├── cal.db              # 0600，本 Profile 独立 SQLite WAL 数据库
│   ├── cald.sock           # 0660，本 Profile 独立 Unix Domain Socket
│   ├── google_oauth.json   # 0600，本 Profile 独立 Google Refresh Token
│   └── backups/            # 0700，cal-personal-<UTC>.db.zst 快照
└── work/
    ├── cal.toml            # listen = "127.0.0.1:18083"、redirect_uri = "https://cal-work.aumnertic.top/auth/callback"
    ├── secrets.env
    ├── cal.db
    ├── cald.sock
    ├── google_oauth.json
    └── backups/
```

systemd 使用模板单元按 Profile 实例隔离（通过 `ProtectSystem=strict` + `ReadWritePaths=/var/lib/aumn-cal/profiles/%i` 限制每个进程只能写自身 Profile 目录）：
- `aumn-cal@<profile>.service`
- `aumn-cal-backup@<profile>.service` 与 `aumn-cal-backup@<profile>.timer`

## 新增一个 Profile 与绑定独立域名

1. **初始化自包含 Profile 目录**（会自动创建 `cal.toml` 并生成 3 组随机 Bearer Token 写入 `0600` 的 `secrets.env`，不会覆盖已有文件）：

   ```bash
   sudo install -d -m 0710 -o aumn-cal -g aumn-cal /var/lib/aumn-cal /var/lib/aumn-cal/profiles
   sudo -u aumn-cal /usr/local/bin/aumn-cal \
     --profiles-dir /var/lib/aumn-cal/profiles \
     --profile personal \
     init --listen 127.0.0.1:18082 --timezone Asia/Shanghai
   ```

2. **配置 Web 域名与 Cloudflare Access OIDC**：
   编辑 `/var/lib/aumn-cal/profiles/<profile>/cal.toml` 与同目录 `secrets.env`：
   - 不同 Profile 必须使用**不同的回环端口**（例如 `personal` 用 `127.0.0.1:18082`，`work` 用 `127.0.0.1:18083`）；
   - 在 `cal.toml` 启用 `[access]`，将 `redirect_uri`、`mcp_origins` 与（可选）`[google].webhook_url` 指向该 Profile 对应的域名；
   - 在同目录 `secrets.env` 填入该域名对应的 `AUMN_CAL_ACCESS_CLIENT_ID`、`AUMN_CAL_ACCESS_CLIENT_SECRET`；
   - 在 `/etc/caddy/Caddyfile` 为每个域名添加反代块（参见 [Caddyfile](Caddyfile)），重载 Caddy。浏览器侧会话使用 Host-only 的 `__Host-aumn_cal_session` Cookie，不同子域名之间天然隔离。

3. **启动并启用定时备份**：

   ```bash
   sudo systemctl enable --now aumn-cal@personal.service aumn-cal-backup@personal.timer
   ```

### 日常发布更新

发布脚本同样要求**显式指定要部署和验收的 Profile 列表**（不隐式猜测目标）：

```bash
deploy/release.sh gcp personal
# 或同时发布多个 Profile：
deploy/release.sh gcp personal work
```

`install-tokyo.sh` 会从每个指定 Profile 的 `cal.toml` 动态读取各自的 `listen` 与 `socket`，逐一重启 `aumn-cal@<profile>.service`、校验 HTTP `/healthz`、UDS 鉴权查询与 `cal-<profile>-*.db.zst` 在线快照完整性。

## Google OAuth 首次授权（按 Profile 独立授权）

每个 Profile 可绑定各自独立的 Google 账号与日历/任务列表。在对应 Profile 的 `secrets.env` 中填好 `AUMN_CAL_GOOGLE_CLIENT_ID` 与 `AUMN_CAL_GOOGLE_CLIENT_SECRET` 后执行：

```bash
sudo systemd-run --wait --pty --collect --unit=aumn-cal-auth-personal \
  -p User=aumn-cal -p Group=aumn-cal \
  /usr/local/bin/aumn-cal \
  --profiles-dir /var/lib/aumn-cal/profiles \
  --profile personal \
  auth login --callback-port 8765
```

凭据会写入 `/var/lib/aumn-cal/profiles/personal/google_oauth.json`（权限 `0600`）。确认同步配置后将该 Profile 的 `google.enabled` 设为 `true` 并重启 `aumn-cal@personal.service`。

## Agent 接入与提醒

将 [aumn-agent-aumn-cal@.conf](aumn-agent-aumn-cal@.conf) 按需放入对应 Agent 服务目录（例如 `/etc/systemd/system/aumn-agent.service.d/aumn-cal-personal.conf`，将 `%i` 替换为具体 Profile 名或链接模板），并在该 Agent 配置中显式指向目标 Profile 的套接字与 `AUMN_CAL_AGENT_TOKEN`：

```toml
[cal]
uds_path = "/var/lib/aumn-cal/profiles/personal/cald.sock"
reminder_hook = "/usr/local/libexec/aumn-cal/reminders"
```

提醒脚本支持通过 `AUMN_CAL_PROFILE` / `AUMN_CAL_SOCKET` / `AUMN_CAL_CONFIG` 环境变量或命令行参数（如 `/usr/local/libexec/aumn-cal/reminders personal`）显式指定目标 Profile。

## 备份

`aumn-cal-backup@<profile>.timer` 每 6 小时触发一次在线 `VACUUM INTO` + `zstd` 压缩校验，快照写入 `/var/lib/aumn-cal/profiles/<profile>/backups/cal-<profile>-<UTC>.db.zst` 并保留本地 14 天。若启用 `rclone` 异地上传，请在各自 `secrets.env` 中将 `AUMN_CAL_BACKUP_REMOTE` 指向带 Profile 子路径的远端（如 `aumn-cal-crypt:tokyo/personal`）。
