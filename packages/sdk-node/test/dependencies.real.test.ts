/**
 * The dependency integrations against REAL dependencies: a PostgreSQL server (`ARGUS_TEST_PG`,
 * e.g. the dev cluster of `scripts/dev-pg.sh`) through the real `pg` driver, a `redis-server`
 * started here on a private port through the real `ioredis`, and a local HTTP server through
 * the real `fetch` (undici) and `http.request`. Each block skips, visibly, when its dependency
 * is not available on the machine.
 */
import { execFileSync, spawn, type ChildProcess } from 'node:child_process';
import http from 'node:http';
import net, { type AddressInfo } from 'node:net';
import { Redis } from 'ioredis';
import pg from 'pg';
import postgres from 'postgres';
import { eq } from 'drizzle-orm';
import { integer, pgTable, text } from 'drizzle-orm/pg-core';
import { drizzle } from 'drizzle-orm/postgres-js';
import { getTRPCErrorFromUnknown } from '@trpc/server';
import { installDriverMessageRewriter } from '../src/driver-errors';
import { instrumentPostgres } from '../src/postgres';
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import { captureException } from '@getargus/core';
import { flushDependencyStats, resetDependencyStats } from '../src/dependency';
import { instrumentHttp } from '../src/http-client';
import { runWithContext, withSpan } from '../src/index';
import { instrumentPg } from '../src/pg';
import { instrumentRedis } from '../src/redis';
import { makeClient } from './util';

type Ev = Record<string, any>;
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
let current: ReturnType<typeof makeClient> | undefined;
afterEach(() => {
  current?.client.close();
  resetDependencyStats();
});
const fresh = (opts: Parameters<typeof makeClient>[0] = {}) => (current = makeClient({ ringScope: 'trace', ...opts }));
// In the order the calls ended: failures are sent at once, the ring's content with the error.
const deps = (events: Ev[]) => events.filter((e) => e.attributes?.['db.system'] || e.kind === 'network').sort((a, b) => a.sequence - b.sequence);

async function freePort(): Promise<number> {
  const server = net.createServer();
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address() as AddressInfo;
  await new Promise((resolve) => server.close(resolve));
  return port;
}

/* --------------------------------------------------------------------------- PostgreSQL */

const PG_URL = process.env.ARGUS_TEST_PG;

