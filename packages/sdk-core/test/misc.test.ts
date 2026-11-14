import { describe, expect, it, vi } from 'vitest';
import {
  FallbackSpool,
  MemorySpool,
  PRIORITY,
  createFetchTransport,
  createIdGenerator,
  formatTraceparent,
  generateTraceContext,
  parseDsn,
  parseRetryAfter,
  parseTraceparent,
  propagationHeaders,
  truncateUtf8,
  utf8Length,
  type Spool,
  type SpoolRecord,
} from '../src/index';

describe('ids', () => {
  it('UUIDv7 is time-ordered, unique and monotonic within a millisecond', () => {
    const ids = createIdGenerator({ now: () => 1794477600000 });
    const list = Array.from({ length: 2000 }, () => ids.uuid());
    expect(new Set(list).size).toBe(2000);
    expect([...list].sort()).toEqual(list);
    for (const id of list.slice(0, 20)) expect(id).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    expect(parseInt(list[0]!.replace(/-/g, '').slice(0, 12), 16)).toBe(1794477600000);
    expect(ids.traceId()).toMatch(/^[0-9a-f]{32}$/);
    expect(ids.spanId()).toMatch(/^[0-9a-f]{16}$/);
  });
});

describe('trace context', () => {
  it('generate / format / parse round trip', () => {
    const ids = createIdGenerator();
    const ctx = generateTraceContext(ids);
    const header = formatTraceparent(ctx);
    expect(parseTraceparent(header)).toEqual(ctx);
    const child = generateTraceContext(ids, ctx);
    expect(child.trace_id).toBe(ctx.trace_id);
    expect(child.span_id).not.toBe(ctx.span_id);
  });
  it('rejects malformed headers', () => {
    for (const bad of [undefined, '', 'garbage', '00-0-0-01', `00-${'0'.repeat(32)}-00f067aa0ba902b7-01`, `00-4bf92f3577b34da6a3ce929d0e0e4736-${'0'.repeat(16)}-01`, 'ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01']) {
      expect(parseTraceparent(bad)).toBeUndefined();
    }
    expect(parseTraceparent('00-4BF92F3577B34DA6A3CE929D0E0E4736-00F067AA0BA902B7-00')).toEqual({ trace_id: '4bf92f3577b34da6a3ce929d0e0e4736', span_id: '00f067aa0ba902b7', sampled: false });
  });
  it('never emits baggage', () => {
    const h = propagationHeaders('https://api.example.com/x', { trace_id: 'a'.repeat(32), span_id: 'b'.repeat(16) }, ['api.example.com']);
    expect(Object.keys(h)).toEqual(['traceparent']);
  });
});

