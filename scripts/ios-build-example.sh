#!/usr/bin/env bash
# Builds examples/rn-expo for the iOS simulator in Release with a NEW artifact set id, uploads the
# build's dSYMs + Hermes-composed source map, and installs the app on the booted simulator.
# Env: EXPO_PUBLIC_ARGUS_DSN, ARGUS_URL, ARGUS_UPLOAD_KEY, ARGUS_BIN (see examples/rn-expo/README.md).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT/examples/rn-expo"
export ARGUS_ARTIFACT_SET_ID_IOS="$(npx argus-build new-id --prefix ios-1.0.0-1)"
echo "$ARGUS_ARTIFACT_SET_ID_IOS" > "$ROOT/.dev/ios-set-id"
npx expo prebuild --platform ios --no-install >/dev/null
[ -d ios/ArgusRNExample.xcworkspace ] || (cd ios && pod install >/dev/null)
grep -q SOURCEMAP_FILE ios/.xcode.env.local 2>/dev/null || echo "export SOURCEMAP_FILE=\"$PWD/ios/build/main.jsbundle.map\"" >> ios/.xcode.env.local
(cd ios && xcodebuild -workspace ArgusRNExample.xcworkspace -scheme ArgusRNExample -configuration Release -sdk iphonesimulator \
  -destination "platform=iOS Simulator,name=${SIM_NAME:-iPhone 17 Pro}" -derivedDataPath build ONLY_ACTIVE_ARCH=YES build > "$ROOT/.dev/xcodebuild.log" 2>&1) \
  || { grep -E "error:" "$ROOT/.dev/xcodebuild.log" | head -20; exit 1; }
APP=ios/build/Build/Products/Release-iphonesimulator/ArgusRNExample.app
[ "$(/usr/libexec/PlistBuddy -c 'Print :ArgusArtifactSetId' "$APP/Info.plist")" = "$ARGUS_ARTIFACT_SET_ID_IOS" ] || { echo "Info.plist does not carry the new artifact set id"; exit 1; }
[ "$(strings "$APP/main.jsbundle" | grep -c "$ARGUS_ARTIFACT_SET_ID_IOS")" -ge 1 ] || { echo "bundle does not carry the new artifact set id"; exit 1; }
npx argus-build upload ios --set-id "$ARGUS_ARTIFACT_SET_ID_IOS" --dir ios/build --release 'argus-rn-example@1.0.0+1' --native-release 1.0.0 --native-build 1 2>&1 | grep -E "status=|warning" || true
xcrun simctl bootstatus "${SIM_NAME:-iPhone 17 Pro}" -b >/dev/null
xcrun simctl uninstall booted dev.argus.example.rn 2>/dev/null || true
xcrun simctl install booted "$APP"
echo "installed $ARGUS_ARTIFACT_SET_ID_IOS"
