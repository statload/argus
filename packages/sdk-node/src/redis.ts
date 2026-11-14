/**
 * Redis integration (`@getargus/node/redis`) for `ioredis` — the client BullMQ runs on.
 * Structurally typed: no dependency on ioredis.
 *
 *   import Redis from 'ioredis';
 *   import { instrumentRedis } from '@getargus/node/redis';
 *   instrumentRedis(Redis);          // every connection, including the ones BullMQ duplicates, or
 *   instrumentRedis(connection);     // one connection (pipelines and MULTI go through it too)
 *
 * One `client` span per command. Sent: the command name, the KEY PATTERN of its first key
 * (`reduceKey`), duration, outcome and an error class. Never sent: values, any other argument,
 * the key itself, the reply, the error message (`ERR value is not an integer` quotes data).
 */
import { globalSingleton } from '@getargus/core';
import { beginCall, endCall, errnoOf, patched, sdkOff, transportClass, type CallEnd, type CallStart, type DependencyOptions } from './dependency';
import { fingerprintOf } from './sql-normalize';

export interface RedisOptions extends DependencyOptions {
  /** Default 100 ms. Blocking commands (`BLPOP`, `BZPOPMIN`, `XREAD … BLOCK`, …) are never "slow". */
  slowMs?: number;
  /**
   * How a key becomes a pattern. `prefix` (default): see `reduceKey`. `hash`: nothing readable,
   * `#` + 8 letters — for key spaces whose leading segments are themselves personal data.
   * A function: your own reduction; its result is sent as is (bounded to 80 characters).
   */
  keyPattern?: 'prefix' | 'hash' | ((key: string) => string);
}

const DEFAULT_SLOW_MS = 100;
const PATCHED = Symbol.for('argus.redis.patched');
const MAX_PATTERN_CHARS = 80;
const MAX_KEPT_SEGMENTS = 3;

/** Lower-case letters, `_`, `-`, and a `{…}` hash tag around them: a word, not an identifier. */
const RE_WORD_SEGMENT = /^\{?[A-Za-z][A-Za-z_-]{0,31}\}?$/;

/**
 * A key reduced to its constant prefix: the leading `:`-separated segments that are plain words,
 * then `*`. It stops at the first segment that looks like an identifier — any digit, any
 * character outside letters `_` `-`, longer than 32 — and it NEVER keeps the last segment of a
 * key that has several: `user:alice` → `user:*`, `bull:mail:wait` → `bull:mail:*`,
 * `session:9f3a…:data` → `session:*`, `config` → `config`. At most three segments are kept.
 *
 * What it cannot know: a word in the MIDDLE of a key that is in fact a name
 * (`user:alice:profile` → `user:alice:*`). Use `keyPattern: 'hash'` or a function for such keys.
 */
export function reduceKey(key: string): string {
  const segments = key.split(':');
  if (segments.length === 1) return RE_WORD_SEGMENT.test(key) ? key : '*';
  const kept: string[] = [];
  for (let i = 0; i < segments.length - 1 && kept.length < MAX_KEPT_SEGMENTS; i++) {
    if (!RE_WORD_SEGMENT.test(segments[i]!)) break;
    kept.push(segments[i]!);
  }
  return kept.length > 0 ? `${kept.join(':')}:*` : '*';
}

function hashKey(key: string): string {
  return `#${fingerprintOf(['redis-key', key]).slice(3, 11)}`;
}

/** Commands whose first argument is a key. Anything else (AUTH, CONFIG, PUBLISH, …) sends no pattern. */
const KEY_FIRST = new Set(
  (
    'get set setex psetex setnx getset getdel getex append strlen incr decr incrby decrby incrbyfloat mget mset msetnx del unlink exists expire pexpire expireat pexpireat ttl pttl persist type ' +
    'getrange setrange getbit setbit bitcount bitpos dump restore touch rename renamenx copy ' +
    'hget hset hmget hmset hgetall hdel hexists hincrby hincrbyfloat hkeys hvals hlen hsetnx hscan hstrlen hrandfield ' +
    'lpush rpush lpop rpop llen lrange lrem ltrim lindex lset lpushx rpushx linsert lpos blpop brpop rpoplpush brpoplpush lmove blmove ' +
    'sadd srem smembers sismember smismember scard spop srandmember sscan sunion sinter sdiff ' +
    'zadd zrem zrange zrevrange zrangebyscore zrevrangebyscore zscore zmscore zcard zcount zincrby zrank zrevrank zremrangebyscore zremrangebyrank zpopmin zpopmax bzpopmin bzpopmax zscan ' +
    'pfadd pfcount xadd xlen xrange xrevrange xtrim xdel xack xclaim xautoclaim xpending watch'
  ).split(' '),
);
const BLOCKING = new Set(['blpop', 'brpop', 'brpoplpush', 'blmove', 'blmpop', 'bzpopmin', 'bzpopmax', 'bzmpop', 'xread', 'xreadgroup', 'wait', 'subscribe', 'psubscribe', 'ssubscribe']);
const RE_COMMAND = /^[A-Za-z][A-Za-z0-9_.-]{0,39}$/;

