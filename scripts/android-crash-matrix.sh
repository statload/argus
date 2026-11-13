#!/usr/bin/env bash
# G6 crash matrix on Android: runs every cell of scripts/crash-matrix/matrix.json that belongs to
# the installed build (Rust core off / on) on the device or emulator on adb (ANDROID_SERIAL when
# several are attached), then checks what Argus recorded. The app is built by
# scripts/android-build-example.sh; each configuration reinstalls it (fresh data) and passes its
# launch configuration as an intent extra (ARGUS_CONFIG). `am force-stop` between launches is
# deliberate: it produces user-requested exit records, which must never show up as crashes.
#
# Env: JAVA_HOME (JDK 17, for the Google retrace comparison), ANDROID_HOME, EXPO_PUBLIC_ARGUS_DSN
#      (its port is the test proxy's; reached through `adb reverse`), ARGUS_URL, ARGUS_API_KEY,
#      ARGUS_PROJECT, ARGUS_DATABASE_URL. Optional ARGUS_BUILD_CORE=on|off (default: read from
#      the example's android/gradle.properties).
# Args: passed to scripts/crash-matrix/run.py (--configs a,b --scenarios x,y --plan).
# Output: .dev/crash-matrix/android-<build>-<time>.json (machine-readable) and .md (table).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
exec python3 "$ROOT/scripts/crash-matrix/run.py" --platform android "$@"
