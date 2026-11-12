#!/usr/bin/env bash
# OTA acceptance through the REAL EAS Update service (android or ios), same shape as
# scripts/ota-test.sh: embedded bundle → update 1 → update 2 → rollback (republish of update 1).
# Preconditions: `eas login`; examples/rn-expo/app.json linked to an EAS project with
# updates.url = https://u.expo.dev/<projectId> and requestHeaders.expo-channel-name = main;
# the installed native build was made from that app.json (set id in .dev/<platform>-set-id).
# Publishes real updates to branch "main" of that EAS project.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$ROOT/examples/rn-expo"
PLATFORM="${1:?usage: eas-ota-test.sh android|ios}"
export PATH="$ROOT/target/debug:$PATH"
[ "$PLATFORM" = android ] && export PATH="$JAVA_HOME/bin:$ANDROID_HOME/platform-tools:$PATH"
B=dev.argus.example.rn
OTA="$ROOT/.dev/eas-ota"; rm -rf "$OTA"; mkdir -p "$OTA"
NATIVE_SET="$(cat "$ROOT/.dev/$PLATFORM-set-id")"
cp "$APP/App.tsx" "$OTA/App.tsx.orig"
trap 'cp "$OTA/App.tsx.orig" "$APP/App.tsx"' EXIT
if [ "$PLATFORM" = android ]; then
  adb reverse tcp:8790 tcp:8790 >/dev/null
  run() { adb shell am force-stop $B; adb shell am start -n $B/.MainActivity --es ARGUS_SCENARIO "$1" >/dev/null 2>&1; sleep "${2:-12}"; }
  stop() { adb shell am force-stop $B; }
else
  run() { xcrun simctl terminate booted $B 2>/dev/null || true; SIMCTL_CHILD_ARGUS_SCENARIO="$1" xcrun simctl launch booted $B >/dev/null; sleep "${2:-12}"; }
  stop() { xcrun simctl terminate booted $B 2>/dev/null || true; }
fi
eas() { (cd "$APP" && npx eas-cli "$@"); }
line() { grep -n "JSON.parse('{not json')" "$APP/App.tsx" | head -1 | cut -d: -f1; }
: > "$OTA/expected.tsv"
field() { python3 -c "
import json,sys
raw=open(sys.argv[1]).read(); data=json.loads(raw[raw.index('['):raw.rindex(']')+1])
print(next(u for u in data if u['platform']==sys.argv[2])[sys.argv[3]])" "$1" "$PLATFORM" "$2"; }

publish_update() {  # $1 = step, $2 = lines to prepend
  python3 - "$APP/App.tsx" "$OTA/App.tsx.orig" "$2" "$1" <<'PY'
import sys
dst, orig, n, step = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4]
open(dst, "w").write("".join(f"// {step}: line shift {i + 1}\n" for i in range(n)) + open(orig).read())
PY
  local set; set="$(cd "$APP" && npx argus-build new-id --prefix "$PLATFORM-1.0.0-1-eas-$1")"
  (cd "$APP" && ARGUS_ARTIFACT_SET_ID_ANDROID="$set" ARGUS_ARTIFACT_SET_ID_IOS="$set" npx expo export --platform "$PLATFORM" --dump-sourcemap --output-dir "$OTA/$1" > "$OTA/$1-export.log" 2>&1) || { tail -20 "$OTA/$1-export.log"; exit 1; }
  # Publish exactly the bytes that were exported (and whose map goes to Argus): no second bundling.
  eas update --branch main --platform "$PLATFORM" --skip-bundler --input-dir "$OTA/$1" --message "argus ota test: $1" --non-interactive --json > "$OTA/$1-eas.json" 2> "$OTA/$1-eas.err" || { tail -15 "$OTA/$1-eas.err"; exit 1; }
  local update group; update="$(field "$OTA/$1-eas.json" id)"; group="$(field "$OTA/$1-eas.json" group)"
  (cd "$APP" && npx argus-build upload expo-export --dir "$OTA/$1" --platform "$PLATFORM" "--$PLATFORM-set-id" "$set" "--$PLATFORM-update-id" "$update" \
      "--$PLATFORM-parent-set-id" "$NATIVE_SET" --release 'argus-rn-example@1.0.0+1' --runtime-version 1.0.0 2>&1 | grep -E "status=|warning" || true)
  echo "$set $update $group $(line)" > "$OTA/$1.meta"
  printf '%s\t%s\t%s\t%s\n' "$1" "$set" "$(line)" "$update" >> "$OTA/expected.tsv"
  echo "   published $1: EAS update $update (group $group)"
}

echo "== embedded bundle"
printf '%s\t%s\t%s\t%s\n' embedded "$NATIVE_SET" "$(line)" "" >> "$OTA/expected.tsv"
run idle 22; run handled 12

echo "== EAS update 1"
publish_update ota1 3
run idle 25; run handled 12
run native 8; run idle 12

echo "== EAS update 2"
publish_update ota2 8
run idle 25; run handled 12

echo "== rollback: republish update 1 through EAS"
read -r SET1 _ GROUP1 LINE1 < "$OTA/ota1.meta"
eas update:republish --group "$GROUP1" --platform "$PLATFORM" --message "argus ota test: rollback to ota1" --non-interactive --json > "$OTA/rollback-eas.json" 2> "$OTA/rollback-eas.err" || { tail -15 "$OTA/rollback-eas.err"; exit 1; }
ROLLBACK_ID="$(field "$OTA/rollback-eas.json" id)"
printf '%s\t%s\t%s\t%s\n' rollback "$SET1" "$LINE1" "$ROLLBACK_ID" >> "$OTA/expected.tsv"
echo "   republished as EAS update $ROLLBACK_ID"
run idle 25; run handled 12
stop; sleep 4
python3 "$ROOT/scripts/ota-check.py" "$OTA/expected.tsv"
