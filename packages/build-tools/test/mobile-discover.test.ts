import { afterEach, describe, expect, it } from 'vitest';
import { discover } from '../src/setup/discover';
import { checkSymbolication } from '../src/setup/verify';
import { cleanup, tree } from './util';

const expoApp = (extra: Record<string, string> = {}, plugin = '"@getargus/expo"', scripts: Record<string, string> = { start: 'expo start' }): string =>
  tree({
    'package.json': JSON.stringify({
      name: 'm',
      main: 'expo-router/entry',
      scripts,
      dependencies: { expo: '57.0.0', 'react-native': '0.86.0', 'expo-router': '6.0.0', react: '19.2.0', '@getargus/expo': '0.5.0', '@getargus/react-native': '0.5.0' },
      devDependencies: { '@getargus/build-tools': '0.5.0' },
    }),
    'app.json': `{ "expo": { "name": "m", "plugins": [${plugin}] } }`,
    'metro.config.js': "const { withArgus } = require('@getargus/build-tools/metro');\nmodule.exports = withArgus(require('expo/metro-config').getDefaultConfig(__dirname));\n",
    'app/_layout.tsx': 'export default function L() { return null; }\n',
    ...extra,
  });

describe('discover: mobile symbol upload', () => {
  afterEach(cleanup);

  it('present when the plugin (uploadSymbols on) and build-tools are there; names the EAS hook and OTA step', () => {
    const dir = expoApp({}, '"@getargus/expo"', { start: 'expo start', 'eas-build-on-success': 'argus-build eas-build-hook', 'argus:update': 'argus-build eas-update --platform all --' });
    const au = discover({ dir }).apps[0]!.argus.artifactUpload;
    expect(au.state).toBe('present');
    expect(au.detail).toMatch(/every Release build gets its own artifact set id/);
    expect(au.detail).toMatch(/eas-build-on-success runs argus-build eas-build-hook/);
    expect(au.detail).toMatch(/OTA: argus-build eas-update/);
  });

  it('missing when uploadSymbols is false, or a committed native project lacks the build step', () => {
    const off = discover({ dir: expoApp({}, '["@getargus/expo", { "uploadSymbols": false }]') }).apps[0]!;
    expect(off.argus.artifactUpload.state).toBe('missing');
    expect(off.argus.artifactUpload.detail).toMatch(/uploadSymbols: false/);
    const stale = discover({ dir: expoApp({ 'android/app/build.gradle': 'apply plugin: "com.android.application"\n', 'ios/App.xcodeproj/project.pbxproj': '// no phase\n' }) }).apps[0]!;
    expect(stale.argus.artifactUpload.state).toBe('missing');
    expect(stale.argus.artifactUpload.detail).toMatch(/ios\/ exists without the Argus build phase.*argus\.gradle/);
    expect(stale.gaps.find((g) => g.id === 'artifacts')?.fix).toMatch(/setup --preset expo-router/);
  });
});

describe('verify --event: the artifact diagnosis report', () => {
  const report = {
    event_id: 'e-1',
    platform: 'ios',
    artifact_set_id: 'ios-1',
    symbolication_status: 'partial',
    lookups: [
      { kind: 'sourcemap', identity: { type: 'js_map', artifact_set_id: 'ios-1', file: '/x/App.app/main.jsbundle' }, at_processing: { resolution: 'missing' }, now: { reason: 'resolved', found: { name: 'main.jsbundle.map', artifact_set_id: 'ios-1' } } },
      {
        kind: 'native_symbols',
        identity: { type: 'macho_uuid', debug_id: 'aa', image: '/x/App.app/App', arch: 'arm64' },
        now: { reason: 'wrong_id', explanation: 'the binary’s symbols exist only for other builds', candidates: [{ name: 'App.app.dSYM/Contents/Resources/DWARF/App', debug_ids: ['bb'] }] },
        fix: 'Upload the files of the build that produced this crash',
      },
    ],
    reprocess: { waiting_on: ['debug:aa'], queued: false },
  };
  const fakeFetch = (async (url: string) => ({ status: url.includes('/events/e-1/symbolication') ? 200 : 404, json: async () => ({ data: report }) })) as unknown as typeof fetch;

  it('one result per identity: resolved (and late), rejected with the reason, candidates and fix', async () => {
    const r = await checkSymbolication({ url: 'http://a', readKey: 'k', project: 'demo', fetch: fakeFetch }, { event: 'e-1' });
    expect(r.map((x) => [x.status, x.title])).toEqual([
      ['pass', 'JS map  set ios-1  file main.jsbundle'],
      ['fail', 'dSYM UUID aa  (App, arm64)'],
      ['skip', 'waiting for artifacts'],
    ]);
    expect(r[0]!.detail).toMatch(/arrived after the event was processed/);
    expect(r[1]!.detail).toMatch(/^wrong_id: .*candidates: App\.app\.dSYM\/Contents\/Resources\/DWARF\/App \[bb\]/);
    expect(r[1]!.fix).toMatch(/build that produced this crash/);
    const missing = await checkSymbolication({ url: 'http://a', readKey: 'k', project: 'demo', fetch: fakeFetch }, { issue: '7' });
    expect(missing[0]!.status).toBe('fail');
  });
});
