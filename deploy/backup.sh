#!/bin/sh
set -eu
umask 077

cal_bin=${AUMN_CAL_BIN:-/usr/local/bin/aumn-cal}

if [ -n "${AUMN_CAL_CONFIG:-}" ] && [ -n "${AUMN_CAL_PROFILE:-}" ]; then
    echo "Specify only one of AUMN_CAL_PROFILE or AUMN_CAL_CONFIG" >&2
    exit 2
fi

if [ -n "${AUMN_CAL_PROFILE:-}" ]; then
    case "$AUMN_CAL_PROFILE" in
        *[!A-Za-z0-9_-]*|""|-*|_* )
            echo "Invalid AUMN_CAL_PROFILE: $AUMN_CAL_PROFILE" >&2
            exit 2
            ;;
    esac
    if [ -n "${AUMN_CAL_PROFILES_DIR:-}" ]; then
        profiles_dir=$AUMN_CAL_PROFILES_DIR
    elif [ -n "${HOME:-}" ]; then
        profiles_dir="$HOME/.aumn/cal/profiles"
    else
        echo "AUMN_CAL_PROFILES_DIR or HOME is required with AUMN_CAL_PROFILE" >&2
        exit 2
    fi
    profile_dir="$profiles_dir/$AUMN_CAL_PROFILE"
    prefix="cal-$AUMN_CAL_PROFILE"
    snapshot_dir=${AUMN_CAL_BACKUP_DIR:-$profile_dir/backups}
    mkdir -p "$snapshot_dir"
    staging=$(mktemp -d "$snapshot_dir/.snapshot.XXXXXXXX")
    trap 'rm -f "$staging/cal.db" "$staging/cal.db.zst"; rmdir "$staging"' EXIT
    "$cal_bin" --profiles-dir "$profiles_dir" --profile "$AUMN_CAL_PROFILE" backup "$staging/cal.db"
elif [ -n "${AUMN_CAL_CONFIG:-}" ]; then
    profile_dir=$(dirname "$AUMN_CAL_CONFIG")
    label=$(basename "$profile_dir")
    case "$label" in
        ""|"."|"..") label="custom" ;;
    esac
    prefix="cal-$label"
    snapshot_dir=${AUMN_CAL_BACKUP_DIR:-$profile_dir/backups}
    mkdir -p "$snapshot_dir"
    staging=$(mktemp -d "$snapshot_dir/.snapshot.XXXXXXXX")
    trap 'rm -f "$staging/cal.db" "$staging/cal.db.zst"; rmdir "$staging"' EXIT
    "$cal_bin" --config "$AUMN_CAL_CONFIG" backup "$staging/cal.db"
else
    echo "Explicit target required: set AUMN_CAL_PROFILE or AUMN_CAL_CONFIG" >&2
    exit 2
fi

archive="${prefix}-$(date -u +%Y%m%dT%H%M%SZ).db.zst"
zstd -q -o "$staging/cal.db.zst" -- "$staging/cal.db"
zstd -q -t -- "$staging/cal.db.zst"
# Create the final name atomically and preserve a previous archive if names collide.
ln "$staging/cal.db.zst" "$snapshot_dir/$archive"

if [ -n "${AUMN_CAL_BACKUP_REMOTE:-}" ]; then
    # Retry any snapshots for this profile that could not be uploaded on an earlier run.
    rclone copy --immutable --include "${prefix}-*.db.zst" "$snapshot_dir" "$AUMN_CAL_BACKUP_REMOTE"
fi
find "$snapshot_dir" -maxdepth 1 -type f -name "${prefix}-*.db.zst" -mtime +13 -delete