describe.skipIf(!PG_URL)('PostgreSQL through the real pg driver', () => {
  const schema = `argus_dep_${process.pid}`;
  let pool: pg.Pool;

  beforeAll(async () => {
    // "Slow" is not what these tests are about, and a loaded CI machine must not make it so.
    instrumentPg(pg, { slowMs: 60_000 });
    pool = new pg.Pool({ connectionString: PG_URL, max: 4, options: `-c search_path=${schema}` });
    const admin = new pg.Client({ connectionString: PG_URL });
    await admin.connect();
    await admin.query(`CREATE SCHEMA ${schema}`);
    await admin.query(`CREATE TABLE ${schema}.offers (id int PRIMARY KEY, email text CONSTRAINT offers_email_key UNIQUE, status text)`);
    await admin.query(`INSERT INTO ${schema}.offers VALUES (1, 'first@example.com', 'open'), (2, 'second@example.com', 'open')`);
    await admin.end();
  });

  afterAll(async () => {
    await pool?.end();
    const admin = new pg.Client({ connectionString: PG_URL });
    await admin.connect();
    await admin.query(`DROP SCHEMA IF EXISTS ${schema} CASCADE`);
    await admin.end();
  });

  it('a unique violation: SQLSTATE and constraint, a child of the request span, no value anywhere', async () => {
    const { events } = fresh();
    let request = { trace: '', span: '' };
    await withSpan('POST /offers', { kind: 'server', root: true }, async (span) => {
      request = { trace: span.trace_id, span: span.span_id };
      const rows = await pool.query('SELECT id, email FROM offers WHERE status = $1 ORDER BY id', ['open']);
      expect(rows.rows).toHaveLength(2);
      const err = await pool.query("INSERT INTO offers (id, email, status) VALUES ($1, $2, 'open')", [3, 'first@example.com']).catch((e) => e);
      expect(err.code).toBe('23505');
      captureException(err);
    });
    const ev = await events();
    const sent = deps(ev);
    expect(sent.map((e) => [e.name, e.outcome, e.error_code ?? null])).toEqual([
      ['postgresql SELECT offers', 'ok', null],
      ['postgresql INSERT offers', 'error', '23505'],
    ]);
    const [select, insert] = sent as [Ev, Ev];
    expect(select).toMatchObject({ trace_id: request.trace, parent_span_id: request.span, attributes: { 'db.rows': 2, 'db.statement_shape': 'SELECT id, email FROM offers WHERE status = ? ORDER BY id' } });
    expect(typeof select.attributes['db.pool_wait_ms']).toBe('number');
    expect(insert).toMatchObject({
      trace_id: request.trace,
      parent_span_id: request.span,
      span: { kind: 'client', status: 'error' },
      attributes: { 'db.constraint': 'offers_email_key', 'db.operation': 'INSERT', 'db.tables': ['offers'], 'db.statement_shape': 'INSERT INTO offers (id, email, status) VALUES (?)' },
    });
    // The application's own error report carries the driver's message (scrubbed); the spans carry none of it.
    expect(JSON.stringify(sent)).not.toMatch(/first@example|example\.com|duplicate key|already exists|'open'/);
  });

  it('a statement timeout is 57014 with outcome timeout, and is sent although nothing else failed', async () => {
    const { events } = fresh({ sampleRate: 0 });
    const client = await pool.connect();
    try {
      await client.query('SET statement_timeout = 80');
      await withSpan('GET /report', { kind: 'server', root: true }, async () => {
        const err = await client.query('SELECT pg_sleep($1), $2::text', [2, 'needle-value']).catch((e) => e);
        expect(err.code).toBe('57014');
      });
    } finally {
      await client.query('RESET statement_timeout');
      client.release();
    }
    const sent = deps(await events());
    expect(sent).toHaveLength(1);
    expect(sent[0]).toMatchObject({ outcome: 'timeout', error_code: '57014', attributes: { 'db.statement_shape': 'SELECT pg_sleep(?), ?::text' } });
    expect(sent[0]!.duration_ms).toBeGreaterThanOrEqual(60);
    expect(JSON.stringify(sent)).not.toContain('needle-value');
  });

  it('a lock wait: lock_timeout and NOWAIT are both 55P03, inside a transaction', async () => {
    const { events } = fresh();
    const holder = await pool.connect();
    const waiter = await pool.connect();
    try {
      await holder.query('BEGIN');
      await holder.query('SELECT id FROM offers WHERE id = 1 FOR UPDATE');
      await withSpan('POST /offers/1', { kind: 'server', root: true }, async () => {
        await waiter.query('BEGIN');
        await waiter.query("SET LOCAL lock_timeout = '80ms'");
        const waited = await waiter.query("UPDATE offers SET status = 'closed' WHERE id = $1", [1]).catch((e) => e);
        expect(waited.code).toBe('55P03');
        await waiter.query('ROLLBACK');
        const nowait = await waiter.query('SELECT id FROM offers WHERE id = 1 FOR UPDATE NOWAIT').catch((e) => e);
        expect(nowait.code).toBe('55P03');
      });
    } finally {
      await holder.query('ROLLBACK');
      holder.release();
      waiter.release();
    }
    const sent = deps(await events());
    // Only the two failures were sent: the BEGIN / SET / ROLLBACK around them succeeded.
    expect(sent.map((e) => [e.attributes['db.operation'], e.error_code, e.outcome, e.attributes['db.in_transaction'] ?? false])).toEqual([
      ['UPDATE', '55P03', 'timeout', true],
      ['SELECT', '55P03', 'error', false],
    ]);
    expect(sent[0]!.duration_ms).toBeGreaterThanOrEqual(60);
    expect(sent[0]!.attributes['db.statement_shape']).toBe('UPDATE offers SET status = ? WHERE id = ?');
  });

  it('a saturated pool: the query that waited belongs to the request that asked, with its wait', async () => {
    const { events } = fresh();
    const small = new pg.Pool({ connectionString: PG_URL, max: 1, options: `-c search_path=${schema}` });
    try {
      const first = withSpan('GET /first', { kind: 'server', root: true }, async (span) =>
        runWithContext({ request_id: 'req-first' }, async () => {
          const client = await small.connect();
          await sleep(120); // holds the only connection
          client.release(); // …and hands it over from inside this request's context
          return span.trace_id;
        }),
      );
      await sleep(20);
      const second = withSpan('GET /second', { kind: 'server', root: true }, async (span) =>
        runWithContext({ request_id: 'req-second' }, async () => {
          const err = await small.query('SELECT 1 / (id - $1) FROM offers', [1]).catch((e) => e);
          expect(err.code).toBe('22012');
          return { trace: span.trace_id, span: span.span_id };
        }),
      );
      const [firstTrace, mine] = await Promise.all([first, second]);
      const sent = deps(await events());
      expect(sent).toHaveLength(1);
      expect(sent[0]).toMatchObject({ trace_id: mine.trace, parent_span_id: mine.span, request_id: 'req-second', error_code: '22012' });
      expect(sent[0]!.trace_id).not.toBe(firstTrace);
      expect(sent[0]!.attributes['db.pool_wait_ms']).toBeGreaterThanOrEqual(60);
    } finally {
      await small.end();
    }
  });

  it('a connection that cannot be made is reported as a failed CONNECT', async () => {
    const { events } = fresh();
    const dead = new pg.Pool({ host: '127.0.0.1', port: await freePort(), user: 'postgres', database: 'postgres', connectionTimeoutMillis: 500 });
    await withSpan('GET /x', { kind: 'server', root: true }, async () => {
      const err = await dead.query('SELECT 1').catch((e) => e);
      expect(err.code).toBe('ECONNREFUSED');
    });
    await dead.end();
    const sent = deps(await events());
    expect(sent).toHaveLength(1);
    expect(sent[0]).toMatchObject({ name: 'postgresql CONNECT', error_code: 'ECONNREFUSED', outcome: 'error', attributes: { 'error.type': 'connection', 'db.statement_shape': 'CONNECT' } });
  });

  it('a single Client instance and the callback style', async () => {
    const { events } = fresh();
    const client = new pg.Client({ connectionString: PG_URL, options: `-c search_path=${schema}` });
    await client.connect();
    await withSpan('GET /cb', { kind: 'server', root: true }, async () => {
      const err = await new Promise<any>((resolve) => client.query('SELECT * FROM no_such_table WHERE k = $1', ['v'], (e) => resolve(e)));
      expect(err.code).toBe('42P01');
    });
    await client.end();
    const sent = deps(await events());
    expect(sent.map((e) => [e.name, e.error_code])).toEqual([['postgresql SELECT no_such_table', '42P01']]);
  });
});

