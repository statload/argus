/**
 * `postgres` (porsager, "postgres.js") integration (`@getargus/node/postgres`) — the driver below
 * Drizzle's `drizzle-orm/postgres-js`. Structurally typed: no dependency on the driver.
 *
 *   const sql = postgres(url);
 *   instrumentPostgres(sql);            // every statement of every `postgres()` instance of the process
 *   const db = drizzle(sql);
 *
 * Every statement postgres.js runs is a `Query` (a Promise subclass) that starts executing once,
 * in `Query.prototype.handle`, and settles through its own `resolve` / `reject`. That is the patch
 * point: tagged templates, `sql.unsafe` (what Drizzle calls), `sql.file`, statements inside
 * `sql.begin` / `sql.savepoint` and on `sql.reserve()` connections all pass through it, and
 * nothing is attached to the promise — a rejection nobody handles stays unhandled, `.values()`,
 * `.raw()`, `.execute()`, `.cancel()` behave as before.
 *
 * Sent: statement shape and fingerprint (normalised from the statement TEXT; interpolations of a
 * tagged template become placeholders), verb, tables, row count, SQLSTATE, constraint name.
 * Never read: the parameters, the rows, the error's message / detail.
 *
 * Not recorded (stated in capability health and the ADR): `.cursor()`, `.forEach()`,
 * `.readable()` / `.writable()` streams and `.describe()` — their duration is the consumer's, not
 * the statement's. Not known for this driver: pool wait and "in a transaction".
 */
import { getClient } from '@getargus/core';
import { beginCall, endCall, patched, sdkOff, type CallEnd, type CallStart, type DependencyOptions } from './dependency';
import { classifyPgError } from './pg';
import { normalizeSql, type NormalizedSql } from './sql-normalize';

export interface PostgresOptions extends DependencyOptions {
  /** A statement at least this slow is sent as an event. Default 500 ms. */
  slowMs?: number;
}

const DEFAULT_SLOW_MS = 500;
const PATCHED = Symbol.for('argus.postgres.patched');

interface QueryLike {
  strings?: unknown;
  tagged?: boolean;
  executed?: boolean;
  resolve?: (value: unknown) => unknown;
  reject?: (err: unknown) => unknown;
  cursorFn?: unknown;
  forEachFn?: unknown;
  streaming?: boolean;
  onlyDescribe?: boolean;
}

interface QueryProto {
  handle: (this: QueryLike, ...args: unknown[]) => unknown;
  [PATCHED]?: boolean;
}

type SqlLike = ((...args: never[]) => unknown) & { unsafe?: (query: string, ...rest: unknown[]) => unknown };

/** The statement as written; a tagged template's interpolations become `$n`. */
export function statementText(q: QueryLike): string | undefined {
  const s = q.strings;
  if (typeof s === 'string') return s;
  if (Array.isArray(s) && s.every((x) => typeof x === 'string')) {
    let out = s[0] as string;
    for (let i = 1; i < s.length; i++) out += `$${i}${s[i] as string}`;
    return out;
  }
  return undefined;
}

// Codes postgres.js gives its own (client-side) failures.
const CONNECTION = new Set(['CONNECTION_CLOSED', 'CONNECTION_ENDED', 'CONNECTION_DESTROYED', 'ECONNREFUSED', 'ECONNRESET', 'ENOTFOUND', 'EPIPE']);

