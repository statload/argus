import { afterEach, describe, expect, it } from 'vitest';
import { captureException, formatTraceparent, scrubAttributes } from '@getargus/core';
import { wrapProcessor } from '../src/bullmq';
import { DEPENDENCY_STATS_EVENT, DURATION_BUCKETS_MS, bucketOf, flushDependencyStats, resetDependencyStats } from '../src/dependency';
import { instrumentHttp } from '../src/http-client';
import { getContext, runWithContext, withSpan } from '../src/index';
import { classifyPgError, instrumentPg, traceQuery } from '../src/pg';
import { classifyRedisError, commandShape, instrumentRedis, reduceKey } from '../src/redis';
import { fingerprintOf } from '../src/sql-normalize';
import { makeClient } from './util';

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
let current: ReturnType<typeof makeClient> | undefined;
afterEach(() => {
  current?.client.close();
  resetDependencyStats();
});
// As `init()` of the Node SDK configures it: an error takes only its own trace out of the ring.
const fresh = (opts: Parameters<typeof makeClient>[0] = {}) => (current = makeClient({ ringScope: 'trace', ...opts }));

type Ev = Record<string, any>;
const deps = (events: Ev[]) => events.filter((e) => e.attributes?.['db.system'] || e.kind === 'network');

/** A `pg.Client` as far as the integration can tell: `query(text, values?, cb?)`. */
class FakePgClient {
  calls: unknown[][] = [];
  constructor(private readonly behave: (text: string) => { delay?: number; error?: unknown; rowCount?: number } = () => ({ rowCount: 1 })) {}
  query(...args: any[]): any {
    this.calls.push(args);
    const text = typeof args[0] === 'string' ? args[0] : args[0].text;
    const b = this.behave(text);
    const cb = typeof args[args.length - 1] === 'function' ? args[args.length - 1] : undefined;
    const settle = new Promise<{ rowCount: number; rows: unknown[] }>((resolve, reject) =>
      setTimeout(() => (b.error ? reject(b.error) : resolve({ rowCount: b.rowCount ?? 0, rows: [{ secret: 'row-value' }] })), b.delay ?? 0),
    );
    if (!cb) return settle;
    settle.then(
      (r) => cb(null, r),
      (e) => cb(e),
    );
    return undefined;
  }
}

const pgError = (code: string, message: string, extra: Record<string, unknown> = {}) => Object.assign(new Error(message), { code, ...extra });

