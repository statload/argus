/**
 * PostgreSQL integration (`@getargus/node/pg`) for the `pg` driver — and therefore for every ORM
 * that runs on it (Drizzle `node-postgres`, Knex, TypeORM, Prisma's pg adapter). Structurally
 * typed: no dependency on `pg`.
 *
 *   import pg from 'pg';
 *   import { instrumentPg } from '@getargus/node/pg';
 *   instrumentPg(pg);            // every Client and Pool of the module, or
 *   instrumentPg(pool);          // one pool (its clients and its connection wait), or
 *   instrumentPg(client);        // one client
 *
 * One `client` span per query, a child of the request / job span it ran in. Sent: the statement
 * shape and fingerprint (`sql-normalize.ts` — no literal leaves the process), verb, tables, row
 * count, whether a transaction was open, the pool wait, and on failure the SQLSTATE and the
 * violated constraint's name. Never sent: bind parameters, result rows, the error message or
 * detail (`Key (email)=(…) already exists` is data).
 *
 * Other drivers: `traceQuery(text, run)` records one call of anything that returns a promise
 * (`postgres` by porsager has no hook that sees both the start and the outcome of every query).
 */
import { globalSingleton } from '@getargus/core';
import { runInContext } from './context';
import { beginCall, endCall, errnoOf, patched, sdkOff, transportClass, type CallEnd, type CallStart, type DependencyOptions } from './dependency';
import { fingerprintOf, normalizeSql, type NormalizedSql } from './sql-normalize';

export interface PgOptions extends DependencyOptions {
  /** Default 500 ms. */
  slowMs?: number;
}

const DEFAULT_SLOW_MS = 500;
const PATCHED = Symbol.for('argus.pg.patched');

/* eslint-disable @typescript-eslint/no-explicit-any -- the driver's own overloads */
type AnyFn = (...args: any[]) => any;
interface ClientLike {
  query: AnyFn;
}
interface PoolLike {
  connect: AnyFn;
  query: AnyFn;
  Client?: { prototype: ClientLike };
}
interface ModuleLike {
  Client: { prototype: ClientLike };
  Pool?: { prototype: PoolLike };
}

interface ClientState {
  inTransaction: boolean;
  /** Pool wait of the checkout this client came from; reported on its first query only. */
  poolWaitMs: number | undefined;
}

const clientState = (): WeakMap<object, ClientState> => globalSingleton('node.pg.clients', () => new WeakMap<object, ClientState>());

function stateOf(client: object): ClientState {
  const map = clientState();
  let s = map.get(client);
  if (!s) {
    s = { inTransaction: false, poolWaitMs: undefined };
    map.set(client, s);
  }
  return s;
}

// Parameterised statements repeat verbatim: normalising each text once is most of the saving.
// Bounded by entries and by text length, so statements with inline literals cannot fill it.
const CACHE_MAX = 500;
const CACHE_MAX_TEXT = 4_096;
const cache = (): Map<string, NormalizedSql> => globalSingleton('node.pg.statements', () => new Map<string, NormalizedSql>());

function normalized(text: string): NormalizedSql {
  if (text.length > CACHE_MAX_TEXT) return normalizeSql(text);
  const map = cache();
  let n = map.get(text);
  if (!n) {
    n = normalizeSql(text);
    if (map.size >= CACHE_MAX) map.delete(map.keys().next().value as string);
    map.set(text, n);
  }
  return n;
}

const RE_SQLSTATE = /^[0-9A-Z]{5}$/;
const RE_NAME = /^[A-Za-z_][A-Za-z0-9_$]{0,62}$/;

interface Failure {
  errorCode: string | undefined;
  errorType: string | undefined;
  outcome: 'error' | 'timeout';
  constraint: string | undefined;
}

/** What a failure says without its text: SQLSTATE or transport code, never the message. */
export function classifyPgError(err: unknown): Failure {
  const e = (err ?? {}) as { code?: unknown; message?: unknown; constraint?: unknown };
  const message = typeof e.message === 'string' ? e.message : '';
  const constraint = typeof e.constraint === 'string' && RE_NAME.test(e.constraint) ? e.constraint : undefined;
  if (typeof e.code === 'string' && RE_SQLSTATE.test(e.code) && !/^E[A-Z]+$/.test(e.code)) {
    // 57014 is every cancellation; the server words the reason. Only the timeout ones are `timeout`.
    const timedOut = (e.code === '57014' && /statement timeout|lock timeout/i.test(message)) || (e.code === '55P03' && /lock timeout/i.test(message)) || e.code === '25P03';
    return { errorCode: e.code, errorType: undefined, outcome: timedOut ? 'timeout' : 'error', constraint };
  }
  const code = errnoOf(err);
  const transport = transportClass(code);
  if (transport) return { errorCode: code, errorType: transport, outcome: transport === 'timeout' ? 'timeout' : 'error', constraint };
  // The driver's own failures carry no code; these three texts are constants in its source.
  if (/^Query read timeout/.test(message)) return { errorCode: code, errorType: 'timeout', outcome: 'timeout', constraint };
  if (/timeout exceeded when trying to connect/.test(message)) return { errorCode: code, errorType: 'pool_timeout', outcome: 'timeout', constraint };
  if (/Connection terminated|Client has encountered a connection error|Client was closed|not queryable/.test(message)) {
    return { errorCode: code, errorType: 'connection', outcome: 'error', constraint };
  }
  return { errorCode: code, errorType: 'error', outcome: 'error', constraint };
}

