#!/usr/bin/env bash
set -euo pipefail
umask 077

if [ "$#" -lt 3 ]; then
    echo "Usage: install-tokyo.sh <stage-dir> <revision> <profile> [profile...]" >&2
    exit 2
fi

stage=$1
revision=$2
shift 2
profiles=("$@")
profiles_root=/var/lib/aumn-cal/profiles

for profile in "${profiles[@]}"; do
    if [[ ! "$profile" =~ ^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$ ]]; then
        echo "Invalid profile name: $profile" >&2
        exit 2
    fi
done

test "$(id -u)" = 0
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

# Group traverse (0710) allows authorized supplementary-group callers (e.g. aumn-agent)
# to connect to <profile>/cald.sock (0660) without listing directories or reading 0600 files.
install -d -m 0710 -o aumn-cal -g aumn-cal /var/lib/aumn-cal "$profiles_root"

for profile in "${profiles[@]}"; do
    pdir="$profiles_root/$profile"
    if [ ! -f "$pdir/cal.toml" ] || [ ! -f "$pdir/secrets.env" ]; then
        echo "Profile '$profile' is not initialized at $pdir (expected cal.toml and secrets.env)." >&2
        echo "Initialize it first with: sudo -u aumn-cal aumn-cal --profiles-dir $profiles_root --profile $profile init --listen 127.0.0.1:<port>" >&2
        exit 1
    fi
    chmod 0710 "$pdir"
    chown aumn-cal:aumn-cal "$pdir"
    test "$(stat -c '%U:%a' "$pdir/secrets.env")" = aumn-cal:600
done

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

install -m 0755 "$package/deploy/backup.sh" /usr/local/libexec/aumn-cal/backup
install -m 0755 "$package/deploy/reminders.sh" /usr/local/libexec/aumn-cal/reminders
install -m 0644 \
    "$package/deploy/aumn-cal@.service" \
    "$package/deploy/aumn-cal-backup@.service" \
    "$package/deploy/aumn-cal-backup@.timer" \
    /etc/systemd/system/
systemctl daemon-reload

for profile in "${profiles[@]}"; do
    pdir="$profiles_root/$profile"
    read -r listen_addr socket_path expected_tz < <(
        python3 - "$pdir" <<'PY'
import sys, tomllib
from pathlib import Path

pdir = Path(sys.argv[1])
with open(pdir / "cal.toml", "rb") as f:
    cfg = tomllib.load(f)
listen = cfg.get("listen")
if not listen:
    raise SystemExit(f"Missing 'listen' in {pdir / 'cal.toml'}")
sock = Path(cfg.get("socket", "cald.sock"))
if not sock.is_absolute():
    sock = pdir / sock
tz = cfg.get("timezone", "Asia/Shanghai")
print(listen, sock, tz)
PY
    )

    unit="aumn-cal@${profile}.service"
    backup_service="aumn-cal-backup@${profile}.service"
    backup_timer="aumn-cal-backup@${profile}.timer"

    systemctl enable "$unit"
    systemctl restart "$unit"

    health_file="$stage/health-${profile}.json"
    for _ in {1..12}; do
        if curl -fsS --max-time 2 "http://${listen_addr}/healthz" > "$health_file" 2>/dev/null; then
            break
        fi
        sleep 1
    done
    jq -e 'select(.status=="ok")' "$health_file"
    test "$(readlink "/proc/$(systemctl show -p MainPID --value "$unit")/exe")" = "$release/aumn-cal"
    test "$(stat -c '%U:%G:%a' "$socket_path")" = aumn-cal:aumn-cal:660
    test "$(curl -sS --max-time 3 -o /dev/null -w '%{http_code}' "http://${listen_addr}/v1/agenda")" = 401
    sed -n 's/^AUMN_CAL_HUMAN_TOKEN=/Authorization: Bearer /p' "$pdir/secrets.env" |
        curl -fsS --max-time 5 --header @- --unix-socket "$socket_path" http://localhost/v1/agenda |
        jq -e --arg tz "$expected_tz" '.timezone == $tz and (.events|type)=="array" and (.todos|type)=="array"'
    printf 'Profile %s: authenticated agenda over Unix socket passed\n' "$profile"

    systemctl enable --now "$backup_timer"
    systemctl start "$backup_service"
    systemctl show -p Result,ExecMainStatus "$backup_service"
    snapshot=$(find "$pdir/backups" -maxdepth 1 -type f -name "cal-${profile}-*.db.zst" | sort | tail -n 1)
    test -n "$snapshot"
    verify_path=$(mktemp "$stage/backup-check-${profile}.XXXXXXXX")
    zstd -q -dc "$snapshot" > "$verify_path"
    python3 - "$verify_path" <<'PY'
import sqlite3
import sys
from pathlib import Path

with sqlite3.connect(Path(sys.argv[1]).as_uri() + "?mode=ro", uri=True) as db:
    if db.execute("PRAGMA quick_check").fetchall() != [("ok",)]:
        raise SystemExit("Snapshot failed SQLite quick_check")
PY
    rm -f "$verify_path"
    printf 'Profile %s: backup snapshot passed SQLite quick_check\n' "$profile"
    systemctl is-active "$unit" "$backup_timer"
    systemctl is-enabled "$unit" "$backup_timer"
done

caddy validate --adapter caddyfile --config /etc/caddy/Caddyfile
systemctl reload caddy.service
systemctl is-active caddy.service
printf 'Activated revision %s for profiles: %s\n' "$revision" "${profiles[*]}"
