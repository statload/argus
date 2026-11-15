import { chmodSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { main } from '../src/cli';
import { resolve as resolvePath } from 'node:path';
import { hermesStrings } from '../src/hermes';
import { bundleCarries, checkMobileBuild, dsnsInBundle, knownFrame, openCheckPage, pipelineKey, proofHosts, proveRelease, routeNonceLimit, renderProof, type ReleaseProofReport } from '../src/setup/release-proof';
import { VERIFY_MARKERS, verifyClient, verifyRoute } from '../src/setup/templates';
import { fakeReleaseArgus, fakeSplit, fakeVerifyApp, type ReleaseScenario } from './fake-server';
import { cleanup, tree } from './util';

const FIXTURES = resolvePath(__dirname, '../../../fixtures');
const RELEASE = 'shop@1.4.0';
const INGEST = 'argus_pk_goodgoodgoodgood';
const ROUTE = 'app/api/argus-verify/route.ts';
const CLIENT = 'app/argus-verify/verify-client.tsx';

const stops: (() => Promise<void>)[] = [];
afterEach(async () => {
  for (const s of stops.splice(0)) await s();
  cleanup();
});

const lineOf = (text: string, marker: string): number => text.split('\n').findIndex((l) => l.includes(marker)) + 1;
const ROUTE_LINE = lineOf(verifyRoute(true), VERIFY_MARKERS.server);
const CLIENT_LINE = lineOf(verifyClient(), VERIFY_MARKERS.browser);

const nextApp = (): string => tree({ 'package.json': '{"name":"shop","dependencies":{"next":"15.5.0"}}', [ROUTE]: verifyRoute(true), [CLIENT]: verifyClient(), 'app/argus-verify/page.tsx': '// page\n' });

const part = (id: string, status: string, extra: Record<string, unknown> = {}) => ({ id, status, since: status === 'missing' ? '2026-11-14T11:58:00Z' : null, reason: null, fix: null, evidence: {}, ...extra });
const monitoring = (apps: { platform: string; state: string; summary?: string; parts?: unknown[] }[]) => ({
  schema: 'argus.release_monitoring',
  schema_version: 1,
  release: RELEASE,
  apps: apps.map((a) => ({ environment: null, since: '2026-11-14T11:58:00Z', live_since: '2026-11-14T11:50:00Z', summary: a.summary ?? `release ${RELEASE} is ${a.state}`, parts: a.parts ?? [], ...a })),
});
const PROVEN = (platform = 'node') => monitoring([{ platform, state: 'proven', parts: ['events', 'sdk_health', 'symbols', 'canary'].map((id) => part(id, 'proven')) }]);
const atMarker = (platform: string) => ({ top_frame: platform === 'web' ? { file: CLIENT, line: CLIENT_LINE, function: 'VerifyClient', in_app: true } : { file: ROUTE, line: ROUTE_LINE, function: 'GET', in_app: true } });

async function setup(sc: ReleaseScenario, app: { verify?: boolean; sdk?: boolean; nonceLimit?: number; path?: string } = {}) {
  const argus = fakeReleaseArgus({ arrival: (p) => atMarker(p), monitoring: [PROVEN()], ...sc });
  const url = await argus.start();
  stops.push(argus.stop);
  const web = fakeVerifyApp(argus, app);
  const appUrl = await web.start();
  stops.push(web.stop);
  return { argus, url, appUrl, app: web, dsn: `http://${INGEST}@${new URL(url).host}` };
}

async function run(args: string[], env: Record<string, string> = { ARGUS_API_KEY: 'argus_rk_read' }, cwd = tree({})): Promise<{ code: number; text: string; report: ReleaseProofReport }> {
  const json: string[] = [];
  const code = await main([...args, '--json'], { out: (t) => json.push(t), err: () => {}, env, cwd });
  const report = JSON.parse(json[0]!) as ReleaseProofReport;
  return { code, text: renderProof(report), report };
}

const byId = (r: ReleaseProofReport, id: string) => r.results.find((x) => x.id === id) ?? expect.fail(`no ${id} in ${r.results.map((x) => `${x.id}=${x.status}`).join(', ')}`);

describe('argus-build verify --release: web / node through the deployed app', () => {
  it('proven: a registered canary goes through the real route, arrives in the canary issue at the marker line; nothing of its own is stored', async () => {
    const s = await setup({ lagPolls: 2 });
    const dir = nextApp();
    const { code, report, text } = await run(['verify', '--release', RELEASE, '--dir', dir, '--dsn', s.dsn, '--app-url', s.appUrl, '--timeout', '10']);
    expect(code).toBe(0);
    expect(report.schema).toBe('argus.release_proof');
    expect(report.verdict.status).toBe('proven');
    for (const id of ['dsn', 'read-key', 'ingest-key', 'node:canary', 'node:route', 'node:arrived', 'node:grouping', 'node:release', 'node:symbols', 'monitoring:node']) expect(byId(report, id).status, id).toBe('pass');
    expect(byId(report, 'node:symbols').detail).toContain(`${ROUTE}:${ROUTE_LINE} GET`);
    expect(byId(report, 'monitoring:node').detail).toContain('proven');
    // The token is the nonce the route received, unchanged by its sanitising.
    const canary = [...s.argus.canaries.values()][0]!;
    expect(s.app.nonces).toContain(canary.token);
    expect(canary).toMatchObject({ release: RELEASE, platform: 'node' });
    expect(report.canaries).toEqual([{ platform: 'node', id: canary.id, expires_at: canary.expires_at }]);
    // No test event of its own: the only POST /v1/events is the probe that stores nothing.
    expect(s.argus.requests.filter((r) => r.url === '/v1/events' && r.method === 'POST').every((r) => r.probe)).toBe(true);
    expect(text).toContain('PROVEN');
    expect(JSON.stringify(report)).not.toContain(INGEST);
  });

  it('canary never arrives (the SDK is off in the running app): exit 1, names the missing part and what to do', async () => {
    const s = await setup({}, { sdk: false });
    const t0 = Date.now();
    const { code, report, text } = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl, '--timeout', '1']);
    expect(code).toBe(1);
    expect(Date.now() - t0).toBeLessThan(10_000);
    const a = byId(report, 'node:arrived');
    expect(a.status).toBe('fail');
    expect(a.detail).toContain('no error carrying the canary token was stored within 1 s');
    expect(a.cause).toContain('ARGUS_DSN unset');
    expect(a.fix).toContain('set ARGUS_DSN where the app runs');
    expect(report.verdict.missing.map((m) => m.id)).toContain('node:arrived');
    expect(text).toContain('what is missing:');
    expect(text).toContain('NOT PROVEN');
  });

  it('the check route answers 404 (ARGUS_VERIFY not set): the route is named, the canary is not waited for', async () => {
    const s = await setup({}, { verify: false });
    const { code, report } = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl, '--timeout', '5']);
    expect(code).toBe(1);
    expect(byId(report, 'node:route').fix).toContain('ARGUS_VERIFY=1');
    expect(report.results.find((r) => r.id === 'node:arrived')).toBeUndefined();
  });

  it('wrong grouping: the error became a normal issue', async () => {
    const s = await setup({ arrival: (p) => ({ ...atMarker(p), canary_issue: false, grouping: 'fingerprint', issue_id: 'is-real-7' }) });
    const { code, report } = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl]);
    expect(code).toBe(1);
    const g = byId(report, 'node:grouping');
    expect(g.status).toBe('fail');
    expect(g.detail).toBe('the error was grouped as "fingerprint" into issue is-real-7');
    expect(g.cause).toContain('treated like a real error');
  });

  it('wrong top frame: resolved, but not to the marker line', async () => {
    const s = await setup({ arrival: () => ({ top_frame: { file: 'app/page.tsx', line: 3 }, symbolication_status: 'resolved' }) });
    const { code, report } = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl]);
    expect(code).toBe(1);
    const f = byId(report, 'node:symbols');
    expect(f.detail).toBe(`expected ${ROUTE}:${ROUTE_LINE}; top frame app/page.tsx:3`);
    expect(f.fix).toContain('argus-build verify --event');
  });

  it('artifacts missing: no source maps for this build', async () => {
    const s = await setup({ arrival: () => ({ top_frame: { file: '.next/server/app/api/argus-verify/route.js', line: 1 }, symbolication_status: 'missing_artifact' }) });
    const { code, report } = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl]);
    expect(code).toBe(1);
    const f = byId(report, 'node:symbols');
    expect(f.cause).toBe('no source maps were uploaded for this build, so the error shows minified code');
    expect(f.fix).toContain('ARGUS_UPLOAD_KEY');
    // No build identity at all is its own cause.
    const t = await setup({ arrival: () => ({ top_frame: null, artifact_set_id: null, symbolication_status: 'not_needed' }) });
    const r2 = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', t.dsn, '--app-url', t.appUrl]);
    expect(byId(r2.report, 'node:symbols').cause).toContain('no build identity');
  });

  it('release mismatch: the deployed app is another build', async () => {
    const s = await setup({ arrival: (p) => ({ ...atMarker(p), release: 'shop@1.3.9' }) });
    const { code, report } = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl]);
    expect(code).toBe(1);
    const r = byId(report, 'node:release');
    expect(r.detail).toBe(`the app reports release shop@1.3.9, not ${RELEASE}`);
    expect(r.fix).toContain(`ARGUS_RELEASE=${RELEASE}`);
  });

  it('the app reports another release: its error arrives as an ordinary issue, and the probe says so instead of "never arrived"', async () => {
    const s = await setup({ appRelease: 'next-trpc@1.0.0' });
    const { code, report } = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl, '--timeout', '1']);
    expect(code).toBe(1);
    const a = byId(report, 'node:arrived');
    expect(a.detail).toBe(`the error arrived as an ordinary issue (is-1) with release next-trpc@1.0.0, not as the canary of ${RELEASE}`);
    expect(a.cause).toContain('the server takes the error as this release\'s canary only when the release matches');
    expect(a.fix).toContain(`ARGUS_RELEASE=${RELEASE}`);
  });

  it('monitoring not proven: each missing part is named with the server\'s reason and fix', async () => {
    const notProven = monitoring([
      {
        platform: 'node',
        state: 'not_proven',
        summary: 'Release shop@1.4.0 has traffic, but its errors cannot be read.',
        parts: [part('events', 'proven'), part('symbols', 'missing', { reason: 'no symbols were uploaded for build set-1', fix: 'upload the source maps of this build' }), part('expected_kinds', 'unknown', { reason: 'no previous release to compare with' })],
      },
    ]);
    const s = await setup({ monitoring: [notProven] });
    const { code, report } = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl, '--timeout', '1']);
    expect(code).toBe(1);
    const m = byId(report, 'monitoring:node:symbols');
    expect(m).toMatchObject({ status: 'fail', detail: 'missing since 2026-11-14T11:58:00Z', cause: 'no symbols were uploaded for build set-1', fix: 'upload the source maps of this build' });
    expect(byId(report, 'monitoring:node:expected_kinds').status).toBe('skip');
    expect(report.monitoring?.apps[0]?.state).toBe('not_proven');
    // --strict: a part nobody could prove yet fails too.
    const strict = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl, '--timeout', '1', '--strict']);
    expect(byId(strict.report, 'monitoring:node:expected_kinds').status).toBe('fail');
  });

  it('monitoring catches up: the probe waits (polls) until the canary part is no longer missing', async () => {
    const stale = monitoring([{ platform: 'node', state: 'partly', parts: [part('events', 'proven'), part('canary', 'missing', { reason: 'no canary arrived yet' })] }]);
    const s = await setup({ monitoring: [stale, stale, PROVEN()] });
    const { code, report } = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl, '--timeout', '10']);
    expect(code).toBe(0);
    expect(byId(report, 'monitoring:node').status).toBe('pass');
    expect(s.argus.monitoringReads()).toBeGreaterThanOrEqual(3);
  });

  it('no traffic yet is not a failure; an older server without the routes is named', async () => {
    const s = await setup({ monitoring: [monitoring([{ platform: 'node', state: 'no_traffic', parts: [part('events', 'unknown')] }])] });
    const ok = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl, '--timeout', '1']);
    expect(ok.code).toBe(0);
    expect(byId(ok.report, 'monitoring:node').status).toBe('skip');
    const old = await setup({ noCanaries: true, monitoring: undefined });
    const r = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', old.dsn, '--app-url', old.appUrl]);
    expect(r.code).toBe(1);
    expect(byId(r.report, 'node:canary').cause).toContain('too old');
    expect(byId(r.report, 'monitoring').fix).toContain('upgrade the Argus server');
  });

  it('an older check route that keeps 40 characters would cut the token: named with the one-line fix, the app is not called', async () => {
    const s = await setup({}, { nonceLimit: 40 });
    const dir = nextApp();
    writeFileSync(`${dir}/${ROUTE}`, verifyRoute(true).replace('.slice(0, 64)', '.slice(0, 40)'));
    const { code, report } = await run(['verify', '--release', RELEASE, '--dir', dir, '--dsn', s.dsn, '--app-url', s.appUrl]);
    expect(code).toBe(1);
    const c = byId(report, 'node:canary');
    expect(c.detail).toBe("the token has 45 characters; the app's check route keeps 40");
    expect(c.fix).toContain(`in ${ROUTE} change \`.slice(0, 40)\` to \`.slice(0, 64)\``);
    expect(s.app.nonces).toEqual([]);
    expect(routeNonceLimit(verifyRoute(false))).toBe(64);
  });

  it('nothing to trigger: no --app-url, or an app without the check route; no read key', async () => {
    const s = await setup({});
    const noUrl = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn]);
    expect(byId(noUrl.report, 'trigger').fix).toContain('--app-url');
    // No route file and an app that answers 404 there: both ways to add the check are named.
    const s404 = await setup({}, { verify: false });
    const noRoute = await run(['verify', '--release', RELEASE, '--dir', tree({ 'package.json': '{}' }), '--dsn', s404.dsn, '--app-url', s404.appUrl]);
    expect(noRoute.code).toBe(1);
    const route = byId(noRoute.report, 'node:route');
    expect(route.detail).toBe(`${s404.appUrl}/api/argus-verify answered 404`);
    for (const fix of ['setup --with-verify-route', 'if (handleVerifyRequest(req, res)) return;', 'app.use(handleVerifyRequest)', 'ARGUS_VERIFY=1']) expect(route.fix).toContain(fix);
    // The browser part needs the Next.js check page.
    const noPage = await run(['verify', '--release', RELEASE, '--platform', 'web', '--browser', '/no/chrome', '--dir', tree({ 'package.json': '{}' }), '--dsn', s.dsn, '--app-url', s.appUrl]);
    expect(noPage.code).toBe(1);
    expect(byId(noPage.report, 'web:trigger').fix).toContain('setup --with-verify-route');
    expect(s.argus.canaries.size).toBe(0);
    const noKey = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl], {});
    expect(noKey.code).toBe(1);
    expect(byId(noKey.report, 'read-key').fix).toContain('ARGUS_API_KEY');
  });

  it('web: the check page in a browser; its canary arrives at the client marker and joins the backend trace', async () => {
    const s = await setup({ monitoring: [monitoring([{ platform: 'node', state: 'proven' }, { platform: 'web', state: 'proven' }])], traceId: 'a'.repeat(32) });
    const dir = nextApp();
    const opened: string[] = [];
    const closed: string[] = [];
    const report = await proveRelease({
      ctx: { dsn: s.dsn, url: s.url, readKey: 'argus_rk_read', project: undefined, fetch, timeoutMs: 5000, release: RELEASE },
      dir,
      appUrl: s.appUrl,
      browser: '/fake/chrome',
      workDir: dir,
      // What headless Chrome does with the page: it calls the route (a server error carrying the
      // web token), then throws in the browser.
      openPage: async (_chrome, appUrl, nonce) => {
        opened.push(`${appUrl}/argus-verify?nonce=${nonce}`);
        await fetch(`${appUrl}/api/argus-verify?nonce=${nonce}`);
        s.argus.deliver(`Argus verification error (browser) ${nonce}`, 'web');
        return { result: { id: 'browser', title: 'browser check page', status: 'pass', detail: 'page loaded: server answered 500' }, close: () => void closed.push(nonce) };
      },
    });
    expect(report.verdict).toMatchObject({ status: 'proven', missing: [] });
    expect(report.platforms).toEqual(['node', 'web']);
    expect(byId(report, 'web:symbols').detail).toContain(`${CLIENT}:${CLIENT_LINE}`);
    expect(byId(report, 'web:trace').status).toBe('pass');
    expect(opened).toHaveLength(1);
    expect(closed).toHaveLength(1); // the page stayed open until the canary arrived, then closed
    const web = [...s.argus.canaries.values()][1]!;
    expect(web.delivered.sort()).toEqual(['node', 'web']);
    // The web canary names no platform: the server error the page causes is a canary too.
    expect(web.platform).toBeNull();
  });

  it('the web arrival is still being grouped while the server route\'s one is done: the probe waits for its own platform', async () => {
    const s = await setup({ monitoring: [monitoring([{ platform: 'web', state: 'proven' }])], traceId: 'a'.repeat(32), pending: { platform: 'web', polls: 2 } });
    const dir = nextApp();
    const report = await proveRelease({
      ctx: { dsn: s.dsn, url: s.url, readKey: 'argus_rk_read', project: undefined, fetch, timeoutMs: 5000, release: RELEASE, poll: { first: 10, max: 20 } },
      dir,
      platforms: ['web'],
      appUrl: s.appUrl,
      browser: '/fake/chrome',
      workDir: dir,
      openPage: async (_chrome, appUrl, nonce) => {
        await fetch(`${appUrl}/api/argus-verify?nonce=${nonce}`);
        s.argus.deliver(`Argus verification error (browser) ${nonce}`, 'web');
        return { result: { id: 'browser', title: 'browser check page', status: 'pass', detail: 'page loaded: server answered 500' }, close: () => {} };
      },
    });
    expect(byId(report, 'web:grouping').status).toBe('pass');
    expect(byId(report, 'web:symbols').status).toBe('pass');
  });

  it('the check page: a Chrome without a usable sandbox is opened again with --no-sandbox; its reason is named when it still fails', async () => {
    const dir = tree({});
    const bin = `${dir}/chrome`;
    writeFileSync(bin, ['#!/usr/bin/env node', `require('fs').appendFileSync(${JSON.stringify(`${dir}/calls.txt`)}, process.argv.slice(2).join(' ') + '\\n');`, "process.stderr.write('[1:1:FATAL:zygote_host_impl_linux.cc(127)] No usable sandbox!\\n');", 'process.exit(1);', ''].join('\n'));
    chmodSync(bin, 0o755);
    const page = await openCheckPage(bin, 'http://127.0.0.1:9', 'argus-canary-0123456789abcdef01234567', dir, 1000);
    const calls = readFileSync(`${dir}/calls.txt`, 'utf8').trim().split('\n');
    expect(calls).toHaveLength(2);
    expect(calls[1]).toContain('--no-sandbox');
    expect(page.result).toMatchObject({ status: 'fail', detail: 'Chrome did not start' });
    expect(page.result.cause).toContain('No usable sandbox');
  });

  it('a Node service without Next.js (handleVerifyRequest of @getargus/node): proven without a route file, at --check-path', async () => {
    const plainNode = (): string => tree({ 'package.json': '{"name":"api","dependencies":{"@getargus/node":"0.7.0","express":"5.1.0"}}', 'server.js': '// app\n' });
    // The SDK throws inside its own dist: the top frame is the SDK's (or the app's caller), never a route marker.
    const sdkFrame = () => ({ top_frame: { file: 'node_modules/@getargus/node/dist/index.js', line: 40, function: 'handleVerifyRequest', in_app: false } });
    const s = await setup({ arrival: sdkFrame }, { path: '/internal/api/argus-verify' });
    const { code, report } = await run(['verify', '--release', RELEASE, '--platform', 'node', '--dir', plainNode(), '--dsn', s.dsn, '--app-url', s.appUrl, '--check-path', '/internal/api/argus-verify', '--timeout', '10']);
    expect(code).toBe(0);
    expect(report.verdict.status).toBe('proven');
    for (const id of ['node:canary', 'node:route', 'node:arrived', 'node:grouping', 'node:release', 'monitoring:node']) expect(byId(report, id).status, id).toBe('pass');
    const sym = byId(report, 'node:symbols');
    expect(sym.status).toBe('skip');
    expect(sym.detail).toContain('handleVerifyRequest');
    expect(s.app.nonces).toEqual([[...s.argus.canaries.values()][0]!.token]);
    // Without --check-path the default path is called, and the app's own 404 is named.
    const def = await run(['verify', '--release', RELEASE, '--platform', 'node', '--dir', plainNode(), '--dsn', s.dsn, '--app-url', s.appUrl, '--timeout', '1']);
    expect(def.code).toBe(1);
    expect(byId(def.report, 'node:route').detail).toBe(`${s.appUrl}/api/argus-verify answered 404`);
    // A path with a query or without the leading slash is refused before anything is called.
    const bad: string[] = [];
    const before = s.argus.canaries.size;
    expect(await main(['verify', '--release', RELEASE, '--dsn', s.dsn, '--app-url', s.appUrl, '--check-path', 'api/x?nonce=1'], { out: () => {}, err: (t) => bad.push(t), env: { ARGUS_API_KEY: 'argus_rk_read' }, cwd: plainNode() })).not.toBe(0);
    expect(bad.join('\n')).toContain('--check-path must be a path');
    expect(s.argus.canaries.size).toBe(before);
  });

  it('web asked for without a browser is named, not skipped', async () => {
    const s = await setup({});
    const { code, report } = await run(['verify', '--release', RELEASE, '--platform', 'web', '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl, '--timeout', '1']);
    expect(code).toBe(1);
    expect(byId(report, 'web:trigger').fix).toContain('--browser');
  });
});

