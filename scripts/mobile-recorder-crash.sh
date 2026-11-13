#!/usr/bin/env bash
# Flight recorder across a native crash, on a real runtime (ADR 0015).
#
# The example app (installed by scripts/ios-build-example.sh or scripts/android-build-example.sh)
# records a state mark, 132 breadcrumbs and two flags, sends none of it, and dies natively. The
# next launch must send the crash report WITH that context: the entries ahead of it, `flags` and
# the recorder's account on it. scripts/mobile-recorder-crash-check.py asserts what Argus stored.
#
# Usage: scripts/mobile-recorder-crash.sh ios|android
#        ARGUS_WAIT_FACTOR=3 stretches every wait (a slow emulator, a busy machine).
# Env:   ARGUS_URL, ARGUS_API_KEY (read key), ARGUS_PROJECT — a project of its own is best: the
#        crash matrix checks count native crashes and would see this one.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PLATFORM="${1:?usage: $0 ios|android}"
B=dev.argus.example.rn
F="${ARGUS_WAIT_FACTOR:-1}"
pause() { sleep "$(( $1 * F ))"; }
case "$PLATFORM" in
  ios)
    run() { xcrun simctl terminate booted $B 2>/dev/null || true; SIMCTL_CHILD_ARGUS_SCENARIO="$1" xcrun simctl launch booted $B >/dev/null; pause "${2:-9}"; }
    stop() { xcrun simctl terminate booted $B 2>/dev/null || true; }
    ;;
  android)
    export PATH="${ANDROID_HOME:?}/platform-tools:$PATH"
    PORT="$(python3 -c "import os,urllib.parse;print(urllib.parse.urlparse(os.environ['ARGUS_URL']).port or 80)")"
    adb reverse "tcp:$PORT" "tcp:$PORT" >/dev/null
    run() { adb shell am force-stop $B; adb shell am start -n $B/.MainActivity --es ARGUS_SCENARIO "$1" >/dev/null 2>&1; pause "${2:-10}"; }
    stop() { adb shell am force-stop $B; }
    run idle 20   # warm-up: the first start after install is slow (dex optimisation)
    ;;
  *) echo "usage: $0 ios|android" >&2; exit 2 ;;
esac

run idle 10              # a clean run first: a session without a crash leaves nothing behind
run recorder_native 9    # activity, 2.5 s, native crash
run idle 14              # the launch that reports it
stop
sleep 3
PLATFORM="$PLATFORM" python3 "$ROOT/scripts/mobile-recorder-crash-check.py"
