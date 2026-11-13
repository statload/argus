import type { IdGenerator } from './adapters';

type RandomFill = (bytes: Uint8Array) => void;

function defaultRandomFill(): RandomFill {
  const c = (globalThis as { crypto?: { getRandomValues?: (a: Uint8Array) => Uint8Array } }).crypto;
  if (c && typeof c.getRandomValues === 'function') {
    // One call into the platform's generator per 64 ids instead of one per id: the call, not the
    // randomness, is what costs (it dominates recording a breadcrumb otherwise).
    const pool = new Uint8Array(1024);
    let used = pool.length;
    return (b) => {
      if (b.length > pool.length) {
        c.getRandomValues!(b);
        return;
      }
      if (used + b.length > pool.length) {
        c.getRandomValues!(pool);
        used = 0;
      }
      b.set(pool.subarray(used, used + b.length));
      used += b.length;
    };
  }
  // Non-cryptographic fallback (old Hermes without crypto). Ids are correlation ids, not secrets.
  return (b) => {
    for (let i = 0; i < b.length; i++) b[i] = Math.floor(Math.random() * 256);
  };
}

const HEX: string[] = [];
for (let i = 0; i < 256; i++) HEX.push((i + 0x100).toString(16).slice(1));

function hex(b: Uint8Array, from: number, to: number): string {
  let s = '';
  for (let i = from; i < to; i++) s += HEX[b[i]!];
  return s;
}

/** RFC 9562 UUIDv7: 48-bit ms timestamp, then random; monotonic within one generator. */
export function uuidv7(nowMs: number, fill: RandomFill, state?: { lastMs: number; seq: number }): string {
  const b = new Uint8Array(16);
  fill(b);
  let ms = nowMs;
  if (state) {
    if (ms <= state.lastMs) {
      // Same or earlier ms: keep the timestamp and bump a 12-bit counter in rand_a.
      ms = state.lastMs;
      state.seq = (state.seq + 1) & 0xfff;
      if (state.seq === 0) ms = ++state.lastMs;
    } else {
      state.lastMs = ms;
      state.seq = ((b[6]! & 0x07) << 8) | b[7]!; // random start, top bit clear to leave headroom
    }
    b[6] = (state.seq >>> 8) & 0x0f;
    b[7] = state.seq & 0xff;
  }
  b[0] = Math.floor(ms / 0x10000000000) & 0xff;
  b[1] = Math.floor(ms / 0x100000000) & 0xff;
  b[2] = Math.floor(ms / 0x1000000) & 0xff;
  b[3] = Math.floor(ms / 0x10000) & 0xff;
  b[4] = Math.floor(ms / 0x100) & 0xff;
  b[5] = ms & 0xff;
  b[6] = (b[6]! & 0x0f) | 0x70;
  b[8] = (b[8]! & 0x3f) | 0x80;
  return `${hex(b, 0, 4)}-${hex(b, 4, 6)}-${hex(b, 6, 8)}-${hex(b, 8, 10)}-${hex(b, 10, 16)}`;
}

export function createIdGenerator(opts: { now?: () => number; randomFill?: RandomFill } = {}): IdGenerator {
  const fill = opts.randomFill ?? defaultRandomFill();
  const now = opts.now ?? (() => Date.now());
  const state = { lastMs: 0, seq: 0 };
  const randomHex = (bytes: number): string => {
    const b = new Uint8Array(bytes);
    for (;;) {
      fill(b);
      if (b.some((x) => x !== 0)) return hex(b, 0, bytes);
      b[bytes - 1] = 1;
      return hex(b, 0, bytes);
    }
  };
  return {
    uuid: () => uuidv7(now(), fill, state),
    traceId: () => randomHex(16),
    spanId: () => randomHex(8),
  };
}

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
export function isUuid(s: unknown): s is string {
  return typeof s === 'string' && UUID_RE.test(s);
}