/* ------------------------------------------------------- postgres.js + Drizzle (SNK's stack) */

describe.skipIf(!PG_URL)('PostgreSQL through the real postgres.js driver and Drizzle ORM', () => {
  const schema = `argus_pgjs_${process.pid}`;
  let sql: postgres.Sql;
  const offers = pgTable('offers', { id: integer('id').primaryKey(), email: text('email').unique('offers_email_key'), status: text('status') });

  beforeAll(async () => {
    const admin = postgres(PG_URL!, { max: 1, onnotice: () => {} });
    await admin.unsafe(`CREATE SCHEMA ${schema}`);
    await admin.unsafe(`CREATE TABLE ${schema}.offers (id int PRIMARY KEY, email text CONSTRAINT offers_email_key UNIQUE, status text)`);
    await admin.unsafe(`INSERT INTO ${schema}.offers VALUES (1, 'first@example.com', 'open'), (2, 'second@example.com', 'open')`);
    await admin.end();
    sql = postgres(PG_URL!, { max: 2, connection: { search_path: schema }, onnotice: () => {} });
    instrumentPostgres(sql, { slowMs: 60_000 });
    instrumentPostgres(sql); // idempotent
  });

  afterAll(async () => {
    await sql?.end();
    const admin = postgres(PG_URL!, { max: 1, onnotice: () => {} });
    await admin.unsafe(`DROP SCHEMA IF EXISTS ${schema} CASCADE`);
    await admin.end();
  });

  it('Drizzle select + a unique violation inside a request: spans under the request, SQLSTATE and constraint, no value, and the DrizzleQueryError message withheld', async () => {
    const { events } = fresh();
    installDriverMessageRewriter();
    const db = drizzle(sql);
    let request = { trace: '', span: '' };
    await withSpan('POST /offers', { kind: 'server', root: true }, async (span) => {
      request = { trace: span.trace_id, span: span.span_id };
      const rows = await db.select({ id: offers.id }).from(offers).where(eq(offers.status, 'open'));
      expect(rows).toHaveLength(2);
      const err = await db.insert(offers).values({ id: 3, email: 'first@example.com', status: 'needle-status' }).catch((e) => e);
      // Drizzle's own wrapper quotes the statement and every parameter in its message.
      expect(err.message).toContain('needle-status');
      expect(err.cause.code).toBe('23505');
      captureException(err);
    });
    const ev = await events();
    // The driver's own type lookup on a new connection is a real round trip of this request too.
    const sent = deps(ev).filter((e) => e.name !== 'postgresql SELECT pg_type');
    expect(sent.map((e) => [e.name, e.outcome, e.error_code ?? null])).toEqual([
      ['postgresql SELECT offers', 'ok', null],
      ['postgresql INSERT offers', 'error', '23505'],
    ]);
    const [select, insert] = sent as [Ev, Ev];
    expect(select).toMatchObject({ trace_id: request.trace, parent_span_id: request.span, attributes: { 'db.rows': 2 } });
    expect(select.attributes['db.statement_shape']).toBe('SELECT "id" FROM "offers" WHERE "offers"."status" = ?');
    expect(insert).toMatchObject({ trace_id: request.trace, parent_span_id: request.span, span: { kind: 'client', status: 'error' }, attributes: { 'db.constraint': 'offers_email_key', 'db.operation': 'INSERT' } });
    const error = ev.find((e) => e.kind === 'error')!;
    expect(error.exception!.values[0]!.message).toBe('Failed query: INSERT INTO "offers" ("id", "email", "status") VALUES (?)\nparams: [3 withheld]');
    expect(error.exception!.values[1]!).toMatchObject({ message: 'duplicate key value violates unique constraint "offers_email_key"' });
    expect(JSON.stringify(ev)).not.toMatch(/needle-status|first@example|'open'/);
  });

  it('a Drizzle class-22 failure wrapped by tRPC (getTRPCErrorFromUnknown copies message and stack): no bind value or input on any link', async () => {
    const { events } = fresh();
    installDriverMessageRewriter();
    const db = drizzle(sql);
    const err = await db.select({ id: offers.id }).from(offers).where(eq(offers.id, 'needle-7 Ayşe' as unknown as number)).catch((e) => e);
    expect(err.cause.code).toBe('22P02');
    const wrapped = getTRPCErrorFromUnknown(err);
    // What tRPC hands to onError: the bind value is in its message and stack.
    expect(wrapped.message).toContain('needle-7');
    captureException(wrapped);
    const ev = (await events()).find((e) => e.kind === 'error')!;
    const shape = 'Failed query: SELECT "id" FROM "offers" WHERE "offers"."id" = ?\nparams: [1 withheld]';
    expect(ev.exception!.values.map((v: Ev) => v.message)).toEqual([shape, shape, 'invalid input syntax for type integer: "?"']);
    expect(JSON.stringify(ev)).not.toMatch(/needle-7|Ayşe/);
  });

  it('tagged templates, a transaction and a reserved connection all go through the patch; a statement timeout is 57014 timeout', async () => {
    const { events } = fresh({ sampleRate: 0 });
    await withSpan('GET /report', { kind: 'server', root: true }, async () => {
      await sql.begin(async (tx) => {
        await tx`SELECT id FROM offers WHERE id = ${1}`;
        await tx`SET LOCAL statement_timeout = 80`;
        const err = await tx`SELECT pg_sleep(${2}), ${'needle-value'}::text`.catch((e) => e);
        expect(err.code).toBe('57014');
      }).catch(() => {});
      const reserved = await sql.reserve();
      const bad = await reserved`SELECT * FROM no_such_table WHERE k = ${'v'}`.catch((e) => e);
      expect(bad.code).toBe('42P01');
      reserved.release();
      // input-quoting data exception: the message rewriter replaces the quoted value
      const invalid = await sql`SELECT ${'needle-uuid'}::uuid`.catch((e) => e);
      expect(invalid.code).toBe('22P02');
      captureException(invalid);
    });
    const ev = await events();
    const all = deps(ev);
    // The error captured in this trace takes the trace's successful statements along (the ring):
    // the transaction's BEGIN / SELECT / SET / ROLLBACK went through the patch too.
    expect(all.filter((e) => e.outcome === 'ok').map((e) => e.attributes['db.operation'])).toEqual(expect.arrayContaining(['BEGIN', 'SET', 'ROLLBACK']));
    const sent = all.filter((e) => e.outcome !== 'ok');
    expect(sent.map((e) => [e.attributes['db.operation'], e.error_code, e.outcome])).toEqual([
      ['SELECT', '57014', 'timeout'],
      ['SELECT', '42P01', 'error'],
      ['SELECT', '22P02', 'error'],
    ]);
    expect(sent[0]!.attributes['db.statement_shape']).toBe('SELECT pg_sleep(?), ?::text');
    expect(ev.find((e) => e.kind === 'error')!.exception!.values[0]!.message).toBe('invalid input syntax for type uuid: "?"');
    expect(JSON.stringify(ev)).not.toMatch(/needle-value|needle-uuid/);
  });

  it('semantics unchanged: an unhandled statement rejection stays unhandled; values() / raw() results; a cursor is not recorded', async () => {
    const { events } = fresh();
    const unhandled: unknown[] = [];
    const onUnhandled = (reason: unknown) => unhandled.push(reason);
    process.on('unhandledRejection', onUnhandled);
    try {
      void sql`SELECT * FROM no_such_table_either`.then(() => {});
      await sleep(300);
      expect(unhandled).toHaveLength(1);
      expect((unhandled[0] as { code?: string }).code).toBe('42P01');
    } finally {
      process.off('unhandledRejection', onUnhandled);
    }
    expect(await sql`SELECT 1 AS one`.values()).toEqual([[1]]);
    const seen: number[] = [];
    for await (const rows of sql`SELECT id FROM offers ORDER BY id`.cursor(1)) seen.push(rows[0]!.id);
    expect(seen).toEqual([1, 2]);
    const sent = deps(await events());
    expect(sent.map((e) => e.error_code ?? 'ok')).toEqual(['42P01']); // cursor: no span; values(): success outside a request
  });
});

