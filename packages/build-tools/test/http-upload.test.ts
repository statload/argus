import { createHash } from 'node:crypto';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { afterEach, describe, expect, it } from 'vitest';
import { main } from '../src/cli';
import { buildManifest, isJsOnlyPlan, planFiles, planNext, runUploads } from '../src/index';
import { MAP, cleanup, tree } from './util';

/** A minimal artifacts-v1 server: remembers blobs per set, verifies hashes, finalizes when complete. */
function fakeServer(opts: { key?: string } = {}) {
  const key = opts.key ?? 'argus_up_test';
  const sets = new Map<string, { manifest: { files: { sha256: string; name: string }[] }; blobs: Set<string> }>();
  const requests: string[] = [];
  const server: Server = createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => {
      const body = Buffer.concat(chunks);
      const send = (status: number, json: unknown): void => {
        res.writeHead(status, { 'content-type': 'application/json' });
        res.end(JSON.stringify(json));
      };
      requests.push(`${req.method} ${req.url}`);
      if (req.headers.authorization !== `Bearer ${key}`) return send(401, { error: 'unauthorized' });
      const files = (id: string) => {
        const set = sets.get(id)!;
        return set.manifest.files.map((f) => ({ sha256: f.sha256, name: f.name, state: set.blobs.has(f.sha256) ? 'uploaded' : 'missing' }));
      };
      if (req.method === 'POST' && req.url === '/v1/artifact-sets') {
        const manifest = JSON.parse(body.toString()) as { artifact_set_id: string; files: { sha256: string; name: string }[] };
        const existing = sets.get(manifest.artifact_set_id);
        if (existing && JSON.stringify(existing.manifest) !== JSON.stringify(manifest)) return send(409, { error: 'manifest_conflict' });
        if (!existing) sets.set(manifest.artifact_set_id, { manifest, blobs: new Set() });
        return send(existing ? 200 : 201, { artifact_set_id: manifest.artifact_set_id, status: 'pending', files: files(manifest.artifact_set_id) });
      }
      const put = /^\/v1\/artifact-sets\/([^/]+)\/files\/([0-9a-f]{64})$/.exec(req.url ?? '');
      if (req.method === 'PUT' && put) {
        if (createHash('sha256').update(body).digest('hex') !== put[2]) return send(422, { error: 'hash_mismatch' });
        sets.get(decodeURIComponent(put[1]!))!.blobs.add(put[2]!);
        return send(200, { state: 'uploaded' });
      }
      const fin = /^\/v1\/artifact-sets\/([^/]+)\/finalize$/.exec(req.url ?? '');
      if (req.method === 'POST' && fin) {
        const id = decodeURIComponent(fin[1]!);
        const all = files(id).every((f) => f.state === 'uploaded');
        return send(all ? 200 : 409, { artifact_set_id: id, status: all ? 'ready' : 'pending', files: files(id), reprocess_queued: 0 });
      }
      send(404, { error: 'not_found' });
    });
  });
  return {
    sets,
    requests,
    start: () => new Promise<string>((r) => server.listen(0, '127.0.0.1', () => r(`http://127.0.0.1:${(server.address() as AddressInfo).port}`))),
    stop: () => new Promise<void>((r) => server.close(() => r())),
  };
}

const nextTree = (): string =>
  tree({
    '.next/static/chunks/main-abc.js': 'console.log(1)',
    '.next/static/chunks/main-abc.js.map': MAP,
    '.next/server/app/page.js': 'module.exports = 1',
    '.next/server/app/page.js.map': MAP.replace('a.ts', 'page.tsx'),
  });

