#!/usr/bin/env bash
# Build the web UI and a static Linux binary, package it, and install it on the Tokyo host.
# Usage: deploy/release.sh <ssh-host> <profile> [profile...]
#    or: AUMN_CAL_PROFILES="personal work" deploy/release.sh [ssh-host]
set -euo pipefail

host=${1:-gcp}
if [ "$#" -ge 1 ]; then
    shift
fi

declare -a profiles=("$@")
if [ "${#profiles[@]}" -eq 0 ] && [ -n "${AUMN_CAL_PROFILES:-}" ]; then
    # shellcheck disable=SC2206
    profiles=($AUMN_CAL_PROFILES)
fi
if [ "${#profiles[@]}" -eq 0 ]; then
    echo "Explicit target profile(s) required: deploy/release.sh <ssh-host> <profile> [profile...]" >&2
    exit 2
fi
for p in "${profiles[@]}"; do
    if [[ ! "$p" =~ ^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$ ]]; then
        echo "Invalid profile name: $p" >&2
        exit 2
    fi
done

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

test -z "$(git status --porcelain -- src web/src Cargo.toml Cargo.lock)" || { echo "Commit src/web changes first" >&2; exit 1; }
revision=$(git rev-parse HEAD)
stage=target/deploy-${revision:0:8}
remote=aumn-cal-deploy-${revision:0:8}

(cd web && npx vite build)

# Rust's bundled musl crt + rust-lld; zig only compiles C dependencies
# (zig as linker clashes with the self-contained crt1.o).
zig_cc=$root/target/zig-cross
mkdir -p "$zig_cc"
printf '#!/bin/sh\nfor a; do shift; [ "$a" = --target=x86_64-unknown-linux-musl ] || set -- "$@" "$a"; done\nexec zig cc -target x86_64-linux-musl "$@"\n' > "$zig_cc/cc"
printf '#!/bin/sh\nexec zig ar "$@"\n' > "$zig_cc/ar"
chmod 755 "$zig_cc/cc" "$zig_cc/ar"
CC_x86_64_unknown_linux_musl=$zig_cc/cc \
AR_x86_64_unknown_linux_musl=$zig_cc/ar \
CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
  cargo build --release --locked --target x86_64-unknown-linux-musl

rm -rf "$stage"
mkdir -p "$stage/release/config" "$stage/release/deploy"
cp target/x86_64-unknown-linux-musl/release/aumn-cal "$stage/release/"
echo "$revision" > "$stage/release/REVISION"
(cd "$stage/release" && shasum -a 256 aumn-cal > SHA256SUMS)
cp config/cal.example.toml "$stage/release/config/"
cp deploy/* "$stage/release/deploy/"
(cd "$stage/release" && COPYFILE_DISABLE=1 tar --no-xattrs -czf ../aumn-cal-release.tar.gz REVISION SHA256SUMS aumn-cal config deploy)
(cd "$stage" && shasum -a 256 aumn-cal-release.tar.gz > transfer.sha256)

ssh "$host" "rm -rf ~/$remote && mkdir -m 700 ~/$remote"
scp -q "$stage/aumn-cal-release.tar.gz" "$stage/transfer.sha256" deploy/install-tokyo.sh "$host:$remote/"
ssh "$host" "sudo bash ~/$remote/install-tokyo.sh \$HOME/$remote $revision ${profiles[*]}"
