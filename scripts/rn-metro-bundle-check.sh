#!/usr/bin/env bash
# Regression test for the PACKED @getargus/react-native under a real Metro: bundles examples/rn-expo
# (installed from this checkout's tarballs by scripts/ios-setup-example.sh) with `expo export` and
# asserts that the SDK's optional packages were resolved by Metro — i.e. that the app gets the
# native bridge, AppState and the SQLite queue without passing any of them to `init`.
#
# Why a bundle and not a unit test: the defect this guards against (0.3.0 / 0.4.0) only exists in
# the built files — the optional `require`s sat behind a bundler shim that Metro does not follow.
# The example passes neither `native`, `sqlite` nor `runtime.appState`, so nothing here is injected.
#
# Usage: scripts/rn-metro-bundle-check.sh            (SKIP_SETUP=1 to reuse an installed example)
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
[ "${SKIP_SETUP:-}" = "1" ] || "$ROOT/scripts/ios-setup-example.sh" >/dev/null
OUT="$ROOT/.dev/metro-bundle-check"; rm -rf "$OUT"
cd "$ROOT/examples/rn-expo"
for platform in ios android; do
  # Plain JS (no Hermes bytecode, not minified) so the bundle can be read; the module graph is the
  # same one a release build uses.
  EXPO_PUBLIC_ARGUS_DSN="${EXPO_PUBLIC_ARGUS_DSN:-http://key@127.0.0.1:8790}" \
    npx expo export --platform "$platform" --no-bytecode --no-minify --dump-sourcemap --output-dir "$OUT/$platform" >"$OUT.$platform.log" 2>&1 \
    || { tail -30 "$OUT.$platform.log"; exit 1; }
done
node "$ROOT/scripts/rn-metro-bundle-assert.mjs" "$OUT"
echo "metro bundle check passed"
