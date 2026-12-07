#!/usr/bin/env bash
set -euo pipefail
umask 077

stage=$1
revision=$2
test "$(id -u)" = 0
test "$(hostname -s)" = instance-20261204-142257
cd "$stage"
sha256sum -c transfer.sha256
mkdir -p package
tar --extract --gzip --file aumn-cal-release.tar.gz --directory package --no-same-owner --no-same-permissions
test "$(cat package/REVISION)" = "$revision"
(cd package && sha256sum -c SHA256SUMS)
package=$stage/package

systemctl is-active --quiet caddy.service
command -v zstd >/dev/null

if ! getent passwd aumn-cal >/dev/null; then
    useradd --system --user-group --home-dir /var/lib/aumn-cal --shell /usr/sbin/nologin aumn-cal
fi
release=/opt/aumn-cal/releases/$revision
install -d -m 0755 /opt/aumn-cal/bin "$release" /usr/local/libexec/aumn-cal
install -m 0755 "$package/aumn-cal" "$release/aumn-cal"
install -m 0644 "$package/REVISION" "$package/SHA256SUMS" "$release/"
(cd "$release" && sha256sum -c SHA256SUMS)
"$release/aumn-cal" --version

stable=/usr/local/bin/aumn-cal
if [ -e "$stable" ] || [ -L "$stable" ]; then
    test "$(readlink "$stable")" = /opt/aumn-cal/bin/aumn-cal
else
    ln -s /opt/aumn-cal/bin/aumn-cal "$stable"
fi
ln -sfn "$release/aumn-cal" /opt/aumn-cal/bin/.aumn-cal-next
mv -Tf /opt/aumn-cal/bin/.aumn-cal-next /opt/aumn-cal/bin/aumn-cal

install -d -m 0750 -o root -g aumn-cal /etc/aumn-cal
if [ ! -e /etc/aumn-cal/cal.toml ]; then
    install -o root -g aumn-cal -m 0640 "$package/config/cal.example.toml" /etc/aumn-cal/cal.toml
fi
secret_file=/etc/aumn-cal/secrets.env
if [ ! -e "$secret_file" ]; then
    test "$(stat -c '%a:%U' "$stage/secrets.env")" = 600:hznuzc
    install -o root -g root -m 0600 "$stage/secrets.env" "$secret_file"
elif [ -e "$stage/secrets.env" ]; then
    cmp -s "$stage/secrets.env" "$secret_file"
fi
test "$(stat -c '%U:%G:%a' "$secret_file")" = root:root:600
rm -f "$stage/secrets.env"

install -m 0755 "$package/deploy/backup.sh" /usr/local/libexec/aumn-cal/backup
install -m 0755 "$package/deploy/reminders.sh" /usr/local/libexec/aumn-cal/reminders
install -m 0644 "$package/deploy/aumn-cal.service" "$package/deploy/aumn-cal-backup.service" "$package/deploy/aumn-cal-backup.timer" /etc/systemd/system/
systemd-analyze verify /etc/systemd/system/aumn-cal.service /etc/systemd/system/aumn-cal-backup.service /etc/systemd/system/aumn-cal-backup.timer
systemctl daemon-reload
systemctl enable aumn-cal.service
# `enable --now` leaves an already-running service on the old binary; always restart.
systemctl restart aumn-cal.service

for attempt in {1..12}; do
    if curl -fsS --max-time 2 http://127.0.0.1:18082/healthz > "$stage/health.json" 2>/dev/null; then
        break
    fi
    sleep 1
done
jq -e 'select(.status=="ok")' "$stage/health.json"
test "$(readlink "/proc/$(systemctl show -p MainPID --value aumn-cal.service)/exe")" = "$release/aumn-cal"
test "$(stat -c '%U:%G:%a' /run/aumn-cal/cald.sock)" = aumn-cal:aumn-cal:660
test "$(curl -sS --max-time 3 -o /dev/null -w '%{http_code}' http://127.0.0.1:18082/v1/agenda)" = 401
sed -n 's/^AUMN_CAL_HUMAN_TOKEN=/Authorization: Bearer /p' "$secret_file" |
    curl -fsS --max-time 5 --header @- --unix-socket /run/aumn-cal/cald.sock http://localhost/v1/agenda |
    jq -e '.timezone == "Asia/Shanghai" and (.events|type)=="array" and (.todos|type)=="array"'
printf 'Authenticated agenda over Unix socket passed\n'

systemctl enable --now aumn-cal-backup.timer
systemctl start aumn-cal-backup.service
systemctl show -p Result,ExecMainStatus aumn-cal-backup.service
snapshot=$(find /var/lib/aumn-cal/backups -maxdepth 1 -type f -name 'cal-*.db.zst' | sort | tail -n 1)
test -n "$snapshot"
verify_path=$(mktemp "$stage/backup-check.XXXXXXXX")
trap 'rm -f "$verify_path"' EXIT
zstd -q -dc "$snapshot" > "$verify_path"
python3 - "$verify_path" <<'PY'
import sqlite3
import sys
from pathlib import Path

with sqlite3.connect(Path(sys.argv[1]).as_uri() + "?mode=ro", uri=True) as db:
    if db.execute("PRAGMA quick_check").fetchall() != [("ok",)]:
        raise SystemExit("Snapshot failed SQLite quick_check")
print("Backup snapshot passed SQLite quick_check")
PY
rm "$verify_path"
trap - EXIT

caddyfile=/etc/caddy/Caddyfile
if ! awk '$1 == "cal.aumnertic.top" { present=1 } END {exit !present}' "$caddyfile"; then
    baseline=$(mktemp /etc/caddy/.aumn-cal-baseline.XXXXXXXX)
    candidate=$(mktemp /etc/caddy/.aumn-cal-candidate.XXXXXXXX)
    trap 'rm -f "$baseline" "$candidate"' EXIT
    cp -p "$caddyfile" "$baseline"
    cp -p "$baseline" "$candidate"
    printf '\n' >> "$candidate"
    cat "$package/deploy/Caddyfile" >> "$candidate"
    caddy validate --adapter caddyfile --config "$candidate"
    cmp -s "$baseline" "$caddyfile"
    install -d -m 0700 /var/backups/aumn-cal
    install -m 0600 "$baseline" "/var/backups/aumn-cal/Caddyfile.before-$revision"
    mv -Tf "$candidate" "$caddyfile"
    if ! systemctl reload caddy.service; then
        mv -Tf "$baseline" "$caddyfile"
        systemctl reload caddy.service
        exit 1
    fi
else
    caddy validate --adapter caddyfile --config "$caddyfile"
    systemctl reload caddy.service
fi

systemctl is-active aumn-cal.service aumn-cal-backup.timer caddy.service
systemctl is-enabled aumn-cal.service aumn-cal-backup.timer
printf 'Activated revision %s\n' "$revision"
