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
      for (let i = 0; i < b.length; i++) b[i] = pool[used + i]!; // no view object per id
      used += b.length;
    };
  }
  // Non-cryptographic fallback (old Hermes without crypto). Ids are correlation ids, not secrets.
  return (b) => {
    for (let i = 0; i < b.length; i++) b[i] = Math.floor(Math.random() * 256);
  };
}

/*
 * Every event takes an id, so formatting one allocates nothing but the result: the bytes go into
 * a reused scratch array and the characters into a reused code buffer (concatenating 16 two-char
 * strings made ~300–500 B of intermediate strings per id). All of it is synchronous, so sharing
 * the scratch buffers is safe.
 */
const DIGITS: number[] = Array.from('0123456789abcdef', (c) => c.charCodeAt(0));
const UUID_BYTES = new Uint8Array(16);
const UUID_CODES: number[] = new Array<number>(36).fill(0);
const HEX_CODES = new Map<number, number[]>();
const fromCodes = (codes: number[]): string => String.fromCharCode.apply(null, codes);

function hex(b: Uint8Array): string {
  let codes = HEX_CODES.get(b.length);
  if (!codes) HEX_CODES.set(b.length, (codes = new Array<number>(b.length * 2).fill(0)));
  for (let i = 0; i < b.length; i++) {
    codes[2 * i] = DIGITS[b[i]! >> 4]!;
    codes[2 * i + 1] = DIGITS[b[i]! & 15]!;
  }
  return fromCodes(codes);
}

/** RFC 9562 UUIDv7: 48-bit ms timestamp, then random; monotonic within one generator. */
export function uuidv7(nowMs: number, fill: RandomFill, state?: { lastMs: number; seq: number }): string {
  const b = UUID_BYTES;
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
  let at = 0;
  for (let i = 0; i < 16; i++) {
    if (i === 4 || i === 6 || i === 8 || i === 10) UUID_CODES[at++] = 45; // '-'
    UUID_CODES[at++] = DIGITS[b[i]! >> 4]!;
    UUID_CODES[at++] = DIGITS[b[i]! & 15]!;
  }
  return fromCodes(UUID_CODES);
}

export function createIdGenerator(opts: { now?: () => number; randomFill?: RandomFill } = {}): IdGenerator {
  const fill = opts.randomFill ?? defaultRandomFill();
  const now = opts.now ?? (() => Date.now());
  const state = { lastMs: 0, seq: 0 };
  const scratch = new Map<number, Uint8Array>();
  const randomHex = (bytes: number): string => {
    let b = scratch.get(bytes);
    if (!b) scratch.set(bytes, (b = new Uint8Array(bytes)));
    fill(b);
    let zero = true;
    for (let i = 0; i < bytes && zero; i++) zero = b[i] === 0;
    if (zero) b[bytes - 1] = 1; // all-zero trace / span ids are invalid
    return hex(b);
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
