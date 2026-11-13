#!/usr/bin/env bash
# The G6 crash matrix on ONE physical device, both builds (Rust core off, then on), in one command.
#
#   scripts/crash-matrix-device.sh android <adb serial>      a phone on USB with USB debugging on
#   scripts/crash-matrix-device.sh ios <device udid>         an iPhone (needs signing: see below)
#
# What it asks of you: unlock the phone and keep it awake (Developer options → Stay awake); accept
# the "Allow USB debugging" prompt once; do not touch the app while it runs (~1 h per build). On
# Android the app is uninstalled and reinstalled per configuration: use a phone where
# dev.argus.example.rn is not something you need. Cells that need a root shell (SIGKILL from
# outside) are reported `not_run` on a phone.
#
# Needs: a local Argus (Postgres via scripts/dev-pg.sh, `argus all`) — ARGUS_URL, ARGUS_DATABASE_URL,
# ARGUS_BIN; examples/rn-expo installed (scripts/ios-setup-example.sh); JAVA_HOME + ANDROID_HOME
# for Android. iOS on a device additionally needs a development team (DEVELOPMENT_TEAM) for
# signing, which the scripts do not set up: until then iOS device cells stay `not_run`.
# Results: .dev/crash-matrix/<platform>-<build>-<time>.{json,md}, one pair per build.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PLATFORM="${1:?usage: $0 android|ios <serial|udid>}"
TARGET="${2:?usage: $0 android|ios <serial|udid>}"
: "${ARGUS_URL:?}" "${ARGUS_DATABASE_URL:?}"
PROXY_PORT="${ARGUS_PROXY_PORT:-8797}"
BIN="${ARGUS_BIN:-$ROOT/target/debug/argus}"
HOST="$(python3 -c "import os,urllib.parse;print(urllib.parse.urlparse(os.environ['ARGUS_URL']).hostname)")"
for core in 0 1; do
  NAME="g6-$PLATFORM-device-core$core-$(date +%s)"
  "$BIN" bootstrap --project "$NAME" --public-url "http://$HOST:$PROXY_PORT" --json > "$ROOT/.dev/$NAME.json"
  val() { python3 -c "import json;print(json.load(open('$ROOT/.dev/$NAME.json'))['$1'])"; }
  export EXPO_PUBLIC_ARGUS_DSN="$(val dsn)" ARGUS_UPLOAD_KEY="$(val upload_key)" ARGUS_API_KEY="$(val read_key)" ARGUS_PROJECT="$NAME" ARGUS_RUST_CORE="$core"
  if [ "$PLATFORM" = android ]; then
    export ANDROID_SERIAL="$TARGET" ARGUS_BUILD_CORE="$([ "$core" = 1 ] && echo on || echo off)"
    "$ROOT/scripts/android-build-example.sh"
    "$ROOT/scripts/android-crash-matrix.sh" || true
  else
    echo "iOS on a device: build with Xcode for $TARGET (signing), install, then run" >&2
    echo "  SIM_UDID=$TARGET scripts/ios-crash-matrix.sh --app <path to the signed .app>" >&2
    exit 2
  fi
done
