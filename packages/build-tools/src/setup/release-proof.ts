/**
 * `argus-build verify --release <r>`: prove, after a deploy or a build, that monitoring of exactly
 * this release works (docs/adr/0038, the active probe of "every release proves that monitoring
 * works").
 *
 *   web / node   registers a canary on the server (`POST …/canaries`, read key), makes the app's real
 *                build throw a marked error carrying the canary token (the check route setup
 *                generates, `/api/argus-verify?nonce=<token>`, or in a Node service without Next.js
 *                `handleVerifyRequest` of @getargus/node, path `--check-path`), and the check page in headless
 *                Chrome), then waits until the server says the canary arrived, and checks that it
 *                was grouped into the canary issue, carries the release, and that its symbolicated
 *                top frame is the marker line of the route / page source;
 *   ios / android  no device: reads what the build recorded (`.argus/builds/<platform>.json`, written
 *                by the Xcode phase / Gradle task / eas-update), checks the release and the DSN
 *                compiled into the bundle, and asks the server to resolve one known frame of the
 *                build's own source map through the symbols uploaded for that build
 *                (`POST …/artifact-sets/{id}/resolve-check`); native dSYM / ELF / R8 symbols are
 *                reported as "not covered" by this check;
 *   both         finally reads the server's monitoring state of the release
 *                (`GET …/releases/{r}/monitoring`) and prints it.
 *
 * Hosts and key (docs/adr/0038 "The pipeline routes in the split deployment"): the build pipeline's
 * calls (canary, its read-back, the monitoring state, resolve-check) go to the DSN host, which in a
 * split deployment is the public ingest hostname that serves them with ARGUS_INGEST_PIPELINE=on, and
 * take the upload key the build already holds (ARGUS_UPLOAD_KEY; else the read key ARGUS_API_KEY). The
 * read API (`--url` / ARGUS_URL) is asked only for hints and the trace check, and only when it is
 * reachable with a read key: behind Cloudflare Access it is skipped. With one host, every call goes to
 * it, as before.
 *
 * Nothing of the release's own data comes from this tool: no test event of its own is stored (the
 * ingest key is checked with the probe request that stores nothing), and the canary is the app's
 * own error, which the server keeps out of alerts, triage, priorities and release health.
 * Keys are only sent to the Argus server and never printed.
 */
import { readFileSync } from 'node:fs';
import { basename, isAbsolute, join, relative, resolve } from 'node:path';
import { maskDsn, parseDsn } from '@getargus/core';
import type { MobilePlatform } from '../collect';
import { hermesStrings, isHermesBytecode } from '../hermes';
import { readRecord, recordPath, type BuildRecord } from '../mobile';
import { isFile, readText } from './fsx';
import { VERIFY_MARKERS } from './templates';
import { chromeReason, chromeSandboxUnavailable, launchChrome } from './doctor';
import { checkReadKey, isAccessLogin, markerLine, triggerServerCheck, type CheckResult, type VerifyContext } from './verify';

export const RELEASE_PROOF_SCHEMA = 'argus.release_proof';

export type ProofPlatform = 'web' | 'node' | MobilePlatform;

const pass = (id: string, title: string, detail: string, link?: string): CheckResult => ({ id, title, status: 'pass', detail, ...(link ? { link } : {}) });
const fail = (id: string, title: string, detail: string, cause: string, fix: string): CheckResult => ({ id, title, status: 'fail', detail, cause, fix });
const skip = (id: string, title: string, detail: string): CheckResult => ({ id, title, status: 'skip', detail });

export interface ProofContext extends VerifyContext {
  release: string;
  environment?: string | undefined;
  /** Polling: first wait and the longest wait between two looks (ms). */
  poll?: { first: number; max: number } | undefined;
  /** The project's upload key (ARGUS_UPLOAD_KEY): the one secret a build pipeline needs. */
  uploadKey?: string | undefined;
  /** Set by the probe: the read API answers here with the read key (hints, trace check). */
  readApi?: boolean | undefined;
}

/** Where the proof's calls go: the build pipeline's routes to the DSN host, the read API to `--url`. */
export interface ProofHosts {
  /** Canary, monitoring state, resolve-check. */
  pipeline: string;
  /** The read API (`--url` / ARGUS_URL; default: the DSN host). */
  api: string;
  /** Two hostnames (the split deployment): the pipeline calls fall back to `api` if the DSN host does not serve them. */
  split: boolean;
}

export function proofHosts(dsn: string, url: string | undefined): ProofHosts {
  let base: string | undefined;
  try {
    base = parseDsn(dsn).base;
  } catch {
    base = undefined;
  }
  const api = (url ?? '').replace(/\/+$/, '') || base || '';
  const pipeline = base ?? api;
  return { pipeline, api, split: pipeline !== api };
}

/** The key of the pipeline calls and how to name it (never its value): the upload key first, so CI holds one secret. */
export function pipelineKey(ctx: Pick<ProofContext, 'uploadKey' | 'readKey'>): { key: string | undefined; name: string } {
  if (ctx.uploadKey) return { key: ctx.uploadKey, name: 'the upload key (ARGUS_UPLOAD_KEY)' };
  return { key: ctx.readKey, name: 'the read key (ARGUS_API_KEY)' };
}

/* ------------------------------------------------------------------------------------ API */

interface Envelope<T> {
  data?: T;
  error?: { code?: string; message?: string } | string;
}

interface Answer<T> {
  status: number;
  body: Envelope<T> | undefined;
  /** Cloudflare Access answered instead of Argus. */
  access?: boolean;
  /** Pipeline call: neither host serves the route (the split deployment without ARGUS_INGEST_PIPELINE=on). */
  notServed?: 'access' | 'missing' | undefined;
}

async function send<T>(ctx: ProofContext, base: string, key: string | undefined, method: 'GET' | 'POST', path: string, body?: unknown): Promise<Answer<T>> {
  const headers: Record<string, string> = key ? { authorization: `Bearer ${key}` } : {};
  if (body !== undefined) headers['content-type'] = 'application/json';
  const res = await ctx.fetch(`${base}/api/v1${path}`, { method, headers, ...(body !== undefined ? { body: JSON.stringify(body) } : {}) });
  let parsed: Envelope<T> | undefined;
  try {
    parsed = (await res.json()) as Envelope<T>;
  } catch {
    parsed = undefined;
  }
  return { status: res.status, body: parsed, ...(isAccessLogin(res) ? { access: true } : {}) };
}

/** A read API call (`--url`, read key): hints and the trace check. */
function call<T>(ctx: ProofContext, method: 'GET' | 'POST', path: string, body?: unknown): Promise<Answer<T>> {
  return send<T>(ctx, ctx.url, ctx.readKey, method, path, body);
}

/** A 404 that is the proxy's own (no Argus answer): the route is not served on that host. */
const proxy404 = (r: Answer<unknown>): boolean => r.status === 404 && r.body === undefined;

/**
 * A build pipeline's call: the DSN host with the upload key (else the read key). An older server
 * that refuses the upload key here is asked again with the read key, if there is one; a DSN host
 * that does not serve the route (split deployment, switch off) hands over to `--url`, and when that
 * is behind Access too, the answer says so (`notServed`).
 */
async function pipe<T>(ctx: ProofContext, method: 'GET' | 'POST', path: string, body?: unknown): Promise<Answer<T>> {
  const hosts = proofHosts(ctx.dsn, ctx.url);
  const { key } = pipelineKey(ctx);
  let r = await send<T>(ctx, hosts.pipeline, key, method, path, body);
  if (r.status === 403 && ctx.uploadKey && ctx.readKey && ctx.readKey !== ctx.uploadKey) r = await send<T>(ctx, hosts.pipeline, ctx.readKey, method, path, body);
  if (hosts.split && proxy404(r)) {
    const viaApi = await send<T>(ctx, hosts.api, key, method, path, body).catch(() => undefined);
    if (viaApi && !viaApi.access && !proxy404(viaApi)) return viaApi;
    return { ...r, notServed: viaApi?.access ? 'access' : 'missing' };
  }
  return r;
}

