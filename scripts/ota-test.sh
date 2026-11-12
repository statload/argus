#!/usr/bin/env bash
# OTA acceptance (RFC §23 "Aynı release, farklı OTA / rollback").
#   scripts/ota-test.sh android   # connected device/emulator, after scripts/android-build-example.sh
#   scripts/ota-test.sh ios       # booted simulator, after scripts/ios-build-example.sh
# Precondition: the installed native build's app.json points expo-updates at
# http://127.0.0.1:8791/manifest; its artifact set id is in .dev/<platform>-set-id.
#
#   embedded bundle → OTA 1 → OTA 2 → rollback (OTA 1's bundle republished)
# Before each export App.tsx gets extra leading lines, so the SAME failing statement sits on a
# different line in every bundle: an event resolved with the wrong build's map shows the wrong line.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$ROOT/examples/rn-expo"
PLATFORM="${1:?usage: ota-test.sh android|ios}"
export PATH="$ROOT/target/debug:$PATH"
[ "$PLATFORM" = android ] && export PATH="$JAVA_HOME/bin:$ANDROID_HOME/platform-tools:$PATH"
B=dev.argus.example.rn
OTA="$ROOT/.dev/ota"; rm -rf "$OTA"; mkdir -p "$OTA"
NATIVE_SET="$(cat "$ROOT/.dev/$PLATFORM-set-id")"
cp "$APP/App.tsx" "$OTA/App.tsx.orig"
node "$ROOT/scripts/ota-test-server.mjs" "$OTA" 8791 > "$OTA/server.log" 2>&1 &
SERVER=$!
trap 'kill $SERVER 2>/dev/null || true; wait $SERVER 2>/dev/null || true; cp "$OTA/App.tsx.orig" "$APP/App.tsx"' EXIT
if [ "$PLATFORM" = android ]; then
  adb reverse tcp:8791 tcp:8791 >/dev/null; adb reverse tcp:8790 tcp:8790 >/dev/null
  run() { adb shell am force-stop $B; adb shell am start -n $B/.MainActivity --es ARGUS_SCENARIO "$1" >/dev/null 2>&1; sleep "${2:-12}"; }
  stop() { adb shell am force-stop $B; }
else
  run() { xcrun simctl terminate booted $B 2>/dev/null || true; SIMCTL_CHILD_ARGUS_SCENARIO="$1" xcrun simctl launch booted $B >/dev/null; sleep "${2:-12}"; }
  stop() { xcrun simctl terminate booted $B 2>/dev/null || true; }
fi
uuid() { python3 -c "import uuid;print(uuid.uuid4())"; }
line() { grep -n "JSON.parse('{not json')" "$APP/App.tsx" | head -1 | cut -d: -f1; }
: > "$OTA/expected.tsv"   # step <TAB> artifact_set_id <TAB> expected line <TAB> update id

export_update() {  # $1 = step name, $2 = number of lines to prepend
  python3 - "$APP/App.tsx" "$OTA/App.tsx.orig" "$2" "$1" <<'PY'
import sys
dst, orig, n, step = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4]
open(dst, "w").write("".join(f"// {step}: line shift {i + 1}\n" for i in range(n)) + open(orig).read())
PY
  local set update
  set="$(cd "$APP" && npx argus-build new-id --prefix "$PLATFORM-1.0.0-1-$1")"; update="$(uuid)"
  (cd "$APP" && ARGUS_ARTIFACT_SET_ID_ANDROID="$set" ARGUS_ARTIFACT_SET_ID_IOS="$set" npx expo export --platform "$PLATFORM" --dump-sourcemap --output-dir "$OTA/$1" > "$OTA/$1-export.log" 2>&1) || { tail -20 "$OTA/$1-export.log"; exit 1; }
  (cd "$APP" && npx argus-build upload expo-export --dir "$OTA/$1" --platform "$PLATFORM" "--$PLATFORM-set-id" "$set" "--$PLATFORM-update-id" "$update" \
      "--$PLATFORM-parent-set-id" "$NATIVE_SET" --release 'argus-rn-example@1.0.0+1' --runtime-version 1.0.0 2>&1 | grep -E "status=|warning" || true)
  local bundle; bundle="$(python3 -c "import json;print(json.load(open('$OTA/$1/metadata.json'))['fileMetadata']['$PLATFORM']['bundle'])")"
  echo "$1 $set $update $OTA/$1/$bundle $(line)" > "$OTA/$1.meta"
}
publish() {  # $1 = step to serve, $2 = update id to announce (a rollback republishes old bytes under a new id)
  read -r _ set _ bundle expected < "$OTA/$1.meta"
  python3 - "$OTA" "$2" "$bundle" <<'PY'
import json, sys, datetime, os
d, uid, bundle = sys.argv[1:]
path = os.path.join(d, "current.json")
old = json.load(open(path)) if os.path.exists(path) else None
state = {"id": uid, "createdAt": datetime.datetime.now(datetime.timezone.utc).isoformat().replace("+00:00", "Z"), "runtimeVersion": "1.0.0", "bundle": bundle,
         "history": ([{k: old[k] for k in ("id", "bundle")}] + old.get("history", [])) if old else []}
json.dump(state, open(path, "w"))
PY
  printf '%s\t%s\t%s\t%s\n' "$3" "$set" "$expected" "$2" >> "$OTA/expected.tsv"
}

echo "== embedded bundle"
printf '%s\t%s\t%s\t%s\n' embedded "$NATIVE_SET" "$(line)" "" >> "$OTA/expected.tsv"
run idle 20; run handled 12

echo "== OTA 1"
export_update ota1 3; U1="$(cut -d' ' -f3 "$OTA/ota1.meta")"; publish ota1 "$U1" ota1
run idle 20; run handled 12
run native 8; run idle 12      # native crash while OTA 1 runs: symbols come from the native build (Android: R8 mapping via the PARENT set)

echo "== OTA 2"
export_update ota2 8; U2="$(cut -d' ' -f3 "$OTA/ota2.meta")"; publish ota2 "$U2" ota2
run idle 20; run handled 12

echo "== rollback to OTA 1's bundle"
publish ota1 "$(uuid)" rollback
run idle 20; run handled 12
stop; sleep 4
cat "$OTA/server.log" | tail -8 | cut -c1-200
python3 "$ROOT/scripts/ota-check.py" "$OTA/expected.tsv"