function firstKey(name: string, args: unknown[]): string | undefined {
  let key: unknown;
  if (KEY_FIRST.has(name)) key = args[0];
  // EVAL / EVALSHA / FCALL <script> <numkeys> <key> … — BullMQ runs everything through these.
  else if ((name === 'eval' || name === 'evalsha' || name === 'evalsha_ro' || name === 'eval_ro' || name === 'fcall' || name === 'fcall_ro') && Number(args[1]) > 0) key = args[2];
  if (typeof key === 'string') return key;
  if (typeof key === 'number' || Buffer.isBuffer(key)) return String(key);
  return undefined;
}

interface Failure {
  errorCode: string | undefined;
  errorType: string;
  outcome: 'error' | 'timeout';
}

const REPLY_CLASS: Record<string, string> = {
  MOVED: 'moved',
  ASK: 'moved',
  CLUSTERDOWN: 'cluster',
  TRYAGAIN: 'cluster',
  CROSSSLOT: 'cluster',
  READONLY: 'readonly',
  LOADING: 'loading',
  BUSY: 'busy',
  OOM: 'oom',
  NOSCRIPT: 'noscript',
  WRONGTYPE: 'wrongtype',
  NOAUTH: 'auth',
  WRONGPASS: 'auth',
  NOPERM: 'auth',
  EXECABORT: 'transaction',
  MISCONF: 'misconf',
};

/** The class of a failure: transport, timeout, or the reply's leading error word — never its text. */
export function classifyRedisError(err: unknown): Failure {
  const e = (err ?? {}) as { name?: unknown; message?: unknown };
  const message = typeof e.message === 'string' ? e.message : '';
  const code = errnoOf(err);
  const transport = transportClass(code);
  if (transport) return { errorCode: code, errorType: transport, outcome: transport === 'timeout' ? 'timeout' : 'error' };
  // ioredis' own failures: constant texts in its source.
  if (message === 'Command timed out') return { errorCode: undefined, errorType: 'timeout', outcome: 'timeout' };
  if (e.name === 'MaxRetriesPerRequestError' || /^Connection is closed|^Stream isn't writeable|^Socket closed|^connect ETIMEDOUT/.test(message)) {
    return { errorCode: undefined, errorType: 'connection', outcome: 'error' };
  }
  // A reply error starts with its kind in capitals: `MOVED 3999 127.0.0.1:6381`, `WRONGTYPE Operation …`.
  const word = /^([A-Z]{3,20})(?: |$)/.exec(message)?.[1];
  if (word) return { errorCode: word, errorType: REPLY_CLASS[word] ?? 'reply_error', outcome: 'error' };
  return { errorCode: code, errorType: 'error', outcome: 'error' };
}

interface CommandLike {
  name?: unknown;
  args?: unknown;
  resolve?: (value: unknown) => void;
  reject?: (err: unknown) => void;
}

/* eslint-disable @typescript-eslint/no-explicit-any -- ioredis' own overloads */
type AnyFn = (...args: any[]) => any;

const seen = new WeakSet<object>();

function pattern(key: string, options: RedisOptions): string {
  const mode = options.keyPattern ?? 'prefix';
  const out = typeof mode === 'function' ? String(mode(key)) : mode === 'hash' ? hashKey(key) : reduceKey(key);
  return out.length > MAX_PATTERN_CHARS ? `${out.slice(0, MAX_PATTERN_CHARS - 1)}*` : out;
}