/** The pipeline routes are not reachable from here: which switch serves them. */
function notServed(id: string, title: string, ctx: ProofContext, r: Pick<Answer<unknown>, 'notServed'>): CheckResult {
  const hosts = proofHosts(ctx.dsn, ctx.url);
  return fail(
    id,
    title,
    `${hosts.pipeline} answered 404 to a build-pipeline call${r.notServed === 'access' ? `, and ${hosts.api} is behind Cloudflare Access` : ''}`,
    `the ingest hostname does not serve the build pipeline's addresses (canary, monitoring state, resolve-check)${r.notServed === 'access' ? ', and CI cannot pass the Access login of the dashboard hostname' : ''}`,
    'on the Argus server set ARGUS_INGEST_PIPELINE=on (in /opt/argus/.env, then `docker compose up -d caddy`; with deploy/aws/deploy.sh: ARGUS_INGEST_PIPELINE=on), docs/operations.md "Apps and builds"',
  );
}

const errorText = (b: Envelope<unknown> | undefined): string => (typeof b?.error === 'string' ? b.error : (b?.error?.message ?? ''));

const p = (ctx: ProofContext): string => encodeURIComponent(ctx.project ?? '');

/**
 * Waits for a condition with a growing pause between looks (no fixed sleep decides success):
 * returns the first defined value, or undefined at the deadline.
 */
export async function pollUntil<T>(deadline: number, look: () => Promise<T | undefined>, poll: { first: number; max: number } = { first: 250, max: 2000 }): Promise<T | undefined> {
  let wait = poll.first;
  for (;;) {
    const v = await look();
    if (v !== undefined) return v;
    const left = deadline - Date.now();
    if (left <= 0) return undefined;
    await new Promise((r) => setTimeout(r, Math.min(wait, left)));
    wait = Math.min(wait * 2, poll.max);
  }
}

/* --------------------------------------------------------------------------------- canary */

export interface Canary {
  id: string;
  token: string;
  release: string;
  platform: string | null;
  environment: string | null;
  expires_at: string;
}

export interface CanaryArrival {
  event_id: string;
  issue_id: string;
  canary_issue: boolean;
  platform: string;
  release: string | null;
  artifact_set_id: string | null;
  received_at: string;
  symbolication_status: string;
  top_frame: { file: string; line: number; column?: number | null; function?: string | null; in_app?: boolean } | null;
  grouping: string;
}

interface CanaryState extends Omit<Canary, 'token'> {
  state: 'waiting' | 'arrived' | 'expired';
  arrivals: CanaryArrival[];
}

/**
 * How many characters of the nonce the app's check route keeps (`[A-Za-z0-9-]` only): 64 in the
 * route setup generates now, 40 in routes generated before the release proof existed. Read from
 * the route itself, so a token the route would cut is named before the app is called.
 */
export function routeNonceLimit(routeSource: string | undefined): number {
  const m = routeSource ? /searchParams\.get\('nonce'\)[^\n]*\.slice\(0,\s*(\d+)\)/.exec(routeSource) : null;
  return m ? Number(m[1]) : 64;
}

export async function registerCanary(ctx: ProofContext, platform: 'web' | 'node', nonceLimit = 64, routeFile = 'app/api/argus-verify/route.ts'): Promise<{ canary?: Canary; result: CheckResult }> {
  const id = `${platform}:canary`;
  const title = `${platform}: canary registered`;
  let res;
  try {
    // The check page also calls the server route with its token: a web canary names no platform, so
    // that server error is a canary too (not an ordinary issue the probe leaves behind).
    res = await pipe<Canary>(ctx, 'POST', `/projects/${p(ctx)}/canaries`, { release: ctx.release, platform: platform === 'web' ? null : platform, environment: ctx.environment ?? null, ttl_seconds: Math.min(3600, Math.max(300, Math.ceil(ctx.timeoutMs / 1000) + 300)) });
  } catch (e) {
    return { result: fail(id, title, `${proofHosts(ctx.dsn, ctx.url).pipeline} is not reachable`, e instanceof Error ? e.message : String(e), 'check the host of the DSN (--dsn / ARGUS_DSN)') };
  }
  if (res.notServed) return { result: notServed(id, title, ctx, res) };
  if (res.status === 404 && /project/i.test(errorText(res.body))) return { result: fail(id, title, `project ${ctx.project} is not visible to ${pipelineKey(ctx).name}`, 'wrong project slug, or a key of another project', 'pass --project / ARGUS_PROJECT = the project the key belongs to') };
  if (res.status === 404 || res.status === 405)
    return { result: fail(id, title, `the server answered ${res.status} to the canary request`, 'this Argus server is too old: it cannot prove a release yet', 'upgrade the Argus server, then run this again') };
  if (res.status === 401 || res.status === 403) return { result: fail(id, title, `the server refused ${pipelineKey(ctx).name} (${res.status})`, 'the key is wrong, revoked or of another kind, or the server is too old to take the upload key here', 'use the upload key of this project (`argus key --kind upload`, ARGUS_UPLOAD_KEY), or a read key (ARGUS_API_KEY)') };
  const canary = res.body?.data;
  if (res.status >= 300 || !canary?.token || !canary.id) return { result: fail(id, title, `the server answered ${res.status}${errorText(res.body) ? `: ${errorText(res.body)}` : ''}`, 'the canary could not be registered', 'look at the server log; `argus doctor` on the server') };
  if (!/^[A-Za-z0-9-]+$/.test(canary.token)) return { canary, result: fail(id, title, 'the token the server issued has characters the check route removes', 'the error would not carry the token', 'upgrade the Argus server') };
  if (canary.token.length > nonceLimit)
    return {
      canary,
      result: fail(id, title, `the token has ${canary.token.length} characters; the app's check route keeps ${nonceLimit}`, 'the check route in the app is an older one that cuts the token, so the error would not carry it', `in ${routeFile} change \`.slice(0, ${nonceLimit})\` to \`.slice(0, 64)\` (or delete app/api/argus-verify and app/argus-verify and run \`argus-build setup --with-verify-route\` again), then rebuild and deploy`),
    };
  return { canary, result: pass(id, title, `canary ${canary.id} for release ${ctx.release}, valid until ${canary.expires_at}`) };
}

/** Waits until the canary arrived from `platform` (stored and grouped by the worker), or the timeout. */
export async function waitForCanary(ctx: ProofContext, canary: Canary, platform: string): Promise<{ arrival?: CanaryArrival; state?: CanaryState['state'] }> {
  let last: CanaryState['state'] | undefined;
  const arrival = await pollUntil(
    Date.now() + ctx.timeoutMs,
    async () => {
      const r = await pipe<CanaryState>(ctx, 'GET', `/projects/${p(ctx)}/canaries/${encodeURIComponent(canary.id)}`).catch(() => undefined);
      const s = r?.body?.data;
      if (!s) return undefined;
      last = s.state;
      if (s.state !== 'arrived') return undefined;
      // `arrived` means one arrival is grouped; the web token also arrives from the server route, so the
      // arrival of this platform may still be in the worker's queue: wait for it to be grouped too.
      return s.arrivals.find((a) => a.platform === platform && !!a.issue_id && a.grouping !== 'pending');
    },
    ctx.poll,
  );
  return arrival ? { arrival, state: 'arrived' } : last ? { state: last } : {};
}

export interface MarkerLine {
  /** Source file, relative to the app (as the source map names it, suffix-matched). */
  file: string;
  line: number;
}

const sameFile = (a: string, b: string): boolean => a === b || a.endsWith(`/${b}`) || b.endsWith(`/${a}`);

/** Arrival, grouping into the canary issue, release, build identity and the symbolicated top frame. */
/** An error that carries the token but was not taken as this canary (another release, platform or environment). */
export interface StrayCanary {
  issue_id: string;
  event_id?: string | undefined;
  release?: string | null | undefined;
  environment?: string | null | undefined;
  platform?: string | undefined;
}

/**
 * When the canary did not arrive: is there an ordinary issue whose title carries the token? Then
 * the app did send the error, but the server did not take it as this release's canary, because
 * only an error of exactly the registered release (and platform) is one.
 */