describe('sampling: what a dependency call sends, and when', () => {
  it('a successful call inside a request is sent only with an error of the same trace', async () => {
    const { events, client } = fresh();
    const db = instrumentPg(new FakePgClient());
    let quietSpan = '';
    await withSpan('GET /quiet', { kind: 'server' }, async (span) => {
      quietSpan = span.span_id;
      await db.query('SELECT * FROM offers WHERE id = $1', ['param-zq42']);
    });
    let failingSpan = '';
    let failingTrace = '';
    await withSpan('GET /failing', { kind: 'server' }, async (span) => {
      failingSpan = span.span_id;
      failingTrace = span.trace_id;
      await db.query('SELECT * FROM users WHERE email = $1', ['a@example.com']);
      captureException(new Error('boom'));
    });
    const ev = await events();
    const sent = deps(ev);
    // The quiet request's query stays in the ring; the failing one's travels with the error.
    expect(sent).toHaveLength(1);
    expect(sent[0]).toMatchObject({
      kind: 'span',
      name: 'postgresql SELECT users',
      trace_id: failingTrace,
      parent_span_id: failingSpan,
      outcome: 'ok',
      span: { kind: 'client', status: 'ok' },
      attributes: { 'db.system': 'postgresql', 'db.operation': 'SELECT', 'db.tables': ['users'], 'db.statement_shape': 'SELECT * FROM users WHERE email = ?', 'db.rows': 1 },
    });
    expect(sent[0]!.span_id).toMatch(/^[0-9a-f]{16}$/);
    expect(sent[0]!.span_id).not.toBe(failingSpan);
    expect(JSON.stringify(ev)).not.toMatch(/a@example\.com|row-value|param-zq42/);
    expect(quietSpan).not.toBe('');
    // Waiting in the ring is not a drop.
    expect((await client.getHealth()).dropped).toEqual({});
  });

  it('a failed call is always sent — even when everything else is sampled out', async () => {
    const { events } = fresh({ sampleRate: 0 });
    const db = instrumentPg(
      new FakePgClient(() => ({ error: pgError('23505', 'duplicate key value violates unique constraint "users_email_key"', { constraint: 'users_email_key', detail: 'Key (email)=(a@example.com) already exists.' }) })),
    );
    let parent = '';
    await withSpan('POST /users', { kind: 'server' }, async (span) => {
      parent = span.span_id;
      await expect(db.query("INSERT INTO users (email) VALUES ('a@example.com')")).rejects.toThrow(/duplicate key/);
    });
    const sent = deps(await events());
    expect(sent).toHaveLength(1);
    expect(sent[0]).toMatchObject({
      name: 'postgresql INSERT users',
      parent_span_id: parent,
      outcome: 'error',
      error_code: '23505',
      level: 'warning',
      span: { kind: 'client', status: 'error' },
      attributes: { 'db.constraint': 'users_email_key', 'db.statement_shape': 'INSERT INTO users (email) VALUES (?)' },
    });
    // Neither the message nor the detail (which quotes the row) is anywhere in the event.
    expect(JSON.stringify(sent[0])).not.toMatch(/example\.com|duplicate key|already exists/);
  });

  it('a slow call is always sent and says which threshold it passed', async () => {
    const { events } = fresh();
    const db = instrumentPg(new FakePgClient(() => ({ delay: 40, rowCount: 3 })), { slowMs: 25 });
    await withSpan('GET /slow', { kind: 'server' }, () => db.query('SELECT pg_sleep($1)', [1]));
    const sent = deps(await events());
    expect(sent).toHaveLength(1);
    expect(sent[0]!.attributes.slow_threshold_ms).toBe(25);
    expect(sent[0]!.duration_ms).toBeGreaterThanOrEqual(25);
    expect(sent[0]!.outcome).toBe('ok');
  });

  it('sampleRate keeps the successful calls of that share of traces, decided per trace', async () => {
    const { events } = fresh();
    const all = instrumentPg(new FakePgClient(), { sampleRate: 1 });
    await withSpan('GET /a', { kind: 'server' }, () => all.query('SELECT 1 FROM a'));
    expect(deps(await events())).toHaveLength(1);

    const half = instrumentPg(new FakePgClient(), { sampleRate: 0.5 });
    const traces: string[] = [];
    for (let i = 0; i < 60; i++) {
      await withSpan('GET /b', { kind: 'server', root: true }, async (span) => {
        traces.push(span.trace_id);
        await half.query('SELECT 1 FROM b');
        await half.query('SELECT 2 FROM b');
      });
    }
    const kept = deps(await events()).filter((e) => e.attributes['db.tables']?.[0] === 'b');
    const keptTraces = new Set(kept.map((e) => e.trace_id));
    // Whole traces, never half of one; roughly half of them.
    for (const t of keptTraces) expect(kept.filter((e) => e.trace_id === t)).toHaveLength(2);
    expect(keptTraces.size).toBeGreaterThan(10);
    expect(keptTraces.size).toBeLessThan(50);
  });

  it('a dependency that is down does not flood: failures of one fingerprint are sent up to a budget per minute, all are counted', async () => {
    const { events } = fresh();
    const db = instrumentPg(new FakePgClient(() => ({ error: pgError('08006', 'connection failure') })), { maxSentPerMinute: 5 });
    // 40 failing calls outside any request, 3 inside one that then reports its error.
    for (let i = 0; i < 40; i++) await db.query('SELECT * FROM offers WHERE id = $1', [i]).catch(() => undefined);
    let trace = '';
    await withSpan('GET /offers', { kind: 'server', root: true }, async (span) => {
      trace = span.trace_id;
      for (let i = 0; i < 3; i++) await db.query('SELECT * FROM offers WHERE id = $1', [i]).catch(() => undefined);
      captureException(new Error('offers unavailable'));
    });
    // Another statement has its own budget.
    await db.query('DELETE FROM offers').catch(() => undefined);
    flushDependencyStats();
    const ev = await events();
    const sent = deps(ev);
    expect(sent.filter((e) => e.trace_id !== trace && e.attributes['db.operation'] === 'SELECT')).toHaveLength(5);
    // Over budget, yet the calls that failed THIS request came with its error: the causal chain is whole.
    expect(sent.filter((e) => e.trace_id === trace)).toHaveLength(3);
    expect(sent.filter((e) => e.attributes['db.operation'] === 'DELETE')).toHaveLength(1);
    const entries = (ev.find((e) => e.name === DEPENDENCY_STATS_EVENT)!.attributes as Record<string, any>).entries as { n: number; e: number }[];
    expect(entries.map((e) => [e.n, e.e]).sort((a, b) => b[0]! - a[0]!)).toEqual([[43, 43], [1, 1]]);
    // A new minute, a new budget.
    await db.query('SELECT * FROM offers WHERE id = $1', [1]).catch(() => undefined);
    expect(deps(await events()).filter((e) => e.trace_id !== trace && e.attributes['db.operation'] === 'SELECT')).toHaveLength(6);
  });

  it('outside any request a successful call produces no event at all; a failed one still does', async () => {
    const { events, client } = fresh();
    let fail = false;
    const db = instrumentPg(new FakePgClient(() => (fail ? { error: pgError('57014', 'canceling statement due to statement timeout') } : {})));
    await db.query('SELECT 1 FROM housekeeping');
    expect((await client.getHealth()).ring_depth).toBe(0);
    fail = true;
    await expect(db.query('SELECT 1 FROM housekeeping')).rejects.toThrow();
    const sent = deps(await events());
    expect(sent).toHaveLength(1);
    expect(sent[0]).toMatchObject({ outcome: 'timeout', error_code: '57014' });
    expect(sent[0]!.parent_span_id).toBeUndefined();
  });

  it('the wrapper changes nothing for the caller: results, callbacks, rejections, synchronous throws', async () => {
    fresh();
    const raw = new FakePgClient((text) => (text.includes('fail') ? { error: pgError('40001', 'could not serialize access') } : { rowCount: 2 }));
    const db = instrumentPg(raw);
    expect(instrumentPg(db)).toBe(db); // idempotent
    await expect(db.query('SELECT ok')).resolves.toMatchObject({ rowCount: 2 });
    await expect(db.query({ text: 'SELECT ok', values: [1] })).resolves.toMatchObject({ rowCount: 2 });
    const viaCallback = await new Promise<[unknown, any]>((resolve) => db.query('SELECT ok', [1], (err: unknown, res: unknown) => resolve([err, res])));
    expect(viaCallback[0]).toBeNull();
    expect(viaCallback[1].rowCount).toBe(2);
    const failed = await new Promise<unknown>((resolve) => db.query('SELECT fail', (err: unknown) => resolve(err)));
    expect((failed as { code: string }).code).toBe('40001');
    // The caller's arguments reach the driver untouched (values are never read or copied).
    const values = [1, 'secret'];
    await db.query('SELECT ok WHERE a = $1', values);
    expect(raw.calls.at(-1)![1]).toBe(values);
    // A rejection nobody handles stays unhandled: observing must not swallow it.
    const unhandled: unknown[] = [];
    const onUnhandled = (e: unknown) => unhandled.push(e);
    process.on('unhandledRejection', onUnhandled);
    void db.query('SELECT fail');
    await sleep(20);
    process.off('unhandledRejection', onUnhandled);
    expect(unhandled).toHaveLength(1);
    const throwing = instrumentPg({
      query(_text: string): never {
        throw new TypeError('bad arguments');
      },
    });
    expect(() => throwing.query('SELECT 1')).toThrow('bad arguments');
  });
});

