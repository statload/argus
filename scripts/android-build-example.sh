#!/usr/bin/env bash
# Builds examples/rn-expo for Android in Release (R8 on) and installs the APK on the device /
# emulator on adb (ANDROID_SERIAL when several are attached). The build uploads its own symbols
# (ADR 0020): the @getargus/expo Gradle task gives the variant a NEW artifact set id (merged into
# the manifest) and `argusUploadRelease` uploads mapping.txt, the Hermes-composed map + bundle and
# the native libraries that carry DWARF / a symbol table (incl. the unstripped libcrashlab.so).
# ARGUS_SYMBOL_UPLOAD=required here: a build whose symbols did not reach Argus fails.
# Needs JAVA_HOME (JDK 17), ANDROID_HOME, adb, and EXPO_PUBLIC_ARGUS_DSN, ARGUS_URL, ARGUS_UPLOAD_KEY.
# The device reaches a local Argus through `adb reverse`, so the DSN can stay on 127.0.0.1.
# Optional: ARGUS_RUST_CORE=1 builds with the Rust mobile core (ADR 0009); GRADLE_WORKERS (default 4).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="$JAVA_HOME/bin:$ANDROID_HOME/platform-tools:$PATH"
export ARGUS_SYMBOL_UPLOAD="${ARGUS_SYMBOL_UPLOAD:-required}"
cd "$ROOT/examples/rn-expo"
mkdir -p "$ROOT/.dev"
npx expo prebuild --platform android --no-install >/dev/null
(cd android && ./gradlew assembleRelease --console=plain --max-workers="${GRADLE_WORKERS:-4}" > "$ROOT/.dev/gradle.log" 2>&1) \
  || { grep -E "^e: |error:|What went wrong|\[@getargus" -A4 "$ROOT/.dev/gradle.log" | head -30; exit 1; }
grep -E "\[@getargus|argus" "$ROOT/.dev/gradle.log" | grep -i -E "upload|set id|artifact" | tail -6 || true
SET="$(python3 -c "import json;print(json.load(open('.argus/builds/android.json')).get('artifact_set_id') or '')" 2>/dev/null || true)"
echo "$SET" > "$ROOT/.dev/android-set-id"
PORT="$(python3 -c "import os,urllib.parse;print(urllib.parse.urlparse(os.environ['ARGUS_URL']).port or 80)")"
adb reverse "tcp:$PORT" "tcp:$PORT" >/dev/null
# When the DSN points at the matrix's test proxy, reach that port too.
DSN_PORT="$(python3 -c "import os,urllib.parse;print(urllib.parse.urlparse(os.environ['EXPO_PUBLIC_ARGUS_DSN']).port or 80)")"
[ "$DSN_PORT" = "$PORT" ] || adb reverse "tcp:$DSN_PORT" "tcp:$DSN_PORT" >/dev/null
adb uninstall dev.argus.example.rn >/dev/null 2>&1 || true
# A phone's Play Protect holds an unknown APK until its dialog is answered: answered for this app only.
python3 "$ROOT/scripts/android-play-protect.py" "$(adb get-serialno)" --seconds 300 &
WATCH=$!
adb install -r android/app/build/outputs/apk/release/app-release.apk | tail -1
kill "$WATCH" 2>/dev/null || true
wait "$WATCH" 2>/dev/null || true
echo "installed ${SET:-<set id: see .argus/builds/android.json>} (API $(adb shell getprop ro.build.version.sdk | tr -d '\r'))"
