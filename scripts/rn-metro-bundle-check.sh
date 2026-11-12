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
node - "$OUT" <<'JS'
const fs = require('node:fs'), path = require('node:path');
const out = process.argv[2];
const find = (dir, test, acc = []) => {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) find(p, test, acc); else if (test(e.name)) acc.push(p);
  }
  return acc;
};
let failed = false;
const check = (ok, what) => { console.log(`${ok ? 'ok  ' : 'FAIL'} ${what}`); if (!ok) failed = true; };
for (const platform of ['ios', 'android']) {
  const dir = path.join(out, platform);
  const bundle = find(dir, (n) => /\.(js|hbc)$/.test(n) && !n.endsWith('.map')).map((p) => fs.readFileSync(p, 'utf8')).join('\n');
  const sources = find(dir, (n) => n.endsWith('.map')).flatMap((p) => JSON.parse(fs.readFileSync(p, 'utf8')).sources ?? []);
  const has = (re) => sources.some((s) => re.test(s));
  // The SDK itself came from the tarball's CJS build (the `react-native` export condition).
  check(has(/node_modules\/@getargus\/react-native\/dist\/chunk-[^/]+\.cjs$/), `${platform}: SDK resolved to its CJS chunk`);
  check(!has(/node_modules\/@getargus\/react-native\/dist\/[^/]+\.js$/), `${platform}: no second (ESM) copy of the SDK`);
  // Each optional package is in the module graph …
  check(has(/node_modules\/@getargus\/expo\/(src|build)\/index\.[jt]s$/), `${platform}: @getargus/expo bundled (native bridge)`);
  check(has(/node_modules\/expo-sqlite\/build\/index\.js$/), `${platform}: expo-sqlite bundled (durable queue)`);
  check(has(/node_modules\/react-native\/Libraries\/AppState\/AppState\.js$/), `${platform}: react-native AppState bundled`);
  // … and no require of them was left for the runtime to resolve by name (that is what fails on device).
  const byName = bundle.match(/\b(?:__require|require)\s*\(\s*["'](?:@getargus\/expo|expo-sqlite|react-native)["']\s*\)/g) ?? [];
  check(byName.length === 0, `${platform}: no by-name require left in the bundle${byName.length ? ` (${[...new Set(byName)].join(', ')})` : ''}`);
  // The three loaders of src/optional.ts each call Metro's require with a dependency-map slot.
  for (const fn of ['loadNativeModule', 'loadExpoSqlite', 'loadReactNative']) {
    const at = bundle.indexOf(`function ${fn}()`);
    const body = at === -1 ? '' : bundle.slice(at, at + 400);
    check(/return\s+[\w$]+\(\s*_dependencyMap\[\d+\]/.test(body), `${platform}: ${fn}() requires through the dependency map`);
  }
}
process.exit(failed ? 1 : 0);
JS
echo "metro bundle check passed"
