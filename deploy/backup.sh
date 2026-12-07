#!/bin/sh
set -eu
umask 077

snapshot_dir=${AUMN_CAL_BACKUP_DIR:-/var/lib/aumn-cal/backups}
cal_config=${AUMN_CAL_CONFIG:-/etc/aumn-cal/cal.toml}
cal_bin=${AUMN_CAL_BIN:-/usr/local/bin/aumn-cal}

mkdir -p "$snapshot_dir"
staging=$(mktemp -d "$snapshot_dir/.snapshot.XXXXXXXX")
trap 'rm -f "$staging/cal.db" "$staging/cal.db.zst"; rmdir "$staging"' EXIT
archive="cal-$(date -u +%Y%m%dT%H%M%SZ).db.zst"
"$cal_bin" --config "$cal_config" backup "$staging/cal.db"
zstd -q -o "$staging/cal.db.zst" -- "$staging/cal.db"
zstd -q -t -- "$staging/cal.db.zst"
# Create the final name atomically and preserve a previous archive if names collide.
ln "$staging/cal.db.zst" "$snapshot_dir/$archive"

if [ -n "${AUMN_CAL_BACKUP_REMOTE:-}" ]; then
    # Retry any snapshots that could not be uploaded on an earlier run.
    rclone copy --immutable --include 'cal-*.db.zst' "$snapshot_dir" "$AUMN_CAL_BACKUP_REMOTE"
fi
find "$snapshot_dir" -maxdepth 1 -type f -name 'cal-*.db.zst' -mtime +13 -delete