/* ---------------------------------------------------------------------------------- mobile */

// sources[1] is the app's, names[0] = "boom": line 2 of the bundle, column 1 → app/screen.tsx:3:3.
const MAP = JSON.stringify({ version: 3, sources: ['node_modules/react-native/index.js', 'app/screen.tsx'], names: ['boom'], mappings: 'AAAA;ACEEA' });

function mobileApp(record: Record<string, unknown> | undefined, bundleText = `var dsn="http://${INGEST}@argus.example:8443";`): string {
  const dir = tree({ 'package.json': '{"name":"app"}', 'build/main.jsbundle': bundleText, 'build/main.jsbundle.map': MAP });
  if (record) {
    const files = [
      { path: `${dir}/build/main.jsbundle.map`, kind: 'sourcemap', size: MAP.length },
      { path: `${dir}/build/main.jsbundle`, kind: 'js_bundle', size: bundleText.length },
      { path: `${dir}/build/App.app.dSYM/Contents/Resources/DWARF/App`, kind: 'dsym', size: 1 },
    ];
    const full = { schema_version: 1, platform: 'ios', source: 'xcode', artifact_set_id: 'ios-1.4.0-12-abc', release: RELEASE, created_at: '2026-11-14T11:00:00Z', status: 'uploaded', files, debug_ids: [], ...record };
    mkdirSync(`${dir}/.argus/builds`, { recursive: true });
    writeFileSync(`${dir}/.argus/builds/ios.json`, JSON.stringify(full));
  }
  return dir;
}