export async function findStrayCanary(ctx: ProofContext, token: string, platform: string): Promise<StrayCanary | undefined> {
  // A hint from the read API: only where it answers with a read key (not behind Access).
  if (ctx.readApi === false) return undefined;
  // The error groups with earlier check errors, so the issue title may carry an older token: look
  // for the check error's issues, then for the token in their newest events.
  const q = `Argus verification error (${platform === 'web' ? 'browser' : 'server'})`;
  try {
    const list = (await call<{ id: string; title: string; platform: string; canary?: boolean }[]>(ctx, 'GET', `/projects/${p(ctx)}/issues?limit=20&q=${encodeURIComponent(q)}`)).body?.data ?? [];
    for (const hit of list.filter((i) => i.title.includes(q) && !i.canary)) {
      const ids = (await call<{ sample_event_ids?: string[] }>(ctx, 'GET', `/projects/${p(ctx)}/issues/${encodeURIComponent(hit.id)}`)).body?.data?.sample_event_ids ?? [];
      for (const eventId of ids) {
        const ev = (await call<{ raw?: { release?: string; environment?: string; platform?: string } }>(ctx, 'GET', `/projects/${p(ctx)}/events/${encodeURIComponent(eventId)}`)).body?.data;
        if (ev?.raw && JSON.stringify(ev.raw).includes(token)) return { issue_id: hit.id, event_id: eventId, release: ev.raw.release ?? null, environment: ev.raw.environment ?? null, platform: ev.raw.platform ?? hit.platform };
      }
    }
  } catch {
    /* the lookup is a hint only */
  }
  return undefined;
}

export function judgeArrival(ctx: ProofContext, platform: string, got: { arrival?: CanaryArrival; state?: string; stray?: StrayCanary | undefined }, marker: MarkerLine | undefined, noMarker?: string): CheckResult[] {
  const t = (s: string): string => `${platform}: ${s}`;
  const a = got.arrival;
  if (!a && got.stray) {
    const st = got.stray;
    const otherRelease = st.release !== ctx.release;
    return [
      fail(
        `${platform}:arrived`,
        t('canary error arrived'),
        `the error arrived as an ordinary issue (${st.issue_id}) ${otherRelease ? (st.release ? `with release ${st.release}` : 'without a release') : `from platform ${st.platform ?? '?'}`}, not as the canary of ${ctx.release}`,
        otherRelease
          ? `the app reports ${st.release ? `release ${st.release}` : 'no release'}, so it is not the release you are checking; the server takes the error as this release's canary only when the release matches`
          : 'the server did not take the error as this canary',
        otherRelease
          ? `run the app with ARGUS_RELEASE=${ctx.release}; if its code passes \`release\` to init / register / initClient, remove it there so the release comes from ARGUS_RELEASE, then rebuild and deploy`
          : 'check that --platform matches the part of the app that threw (node for the server route, web for the page)',
      ),
    ];
  }
  if (!a) {
    const why = got.state === 'expired' ? 'the canary expired before an error carrying it was stored' : `no error carrying the canary token was stored within ${ctx.timeoutMs / 1000} s`;
    return [
      fail(
        `${platform}:arrived`,
        t('canary error arrived'),
        why,
        platform === 'web'
          ? 'the browser part of the app did not send its error: the SDK is off in the page (no DSN at runtime, e.g. ARGUS_BROWSER_DSN unset), consent is withheld, or the page did not load'
          : 'the server part of the app did not send its error: the SDK is off there (ARGUS_DSN unset in the running app), it was not initialised, or the worker of the Argus server is not processing events',
        platform === 'web'
          ? 'set ARGUS_BROWSER_DSN (or NEXT_PUBLIC_ARGUS_DSN at build time) for the deployed app; `argus-build doctor --app-url … --browser …` names the exact cause'
          : 'set ARGUS_DSN where the app runs and redeploy; `argus-build doctor` names the exact cause',
      ),
    ];
  }
  const out: CheckResult[] = [];
  const link = `${ctx.url}/p/${ctx.project}/issues/${a.issue_id}`;
  out.push(pass(`${platform}:arrived`, t('canary error arrived'), `event ${a.event_id} at ${a.received_at}`, link));
  out.push(
    a.canary_issue && a.grouping === 'canary'
      ? pass(`${platform}:grouping`, t('grouped into the canary issue'), `issue ${a.issue_id}`)
      : fail(`${platform}:grouping`, t('grouped into the canary issue'), `the error was grouped as "${a.grouping}" into issue ${a.issue_id}`, 'the server did not recognise the error as this canary, so it was treated like a real error', 'upgrade the Argus server; if it is current, report this (the canary token was registered by this run)'),
  );
  out.push(
    a.release === ctx.release
      ? pass(`${platform}:release`, t('release'), `the app reports release ${a.release}`)
      : fail(`${platform}:release`, t('release'), a.release ? `the app reports release ${a.release}, not ${ctx.release}` : 'the error carries no release', a.release ? 'the deployed app is another build, or ARGUS_RELEASE is set to another value where it runs' : 'nothing sets a release where the app runs', `set ARGUS_RELEASE=${ctx.release} for the deployed app (the same value you pass to --release)`),
  );
  if (!marker) {
    out.push(skip(`${platform}:symbols`, t('source line of the canary'), noMarker ?? 'the marker line of the check route / page was not found in --dir'));
    return out;
  }
  const f = a.top_frame;
  const want = `${marker.file}:${marker.line}`;
  if (f && sameFile(f.file, marker.file) && f.line === marker.line) {
    out.push(pass(`${platform}:symbols`, t('source line of the canary'), `top frame ${f.file}:${f.line}${f.function ? ` ${f.function}` : ''} (symbolication ${a.symbolication_status})`, link));
    return out;
  }
  const status = a.symbolication_status;
  const [cause, fix] =
    status === 'missing_artifact'
      ? ['no source maps were uploaded for this build, so the error shows minified code', 'upload the source maps of exactly this build: `next build` with ARGUS_URL and ARGUS_UPLOAD_KEY set (withArgus), or `argus-build upload …`']
      : !a.artifact_set_id && status !== 'premapped'
        ? ['the error carries no build identity, so no source map can be chosen', 'wrap the build config with withArgus (next.config), or pass artifactSetId to init, then rebuild']
        : status === 'invalid_artifact'
          ? ['the uploaded source maps belong to another build', 'upload the maps of exactly the build that is deployed']
          : status === 'pending'
            ? ['the server has not finished resolving the error yet', 'run this again; if it stays so, check the worker (`argus doctor`)']
            : [`the top frame does not point at the marker line (symbolication ${status})`, `see the event's symbolication report: argus-build verify --event ${a.event_id}`];
  out.push(fail(`${platform}:symbols`, t('source line of the canary'), `expected ${want}; top frame ${f ? `${f.file}:${f.line}` : 'none'}`, cause, fix));
  return out;
}

/** Does the browser canary's trace contain the backend's spans? (Read through the stored event.) */
export async function checkCanaryTrace(ctx: ProofContext, eventId: string): Promise<CheckResult> {
  const id = 'web:trace';
  const title = 'web: browser error linked to the backend trace';
  if (ctx.readApi === false)
    return skip(id, title, `not checked from here: the event and its trace are read through the read API (${ctx.url}), which needs a read key and is not reachable from here (Cloudflare Access, or no ARGUS_API_KEY); the server's own "trace_link" part of the monitoring state covers it`);
  const ev = (await call<{ raw?: { trace_id?: string } }>(ctx, 'GET', `/projects/${p(ctx)}/events/${encodeURIComponent(eventId)}`).catch(() => undefined))?.body?.data;
  const traceId = ev?.raw?.trace_id;
  if (!ev) return skip(id, title, `event ${eventId} could not be read`);
  if (!traceId) return fail(id, title, 'the browser error has no trace id', 'the error was not tied to the request that failed', 'throw with `{ cause: response }` or call linkErrorToResponse(err, res)');
  const t = await call<unknown>(ctx, 'GET', `/projects/${p(ctx)}/traces/${encodeURIComponent(traceId)}`).catch(() => undefined);
  const platforms = new Set(((t?.body as { coverage?: { platforms?: string[] } } | undefined)?.coverage?.platforms) ?? []);
  if (platforms.has('node') && platforms.has('web')) return pass(id, title, `trace ${traceId} holds browser and server spans`, `${ctx.url}/p/${ctx.project}/traces/${traceId}`);
  return fail(id, title, `trace ${traceId} holds ${[...platforms].join(', ') || 'no spans'}`, 'the server did not continue the browser\'s trace', 'keep the request same-origin (or list the API in tracePropagationTargets) and check next:server in `argus-build discover`');
}