describe('transport helpers', () => {
  it('DSN', () => {
    expect(parseDsn('https://pk_abc@ingest.example.com')).toEqual({ base: 'https://ingest.example.com', key: 'pk_abc' });
    expect(parseDsn('http://k@localhost:8080/')).toEqual({ base: 'http://localhost:8080', key: 'k' });
    expect(() => parseDsn('https://ingest.example.com')).toThrow();
  });
  it('Retry-After seconds and HTTP date', () => {
    expect(parseRetryAfter('120', 0)).toBe(120_000);
    expect(parseRetryAfter('Thu, 12 Nov 2026 10:00:30 GMT', Date.parse('2026-11-12T10:00:00Z'))).toBe(30_000);
    expect(parseRetryAfter('soon', 0)).toBeUndefined();
    expect(parseRetryAfter(null, 0)).toBeUndefined();
  });
  it('fetch transport: auth header, gzip, response parsing, errors', async () => {
    const calls: any[] = [];
    let next: () => Promise<any> = async () => ({ status: 200, headers: { get: () => null }, text: async () => JSON.stringify({ schema_version: 1, batch_id: 'b', results: [{ event_id: 'e', status: 'accepted' }] }) });
    const t = createFetchTransport({
      endpoint: 'https://ingest.example.com/v1/events',
      ingestKey: 'pk',
      fetch: async (url, init) => {
        calls.push({ url, init });
        return next();
      },
      gzip: async () => new Uint8Array([1, 2, 3]),
      gzipMinBytes: 10,
    });
    const batch = { schema_version: 1 as const, batch_id: 'b', sdk: { name: 't', version: '0' }, events: [] };
    const ok = await t.send({ batch, body: JSON.stringify(batch), timeoutMs: 1000 });
    expect(ok).toMatchObject({ type: 'response', status: 200, response: { results: [{ status: 'accepted' }] } });
    expect(calls[0].url).toBe('https://ingest.example.com/v1/events');
    expect(calls[0].init.headers).toMatchObject({ Authorization: 'Bearer pk', 'Content-Type': 'application/json', 'Content-Encoding': 'gzip' });
    expect(calls[0].init.body).toBeInstanceOf(Uint8Array);
    expect(calls[0].init.credentials).toBe('omit');
    // keepalive bodies are not compressed (async compression may not finish during unload)
    await t.send({ batch, body: JSON.stringify(batch), timeoutMs: 1000, keepalive: true });
    expect(typeof calls[1].init.body).toBe('string');
    expect(calls[1].init.keepalive).toBe(true);
    next = async () => ({ status: 429, headers: { get: (n: string) => (n === 'retry-after' ? '7' : null) }, text: async () => '' });
    expect(await t.send({ batch, body: '{}', timeoutMs: 1000 })).toEqual({ type: 'response', status: 429, retryAfterMs: 7000 });
    next = async () => ({ status: 200, headers: { get: () => null }, text: async () => '<html>proxy</html>' });
    expect(await t.send({ batch, body: '{}', timeoutMs: 1000 })).toEqual({ type: 'response', status: 200 });
    next = async () => {
      throw new TypeError('Failed to fetch');
    };
    expect(await t.send({ batch, body: '{}', timeoutMs: 1000 })).toMatchObject({ type: 'network_error', timeout: false });
    vi.useFakeTimers();
    next = () => new Promise(() => {});
    const p = t.send({ batch, body: '{}', timeoutMs: 1000 });
    await vi.advanceTimersByTimeAsync(1000);
    expect(await p).toMatchObject({ type: 'network_error', timeout: true });
    vi.useRealTimers();
  });
});

describe('utf8 helpers', () => {
  it('length and truncation are byte-accurate and never split a code point', () => {
    for (const s of ['abc', 'çğış', '日本語', '😀😀', 'a😀b']) expect(utf8Length(s)).toBe(new TextEncoder().encode(s).length);
    const t = truncateUtf8('😀'.repeat(100), 50);
    expect(new TextEncoder().encode(t).length).toBeLessThanOrEqual(50);
    expect(t.endsWith('…')).toBe(true);
    expect(() => encodeURIComponent(t)).not.toThrow(); // no lone surrogate
    expect(truncateUtf8('short', 50)).toBe('short');
  });
});

describe('FallbackSpool', () => {
  const rec = (id: string): SpoolRecord => ({ id, kind: 'domain', priority: PRIORITY.NORMAL, bytes: 10, createdAt: 0, expiresAt: 1e15, event: { event_id: id, kind: 'domain', occurred_at: '' } });
  it('degrades to memory when the primary fails to open', async () => {
    const onDegrade = vi.fn();
    const s = new FallbackSpool(Promise.reject(new Error('private mode')), { onDegrade });
    await s.put([rec('a')]);
    expect(await s.size()).toEqual({ count: 1, bytes: 10 });
    expect(s.kind).toBe('memory_fallback');
    expect(s.isDegraded).toBe(true);
    expect(onDegrade).toHaveBeenCalledTimes(1);
  });
  it('degrades on a later failure (quota / eviction) without losing the failing write', async () => {
    const primary = new MemorySpool('durable') as Spool & { put: Spool['put'] };
    const s = new FallbackSpool(Promise.resolve(primary));
    await s.put([rec('a')]);
    expect(s.kind).toBe('durable');
    primary.put = () => Promise.reject(new Error('QuotaExceededError'));
    await s.put([rec('b')]);
    expect(s.kind).toBe('memory_fallback');
    expect((await s.peekBatch({ maxEvents: 10, maxBytes: 1e9 })).map((r) => r.id)).toEqual(['b']);
  });
});

