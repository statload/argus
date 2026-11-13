#!/usr/bin/env bash
# G2 / G19, Expo part, as far as it goes without a native build: a CLEAN Expo Router app
# (examples/setup-expo-router, no Argus) → argus-build discover → setup (installs the SDKs packed
# from this checkout, adds the config plugin, wraps metro.config, inits in the root layout, adds
# an upload script) → second run changes nothing → real `expo export --dump-sourcemap` with
# artifact set ids → the ids are in both bundles → `argus-build upload expo-export --dry-run`
# lists bundle + map per platform (and a real upload when ARGUS_URL + ARGUS_UPLOAD_KEY are set)
# → `setup --undo` restores every file.
#
# Device-only, NOT covered here: the native module in a dev / release build (expo prebuild + Xcode /
# Gradle), a crash on a simulator or phone, and the symbolicated event on the server
# (scripts/ios-crash-matrix.sh, android-crash-matrix.sh do that for examples/rn-expo).
#
# Needs npm with registry access (Expo's own dependencies). Optional: ARGUS_URL + ARGUS_UPLOAD_KEY.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
RUN="$(date +%s)"
WORK="${SETUP_WORK:-$ROOT/.dev/setup-expo-$RUN}"
APP="$WORK/app"
BUILD="node $ROOT/packages/build-tools/bin/argus-build.cjs"
[ -e "$WORK/app" ] && { echo "$WORK exists; use a new SETUP_WORK"; exit 1; }
mkdir -p "$WORK/tgz"
fail() { echo "FAIL: $*"; exit 1; }

echo "== build and pack the SDKs from this checkout"
(cd "$ROOT" && pnpm --filter "./packages/*" build > "$WORK/sdk-build.log" 2>&1) || { tail -20 "$WORK/sdk-build.log"; fail "SDK build"; }
for p in sdk-core sdk-react-native build-tools; do (cd "$ROOT/packages/$p" && pnpm pack --pack-destination "$WORK/tgz" > /dev/null); done
# Its prepack refuses to pack without the prebuilt Rust core (scripts/mobile-core-build.sh). This run
# builds no native app, so the JS side and the config plugin are what is exercised: pack without it
# unless the core is there.
(cd "$ROOT/packages/expo-observability" && { pnpm pack --pack-destination "$WORK/tgz" > /dev/null 2>&1 || { echo "  (@getargus/expo packed without the prebuilt Rust core: no native build in this run)"; pnpm pack --ignore-scripts --pack-destination "$WORK/tgz" > /dev/null; }; })
ls "$WORK/tgz"

echo "== clean copy of examples/setup-expo-router"
rsync -a --exclude node_modules "$ROOT/examples/setup-expo-router/" "$APP/"
if grep -rq "getargus" "$APP"; then fail "the example is not clean"; fi
(cd "$APP" && npm install --no-audit --no-fund > "$WORK/npm-install.log" 2>&1) || { tail -20 "$WORK/npm-install.log"; fail "npm install"; }
rsync -a --exclude node_modules "$APP/" "$WORK/before/"

echo "== discover (before)"
(cd "$APP" && $BUILD discover > "$WORK/discover-before.txt" && $BUILD discover --json > "$WORK/discover-before.json")
python3 - "$WORK/discover-before.json" <<'PY'
import json, sys
a = json.load(open(sys.argv[1]))["apps"][0]
assert a["kind"] == "expo" and "expo-router" in a["roles"], a["kind"]
eps = {e["id"]: e["connected"] for e in a["entryPoints"]}
assert eps == {"expo:js": "no", "expo:native": "no"}, eps
print("  before:", eps, {v["package"]: (v["installed"], v["support"]["class"] if v["support"] else None) for v in a["versions"]})
PY

echo "== setup (non-interactive)"
(cd "$APP" && $BUILD setup --yes --packages-from "$WORK/tgz" > "$WORK/setup.log" 2>&1) || { cat "$WORK/setup.log"; fail "setup"; }
grep -E '^(created|modified|installed)' "$WORK/setup.log" | sed 's/^/  /'
(cd "$APP" && $BUILD setup --dry-run > "$WORK/setup-again.log")
grep -q '^Nothing to change' "$WORK/setup-again.log" || { cat "$WORK/setup-again.log"; fail "a second setup run would change something"; }
echo "  second run: nothing to change"
(cd "$APP" && $BUILD discover --json > "$WORK/discover-after.json")
python3 - "$WORK/discover-after.json" <<'PY'
import json, sys
a = json.load(open(sys.argv[1]))["apps"][0]
eps = {e["id"]: e["connected"] for e in a["entryPoints"]}
assert eps == {"expo:js": "yes", "expo:native": "yes"}, eps
assert a["build"]["metro"]["argusWrapped"], a["build"]["metro"]
assert a["argus"]["artifactUpload"]["state"] == "present", a["argus"]["artifactUpload"]
print("  after: ", eps, "; upload:", a["argus"]["artifactUpload"]["evidence"])
PY

echo "== expo export with artifact set ids"
export ARGUS_ARTIFACT_SET_ID_IOS="expo-ios-$RUN" ARGUS_ARTIFACT_SET_ID_ANDROID="expo-android-$RUN"
(cd "$APP" && EXPO_PUBLIC_ARGUS_DSN="https://ingest_example@argus.invalid" npx expo export --dump-sourcemap --platform ios --platform android > "$WORK/export.log" 2>&1) || { tail -30 "$WORK/export.log"; fail "expo export"; }
for p in ios android; do
  id="expo-$p-$RUN"
  grep -rlF "$id" "$APP/dist/_expo/static/js/$p" > /dev/null || fail "the $p artifact set id is not in the $p bundle"
done
echo "  both bundles carry their artifact set id"

echo "== upload (dry run)"
(cd "$APP" && $BUILD upload expo-export --dir dist --dry-run > "$WORK/upload-dry.log" 2>&1) || { cat "$WORK/upload-dry.log"; fail "upload --dry-run"; }
sed 's/^/  /' "$WORK/upload-dry.log" | head -20
if [ -n "${ARGUS_URL:-}" ] && [ -n "${ARGUS_UPLOAD_KEY:-}" ]; then
  (cd "$APP" && $BUILD upload expo-export --dir dist > "$WORK/upload.log" 2>&1) || { cat "$WORK/upload.log"; fail "upload expo-export"; }
  echo "  uploaded to $ARGUS_URL"
fi

echo "== undo"
$BUILD setup --undo --dir "$APP" > "$WORK/undo.log"
sed 's/^/  /' "$WORK/undo.log"
if ! diff -r -x node_modules -x dist -x .expo -x .argus "$WORK/before" "$APP" > "$WORK/undo.diff"; then cat "$WORK/undo.diff"; fail "undo did not restore the app"; fi
echo "  every file setup touched is back as it was"
echo "PASS ($WORK)"
