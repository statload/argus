/**
 * Runtime checks against a real Argus: is the DSN usable, does an event arrive, does it carry a
 * release / build identity, does it resolve to the expected source line, does a browser error
 * join the backend trace. Each check is a function returning a `CheckResult` with the cause and
 * the fix when it fails, so a later app-side `doctor` can call them one by one.
 *
 * Keys come from flags or the environment and are only sent to the Argus server; nothing is
 * written anywhere.
 */
import { spawn } from 'node:child_process';
import { join } from 'node:path';
import { captureException, flush, init, MemorySpool, parseDsn } from '@getargus/core';
import { readText } from './fsx';

export type CheckStatus = 'pass' | 'fail' | 'skip';

export interface CheckResult {
  id: string;
  title: string;
  status: CheckStatus;
  detail: string;
  cause?: string;
  fix?: string;
  link?: string;
}

export interface VerifyContext {
  dsn: string;
  /** API base URL; default: the DSN's origin. */
  url: string;
  readKey: string | undefined;
  project: string | undefined;
  fetch: typeof fetch;
  /** How long to wait for an event to be stored and processed. */
  timeoutMs: number;
}

const pass = (id: string, title: string, detail: string, link?: string): CheckResult => ({ id, title, status: 'pass', detail, ...(link ? { link } : {}) });
const fail = (id: string, title: string, detail: string, cause: string, fix: string): CheckResult => ({ id, title, status: 'fail', detail, cause, fix });
const skip = (id: string, title: string, detail: string): CheckResult => ({ id, title, status: 'skip', detail });

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

async function api<T>(ctx: VerifyContext, path: string): Promise<{ status: number; body: T | undefined }> {
  const res = await ctx.fetch(`${ctx.url}/api/v1${path}`, { headers: { authorization: `Bearer ${ctx.readKey}` } });
  let body: T | undefined;
  try {
    body = (await res.json()) as T;
  } catch {
    body = undefined;
  }
  return { status: res.status, body };
}

/* ------------------------------------------------------------------------------ DSN and server */

/**
 * Whether a response is Cloudflare Access's login instead of Argus: a private dashboard
 * (docs/operations.md "Production with a private dashboard") answers every API request from outside
 * with a redirect to `<team>.cloudflareaccess.com`, which fetch follows to a 200 HTML page.
 */
export function isAccessLogin(res: { url?: string; status: number; headers?: { get(name: string): string | null } }): boolean {
  const host = (u: string | null | undefined): string => {
    try {
      return u ? new URL(u).hostname.toLowerCase() : '';
    } catch {
      return '';
    }
  };
  return host(res.url).endsWith('.cloudflareaccess.com') || (res.status >= 300 && res.status < 400 && host(res.headers?.get('location')).endsWith('.cloudflareaccess.com'));
}

export async function checkDsn(ctx: VerifyContext): Promise<CheckResult> {
  const title = 'DSN and server';
  let base: string;
  try {
    base = parseDsn(ctx.dsn).base;
  } catch (e) {
    return fail('dsn', title, 'the DSN does not parse', e instanceof Error ? e.message : String(e), 'use the DSN `argus bootstrap` printed: https://<ingest key>@<host>');
  }
  // The DSN host is where events go; the API URL may be another host (a split deployment: public
  // ingest hostname, private dashboard), so each is asked for what it serves.
  try {
    const res = await ctx.fetch(`${base}/health`);
    if (!res.ok) return fail('dsn', title, `${base}/health answered ${res.status}`, 'the DSN host answers but is not an Argus server (or a proxy rejects the request)', 'check the host part of the DSN');
  } catch (e) {
    return fail('dsn', title, `${base} is not reachable`, e instanceof Error ? e.message : String(e), 'start the server, or fix the host and port in the DSN');
  }
  if (ctx.url !== base) {
    try {
      const res = await ctx.fetch(`${ctx.url}/api/v1/projects`, { headers: ctx.readKey ? { authorization: `Bearer ${ctx.readKey}` } : {} });
      if (isAccessLogin(res))
        return fail('dsn', title, `${ctx.url} is behind Cloudflare Access`, 'the dashboard / API hostname is private: from here the read API answers with the Access login, so arrival cannot be checked', 'check arrival in the dashboard (Access login in the browser), or run `install.sh verify` on the server, which reaches the API without Access');
      if (res.status === 404) return fail('dsn', title, `${ctx.url}/api/v1/projects answered 404`, 'the API URL is not the dashboard hostname (with two hostnames the DSN host serves ingest only)', 'pass --url / ARGUS_URL = the dashboard URL');
    } catch (e) {
      return fail('dsn', title, `${ctx.url} is not reachable`, e instanceof Error ? e.message : String(e), 'fix --url / ARGUS_URL');
    }
    return pass('dsn', title, `events go to ${base}, the API is ${ctx.url}; the DSN is well-formed`);
  }
  return pass('dsn', title, `${ctx.url} is an Argus server and the DSN is well-formed`);
}