function finish(start: CallStart, n: NormalizedSql, state: ClientState | undefined, inTransaction: boolean, options: PgOptions, err: unknown, result: unknown): void {
  const attributes: Record<string, unknown> = {
    'db.system': 'postgresql',
    'db.operation': n.verb,
    'db.statement_shape': n.shape,
    'db.statement_fingerprint': n.fingerprint,
  };
  if (n.tables.length > 0) attributes['db.tables'] = n.tables;
  if (inTransaction) attributes['db.in_transaction'] = true;
  if (state?.poolWaitMs !== undefined) {
    attributes['db.pool_wait_ms'] = state.poolWaitMs;
    state.poolWaitMs = undefined;
  }
  const end: CallEnd = {
    system: 'postgresql',
    eventKind: 'span',
    name: n.tables.length > 0 ? `postgresql ${n.verb} ${n.tables[0]}` : `postgresql ${n.verb}`,
    fingerprint: n.fingerprint,
    attributes,
    failed: err != null,
    outcome: 'ok',
  };
  if (err != null) {
    const f = classifyPgError(err);
    end.outcome = f.outcome;
    end.errorCode = f.errorCode;
    if (f.errorType) attributes['error.type'] = f.errorType;
    if (f.constraint) attributes['db.constraint'] = f.constraint;
  } else {
    // An array of results (several statements in one text): the driver reports each; the sum is cheap.
    const rows = Array.isArray(result) ? undefined : (result as { rowCount?: unknown } | null | undefined)?.rowCount;
    if (typeof rows === 'number' && Number.isFinite(rows)) attributes['db.rows'] = rows;
  }
  if (state) {
    // The transaction state after this statement, from the statements themselves.
    if (n.transaction === 'begin') state.inTransaction = err == null;
    else if (n.transaction === 'end') state.inTransaction = false;
  }
  endCall(start, end, options, DEFAULT_SLOW_MS);
}

function isThenable(v: unknown): v is PromiseLike<unknown> {
  return !!v && typeof (v as { then?: unknown }).then === 'function';
}

function wrapQuery(original: AnyFn, options: PgOptions): AnyFn {
  const wrapped = function (this: object, ...args: any[]): unknown {
    let start: CallStart | undefined;
    let n: NormalizedSql | undefined;
    let state: ClientState | undefined;
    let inTransaction = false;
    try {
      const first = args[0];
      const text = typeof first === 'string' ? first : typeof first?.text === 'string' ? (first.text as string) : undefined;
      start = text === undefined ? undefined : beginCall();
      if (start && text !== undefined) {
        n = normalized(text);
        state = stateOf(this);
        inTransaction = state.inTransaction;
        const s = start;
        const done = (err: unknown, result: unknown): void => finish(s, n!, state, inTransaction, options, err, result);
        // Callback style: the last argument, or the query config's own `callback`.
        const last = args.length - 1;
        if (typeof args[last] === 'function') {
          const cb = args[last] as AnyFn;
          args[last] = function (this: unknown, err: unknown, result: unknown) {
            done(err, result);
            return cb.apply(this, arguments as unknown as unknown[]);
          };
          return original.apply(this, args);
        }
        if (first && typeof first === 'object' && typeof first.callback === 'function') {
          const cb = first.callback as AnyFn;
          first.callback = function (this: unknown, err: unknown, result: unknown) {
            done(err, result);
            return cb.apply(this, arguments as unknown as unknown[]);
          };
          return original.apply(this, args);
        }
        const out = original.apply(this, args);
        if (!isThenable(out)) return out; // a Submittable driven by events (cursor, stream): not recorded
        // A new promise that settles exactly as the driver's: observing must not mark the
        // caller's rejection as handled.
        return (out as Promise<unknown>).then(
          (result) => {
            done(undefined, result);
            return result;
          },
          (err: unknown) => {
            done(err ?? new Error('query failed'), undefined);
            throw err;
          },
        );
      }
    } catch (e) {
      // A throw from the driver itself (bad arguments) must reach the caller unchanged; a
      // failure of this wrapper must not.
      if (start && n) {
        finish(start, n, state, inTransaction, options, e ?? new Error('query failed'), undefined);
        throw e;
      }
    }
    return original.apply(this, args);
  };
  (wrapped as { [PATCHED]?: boolean })[PATCHED] = true;
  return wrapped;
}