describe('span nesting and context', () => {
  it('a call is the child of the span it was made in, in nested spans and in parallel requests', async () => {
    const { events } = fresh();
    const db = instrumentPg(new FakePgClient(() => ({ delay: 5, error: pgError('40001', 'could not serialize') })));
    const request = (user: string) =>
      withSpan(`GET /${user}`, { kind: 'server', root: true }, (outer) =>
        runWithContext({ subject_id: user, request_id: `req-${user}` }, () =>
          withSpan(`trpc.${user}`, {}, async (inner) => {
            await sleep(user === 'a' ? 8 : 1);
            await db.query(`SELECT * FROM t_${user} WHERE id = $1`, [1]).catch(() => undefined);
            return { outer: outer.span_id, inner: inner.span_id, trace: inner.trace_id };
          }),
        ),
      );
    const [a, b] = await Promise.all([request('a'), request('b')]);
    const sent = deps(await events());
    expect(sent).toHaveLength(2);
    for (const [user, ids] of [['a', a], ['b', b]] as const) {
      const span = sent.find((e) => e.attributes['db.tables'][0] === `t_${user}`)!;
      expect(span).toMatchObject({ trace_id: ids.trace, parent_span_id: ids.inner, subject_id: user, request_id: `req-${user}` });
    }
    // The call is a leaf: it never becomes the ambient span of what runs after it.
    expect(getContext()).toBeUndefined();
  });

  it('a driver callback that fires in another request’s context still reports for its caller', async () => {
    const { events } = fresh();
    // Callbacks are queued and fired later from whatever context drains the queue — as a
    // connection's socket handler does.
    const queue: (() => void)[] = [];
    const db = instrumentPg({
      query(_text: string, cb: (err: unknown, res?: unknown) => void) {
        queue.push(() => cb(pgError('57014', 'canceling statement due to statement timeout')));
      },
    });
    let mine = { trace: '', span: '' };
    await withSpan('GET /mine', { kind: 'server', root: true }, async (span) => {
      mine = { trace: span.trace_id, span: span.span_id };
      runWithContext({ request_id: 'req-mine' }, () => db.query('SELECT * FROM mine', () => undefined));
    });
    await withSpan('GET /other', { kind: 'server', root: true }, async () => {
      runWithContext({ request_id: 'req-other', subject_id: 'someone-else' }, () => queue.forEach((fire) => fire()));
    });
    const sent = deps(await events());
    expect(sent).toHaveLength(1);
    expect(sent[0]).toMatchObject({ trace_id: mine.trace, parent_span_id: mine.span, request_id: 'req-mine' });
    expect(sent[0]!.subject_id).toBeUndefined();
  });

  it('a continued remote trace is the parent chain: traceparent → request span → query', async () => {
    const { events } = fresh();
    const db = instrumentPg(new FakePgClient(() => ({ error: pgError('55P03', 'canceling statement due to lock timeout') })));
    const remote = { trace_id: '4bf92f3577b34da6a3ce929d0e0e4736', span_id: '00f067aa0ba902b7' };
    let handling = '';
    await withSpan('POST /api', { kind: 'server', traceparent: formatTraceparent(remote) }, async (span) => {
      handling = span.span_id;
      await db.query('UPDATE offers SET status = $1 WHERE id = $2', ['x', 1]).catch(() => undefined);
    });
    const ev = await events();
    const query = deps(ev)[0]!;
    const server = ev.find((e) => e.span_id === handling && e.kind === 'span')!;
    expect(server.parent_span_id).toBe(remote.span_id);
    expect(query).toMatchObject({ trace_id: remote.trace_id, parent_span_id: handling, outcome: 'timeout', error_code: '55P03' });
  });

  it('transactions and traceQuery', async () => {
    const { events } = fresh();
    const db = instrumentPg(new FakePgClient(), { sampleRate: 1 });
    await withSpan('POST /tx', { kind: 'server' }, async () => {
      await db.query('BEGIN');
      await db.query('UPDATE offers SET a = 1');
      await db.query('ROLLBACK TO SAVEPOINT s');
      await db.query('SELECT 1 FROM offers');
      await db.query('COMMIT');
      await db.query('SELECT 2 FROM offers');
      await traceQuery('select * from "other_driver" where id = 7', async () => [{ id: 7 }], { sampleRate: 1 });
    });
    const sent = deps(await events());
    expect(sent.map((e) => [e.attributes['db.operation'], e.attributes['db.in_transaction'] ?? false])).toEqual([
      ['BEGIN', false],
      ['UPDATE', true],
      ['ROLLBACK', true],
      ['SELECT', true],
      ['COMMIT', true],
      ['SELECT', false],
      ['SELECT', false],
    ]);
    expect(sent.at(-1)!.attributes['db.statement_shape']).toBe('SELECT * FROM "other_driver" WHERE id = ?');
  });
});