describe('http upload', () => {
  let stop: (() => Promise<void>) | undefined;
  afterEach(async () => {
    await stop?.();
    stop = undefined;
    cleanup();
  });

  it('builds the manifest the CLI would: names below the strip prefix, bundle_name with the url prefix', async () => {
    const root = nextTree();
    const [browser] = planNext({ projectDir: root, artifactSetId: 'w', release: 'web@1', gitSha: 'abc' });
    expect(isJsOnlyPlan(browser!)).toBe(true);
    const { manifest } = await buildManifest(browser!);
    expect(manifest).toMatchObject({ schema_version: 1, artifact_set_id: 'w', platform: 'web', release: 'web@1', git_sha: 'abc', is_embedded: true });
    const files = manifest.files as { kind: string; name: string; bundle_name?: string; size: number; sha256: string }[];
    const map = files.find((f) => f.kind === 'sourcemap')!;
    expect(map.bundle_name).toBe('/_next/static/chunks/main-abc.js');
    expect(map.name).toBe('static/chunks/main-abc.js.map');
    expect(map.sha256).toBe(createHash('sha256').update(MAP).digest('hex'));
    expect(files.find((f) => f.kind === 'js_bundle')!.name).toBe('/_next/static/chunks/main-abc.js');
  });

  it('uploads every set, is idempotent, and needs no argus binary', async () => {
    const srv = fakeServer();
    const url = await srv.start();
    stop = srv.stop;
    const root = nextTree();
    const plans = planNext({ projectDir: root, artifactSetId: 'w' });
    const log: string[] = [];
    const env = { ARGUS_UPLOAD_KEY: 'argus_up_test', ARGUS_URL: url, PATH: '' };
    const first = await runUploads(plans, { env, log: (l) => log.push(l) });
    expect(first.map((r) => r.code)).toEqual([0, 0]);
    expect([...srv.sets.keys()].sort()).toEqual(['w', 'w-node']);
    expect(srv.sets.get('w')!.blobs.size).toBe(2);
    const puts = srv.requests.filter((r) => r.startsWith('PUT')).length;
    expect(puts).toBe(4);

    const again = await runUploads(plans, { env, log: () => {} });
    expect(again.map((r) => r.code)).toEqual([0, 0]);
    expect(srv.requests.filter((r) => r.startsWith('PUT')).length).toBe(puts);
  });

  it('fails the build on a wrong key, an unreachable server or a URL that is not the API', async () => {
    const srv = fakeServer();
    const url = await srv.start();
    stop = srv.stop;
    const root = nextTree();
    const plans = planNext({ projectDir: root, artifactSetId: 'w' });
    const log: string[] = [];
    const bad = await runUploads(plans, { env: { ARGUS_UPLOAD_KEY: 'wrong', ARGUS_URL: url }, log: (l) => log.push(l) });
    expect(bad.map((r) => r.code)).toEqual([1]);
    expect(log.join('\n')).toMatch(/HTTP 401/);
    const down = await runUploads(plans, { env: { ARGUS_UPLOAD_KEY: 'k', ARGUS_URL: 'http://127.0.0.1:1' }, log: (l) => log.push(l) });
    expect(down.map((r) => r.code)).toEqual([1]);
    expect(log.join('\n')).toMatch(/cannot reach http:\/\/127\.0\.0\.1:1/);
    await expect(runUploads(plans, { env: { ARGUS_UPLOAD_KEY: 'k' }, log: () => {} })).rejects.toThrow(/ARGUS_URL is not set/);
  });

  it('native symbols still go through the CLI; ARGUS_BIN or --argus-bin forces the CLI for JS too', async () => {
    const root = tree({ 'out/mapping.txt': 'com.a.B -> a.b:\n', 'out/app.js.map': MAP });
    const native = [planFiles({ paths: [`${root}/out/mapping.txt`], artifactSetId: 'a', platform: 'android' })];
    expect(isJsOnlyPlan(native[0]!)).toBe(false);
    const calls: string[] = [];
    const exec = async (bin: string): Promise<number> => (calls.push(bin), 0);
    // `exec` given → CLI path (what the existing callers and tests rely on).
    await runUploads(native, { env: { ARGUS_UPLOAD_KEY: 'k' }, exec, log: () => {} });
    expect(calls).toEqual(['argus']);
    await expect(runUploads(native, { env: { ARGUS_UPLOAD_KEY: 'k', ARGUS_URL: 'http://127.0.0.1:1' }, transport: 'http', log: () => {} })).resolves.toMatchObject([{ code: 1 }]);

    const out: string[] = [];
    const code = await main(['upload', 'files', '--set-id', 'j', '--platform', 'web', '--argus-bin', '/opt/argus', '--dir', `${root}/out/app.js.map`], {
      cwd: root,
      env: { ARGUS_UPLOAD_KEY: 'k' },
      out: (t: string) => out.push(t),
      err: () => {},
      exec,
    });
    expect(code).toBe(0);
    expect(calls).toEqual(['argus', '/opt/argus']);
  });

  it('--dry-run over http prints the manifest and sends nothing', async () => {
    const root = nextTree();
    const log: string[] = [];
    const results = await runUploads(planNext({ projectDir: root, artifactSetId: 'w' }), { dryRun: true, transport: 'http', env: { ARGUS_URL: 'http://127.0.0.1:1' }, log: (l) => log.push(l) });
    expect(results.map((r) => r.code)).toEqual([0, 0]);
    expect(log.join('\n')).toContain('"artifact_set_id": "w-node"');
  });
});
