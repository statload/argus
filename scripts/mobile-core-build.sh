#!/usr/bin/env bash
# Builds the Rust mobile core (crates/mobile-core, ADR 0009) into the artefacts that ship inside
# @getargus/expo:
#
#   packages/expo-observability/native-core/ios/ArgusCore.xcframework     static lib: device arm64, simulator arm64 + x86_64
#   packages/expo-observability/native-core/android/jniLibs/<abi>/libargus_core.so     arm64-v8a, armeabi-v7a, x86_64
#   packages/expo-observability/native-core/manifest.json                 sizes, sha256, source hash, toolchain
#
# Usage: scripts/mobile-core-build.sh [ios] [android]        (default: both)
#
# Needs: rustup (the toolchain comes from rust-toolchain.toml; targets and llvm-tools are added
# here), Node; for iOS Xcode command line tools; for Android NDK 27.1.12297006 (under
# $ANDROID_HOME/ndk or ~/Library/Android/sdk/ndk, or ANDROID_NDK_HOME). An app that consumes
# @getargus/expo needs none of this: the binaries are in the npm package.
#
# Reproducible: fixed profile (`[profile.mobile]`), `--locked`, one codegen unit, and source
# paths remapped so that no build directory ends up in the binary.
set -euo pipefail
# Symbol lists are compared as sorted text: the order must not depend on the machine's locale
# (a UTF-8 locale sorts `argus_…` before `Java_…`, the C locale after).
export LC_ALL=C

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"

CRATE="$ROOT/crates/mobile-core"
OUT="$ROOT/packages/expo-observability/native-core"
WORK="$ROOT/target/mobile-core"
ANDROID_MIN_API="${ARGUS_ANDROID_MIN_API:-24}"   # Expo SDK 57 / React Native 0.86 minSdkVersion
ANDROID_NDK_VERSION="${ARGUS_ANDROID_NDK_VERSION:-27.1.12297006}"
export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-16.4}"  # = the podspec's platform

want_ios=0; want_android=0
for arg in "$@"; do
  case "$arg" in
    ios) want_ios=1 ;;
    android) want_android=1 ;;
    *) echo "usage: $0 [ios] [android]" >&2; exit 2 ;;
  esac
done
if [ "$want_ios" = 0 ] && [ "$want_android" = 0 ]; then want_ios=1; want_android=1; fi

CARGO_HOME_DIR="${CARGO_HOME:-$HOME/.cargo}"
REMAP="--remap-path-prefix=$CARGO_HOME_DIR=/cargo --remap-path-prefix=$ROOT=/argus"

build() { # target crate-type [extra rustflags]
  local target="$1" kind="$2" extra="${3:-}"
  rustup target add "$target" >/dev/null 2>&1
  RUSTFLAGS="$REMAP $extra" cargo rustc -p argus-mobile-core --profile mobile --locked --target "$target" --crate-type "$kind"
}

# ------------------------------------------------------------------ Android

if [ "$want_android" = 1 ]; then
  # One NDK version for everybody: its linker is part of what the bytes of the .so depend on.
  SDK="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
  NDK="${ANDROID_NDK_HOME:-$SDK/ndk/$ANDROID_NDK_VERSION}"
  [ -d "$NDK" ] || { echo "Android NDK $ANDROID_NDK_VERSION not found at $NDK: install it with  sdkmanager 'ndk;$ANDROID_NDK_VERSION'  or set ANDROID_NDK_HOME" >&2; exit 1; }
  TOOLCHAIN="$(ls -d "$NDK"/toolchains/llvm/prebuilt/* | head -1)/bin"
  echo "== Android (NDK $(basename "$NDK"), API $ANDROID_MIN_API)"
  rm -rf "$OUT/android"
  # abi : rust target : clang triple
  for row in "arm64-v8a:aarch64-linux-android:aarch64-linux-android" "armeabi-v7a:armv7-linux-androideabi:armv7a-linux-androideabi" "x86_64:x86_64-linux-android:x86_64-linux-android"; do
    IFS=: read -r abi target clang <<<"$row"
    var="CARGO_TARGET_$(echo "$target" | tr 'a-z-' 'A-Z_')_LINKER"
    export "$var=$TOOLCHAIN/${clang}${ANDROID_MIN_API}-clang"
    # 16 KiB pages: required on devices with a 16 KiB kernel page size (Android 15+), harmless on 4 KiB.
    build "$target" cdylib "-C link-arg=-Wl,-z,max-page-size=16384"
    so="$OUT/android/jniLibs/$abi/libargus_core.so"
    mkdir -p "$(dirname "$so")"
    cp "target/$target/mobile/libargus_core.so" "$so"
    # A shared library hides everything but its exports: exactly the C ABI and the JNI shim.
    exported="$("$TOOLCHAIN/llvm-nm" -D --defined-only "$so" | awk '{print $3}' | sort | tr '\n' ' ')"
    expected="Java_dev_argus_observability_core_NativeCore_nativeAbiVersion Java_dev_argus_observability_core_NativeCore_nativeCall Java_dev_argus_observability_core_NativeCore_nativeClose Java_dev_argus_observability_core_NativeCore_nativeInvoke Java_dev_argus_observability_core_NativeCore_nativeOpen argus_core_abi_version argus_core_buffer_free argus_core_call argus_core_close argus_core_invoke argus_core_open "
    [ "$exported" = "$expected" ] || { echo "$abi: unexpected exports: $exported" >&2; exit 1; }
    if [ "$abi" != "armeabi-v7a" ]; then
      "$TOOLCHAIN/llvm-readelf" -lW "$so" | awk '$1 == "LOAD" && $NF != "0x4000" { bad = 1 } END { exit bad }' \
        || { echo "$abi: LOAD segments are not 16 KiB aligned" >&2; exit 1; }
    fi
  done
