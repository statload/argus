/**
 * The SDK's own diagnosis (docs/adr/0022, G5): what this runtime's SDK knows about its
 * integration, and what is wrong with it, each problem with a fix.
 *
 * Safe to call in production: no network of its own, no event content, no keys (the DSN is
 * masked to its key prefix and host), bounded output. Nothing here is imported by `init` or the
 * capture path, so a bundle that never calls `getDiagnostics()` does not contain it.
 *
 * Two halves, so other tools can use the same rules:
 *  - `diagnosticInput(client)` collects the facts from a client's public surface. It is
 *    self-contained on purpose (no imports, no module state): `argus-build doctor` injects its
 *    source into a page that bundles the SDK without this module and runs it there.
 *  - `diagnose(input)` turns the facts into the report. Pure.
 */
import type { ArgusClient } from './client';
import type { HealthSnapshot } from './health';

export const DIAGNOSTICS_SCHEMA = 'argus.sdk-diagnostics';

/** The facts, as collected inside the runtime. Every field is plain JSON. */
export interface DiagnosticInput {
  /** A client exists in the process-wide slot. */
  client_found: boolean;
  sdk?: { name?: string; version?: string };
  enabled?: boolean;
  disabled_reason?: string;
  runtime_id?: string;
  /** `init` calls in this runtime, and the copies of `@getargus/core` that made them. */
  inits: number;
  copies: number;
  /** `https://argus_pk_ab…@host`: the key's prefix and four characters, never the key. */
  dsn?: string;
  /** Origin of the ingest endpoint. */
  endpoint?: string;
  key_kind?: string;
  release?: string;
  dist?: string;
  environment?: string;
  platform?: string;
  artifact_set_id?: string;
  sample_rate?: number;
  sessions?: boolean;
  trace_propagation_targets?: number;
  before_send?: boolean;
  debug?: boolean;
  health?: HealthSnapshot;
  recorder?: { enabled: boolean; entries: number; bytes: number };
  /** Browser only: the page's origin and whether the browser thinks it is online. */
  page?: { origin?: string; online?: boolean };
}

export interface DiagnosticProblem {
  /** Stable machine code, e.g. `no_dsn`, `wrong_key_kind`, `csp_blocked`. */
  code: string;
  severity: 'error' | 'warning' | 'info';
  message: string;
  fix: string;
}

export interface SdkDiagnostics {
  schema: typeof DIAGNOSTICS_SCHEMA;
  schema_version: 1;
  sdk: { name?: string; version?: string };
  enabled: boolean;
  disabled_reason?: string;
  runtime: { id?: string; platform?: string; inits: number; copies: number; page?: { origin?: string; online?: boolean } };
  config: {
    dsn?: string;
    endpoint?: string;
    key_kind?: string;
    release?: string;
    dist?: string;
    environment?: string;
    artifact_set_id?: string;
    sample_rate?: number;
    sessions?: boolean;
    trace_propagation_targets?: number;
    before_send?: boolean;
    debug?: boolean;
  };
  transport: {
    delivered: number;
    last_success_at?: string;
    last_failure?: string;
    last_failure_detail?: string;
    last_failure_at?: string;
    consecutive_failures: number;
    circuit: 'closed' | 'open';
  };
  queue: { depth: number; bytes: number; storage: string; durable?: boolean; dropped: Record<string, number> };
  sampling: { rate: number; session_sampled: boolean };
  recorder?: { enabled: boolean; entries: number; bytes: number };
  capabilities: Record<string, boolean | string | number>;
  problems: DiagnosticProblem[];
}

const KEY_KINDS: Record<string, string> = { pk: 'ingest', up: 'upload', rk: 'read', ak: 'admin', fk: 'fix' };

/** The kind of an Argus key from its prefix (`argus_pk_…` = ingest); `unknown` otherwise. */
export function keyKind(key: string | undefined): string | undefined {
  if (!key) return undefined;
  const m = /^argus_([a-z]{2})_/.exec(key);
  return (m && KEY_KINDS[m[1]!]) ?? 'unknown';
}

