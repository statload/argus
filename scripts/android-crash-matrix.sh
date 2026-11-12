#!/usr/bin/env bash
# Runs the P0-B crash matrix of examples/rn-expo on the connected Android device/emulator (app
# installed by scripts/android-build-example.sh), then asserts what Argus recorded.
# `am force-stop` between launches is deliberate: it produces user-requested exit records, which
# must show up as observations and never as crashes.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="$ANDROID_HOME/platform-tools:$PATH"
B=dev.argus.example.rn
PORT="$(python3 -c "import os,urllib.parse;print(urllib.parse.urlparse(os.environ['ARGUS_URL']).port or 80)")"
adb reverse "tcp:$PORT" "tcp:$PORT" >/dev/null
# A build whose DSN points at the ACK-loss test proxy needs that proxy (in pass-through mode) here too.
DSN_PORT="$(python3 -c "import os,urllib.parse;print(urllib.parse.urlparse(os.environ['EXPO_PUBLIC_ARGUS_DSN']).port or 80)")"
if [ "$DSN_PORT" != "$PORT" ]; then
  node "$ROOT/scripts/ack-loss-proxy.mjs" "$DSN_PORT" "$PORT" /nonexistent-flag > "$ROOT/.dev/matrix-proxy.log" 2>&1 &
  PROXY=$!; trap 'kill $PROXY 2>/dev/null || true; wait $PROXY 2>/dev/null || true' EXIT
  adb reverse "tcp:$DSN_PORT" "tcp:$DSN_PORT" >/dev/null
fi
run() { adb shell am force-stop $B; adb shell am start -n $B/.MainActivity --es ARGUS_SCENARIO "$1" >/dev/null 2>&1; sleep "${2:-10}"; }

run idle 20          # warm-up: the first start after install is slow on real devices (dex optimisation)
run handled 10
run rejection 10
run render 10
run js_fatal 7;  run idle 10
run native 7;    run idle 11               # uncaught Java/Kotlin exception with a cause
run prejs_arm 8; run idle 6; run idle 11   # armed → next start dies in Application.onCreate → reported by the launch after
run op_native 9                            # identify('user-1') + critical operation, then Java crash
run logout_identify 11                     # reporting launch logs out and identifies another user
run idle 9
run signal 7;    run idle 12               # SIGSEGV → OS tombstone (API 31+) + exit record
run native_lib 8; run idle 12              # null dereference inside the app's own libcrashlab.so
adb shell am force-stop $B
sleep 4
ARGUS_ARTIFACT_SET_ID_ANDROID="${ARGUS_ARTIFACT_SET_ID_ANDROID:-$(cat "$ROOT/.dev/android-set-id" 2>/dev/null || true)}" \
  ANDROID_API="$(adb shell getprop ro.build.version.sdk | tr -d '\r')" python3 "$ROOT/scripts/android-crash-matrix-check.py"
