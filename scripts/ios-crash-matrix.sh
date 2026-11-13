#!/usr/bin/env bash
# G6 crash matrix on iOS: runs every cell of scripts/crash-matrix/matrix.json that belongs to the
# installed build (Rust core off / on) on the booted simulator (or SIM_UDID), then checks what
# Argus recorded. The app is built by scripts/ios-build-example.sh; each configuration reinstalls
# it (fresh data) and passes its launch configuration with every launch (ARGUS_CONFIG).
#
# Env: EXPO_PUBLIC_ARGUS_DSN (the DSN the app was built with; its port is the test proxy's),
#      ARGUS_URL, ARGUS_API_KEY (read key), ARGUS_PROJECT, ARGUS_DATABASE_URL.
# Args: passed to scripts/crash-matrix/run.py (--configs a,b --scenarios x,y --plan).
# Output: .dev/crash-matrix/ios-<build>-<time>.json (machine-readable) and .md (table).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
exec python3 "$ROOT/scripts/crash-matrix/run.py" --platform ios "$@"