fi

# ---------------------------------------------------------------------- iOS

# A Rust `staticlib` is not fit to ship as it comes out of cargo:
#   * it carries the whole of compiler_builtins (hundreds of objects; Apple's libSystem provides
#     those routines) and the DWARF of the standard library — 6.4 MB per architecture;
#   * `rust_eh_personality` is a global symbol with a fixed name, so an app that links a second
#     Rust static library fails with "duplicate symbol".
# So the archive is rebuilt from the one LTO object: the personality routine gets a name of our
# own, every other symbol except the C ABI becomes local, and debug info is dropped.
slim_archive() { # in.a out.a
  local in="$1" out="$2" dir
  dir="$(mktemp -d "$WORK/slim.XXXXXX")"
  local member
  member="$(ar t "$in" | grep '^argus_core-.*\.o$')"
  [ "$(echo "$member" | wc -l | tr -d ' ')" = 1 ] || { echo "expected one LTO object in $in, found: $member" >&2; exit 1; }
  (cd "$dir" && ar x "$in" "$member" && mv "$member" argus_core.o)
  "$OBJCOPY" --redefine-sym _rust_eh_personality=_argus_core_rust_eh_personality "$dir/argus_core.o"
  xcrun nmedit -s "$WORK/keep.txt" "$dir/argus_core.o"
  strip -S "$dir/argus_core.o" 2>/dev/null
  rm -f "$out"
  # libtool, not ar: deterministic archive (no timestamps, no uid).
  xcrun libtool -static -D -o "$out" "$dir/argus_core.o" 2>/dev/null
  local globals
  globals="$(xcrun llvm-nm --extern-only --defined-only "$out" | awk 'NF == 3 {print $3}' | sort | tr '\n' ' ')"
  [ "$globals" = "$(sort "$WORK/keep.txt" | tr '\n' ' ')" ] || { echo "$out: unexpected global symbols: $globals" >&2; exit 1; }
}

