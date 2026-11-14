import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  ArgusClient,
  CORE_SDK_VERSION,
  MemorySpool,
  captureException,
  createFetchTransport,
  diagnose,
  diagnosticInput,
  getDiagnostics,
  init,
  keyKind,
  maskDsn,
  networkErrorCode,
  setClient,
  type ArgusOptions,
} from '../src/index';
import { FakeTransport, fakeClock, status } from './helpers';

const DSN = 'https://argus_pk_abcdefghijklmnop@argus.example.com';

function make(opts: Partial<ArgusOptions> = {}) {
  const transport = new FakeTransport();
  const client = new ArgusClient({
    transport,
    dsn: DSN,
    spool: new MemorySpool(),
    clock: fakeClock(),
    release: 'web@1.0.0',
    platform: 'node',
    healthIntervalMs: 0,
    ...opts,
  });
  return { client, transport };
}

const codes = (d: { problems: { code: string }[] }): string[] => d.problems.map((p) => p.code);

describe('getDiagnostics', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-11-14T10:00:00.000Z'));
  });
  afterEach(() => {
    vi.useRealTimers();
    setClient(undefined);
    const slot = (globalThis as Record<symbol, { inits?: number; copies?: unknown[] }>)[Symbol.for('argus.client')];
    if (slot) {
      delete slot.inits;
      delete slot.copies;
    }
  });

  it('a healthy client: masked DSN, identity, transport state, no problems', async () => {
    const { client } = make({ artifactSetId: 'web-1.0.0-abc', environment: 'prod', tracePropagationTargets: ['https://api.example.com'] });
    client.captureException(new Error('x')); // + session.start
    await client.flush();
    const d = await getDiagnostics(client);
    expect(d.schema).toBe('argus.sdk-diagnostics');
    expect(d.config).toMatchObject({ dsn: 'https://argus_pk_abcd…@argus.example.com', key_kind: 'ingest', release: 'web@1.0.0', artifact_set_id: 'web-1.0.0-abc', trace_propagation_targets: 1 });
    expect(JSON.stringify(d)).not.toContain('abcdefghijklmnop');
    expect(d.transport).toMatchObject({ delivered: 2, consecutive_failures: 0, circuit: 'closed', last_success_at: '2026-11-14T10:00:00.000Z' });
    expect(d.queue).toMatchObject({ depth: 0, storage: 'memory' });
    expect(d.problems).toEqual([]);
    // Bounded and plain JSON.
    expect(JSON.stringify(d).length).toBeLessThan(4000);
    expect(JSON.parse(JSON.stringify(d))).toEqual(d);
  });

  it('DSN missing at runtime: disabled with the reason and where to set it', async () => {
    const client = new ArgusClient({ release: 'r' });
    expect(client.enabled).toBe(false);
    expect(client.disabledReason).toBe('no_dsn');
    const d = await getDiagnostics(client);
    expect(d.enabled).toBe(false);
    expect(codes(d)).toEqual(['no_dsn']);
    expect(d.problems[0]!.fix).toContain('ARGUS_BROWSER_DSN');
    expect(new ArgusClient({ dsn: 'not a dsn' }).disabledReason).toBe('invalid_dsn');
    expect(new ArgusClient({ dsn: DSN, enabled: false }).disabledReason).toBe('disabled');
    expect(new ArgusClient({ dsn: DSN, fetch: undefined as never }).disabledReason).toBe(typeof fetch === 'function' ? undefined : 'no_fetch');
  });

  it('no client at all: not initialised in this runtime', async () => {
    setClient(undefined);
    const d = await getDiagnostics();
    expect(codes(d)).toEqual(['not_initialised']);
  });

  it('a DSN with an upload key: named, and the key never printed', async () => {
    const { client } = make({ dsn: 'https://argus_up_secretsecretsecret@argus.example.com' });
    const d = await getDiagnostics(client);
    expect(d.config.key_kind).toBe('upload');
    expect(codes(d)).toContain('wrong_key_kind');
    expect(d.problems.find((p) => p.code === 'wrong_key_kind')!.message).toContain('an upload key');
    expect(JSON.stringify(d)).not.toContain('secretsecret');
    expect(keyKind('argus_rk_x')).toBe('read');
    expect(keyKind('sk_live_x')).toBe('unknown');
    expect(maskDsn('https://argus_ak_0123456789@h:8787')).toBe('https://argus_ak_0123…@h:8787');
    // A DSN that does not parse is masked too.
    expect(maskDsn('http:\\/\\/argus_up_bbdec82aa06c4a2a8d8b@h')).toBe('http:\\/\\/argus_up_bbde…@h');
  });

  it('401 / 403 / 429 / DNS / TLS: the last failure names its cause', async () => {
    for (const [code, problem, text] of [
      [401, 'delivery_http_401', 'revoked'],
      [403, 'delivery_http_403', 'not an ingest key'],
      [429, 'delivery_http_429', 'rate-limits'],
    ] as const) {
      const { client, transport } = make();
      transport.fallback = status(code);
      client.captureException(new Error('x'));
      await client.flush();
      const d = await getDiagnostics(client);
      expect(d.transport.last_failure_detail).toBe(`http_${code}`);
      const p = d.problems.find((x) => x.code === problem);
      expect(p, `${code}: ${JSON.stringify(d.problems)}`).toBeDefined();
      expect(p!.message).toContain(text);
      expect(p!.message).toMatch(/2 event\(s\) waiting/); // session.start + the error
    }
    const dns = Object.assign(new TypeError('fetch failed'), { cause: { code: 'ENOTFOUND' } });
    expect(networkErrorCode(dns)).toBe('dns:ENOTFOUND');
    expect(networkErrorCode(Object.assign(new TypeError('fetch failed'), { cause: { code: 'CERT_HAS_EXPIRED' } }))).toBe('tls:CERT_HAS_EXPIRED');
    expect(networkErrorCode(Object.assign(new TypeError('fetch failed'), { cause: { code: 'ECONNREFUSED' } }))).toBe('refused:ECONNREFUSED');
    expect(networkErrorCode(new TypeError('Failed to fetch'))).toBe('fetch_failed');
    // Through the real fetch transport: a host that does not resolve.
    const transport = createFetchTransport({ endpoint: 'https://nowhere.invalid/v1/events', ingestKey: 'k', fetch: () => Promise.reject(dns) });
    const { client } = make({ transport });
    client.captureException(new Error('x'));
    await client.flush();
    const d = await getDiagnostics(client);
    expect(d.transport).toMatchObject({ last_failure: 'network', last_failure_detail: 'dns:ENOTFOUND' });
    expect(d.problems.find((p) => p.code === 'delivery_dns_enotfound')!.fix).toContain('host in the DSN');
  });

  it('init twice and two copies of the package: counted in the slot and reported', async () => {
    const opts = { dsn: DSN, spool: new MemorySpool(), transport: new FakeTransport(), healthIntervalMs: 0 };
    init(opts);
    const second = init({ ...opts, release: 'other' });
    expect(second.health.capabilities.init_count).toBe(2);
    // Another bundle's copy calls init through the same global slot.
    const slot = (globalThis as Record<symbol, { copies?: unknown[] }>)[Symbol.for('argus.client')]!;
    slot.copies!.push({});
    const d = diagnose(await diagnosticInput());
    expect(d.runtime).toMatchObject({ inits: 2, copies: 2 });
    expect(codes(d)).toEqual(expect.arrayContaining(['initialised_twice', 'sdk_copies']));
  });

  it('drops, a memory queue, sampling and a missing release are explained', async () => {
    const { client } = make({ release: undefined, sampleRate: 0, platform: 'web' });
    client.setCapability('durable_spool', false);
    client.health.drop('overflow_low', 3);
    client.health.drop('rejected:quota_exceeded', 2);
    client.health.drop('rejected:sampled');
    client.health.drop('before_send');
    client.track('x');
    const d = await getDiagnostics(client);
    expect(codes(d)).toEqual(
      expect.arrayContaining(['queue_dropped', 'server_quota', 'server_sampled', 'before_send', 'queue_not_durable', 'session_sampled_out', 'no_release', 'no_artifact_set_id']),
    );
    expect(d.queue.dropped).toMatchObject({ overflow_low: 3, 'rejected:quota_exceeded': 2 });
  });

  it('React Native / Expo: native module absent, persistent queue disabled (capabilities set by the RN package)', async () => {
    const { client } = make({ platform: 'android', artifactSetId: 'a' });
    client.setCapability('native_module', false);
    client.setCapability('native_crash_capture', false);
    client.setCapability('durable_spool', false);
    const d = await getDiagnostics(client);
    expect(codes(d)).toEqual(expect.arrayContaining(['native_module_absent', 'queue_not_durable']));
    expect(d.problems.find((p) => p.code === 'native_module_absent')!.severity).toBe('error');
    expect(d.problems.find((p) => p.code === 'queue_not_durable')!.fix).toContain('expo-sqlite');
  });

  it('a fetch failure on a phone names the network, TLS or cleartext, not CORS / CSP / ad blockers', async () => {
    for (const platform of ['android', 'ios', 'web'] as const) {
      const { client, transport } = make({ platform, artifactSetId: 'a' });
      transport.fallback = () => ({ type: 'network_error', message: 'fetch_failed' });
      client.captureException(new Error('x'));
      await client.flush();
      const p = (await getDiagnostics(client)).problems.find((x) => x.code === 'delivery_fetch_failed')!;
      if (platform === 'web') expect(p.message).toContain('CORS');
      else {
        expect(`${p.message} ${p.fix}`).not.toMatch(/CORS|Content-Security-Policy|CSP|ad blocker|browser does not/);
        expect(p.message).toContain('cleartext');
      }
      client.close();
    }
  });

  it('CSP block outranks the generic fetch failure', async () => {
    const { client, transport } = make({ platform: 'web', artifactSetId: 'a' });
    transport.fallback = () => ({ type: 'network_error', message: 'fetch_failed' });
    client.setCapability('csp_blocked', 'connect-src');
    client.captureException(new Error('x'));
    await client.flush();
    const d = await getDiagnostics(client);
    expect(codes(d)).toEqual(['csp_blocked']);
    expect(d.problems[0]!.fix).toContain('connect-src');
  });

  it('debug mode logs the disabled reason and each new failure once, without keys or URLs', async () => {
    const lines: string[] = [];
    new ArgusClient({ debug: (m) => lines.push(m) });
    const { client, transport } = make({ debug: (m) => lines.push(m) });
    transport.fallback = status(401);
    client.captureException(new Error('x'));
    await client.flush();
    await client.flush({ ignoreBackoff: true });
    expect(lines).toEqual(['[argus] SDK disabled: no_dsn', '[argus] delivery failed: http_401 (auth); getDiagnostics() names the cause']);
    expect(lines.join()).not.toContain('argus_pk_');
  });

  it('the first error of a while takes a health report along (so an error session is not silent)', async () => {
    const { client, transport } = make({ healthIntervalMs: undefined });
    client.captureException(new Error('a'));
    client.captureException(new Error('b'));
    await vi.advanceTimersByTimeAsync(0);
    await client.flush();
    const health = transport.events.filter((e) => e.kind === 'health');
    expect(health).toHaveLength(1);
    expect(health[0]!.attributes).toMatchObject({ sdk: `argus-core@${CORE_SDK_VERSION}`, queue_depth: expect.any(Number) });
    await vi.advanceTimersByTimeAsync(61_000);
    client.captureException(new Error('c'));
    await vi.advanceTimersByTimeAsync(0);
    await client.flush();
    expect(transport.events.filter((e) => e.kind === 'health')).toHaveLength(2);
    client.close();
    // healthIntervalMs: 0 turns it off.
    const quiet = make({ healthIntervalMs: 0 });
    quiet.client.captureException(new Error('d'));
    await quiet.client.flush();
    expect(quiet.transport.events.filter((e) => e.kind === 'health')).toHaveLength(0);
  });

  it('diagnosticInput is self-contained: its source runs without this module (what argus-build doctor injects)', async () => {
    const { client } = make();
    setClient(client);
    // eslint-disable-next-line @typescript-eslint/no-implied-eval
    const run = new Function(`return (${diagnosticInput.toString()})();`) as () => Promise<unknown>;
    const injected = await run();
    expect(injected).toEqual(await diagnosticInput());
  });

  it('captureException keeps working with the module untouched (facade)', () => {
    expect(captureException(new Error('no client'))).toBeUndefined();
  });
});