describe('argus-build verify --release --platform ios|android: the build, without a device', () => {
  const right = () => ({ resolved: { file: 'app/screen.tsx', line: 3, column: 3, function: 'boom' }, reason: null });

  /** The bundle text gets the fake server's host (the DSN the build should carry) unless it brings its own. */
  async function mobile(sc: ReleaseScenario, record: Record<string, unknown> | undefined, bundle?: (host: string) => string) {
    const argus = fakeReleaseArgus({ monitoring: [monitoring([{ platform: 'ios', state: 'no_traffic' }])], ...sc });
    const url = await argus.start();
    stops.push(argus.stop);
    const host = new URL(url).host;
    const dir = mobileApp(record, bundle ? bundle(host) : `var dsn="http://${INGEST}@${host}";`);
    const r = await run(['verify', '--release', RELEASE, '--platform', 'ios', '--dir', dir], { ARGUS_API_KEY: 'argus_rk_read', EXPO_PUBLIC_ARGUS_DSN: `http://${INGEST}@${host}` }, dir);
    return { ...r, argus, host };
  }

  it('known frame of the build\'s own map; DSN strings in JS text and Hermes bytecode', () => {
    expect(knownFrame(MAP)).toEqual({ generated: { line: 2, column: 1 }, original: { source: 'app/screen.tsx', line: 3, column: 3, name: 'boom' } });
    expect(knownFrame('not json')).toBeUndefined();
    expect(knownFrame(JSON.stringify({ version: 3, sources: ['node_modules/x.js'], names: [], mappings: 'AAAA' }))).toBeUndefined();
    // Hermes bytes whose string table cannot be read: the raw bytes are searched, and the answer says it is not exact.
    const raw = Buffer.concat([Buffer.from([0xc6, 0x1f, 0xbc, 0x03, 0xc1, 0x03, 0x19, 0x1f, 0, 0]), Buffer.from(`\u0000http://${INGEST}@argus.example:8443\u0000`, 'latin1')]);
    expect(dsnsInBundle(raw)).toEqual({ dsns: [`http://${INGEST}@argus.example:8443`], exact: false });
  });

  describe('the DSN of a Hermes bytecode bundle (strings are packed back to back)', () => {
    const DSN = 'https://argus_pk_TESTKEY0123456789abcdef@argus-in.example.com';
    const SOURCE = readFileSync(`${FIXTURES}/hermes/dsn-packed.js`, 'utf8');
    for (const v of ['v98', 'v96']) {
      it(`${v}: the string table gives the DSN exactly, not the permission string packed after it`, () => {
        const hbc = readFileSync(`${FIXTURES}/hermes/dsn-packed.${v}.hbc`);
        // The real shape: in the raw bytes the DSN runs on into the next string.
        expect(hbc.toString('latin1')).toContain(`${DSN}.android.voicemail.permission.WRITE`);
        const strings = hermesStrings(hbc)!;
        expect(strings).toBeDefined();
        for (const s of [DSN, 'com.android.voicemail.permission.WRITE', 'Saat çok geç — İstanbul', 'x'.repeat(300)]) {
          expect(SOURCE).toContain(s);
          expect(strings).toContain(s);
        }
        expect(dsnsInBundle(hbc)).toEqual({ dsns: [DSN], exact: true });
        expect(bundleCarries(dsnsInBundle(hbc), `${DSN}/`)).toBe('exact');
        // A host the expected one is a prefix of is another host.
        expect(bundleCarries(dsnsInBundle(hbc), 'https://argus_pk_TESTKEY0123456789abcdef@argus-in.example.co')).toBe(false);
        expect(bundleCarries(dsnsInBundle(hbc), 'https://argus_pk_TESTKEY0123456789abcdef@argus-in.example.com.android')).toBe(false);
      });
    }

    it('a damaged string table is not read (raw bytes, inexact), and the expected DSN at the start of a run still counts', () => {
      const hbc = Buffer.from(readFileSync(`${FIXTURES}/hermes/dsn-packed.v98.hbc`));
      hbc.writeUInt32LE(hbc.readUInt32LE(52) + 1, 52); // string count no longer matches the string kinds
      expect(hermesStrings(hbc)).toBeUndefined();
      const found = dsnsInBundle(hbc);
      expect(found.exact).toBe(false);
      expect(found.dsns[0]).toMatch(/^https:\/\/argus_pk_TESTKEY0123456789abcdef@argus-in\.example\.com\.android\.voicemail\.permission\.WRITE/);
      expect(bundleCarries(found, DSN)).toBe('prefix');
      expect(bundleCarries(found, 'https://argus_pk_TESTKEY0123456789abcdef@argus-in.other.com')).toBe(false);
    });

    it('a plain JS text bundle: the literal ends at its quote; a host label boundary is respected', () => {
      const text = Buffer.from(`var a="${DSN}",b="com.android.voicemail.permission.WRITE";var c='http://argus_pk_x1@h.example:8443/';var d="https://argus_pk_x2@a.b.";`);
      expect(dsnsInBundle(text)).toEqual({ dsns: [DSN, 'http://argus_pk_x1@h.example:8443'], exact: true });
      expect(bundleCarries(dsnsInBundle(text), 'http://argus_pk_x1@h.example:8443/')).toBe('exact');
      expect(bundleCarries(dsnsInBundle(text), 'https://argus_pk_TESTKEY0123456789abcdef@argus-in.example.co')).toBe(false);
    });
  });

  it('an app that does not propagate traces: trace_link not applicable is shown, not failed; unknown does not fail --strict; missing still fails', async () => {
    const parts = (status: string, reason: string) => ['events', 'sdk_health', 'symbols', 'canary'].map((id) => part(id, 'proven')).concat([part('trace_link', status, { reason })]);
    const na = await mobile({ monitoring: [monitoring([{ platform: 'ios', state: 'proven', parts: parts('not_applicable', 'This app does not propagate traces (its `tracePropagationTargets` is empty), so there is nothing to join.') }])], sets: { 'ios-1.4.0-12-abc': right } }, {});
    expect(na.code).toBe(0);
    expect(byId(na.report, 'monitoring:ios:trace_link')).toMatchObject({ status: 'skip', detail: 'not applicable: This app does not propagate traces (its `tracePropagationTargets` is empty), so there is nothing to join.' });
    expect(byId(na.report, 'monitoring:ios').status).toBe('pass');
    const unknown = monitoring([{ platform: 'ios', state: 'partly', parts: parts('unknown', 'No request of this app has sent `traceparent` yet') }]);
    const argus = fakeReleaseArgus({ monitoring: [unknown], sets: { 'ios-1.4.0-12-abc': right } });
    const url = await argus.start();
    stops.push(argus.stop);
    const host = new URL(url).host;
    const dir = mobileApp({}, `var dsn="http://${INGEST}@${host}";`);
    const strict = await run(['verify', '--release', RELEASE, '--platform', 'ios', '--dir', dir, '--strict'], { ARGUS_API_KEY: 'argus_rk_read', EXPO_PUBLIC_ARGUS_DSN: `http://${INGEST}@${host}` }, dir);
    expect(byId(strict.report, 'monitoring:ios:trace_link').status).toBe('skip');
    expect(strict.code).toBe(0);
    const missing = await mobile({ monitoring: [monitoring([{ platform: 'ios', state: 'partly', parts: parts('missing', 'Errors of the app do not link to the backend') }])], sets: { 'ios-1.4.0-12-abc': right } }, {});
    expect(byId(missing.report, 'monitoring:ios:trace_link').status).toBe('fail');
    expect(missing.code).toBe(1);
  });

  it('the mobile build check with the Hermes fixture as the bundle (Android and iOS bundles are both HBC): the DSN passes', async () => {
    const dsn = 'https://argus_pk_TESTKEY0123456789abcdef@argus-in.example.com';
    const dir = mobileApp({});
    writeFileSync(`${dir}/build/main.jsbundle`, readFileSync(`${FIXTURES}/hermes/dsn-packed.v98.hbc`));
    const ctx = { dsn, url: 'https://argus.invalid', readKey: undefined, project: 'p', timeoutMs: 1, release: RELEASE, fetch: (() => Promise.reject(new Error('offline'))) as typeof fetch };
    const got = await checkMobileBuild(ctx, { dir, platform: 'ios', expectedDsn: dsn });
    expect(got.find((r) => r.id === 'ios:dsn')).toMatchObject({ status: 'pass', detail: 'the build sends to https://argus_pk_TEST…@argus-in.example.com' });
    const other = await checkMobileBuild(ctx, { dir, platform: 'ios', expectedDsn: 'https://argus_pk_TESTKEY0123456789abcdef@argus-in.example.co' });
    expect(other.find((r) => r.id === 'ios:dsn')).toMatchObject({ status: 'fail', detail: 'the build sends to https://argus_pk_TEST…@argus-in.example.com, expected https://argus_pk_TEST…@argus-in.example.co' });
  });

  it('proven for the build: release, DSN, a known frame resolved through the uploaded symbols; native symbols "not covered"', async () => {
    // The DSN host differs from the API URL in a split deployment; the expected DSN is what is compared.
    const argus = fakeReleaseArgus({ monitoring: [monitoring([{ platform: 'ios', state: 'no_traffic' }])], sets: { 'ios-1.4.0-12-abc': right } });
    const url = await argus.start();
    stops.push(argus.stop);
    const host = new URL(url).host;
    const dir = mobileApp({}, `var dsn="http://${INGEST}@${host}";`);
    const { code, report } = await run(['verify', '--release', RELEASE, '--platform', 'ios', '--dir', dir], { ARGUS_API_KEY: 'argus_rk_read', EXPO_PUBLIC_ARGUS_DSN: `http://${INGEST}@${host}` }, dir);
    expect(code).toBe(0);
    for (const id of ['ios:build', 'ios:release', 'ios:dsn', 'ios:symbols']) expect(byId(report, id).status, id).toBe('pass');
    expect(byId(report, 'ios:symbols').detail).toBe('main.jsbundle:2:1 → app/screen.tsx:3 boom (artifact set ios-1.4.0-12-abc)');
    const sent = argus.requests.find((r) => r.url.endsWith('/resolve-check'))!;
    expect(JSON.parse(sent.body)).toEqual({ frames: [{ kind: 'js', file: 'main.jsbundle', line: 2, column: 1 }] });
    expect(byId(report, 'ios:native')).toMatchObject({ status: 'skip' });
    expect(byId(report, 'ios:native').detail).toContain('not covered by this check (dsym uploaded by the build)');
    expect(byId(report, 'monitoring:ios').status).toBe('skip'); // no traffic yet: not a failure
    expect(report.canaries).toEqual([]);
  });

  it('resolve-check mismatch: the server resolves the frame elsewhere', async () => {
    const { code, report } = await mobile({ sets: { 'ios-1.4.0-12-abc': () => ({ resolved: { file: 'app/other.tsx', line: 40 } }) } }, {});
    expect(code).toBe(1);
    const f = byId(report, 'ios:symbols');
    expect(f.detail).toBe('main.jsbundle:2:1 → expected app/screen.tsx:3; the server resolved app/other.tsx:40');
    expect(f.cause).toContain('not the ones this build produced');
  });

  it('resolve-check: nothing resolved (with the server\'s reason), and a set the server does not have', async () => {
    const none = await mobile({ sets: { 'ios-1.4.0-12-abc': () => ({ resolved: null, reason: 'file_not_in_set' }) } }, {});
    expect(byId(none.report, 'ios:symbols').cause).toContain('file_not_in_set');
    const missing = await mobile({ sets: {} }, {});
    expect(missing.code).toBe(1);
    expect(byId(missing.report, 'ios:symbols').cause).toBe('artifact set ios-1.4.0-12-abc is not on the server: the symbols of this build were not uploaded');
    expect(byId(missing.report, 'ios:symbols').fix).toContain('retry-upload --platform ios');
  });

  it('DSN mismatch, no DSN in the build, release mismatch', async () => {
    const other = await mobile({ sets: { 'ios-1.4.0-12-abc': right } }, {}, () => `var d="http://argus_pk_otherotherother@argus.other:443";`);
    expect(other.code).toBe(1);
    expect(byId(other.report, 'ios:dsn').detail).toBe(`the build sends to http://argus_pk_othe…@argus.other:443, expected http://argus_pk_good…@${other.host}`);
    expect(JSON.stringify(other.report)).not.toContain('otherotherother');
    const none = await mobile({ sets: { 'ios-1.4.0-12-abc': right } }, {}, () => 'var d=undefined;');
    expect(byId(none.report, 'ios:dsn').cause).toContain('the SDK is off');
    expect(byId(none.report, 'ios:dsn').fix).toContain('EXPO_PUBLIC_ARGUS_DSN');
    const rel = await mobile({ sets: { 'ios-1.4.0-12-abc': right } }, { release: 'app@1.3.0+11' });
    expect(byId(rel.report, 'ios:release').detail).toBe(`the build reports release app@1.3.0+11, not ${RELEASE}`);
  });

  it('no build record; a build whose upload was skipped', async () => {
    const none = await mobile({}, undefined);
    expect(none.code).toBe(1);
    expect(byId(none.report, 'ios:build').cause).toContain('did not run in this directory');
    const skipped = await mobile({ sets: {} }, { status: 'skipped', reason: 'ARGUS_UPLOAD_KEY is not set in the build environment' });
    expect(byId(skipped.report, 'ios:upload')).toMatchObject({ status: 'fail', detail: 'the build step recorded "skipped": ARGUS_UPLOAD_KEY is not set in the build environment' });
  });
});

