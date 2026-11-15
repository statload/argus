/**
 * `argus-build doctor` — "why does Argus not show my error?" from every vantage point that can
 * be reached (docs/adr/0022, G5), as one report:
 *
 *   static   the app's code (`discover`): DSN wiring, init reached / reached twice, entry points,
 *            upload step, keys in the client bundle;
 *   network  from this machine: the DSN parses, its key is an ingest key, the server answers, the
 *            key is accepted (a probe that stores nothing), CORS for the app's origin, the app
 *            page's Content-Security-Policy;
 *   app      inside the running app: the SDK's own diagnosis (`getDiagnostics()`), read from a
 *            page in headless Chrome or from a JSON file the app wrote;
 *   server   the server's diagnosis of the project (`GET …/diagnose`) and, for one event or issue,
 *            the artifact diagnosis report.
 *
 * Every check is pass / warn / fail / unknown with its evidence, and a cause and a fix for every
 * fail and warn. Nothing is written; keys are only sent to the Argus server, and never printed.
 */
import { spawn } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { diagnose, diagnosticInput, keyKind, maskDsn, networkErrorCode, parseDsn, type DiagnosticInput, type SdkDiagnostics } from '@getargus/core';
import { discover } from './discover';
import { checkSymbolication, isAccessLogin } from './verify';

export const DOCTOR_SCHEMA = 'argus.doctor';

export type DoctorStatus = 'pass' | 'warn' | 'fail' | 'unknown';
export type Vantage = 'static' | 'network' | 'app' | 'server';

export interface DoctorCheck {
  id: string;
  vantage: Vantage;
  title: string;
  status: DoctorStatus;
  detail: string;
  cause?: string;
  fix?: string;
  evidence?: unknown;
}

export interface DoctorReport {
  schema: typeof DOCTOR_SCHEMA;
  schema_version: 1;
  generated_at: string;
  inputs: { dir?: string; dsn?: string; url?: string; project?: string; app_url?: string; event?: string; issue?: string; release?: string; minutes: number; read_key: boolean; diagnostics?: string; browser: boolean };
  verdict: { status: 'ok' | 'warnings' | 'problems'; summary: string; failed: string[]; warnings: string[]; unknown: string[] };
  checks: DoctorCheck[];
}

export interface DoctorOptions {
  dir?: string;
  dsn?: string;
  /** API base; default: the DSN's origin. */
  url?: string;
  readKey?: string;
  project?: string;
  appUrl?: string;
  /** Chrome binary: open --app-url and read the SDK's diagnosis inside the page. */
  browser?: string;
  workDir?: string;
  /** A getDiagnostics() result (JSON) the app wrote: any SDK, e.g. React Native. */
  diagnostics?: SdkDiagnostics | DiagnosticInput;
  diagnosticsSource?: string;
  event?: string;
  issue?: string;
  release?: string;
  platform?: string;
  minutes?: number;
  fetch?: typeof fetch;
  /** How long the page may run before its SDK is read (it sends on a timer). */
  pageWaitMs?: number;
  /** CSS selectors clicked in the page after it loaded (to trigger the error in question). */
  click?: string[];
}

const c = (vantage: Vantage, id: string, title: string, status: DoctorStatus, detail: string, extra: Partial<DoctorCheck> = {}): DoctorCheck => ({ id: `${vantage}:${id}`, vantage, title, status, detail, ...extra });

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

/* ---------------------------------------------------------------------------------- static */

export function staticChecks(dir: string): DoctorCheck[] {
  let report;
  try {
    report = discover({ dir });
  } catch (e) {
    return [c('static', 'discover', 'app code', 'unknown', `could not read ${dir}: ${e instanceof Error ? e.message : String(e)}`)];
  }
  if (report.apps.length === 0) return [c('static', 'discover', 'app code', 'unknown', `no app found under ${dir}`)];
  const out: DoctorCheck[] = [];
  for (const a of report.apps) {
    const where = report.apps.length > 1 ? `${a.path}: ` : '';
    const g = a.argus;
    out.push(
      g.initCount === 0
        ? c('static', `${a.name}:init`, `${where}Argus init`, 'fail', 'no Argus init call in the app', { cause: 'the SDK is never initialised, so nothing is sent', fix: 'run `argus-build setup` (or add init at each entry point)' })
        : c('static', `${a.name}:init`, `${where}Argus init`, 'pass', `${g.initCount} init call(s); DSN ${g.dsn.mode}${g.dsn.detail ? ` — ${g.dsn.detail}` : ''}`, { evidence: g.initSites }),
    );
    if (g.dsn.mode === 'none' && g.initCount > 0) out.push(c('static', `${a.name}:dsn`, `${where}DSN wiring`, 'fail', 'init receives no DSN', { cause: g.dsn.detail || 'no DSN option and no ARGUS_DSN read', fix: 'pass the DSN from the environment (ARGUS_DSN / ARGUS_BROWSER_DSN / EXPO_PUBLIC_ARGUS_DSN); `argus-build setup` wires it' }));
    for (const gap of a.gaps) {
      out.push(c('static', `${a.name}:${gap.id}`, `${where}${gap.id}`, gap.severity === 'high' ? 'fail' : 'warn', gap.message, { cause: gap.message, fix: gap.fix }));
    }
    if (a.gaps.length === 0) out.push(c('static', `${a.name}:gaps`, `${where}integration gaps`, 'pass', `every entry point connected, upload step ${g.artifactUpload.state}, build identity ${g.buildIdentity.state}`));
  }
  return out;
}