/* -------------------------------------------------------------------------------- Redis */

function hasRedisServer(): boolean {
  try {
    execFileSync('redis-server', ['--version'], { stdio: 'ignore' });
    return true;
  } catch {
    return false;
  }
}

describe.skipIf(!hasRedisServer())('Redis through the real ioredis, against a real redis-server', () => {
  let server: ChildProcess;
  let port = 0;
  const connections: Redis[] = [];
  const connect = (options: Record<string, unknown> = {}) => {
    const r = new Redis({ host: '127.0.0.1', port, maxRetriesPerRequest: 1, ...options });
    connections.push(r);
    return r;
  };

  beforeAll(async () => {
    instrumentRedis(Redis);
    port = await freePort();
    server = spawn('redis-server', ['--port', String(port), '--bind', '127.0.0.1', '--save', '', '--appendonly', 'no'], { stdio: 'ignore' });
    for (let i = 0; i < 100; i++) {
      const ok = await new Promise<boolean>((resolve) => {
        const s = net.connect(port, '127.0.0.1', () => {
          s.destroy();
          resolve(true);
        });
        s.on('error', () => resolve(false));
      });
      if (ok) return;
      await sleep(50);
    }
    throw new Error('redis-server did not start');
  });

  afterAll(async () => {
    for (const c of connections) c.disconnect();
    server?.kill('SIGTERM');
  });

  it('a real command timeout (the server is paused), a reply error, a pipeline — keys reduced, values absent', async () => {
    const { events } = fresh();
    const redis = connect({ commandTimeout: 150 });
    const admin = connect();
    let parent = { trace: '', span: '' };
    await withSpan('GET /cart', { kind: 'server', root: true }, async (span) => {
      parent = { trace: span.trace_id, span: span.span_id };
      await redis.set('cart:zq8812:items', 'secret-cart-content', 'EX', 60);
      expect(await redis.get('cart:zq8812:items')).toBe('secret-cart-content');
      const wrongType = await redis.lpush('cart:zq8812:items', 'x').catch((e) => e);
      expect(String(wrongType.message)).toMatch(/^WRONGTYPE/);
      const results = await redis.pipeline().incr('counter:visits').hset('user:zq8812', 'name', 'alice').exec();
      expect(results).toHaveLength(2);
      // The server stops answering: the client's own timeout fires.
      await admin.call('CLIENT', 'PAUSE', '700', 'ALL');
      const timedOut = await redis.get('cart:zq8812:items').catch((e) => e);
      expect(timedOut.message).toBe('Command timed out');
      await sleep(750);
      captureException(new Error('cart unavailable'));
    });
    const ev = await events();
    const sent = deps(ev).filter((e) => e.trace_id === parent.trace);
    expect(sent.every((e) => e.parent_span_id === parent.span)).toBe(true);
    const rows = sent.map((e) => [e.attributes['db.statement_shape'], e.outcome, e.attributes['error.type'] ?? null, e.error_code ?? null]);
    expect(rows).toEqual([
      ['SET cart:*', 'ok', null, null],
      ['GET cart:*', 'ok', null, null],
      ['LPUSH cart:*', 'error', 'wrongtype', 'WRONGTYPE'],
      ['INCR counter:*', 'ok', null, null],
      ['HSET user:*', 'ok', null, null],
      ['CLIENT', 'ok', null, null],
      ['GET cart:*', 'timeout', 'timeout', null],
    ]);
    const timeout = sent.at(-1)!;
    expect(timeout.duration_ms).toBeGreaterThanOrEqual(100);
    expect(timeout.duration_ms).toBeLessThan(700);
    expect(timeout).toMatchObject({ name: 'redis GET', span: { kind: 'client', status: 'error' }, attributes: { 'db.system': 'redis', 'db.key_pattern': 'cart:*' } });
    expect(JSON.stringify(sent)).not.toMatch(/zq8812|secret-cart-content|alice|Operation against/);
  });

  it('a connection that is cut is a connection error, not a timeout', async () => {
    const { events } = fresh();
    // A server that accepts and hangs up, as a failing-over node does.
    const hangup = net.createServer((socket) => socket.destroy());
    await new Promise<void>((resolve) => hangup.listen(0, '127.0.0.1', resolve));
    const redis = new Redis({ host: '127.0.0.1', port: (hangup.address() as AddressInfo).port, maxRetriesPerRequest: 0, retryStrategy: () => 20 });
    redis.on('error', () => undefined);
    await withSpan('GET /x', { kind: 'server', root: true }, async () => {
      const err = await redis.get('session:abc123').catch((e) => e);
      expect(err).toBeInstanceOf(Error);
    });
    redis.disconnect();
    await new Promise((resolve) => hangup.close(resolve));
    const sent = deps(await events()).filter((e) => e.attributes['db.operation'] === 'GET');
    expect(sent).toHaveLength(1);
    expect(sent[0]).toMatchObject({ outcome: 'error', attributes: { 'error.type': 'connection', 'db.key_pattern': 'session:*' } });
  });

  it('closing a connection is not a dependency call: a QUIT on an already closed connection is no failure (BullMQ 6 closes this way)', async () => {
    const { events } = fresh();
    const redis = connect();
    await redis.ping();
    await redis.quit();
    // what a second close of the same connection does: rejects with "Connection is closed"
    expect(await redis.quit().catch((e) => e)).toBeInstanceOf(Error);
    flushDependencyStats();
    const ev = await events();
    expect(deps(ev).filter((e) => e.attributes['db.operation'] === 'QUIT')).toHaveLength(0);
    const stats = ev.find((e) => e.name === 'argus.dependency.stats');
    expect(JSON.stringify(stats ?? {})).not.toContain('"errors":1');
  });
});

