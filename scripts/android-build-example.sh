#!/usr/bin/env bash
# Builds examples/rn-expo for Android in Release (R8 on) with a NEW artifact set id, uploads the
# build's R8 mapping + Hermes-composed source map and installs the APK on the connected
# device/emulator. Needs JAVA_HOME (JDK 17), ANDROID_HOME, adb, and the Argus env
# (EXPO_PUBLIC_ARGUS_DSN, ARGUS_URL, ARGUS_UPLOAD_KEY, ARGUS_BIN). The device reaches a local
# Argus through `adb reverse`, so the DSN can stay on 127.0.0.1.
# Optional: ARGUS_RUST_CORE=1 builds with the Rust mobile core (ADR 0009); EXPO_PUBLIC_ARGUS_BEFORE_SEND=0
# leaves the example's beforeSend hook out, so that native code queues crash reports itself.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="$JAVA_HOME/bin:$ANDROID_HOME/platform-tools:$PATH"
cd "$ROOT/examples/rn-expo"
export ARGUS_ARTIFACT_SET_ID_ANDROID="$(npx argus-build new-id --prefix android-1.0.0-1)"
echo "$ARGUS_ARTIFACT_SET_ID_ANDROID" > "$ROOT/.dev/android-set-id"
npx expo prebuild --platform android --no-install >/dev/null
(cd android && ./gradlew assembleRelease --console=plain -q > "$ROOT/.dev/gradle.log" 2>&1) || { grep -E "^e: |error:|What went wrong" -A4 "$ROOT/.dev/gradle.log" | head -30; exit 1; }
grep -q "$ARGUS_ARTIFACT_SET_ID_ANDROID" android/app/src/main/AndroidManifest.xml || { echo "manifest does not carry the new artifact set id"; exit 1; }
npx argus-build upload android --set-id "$ARGUS_ARTIFACT_SET_ID_ANDROID" --dir android/app/build --release 'argus-rn-example@1.0.0+1' --native-release 1.0.0 --native-build 1 2>&1 | grep -E "status=|warning" || true
# The app's own native library, unstripped (DWARF + the same GNU build id as the stripped copy in
# the APK). Native symbols resolve by build id project-wide, so they go into their own set.
SO="$(find android/app/build/intermediates/merged_native_libs/release -name libcrashlab.so | head -1)"
[ -n "$SO" ] && "${ARGUS_BIN:-argus}" artifacts upload --set-id "$ARGUS_ARTIFACT_SET_ID_ANDROID-native" --platform android --release 'argus-rn-example@1.0.0+1' "$SO" | grep -E "status=" || true
PORT="$(python3 -c "import os,urllib.parse;print(urllib.parse.urlparse(os.environ['ARGUS_URL']).port or 80)")"
adb reverse "tcp:$PORT" "tcp:$PORT" >/dev/null
# When the DSN points at a test proxy (scripts/android-ack-loss-test.sh), reach that port too.
DSN_PORT="$(python3 -c "import os,urllib.parse;print(urllib.parse.urlparse(os.environ['EXPO_PUBLIC_ARGUS_DSN']).port or 80)")"
[ "$DSN_PORT" = "$PORT" ] || adb reverse "tcp:$DSN_PORT" "tcp:$DSN_PORT" >/dev/null
adb uninstall dev.argus.example.rn >/dev/null 2>&1 || true
adb install -r android/app/build/outputs/apk/release/app-release.apk | tail -1
echo "installed $ARGUS_ARTIFACT_SET_ID_ANDROID (API $(adb shell getprop ro.build.version.sdk | tr -d '\r'))"