export async function checkReadKey(ctx: VerifyContext): Promise<CheckResult> {
  const title = 'read key and project';
  if (!ctx.readKey) return skip('read-key', title, 'no read key (ARGUS_API_KEY / --read-key-env): arrival cannot be checked');
  const { status, body } = await api<{ data?: { slug: string }[] }>(ctx, '/projects');
  if (status === 401 || status === 403) return fail('read-key', title, `the API answered ${status}`, 'the read key is wrong, revoked, or not a read key', 'use the read key `argus bootstrap` printed (ARGUS_API_KEY)');
  const slugs = (body?.data ?? []).map((p) => p.slug);
  if (!ctx.project) {
    if (slugs.length === 1) ctx.project = slugs[0];
    else return fail('read-key', title, `the key sees ${slugs.length} projects`, 'the project cannot be chosen', `pass --project (one of ${slugs.join(', ') || 'none'})`);
  } else if (!slugs.includes(ctx.project)) return fail('read-key', title, `project ${ctx.project} is not visible to this key`, 'wrong project slug or a key of another project', `use one of: ${slugs.join(', ') || 'none'}`);
  return pass('read-key', title, `project ${ctx.project}`);
}

/* ------------------------------------------------------------------------------ events */

interface Issue {
  id: string;
  title: string;
  platform: string;
  sample_event_ids?: string[];
}

interface StoredEvent {
  raw: { release?: string; artifact_set_id?: string; trace_id?: string; exception?: { values?: { stack?: { raw?: string } }[] } };
  derived?: { exceptions?: { frames?: { file?: string; line?: number; function?: string; status?: string; artifact?: unknown }[] }[]; detail?: string } | null;
  symbolication_status?: string;
}

/** Polls the issue list for one whose title contains `needle`; returns it with its first event once processed. */
export async function waitForIssue(ctx: VerifyContext, needle: string, platform?: string): Promise<{ issue: Issue; event: StoredEvent } | undefined> {
  const deadline = Date.now() + ctx.timeoutMs;
  while (Date.now() < deadline) {
    const { body } = await api<{ data?: Issue[] }>(ctx, `/projects/${ctx.project}/issues?limit=100&q=${encodeURIComponent(needle)}`);
    const hit = (body?.data ?? []).find((i) => i.title.includes(needle) && (!platform || i.platform === platform));
    if (hit) {
      const detail = (await api<{ data?: Issue }>(ctx, `/projects/${ctx.project}/issues/${hit.id}`)).body?.data;
      const id = detail?.sample_event_ids?.[0];
      if (id) {
        const ev = (await api<{ data?: StoredEvent }>(ctx, `/projects/${ctx.project}/events/${id}`)).body?.data;
        if (ev && ev.symbolication_status !== 'pending') return { issue: hit, event: ev };
      }
    }
    await sleep(1000);
  }
  return undefined;
}

export const issueLink = (ctx: VerifyContext, issue: Issue): string => `${ctx.url}/p/${ctx.project}/issues/${issue.id}`;