/** `https://argus_pk_ab…@host`: enough to recognise a key, never enough to use it. */
export function maskDsn(dsn: string): string {
  return (
    String(dsn)
      .replace(/^(\w+:\/\/)([^@/]*)@/, (_, scheme: string, key: string) => {
        const m = /^(argus_[a-z]{2}_)(.{0,4})/.exec(key);
        return `${scheme}${m ? `${m[1]}${m[2]}…` : `${key.slice(0, 2)}…`}@`;
      })
      // Whatever shape the string has (a DSN that does not parse): no key survives.
      .replace(/(argus_[a-z]{2}_)([A-Za-z0-9]{4})[A-Za-z0-9]+/g, '$1$2…')
  );
}

/**
 * Collects the facts from a client. Self-contained: it reads only the client's public surface
 * and globals, and may be serialized (`Function.prototype.toString`) and run elsewhere.
 */
export async function diagnosticInput(client?: unknown): Promise<DiagnosticInput> {
  const g = globalThis as unknown as Record<symbol, { client?: unknown; inits?: number; copies?: unknown[] } | undefined> & {
    location?: { origin?: string };
    navigator?: { onLine?: boolean };
  };
  const slot = g[Symbol.for('argus.client')];
  const c = (client ?? slot?.client) as
    | {
        enabled?: boolean;
        disabledReason?: string;
        runtimeId?: string;
        ingestUrl?: string;
        options?: Record<string, unknown>;
        getHealth?: () => Promise<HealthSnapshot>;
        getRecorder?: () => { enabled: boolean; entries: number; bytes: number };
      }
    | undefined;
  const input: DiagnosticInput = { client_found: !!c, inits: slot?.inits ?? (c ? 1 : 0), copies: slot?.copies?.length ?? (c ? 1 : 0) };
  if (g.location?.origin !== undefined || g.navigator?.onLine !== undefined) {
    input.page = {};
    if (typeof g.location?.origin === 'string') input.page.origin = g.location.origin;
    if (typeof g.navigator?.onLine === 'boolean') input.page.online = g.navigator.onLine;
  }
  if (!c) return input;
  const o = c.options ?? {};
  const str = (v: unknown): string | undefined => (typeof v === 'string' && v !== '' ? v.slice(0, 200) : undefined);
  const set = <K extends keyof DiagnosticInput>(k: K, v: DiagnosticInput[K] | undefined): void => {
    if (v !== undefined) input[k] = v;
  };
  const sdk = o.sdk as { name?: string; version?: string } | undefined;
  if (sdk) input.sdk = { ...(sdk.name ? { name: String(sdk.name) } : {}), ...(sdk.version ? { version: String(sdk.version) } : {}) };
  input.enabled = c.enabled === true;
  set('disabled_reason', str(c.disabledReason));
  set('runtime_id', str(c.runtimeId));
  const dsn = str(o.dsn);
  let key: string | undefined = str(o.ingestKey);
  if (dsn) {
    const m = /^(\w+:\/\/)([^@/]*)@([^/?#]+)/.exec(dsn);
    if (m) {
      key = m[2];
      const k = /^(argus_[a-z]{2}_)(.{0,4})/.exec(m[2]!);
      input.dsn = `${m[1]}${k ? `${k[1]}${k[2]}…` : `${m[2]!.slice(0, 2)}…`}@${m[3]}`;
    } else input.dsn = 'unparsable';
  }
  if (key) {
    const k = /^argus_([a-z]{2})_/.exec(key);
    const kinds: Record<string, string> = { pk: 'ingest', up: 'upload', rk: 'read', ak: 'admin', fk: 'fix' };
    input.key_kind = (k && kinds[k[1]!]) ?? 'unknown';
  }
  const url = str(c.ingestUrl) ?? str(o.endpoint);
  if (url) {
    const m = /^(\w+:\/\/[^/?#]+)/.exec(url);
    if (m) input.endpoint = m[1];
  }
  set('release', str(o.release));
  set('dist', str(o.dist));
  set('environment', str(o.environment));
  set('platform', str(o.platform));
  set('artifact_set_id', str(o.artifactSetId) ?? str((globalThis as { __ARGUS_ARTIFACT_SET_ID__?: unknown }).__ARGUS_ARTIFACT_SET_ID__));
  input.sample_rate = typeof o.sampleRate === 'number' ? o.sampleRate : 1;
  input.sessions = o.sessions !== false;
  input.trace_propagation_targets = Array.isArray(o.tracePropagationTargets) ? o.tracePropagationTargets.length : 0;
  input.before_send = typeof o.beforeSend === 'function';
  input.debug = !!o.debug;
  try {
    if (typeof c.getHealth === 'function') input.health = await c.getHealth();
  } catch {
    /* reported as missing health */
  }
  try {
    if (typeof c.getRecorder === 'function') {
      const r = c.getRecorder();
      input.recorder = { enabled: !!r.enabled, entries: Number(r.entries) || 0, bytes: Number(r.bytes) || 0 };
    }
  } catch {
    /* no recorder */
  }
  return input;
}

const FAILURE: Record<string, [string, string]> = {
  http_401: ['the server refuses the DSN key (401): it does not exist on that server or was revoked', 'use the current ingest key of the project (the DSN `argus bootstrap` printed, or a new key from `argus key --kind ingest`)'],
  http_403: ['the server refuses the DSN key (403): it is not an ingest key, or not bound to a project', 'use the project\'s ingest key (prefix argus_pk_) in the DSN'],
  http_429: ['the server rate-limits this project (429); the SDK retries', 'raise ARGUS_INGEST_RATE / ARGUS_INGEST_BURST on the server if the traffic is legitimate'],
  http_503: ['the server is temporarily unavailable or applies backpressure (503); the SDK retries', 'check the server: `argus doctor`, and `argus diagnose` for a worker that is behind'],
  timeout: ['delivery requests time out', 'check that the DSN host is reachable from this runtime (firewall, proxy)'],
  fetch_failed: [
    'the delivery request failed before any response; a browser does not say why: CORS (a proxy in front of Argus that does not allow this origin), a Content-Security-Policy without the Argus origin in connect-src, an ad blocker, offline, DNS or TLS',
    'run `argus-build doctor --app-url <this page>`: it checks CORS and the CSP from outside; the browser console names a CSP or CORS block',
  ],
  csp: ['the page\'s Content-Security-Policy blocks requests to Argus', 'add the Argus origin to the connect-src directive of the page\'s CSP'],
};

const FETCH_FAILED_MOBILE: [string, string] = [
  'the delivery request failed before any response: no network, the DSN host does not resolve or is unreachable from the device, TLS (a certificate the device does not trust), or a cleartext http:// DSN that iOS ATS / Android blocks',
  'open the DSN host from the device\'s browser; use an https DSN with a trusted certificate (or allow cleartext for a development host); `argus-build doctor` checks the server side',
];

function failureText(detail: string): [string, string] {
  const exact = FAILURE[detail];
  if (exact) return exact;
  const [kind, code] = detail.split(':', 2) as [string, string | undefined];
  switch (kind) {
    case 'dns':
      return [`the DSN host does not resolve (${code})`, 'fix the host in the DSN (a typo, an internal name used outside the network, or a missing DNS record)'];
    case 'tls':
      return [`TLS to the DSN host fails (${code})`, 'serve Argus with a certificate this runtime trusts (or use the right https host / port in the DSN)'];
    case 'refused':
      return ['nothing accepts connections at the DSN host and port', 'start the server or fix the port in the DSN'];
    case 'timeout':
      return [`connecting to the DSN host times out (${code})`, 'check firewall / proxy between this runtime and Argus'];
    default:
      if (/^http_5\d\d$/.test(detail)) return FAILURE.http_503!;
      return [`delivery fails: ${detail}`, 'check that the DSN host is reachable from this runtime'];
  }
}

/** Turns the facts into the report with its problems. Pure. */
export function diagnose(input: DiagnosticInput): SdkDiagnostics {
  const h = input.health;
  const caps = { ...(h?.capabilities ?? {}) };
  const problems: DiagnosticProblem[] = [];
  const add = (code: string, severity: DiagnosticProblem['severity'], message: string, fix: string): void => void problems.push({ code, severity, message, fix });
  const mobile = input.platform === 'ios' || input.platform === 'android';

  if (!input.client_found) {
    add('not_initialised', 'error', 'no Argus client exists in this runtime: init() was never called here (or ran in another runtime / bundle)', 'call init at the entry point of this runtime; `argus-build discover` lists the entry points and whether init reaches them');
  } else if (!input.enabled) {
    const r = input.disabled_reason;
    if (r === 'no_dsn') add('no_dsn', 'error', 'the SDK is disabled: no DSN reached init in this runtime (the variable is unset or empty here)', 'set the DSN where this runtime runs: ARGUS_DSN for servers, ARGUS_BROWSER_DSN (runtime) or NEXT_PUBLIC_ARGUS_DSN (build time) for the browser, EXPO_PUBLIC_ARGUS_DSN for Expo; `argus-build discover` shows how init gets it');
    else if (r === 'invalid_dsn') add('invalid_dsn', 'error', `the SDK is disabled: the DSN does not parse (${input.dsn ?? 'unparsable'})`, 'use the DSN exactly as `argus bootstrap` printed it: https://<ingest key>@<host>[:port]');
    else if (r === 'no_fetch') add('no_fetch', 'error', 'the SDK is disabled: this runtime has no fetch', 'pass `fetch` to init (Node < 18, old React Native)');
    else add('disabled', 'warning', 'the SDK is disabled by `enabled: false`', 'remove `enabled: false` where events should be sent');
  }
  if (input.key_kind && input.key_kind !== 'ingest') {
    add('wrong_key_kind', 'error', `the DSN holds ${input.key_kind === 'unknown' ? 'something that is not an Argus key' : `an ${input.key_kind} key`}, not an ingest key${input.key_kind === 'unknown' ? '' : ' (and that key is a secret that must not ship in an app)'}`, 'use the project\'s ingest key (prefix argus_pk_) in the DSN; revoke the exposed key if it was shipped');
  }
  if (caps.consent === 'withheld') {
    add('consent_withheld', 'info', 'consent is withheld: every event is dropped on the device and native crash reports are deleted unsent (by design)', 'nothing to fix if the user withheld consent; otherwise pass the stored decision to init({ consent }) / call setConsent(\'granted\')');
  }
  if (input.inits > 1) add('initialised_twice', 'warning', `init() ran ${input.inits} times in this runtime: each call replaces the client and its options, the last one wins`, 'call init once, at the entry point; `argus-build discover` lists the init sites');
  if (input.copies > 1) add('sdk_copies', 'warning', `${input.copies} copies of @getargus/core are loaded in this runtime`, 'deduplicate the @getargus packages (one version; check the lockfile)');
  if (typeof caps.csp_blocked === 'string') add('csp_blocked', 'error', `the page's Content-Security-Policy blocked the request to Argus (${caps.csp_blocked})`, `add ${input.endpoint ?? 'the Argus origin'} to the connect-src directive of the CSP`);
  if (h && h.consecutive_failures > 0 && h.last_failure_detail) {
    if (!((h.last_failure_detail === 'fetch_failed' || h.last_failure_detail === 'csp') && typeof caps.csp_blocked === 'string')) {
      // A phone has no CORS, CSP or ad blocker: the fetch failure is the network or the server.
      const [message, fix] = mobile && h.last_failure_detail === 'fetch_failed' ? FETCH_FAILED_MOBILE : failureText(h.last_failure_detail);
      const offline = input.page?.online === false && h.last_failure_detail === 'fetch_failed';
      add(
        offline ? 'offline' : `delivery_${h.last_failure_detail.replace(/[^a-z0-9_]/gi, '_').toLowerCase()}`,
        offline ? 'info' : 'error',
        offline ? `the ${mobile ? 'device' : 'browser'} is offline; events wait in the queue` : `${message} — ${h.consecutive_failures} failure(s) in a row, ${h.queue_depth} event(s) waiting`,
        offline ? 'nothing to fix: they are sent when the browser is online again' : fix,
      );
    }
  }
  if (h) {
    const d = h.dropped ?? {};
    const n = (k: string): number => d[k] ?? 0;
    const overflow = Object.keys(d).filter((k) => k.startsWith('overflow')).reduce((a, k) => a + (d[k] ?? 0), 0);
    if (overflow + n('ttl_expired') > 0) add('queue_dropped', n('overflow_error') + n('overflow_crash') > 0 ? 'error' : 'warning', `the queue dropped ${overflow + n('ttl_expired')} event(s) (${overflow} over capacity, ${n('ttl_expired')} expired) before they could be delivered`, 'they could not be sent in time: see the delivery failure; offline devices drop the oldest low-priority events first');
    if (n('rejected:quota_exceeded') > 0) add('server_quota', 'warning', `the server dropped ${n('rejected:quota_exceeded')} event(s) over the project's per-minute limit`, 'raise the project limits (PUT /api/v1/projects/<p>/settings/ingest) or find what floods it; `argus diagnose` shows which kind');
    if (n('rejected:sampled') > 0) add('server_sampled', 'info', `the server sampled out ${n('rejected:sampled')} telemetry event(s) (errors are never sampled)`, 'raise sample_rates in the project\'s ingest settings to keep more');
    const otherRejected = Object.keys(d).filter((k) => k.startsWith('rejected:') && k !== 'rejected:quota_exceeded' && k !== 'rejected:sampled');
    if (otherRejected.length) add('server_rejected', 'warning', `the server refused events: ${otherRejected.map((k) => `${k.slice(9)} ${d[k]}`).join(', ')}`, '`argus diagnose` names the reason and the newest example');
    if (n('before_send') > 0) add('before_send', 'info', `beforeSend dropped ${n('before_send')} event(s)`, 'returning null from beforeSend drops the event: check the hook if an error is missing');
    if (n('spool_error') > 0) add('spool_error', 'warning', `the queue's storage failed ${n('spool_error')} time(s)`, 'storage is full or blocked; the SDK falls back to memory');
    if (n('too_large') + n('bad_request') > 0) add('dropped_unsendable', 'warning', `${n('too_large') + n('bad_request')} event(s) could not be sent at all (too large or refused as malformed)`, 'keep attributes small; update the SDK');
    if (caps.durable_spool === false) add('queue_not_durable', 'warning', `the queue is in memory (${h.storage}): events waiting while offline are lost when the ${mobile ? 'app is killed' : 'page or process goes away'}`, mobile ? 'install expo-sqlite or react-native-mmkv, or build with the native module; keep `persist` on' : 'keep `persist` on; IndexedDB is unavailable in some private modes');
    if (!h.sampled) add('session_sampled_out', 'info', `this session is outside the sample (sampleRate ${h.sample_rate}): non-error telemetry is held back, errors are still sent`, 'raise sampleRate if every session\'s telemetry is needed');
  } else if (input.client_found && input.enabled) {
    add('no_health', 'warning', 'the client did not answer getHealth()', 'update the SDK');
  }
  if (mobile) {
    if (caps.native_module === false) add('native_module_absent', 'error', 'the app runs without the Argus native module: native crashes, the binary\'s release / build identity and the native queue are missing', 'install @getargus/expo and rebuild the binary (expo prebuild / eas build); Expo Go cannot load native modules');
    else if (caps.native_crash_capture === false) add('native_crash_capture_off', 'warning', 'native crash capture is not installed in this binary', 'rebuild with the @getargus/expo config plugin; see the native module\'s health (native_* capabilities)');
    if (caps.fatal_delivery === 'best_effort') add('fatal_error_not_kept', 'warning', 'the queue is in memory, so a fatal JS error is sent only if its request completes within fatalPersistTimeoutMs (default 300 ms) before the app closes; otherwise it is lost', 'keep `persist` on with expo-sqlite or react-native-mmkv installed, or build with the native queue');
  }
  if (input.client_found && input.enabled) {
    if (!input.release) add('no_release', 'warning', 'no release is set: errors cannot be matched to regressions, fixes, commits or artifacts', 'set ARGUS_RELEASE (or `release` in init) where this runtime runs');
    if (!input.artifact_set_id && (input.platform === 'web' || mobile)) add('no_artifact_set_id', 'warning', 'no artifact set id: the server cannot pick the source maps of this build', 'wrap the build with withArgus (next.config / metro.config) or pass artifactSetId to init');
    if (h && h.delivered === 0 && h.consecutive_failures === 0 && h.queue_depth === 0) add('nothing_sent', 'info', 'nothing has been sent from this runtime yet', 'capture a test error (captureException(new Error(\'argus test\'))) and look again');
  }
  const out: SdkDiagnostics = {
    schema: DIAGNOSTICS_SCHEMA,
    schema_version: 1,
    sdk: input.sdk ?? {},
    enabled: input.enabled === true,
    runtime: { inits: input.inits, copies: input.copies },
    config: {},
    transport: { delivered: h?.delivered ?? 0, consecutive_failures: h?.consecutive_failures ?? 0, circuit: h?.circuit ?? 'closed' },
    queue: { depth: h?.queue_depth ?? 0, bytes: h?.queue_bytes ?? 0, storage: h?.storage ?? 'none', dropped: { ...(h?.dropped ?? {}) } },
    sampling: { rate: h?.sample_rate ?? input.sample_rate ?? 1, session_sampled: h?.sampled ?? true },
    capabilities: caps,
    problems,
  };
  if (input.disabled_reason) out.disabled_reason = input.disabled_reason;
  if (input.runtime_id) out.runtime.id = input.runtime_id;
  if (input.platform) out.runtime.platform = input.platform;
  if (input.page) out.runtime.page = input.page;
  for (const k of ['dsn', 'endpoint', 'key_kind', 'release', 'dist', 'environment', 'artifact_set_id', 'sample_rate', 'sessions', 'trace_propagation_targets', 'before_send', 'debug'] as const) {
    if (input[k] !== undefined) (out.config as Record<string, unknown>)[k] = input[k];
  }
  if (h?.last_success_at) out.transport.last_success_at = h.last_success_at;
  if (h?.last_failure) out.transport.last_failure = h.last_failure;
  if (h?.last_failure_detail) out.transport.last_failure_detail = h.last_failure_detail;
  if (h?.last_failure_at) out.transport.last_failure_at = h.last_failure_at;
  if (typeof caps.durable_spool === 'boolean') out.queue.durable = caps.durable_spool;
  if (input.recorder) out.recorder = input.recorder;
  return out;
}

/**
 * The SDK's own diagnosis of this runtime: effective configuration (keys masked), delivery state
 * with the last failure's reason, queue depth and drops by reason, sampling, init calls and SDK
 * copies, release / build identity, recorder and platform capabilities (native module,
 * persistent queue on React Native / Expo), and the problems found, each with a fix. No network,
 * no event content. Pass a client to diagnose that one instead of the process-wide client.
 */
export async function getDiagnostics(client?: ArgusClient): Promise<SdkDiagnostics> {
  return diagnose(await diagnosticInput(client));
}
