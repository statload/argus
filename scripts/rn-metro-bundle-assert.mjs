#!/usr/bin/env node
// Assertions on the output of `expo export --dump-sourcemap --no-bytecode --no-minify` for ios and
// android (OUT/ios, OUT/android): the packed @getargus/react-native resolved to its CJS build and
// Metro bundled its optional packages (native bridge, AppState, SQLite queue) through the
// dependency map. The regression this guards: published 0.3.0 hid those requires behind a bundler
// shim Metro does not follow (`__require`), so on a device the SDK ran without them.
// Used by scripts/rn-metro-bundle-check.sh and scripts/sdk-release/clean-projects.mjs.
//
// Usage: node scripts/rn-metro-bundle-assert.mjs OUT
import fs from 'node:fs';
import path from 'node:path';

const out = process.argv[2];
if (!out) {
  console.error('usage: rn-metro-bundle-assert.mjs OUT');
  process.exit(2);
}
const find = (dir, test, acc = []) => {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) find(p, test, acc);
    else if (test(e.name)) acc.push(p);
  }
  return acc;
};
let failed = false;
const check = (ok, what) => {
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${what}`);
  if (!ok) failed = true;
};
for (const platform of ['ios', 'android']) {
  const dir = path.join(out, platform);
  if (!fs.existsSync(dir)) {
    check(false, `${platform}: no export in ${dir}`);
    continue;
  }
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
  check(has(/node_modules\/@getargus\/core\/dist\/index\.cjs$/) && !has(/node_modules\/@getargus\/core\/dist\/index\.js$/), `${platform}: exactly one @getargus/core (CJS) in the bundle`);
  // … and no require of them was left for the runtime to resolve by name (that is what fails on device).
  const byName = bundle.match(/\b(?:__require|require)\s*\(\s*["'](?:@getargus\/expo|expo-sqlite|react-native)["']\s*\)/g) ?? [];
  check(byName.length === 0, `${platform}: no by-name require left in the bundle${byName.length ? ` (${[...new Set(byName)].join(', ')})` : ''}`);
  // The three loaders of src/optional.ts each call Metro's require with a dependency-map slot.
  for (const fn of ['loadNativeModule', 'loadExpoSqlite', 'loadReactNative']) {
    const at = bundle.indexOf(`function ${fn}()`);
    const body = at === -1 ? '' : bundle.slice(at, at + 400);
    check(/return\s+[\w$]+\(\s*_dependencyMap\[\d+\]/.test(body), `${platform}: ${fn}() requires through the dependency map`);
  }
  // G5: the app's diagnostics screen pulls the SDK's own diagnosis into the bundle (it is not part of init).
  check(bundle.includes('argus.sdk-diagnostics') && bundle.includes('native_module_absent') && bundle.includes('queue_not_durable'), `${platform}: getDiagnostics() and its native-module / queue rules bundled`);
}
process.exit(failed ? 1 : 0);
