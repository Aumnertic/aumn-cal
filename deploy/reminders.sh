#!/bin/sh
set -eu
exec "${AUMN_CAL_BIN:-/usr/local/bin/aumn-cal}" reminders --within-mins 0 --json
