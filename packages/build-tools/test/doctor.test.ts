import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import { afterAll, afterEach, describe, expect, it } from 'vitest';
import { main } from '../src/cli';
import { chmodSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { chromeSandboxUnavailable, cspAllows, pageDiagnostics, runDoctor, type DoctorReport } from '../src/setup/doctor';
import { checkDsn, isAccessLogin } from '../src/setup/verify';
import { cleanup, tree } from './util';

const INGEST = 'argus_pk_goodgoodgoodgood';
const servers: Server[] = [];

function listen(handler: (req: IncomingMessage, res: ServerResponse) => void): Promise<string> {
  const s = createServer(handler);
  servers.push(s);
  return new Promise((r) => s.listen(0, '127.0.0.1', () => r(`http://127.0.0.1:${(s.address() as AddressInfo).port}`)));
}

/** A stand-in Argus: /health, the ingest credential check, the CORS preflight, the diagnosis. */
async function fakeArgus(opts: { cors?: 'argus' | 'proxy-blocks' | 'fixed-list'; revoked?: string[]; diagnosis?: unknown } = {}): Promise<{ url: string; probes: string[] }> {
  const probes: string[] = [];
  const url = await listen((req, res) => {
    const json = (status: number, body: unknown, headers: Record<string, string> = {}): void => {
      res.writeHead(status, { 'content-type': 'application/json', ...headers });
      res.end(JSON.stringify(body));
    };
    if (req.url === '/health') return json(200, { status: 'ok' });
    if (req.url === '/v1/events' && req.method === 'OPTIONS') {
      if (opts.cors === 'proxy-blocks') return json(403, {});
      // Argus echoes the requested names; an older server or a proxy answers a fixed list.
      const asked = opts.cors === 'fixed-list' ? '' : String(req.headers['access-control-request-headers'] ?? '');
      res.writeHead(204, { 'access-control-allow-origin': '*', 'access-control-allow-headers': ['authorization, content-type, content-encoding', asked].filter(Boolean).join(', ') });
      return res.end();
    }
    if (req.url === '/v1/events') {
      probes.push(String(req.headers['x-argus-probe']));
      const key = String(req.headers.authorization ?? '').replace('Bearer ', '');
      if (opts.revoked?.includes(key) || !key.startsWith('argus_')) return json(401, { error: { code: 'unauthorized', message: 'missing or invalid credential' } });
      if (!key.startsWith('argus_pk_')) return json(403, { error: { code: 'forbidden', message: 'this endpoint does not accept upload keys' } });
      return json(400, { error: { code: 'invalid_batch', message: 'missing field `schema_version`' } });
    }
    if (req.url?.startsWith('/api/v1/projects/app/diagnose')) {
      if (req.headers.authorization !== 'Bearer argus_rk_read') return json(401, { error: { message: 'missing or invalid credential' } });
      return json(200, { data: opts.diagnosis ?? { checks: [{ id: 'processing', title: 'processing (worker)', status: 'fail', summary: 'events are accepted but the symbolication lane has 340 job(s) due, the oldest waiting 6 min', cause: 'no worker is processing jobs', fix: 'start the worker: `argus worker`' }] } });
    }
    json(404, {});
  });
  return { url, probes };
}

async function fakeApp(csp?: string): Promise<string> {
  return listen((_req, res) => {
    res.writeHead(200, { 'content-type': 'text/html', ...(csp ? { 'content-security-policy': csp } : {}) });
    res.end('<html><body>app</body></html>');
  });
}

const byId = (r: DoctorReport, id: string) => r.checks.find((c) => c.id === id) ?? expect.fail(`no ${id} in ${r.checks.map((c) => c.id).join(', ')}`);

afterEach(() => cleanup());
afterAll(() => servers.forEach((s) => s.close()));

describe('argus-build doctor', () => {
  it('a working integration from outside: DSN, server, key, CORS, no CSP — and a server answer with its fix', async () => {
    const argus = await fakeArgus();
    const host = new URL(argus.url).host;
    const r = await runDoctor({ dsn: `http://${INGEST}@${host}`, appUrl: await fakeApp(), readKey: 'argus_rk_read', project: 'app' });
    for (const id of ['network:dsn', 'network:server', 'network:key', 'network:cors', 'network:csp']) expect(byId(r, id).status, id).toBe('pass');
    expect(argus.probes).toEqual(['1']); // the key probe says it is one: the server does not count it
    const p = byId(r, 'server:processing');
    expect(p.status).toBe('fail');
    expect(p.detail).toContain('symbolication lane has 340 job(s) due');
    expect(p.fix).toContain('argus worker');
    expect(r.verdict.status).toBe('problems');
    expect(JSON.stringify(r)).not.toContain(INGEST);
    expect(r.inputs.dsn).toBe(`http://argus_pk_good…@${host}`);
  });

  it('wrong DSN host: the name does not resolve', async () => {
    const r = await runDoctor({ dsn: `https://${INGEST}@argus.nonexistent.invalid` });
    const c = byId(r, 'network:server');
    expect(c.status).toBe('fail');
    expect(c.cause).toMatch(/does not resolve \(ENOTFOUND|EAI_AGAIN\)/);
    expect(c.fix).toContain('host in the DSN');
  });

  it('wrong key kind and a revoked key', async () => {
    const argus = await fakeArgus({ revoked: ['argus_pk_revokedrevoked'] });
    const host = new URL(argus.url).host;
    const upload = await runDoctor({ dsn: `http://argus_up_secretsecret@${host}` });
    expect(byId(upload, 'network:dsn').cause).toBe("your DSN's key is an upload key: ingest refuses it (403), and it is a secret that must not ship in an app");
    expect(byId(upload, 'network:dsn').fix).toContain('`argus bootstrap`');
    expect(byId(upload, 'network:key').detail).toContain('403: this endpoint does not accept upload keys');
    expect(JSON.stringify(upload)).not.toContain('secretsecret');
    const garbled = await runDoctor({ dsn: 'http:\\/\\/argus_up_secretsecret@h' });
    expect(byId(garbled, 'network:dsn').status).toBe('fail');
    expect(JSON.stringify(garbled)).not.toContain('secretsecret');
    const revoked = await runDoctor({ dsn: `http://argus_pk_revokedrevoked@${host}` });
    expect(byId(revoked, 'network:key').status).toBe('fail');
    expect(byId(revoked, 'network:key').cause).toContain('revoked');
  });

  it('CORS with a fixed header list (an older Argus, a proxy answering the preflight): a header the page adds to every fetch would fail it', async () => {
    const argus = await fakeArgus({ cors: 'fixed-list' });
    const host = new URL(argus.url).host;
    const r = await runDoctor({ dsn: `http://${INGEST}@${host}`, appUrl: await fakeApp() });
    const cors = byId(r, 'network:cors');
    expect(cors.status).toBe('warn');
    expect(cors.cause).toContain('adds a header to every fetch');
    expect(cors.fix).toContain('Access-Control-Request-Headers');
  });

  it('CORS origin not allowed (a proxy in front of Argus answers the preflight) and a CSP without the Argus origin', async () => {
    const argus = await fakeArgus({ cors: 'proxy-blocks' });
    const host = new URL(argus.url).host;
    const app = await fakeApp("default-src 'self'; connect-src 'self' https://api.example.com");
    const r = await runDoctor({ dsn: `http://${INGEST}@${host}`, appUrl: app });
    const cors = byId(r, 'network:cors');
    expect(cors.status).toBe('fail');
    expect(cors.cause).toContain('the origin is not allowed');
    expect(cors.fix).toContain('Access-Control-Allow-Origin');
    const csp = byId(r, 'network:csp');
    expect(csp.status).toBe('fail');
    expect(csp.cause).toBe(`CSP blocks ${argus.url}: the browser refuses every send before it leaves the page`);
    expect(csp.fix).toBe(`add ${argus.url} to connect-src`);
  });

  it('CSP source matching', () => {
    const page = 'https://shop.example.com/';
    const t = 'https://argus.example.com/v1/events';
    expect(cspAllows("connect-src 'self'", t, page).allowed).toBe(false);
    expect(cspAllows("connect-src 'self' https://argus.example.com", t, page).allowed).toBe(true);
    expect(cspAllows('connect-src *.example.com', t, page).allowed).toBe(true);
    expect(cspAllows('connect-src https:', t, page).allowed).toBe(true);
    expect(cspAllows("default-src 'none'", t, page)).toMatchObject({ allowed: false, directive: 'default-src' });
    expect(cspAllows("script-src 'self'", t, page).allowed).toBe(true);
    expect(cspAllows('connect-src argus.example.com:8443', t, page).allowed).toBe(false);
  });

  it('DSN missing at runtime, and React Native without the native module and a durable queue (from a getDiagnostics() file)', async () => {
    const r = await runDoctor({
      diagnostics: { client_found: true, enabled: false, disabled_reason: 'no_dsn', inits: 1, copies: 1 },
      diagnosticsSource: 'diagnostics.json',
    });
    expect(byId(r, 'network:dsn').status).toBe('unknown');
    const c = byId(r, 'app:no_dsn');
    expect(c.status).toBe('fail');
    expect(c.fix).toContain('ARGUS_BROWSER_DSN');
    const rn = await runDoctor({
      diagnostics: {
        client_found: true, enabled: true, inits: 1, copies: 1, platform: 'android', release: 'app@1', artifact_set_id: 'a', dsn: 'https://argus_pk_ab…@h', key_kind: 'ingest',
        health: { queue_depth: 3, queue_bytes: 900, dropped: {}, delivered: 0, consecutive_failures: 0, circuit: 'closed', storage: 'memory', sample_rate: 1, sampled: true, ring_depth: 0, sdk_errors: 0,
          capabilities: { native_module: false, native_crash_capture: false, durable_spool: false } },
      },
    });
    expect(byId(rn, 'app:native_module_absent').status).toBe('fail');
    expect(byId(rn, 'app:queue_not_durable').status).toBe('warn');
    expect(byId(rn, 'server:diagnose').status).toBe('unknown');
  });

  it('static: an app whose code never initialises Argus', async () => {
    const dir = tree({ 'package.json': JSON.stringify({ name: 'svc', dependencies: { '@getargus/node': '0.5.0' }, scripts: { start: 'node index.js' } }), 'index.js': "console.log('hi')\n" });
    const r = await runDoctor({ dir });
    const init = r.checks.find((c) => c.id.endsWith(':init'))!;
    expect(init.status).toBe('fail');
    expect(init.fix).toContain('argus-build setup');
  });

  it('the CLI prints the grouped report and --json the documented schema; exit 1 on problems', async () => {
    const argus = await fakeArgus();
    const host = new URL(argus.url).host;
    const lines: string[] = [];
    const code = await main(['doctor', '--dsn', `http://${INGEST}@${host}`, '--project', 'app'], { out: (t) => lines.push(t), err: () => {}, env: { ARGUS_API_KEY: 'argus_rk_read' }, cwd: tree({}) });
    expect(code).toBe(1);
    expect(lines.join('\n')).toContain('the Argus server\n  FAIL  processing (worker): events are accepted but the symbolication lane has 340 job(s) due');
    const json: string[] = [];
    await main(['doctor', '--dsn', `http://${INGEST}@${host}`, '--json'], { out: (t) => json.push(t), err: () => {}, env: {}, cwd: tree({}) });
    const r = JSON.parse(json[0]!) as DoctorReport;
    expect(r.schema).toBe('argus.doctor');
    expect(r.verdict.unknown).toEqual(expect.arrayContaining(['app:sdk', 'server:diagnose']));
  });
});

describe('two hostnames: public ingest, private dashboard behind Cloudflare Access', () => {
  /** The ingest hostname of a split deployment: ingest and /health, 404 for everything else. */
  async function ingestOnly(): Promise<string> {
    return listen((req, res) => {
      if (req.url === '/health') {
        res.writeHead(200, { 'content-type': 'application/json' });
        return res.end('{"status":"ok"}');
      }
      if (req.url === '/v1/events' && req.method === 'POST') {
        res.writeHead(400, { 'content-type': 'application/json' });
        return res.end('{"error":{"code":"invalid_batch","message":"missing field"}}');
      }
      res.writeHead(404);
      res.end();
    });
  }
  const PRIVATE = 'https://argus.private.example';
  /** Real fetch for the ingest host; the private host answers as Access does (redirect to the team login). */
  const viaAccess: typeof fetch = async (input, init) => {
    const u = String(input instanceof Request ? input.url : input);
    if (u.startsWith(PRIVATE)) return new Response(null, { status: 302, headers: { location: 'https://argusteam.cloudflareaccess.com/cdn-cgi/access/login/argus.private.example?redirect_url=%2F' } });
    return fetch(input, init);
  };

  it('doctor: network checks use the DSN host; without --url the ingest host is named as such', async () => {
    const host = new URL(await ingestOnly()).host;
    const r = await runDoctor({ dsn: `http://${INGEST}@${host}`, readKey: 'argus_rk_read', project: 'app' });
    for (const id of ['network:dsn', 'network:server', 'network:key']) expect(byId(r, id).status, id).toBe('pass');
    const s = byId(r, 'server:diagnose');
    expect(s.status).toBe('unknown');
    expect(s.detail).toContain('it is the ingest hostname');
    expect(s.fix).toContain('--url');
  });

  it('doctor: the dashboard host behind Access is reported as such, not as a wrong key', async () => {
    const host = new URL(await ingestOnly()).host;
    for (const project of ['app', undefined]) {
      const r = await runDoctor({ dsn: `http://${INGEST}@${host}`, url: PRIVATE, readKey: 'argus_rk_read', ...(project ? { project } : {}), fetch: viaAccess });
      expect(byId(r, 'network:server').status).toBe('pass');
      const s = byId(r, 'server:diagnose');
      expect(s.status).toBe('unknown');
      expect(s.detail).toBe(`${PRIVATE} is behind Cloudflare Access: the read API is not reachable from here`);
    }
  });

  it('verify: health on the DSN host, the API host checked separately', async () => {
    const ingest = await ingestOnly();
    const dsn = `http://${INGEST}@${new URL(ingest).host}`;
    const base = { dsn, readKey: 'argus_rk_read', project: 'app', timeoutMs: 1000 };
    const behind = await checkDsn({ ...base, url: PRIVATE, fetch: viaAccess });
    expect(behind.status).toBe('fail');
    expect(behind.detail).toBe(`${PRIVATE} is behind Cloudflare Access`);
    const wrong = await checkDsn({ ...base, url: ingest.replace('127.0.0.1', 'localhost'), fetch });
    expect(wrong.status).toBe('fail');
    expect(wrong.cause).toContain('DSN host serves ingest only');
    const api = await listen((req, res) => {
      res.writeHead(req.url === '/api/v1/projects' ? 200 : 404, { 'content-type': 'application/json' });
      res.end('{"data":[{"slug":"app"}]}');
    });
    const ok = await checkDsn({ ...base, url: api, fetch });
    expect(ok.status).toBe('pass');
    expect(ok.detail).toBe(`events go to ${ingest}, the API is ${api}; the DSN is well-formed`);
    expect(isAccessLogin({ status: 200, url: 'https://argusteam.cloudflareaccess.com/cdn-cgi/access/login/x' })).toBe(true);
    expect(isAccessLogin({ status: 302, headers: new Headers({ location: 'https://cloudflareaccess.com.evil.example/' }) })).toBe(false);
  });
});

describe('doctor: headless Chrome that cannot start (Linux CI runners, containers)', () => {
  afterEach(cleanup);
  // A stand-in for Chrome: records its arguments, then dies the way Chrome does without a sandbox
  // (Ubuntu 23.10+ restricts unprivileged user namespaces), or with another error.
  const fakeChrome = (dir: string, mode: 'sandbox' | 'other'): string => {
    const bin = join(dir, 'chrome');
    const say =
      mode === 'sandbox'
        ? '[1:1:FATAL:zygote_host_impl_linux.cc(127)] No usable sandbox! If you are running on Ubuntu 23.10+ ...'
        : '[1:1:ERROR:platform.cc] Missing X server or $DISPLAY';
    writeFileSync(
      bin,
      [
        '#!/usr/bin/env node',
        `require('fs').appendFileSync(${JSON.stringify(join(dir, 'calls.txt'))}, process.argv.slice(2).join(' ') + '\\n');`,
        `process.stderr.write(${JSON.stringify(`${say}\n`)});`,
        'process.exit(1);',
        '',
      ].join('\n'),
    );
    chmodSync(bin, 0o755);
    return bin;
  };

  it('a sandbox failure is retried once with --no-sandbox, and the reason is reported', async () => {
    const dir = tree({});
    const res = await pageDiagnostics(fakeChrome(dir, 'sandbox'), 'http://127.0.0.1:9/', dir, 0);
    const calls = readFileSync(join(dir, 'calls.txt'), 'utf8').trim().split('\n');
    expect(calls).toHaveLength(2);
    expect(calls[0]).not.toContain('--no-sandbox');
    expect(calls[1]).toContain('--no-sandbox');
    expect('error' in res && res.error).toMatch(/No usable sandbox.*again with --no-sandbox/);
    expect(chromeSandboxUnavailable('No usable sandbox!')).toBe(true);
    // What Chrome prints in a container whose user is root (found by the first real pipeline run).
    expect(chromeSandboxUnavailable('[1:1:ERROR:zygote_host_impl_linux.cc(100)] Running as root without --no-sandbox is not supported. See https://crbug.com/638180.')).toBe(true);
    expect(chromeSandboxUnavailable('Missing X server')).toBe(false);
  });

  it('another failure is not retried and names what Chrome said, without waiting the full timeout', async () => {
    const dir = tree({});
    const t0 = Date.now();
    const res = await pageDiagnostics(fakeChrome(dir, 'other'), 'http://127.0.0.1:9/', dir, 0);
    expect(Date.now() - t0).toBeLessThan(10_000);
    expect(readFileSync(join(dir, 'calls.txt'), 'utf8').trim().split('\n')).toHaveLength(1);
    expect('error' in res && res.error).toMatch(/exited before it opened a page: Missing X server/);
  });
});