/** An open check page: its result, and closing it (the page stays open while the canary is awaited). */
export interface OpenPage {
  result: CheckResult;
  close: () => void;
}

/**
 * Opens the check page (`/argus-verify?nonce=<token>`) in headless Chrome and waits until it shows
 * that the server route answered; the page is kept open, so the SDK in it can send on its own
 * timer, until `close`. Where Chrome's sandbox cannot start (Linux CI runners, containers) it is
 * opened once more with `--no-sandbox`, as doctor does.
 */
export async function openCheckPage(chrome: string, appUrl: string, token: string, workDir: string, waitMs = 20_000): Promise<OpenPage> {
  const id = 'browser';
  const title = 'browser check page';
  // Port 0: Chrome takes a free port (no collision with anything else on the machine).
  let launched = await launchChrome(chrome, workDir, false, 0);
  let note = '';
  if (!launched.target && launched.exited && chromeSandboxUnavailable(launched.stderr)) {
    launched = await launchChrome(chrome, workDir, true, 0);
    note = ' (opened with --no-sandbox: Chrome\'s sandbox is not available on this machine)';
  }
  const proc = launched.proc;
  const close = (): void => void proc.kill();
  const WS = (globalThis as unknown as { WebSocket?: new (url: string) => WebSocket }).WebSocket;
  if (!launched.target) {
    close();
    return { result: fail(id, title, 'Chrome did not start', launched.exited ? chromeReason(launched.stderr) : 'no DevTools endpoint within 20 s', 'pass the Chrome binary with --browser'), close };
  }
  if (!WS) {
    close();
    return { result: fail(id, title, 'this Node has no WebSocket', 'the page cannot be driven from this Node version', 'run with Node 22 or newer'), close };
  }
  const ws = new WS(launched.target.webSocketDebuggerUrl);
  await new Promise((r) => (ws.onopen = r));
  let seq = 0;
  const pending = new Map<number, (v: unknown) => void>();
  ws.onmessage = (m) => {
    const d = JSON.parse(String(m.data)) as { id?: number };
    if (d.id) pending.get(d.id)?.(d);
  };
  const send = (method: string, params: Record<string, unknown> = {}): Promise<unknown> =>
    new Promise((r) => {
      pending.set(++seq, r);
      ws.send(JSON.stringify({ id: seq, method, params }));
    });
  const closeAll = (): void => {
    try {
      ws.close();
    } catch {
      /* already closed */
    }
    close();
  };
  await send('Page.enable');
  await send('Page.navigate', { url: `${appUrl}/argus-verify?nonce=${encodeURIComponent(token)}` });
  let text = '';
  const shown = await pollUntil(Date.now() + waitMs, async () => {
    const r = (await send('Runtime.evaluate', { expression: "document.getElementById('argus-verify')?.textContent ?? (document.body ? document.body.innerText.slice(0, 80) : '')", returnByValue: true })) as { result?: { result?: { value?: string } } };
    text = r.result?.result?.value ?? '';
    return /server answered/.test(text) || /404|not found/i.test(text) ? text : undefined;
  });
  if (!shown || !/server answered/.test(shown)) {
    closeAll();
    return { result: fail(id, title, `the page shows "${text}"`, 'the check page is missing or answers 404 (the app runs without ARGUS_VERIFY=1)', 'run setup with --with-verify-route, rebuild, and start the app with ARGUS_VERIFY=1'), close: closeAll };
  }
  return { result: pass(id, title, `page loaded: ${shown}${note}`), close: closeAll };
}

/* ------------------------------------------------------------------------------ monitoring */

export interface MonitoringPart {
  id: string;
  status: 'proven' | 'missing' | 'not_applicable' | 'unknown';
  since?: string | null;
  reason?: string | null;
  fix?: string | null;
  evidence?: unknown;
}

export interface MonitoringApp {
  platform: string;
  environment?: string | null;
  state: 'proven' | 'partly' | 'not_proven' | 'no_traffic';
  since?: string | null;
  live_since?: string | null;
  summary: string;
  parts: MonitoringPart[];
}

export interface ReleaseMonitoring {
  schema: string;
  schema_version: number;
  release: string;
  apps: MonitoringApp[];
}

const PART_TITLE: Record<string, string> = {
  events: 'events of this release arrive',
  sdk_health: 'the SDK reports itself healthy',
  symbols: 'symbols of this exact build exist and resolve',
  trace_link: 'browser / app requests join the backend trace',
  expected_kinds: 'the kinds of events the previous release sent',
  not_silenced: 'nothing silences the SDK (disabled, consent, sampling 0, ingest settings)',
  canary: 'the last canary arrived',
};

async function readMonitoring(ctx: ProofContext, platform?: string): Promise<{ status: number; data?: ReleaseMonitoring; error?: string; notServed?: 'access' | 'missing' }> {
  const q = platform ? `?platform=${encodeURIComponent(platform)}` : '';
  const r = await pipe<ReleaseMonitoring>(ctx, 'GET', `/projects/${p(ctx)}/releases/${encodeURIComponent(ctx.release)}/monitoring${q}`);
  return { status: r.status, ...(r.body?.data ? { data: r.body.data } : {}), error: errorText(r.body), ...(r.notServed ? { notServed: r.notServed } : {}) };
}

function appOf(m: ReleaseMonitoring | undefined, platform: string, environment: string | undefined): MonitoringApp | undefined {
  const apps = (m?.apps ?? []).filter((a) => a.platform === platform);
  return apps.find((a) => (a.environment ?? undefined) === environment) ?? apps[0];
}

/**
 * The server's monitoring state of the release for each platform. With `wait`, polls until no part
 * is missing (the worker evaluates releases periodically, so the canary that just arrived may not
 * be in the state yet), at most until the timeout.
 */