if [ "$want_ios" = 1 ]; then
  command -v xcrun >/dev/null || { echo "iOS artefacts need the Xcode command line tools (clang, libtool, lipo, nmedit)" >&2; exit 1; }
  echo "== iOS (deployment target $IPHONEOS_DEPLOYMENT_TARGET)"
  rustup component add llvm-tools >/dev/null 2>&1
  OBJCOPY="$(ls "$(rustc --print sysroot)"/lib/rustlib/*/bin/llvm-objcopy | head -1)"
  [ -x "$OBJCOPY" ] || { echo "llvm-objcopy not found (rustup component add llvm-tools)" >&2; exit 1; }
  rm -rf "$WORK" "$OUT/ios"
  mkdir -p "$WORK/host" "$OUT/ios"
  printf '_argus_core_abi_version\n_argus_core_buffer_free\n_argus_core_call\n_argus_core_close\n_argus_core_invoke\n_argus_core_open\n_argus_core_rust_eh_personality\n' > "$WORK/keep.txt"

  HOST="$(rustc -vV | sed -n 's/^host: //p')"
  for target in aarch64-apple-ios aarch64-apple-ios-sim x86_64-apple-ios; do
    build "$target" staticlib
    slim_archive "$ROOT/target/$target/mobile/libargus_core.a" "$WORK/$target.a"
  done
  # Every slice must link against its SDK with nothing but the system libraries.
  link_check() { # archive clang-target sdk
    xcrun clang -target "$2" -isysroot "$(xcrun --sdk "$3" --show-sdk-path)" -I "$CRATE/include" -Wl,-dead_strip "$CRATE/smoke/smoke.c" "$1" -o "$WORK/link-check"
  }
  link_check "$WORK/aarch64-apple-ios.a" "arm64-apple-ios$IPHONEOS_DEPLOYMENT_TARGET" iphoneos
  link_check "$WORK/aarch64-apple-ios-sim.a" "arm64-apple-ios$IPHONEOS_DEPLOYMENT_TARGET-simulator" iphonesimulator
  link_check "$WORK/x86_64-apple-ios.a" "x86_64-apple-ios$IPHONEOS_DEPLOYMENT_TARGET-simulator" iphonesimulator

  # The same sources, profile and post-processing on this Mac, so the result can be RUN: the C
  # header, the renamed personality routine (a contained panic unwinds through it) and the queue.
  ( unset IPHONEOS_DEPLOYMENT_TARGET; build "$HOST" staticlib )
  slim_archive "$ROOT/target/$HOST/mobile/libargus_core.a" "$WORK/host/libargus_core.a"
  env -u IPHONEOS_DEPLOYMENT_TARGET xcrun clang -I "$CRATE/include" -Wl,-dead_strip "$CRATE/smoke/smoke.c" "$WORK/host/libargus_core.a" -o "$WORK/host/smoke"
  SMOKE_DIR="$(mktemp -d "$WORK/smoke.XXXXXX")"
  "$WORK/host/smoke" "$SMOKE_DIR" 2>/dev/null

  # The XCFramework is assembled by hand: `xcodebuild -create-xcframework` writes the slices of
  # Info.plist in a different order from run to run, and the build has to be reproducible.
  X="$OUT/ios/ArgusCore.xcframework"
  for slice in ios-arm64 ios-arm64_x86_64-simulator; do
    mkdir -p "$X/$slice/Headers"
    # Headers/ArgusCoreFFI/{argus_core.h,module.modulemap}: `import ArgusCoreFFI` from Swift.
    cp -R "$CRATE/include/ArgusCoreFFI" "$X/$slice/Headers/ArgusCoreFFI"
  done
  cp "$WORK/aarch64-apple-ios.a" "$X/ios-arm64/libargus_core.a"
  lipo -create "$WORK/aarch64-apple-ios-sim.a" "$WORK/x86_64-apple-ios.a" -output "$X/ios-arm64_x86_64-simulator/libargus_core.a"
  cat > "$X/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>AvailableLibraries</key>
	<array>
		<dict>
			<key>BinaryPath</key>
			<string>libargus_core.a</string>
			<key>HeadersPath</key>
			<string>Headers</string>
			<key>LibraryIdentifier</key>
			<string>ios-arm64</string>
			<key>LibraryPath</key>
			<string>libargus_core.a</string>
			<key>SupportedArchitectures</key>
			<array>
				<string>arm64</string>
			</array>
			<key>SupportedPlatform</key>
			<string>ios</string>
		</dict>
		<dict>
			<key>BinaryPath</key>
			<string>libargus_core.a</string>
			<key>HeadersPath</key>
			<string>Headers</string>
			<key>LibraryIdentifier</key>
			<string>ios-arm64_x86_64-simulator</string>
			<key>LibraryPath</key>
			<string>libargus_core.a</string>
			<key>SupportedArchitectures</key>
			<array>
				<string>arm64</string>
				<string>x86_64</string>
			</array>
			<key>SupportedPlatform</key>
			<string>ios</string>
			<key>SupportedPlatformVariant</key>
			<string>simulator</string>
		</dict>
	</array>
	<key>CFBundlePackageType</key>
	<string>XFWK</string>
	<key>XCFrameworkFormatVersion</key>
	<string>1.0</string>
</dict>
</plist>
PLIST
  plutil -lint "$X/Info.plist" >/dev/null
fi

ARGUS_ANDROID_MIN_API="$ANDROID_MIN_API" ARGUS_ANDROID_NDK_VERSION="$ANDROID_NDK_VERSION" node "$ROOT/packages/expo-observability/scripts/native-core.js" write-manifest
node "$ROOT/packages/expo-observability/scripts/native-core.js" report