function wrapSendCommand(original: AnyFn, options: RedisOptions): AnyFn {
  const wrapped = function (this: unknown, ...args: any[]): unknown {
    try {
      const command = args[0] as CommandLike | undefined;
      // The offline queue and a cluster redirect send the same command object again: one span.
      // QUIT is the connection's own teardown, not a call of the application: a QUIT on a
      // connection that is already gone rejects ("Connection is closed") without anything having
      // failed — counted, it would put a Redis "error" into every graceful shutdown.
      if (command && typeof command === 'object' && !seen.has(command) && typeof command.name === 'string' && RE_COMMAND.test(command.name) && command.name.toLowerCase() !== 'quit') {
        const start = beginCall();
        if (start && typeof command.resolve === 'function' && typeof command.reject === 'function') {
          seen.add(command);
          const name = command.name.toLowerCase();
          const key = firstKey(name, Array.isArray(command.args) ? command.args : []);
          let keyPattern: string | undefined;
          try {
            keyPattern = key === undefined ? undefined : pattern(key, options);
          } catch {
            keyPattern = '*';
          }
          // The command's own settle functions, not handlers on its promise: a handler would
          // mark a rejection nobody else handles as handled.
          // First settle wins: the reply to a command that already timed out still arrives.
          const { resolve, reject } = command;
          let settled = false;
          command.resolve = (value: unknown) => {
            if (!settled) finish(start, name, keyPattern, options, undefined);
            settled = true;
            return resolve.call(command, value);
          };
          command.reject = (err: unknown) => {
            if (!settled) finish(start, name, keyPattern, options, err ?? new Error('command failed'));
            settled = true;
            return reject.call(command, err);
          };
        }
      }
    } catch {
      /* the command is sent as it is */
    }
    return original.apply(this, args);
  };
  (wrapped as { [PATCHED]?: boolean })[PATCHED] = true;
  return wrapped;
}

/** What every call of one command on one key pattern shares. */
export interface CommandShape {
  operation: string;
  shape: string;
  fingerprint: string;
  spanName: string;
}

// A command name on a key pattern repeats call after call: the shape and its fingerprint (a
// SHA-256) are made once per pair, not once per command. Bounded like the SQL statement cache,
// for key spaces whose patterns are themselves many (`keyPattern: 'hash'`, a function).
const SHAPES_MAX = 500;
let shapeCache: Map<string, CommandShape> | undefined;
const shapes = (): Map<string, CommandShape> => (shapeCache ??= globalSingleton('node.redis.shapes', () => new Map<string, CommandShape>()));

/** The shape of `name` (lower-case command) on `keyPattern`; the same object for the same pair while cached. */
export function commandShape(name: string, keyPattern: string | undefined): CommandShape {
  // A command name never holds a space (RE_COMMAND): `name` alone and `name pattern` cannot collide.
  const cacheKey = keyPattern === undefined ? name : `${name} ${keyPattern}`;
  const map = shapes();
  let s = map.get(cacheKey);
  if (!s) {
    const operation = name.toUpperCase();
    const shape = keyPattern === undefined ? operation : `${operation} ${keyPattern}`;
    s = { operation, shape, fingerprint: fingerprintOf(['redis', shape]), spanName: `redis ${operation}` };
    if (map.size >= SHAPES_MAX) map.delete(map.keys().next().value as string);
    map.set(cacheKey, s);
  }
  return s;
}

function finish(start: CallStart, name: string, keyPattern: string | undefined, options: RedisOptions, err: unknown): void {
  const { operation, shape, fingerprint, spanName } = commandShape(name, keyPattern);
  const attributes: Record<string, unknown> = {
    'db.system': 'redis',
    'db.operation': operation,
    'db.statement_shape': shape,
    'db.statement_fingerprint': fingerprint,
  };
  if (keyPattern !== undefined) attributes['db.key_pattern'] = keyPattern;
  const end: CallEnd = {
    system: 'redis',
    eventKind: 'span',
    name: spanName,
    fingerprint,
    attributes,
    failed: err != null,
    outcome: 'ok',
    neverSlow: BLOCKING.has(name),
  };
  if (err != null) {
    const f = classifyRedisError(err);
    end.outcome = f.outcome;
    end.errorCode = f.errorCode;
    attributes['error.type'] = f.errorType;
  }
  endCall(start, end, options, DEFAULT_SLOW_MS);
}

/**
 * Instruments the ioredis class (`instrumentRedis(Redis)`: every connection made from it,
 * before or after) or one connection. Idempotent.
 */
export function instrumentRedis<T extends object>(target: T, options: RedisOptions = {}): T {
  // `init` ran and the SDK is off: nothing would be recorded, so nothing is patched.
  if (sdkOff()) return target;
  try {
    const holder = (typeof target === 'function' ? (target as { prototype?: unknown }).prototype : target) as Record<string, any> | undefined;
    const original = holder?.sendCommand as (AnyFn & { [PATCHED]?: boolean }) | undefined;
    if (holder && typeof original === 'function' && !original[PATCHED]) {
      const own = Object.prototype.hasOwnProperty.call(holder, 'sendCommand');
      const wrapped = wrapSendCommand(original, options);
      holder.sendCommand = wrapped;
      patched(() => {
        if (holder.sendCommand !== wrapped) return;
        if (own) holder.sendCommand = original;
        else delete holder.sendCommand;
      });
    }
  } catch {
    /* an unknown shape is left alone */
  }
  return target;
}

export { flushDependencyStats } from './dependency';