export async function checkMonitoring(ctx: ProofContext, platforms: string[], opts: { wait: boolean; strict?: boolean }): Promise<{ results: CheckResult[]; monitoring?: ReleaseMonitoring }> {
  let last: Awaited<ReturnType<typeof readMonitoring>> | undefined;
  const settled = (m: ReleaseMonitoring | undefined): boolean =>
    platforms.every((pl) => {
      const a = appOf(m, pl, ctx.environment);
      return !!a && (a.state === 'proven' || a.state === 'no_traffic' || !a.parts.some((x) => x.status === 'missing'));
    });
  try {
    if (opts.wait) {
      await pollUntil(
        Date.now() + ctx.timeoutMs,
        async () => {
          last = await readMonitoring(ctx);
          if ((last.status === 404 || last.status === 401 || last.status === 403) && !last.data) return true; // nothing to wait for
          return settled(last.data) ? true : undefined;
        },
        ctx.poll,
      );
    } else last = await readMonitoring(ctx);
  } catch (e) {
    return { results: [fail('monitoring', 'monitoring state', `${proofHosts(ctx.dsn, ctx.url).pipeline} is not reachable`, e instanceof Error ? e.message : String(e), 'check the host of the DSN (--dsn / ARGUS_DSN)')] };
  }
  if (last?.notServed) return { results: [notServed('monitoring', 'monitoring state', ctx, last)] };
  if (!last || (last.status !== 200 && !last.data)) {
    const code = last?.status ?? 0;
    if (code === 401 || code === 403)
      return { results: [fail('monitoring', 'monitoring state', `the server refused ${pipelineKey(ctx).name} (${code})`, 'the key may not read the monitoring state of this project', 'use the upload key of this project (ARGUS_UPLOAD_KEY), or a read key (ARGUS_API_KEY)')] };
    return {
      results: [
        code === 404
          ? fail('monitoring', 'monitoring state', `the server answered 404 for the monitoring state of release ${ctx.release}`, last?.error && !/not.found|no such route/i.test(last.error) ? last.error : 'this Argus server does not know release monitoring yet, or the release name is not the one the app reports', 'upgrade the Argus server; check that --release is exactly the release the app reports')
          : fail('monitoring', 'monitoring state', `the server answered ${code}${last?.error ? `: ${last.error}` : ''}`, 'the monitoring state could not be read', 'look at the server log; `argus doctor` on the server'),
      ],
    };
  }
  const results: CheckResult[] = [];
  for (const pl of platforms) {
    const a = appOf(last.data, pl, ctx.environment);
    const id = `monitoring:${pl}`;
    const title = `${pl}: monitoring of release ${ctx.release}`;
    if (!a) {
      results.push(skip(id, title, 'the server has no monitoring state for this platform yet: nobody has used this release there'));
      continue;
    }
    const head = `${a.state}${a.since ? ` since ${a.since}` : ''}: ${a.summary}`;
    const mobileApp = pl === 'ios' || pl === 'android';
    // An app joins the backend's trace only through its tracePropagationTargets: one that does not
    // propagate has no link to prove (not_applicable, said so), and one whose SDK does not say so
    // stays unknown without failing --strict; a link that should exist and does not is `missing`.
    for (const n of a.parts.filter((x) => x.status === 'not_applicable' && x.id === 'trace_link' && mobileApp)) {
      results.push(skip(`${id}:${n.id}`, `${pl}: ${PART_TITLE[n.id] ?? n.id}`, `not applicable${n.reason ? `: ${n.reason}` : ''}`));
    }
    if (a.state === 'proven') {
      results.push(pass(id, title, head));
      continue;
    }
    if (a.state === 'no_traffic') {
      results.push(skip(id, title, `${head} (checked again once people use it)`));
      continue;
    }
    const missing = a.parts.filter((x) => x.status === 'missing');
    const unknown = a.parts.filter((x) => x.status === 'unknown');
    for (const m of missing) {
      results.push(fail(`${id}:${m.id}`, `${pl}: ${PART_TITLE[m.id] ?? m.id}`, `missing${m.since ? ` since ${m.since}` : ''}`, m.reason ?? 'the server says this part is missing', m.fix ?? 'see the release page in the dashboard'));
    }
    for (const u of unknown) {
      const text = `not proven yet${u.reason ? `: ${u.reason}` : ''}`;
      results.push(opts.strict && !(mobileApp && u.id === 'trace_link') ? fail(`${id}:${u.id}`, `${pl}: ${PART_TITLE[u.id] ?? u.id}`, text, u.reason ?? 'nothing proves this part yet', u.fix ?? 'let real traffic reach this release, then run this again') : skip(`${id}:${u.id}`, `${pl}: ${PART_TITLE[u.id] ?? u.id}`, text));
    }
    if (missing.length === 0 && a.state === 'not_proven') results.push(fail(id, title, head, a.summary, 'see the release page in the dashboard'));
    else if (missing.length === 0) results.push(skip(id, title, head));
  }
  return { results, ...(last.data ? { monitoring: last.data } : {}) };
}

/* ---------------------------------------------------------------------------- mobile build */

/**
 * A DSN by its grammar: scheme, ingest key, host labels, optional port, at most a trailing slash.
 * Never followed by another host character, so a match ends where the host does.
 */