/** Sends one clearly labelled error from this process (proves DSN → ingest → storage, not the app's wiring). */
export async function checkIngest(ctx: VerifyContext, nonce: string, release: string | undefined): Promise<CheckResult> {
  const title = 'test event from argus-build';
  const message = `Argus setup test event (argus-build verify) ${nonce}`;
  init({ dsn: ctx.dsn, platform: 'node', sdk: { name: 'argus-build-verify', version: '0.8.0' }, sessions: false, spool: new MemorySpool(), environment: 'argus-verify', ...(release ? { release } : {}) });
  captureException(new Error(message), { mechanism: 'explicit', handled: true, attributes: { argus_verify: true } });
  const delivered = await flush(10_000);
  if (!delivered) return fail('ingest', title, 'the event was not accepted within 10 s', 'the ingest key in the DSN is wrong or revoked, or the server rejects the project (quota)', 'use the DSN of this project; `argus doctor` on the server shows ingest problems');
  if (!ctx.readKey || !ctx.project) return pass('ingest', title, 'accepted by the server (arrival not checked: no read key)');
  const hit = await waitForIssue(ctx, nonce);
  if (!hit) return fail('ingest', title, `accepted, but no issue "${message}" appeared within ${ctx.timeoutMs / 1000} s`, 'the server worker is not processing events', 'run the worker (`argus all` or `argus worker`) and check `argus doctor`');
  return pass('ingest', title, `stored as issue "${hit.issue.title}"`, issueLink(ctx, hit.issue));
}

export interface Expectation {
  /** Text the issue title contains. */
  title: string;
  /** Expected original source file (suffix match) and line. */
  file?: string;
  line?: number;
  platform?: string;
  /** Require a release on the event. Default true. */
  release?: boolean;
}

/** Arrival, release / build identity and source line of an error the app itself produced. */
export async function checkAppError(ctx: VerifyContext, id: string, exp: Expectation): Promise<CheckResult[]> {
  const out: CheckResult[] = [];
  const t = (s: string): string => `${exp.title} — ${s}`;
  const hit = await waitForIssue(ctx, exp.title, exp.platform);
  if (!hit) {
    out.push(fail(`${id}:arrived`, t('arrived'), `no issue containing "${exp.title}"${exp.platform ? ` (${exp.platform})` : ''} within ${ctx.timeoutMs / 1000} s`, 'the app did not send it: the SDK is not initialised in that runtime, its DSN is unset there, or the error never happened', 'run `argus-build discover` for the entry point, and check ARGUS_DSN / ARGUS_BROWSER_DSN in the environment the app runs with'));
    return out;
  }
  const link = issueLink(ctx, hit.issue);
  out.push(pass(`${id}:arrived`, t('arrived'), `issue "${hit.issue.title}" (${hit.issue.platform})`, link));
  const ev = hit.event;
  if (exp.release !== false) {
    out.push(ev.raw.release ? pass(`${id}:release`, t('release'), `release ${ev.raw.release}`) : fail(`${id}:release`, t('release'), 'the event has no release', 'nothing set a release in that runtime', 'set ARGUS_RELEASE where the app runs (or pass release to init)'));
  }
  if (exp.file) {
    const frames = (ev.derived?.exceptions ?? []).flatMap((e) => e.frames ?? []);
    const at = frames.find((f) => f.file && (f.file === exp.file || f.file.endsWith(`/${exp.file}`) || exp.file!.endsWith(f.file)) && (exp.line === undefined || f.line === exp.line));
    const want = `${exp.file}${exp.line ? `:${exp.line}` : ''}`;
    if (at) out.push(pass(`${id}:source`, t('source line'), `resolved to ${at.file}:${at.line}${at.function ? ` ${at.function}` : ''} (symbolication ${ev.symbolication_status}${at.artifact ? ', artifact matched' : ''})`, link));
    else {
      const rawStack = (ev.raw.exception?.values ?? []).map((v) => v.stack?.raw ?? '').join('\n');
      const inRaw = exp.line !== undefined && new RegExp(`${exp.file!.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}:${exp.line}:\\d+`).test(rawStack);
      if (inRaw) out.push(pass(`${id}:source`, t('source line'), `the stack already names ${want} (no build step: the runtime runs the sources; symbolication ${ev.symbolication_status})`, link));
      else {
        const status = ev.symbolication_status ?? 'unknown';
        const [cause, fix] =
          status === 'missing_artifact'
            ? ['no artifact was uploaded for the build the event names', 'upload the build\'s source maps: `next build` with ARGUS_URL + ARGUS_UPLOAD_KEY set (withArgus), or `argus-build upload …`']
            : !ev.raw.artifact_set_id && status !== 'premapped'
              ? ['the event carries no artifact set id, so no source map can be chosen', 'wrap the build config with withArgus (next.config / metro.config), or pass artifactSetId to init']
              : status === 'invalid_artifact'
                ? ['the uploaded artifact does not belong to this bundle', 'upload the maps of exactly the build that is deployed']
                : [`symbolication ended as ${status}${ev.derived?.detail ? ` (${ev.derived.detail})` : ''}`, 'see `argus event <id>` for the frame-level reasons'];
        const top = frames.find((f) => f.file);
        out.push(fail(`${id}:source`, t('source line'), `expected ${want}; top frame ${top ? `${top.file}:${top.line}` : 'none'}`, cause, fix));
      }
    }
  }
  return out;
}

