#!/usr/bin/env bash
# Builds examples/rn-expo for the iOS simulator in Release and installs it on SIM_UDID (default:
# the booted simulator). The build uploads its own symbols (ADR 0020): the @getargus/expo Xcode
# phase gives the build a NEW artifact set id, writes it into the built Info.plist and uploads the
# dSYM + main.jsbundle + Hermes-composed map with ARGUS_URL / ARGUS_UPLOAD_KEY from this
# environment. ARGUS_SYMBOL_UPLOAD=required here: a build whose symbols did not reach Argus fails.
# Env: EXPO_PUBLIC_ARGUS_DSN, ARGUS_URL, ARGUS_UPLOAD_KEY (see examples/rn-expo/README.md).
# Optional: ARGUS_RUST_CORE=1 builds with the Rust mobile core; SIM_UDID; XCODE_JOBS (default 4).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT/examples/rn-expo"
mkdir -p "$ROOT/.dev"
export ARGUS_SYMBOL_UPLOAD="${ARGUS_SYMBOL_UPLOAD:-required}"
npx expo prebuild --platform ios --no-install >/dev/null
# Every time, not only for a new checkout: pod install is what applies a changed `rustCore` switch
# of the @getargus/expo config plugin (ARGUS_RUST_CORE=1 links the Rust mobile core, ADR 0009).
(cd ios && pod install >/dev/null)
DEST="platform=iOS Simulator,id=${SIM_UDID:?set SIM_UDID to the simulator to build for}"
(cd ios && xcodebuild -workspace ArgusRNExample.xcworkspace -scheme ArgusRNExample -configuration Release -sdk iphonesimulator \
  -destination "$DEST" -derivedDataPath build -jobs "${XCODE_JOBS:-4}" ONLY_ACTIVE_ARCH=YES build > "$ROOT/.dev/xcodebuild.log" 2>&1) \
  || { grep -E "error:|\[@getargus" "$ROOT/.dev/xcodebuild.log" | head -20; exit 1; }
grep -E "^\[@getargus|argus-build" "$ROOT/.dev/xcodebuild.log" | grep -v "^ *$" | tail -8 || true
APP=ios/build/Build/Products/Release-iphonesimulator/ArgusRNExample.app
SET="$(/usr/libexec/PlistBuddy -c 'Print :ArgusArtifactSetId' "$APP/Info.plist")"
[ -n "$SET" ] || { echo "the build carries no artifact set id"; exit 1; }
echo "$SET" > "$ROOT/.dev/ios-set-id"
xcrun simctl bootstatus "$SIM_UDID" -b >/dev/null
xcrun simctl uninstall "$SIM_UDID" dev.argus.example.rn 2>/dev/null || true
xcrun simctl install "$SIM_UDID" "$APP"
echo "installed $SET (rust core: $(/usr/libexec/PlistBuddy -c 'Print :ArgusRustCoreEnabled' "$APP/Info.plist" 2>/dev/null || echo false))"