/* --------------------------------------------------------------------------------- network */

/** Does a CSP admit a request to `target` from a page at `page`? `undefined` = no CSP limits it. */
export function cspAllows(policy: string, target: string, page: string): { allowed: boolean; directive?: string; sources?: string[] } {
  const directives = new Map<string, string[]>();
  for (const part of policy.split(';')) {
    const [name, ...sources] = part.trim().split(/\s+/);
    if (name && !directives.has(name.toLowerCase())) directives.set(name.toLowerCase(), sources);
  }
  const directive = directives.has('connect-src') ? 'connect-src' : directives.has('default-src') ? 'default-src' : undefined;
  if (!directive) return { allowed: true };
  const sources = directives.get(directive)!;
  const t = new URL(target);
  const p = new URL(page);
  const ok = sources.some((src) => {
    const s = src.replace(/\/+$/, '');
    if (s === '*') return t.protocol === 'https:' || t.protocol === 'http:';
    if (s === "'self'") return t.origin === p.origin;
    if (/^[a-z][a-z0-9+.-]*:$/i.test(s)) return t.protocol === s.toLowerCase();
    if (s.startsWith("'")) return false;
    const m = /^(?:([a-z][a-z0-9+.-]*):\/\/)?(\*\.)?([^/:]+)(?::(\d+|\*))?/i.exec(s);
    if (!m) return false;
    const [, scheme, wild, host, port] = m;
    if (scheme && `${scheme.toLowerCase()}:` !== t.protocol) return false;
    if (!scheme && t.protocol !== p.protocol && !(p.protocol === 'http:' && t.protocol === 'https:')) return false;
    const hostOk = wild ? t.hostname.endsWith(`.${host!.toLowerCase()}`) : t.hostname === host!.toLowerCase();
    const defaultPort = t.protocol === 'https:' ? '443' : '80';
    const portOk = port === '*' || (port ?? defaultPort) === (t.port || defaultPort);
    return hostOk && portOk;
  });
  return { allowed: ok, directive, sources };
}