const CONNECT: NormalizedSql = { verb: 'CONNECT', tables: [], shape: 'CONNECT', fingerprint: fingerprintOf(['postgresql', 'connect']), unparsed: false };

/** `pool.connect`: measures the wait for a connection, and reports a checkout that failed. */
function wrapConnect(original: AnyFn, options: PgOptions): AnyFn {
  const wrapped = function (this: object, ...args: any[]): unknown {
    const start = beginCall();
    if (!start) return original.apply(this, args);
    const settle = (err: unknown, client: unknown): void => {
      try {
        if (err != null) finish(start, CONNECT, undefined, false, options, err, undefined);
        else if (client && typeof client === 'object') stateOf(client).poolWaitMs = Math.max(0, Math.round(start.client.clock.monotonic() - start.startMono));
      } catch {
        start.client.health.sdkError();
      }
    };
    if (typeof args[0] === 'function') {
      const cb = args[0] as AnyFn;
      args[0] = function (this: unknown, err: unknown, client: unknown) {
        settle(err, client);
        // A saturated pool hands a connection over from inside whoever released it; the
        // callback (and the query `pool.query` issues from it) belongs to the caller's context.
        const rest = arguments as unknown as unknown[];
        return runInContext(start.ctx, () => cb.apply(this, rest));
      };
      return original.apply(this, args);
    }
    const out = original.apply(this, args);
    if (!isThenable(out)) return out;
    return (out as Promise<unknown>).then(
      (client) => {
        settle(undefined, client);
        return client;
      },
      (err: unknown) => {
        settle(err ?? new Error('connect failed'), undefined);
        throw err;
      },
    );
  };
  (wrapped as { [PATCHED]?: boolean })[PATCHED] = true;
  return wrapped;
}

function patch(target: Record<string, any> | undefined, method: string, wrap: (original: AnyFn) => AnyFn): boolean {
  const original = target?.[method] as (AnyFn & { [PATCHED]?: boolean }) | undefined;
  if (typeof original !== 'function' || original[PATCHED]) return false;
  const own = Object.prototype.hasOwnProperty.call(target, method);
  const wrapped = wrap(original);
  target![method] = wrapped;
  patched(() => {
    if (target![method] !== wrapped) return;
    if (own) target![method] = original;
    else delete target![method];
  });
  return true;
}

/**
 * Instruments the `pg` module (`instrumentPg(pg)`), a `Pool` or a `Client`. Idempotent. Queries a
 * pool runs go through its clients, so a query is recorded once whichever way it was issued.
 */
export function instrumentPg<T extends object>(target: T, options: PgOptions = {}): T {
  // `init` ran and the SDK is off: nothing would be recorded, so nothing is patched.
  if (sdkOff()) return target;
  try {
    const t = target as Partial<ModuleLike> & Partial<PoolLike> & Partial<ClientLike>;
    const moduleLike = typeof (t as ModuleLike).Client === 'function' && typeof (t as ModuleLike).Client.prototype?.query === 'function' && typeof t.connect !== 'function';
    if (moduleLike) {
      const m = t as ModuleLike;
      patch(m.Client.prototype, 'query', (o) => wrapQuery(o, options));
      if (m.Pool?.prototype) patch(m.Pool.prototype, 'connect', (o) => wrapConnect(o, options));
      return target;
    }
    const poolLike = typeof t.connect === 'function' && typeof t.query === 'function' && typeof (t as PoolLike).Client?.prototype?.query === 'function';
    if (poolLike) {
      const p = t as PoolLike;
      patch(p.Client!.prototype, 'query', (o) => wrapQuery(o, options));
      patch(p as Record<string, any>, 'connect', (o) => wrapConnect(o, options));
      return target;
    }
    if (typeof t.query === 'function') patch(t as Record<string, any>, 'query', (o) => wrapQuery(o, options));
  } catch {
    /* an unknown shape is left alone */
  }
  return target;
}

/**
 * Records one call of any SQL driver: `await traceQuery('select … where id = $1', () => sql…)`.
 * `text` is normalised like every other statement; pass the statement, never its parameters.
 */
export function traceQuery<T>(text: string, run: () => Promise<T>, options: PgOptions = {}): Promise<T> {
  let start: CallStart | undefined;
  let n: NormalizedSql | undefined;
  try {
    start = beginCall();
    n = start ? normalized(String(text)) : undefined;
  } catch {
    start = undefined;
  }
  if (!start || !n) return run();
  const s = start;
  const shape = n;
  return run().then(
    (result) => {
      finish(s, shape, undefined, false, options, undefined, result);
      return result;
    },
    (err: unknown) => {
      finish(s, shape, undefined, false, options, err ?? new Error('query failed'), undefined);
      throw err;
    },
  );
}

export { normalizeSql } from './sql-normalize';
export type { NormalizedSql } from './sql-normalize';
export { flushDependencyStats } from './dependency';