/** Does the browser error's trace contain the backend's spans? */
export async function checkTraceLink(ctx: VerifyContext, browserTitle: string): Promise<CheckResult> {
  const title = 'browser error linked to the backend trace';
  const hit = await waitForIssue(ctx, browserTitle, 'web');
  if (!hit) return skip('trace', title, 'no browser error to look at');
  const traceId = hit.event.raw.trace_id;
  if (!traceId) return fail('trace', title, 'the browser error has no trace id', 'the error was not tied to a request (no `cause` / response)', 'throw with `{ cause: response }` or call linkErrorToResponse(err, res)');
  const { body } = await api<{ coverage?: { platforms?: string[] } }>(ctx, `/projects/${ctx.project}/traces/${traceId}`);
  const platforms = new Set(body?.coverage?.platforms ?? []);
  if (platforms.has('node') && platforms.has('web')) return pass('trace', title, `trace ${traceId} holds browser and server spans`, `${ctx.url}/p/${ctx.project}/traces/${traceId}`);
  return fail('trace', title, `trace ${traceId} holds ${[...platforms].join(', ') || 'no spans'}`, 'the server did not continue the browser\'s trace (no traceparent, or the server SDK is not initialised)', 'keep the request same-origin (or list the API in tracePropagationTargets) and check next:server in `argus-build discover`');
}

/* ------------------------------------------------------------------------------ the app */

/** The line of a marker comment in a file the setup generated. */
export function markerLine(file: string, marker: string): number | undefined {
  const text = readText(file);
  if (text === undefined) return undefined;
  const i = text.split('\n').findIndex((l) => l.includes(marker));
  return i === -1 ? undefined : i + 1;
}

/**
 * Calls the app's check route: `/api/argus-verify` (Next.js: the route setup generates; a Node
 * service without Next.js: `handleVerifyRequest` of @getargus/node), or `path` (`--check-path`).
 */
export async function triggerServerCheck(ctx: VerifyContext, appUrl: string, nonce: string, path = '/api/argus-verify'): Promise<CheckResult> {
  const title = 'app check route';
  try {
    const res = await ctx.fetch(`${appUrl}${path}?nonce=${nonce}`);
    if (res.status === 404)
      return fail(
        'route',
        title,
        `${appUrl}${path} answered 404`,
        'the check route is missing, or the server runs without ARGUS_VERIFY=1',
        'Next.js: run `argus-build setup --with-verify-route` and rebuild; a Node service without Next.js: put `if (handleVerifyRequest(req, res)) return;` from @getargus/node first in its request handler (Express: `app.use(handleVerifyRequest)`); then start the app with ARGUS_VERIFY=1',
      );
    if (res.status !== 500) return fail('route', title, `answered ${res.status}, not 500`, 'something in front of the route handles the error', 'call the route directly');
    return pass('route', title, 'the route failed as intended (500)');
  } catch (e) {
    return fail('route', title, `${appUrl} is not reachable`, e instanceof Error ? e.message : String(e), 'start the app (next start) and pass its URL with --app-url');
  }
}