/* --------------------------------------------------------------------------------- HTTP */

describe('outgoing HTTP against a local server: fetch (undici) and http.request', () => {
  let server: http.Server;
  let base = '';
  const seen: { url: string; traceparent: string | undefined }[] = [];
  let undo: () => void = () => undefined;

  beforeAll(async () => {
    server = http.createServer((req, res) => {
      seen.push({ url: req.url ?? '', traceparent: req.headers.traceparent as string | undefined });
      if (req.url?.startsWith('/hang')) return; // never answers
      if (req.url?.startsWith('/reset')) return void req.socket.resetAndDestroy(); // RST: ECONNRESET at the client
      res.statusCode = req.url?.startsWith('/boom') ? 500 : 200;
      res.end('{"ok":true,"secret":"response-body"}');
    });
    await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
    base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  });

  afterEach(() => {
    undo();
    seen.length = 0;
  });

  afterAll(async () => {
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
  });

  const viaHttp = (url: string, timeoutMs?: number): Promise<number> =>
    new Promise((resolve, reject) => {
      const req = http.get(url, { headers: { 'x-api-key': 'key-value' }, ...(timeoutMs ? { timeout: timeoutMs } : {}) }, (res) => {
        res.resume();
        res.on('end', () => resolve(res.statusCode ?? 0));
      });
      req.on('timeout', () => req.destroy(new Error('gave up waiting')));
      req.on('error', reject);
    });

  it('500, timeout and connection refused — each with its class, through both clients', async () => {
    const { events } = fresh({ tracePropagationTargets: [base] });
    undo = instrumentHttp({ slowMs: 60_000 });
    const refused = `http://127.0.0.1:${await freePort()}`;
    let parent = { trace: '', span: '' };
    await withSpan('GET /checkout', { kind: 'server', root: true }, async (span) => {
      parent = { trace: span.trace_id, span: span.span_id };
      expect((await fetch(`${base}/ok/users/42?token=tok-secret`)).status).toBe(200);
      expect((await fetch(`${base}/boom/charge?card=4111111111111111`, { method: 'POST', body: 'amount=5' })).status).toBe(500);
      await expect(fetch(`${base}/hang/slow`, { signal: AbortSignal.timeout(120) })).rejects.toThrow();
      await expect(fetch(`${refused}/v1/thing`)).rejects.toThrow('fetch failed');
      expect(await viaHttp(`${base}/ok/items/7?debug=1`)).toBe(200);
      expect(await viaHttp(`${base}/boom/items`)).toBe(500);
      await expect(viaHttp(`${base}/hang/items`, 120)).rejects.toThrow('gave up waiting');
      await expect(viaHttp(`${refused}/v1/thing`)).rejects.toThrow(/ECONNREFUSED/);
    });
    const host = base.slice('http://'.length);
    const sent = deps(await events());
    expect(sent.every((e) => e.kind === 'network' && e.name === 'http.client' && e.trace_id === parent.trace && e.parent_span_id === parent.span)).toBe(true);
    // The two successful calls stayed in the ring (no error was captured): six failures were sent.
    expect(sent.map((e) => [e.attributes.method, e.attributes.route, e.attributes.status_code, e.outcome, e.attributes['error.type'], e.error_code ?? null])).toEqual([
      ['POST', '/boom/charge', 500, 'error', 'http_5xx', '500'],
      ['GET', '/hang/slow', 0, 'timeout', 'timeout', null],
      ['GET', '/v1/thing', 0, 'error', 'connection', 'ECONNREFUSED'],
      ['GET', '/boom/items', 500, 'error', 'http_5xx', '500'],
      ['GET', '/hang/items', 0, 'timeout', 'timeout', null],
      ['GET', '/v1/thing', 0, 'error', 'connection', 'ECONNREFUSED'],
    ]);
    expect(sent[0]!.attributes.host).toBe(host);
    expect(sent[1]!.duration_ms).toBeGreaterThanOrEqual(100);
    // First-party target: every request that reached the server carried its OWN span as traceparent.
    expect(seen).toHaveLength(6);
    const spanIds = new Set(sent.map((e) => e.span_id));
    for (const s of seen) {
      expect(s.traceparent).toMatch(new RegExp(`^00-${parent.trace}-[0-9a-f]{16}-01$`));
      if (s.url.startsWith('/boom') || s.url.startsWith('/hang')) expect(spanIds.has(s.traceparent!.split('-')[2]!)).toBe(true);
    }
    // The refused host is not a target: nothing was propagated, and the event says so.
    expect(sent.filter((e) => e.attributes.route === '/v1/thing').every((e) => e.attributes.trace_propagated === false)).toBe(true);
    expect(sent.filter((e) => e.attributes.route !== '/v1/thing').every((e) => e.attributes.trace_propagated === undefined)).toBe(true);
    expect(JSON.stringify(sent)).not.toMatch(/tok-secret|4111111111111111|amount=5|key-value|response-body|debug=1/);
  });

  it('a connection reset: the captured error sits in the span of the failed call and keeps the parent of that span (like a 5xx)', async () => {
    const { events } = fresh({ sampleRate: 1 });
    undo = instrumentHttp({ slowMs: 60_000 });
    class PartnerUnavailableError extends Error {}
    let parent = { trace: '', span: '' };
    await withSpan('partner.quote', { kind: 'internal', root: true }, async (span) => {
      parent = { trace: span.trace_id, span: span.span_id };
      for (const [url, via] of [[`${base}/reset/quote`, 'fetch'], [`${base}/reset/items`, 'http']] as const) {
        const err = await (via === 'fetch' ? fetch(url) : viaHttp(url)).catch((e) => e);
        expect(err).toBeInstanceOf(Error);
        captureException(new PartnerUnavailableError(`quote service unreachable (${via})`, { cause: err }));
      }
    });
    const ev = await events();
    const calls = deps(ev).filter((e) => e.outcome === 'error');
    const errs = ev.filter((e) => e.kind === 'error');
    expect(calls).toHaveLength(2);
    expect(errs).toHaveLength(2);
    for (const [i, call] of calls.entries()) {
      expect(call).toMatchObject({ trace_id: parent.trace, parent_span_id: parent.span });
      // The error is about this call: its span, and the span the call was made in as parent.
      expect(errs[i]).toMatchObject({ trace_id: parent.trace, span_id: call.span_id, parent_span_id: parent.span });
    }
  });

  it('a push endpoint token in the path is not the route; `route` decides the reported route', async () => {
    const { events } = fresh({ sampleRate: 1 });
    const token = 'eXaMpLe0Tk3n:APA91bHqR7x_Zt9Lw2Vb8Ns4Kd1Jf6Pm0Qy3Rc5Ue7Ig9Oa2Sh4Dl6Fn8Bk0Cj';
    undo = instrumentHttp({ sampleRate: 1, route: (url, route) => (url.pathname.startsWith('/ok/tenants/') ? '/ok/tenants/:tenant' : route === '/ok/plain' ? undefined : route) });
    await withSpan('POST /notify', { kind: 'server', root: true }, async () => {
      await fetch(`${base}/ok/fcm/send/${token}`, { method: 'POST' });
      await fetch(`${base}/ok/tenants/acme-shop`);
      expect(await viaHttp(`${base}/ok/plain`)).toBe(200);
    });
    const sent = deps(await events());
    expect(sent.map((e) => e.attributes.route)).toEqual(['/ok/fcm/send/:token', '/ok/tenants/:tenant', '/ok/plain']);
    expect(JSON.stringify(sent)).not.toMatch(/APA91b|acme-shop/);
  });

  it('nothing is propagated without a target, and an unhandled request error still crashes as before', async () => {
    const { events } = fresh();
    undo = instrumentHttp({ sampleRate: 1 });
    await withSpan('GET /page', { kind: 'server', root: true }, async () => {
      await fetch(`${base}/ok/a`);
      expect(await viaHttp(`${base}/ok/b`)).toBe(200);
    });
    expect(seen.map((s) => s.traceparent)).toEqual([undefined, undefined]);
    const sent = deps(await events());
    expect(sent.map((e) => [e.attributes.route, e.outcome, e.attributes.trace_propagated])).toEqual([
      ['/ok/a', 'ok', false],
      ['/ok/b', 'ok', false],
    ]);
    // No `error` listener was added on the application's behalf.
    const req = http.get(`http://127.0.0.1:${await freePort()}/x`);
    expect(req.listenerCount('error')).toBe(0);
    req.on('error', () => undefined);
    await sleep(50);
  });
});