/* ------------------------------------------------------------------- split deployment, one secret */

const UPLOAD = 'argus_up_pipelinepipelinepipeline';

describe('argus-build verify --release: hosts and key (ADR 0038, the pipeline routes in the split deployment)', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('host selection: the DSN host for the pipeline calls, --url for the read API; one host when they are equal or --url is unset', () => {
    const dsn = `https://${INGEST}@argus-in.example.com`;
    expect(proofHosts(dsn, undefined)).toEqual({ pipeline: 'https://argus-in.example.com', api: 'https://argus-in.example.com', split: false });
    expect(proofHosts(dsn, 'https://argus-in.example.com/')).toEqual({ pipeline: 'https://argus-in.example.com', api: 'https://argus-in.example.com', split: false });
    expect(proofHosts(dsn, 'https://argus.example.com')).toEqual({ pipeline: 'https://argus-in.example.com', api: 'https://argus.example.com', split: true });
    expect(proofHosts('not a dsn', 'https://argus.example.com')).toEqual({ pipeline: 'https://argus.example.com', api: 'https://argus.example.com', split: false });
  });

  it('key choice: the upload key first (one secret in CI), else the read key; named, never shown', () => {
    expect(pipelineKey({ uploadKey: UPLOAD, readKey: 'argus_rk_read' })).toEqual({ key: UPLOAD, name: 'the upload key (ARGUS_UPLOAD_KEY)' });
    expect(pipelineKey({ uploadKey: undefined, readKey: 'argus_rk_read' })).toEqual({ key: 'argus_rk_read', name: 'the read key (ARGUS_API_KEY)' });
    expect(pipelineKey({ uploadKey: UPLOAD, readKey: undefined }).name).not.toContain(UPLOAD);
  });

  /** The fake Argus behind the split front: the ingest hostname (the DSN) and the private one behind Access. */
  async function split(pipeline: boolean, sc: ReleaseScenario = {}) {
    const s = await setup({ uploadKey: UPLOAD, ...sc });
    const front = fakeSplit(() => s.url, { pipeline });
    const hosts = await front.start();
    stops.push(front.stop);
    // The Access login redirects to <team>.cloudflareaccess.com: not followed here (no network).
    const real = globalThis.fetch;
    vi.stubGlobal('fetch', (u: string | URL | Request, init?: RequestInit) => real(u, String(u).startsWith(hosts.private) ? { ...init, redirect: 'manual' } : init));
    return { ...s, front, dsn: `http://${INGEST}@${new URL(hosts.ingest).host}`, privateUrl: hosts.private };
  }
  const ci = (privateUrl?: string): Record<string, string> => ({ ARGUS_UPLOAD_KEY: UPLOAD, ARGUS_PROJECT: 'shop', ...(privateUrl ? { ARGUS_URL: privateUrl } : {}) });
  const PIPELINE_CALL = /\/(canaries|monitoring|resolve-check)/;

  it('split, switch on: CI with the upload key alone proves the release over the ingest hostname; the private hostname is asked once and never gets a key', async () => {
    const s = await split(true);
    const { code, report } = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl, '--timeout', '10'], ci(s.privateUrl));
    expect(code, JSON.stringify(report.verdict)).toBe(0);
    expect(report.verdict.status).toBe('proven');
    expect(byId(report, 'dsn').detail).toContain('is behind Cloudflare Access: the hints that need the read API are skipped');
    expect(byId(report, 'read-key')).toMatchObject({ status: 'pass', detail: 'project shop, the upload key (ARGUS_UPLOAD_KEY)' });
    for (const id of ['node:canary', 'node:arrived', 'node:grouping', 'node:symbols', 'monitoring:node']) expect(byId(report, id).status, id).toBe('pass');
    // Every pipeline call reached Argus through the ingest hostname, with the upload key.
    const calls = s.argus.requests.filter((r) => PIPELINE_CALL.test(r.url));
    expect(calls.length).toBeGreaterThan(2);
    expect(calls.every((r) => r.key === 'upload')).toBe(true);
    expect(s.front.seen.ingest.filter((x) => PIPELINE_CALL.test(x)).length).toBe(calls.length);
    expect(s.front.seen.private).toEqual(['GET /api/v1/projects']);
    expect(JSON.stringify(report)).not.toContain(UPLOAD);
  });

  it('split, switch off: named with the server switch to turn on, before any canary is registered', async () => {
    const s = await split(false);
    const { code, report } = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl, '--timeout', '2'], ci(s.privateUrl));
    expect(code).toBe(1);
    const k = byId(report, 'read-key');
    expect(k.status).toBe('fail');
    expect(k.detail).toContain('behind Cloudflare Access');
    expect(k.fix).toContain('ARGUS_INGEST_PIPELINE=on');
    expect(s.argus.canaries.size).toBe(0);
    expect(s.app.nonces).toEqual([]);
  });

  it('without the read API the project must be named; a key of the wrong kind is named by its variable', async () => {
    const s = await split(true);
    const noProject = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl], { ARGUS_UPLOAD_KEY: UPLOAD, ARGUS_URL: s.privateUrl });
    expect(byId(noProject.report, 'read-key').fix).toContain('ARGUS_PROJECT');
    const wrong = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl], { ...ci(s.privateUrl), ARGUS_UPLOAD_KEY: 'argus_ak_admin' });
    expect(byId(wrong.report, 'read-key').detail).toBe('the server refused the upload key (ARGUS_UPLOAD_KEY) (401)');
  });

  it('one host (ARGUS_URL unset, the DSN host serves the pipeline routes): the upload key alone works there too', async () => {
    const s = await split(true);
    const { code, report } = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl, '--timeout', '10'], ci());
    expect(code, JSON.stringify(report.verdict)).toBe(0);
    expect(byId(report, 'dsn').detail).toContain('serves no read API');
    expect(s.front.seen.private).toEqual([]);
  });

  it('an older server that refuses the upload key on these routes: the read key, as before', async () => {
    const s = await setup({});
    const { code, report } = await run(['verify', '--release', RELEASE, '--dir', nextApp(), '--dsn', s.dsn, '--app-url', s.appUrl, '--timeout', '10'], { ARGUS_UPLOAD_KEY: UPLOAD, ARGUS_API_KEY: 'argus_rk_read' });
    expect(code, JSON.stringify(report.verdict)).toBe(0);
    const canaryCalls = s.argus.requests.filter((r) => r.url.endsWith('/canaries') && r.method === 'POST').map((r) => r.key);
    expect(canaryCalls).toEqual(['other', 'read']);
  });

  it('mobile build in the split deployment: resolve-check over the ingest hostname with the upload key', async () => {
    const s = await split(true, { sets: { 'ios-1.4.0-12-abc': () => ({ resolved: { file: 'app/screen.tsx', line: 3, column: 3, function: 'boom' }, reason: null }) }, monitoring: [monitoring([{ platform: 'ios', state: 'no_traffic' }])] });
    const host = new URL(s.dsn).host;
    const dir = mobileApp({}, `var dsn="http://${INGEST}@${host}";`);
    const { code, report } = await run(['verify', '--release', RELEASE, '--platform', 'ios', '--dir', dir], { ...ci(s.privateUrl), EXPO_PUBLIC_ARGUS_DSN: s.dsn }, dir);
    expect(code, JSON.stringify(report.verdict)).toBe(0);
    expect(byId(report, 'ios:symbols').status).toBe('pass');
    expect(s.argus.requests.find((r) => r.url.endsWith('/resolve-check'))?.key).toBe('upload');
    expect(s.front.seen.private).toEqual(['GET /api/v1/projects']);
  });
});

describe('argus-build verify without --release is unchanged', () => {
  it('--platform needs --release', async () => {
    const err: string[] = [];
    const code = await main(['verify', '--platform', 'ios', '--dsn', `http://${INGEST}@h`], { out: () => {}, err: (t) => err.push(t), env: {}, cwd: tree({}) });
    expect(code).toBe(2);
    expect(err.join('')).toContain('--platform belongs to --release');
  });
});