describe('addMessageRewriter', () => {
  it('rewrites the message of the error and its causes, and the raw stack line that repeats it; removable; a throwing rewriter is ignored', async () => {
    const { addMessageRewriter, normalizeException } = await import('../src/index');
    const off = addMessageRewriter((err, message) => ((err as { secret?: boolean }).secret ? message.replace(/value-\d+/g, '?') : undefined));
    const offBroken = addMessageRewriter(() => {
      throw new Error('rewriter bug');
    });
    const cause = Object.assign(new Error('inner value-2'), { secret: true });
    const err = Object.assign(new Error('outer value-1', { cause }), { secret: true });
    const values = normalizeException(err);
    expect(values.map((v) => v.message)).toEqual(['outer ?', 'inner ?']);
    expect(JSON.stringify(values)).not.toMatch(/value-\d/);
    off();
    offBroken();
    expect(normalizeException(new Error('kept value-3'))[0]!.message).toBe('kept value-3');
  });

  it('a wrapper that copies a rewritten cause message (and its stack) carries the rewritten text, not the original', async () => {
    const { addMessageRewriter, normalizeException } = await import('../src/index');
    // Only the inner error is recognisable (like a DrizzleQueryError with its `query` field).
    const off = addMessageRewriter((err, message) => ((err as { secret?: boolean }).secret ? message.replace(/value-\d+/g, '?') : undefined));
    try {
      const cause = Object.assign(new Error('failed with value-7 and value-8'), { secret: true });
      // tRPC's getTRPCErrorFromUnknown: message = cause.message, stack = cause.stack.
      const copy = new Error(cause.message, { cause });
      copy.name = 'TRPCError';
      copy.stack = cause.stack;
      // A second wrapper that quotes it inside its own text, and a plain thrown object.
      const quoting = new Error(`request failed: ${cause.message} (retrying)`, { cause: copy });
      const values = normalizeException({ message: `outer: ${cause.message}`, cause: quoting, name: 'X' });
      expect(values.map((v) => v.message)).toEqual([
        'outer: failed with ? and ?',
        'request failed: failed with ? and ? (retrying)',
        'failed with ? and ?',
        'failed with ? and ?',
      ]);
      expect(JSON.stringify(values)).not.toMatch(/value-\d/);
    } finally {
      off();
    }
  });
});

describe('tRPC client errors', () => {
  const clientError = (message: string, data: unknown) => Object.assign(new Error(message), { name: 'TRPCClientError', data });

  it('message = procedure and code (an application code kept), stack line too; groups per procedure and code', async () => {
    const { ArgusClient, MemorySpool } = await import('../src/index');
    const { FakeTransport } = await import('./helpers');
    const transport = new FakeTransport();
    const client = new ArgusClient({ transport, spool: new MemorySpool(), platform: 'android', sessions: false, healthIntervalMs: 0 });
    const issues = JSON.stringify([{ code: 'invalid_type', path: ['phone'], message: 'got 05321234567 Ayşe' }], null, 2);
    client.captureException(clientError(issues, { code: 'BAD_REQUEST', httpStatus: 400, path: 'profile.update' }));
    client.captureException(clientError('ACCOUNT_FROZEN', { code: 'FORBIDDEN', path: 'offer.accept' }));
    client.captureException(clientError('boom for user ayse', { code: 'INTERNAL_SERVER_ERROR', path: '<script>' }), { fingerprint: ['mine'] });
    client.captureException(clientError('Network request failed', undefined)); // no answer: left alone
    await client.flush();
    const ev = transport.events.filter((e) => e.kind === 'error');
    expect(ev.map((e) => e.exception!.values[0]!.message)).toEqual(['profile.update BAD_REQUEST', 'offer.accept FORBIDDEN ACCOUNT_FROZEN', 'unknown procedure INTERNAL_SERVER_ERROR', 'Network request failed']);
    expect(ev.map((e) => e.fingerprint)).toEqual([['trpc', 'profile.update', 'BAD_REQUEST'], ['trpc', 'offer.accept', 'FORBIDDEN'], ['mine'], undefined]);
    expect(ev[1]!.error_code).toBe('FORBIDDEN');
    expect(ev[0]!.attributes).toMatchObject({ procedure_path: 'profile.update', trpc_code: 'BAD_REQUEST' });
    expect(JSON.stringify(ev)).not.toMatch(/05321234567|Ayşe|user ayse|script/);
    client.close();
  });
});