/** Opens the check page in headless Chrome (DevTools protocol over Node's WebSocket). */
export async function triggerBrowserCheck(chrome: string, appUrl: string, nonce: string, workDir: string): Promise<CheckResult> {
  const title = 'browser check page';
  const port = 9400 + Math.floor(Math.random() * 400);
  const proc = spawn(chrome, ['--headless=new', `--remote-debugging-port=${port}`, `--user-data-dir=${join(workDir, `chrome-${nonce}`)}`, 'about:blank'], { stdio: 'ignore' });
  try {
    let target: { webSocketDebuggerUrl: string } | undefined;
    for (let i = 0; i < 50 && !target; i++) {
      await sleep(200);
      try {
        target = ((await (await fetch(`http://127.0.0.1:${port}/json`)).json()) as { type: string; webSocketDebuggerUrl: string }[]).find((t) => t.type === 'page');
      } catch {
        /* not up yet */
      }
    }
    if (!target) return fail('browser', title, 'Chrome did not start', `no DevTools endpoint on port ${port}`, 'pass the Chrome binary with --browser');
    const WS = (globalThis as unknown as { WebSocket?: new (url: string) => WebSocket }).WebSocket;
    if (!WS) return skip('browser', title, 'this Node has no WebSocket (Node 22+ needed)');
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
    await send('Page.navigate', { url: `${appUrl}/argus-verify?nonce=${nonce}` });
    await sleep(4000);
    const r = (await send('Runtime.evaluate', { expression: "document.getElementById('argus-verify')?.textContent ?? document.body.innerText.slice(0, 80)", returnByValue: true })) as { result?: { result?: { value?: string } } };
    // The SDK sends on a short timer; leave it time before the tab goes away.
    await sleep(6000);
    ws.close();
    const text = r.result?.result?.value ?? '';
    if (!/server answered/.test(text)) return fail('browser', title, `the page shows "${text}"`, 'the check page is missing or 404 (ARGUS_VERIFY not set)', 'run setup with --with-verify-route, rebuild, start with ARGUS_VERIFY=1');
    return pass('browser', title, `page loaded: ${text}`);
  } finally {
    proc.kill();
  }
}

export function renderChecks(results: CheckResult[]): string {
  const mark: Record<CheckStatus, string> = { pass: 'PASS', fail: 'FAIL', skip: 'skip' };
  const out: string[] = [];
  for (const r of results) {
    out.push(`${mark[r.status]}  ${r.title}: ${r.detail}${r.link ? `\n      ${r.link}` : ''}`);
    if (r.status === 'fail') out.push(`      cause: ${r.cause}`, `      fix:   ${r.fix}`);
  }
  const failed = results.filter((r) => r.status === 'fail').length;
  out.push('', failed ? `${failed} check(s) failed.` : `All ${results.filter((r) => r.status === 'pass').length} checks passed.`);
  return out.join('\n');
}

/* ------------------------------------------------------------------------- symbolication */

interface ReportLookup {
  kind: string;
  identity: Record<string, unknown>;
  at_processing?: { resolution?: string; detail?: string | null } | null;
  now: { reason: string; explanation?: string; found?: Record<string, unknown> | null; candidates?: Record<string, unknown>[]; detail?: string | null };
  fix?: string;
  note?: string;
}

interface Report {
  event_id: string;
  platform?: string;
  artifact_set_id?: string | null;
  symbolication_status: string;
  summary?: string;
  lookups: ReportLookup[];
  reprocess?: { waiting_on?: string[]; queued?: boolean };
}