export async function networkChecks(o: DoctorOptions): Promise<{ checks: DoctorCheck[]; base?: string }> {
  const f = o.fetch ?? globalThis.fetch;
  const out: DoctorCheck[] = [];
  if (!o.dsn) {
    out.push(c('network', 'dsn', 'DSN', 'unknown', 'no DSN given (--dsn or ARGUS_DSN): the network path was not checked'));
    return { checks: out };
  }
  let dsn: { base: string; key: string };
  try {
    dsn = parseDsn(o.dsn);
  } catch (e) {
    out.push(c('network', 'dsn', 'DSN', 'fail', `the DSN does not parse (${maskDsn(o.dsn)})`, { cause: e instanceof Error ? e.message : String(e), fix: 'use the DSN `argus bootstrap` printed: https://<ingest key>@<host>[:port]' }));
    return { checks: out };
  }
  const kind = keyKind(dsn.key);
  out.push(
    kind === 'ingest'
      ? c('network', 'dsn', 'DSN', 'pass', `${maskDsn(o.dsn)} (ingest key)`)
      : c('network', 'dsn', 'DSN', 'fail', `${maskDsn(o.dsn)} holds ${kind === 'unknown' ? 'no Argus key' : `an ${kind} key`}`, {
          cause: kind === 'unknown' ? 'the part before @ is not an Argus key' : `your DSN's key is an ${kind} key: ingest refuses it (403), and it is a secret that must not ship in an app`,
          fix: 'use the ingest key shown by `argus bootstrap` (DSN line) or created by `argus key --kind ingest`; revoke the exposed key',
        }),
  );
  const base = dsn.base;
  try {
    const res = await f(`${base}/health`);
    let body: { status?: string } | undefined;
    try {
      body = (await res.json()) as { status?: string };
    } catch {
      body = undefined;
    }
    if (!res.ok || body?.status !== 'ok') {
      out.push(c('network', 'server', 'server reachable', 'fail', `${base}/health answered ${res.status}${body?.status ? '' : ' (not an Argus answer)'}`, { cause: 'the DSN host answers, but it is not an Argus server (another service, or a proxy in front rejects the path)', fix: 'fix the host / port in the DSN, or route /health, /v1/events to Argus in the proxy' }));
      return { checks: out, base };
    }
    out.push(c('network', 'server', 'server reachable', 'pass', `${base} is an Argus server`));
  } catch (e) {
    const code = networkErrorCode(e);
    const [kindOf, detail] = code.split(':', 2);
    const cause =
      kindOf === 'dns' ? `the DSN host ${new URL(base).hostname} does not resolve (${detail})` : kindOf === 'tls' ? `TLS to ${base} fails (${detail})` : kindOf === 'refused' ? `nothing accepts connections at ${base}` : `${base} cannot be reached (${code})`;
    const fix =
      kindOf === 'dns' ? 'fix the host in the DSN (typo, or an internal name used outside its network)' : kindOf === 'tls' ? 'serve Argus with a certificate clients trust, or fix https/port in the DSN' : 'start the server, or fix the host and port in the DSN';
    out.push(c('network', 'server', 'server reachable', 'fail', cause, { cause, fix, evidence: { code } }));
    return { checks: out, base };
  }
  // The key, without storing anything: credentials are checked before the body is parsed, so an
  // empty body answers 400 with a valid key. The probe header keeps it out of the diagnosis.
  try {
    const res = await f(`${base}/v1/events`, { method: 'POST', headers: { authorization: `Bearer ${dsn.key}`, 'content-type': 'application/json', 'x-argus-probe': '1' }, body: '{}' });
    let message = '';
    try {
      message = ((await res.json()) as { error?: { message?: string } }).error?.message ?? '';
    } catch {
      /* no body */
    }
    if (res.status === 400) out.push(c('network', 'key', 'ingest key accepted', 'pass', 'the server accepts the DSN key (probe stored nothing)'));
    else if (res.status === 401) out.push(c('network', 'key', 'ingest key accepted', 'fail', 'the server refuses the DSN key (401)', { cause: 'the key does not exist on this server, or was revoked (`argus diagnose` with a read key says which)', fix: 'use the current ingest key of the project: `argus key --kind ingest --project <p>` and put it into the DSN' }));
    else if (res.status === 403) out.push(c('network', 'key', 'ingest key accepted', 'fail', `the server refuses the DSN key (403: ${message || 'forbidden'})`, { cause: message || 'not an ingest key', fix: 'use the project\'s ingest key (prefix argus_pk_)' }));
    else out.push(c('network', 'key', 'ingest key accepted', 'warn', `the probe answered ${res.status}`, { cause: message || 'unexpected answer (rate limit / backpressure?)', fix: 'try again; `argus doctor` on the server' }));
  } catch (e) {
    out.push(c('network', 'key', 'ingest key accepted', 'unknown', `probe failed: ${networkErrorCode(e)}`));
  }
  if (o.appUrl) {
    const page = new URL(o.appUrl);
    // CORS: what the browser asks before every send from the app's origin, with one header more —
    // what a test harness, an extension or an injected script adds to every fetch of the page.
    // Argus allows any header name a preflight asks for on ingest (docs/security.md, "Ingest CORS").
    const extra = 'x-argus-doctor-extra';
    try {
      const res = await f(`${base}/v1/events`, { method: 'OPTIONS', headers: { origin: page.origin, 'access-control-request-method': 'POST', 'access-control-request-headers': `authorization,content-type,content-encoding,${extra}` } });
      const allowOrigin = res.headers.get('access-control-allow-origin');
      const allowHeaders = (res.headers.get('access-control-allow-headers') ?? '').toLowerCase().split(',').map((h) => h.trim());
      const originOk = allowOrigin === '*' || allowOrigin === page.origin;
      const headersOk = ['authorization', 'content-type'].every((h) => allowHeaders.includes(h));
      const extraOk = allowHeaders.includes(extra) || allowHeaders.includes('*');
      if (originOk && headersOk && extraOk && res.status < 400) out.push(c('network', 'cors', 'CORS for the app origin', 'pass', `${base} allows ${page.origin} (preflight ${res.status}), also with a header the page adds to every fetch`));
      else if (originOk && headersOk && res.status < 400)
        out.push(
          c('network', 'cors', 'CORS for the app origin', 'warn', `${base} allows ${page.origin}, but not a header the page adds to every fetch (allow-headers ${allowHeaders.filter(Boolean).join(', ')})`, {
            cause: 'a test harness, a browser extension, an injected script or a service worker that adds a header to every fetch makes the SDK\'s preflight fail: the event is not sent and the browser logs a CORS error. a current Argus allows any requested header name on ingest, so an older server or a proxy that answers the preflight with a fixed list answers here',
            fix: `upgrade Argus, or let OPTIONS ${base}/v1/events through to Argus unchanged (a proxy that answers it itself must echo Access-Control-Request-Headers into Access-Control-Allow-Headers)`,
            evidence: { status: res.status, allow_origin: allowOrigin, allow_headers: allowHeaders },
          }),
        );
      else
        out.push(
          c('network', 'cors', 'CORS for the app origin', 'fail', `the preflight from ${page.origin} answered ${res.status}, allow-origin ${allowOrigin ?? 'missing'}, allow-headers ${allowHeaders.filter(Boolean).join(', ') || 'missing'}`, {
            cause: `a browser at ${page.origin} cannot send to ${base}: ${!originOk ? 'the origin is not allowed' : 'the Authorization / Content-Type headers are not allowed'}. Argus itself allows every origin, so a proxy in front of it answers the preflight`,
            fix: `let OPTIONS ${base}/v1/events through to Argus unchanged (or have the proxy answer it with Access-Control-Allow-Origin: * and Access-Control-Allow-Headers: authorization, content-type, content-encoding and every name of Access-Control-Request-Headers)`,
            evidence: { status: res.status, allow_origin: allowOrigin, allow_headers: allowHeaders },
          }),
        );
    } catch (e) {
      out.push(c('network', 'cors', 'CORS for the app origin', 'unknown', `preflight failed: ${networkErrorCode(e)}`));
    }
    // CSP: the page's policy must let it connect to Argus.
    try {
      const res = await f(o.appUrl, { headers: { accept: 'text/html' } });
      const header = res.headers.get('content-security-policy');
      const html = await res.text();
      const meta = /<meta[^>]+http-equiv=["']?content-security-policy["']?[^>]*content=["']([^"']+)["']/i.exec(html)?.[1];
      const policy = header ?? meta;
      if (!policy) out.push(c('network', 'csp', 'Content-Security-Policy', 'pass', `${o.appUrl} sends no CSP: nothing restricts connect-src`));
      else {
        const v = cspAllows(policy, `${base}/v1/events`, o.appUrl);
        out.push(
          v.allowed
            ? c('network', 'csp', 'Content-Security-Policy', 'pass', `the page's CSP allows ${base}${v.directive ? ` (${v.directive})` : ''}`)
            : c('network', 'csp', 'Content-Security-Policy', 'fail', `the page's CSP (${header ? 'header' : 'meta tag'}) blocks ${base}: ${v.directive} ${v.sources!.join(' ')}`, {
                cause: `CSP blocks ${base}: the browser refuses every send before it leaves the page`,
                fix: `add ${base} to ${v.directive === 'connect-src' ? 'connect-src' : 'a connect-src directive (default-src applies now)'}`,
                evidence: { policy },
              }),
        );
      }
    } catch (e) {
      out.push(c('network', 'csp', 'Content-Security-Policy', 'unknown', `${o.appUrl} could not be fetched: ${networkErrorCode(e)}`));
    }
  }
  return { checks: out, base };
}

/* -------------------------------------------------------------------------------------- app */

const SEVERITY: Record<string, DoctorStatus> = { error: 'fail', warning: 'warn', info: 'pass' };

export function appChecks(d: SdkDiagnostics, source: string): DoctorCheck[] {
  const out: DoctorCheck[] = [];
  const summary = `${d.sdk.name ?? 'sdk'}@${d.sdk.version ?? '?'} ${d.enabled ? 'enabled' : `disabled (${d.disabled_reason ?? '?'})`}; DSN ${d.config.dsn ?? 'none'}; release ${d.config.release ?? 'none'}; queue ${d.queue.depth} (${d.queue.storage}); delivered ${d.transport.delivered}${d.transport.last_failure_detail ? `; last failure ${d.transport.last_failure_detail}` : ''}`;
  out.push(c('app', 'sdk', `SDK in ${source}`, d.problems.some((p) => p.severity === 'error') ? 'fail' : 'pass', summary, { evidence: d }));
  for (const p of d.problems) out.push(c('app', p.code, p.code.replace(/_/g, ' '), SEVERITY[p.severity] ?? 'warn', p.message, p.severity === 'info' ? {} : { cause: p.message, fix: p.fix }));
  return out;
}

/** What Argus keeps for the page's origin, by name: `IndexedDB x`, `localStorage x`, `sessionStorage x`, `cookie x`; `listed: false` when databases cannot be listed. */
export interface DeviceStorage {
  found: string[];
  listed: boolean;
}

/** Runs in the page (serialized); opens nothing. */
export async function deviceStorage(): Promise<DeviceStorage> {
  const g = globalThis as unknown as Record<string, any>;
  const found: string[] = [];
  const add = async (kind: string, f: () => unknown): Promise<boolean> => {
    try {
      for (const n of (await f()) as string[]) if (/^argus[._-]/i.test(n)) found.push(`${kind} ${n}`);
      return true;
    } catch {
      return false;
    }
  };
  const listed = await add('IndexedDB', async () => (await g.indexedDB.databases()).map((d: { name: string }) => d.name));
  await add('localStorage', () => Object.keys(g.localStorage));
  await add('sessionStorage', () => Object.keys(g.sessionStorage));
  await add('cookie', () => String(g.document.cookie).split(/; */).map((c) => c.split('=')[0]));
  return { found, listed };
}

/** "Nothing stored on this device", or what is (a warning when the SDK is not active). */
export function storageChecks(d: Pick<SdkDiagnostics, 'enabled' | 'disabled_reason' | 'capabilities'>, s: DeviceStorage, source: string): DoctorCheck[] {
  const why = d.enabled ? (d.capabilities.consent === 'withheld' ? 'consent withheld' : '') : `SDK disabled${d.disabled_reason === 'no_dsn' ? ': no DSN' : ` (${d.disabled_reason})`}`;
  const n = s.found.length;
  const detail = n ? `${why ? `${why}, but ` : ''}stored on this device: ${s.found.join(', ')}` : `${why ? `${why}; ` : ''}nothing stored on this device${s.listed ? '' : ' (IndexedDB not listable)'}`;
  return [c('app', 'device_storage', `storage in ${source}`, n ? (why ? 'warn' : 'pass') : s.listed ? 'pass' : 'unknown', detail, { evidence: s })];
}

/**
 * Chrome's own words when its sandbox cannot start (no unprivileged user namespaces, no SUID
 * helper), or when it refuses to start as root with the sandbox on (the default user of most
 * containers).
 */
export function chromeSandboxUnavailable(stderr: string): boolean {
  return /no usable sandbox|setuid sandbox|sandbox_host_linux|credentials\.cc|operation not permitted.*namespace|running as root without --no-sandbox/i.test(stderr);
}

export interface LaunchedChrome {
  proc: ReturnType<typeof spawn>;
  target?: { webSocketDebuggerUrl: string };
  stderr: string;
  exited: boolean;
}

/**
 * Starts headless Chrome and waits (at most 20 s, or until it exits) for its DevTools page target.
 * `port` 0: Chrome picks a free port and names it in `<user data dir>/DevToolsActivePort`.
 */
export async function launchChrome(chrome: string, workDir: string, noSandbox: boolean, port: number = 9400 + Math.floor(Math.random() * 400)): Promise<LaunchedChrome> {
  const dataDir = join(workDir, port ? `chrome-doctor-${port}` : `chrome-proof-${process.pid}-${Date.now().toString(36)}${noSandbox ? '-ns' : ''}`);
  const args = ['--headless=new', `--remote-debugging-port=${port}`, `--user-data-dir=${dataDir}`];
  if (noSandbox) args.push('--no-sandbox');
  args.push('about:blank');
  const proc = spawn(chrome, args, { stdio: ['ignore', 'ignore', 'pipe'] });
  const out: LaunchedChrome = { proc, stderr: '', exited: false };
  proc.stderr?.on('data', (d: Buffer) => {
    if (out.stderr.length < 8192) out.stderr += d.toString('utf8');
  });
  proc.on('exit', () => (out.exited = true));
  proc.on('error', (e) => {
    out.exited = true;
    out.stderr += String(e.message);
  });
  for (let i = 0; i < 100 && !out.target && !out.exited; i++) {
    await sleep(200);
    try {
      const at = port || Number(readFileSync(join(dataDir, 'DevToolsActivePort'), 'utf8').split('\n')[0]);
      if (!at) continue;
      out.target = ((await (await fetch(`http://127.0.0.1:${at}/json`)).json()) as { type: string; webSocketDebuggerUrl: string }[]).find((t) => t.type === 'page');
    } catch {
      /* not up yet */
    }
  }
  return out;
}

/** Last line Chrome wrote that says something (its stderr is mostly noise). */
export function chromeReason(stderr: string): string {
  const lines = stderr.split('\n').map((l) => l.trim()).filter(Boolean);
  const telling = lines.filter((l) => /error|fatal|sandbox|denied|not found|cannot/i.test(l));
  return (telling[telling.length - 1] ?? lines[lines.length - 1] ?? 'no output').replace(/^\[[^\]]*\]\s*/, '').slice(0, 240);
}

/**
 * Opens the app in headless Chrome and runs the SDK's fact collection inside the page. Where
 * Chrome's sandbox cannot start (Ubuntu 23.10+ restricts unprivileged user namespaces; containers),
 * Chrome exits at once; the page is then read with `--no-sandbox`, which the result says
 * (`browserNote`): doctor only opens the URL it is given.
 */
export async function pageDiagnostics(
  chrome: string,
  appUrl: string,
  workDir: string,
  waitMs = 6000,
  click: string[] = [],
): Promise<(SdkDiagnostics & { browserNote?: string; storage?: DeviceStorage }) | { error: string }> {
  let launched = await launchChrome(chrome, workDir, false);
  let browserNote: string | undefined;
  if (!launched.target && launched.exited && chromeSandboxUnavailable(launched.stderr)) {
    const first = chromeReason(launched.stderr);
    launched = await launchChrome(chrome, workDir, true);
    browserNote = `Chrome's sandbox is not available on this machine (${first}); the page was read with --no-sandbox`;
    if (!launched.target) {
      launched.proc.kill();
      return { error: `Chrome did not start: ${first}; again with --no-sandbox: ${chromeReason(launched.stderr)}` };
    }
  }
  const proc = launched.proc;
  try {
    const target = launched.target;
    if (!target) return { error: launched.exited ? `Chrome exited before it opened a page: ${chromeReason(launched.stderr)}` : 'Chrome did not open its DevTools endpoint within 20 s' };
    const WS = (globalThis as unknown as { WebSocket?: new (url: string) => WebSocket }).WebSocket;
    if (!WS) return { error: 'this Node has no WebSocket (Node 22+ needed)' };
    const ws = new WS(target.webSocketDebuggerUrl);
    await new Promise((r) => (ws.onopen = r));
    let id = 0;
    const pending = new Map<number, (v: unknown) => void>();
    ws.onmessage = (m) => {
      const d = JSON.parse(String(m.data)) as { id?: number };
      if (d.id) pending.get(d.id)?.(d);
    };
    const send = (method: string, params: Record<string, unknown> = {}): Promise<unknown> =>
      new Promise((r) => {
        pending.set(++id, r);
        ws.send(JSON.stringify({ id, method, params }));
      });
    await send('Page.enable');
    await send('Page.navigate', { url: appUrl });
    await sleep(Math.min(waitMs, 3000));
    for (const sel of click) {
      await send('Runtime.evaluate', { expression: `document.querySelector(${JSON.stringify(sel)})?.click()` });
      await sleep(1500);
    }
    await sleep(Math.max(0, waitMs - 3000));
    // The collection code is the SDK's own (`diagnosticInput`), run in the page: it reads the
    // client the page's bundle created through the process-wide slot.
    const r = (await send('Runtime.evaluate', { expression: `(${diagnosticInput.toString()})()`, awaitPromise: true, returnByValue: true })) as {
      result?: { result?: { value?: DiagnosticInput }; exceptionDetails?: { text?: string } };
    };
    const st = (await send('Runtime.evaluate', { expression: `(${deviceStorage.toString()})()`, awaitPromise: true, returnByValue: true })) as { result?: { result?: { value?: DeviceStorage } } };
    ws.close();
    const input = r.result?.result?.value;
    if (!input) return { error: `the page could not be read: ${r.result?.exceptionDetails?.text ?? 'no result'}` };
    const result: SdkDiagnostics & { browserNote?: string; storage?: DeviceStorage } = diagnose(input);
    if (browserNote) result.browserNote = browserNote;
    const storage = st.result?.result?.value;
    if (storage) result.storage = storage;
    return result;
  } finally {
    proc.kill();
  }
}

/* ----------------------------------------------------------------------------------- server */

interface ServerCheck {
  id: string;
  title: string;
  status: 'pass' | 'warn' | 'fail' | 'unknown';
  summary: string;
  cause?: string;
  fix?: string;
  evidence?: unknown;
}

export async function serverChecks(o: DoctorOptions, base: string | undefined): Promise<DoctorCheck[]> {
  const url = (o.url ?? base)?.replace(/\/+$/, '');
  if (!url) return [c('server', 'diagnose', 'server diagnosis', 'unknown', 'no server URL (--url or a DSN)')];
  if (!o.readKey) return [c('server', 'diagnose', 'server diagnosis', 'unknown', 'no read key (ARGUS_API_KEY): the server side was not asked (what arrived, what was refused, the worker)')];
  const f = o.fetch ?? globalThis.fetch;
  // Two hostnames (docs/operations.md "Production with a private dashboard"): the DSN host serves
  // ingest only, and the dashboard host may sit behind Cloudflare Access.
  const unreachableApi = (res: Response): DoctorCheck | undefined => {
    if (isAccessLogin(res))
      return c('server', 'diagnose', 'server diagnosis', 'unknown', `${url} is behind Cloudflare Access: the read API is not reachable from here`, {
        cause: 'the dashboard / API hostname is private (Cloudflare Access); a read key alone does not pass it',
        fix: 'open the project\'s Diagnose page in the dashboard (same checks), or run the doctor where the API is reachable; the network checks above used the DSN host and are unaffected',
      });
    if (res.status === 404 && !o.url)
      return c('server', 'diagnose', 'server diagnosis', 'unknown', `${url} has no read API (404): it is the ingest hostname`, {
        cause: 'with two hostnames the DSN host serves ingest only; the API is on the dashboard hostname',
        fix: 'pass --url <dashboard URL> (the ARGUS_URL of your uploads)',
      });
    return undefined;
  };
  let project = o.project;
  if (!project) {
    try {
      const res = await f(`${url}/api/v1/projects`, { headers: { authorization: `Bearer ${o.readKey}` } });
      const refused = unreachableApi(res);
      if (refused) return [refused];
      const list = ((await res.json()) as { data?: { slug: string }[] }).data ?? [];
      if (list.length === 1) project = list[0]!.slug;
      else return [c('server', 'diagnose', 'server diagnosis', 'unknown', `the read key sees ${list.length} projects: pass --project`)];
    } catch (e) {
      return [c('server', 'diagnose', 'server diagnosis', 'unknown', `${url} could not be asked: ${networkErrorCode(e)}`)];
    }
  }
  const q = new URLSearchParams({ minutes: String(o.minutes ?? 60) });
  if (o.event) q.set('event_id', o.event);
  if (o.release) q.set('release', o.release);
  if (o.platform) q.set('platform', o.platform);
  let body: { data?: { checks?: ServerCheck[]; verdict?: { summary?: string } }; error?: { message?: string } } | undefined;
  let status = 0;
  try {
    const res = await f(`${url}/api/v1/projects/${encodeURIComponent(project)}/diagnose?${q}`, { headers: { authorization: `Bearer ${o.readKey}` } });
    const refused = unreachableApi(res);
    if (refused) return [refused];
    status = res.status;
    body = (await res.json()) as typeof body;
  } catch (e) {
    return [c('server', 'diagnose', 'server diagnosis', 'unknown', `${url} could not be asked: ${networkErrorCode(e)}`)];
  }
  if (status !== 200 || !body?.data?.checks) {
    return [c('server', 'diagnose', 'server diagnosis', status === 401 || status === 403 ? 'fail' : 'unknown', `the diagnosis answered ${status}${body?.error?.message ? `: ${body.error.message}` : ''}`, status === 401 || status === 403 ? { cause: 'the read key is wrong, revoked, or not a read key', fix: 'use the read key `argus bootstrap` printed (ARGUS_API_KEY)' } : {})];
  }
  const out = body.data.checks.map((s) => {
    const extra: Partial<DoctorCheck> = { evidence: s.evidence };
    if (s.cause) extra.cause = s.cause;
    if (s.fix) extra.fix = s.fix;
    return c('server', s.id, s.title, s.status, s.summary, extra);
  });
  if (o.event || o.issue) {
    // The artifact diagnosis (G7) for the event or issue asked about.
    for (const r of await checkSymbolication({ url, readKey: o.readKey, project, fetch: f }, o.event ? { event: o.event } : { issue: o.issue! })) {
      const extra: Partial<DoctorCheck> = {};
      if (r.cause) extra.cause = r.cause;
      if (r.fix) extra.fix = r.fix;
      out.push(c('server', `artifact:${r.id}`, r.title, r.status === 'skip' ? 'unknown' : r.status, r.detail, extra));
    }
  }
  return out;
}

/* ----------------------------------------------------------------------------------- report */

export async function runDoctor(o: DoctorOptions): Promise<DoctorReport> {
  const checks: DoctorCheck[] = [];
  if (o.dir) checks.push(...staticChecks(o.dir));
  const net = await networkChecks(o);
  checks.push(...net.checks);
  if (o.diagnostics) {
    const d = 'schema' in o.diagnostics && o.diagnostics.schema === 'argus.sdk-diagnostics' ? (o.diagnostics as SdkDiagnostics) : diagnose(o.diagnostics as DiagnosticInput);
    checks.push(...appChecks(d, o.diagnosticsSource ?? 'the app'));
  }
  if (o.browser && o.appUrl) {
    const d = await pageDiagnostics(o.browser, o.appUrl, o.workDir ?? '.', o.pageWaitMs, o.click);
    if ('error' in d) checks.push(c('app', 'page', `SDK in ${o.appUrl}`, 'unknown', d.error));
    else {
      const { browserNote, storage, ...diagnostics } = d;
      if (browserNote) checks.push(c('app', 'browser', 'headless Chrome', 'pass', browserNote));
      checks.push(...appChecks(diagnostics, o.appUrl));
      if (storage) checks.push(...storageChecks(diagnostics, storage, o.appUrl));
    }
  } else if (!o.diagnostics) {
    checks.push(c('app', 'sdk', 'SDK in the running app', 'unknown', 'not read: pass --app-url with --browser <chrome> (web), or --diagnostics <file> with the JSON of getDiagnostics() (any SDK, e.g. React Native on a device)'));
  }
  checks.push(...(await serverChecks(o, net.base)));
  const ids = (s: DoctorStatus): string[] => checks.filter((x) => x.status === s).map((x) => x.id);
  const first = checks.find((x) => x.status === 'fail') ?? checks.find((x) => x.status === 'warn');
  const failed = ids('fail');
  const inputs: DoctorReport['inputs'] = { minutes: o.minutes ?? 60, read_key: !!o.readKey, browser: !!o.browser };
  if (o.dir) inputs.dir = o.dir;
  if (o.dsn) inputs.dsn = maskDsn(o.dsn);
  for (const k of ['url', 'project', 'event', 'issue', 'release'] as const) if (o[k]) inputs[k] = o[k];
  if (o.appUrl) inputs.app_url = o.appUrl;
  if (o.diagnosticsSource) inputs.diagnostics = o.diagnosticsSource;
  return {
    schema: DOCTOR_SCHEMA,
    schema_version: 1,
    generated_at: new Date().toISOString(),
    inputs,
    verdict: {
      status: failed.length ? 'problems' : first ? 'warnings' : 'ok',
      summary: first ? `${first.title}: ${first.cause ?? first.detail}` : 'no problem found from the vantage points that were reached',
      failed,
      warnings: ids('warn'),
      unknown: ids('unknown'),
    },
    checks,
  };
}

const MARK: Record<DoctorStatus, string> = { pass: 'PASS', warn: 'WARN', fail: 'FAIL', unknown: '  ? ' };
const VANTAGE: Record<Vantage, string> = { static: 'the app code', network: 'the network path (from this machine)', app: 'inside the running app', server: 'the Argus server' };

export function renderDoctor(r: DoctorReport): string {
  const out = ['Argus doctor — why does Argus not show the error?', ''];
  for (const v of ['static', 'network', 'app', 'server'] as const) {
    const list = r.checks.filter((x) => x.vantage === v);
    if (list.length === 0) continue;
    out.push(`${VANTAGE[v]}`);
    for (const x of list) {
      out.push(`  ${MARK[x.status]}  ${x.title}: ${x.detail}`);
      if ((x.status === 'fail' || x.status === 'warn') && x.cause && x.cause !== x.detail) out.push(`        cause: ${x.cause}`);
      if ((x.status === 'fail' || x.status === 'warn') && x.fix) out.push(`        fix:   ${x.fix}`);
    }
    out.push('');
  }
  out.push(`${r.verdict.status === 'ok' ? 'OK' : r.verdict.status === 'warnings' ? 'WARNINGS' : 'PROBLEMS'}: ${r.verdict.summary}`);
  if (r.verdict.unknown.length) out.push(`not checked (unknown): ${r.verdict.unknown.join(', ')}`);
  return out.join('\n');
}
