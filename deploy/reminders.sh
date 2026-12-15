#!/bin/sh
set -eu
cal_bin=${AUMN_CAL_BIN:-/usr/local/bin/aumn-cal}

if [ "$#" -eq 1 ]; then
    case "$1" in
        -*) exec "$cal_bin" "$1" reminders --within-mins 0 --json ;;
        *)  exec "$cal_bin" --profile "$1" reminders --within-mins 0 --json ;;
    esac
fi

exec "$cal_bin" "$@" reminders --within-mins 0 --json