function identityText(l: ReportLookup): string {
  const i = l.identity;
  if (i.type === 'js_map') return `JS map  set ${String(i.artifact_set_id)}  file ${String(i.file).split('/').pop()}`;
  if (i.type === 'r8_mapping') return `R8 mapping  set ${String(i.artifact_set_id)}`;
  if (i.type === 'artifact_set_id') return 'build identity (artifact_set_id)';
  return `${i.type === 'macho_uuid' ? 'dSYM UUID' : 'debug id'} ${String(i.debug_id)}${i.image ? `  (${String(i.image).split('/').pop()}${i.arch ? `, ${String(i.arch)}` : ''})` : ''}`;
}

/**
 * Was this mobile (or any) event symbolicated, and if not, why? Reads the server's artifact
 * diagnosis report for an event or an issue's newest event: one check per identity looked up.
 */
export async function checkSymbolication(ctx: Pick<VerifyContext, 'url' | 'readKey' | 'project' | 'fetch'>, target: { event?: string; issue?: string }): Promise<CheckResult[]> {
  const title = 'symbolication';
  if (!ctx.readKey || !ctx.project) return [fail('symbols', title, 'no read key or project', 'the report is read through the query API', 'set ARGUS_API_KEY (read key) and --project / ARGUS_PROJECT')];
  const p = encodeURIComponent(ctx.project);
  const path = target.event ? `/projects/${p}/events/${encodeURIComponent(target.event)}/symbolication` : `/projects/${p}/issues/${encodeURIComponent(target.issue ?? '')}/symbolication`;
  let res: { status: number; body: { data?: Report } | undefined };
  try {
    res = await api<{ data?: Report }>(ctx as VerifyContext, path);
  } catch (e) {
    return [fail('symbols', title, `${ctx.url} is not reachable`, e instanceof Error ? e.message : String(e), 'check --url / ARGUS_URL')];
  }
  const r = res.body?.data;
  if (res.status !== 200 || !r) {
    return [fail('symbols', title, `the report answered ${res.status}`, res.status === 404 ? 'no such event / issue in this project (or the server predates the report)' : 'unexpected answer', 'check the id and the project')];
  }
  const out: CheckResult[] = [];
  const head = `event ${r.event_id} (${r.platform ?? '?'}, set ${r.artifact_set_id ?? 'none'}): ${r.symbolication_status}`;
  if (r.lookups.length === 0) out.push(pass('symbols', title, `${head}; nothing in this event needs an artifact`));
  for (const l of r.lookups) {
    const id = `symbols:${l.kind}`;
    const found = l.now.found ? `  → ${String(l.now.found.name ?? '')}${l.now.found.artifact_set_id ? ` in set ${String(l.now.found.artifact_set_id)}` : ''}` : '';
    if (l.now.reason === 'resolved') {
      const late = l.at_processing && l.at_processing.resolution !== 'resolved' ? ` (arrived after the event was processed; ${r.reprocess?.queued ? 're-resolution queued' : 'the event is re-resolved when its set is finalized'})` : '';
      out.push(pass(id, identityText(l), `exact artifact${found}${late}`));
      continue;
    }
    const near = (l.now.candidates ?? []).slice(0, 3).map((c) => `${String(c.name ?? c.bundle_name ?? '')}${Array.isArray(c.debug_ids) ? ` [${(c.debug_ids as string[]).join(', ')}]` : ''}`);
    const detail = `${l.now.reason}: ${l.now.explanation ?? ''}${found}${near.length ? `; candidates: ${near.join('; ')}` : ''}${l.now.detail ? ` (${l.now.detail})` : ''}`;
    out.push(fail(id, identityText(l), detail, head, l.fix ?? ''));
  }
  if (r.reprocess?.waiting_on?.length) out.push(skip('symbols:waiting', 'waiting for artifacts', `the event waits on ${r.reprocess.waiting_on.join(', ')}; uploading that artifact re-resolves it`));
  return out;
}
