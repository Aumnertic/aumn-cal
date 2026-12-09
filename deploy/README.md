# 东京部署

以下文件供东京机部署使用。配置、首次 Google 授权、域名切换和 Telegram 配对需要在目标环境验收。

## 服务与域名

本地发布包为 `target/aumn-cal-0.1.0-x86_64-unknown-linux-musl.tar.gz`，同目录有 `.sha256` 校验文件。包内包含静态 ELF、配置示例和本目录的部署文件。

1. 将校验后的包经 Rex 传到东京机，解压到临时目录。也可以经 `rex -S gcp` 从源码构建 Linux release。创建 `aumn-cal` 系统用户及同名主组，安装二进制到 `/opt/aumn-cal/bin/aumn-cal`，链接为 `/usr/local/bin/aumn-cal`。
2. 将 `config/cal.example.toml` 放到 `/etc/aumn-cal/cal.toml`，启用 `[access]` 并填写 Cloudflare Access 团队域、回调地址与授权邮箱。`secrets.env.example` 对应同目录的 `secrets.env`，由 root 管理并设为 `0600`，填写三种独立令牌及 Cloudflare Access SaaS OIDC 的 `AUMN_CAL_ACCESS_CLIENT_ID`、`AUMN_CAL_ACCESS_CLIENT_SECRET`。`StateDirectory` 和 `RuntimeDirectory` 由 systemd 创建。服务的 UDS 模式为 `0660`。
3. 安装 `aumn-cal.service`、`aumn-cal-backup.service` 和 `aumn-cal-backup.timer` 到 `/etc/systemd/system/`。`backup.sh` 和 `reminders.sh` 分别装到 `/usr/local/libexec/aumn-cal/backup` 和 `/usr/local/libexec/aumn-cal/reminders`，模式为 `0755`。安装 `zstd`。执行 `systemctl daemon-reload` 和 `systemctl enable --now aumn-cal.service aumn-cal-backup.timer`。
4. 将本目录 Caddy 站点块加入东京机现有配置。用 `caddy validate --config /etc/caddy/Caddyfile` 验证后重载 Caddy。Cloudflare 对 `cal.aumnertic.top` 配置 DNS-only A 记录 `35.213.32.212`。确认 Caddy 证书签发和 HTTPS `/healthz`。

### 日常更新

提交改动后在仓库根目录运行 `deploy/release.sh`（默认 SSH 主机 `gcp`）。脚本构建前端与 musl 二进制、打包、上传，并以 root 运行 `install-tokyo.sh`。安装脚本会重启服务，并确认运行中的进程就是新版本。

## Google OAuth 首次授权

在 Google Cloud 启用 `calendar-json.googleapis.com` 与 `tasks.googleapis.com`，发布 OAuth 同意屏幕并创建 Desktop 客户端。将客户端凭据写入受限的 `secrets.env`。用临时 systemd 服务以 `aumn-cal` 用户运行授权命令。

```bash
sudo systemd-run --wait --pty --collect --unit=aumn-cal-auth \
  -p User=aumn-cal -p Group=aumn-cal \
  -p EnvironmentFile=/etc/aumn-cal/secrets.env \
  /usr/local/bin/aumn-cal --config /etc/aumn-cal/cal.toml auth login --callback-port 8765
```

从 Mac 授权时，可用 Rex 转发本机的 8765 到东京的 8765，在本机浏览器打开命令打印的地址。凭据写到 `/var/lib/aumn-cal/google_oauth.json`，权限为 `0600`。

在 `cal.toml` 确认日历、任务列表和 HTTPS Webhook URL 后设 `google.enabled = true` 并重启服务。检查 Calendar watch、两个 provider 的同步报告和手机修改回流。

## Agent 与提醒

安装 `aumn-agent-aumn-cal.conf` 到 `/etc/systemd/system/aumn-agent.service.d/aumn-cal.conf`。在 Agent 的环境中设置相同的 `AUMN_CAL_AGENT_TOKEN`，在 Agent 配置中启用下列设置，重载 systemd 后重启 Agent。

```toml
[cal]
uds_path = "/run/aumn-cal/cald.sock"
reminder_hook = "/usr/local/libexec/aumn-cal/reminders"
```

Agent 的原生 `cal` 走 UDS。日程与待办确认卡提交发卡版本，日程撤回提交确认返回的版本。提醒脚本直接调用同二进制 CLI，Agent 在实际投递前复核版本和触发时间。手动检查列表、快速记录、确认、撤回及提醒，查看 `aumn-cal sync status` 核实队列。

## 备份

备份任务每六小时执行 SQLite `VACUUM INTO`、zstd 压缩和校验，写入 `/var/lib/aumn-cal/backups/` 并保留 14 天。配置单独的 rclone 加密远端后，在 `secrets.env` 设置 `AUMN_CAL_BACKUP_REMOTE` 与 `RCLONE_CONFIG`。上传失败时保留本地归档，下一次运行重传。异地目标与凭据通过基础设施记录管理。

`systemctl start aumn-cal-backup.service` 可验证备份。将快照解压到独立路径，使用 SQLite `PRAGMA integrity_check;` 检查并对照记录。恢复前先停止服务、保留现有数据库和 WAL，再将确认过的快照放回原路径。
