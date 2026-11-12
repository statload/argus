#!/usr/bin/env bash
# Whole Android acceptance on the connected device/emulator against a local Argus:
# fresh project → release build → crash matrix (incl. own-.so crash) → ACK loss.
# Needs: Postgres + `argus all` running (ARGUS_URL, ARGUS_DATABASE_URL), JAVA_HOME, ANDROID_HOME.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="$JAVA_HOME/bin:$ANDROID_HOME/platform-tools:$ROOT/target/debug:$PATH"
: "${ARGUS_URL:=http://127.0.0.1:8790}" "${ARGUS_PROXY_PORT:=8792}"
NAME="$(adb shell getprop ro.product.model | tr -d '\r' | tr -c 'A-Za-z0-9' '-' | tr 'A-Z' 'a-z' | sed 's/-*$//')-$(date +%s)"
HOST="$(python3 -c "import os,urllib.parse;print(urllib.parse.urlparse(os.environ['ARGUS_URL']).hostname)")"
# The DSN points at the ACK-loss proxy port so the same build serves both tests.
argus bootstrap --project "$NAME" --public-url "http://$HOST:$ARGUS_PROXY_PORT" --json > "$ROOT/.dev/android.json"
val() { python3 -c "import json;print(json.load(open('$ROOT/.dev/android.json'))['$1'])"; }
export EXPO_PUBLIC_ARGUS_DSN="$(val dsn)" ARGUS_UPLOAD_KEY="$(val upload_key)" ARGUS_API_KEY="$(val read_key)" ARGUS_PROJECT="$NAME" ARGUS_URL ARGUS_PROXY_PORT ARGUS_BIN="$ROOT/target/debug/argus"
echo "device: $(adb shell getprop ro.product.manufacturer | tr -d '\r') $(adb shell getprop ro.product.model | tr -d '\r'), Android $(adb shell getprop ro.build.version.release | tr -d '\r') (API $(adb shell getprop ro.build.version.sdk | tr -d '\r')); project $NAME"
"$ROOT/scripts/android-build-example.sh" | tail -2
"$ROOT/scripts/android-crash-matrix.sh"
"$ROOT/scripts/android-ack-loss-test.sh"