describe('error classes carry codes, never text', () => {
  it('postgres', () => {
    expect(classifyPgError(pgError('23505', 'duplicate key', { constraint: 'offers_pkey' }))).toEqual({ errorCode: '23505', errorType: undefined, outcome: 'error', constraint: 'offers_pkey' });
    expect(classifyPgError(pgError('57014', 'canceling statement due to statement timeout'))).toMatchObject({ errorCode: '57014', outcome: 'timeout' });
    expect(classifyPgError(pgError('57014', 'canceling statement due to user request'))).toMatchObject({ errorCode: '57014', outcome: 'error' });
    expect(classifyPgError(pgError('55P03', 'could not obtain lock on row in relation "offers"'))).toMatchObject({ errorCode: '55P03', outcome: 'error' });
    expect(classifyPgError(pgError('ECONNREFUSED', 'connect ECONNREFUSED 127.0.0.1:5432'))).toMatchObject({ errorCode: 'ECONNREFUSED', errorType: 'connection' });
    expect(classifyPgError(pgError('EPIPE', 'write EPIPE'))).toMatchObject({ errorCode: 'EPIPE', errorType: 'connection' });
    expect(classifyPgError(new Error('Query read timeout'))).toMatchObject({ errorType: 'timeout', outcome: 'timeout' });
    expect(classifyPgError(new Error('timeout exceeded when trying to connect'))).toMatchObject({ errorType: 'pool_timeout', outcome: 'timeout' });
    expect(classifyPgError(new Error('Connection terminated unexpectedly'))).toMatchObject({ errorType: 'connection' });
    // A constraint name that is not a plain identifier is not sent; nothing else of the error is read.
    expect(classifyPgError(pgError('23505', 'x', { constraint: 'weird name (alice)' })).constraint).toBeUndefined();
    expect(classifyPgError(undefined)).toMatchObject({ errorType: 'error' });
  });

  it('redis', () => {
    const reply = (message: string) => Object.assign(new Error(message), { name: 'ReplyError' });
    expect(classifyRedisError(new Error('Command timed out'))).toEqual({ errorCode: undefined, errorType: 'timeout', outcome: 'timeout' });
    expect(classifyRedisError(pgError('ECONNRESET', 'read ECONNRESET'))).toMatchObject({ errorCode: 'ECONNRESET', errorType: 'connection' });
    expect(classifyRedisError(pgError('ETIMEDOUT', 'connect ETIMEDOUT'))).toMatchObject({ errorType: 'timeout', outcome: 'timeout' });
    expect(classifyRedisError(Object.assign(new Error('Reached the max retries per request limit (which is 1).'), { name: 'MaxRetriesPerRequestError' }))).toMatchObject({ errorType: 'connection' });
    expect(classifyRedisError(new Error('Connection is closed.'))).toMatchObject({ errorType: 'connection' });
    expect(classifyRedisError(reply('MOVED 3999 127.0.0.1:6381'))).toMatchObject({ errorCode: 'MOVED', errorType: 'moved' });
    expect(classifyRedisError(reply('ASK 3999 127.0.0.1:6381'))).toMatchObject({ errorCode: 'ASK', errorType: 'moved' });
    expect(classifyRedisError(reply('WRONGTYPE Operation against a key holding the wrong kind of value'))).toMatchObject({ errorCode: 'WRONGTYPE', errorType: 'wrongtype' });
    expect(classifyRedisError(reply('ERR value is not an integer or out of range'))).toMatchObject({ errorCode: 'ERR', errorType: 'reply_error' });
    expect(classifyRedisError(reply("READONLY You can't write against a read only replica."))).toMatchObject({ errorType: 'readonly' });
    expect(classifyRedisError(reply('something lowercase about alice'))).toEqual({ errorCode: undefined, errorType: 'error', outcome: 'error' });
  });
});