const DSN_IN_TEXT = /https?:\/\/argus_[a-z]{2}_[A-Za-z0-9_-]+@[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?(?:\.[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?)*(?::\d{1,5})?(?![A-Za-z0-9.:-])/g;

export interface BundleDsns {
  dsns: string[];
  /**
   * `true`: each DSN is a whole string of the bundle (JS text, where a literal ends at its quote, or
   * the string table of Hermes bytecode). `false`: Hermes bytecode whose string table could not be
   * read; its strings run into each other, so a DSN found there may go on into the next string.
   */
  exact: boolean;
}

/** Every DSN compiled into a bundle: JS text, or Hermes bytecode read through its string table. */
export function dsnsInBundle(bytes: Buffer): BundleDsns {
  const out = new Set<string>();
  const add = (s: string): void => {
    for (const m of s.matchAll(DSN_IN_TEXT)) out.add(m[0]);
  };
  const hermes = isHermesBytecode(bytes);
  const strings = hermes ? hermesStrings(bytes) : undefined;
  if (strings) for (const s of strings) add(s);
  else add(bytes.toString('latin1'));
  return { dsns: [...out], exact: !hermes || !!strings };
}

/** `https://<key>@<host>[:port]`, the form a bundle carries, or `undefined` when it does not parse. */
function canonicalDsn(d: string): string | undefined {
  try {
    const x = parseDsn(d);
    return x.base.replace('://', `://${x.key}@`);
  } catch {
    return undefined;
  }
}

/**
 * Does the build carry the expected DSN? With an exact read, one of its DSNs must be it. Without
 * one (Hermes bytecode whose table was not readable) a DSN that starts with the expected one is
 * taken as it: the bytes after it may be the next string.
 */
export function bundleCarries(found: BundleDsns, expected: string): 'exact' | 'prefix' | false {
  const want = canonicalDsn(expected) ?? expected;
  if (found.dsns.some((d) => (canonicalDsn(d) ?? d) === want)) return 'exact';
  if (!found.exact && found.dsns.some((d) => d.startsWith(want))) return 'prefix';
  return false;
}

const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';

/** Decodes one VLQ segment of a source map's `mappings`. */
function vlq(seg: string): number[] {
  const out: number[] = [];
  let value = 0;
  let shift = 0;
  for (const ch of seg) {
    const d = B64.indexOf(ch);
    if (d < 0) return [];
    value += (d & 31) << shift;
    if (d & 32) shift += 5;
    else {
      out.push(value & 1 ? -(value >>> 1) : value >>> 1);
      value = 0;
      shift = 0;
    }
  }
  return out;
}

export interface KnownFrame {
  /** 1-based line and column in the generated file, as a stack trace names them. */
  generated: { line: number; column: number };
  /** 1-based line and column in the original source. */
  original: { source: string; line: number; column: number; name?: string | undefined };
}

/**
 * One mapping of the build's own source map from generated code to an app source (not a
 * dependency), preferring one with a name: the frame the server must resolve the same way.
 */
export function knownFrame(mapText: string): KnownFrame | undefined {
  let map: { sources?: (string | null)[]; names?: string[]; mappings?: string; sourceRoot?: string; sections?: unknown };
  try {
    map = JSON.parse(mapText) as typeof map;
  } catch {
    return undefined;
  }
  if (typeof map.mappings !== 'string' || !Array.isArray(map.sources)) return undefined;
  const sources = map.sources;
  const appSource = (i: number): boolean => {
    const s = sources[i];
    return !!s && !/node_modules|^\(|^webpack\/|metro-runtime|__prelude__|polyfills/.test(s);
  };
  let fallback: KnownFrame | undefined;
  let src = 0;
  let oLine = 0;
  let oCol = 0;
  let nameIdx = 0;
  const lines = map.mappings.split(';');
  for (let gl = 0; gl < lines.length; gl++) {
    let gCol = 0;
    for (const seg of lines[gl]!.split(',')) {
      if (!seg) continue;
      const v = vlq(seg);
      if (v.length === 0) return fallback;
      gCol += v[0]!;
      if (v.length < 4) continue;
      src += v[1]!;
      oLine += v[2]!;
      oCol += v[3]!;
      let name: string | undefined;
      if (v.length >= 5) {
        nameIdx += v[4]!;
        name = map.names?.[nameIdx];
      }
      if (!appSource(src)) continue;
      const frame: KnownFrame = { generated: { line: gl + 1, column: gCol + 1 }, original: { source: sources[src]!, line: oLine + 1, column: oCol + 1, ...(name ? { name } : {}) } };
      if (name) return frame;
      fallback ??= frame;
    }
  }
  return fallback;
}

export interface MobileBuildInput {
  dir: string;
  platform: MobilePlatform;
  /** The DSN the build should carry (default: ARGUS_DSN / EXPO_PUBLIC_ARGUS_DSN). */
  expectedDsn?: string | undefined;
  /** Overrides of the recorded build (a build that wrote no record). */
  artifactSetId?: string | undefined;
  sourcemap?: string | undefined;
  bundle?: string | undefined;
}

interface ResolveAnswer {
  frames: { input: unknown; resolved: { file: string; line: number; column?: number | null; function?: string | null } | null; reason?: string | null }[];
}

/** Release, DSN and symbols of one mobile build, without a device. */
export async function checkMobileBuild(ctx: ProofContext, input: MobileBuildInput): Promise<CheckResult[]> {
  const pl = input.platform;
  const t = (s: string): string => `${pl}: ${s}`;
  const out: CheckResult[] = [];
  const record: Partial<BuildRecord> | undefined = readRecord(input.dir, pl);
  const file = (kind: string, given?: string): string | undefined => (given ? resolve(input.dir, given) : record?.files?.find((f) => f.kind === kind)?.path);
  const setId = input.artifactSetId ?? record?.artifact_set_id;
  if (!record && !setId) {
    out.push(fail(`${pl}:build`, t('build record'), `no ${relative(input.dir, recordPath(input.dir, pl))}`, `no ${pl} Release build of this release was recorded here: the Argus build step (Xcode phase / Gradle task of @getargus/expo, or argus-build eas-update) did not run in this directory`, `build the release here first (EAS: run this in the eas-build-on-success hook), or pass --set-id, --sourcemap and --bundle`));
    return out;
  }
  out.push(pass(`${pl}:build`, t('build record'), record ? `${record.source ?? 'build'} at ${record.created_at ?? '?'}: artifact set ${setId}` : `artifact set ${setId} (given)`));
  // Release baked into the build.
  if (record?.release !== undefined || !input.artifactSetId) {
    out.push(
      record?.release === ctx.release
        ? pass(`${pl}:release`, t('release in the build'), `the build reports release ${record.release}`)
        : fail(`${pl}:release`, t('release in the build'), record?.release ? `the build reports release ${record.release}, not ${ctx.release}` : 'the build recorded no release', 'the app built here is not the release you are checking, so its errors would be filed under another release', `build with ARGUS_RELEASE=${ctx.release} (or check that --release is exactly what the app reports)`),
    );
  }
  // Upload state as the build recorded it.
  if (record?.status && record.status !== 'uploaded') {
    out.push(fail(`${pl}:upload`, t('symbols uploaded by the build'), `the build step recorded "${record.status}"${record.reason ? `: ${record.reason}` : ''}`, 'the symbols of this build never reached Argus, so its crashes will show unreadable frames', `set ARGUS_URL and ARGUS_UPLOAD_KEY for the build, or upload now: argus-build retry-upload --platform ${pl}`));
  }
  // DSN compiled into the bundle.
  const bundle = file('js_bundle', input.bundle);
  if (bundle && isFile(bundle)) {
    const found = dsnsInBundle(readFileSync(bundle));
    const expected = input.expectedDsn;
    const carries = expected ? bundleCarries(found, expected) : false;
    const inexact = found.exact ? '' : ` (the string table of this Hermes bytecode could not be read, so the DSN was read from its raw bytes, where it may run on into the next string)`;
    if (found.dsns.length === 0) out.push(fail(`${pl}:dsn`, t('DSN in the build'), `no DSN in ${basename(bundle)}`, 'the build carries no DSN, so the SDK is off in this app and nothing will arrive', 'set EXPO_PUBLIC_ARGUS_DSN in the build environment (EAS: an environment variable of the build profile) and build again'));
    else if (!expected) out.push(pass(`${pl}:dsn`, t('DSN in the build'), `the build sends to ${found.dsns.map(maskDsn).join(', ')} (no expected DSN given to compare: --dsn / ARGUS_DSN)${inexact}`));
    else if (carries) out.push(pass(`${pl}:dsn`, t('DSN in the build'), `the build sends to ${maskDsn(expected)}${carries === 'prefix' ? inexact : ''}`));
    else out.push(fail(`${pl}:dsn`, t('DSN in the build'), `the build sends to ${found.dsns.map(maskDsn).join(', ')}, expected ${maskDsn(expected)}${inexact}`, 'the app was built with another DSN: its events go to another project or server', 'set EXPO_PUBLIC_ARGUS_DSN to the DSN of this project for the build and build again'));
  } else out.push(skip(`${pl}:dsn`, t('DSN in the build'), 'no JS bundle recorded for this build (pass --bundle)'));
  // A known frame of the build's own map, resolved by the server through the uploaded symbols.
  const map = file('sourcemap', input.sourcemap);
  if (!map || !isFile(map)) {
    out.push(fail(`${pl}:symbols`, t('uploaded symbols resolve a frame of this build'), 'no JS source map recorded for this build', 'the build did not write a source map, so JavaScript errors of this build cannot be read', 'the @getargus/expo plugin sets SOURCEMAP_FILE (iOS) and the Gradle task picks the Hermes map (Android): run expo prebuild again, or pass --sourcemap'));
  } else {
    const known = knownFrame(readFileSync(map, 'utf8'));
    const generated = bundle ? basename(bundle) : basename(map).replace(/\.map$/, '');
    if (!known) out.push(fail(`${pl}:symbols`, t('uploaded symbols resolve a frame of this build'), `${basename(map)} maps no app source`, 'the source map of this build is empty or not readable', 'check the build output; pass --sourcemap'));
    else {
      const frame = { kind: 'js', file: generated, line: known.generated.line, column: known.generated.column };
      let res;
      try {
        res = await pipe<ResolveAnswer>(ctx, 'POST', `/projects/${p(ctx)}/artifact-sets/${encodeURIComponent(setId!)}/resolve-check`, { frames: [frame] });
      } catch (e) {
        res = undefined;
        out.push(fail(`${pl}:symbols`, t('uploaded symbols resolve a frame of this build'), `${proofHosts(ctx.dsn, ctx.url).pipeline} is not reachable`, e instanceof Error ? e.message : String(e), 'check the host of the DSN (--dsn / ARGUS_DSN / EXPO_PUBLIC_ARGUS_DSN)'));
      }
      if (res?.notServed) {
        out.push(notServed(`${pl}:symbols`, t('uploaded symbols resolve a frame of this build'), ctx, res));
        res = undefined;
      }
      if (res) {
        const r = res.body?.data?.frames?.[0];
        const want = `${known.original.source}:${known.original.line}`;
        const detail = `${generated}:${frame.line}:${frame.column} → expected ${want}`;
        if (res.status === 404 && !res.body?.data)
          out.push(fail(`${pl}:symbols`, t('uploaded symbols resolve a frame of this build'), `${detail}; the server answered 404`, errorText(res.body) && !/route/i.test(errorText(res.body)) ? `artifact set ${setId} is not on the server: the symbols of this build were not uploaded` : `artifact set ${setId} is not on the server (or the server is too old to check)`, `upload the symbols of this build: argus-build retry-upload --platform ${pl}`));
        else if (!r) out.push(fail(`${pl}:symbols`, t('uploaded symbols resolve a frame of this build'), `${detail}; the server answered ${res.status}${errorText(res.body) ? `: ${errorText(res.body)}` : ''}`, 'the server could not check the symbols of this build', 'upgrade the Argus server; look at its log'));
        else if (r.resolved && sameFile(r.resolved.file, known.original.source) && r.resolved.line === known.original.line)
          out.push(pass(`${pl}:symbols`, t('uploaded symbols resolve a frame of this build'), `${generated}:${frame.line}:${frame.column} → ${r.resolved.file}:${r.resolved.line}${r.resolved.function ? ` ${r.resolved.function}` : ''} (artifact set ${setId})`));
        else
          out.push(
            fail(
              `${pl}:symbols`,
              t('uploaded symbols resolve a frame of this build'),
              `${detail}; the server resolved ${r.resolved ? `${r.resolved.file}:${r.resolved.line}` : `nothing${r.reason ? ` (${r.reason})` : ''}`}`,
              r.resolved ? 'the symbols on the server for this build are not the ones this build produced (another build uploaded under the same id)' : `the server cannot read this build's frames with what was uploaded${r.reason ? `: ${r.reason}` : ''}`,
              `upload the symbols of exactly this build: argus-build retry-upload --platform ${pl}`,
            ),
          );
      }
    }
  }
  // Native symbols: this check does not cover them.
  const native = (record?.files ?? []).filter((f) => f.kind === 'dsym' || f.kind === 'elf' || f.kind === 'proguard').map((f) => f.kind);
  out.push(skip(`${pl}:native`, t('native symbols (dSYM / ELF / R8)'), `not covered by this check${native.length ? ` (${[...new Set(native)].join(', ')} uploaded by the build)` : ''}: they are checked when a native crash arrives (argus-build verify --event <id>)`));
  return out;
}

/* ---------------------------------------------------------------------------------- report */

export interface ReleaseProofReport {
  schema: typeof RELEASE_PROOF_SCHEMA;
  schema_version: 1;
  generated_at: string;
  release: string;
  project?: string | undefined;
  environment?: string | undefined;
  platforms: string[];
  /** The canaries this run registered (ids only; the token is in the app's error). */
  canaries: { platform: string; id: string; expires_at: string }[];
  verdict: { status: 'proven' | 'not_proven'; summary: string; missing: { id: string; title: string; cause?: string | undefined; fix?: string | undefined }[] };
  results: CheckResult[];
  monitoring?: ReleaseMonitoring | undefined;
}

export function proofReport(ctx: { release: string; project?: string | undefined; environment?: string | undefined }, platforms: string[], canaries: ReleaseProofReport['canaries'], results: CheckResult[], monitoring?: ReleaseMonitoring): ReleaseProofReport {
  const missing = results.filter((r) => r.status === 'fail').map((r) => ({ id: r.id, title: r.title, cause: r.cause, fix: r.fix }));
  const first = missing[0];
  return {
    schema: RELEASE_PROOF_SCHEMA,
    schema_version: 1,
    generated_at: new Date().toISOString(),
    release: ctx.release,
    project: ctx.project,
    ...(ctx.environment ? { environment: ctx.environment } : {}),
    platforms,
    canaries,
    verdict: {
      status: missing.length ? 'not_proven' : 'proven',
      summary: first ? `not proven — ${first.title}: ${first.cause ?? ''}` : `monitoring of release ${ctx.release} works on ${platforms.join(', ') || 'nothing'}`,
      missing,
    },
    results,
    ...(monitoring ? { monitoring } : {}),
  };
}

export function renderProof(r: ReleaseProofReport): string {
  const mark = { pass: 'PASS', fail: 'FAIL', skip: '  - ' } as const;
  const out = [`Argus release proof — release ${r.release}${r.project ? `, project ${r.project}` : ''}`, ''];
  for (const x of r.results) {
    out.push(`${mark[x.status]}  ${x.title}: ${x.detail}${x.link ? `\n      ${x.link}` : ''}`);
    if (x.status === 'fail') out.push(`      what is missing: ${x.cause}`, `      what to do:      ${x.fix}`);
  }
  out.push('');
  if (r.verdict.status === 'proven') out.push(`PROVEN: ${r.verdict.summary}.`);
  else out.push(`NOT PROVEN (${r.verdict.missing.length} missing): ${r.verdict.missing.map((m) => m.id).join(', ')}`);
  return out.join('\n');
}

/** The check route / page files and their marker lines in a Next app (generated by setup). */
export function verifyFiles(dir: string): { route?: string; client?: string } {
  const base = ['src/app', 'app'].map((d) => join(dir, d)).find((d) => isFile(join(d, 'api/argus-verify/route.ts')) || isFile(join(d, 'api/argus-verify/route.js')));
  if (!base) return {};
  const route = ['ts', 'js'].map((e) => join(base, `api/argus-verify/route.${e}`)).find(isFile);
  const client = ['tsx', 'jsx'].map((e) => join(base, `argus-verify/verify-client.${e}`)).find(isFile);
  return { ...(route ? { route } : {}), ...(client ? { client } : {}) };
}

export const relativeTo = (dir: string, file: string): string => (isAbsolute(file) ? relative(dir, file) : file);

/**
 * The DSN host is an Argus server; and does the read API answer from here with a read key? In a
 * split deployment the API hostname is behind Cloudflare Access: that is no failure here, because
 * the proof's own calls go to the DSN host (`proofHosts`); only the read-API hints are skipped.
 */
export async function checkProofServer(ctx: ProofContext): Promise<CheckResult> {
  const id = 'dsn';
  const title = 'DSN and server';
  const hosts = proofHosts(ctx.dsn, ctx.url);
  try {
    parseDsn(ctx.dsn);
  } catch (e) {
    return fail(id, title, 'the DSN does not parse', e instanceof Error ? e.message : String(e), 'use the DSN `argus bootstrap` printed: https://<ingest key>@<host>');
  }
  try {
    const res = await ctx.fetch(`${hosts.pipeline}/health`);
    if (!res.ok) return fail(id, title, `${hosts.pipeline}/health answered ${res.status}`, 'the DSN host answers but is not an Argus server (or a proxy rejects the request)', 'check the host part of the DSN');
  } catch (e) {
    return fail(id, title, `${hosts.pipeline} is not reachable`, e instanceof Error ? e.message : String(e), 'start the server, or fix the host and port in the DSN');
  }
  let why = '';
  try {
    const res = await ctx.fetch(`${hosts.api}/api/v1/projects`, { headers: ctx.readKey ? { authorization: `Bearer ${ctx.readKey}` } : {} });
    if (isAccessLogin(res)) why = `${hosts.api} is behind Cloudflare Access`;
    else if (res.status === 404) why = `${hosts.api} serves no read API (an ingest hostname)`;
    else if (!ctx.readKey) why = 'no read key (ARGUS_API_KEY)';
  } catch (e) {
    why = `${hosts.api} is not reachable (${e instanceof Error ? e.message : String(e)})`;
  }
  ctx.readApi = !why;
  const where = hosts.split ? `events and the build-pipeline calls go to ${hosts.pipeline}, the read API is ${hosts.api}` : `${hosts.api} is an Argus server`;
  return pass(id, title, `${where}; the DSN is well-formed${why ? `; ${why}: the hints that need the read API are skipped` : ''}`);
}

/** Without the read API: the pipeline key and the project, checked on the release's monitoring state (a pipeline route). */
export async function checkPipelineKey(ctx: ProofContext): Promise<CheckResult> {
  const id = 'read-key';
  const title = 'key and project';
  const { name } = pipelineKey(ctx);
  if (!ctx.project) return fail(id, title, 'no project', 'the project cannot be looked up without the read API', 'pass --project <slug> or set ARGUS_PROJECT (the project the key belongs to)');
  let r: Answer<unknown>;
  try {
    r = await pipe<unknown>(ctx, 'GET', `/projects/${p(ctx)}/releases/${encodeURIComponent(ctx.release)}/monitoring`);
  } catch (e) {
    return fail(id, title, `${proofHosts(ctx.dsn, ctx.url).pipeline} is not reachable`, e instanceof Error ? e.message : String(e), 'check the host of the DSN (--dsn / ARGUS_DSN)');
  }
  if (r.notServed) return notServed(id, title, ctx, r);
  if (r.status === 401 || r.status === 403) return fail(id, title, `the server refused ${name} (${r.status})`, 'the key is wrong, revoked or of another kind, or the server is too old to take the upload key here', 'use the upload key of this project (`argus key --kind upload`, ARGUS_UPLOAD_KEY), or a read key (ARGUS_API_KEY)');
  if (r.status === 404 && /project/i.test(errorText(r.body))) return fail(id, title, `project ${ctx.project} is not visible to ${name}`, 'wrong project slug, or a key of another project', 'pass --project / ARGUS_PROJECT = the project the key belongs to');
  return pass(id, title, `project ${ctx.project}, ${name}`);
}

/** The ingest key in the DSN, checked with the probe request the server never stores (`x-argus-probe`). */
export async function checkIngestKey(ctx: ProofContext): Promise<CheckResult> {
  const id = 'ingest-key';
  const title = 'ingest key accepted';
  let dsn;
  try {
    dsn = parseDsn(ctx.dsn);
  } catch {
    return skip(id, title, 'no usable DSN');
  }
  try {
    const res = await ctx.fetch(`${dsn.base}/v1/events`, { method: 'POST', headers: { authorization: `Bearer ${dsn.key}`, 'content-type': 'application/json', 'x-argus-probe': '1' }, body: '{}' });
    if (res.status === 400) return pass(id, title, 'the server accepts the DSN key (the probe stores nothing)');
    if (res.status === 401) return fail(id, title, 'the server refuses the DSN key (401)', 'the ingest key in the DSN does not exist on this server or was revoked, so the app sends into nothing', 'use the current ingest key of the project (`argus key --kind ingest`) in the DSN of the app');
    if (res.status === 403) return fail(id, title, 'the server refuses the DSN key (403)', 'the DSN holds a key of the wrong kind (only an ingest key may send events)', 'use the project\'s ingest key (prefix argus_pk_) in the DSN');
    return skip(id, title, `the probe answered ${res.status}`);
  } catch (e) {
    return fail(id, title, `${dsn.base} is not reachable`, e instanceof Error ? e.message : String(e), 'start the server, or fix the host and port in the DSN');
  }
}

export interface ProveOptions {
  ctx: ProofContext;
  /** The app (Next: holds app/api/argus-verify; mobile: the project root with .argus/builds). */
  dir: string;
  /** Platforms asked for; default: node, plus web when a browser is given. */
  platforms?: ProofPlatform[] | undefined;
  appUrl?: string | undefined;
  browser?: string | undefined;
  workDir: string;
  /** Mobile: the build to check when it wrote no record. */
  mobile?: Pick<MobileBuildInput, 'artifactSetId' | 'sourcemap' | 'bundle'> | undefined;
  /** Also fail on parts the server could not prove yet (status unknown). */
  strict?: boolean | undefined;
  /** The server check route's path (`--check-path`); default `/api/argus-verify`. */
  checkPath?: string | undefined;
  /** Replaceable in tests. */
  triggerServer?: typeof triggerServerCheck;
  openPage?: typeof openCheckPage;
}

/** The whole probe: what `argus-build verify --release <r>` runs. Never throws for a server answer. */
export async function proveRelease(o: ProveOptions): Promise<ReleaseProofReport> {
  const { ctx } = o;
  const results: CheckResult[] = [];
  const canaries: ReleaseProofReport['canaries'] = [];
  const asked = o.platforms?.length ? o.platforms : (['node', ...(o.browser ? ['web' as const] : [])] as ProofPlatform[]);
  const platforms = [...new Set(asked)];
  const failed = (from = 0): boolean => results.slice(from).some((r) => r.status === 'fail');
  const done = (monitoring?: ReleaseMonitoring): ReleaseProofReport => proofReport(ctx, platforms, canaries, results, monitoring);

  results.push(await checkProofServer(ctx));
  if (failed()) return done();
  if (!ctx.readKey && !ctx.uploadKey) {
    results.push(fail('read-key', 'key and project', 'no key', 'a release can only be proven by asking the server what arrived', 'set ARGUS_UPLOAD_KEY to the upload key of the project (the one the build already uses for symbols), or ARGUS_API_KEY to a read key'));
    return done();
  }
  results.push(await (ctx.readApi ? checkReadKey(ctx) : checkPipelineKey(ctx)));
  if (failed()) return done();
  results.push(await checkIngestKey(ctx));

  const mobile = platforms.filter((x): x is MobilePlatform => x === 'ios' || x === 'android');
  for (const pl of mobile) results.push(...(await checkMobileBuild(ctx, { dir: o.dir, platform: pl, expectedDsn: ctx.dsn, ...o.mobile })));

  const live = platforms.filter((x): x is 'web' | 'node' => x === 'web' || x === 'node');
  const canaryFrom = results.length;
  if (live.length) {
    const files = verifyFiles(o.dir);
    const marker = (file: string | undefined, key: keyof typeof VERIFY_MARKERS): MarkerLine | undefined => {
      const line = file ? markerLine(file, VERIFY_MARKERS[key]) : undefined;
      return file && line ? { file: relativeTo(o.dir, file), line } : undefined;
    };
    // No Next.js route file: a Node service whose check is @getargus/node's handleVerifyRequest. Its
    // canary is thrown inside the SDK, so there is no marker line of the app to compare with.
    const sdkEntry = !files.route;
    if (!o.appUrl) results.push(fail('trigger', 'canary error from the app', 'no --app-url', 'nothing can make the deployed app throw the canary error', 'pass --app-url <the deployed app>, started with ARGUS_VERIFY=1 (the check route answers 404 otherwise)'));
    else {
      const triggerServer = o.triggerServer ?? triggerServerCheck;
      const openPage = o.openPage ?? openCheckPage;
      for (const pl of live) {
        if (pl === 'web' && sdkEntry) {
          results.push(fail('web:trigger', 'web: canary error from the page', `no app/api/argus-verify in ${o.dir}`, 'the app has no check page, so the probe cannot make its real browser build throw', 'run `argus-build setup --with-verify-route` in the Next.js app, rebuild and deploy (it answers 404 unless ARGUS_VERIFY=1), or --platform node to prove the server part only'));
          continue;
        }
        if (pl === 'web' && !o.browser) {
          results.push(fail('web:trigger', 'web: canary error from the page', 'no --browser', 'the browser part can only be proven by opening the check page in a real browser', 'pass --browser <Chrome binary> (headless), or --platform node to prove the server part only'));
          continue;
        }
        const reg = files.route ? await registerCanary(ctx, pl, routeNonceLimit(readText(files.route)), relativeTo(o.dir, files.route)) : await registerCanary(ctx, pl);
        results.push(reg.result);
        if (!reg.canary || reg.result.status === 'fail') continue;
        canaries.push({ platform: pl, id: reg.canary.id, expires_at: reg.canary.expires_at });
        const page = pl === 'web' ? await openPage(o.browser!, o.appUrl, reg.canary.token, o.workDir) : undefined;
        const trig = page ? page.result : await triggerServer(ctx, o.appUrl, reg.canary.token, o.checkPath);
        results.push({ ...trig, id: `${pl}:${trig.id}`, title: `${pl}: ${trig.title}` });
        if (trig.status === 'fail') continue;
        let got: { arrival?: CanaryArrival; state?: CanaryState['state']; stray?: StrayCanary | undefined };
        try {
          got = await waitForCanary(ctx, reg.canary, pl);
        } finally {
          page?.close();
        }
        if (!got.arrival) got = { ...got, stray: await findStrayCanary(ctx, reg.canary.token, pl) };
        const noMarker = sdkEntry
          ? `no Next.js check route in ${o.dir}: the canary came from the check of @getargus/node (handleVerifyRequest), whose source line is the SDK's, not this build's; the server's "symbols" part judges the app's own errors`
          : undefined;
        results.push(...judgeArrival(ctx, pl, got, marker(pl === 'node' ? files.route : files.client, pl === 'node' ? 'server' : 'browser'), noMarker));
        if (pl === 'web' && got.arrival) results.push(await checkCanaryTrace(ctx, got.arrival.event_id));
      }
    }
  }
  // Wait for the server's state only when the canaries arrived: then it must catch up with them.
  const m = await checkMonitoring(ctx, platforms, { wait: live.length > 0 && canaries.length > 0 && !failed(canaryFrom), strict: !!o.strict });
  results.push(...m.results);
  return done(m.monitoring);
}