function finish(start: CallStart, n: NormalizedSql, options: PostgresOptions, err: unknown, result: unknown): void {
  const attributes: Record<string, unknown> = {
    'db.system': 'postgresql',
    'db.operation': n.verb,
    'db.statement_shape': n.shape,
    'db.statement_fingerprint': n.fingerprint,
  };
  if (n.tables.length > 0) attributes['db.tables'] = n.tables;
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
    const e = err as { code?: unknown; constraint_name?: unknown; message?: unknown };
    const code = typeof e.code === 'string' ? e.code : undefined;
    // postgres.js names the constraint `constraint_name`; `pg` names it `constraint`.
    const f = classifyPgError({ code, constraint: e.constraint_name, message: e.message });
    if (code === 'CONNECT_TIMEOUT') {
      end.outcome = 'timeout';
      end.errorCode = code;
      attributes['error.type'] = 'timeout';
    } else if (code && CONNECTION.has(code)) {
      end.outcome = 'error';
      end.errorCode = code;
      attributes['error.type'] = 'connection';
    } else {
      end.outcome = f.outcome;
      end.errorCode = f.errorCode;
      if (f.errorType) attributes['error.type'] = f.errorType;
    }
    if (f.constraint) attributes['db.constraint'] = f.constraint;
  } else {
    const count = (result as { count?: unknown } | null | undefined)?.count;
    if (typeof count === 'number' && Number.isFinite(count)) attributes['db.rows'] = count;
  }
  endCall(start, end, options, DEFAULT_SLOW_MS);
}

function wrapHandle(original: QueryProto['handle'], options: PostgresOptions, normalized: (text: string) => NormalizedSql): QueryProto['handle'] {
  const handle = function (this: QueryLike, ...args: unknown[]): unknown {
    try {
      // Once per statement: `handle` runs again on every `then` / `catch` / `finally`.
      if (!this.executed && !this.cursorFn && !this.forEachFn && !this.streaming && !this.onlyDescribe && getClient()?.enabled) {
        const text = statementText(this);
        const start = text === undefined ? undefined : beginCall();
        const resolve = this.resolve;
        const reject = this.reject;
        if (start && text !== undefined && typeof resolve === 'function' && typeof reject === 'function') {
          const n = normalized(text);
          let done = false;
          const settle = (err: unknown, result: unknown): void => {
            if (done) return;
            done = true;
            try {
              finish(start, n, options, err, result);
            } catch {
              start.client.health.sdkError();
            }
          };
          // The driver settles the statement through these two; it reads them at settle time.
          this.resolve = (value: unknown) => {
            settle(undefined, value);
            return resolve(value);
          };
          this.reject = (err: unknown) => {
            settle(err ?? new Error('query failed'), undefined);
            return reject(err);
          };
        }
      }
    } catch {
      /* never in the way of the statement */
    }
    return original.apply(this, args);
  };
  Object.defineProperty(handle, PATCHED, { value: true });
  return handle;
}

const cache = new Map<string, NormalizedSql>();
function normalized(text: string): NormalizedSql {
  if (text.length > 4_096) return normalizeSql(text);
  let n = cache.get(text);
  if (!n) {
    n = normalizeSql(text);
    if (cache.size >= 500) cache.delete(cache.keys().next().value as string);
    cache.set(text, n);
  }
  return n;
}

/**
 * Instruments postgres.js through one of its `sql` instances (the `Query` class is shared by
 * every instance of the process). Idempotent. Creating the probe statement runs nothing: a
 * postgres.js statement executes only when awaited.
 */
export function instrumentPostgres<T>(sql: T, options: PostgresOptions = {}): T {
  // `init` ran and the SDK is off: nothing would be recorded, so nothing is patched.
  if (sdkOff()) return sql;
  try {
    const unsafe = (sql as unknown as SqlLike).unsafe;
    if (typeof unsafe !== 'function') return sql;
    const probe = unsafe.call(sql, '');
    const proto = probe ? (Object.getPrototypeOf(probe) as QueryProto | null) : null;
    if (!proto || typeof proto.handle !== 'function' || proto.handle === Promise.prototype.then) return sql;
    if ((proto.handle as { [PATCHED]?: boolean })[PATCHED]) return sql;
    const original = proto.handle;
    const wrapped = wrapHandle(original, options, normalized);
    proto.handle = wrapped;
    patched(() => {
      if (proto.handle === wrapped) proto.handle = original;
    });
  } catch {
    /* an unknown shape is left alone */
  }
  return sql;
}

export { flushDependencyStats } from './dependency';