describe('redis: key patterns and commands', () => {
  it.each([
    ['user:42', 'user:*'],
    ['user:alice', 'user:*'],
    ['bull:mail:wait', 'bull:mail:*'],
    ['bull:mail:1234', 'bull:mail:*'],
    ['session:9f3a2b1c8d7e6f50:data', 'session:*'],
    ['cache:offers:list:page:3', 'cache:offers:list:*'],
    ['a:b:c:d:e:f', 'a:b:c:*'],
    ['{tenant}:queue:jobs', '{tenant}:queue:*'],
    ['config', 'config'],
    ['alice@example.com', '*'],
    ['550e8400-e29b-41d4-a716-446655440000', '*'],
    ['12345', '*'],
    ['', '*'],
    ['user:a@example.com:inbox', 'user:*'],
    ['with space:x', '*'],
    [`${'x'.repeat(40)}:y`, '*'],
  ])('%s → %s', (key, expected) => {
    expect(reduceKey(key)).toBe(expected);
  });

  it('a pattern survives the scrubber unchanged', () => {
    for (const key of ['user:42', 'bull:mail:wait', 'offers:+90 532 123 45 67', 'card:4111111111111111:x']) {
      const p = reduceKey(key);
      expect((scrubAttributes({ 'db.key_pattern': p }) as Record<string, unknown>)['db.key_pattern']).toBe(p);
      expect(p).not.toMatch(/\d/);
    }
  });

  /** An ioredis connection as far as the integration can tell: `sendCommand(command)`. */
  function fakeRedis(behave: (name: string) => { error?: unknown; delay?: number } = () => ({})) {
    const sent: any[] = [];
    const conn = {
      sent,
      sendCommand(command: any) {
        sent.push(command);
        const b = behave(command.name);
        setTimeout(() => (b.error ? command.reject(b.error) : command.resolve('OK')), b.delay ?? 0);
        return command.promise;
      },
      call(name: string, ...args: unknown[]) {
        const command: any = { name, args };
        command.promise = new Promise((resolve, reject) => {
          command.resolve = resolve;
          command.reject = reject;
        });
        return conn.sendCommand(command);
      },
    };
    return conn;
  }

  it('sends the command and the key pattern; never a value, another argument or the key', async () => {
    const { events } = fresh();
    const redis = instrumentRedis(fakeRedis(), { sampleRate: 1 });
    await withSpan('GET /r', { kind: 'server' }, async () => {
      await redis.call('set', 'session:9f3a2b1c:data', 'the-secret-value', 'EX', 60);
      await redis.call('auth', 'the-password');
      await redis.call('evalsha', 'da39a3ee5e6b4b0d3255bfef95601890afd80709', 2, 'bull:mail:wait', 'bull:mail:active', 'job-payload');
      await redis.call('publish', 'channel-for-alice', 'message');
      await redis.call('hgetall', Buffer.from('user:zq77'));
    });
    const ev = await events();
    const sent = deps(ev);
    expect(sent.map((e) => [e.name, e.attributes['db.statement_shape'], e.attributes['db.key_pattern']])).toEqual([
      ['redis SET', 'SET session:*', 'session:*'],
      ['redis AUTH', 'AUTH', undefined],
      ['redis EVALSHA', 'EVALSHA bull:mail:*', 'bull:mail:*'],
      ['redis PUBLISH', 'PUBLISH', undefined],
      ['redis HGETALL', 'HGETALL user:*', 'user:*'],
    ]);
    expect(sent[0]!.attributes['db.statement_fingerprint']).toMatch(/^dp1[a-p]{32}$/);
    expect(JSON.stringify(ev)).not.toMatch(/the-secret-value|the-password|9f3a2b1c|job-payload|alice|da39a3ee|zq77/);
  });

  it('the shape and fingerprint of a command on a key pattern are made once and reused; the cache is bounded', async () => {
    const get = commandShape('get', 'user:*');
    expect(get).toEqual({ operation: 'GET', shape: 'GET user:*', fingerprint: fingerprintOf(['redis', 'GET user:*']), spanName: 'redis GET' });
    expect(commandShape('get', 'user:*')).toBe(get);
    expect(commandShape('auth', undefined)).toEqual({ operation: 'AUTH', shape: 'AUTH', fingerprint: fingerprintOf(['redis', 'AUTH']), spanName: 'redis AUTH' });
    expect(commandShape('get', undefined).shape).toBe('GET');
    // Many patterns (keyPattern: 'hash' or a function): the oldest are forgotten, and made again the same.
    for (let i = 0; i < 600; i++) commandShape('get', `p${i}:*`);
    const again = commandShape('get', 'user:*');
    expect(again).not.toBe(get);
    expect(again).toEqual(get);
    // Every call still sends the shape of its own key pattern.
    const { events } = fresh();
    const redis = instrumentRedis(fakeRedis(), { sampleRate: 1 });
    await withSpan('GET /r', { kind: 'server' }, async () => {
      for (const key of ['user:1', 'user:2', 'order:3', 'user:4']) await redis.call('get', key);
    });
    const sent = deps(await events());
    expect(sent.map((e) => [e.name, e.attributes['db.statement_shape'], e.attributes['db.statement_fingerprint']])).toEqual([
      ['redis GET', 'GET user:*', get.fingerprint],
      ['redis GET', 'GET user:*', get.fingerprint],
      ['redis GET', 'GET order:*', fingerprintOf(['redis', 'GET order:*'])],
      ['redis GET', 'GET user:*', get.fingerprint],
    ]);
  });

  it('a timeout is always sent, once, even when the reply arrives afterwards; blocking commands are never slow', async () => {
    const { events } = fresh();
    const conn = fakeRedis((name) => (name === 'get' ? { error: new Error('Command timed out') } : { delay: 60 }));
    const redis = instrumentRedis(conn, { slowMs: 25 });
    expect(instrumentRedis(redis)).toBe(redis);
    let parent = '';
    await withSpan('GET /r', { kind: 'server' }, async (span) => {
      parent = span.span_id;
      await expect(redis.call('get', 'user:1')).rejects.toThrow('Command timed out');
      conn.sent[0].resolve('late reply'); // the reply to the timed-out command
      await redis.call('bzpopmin', 'bull:mail:marker', 5); // waits by design
      await redis.call('hget', 'user:1', 'name'); // 60 ms ≥ 25 ms
      // The offline queue sends the same command object a second time.
      const again = conn.sent.at(-1);
      void conn.sendCommand(again);
    });
    const sent = deps(await events());
    // (Whether the failed GET was also slow depends on the machine; the blocking command never is.)
    expect(sent.map((e) => [e.attributes['db.operation'], e.outcome, e.attributes['error.type']])).toEqual([
      ['GET', 'timeout', 'timeout'],
      ['HGET', 'ok', undefined],
    ]);
    expect(sent[1]!.attributes.slow_threshold_ms).toBe(25);
    expect(sent[0]).toMatchObject({ parent_span_id: parent, span: { status: 'error' } });
    expect(sent[0]!.error_code).toBeUndefined();
  });

  it('keyPattern: hash and custom reductions', async () => {
    const { events } = fresh();
    const hashed = instrumentRedis(fakeRedis(), { sampleRate: 1, keyPattern: 'hash' });
    const custom = instrumentRedis(fakeRedis(), { sampleRate: 1, keyPattern: (key) => key.split(':')[0]! + ':…' });
    await withSpan('GET /r', { kind: 'server' }, async () => {
      await hashed.call('get', 'user:alice:profile');
      await hashed.call('get', 'user:alice:profile');
      await hashed.call('get', 'user:bob:profile');
      await custom.call('get', 'user:alice:profile');
    });
    const patterns = deps(await events()).map((e) => e.attributes['db.key_pattern']);
    expect(patterns[0]).toMatch(/^#[a-p]{8}$/);
    expect(patterns[1]).toBe(patterns[0]);
    expect(patterns[2]).not.toBe(patterns[0]);
    expect(patterns[3]).toBe('user:…');
  });
});

describe('outgoing HTTP', () => {
  const realFetch = globalThis.fetch;
  afterEach(() => {
    globalThis.fetch = realFetch;
  });

  function stubFetch(answer: (url: string, init?: RequestInit) => Response | Promise<Response>) {
    const calls: { url: string; headers: Headers }[] = [];
    globalThis.fetch = (async (input: any, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
      calls.push({ url, headers: new Headers(init?.headers ?? (input instanceof Request ? input.headers : undefined)) });
      return answer(url, init);
    }) as typeof fetch;
    return calls;
  }

  it('method, host, normalised route, status; no query string, no headers, no body', async () => {
    const { events } = fresh({ tracePropagationTargets: ['https://api.internal.example'] });
    const calls = stubFetch((url) => new Response('{"secret":"body"}', { status: url.includes('/missing') ? 404 : url.includes('/broken') ? 503 : 200 }));
    const undo = instrumentHttp({ sampleRate: 1 });
    let parent = { trace: '', span: '' };
    await withSpan('GET /page', { kind: 'server' }, async (span) => {
      parent = { trace: span.trace_id, span: span.span_id };
      await fetch('https://api.internal.example/users/42/orders/550e8400-e29b-41d4-a716-446655440000?token=s3cr3t&email=a@example.com', {
        method: 'post',
        headers: { authorization: 'Bearer abcdefghijkl', 'x-retry-count': '2' },
        body: 'card=4111111111111111',
      });
      await fetch(new URL('https://payments.example.com:8443/v1/charges/missing?key=sk_live_x'));
      await fetch(new Request('https://payments.example.com:8443/v1/broken', { method: 'DELETE' }));
    });
    undo();
    const ev = await events();
    const sent = deps(ev);
    expect(sent.map((e) => [e.attributes.method, e.attributes.host, e.attributes.route, e.attributes.status_code, e.outcome, e.attributes['error.type'], e.attributes.trace_propagated])).toEqual([
      ['POST', 'api.internal.example', '/users/:id/orders/:id', 200, 'ok', undefined, undefined],
      ['GET', 'payments.example.com:8443', '/v1/charges/missing', 404, undefined, 'http_4xx', false],
      ['DELETE', 'payments.example.com:8443', '/v1/broken', 503, 'error', 'http_5xx', false],
    ]);
    expect(sent[0]).toMatchObject({ kind: 'network', name: 'http.client', trace_id: parent.trace, parent_span_id: parent.span, attributes: { retry_count: 2 } });
    expect(sent[2]).toMatchObject({ error_code: '503', level: 'warning' });
    expect(sent[0]!.attributes['http.fingerprint']).toMatch(/^dp1[a-p]{32}$/);
    // traceparent only to the first-party target, carrying this request's own span.
    expect(calls[0]!.headers.get('traceparent')).toBe(`00-${parent.trace}-${sent[0]!.span_id}-01`);
    expect(calls[0]!.headers.get('authorization')).toBe('Bearer abcdefghijkl');
    expect(calls[1]!.headers.get('traceparent')).toBeNull();
    expect(calls[2]!.headers.get('traceparent')).toBeNull();
    expect(JSON.stringify(ev)).not.toMatch(/s3cr3t|a@example\.com|abcdefghijkl|4111111111111111|sk_live|secret|550e8400-e29b/);
  });

  it('timeout, connection error and abort are told apart; the ingest endpoint is never recorded', async () => {
    const { events } = fresh({ endpoint: 'https://ingest.argus.example' });
    stubFetch((url) => {
      if (url.includes('/timeout')) throw Object.assign(new Error('The operation was aborted due to timeout'), { name: 'TimeoutError' });
      if (url.includes('/headers-timeout')) throw Object.assign(new TypeError('fetch failed'), { cause: Object.assign(new Error('Headers Timeout Error'), { code: 'UND_ERR_HEADERS_TIMEOUT' }) });
      if (url.includes('/refused')) throw Object.assign(new TypeError('fetch failed'), { cause: Object.assign(new Error('connect ECONNREFUSED 10.0.0.1:443'), { code: 'ECONNREFUSED' }) });
      if (url.includes('/aborted')) throw Object.assign(new Error('This operation was aborted'), { name: 'AbortError' });
      return new Response('ok');
    });
    const undo = instrumentHttp();
    expect(typeof instrumentHttp()).toBe('function'); // idempotent
    const errors: unknown[] = [];
    await withSpan('GET /page', { kind: 'server' }, async () => {
      for (const path of ['timeout', 'headers-timeout', 'refused', 'aborted']) {
        await fetch(`https://svc.example.com/${path}`).catch((e) => errors.push(e));
      }
      await fetch('https://ingest.argus.example/v1/events', { method: 'POST' });
      // The rejection is the caller's own error object, and it names its request.
      captureException(errors[2]);
    });
    undo();
    expect(globalThis.fetch).not.toBe(realFetch); // back to the stub, not to a stale wrapper
    const ev = await events();
    const sent = deps(ev);
    expect(sent.map((e) => [e.attributes.route, e.outcome, e.attributes['error.type'], e.error_code])).toEqual([
      ['/timeout', 'timeout', 'timeout', undefined],
      ['/headers-timeout', 'timeout', 'timeout', 'UND_ERR_HEADERS_TIMEOUT'],
      ['/refused', 'error', 'connection', 'ECONNREFUSED'],
      // The caller's own abort is not a failure: it waited in the ring and came with the error below.
      ['/aborted', 'cancelled', undefined, undefined],
    ]);
    expect(errors).toHaveLength(4);
    // An error that IS the rejection of a request is reported in that request's span (ADR 0011, addendum 1).
    const error = ev.find((e) => e.kind === 'error')!;
    expect(error).toMatchObject({ trace_id: sent[2]!.trace_id, span_id: sent[2]!.span_id });
    expect(JSON.stringify(sent)).not.toMatch(/10\.0\.0\.1/);
  });
});

describe('statistics: every call counts, whatever is sent', () => {
  it('buckets', () => {
    expect([0, 1, 1.01, 5, 99, 100, 60_000, 60_001].map(bucketOf)).toEqual([0, 0, 1, 2, 6, 6, 14, 15]);
    expect(DURATION_BUCKETS_MS).toHaveLength(15);
  });

  it('one stats event per flush with a histogram per fingerprint — numbers and fingerprints only', async () => {
    const { events } = fresh();
    let fail = false;
    const db = instrumentPg(new FakePgClient(() => (fail ? { error: pgError('40001', 'serialize') } : {})));
    // No request context, all successful: no span is sent, and yet every call is counted.
    for (let i = 0; i < 25; i++) await db.query('SELECT * FROM offers WHERE id = $1', [i]);
    fail = true;
    for (let i = 0; i < 3; i++) await db.query('SELECT * FROM offers WHERE id = $1', [i]).catch(() => undefined);
    await db.query("UPDATE users SET name = 'alice'").catch(() => undefined);
    flushDependencyStats();
    flushDependencyStats(); // nothing new: no second event
    const ev = await events();
    const stats = ev.filter((e) => e.name === DEPENDENCY_STATS_EVENT);
    expect(stats).toHaveLength(1);
    expect(stats[0]).toMatchObject({ kind: 'health', level: 'info' });
    const entries = (stats[0]!.attributes as Record<string, unknown>).entries as { f: string; s: string; n: number; e: number; b: number[] }[];
    expect(entries).toHaveLength(2);
    const select = entries.find((e) => e.n === 28)!;
    expect(select).toMatchObject({ s: 'postgresql', e: 3 });
    expect(select.f).toMatch(/^dp1[a-p]{32}$/);
    expect(select.b).toHaveLength(16);
    expect(select.b.reduce((a, c) => a + c, 0)).toBe(28);
    expect(entries.find((e) => e.n === 1)).toMatchObject({ e: 1 });
    expect(JSON.stringify(stats)).not.toMatch(/offers|alice|SELECT/);
    // The stats event is what it claims after scrubbing as well.
    expect(scrubAttributes(stats[0]!.attributes)).toEqual(stats[0]!.attributes);
  });
});

describe('queue attempts carry their retry policy and stalls', () => {
  it('backoff and stall count ride on the attempt span, the error and every call made inside the processor', async () => {
    const { events } = fresh();
    const db = instrumentPg(new FakePgClient(() => ({ error: pgError('40P01', 'deadlock detected') })));
    const job = { id: 'welcome-17', name: 'send', queueName: 'mail', attemptsMade: 1, timestamp: 1_794_477_600_000, stalledCounter: 1, opts: { attempts: 3, backoff: { type: 'exponential', delay: 1000 } } };
    const processor = wrapProcessor(async () => {
      await db.query('UPDATE mail_jobs SET state = $1 WHERE id = $2', ['sending', 17]);
    });
    await expect(processor(job)).rejects.toThrow('deadlock detected');
    const ev = await events();
    const attempt = ev.find((e) => e.kind === 'span' && e.span?.kind === 'consumer')!;
    const query = deps(ev)[0]!;
    const error = ev.find((e) => e.kind === 'error')!;
    for (const e of [attempt, query, error]) {
      expect(e.attributes).toMatchObject({ queue_namespace: 'bull:mail', attempt: 2, max_attempts: 3, backoff_delay_ms: 1000, backoff_type: 'exponential', stalled_count: 1 });
    }
    // The failed statement is a child of the attempt: the causal engine needs nothing else.
    expect(query).toMatchObject({ trace_id: attempt.trace_id, parent_span_id: attempt.span_id, error_code: '40P01', name: 'postgresql UPDATE mail_jobs' });
    expect(error).toMatchObject({ trace_id: attempt.trace_id, span_id: attempt.span_id });
    // A job without a policy or a stall says nothing about either.
    const plain = wrapProcessor(async () => 'ok');
    await plain({ id: '1', name: 'noop', queueName: 'mail', attemptsMade: 0, timestamp: 1, opts: { attempts: 1, backoff: 250 } });
    const second = (await events()).filter((e) => e.kind === 'span' && e.span?.kind === 'consumer')[1]!;
    expect(second.attributes).toMatchObject({ attempt: 1, backoff_delay_ms: 250 });
    expect(second.attributes).not.toHaveProperty('stalled_count');
    expect(second.attributes).not.toHaveProperty('backoff_type');
  });
});
