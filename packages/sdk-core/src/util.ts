/** Small platform-neutral helpers. No DOM, no Node built-ins. */

/** UTF-8 byte length without TextEncoder (not guaranteed on every Hermes build). */
export function utf8Length(s: string): number {
  let n = 0;
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    if (c < 0x80) n += 1;
    else if (c < 0x800) n += 2;
    else if (c >= 0xd800 && c <= 0xdbff && i + 1 < s.length) {
      const d = s.charCodeAt(i + 1);
      if (d >= 0xdc00 && d <= 0xdfff) {
        n += 4;
        i++;
      } else n += 3;
    } else n += 3;
  }
  return n;
}

/** Truncates to at most `maxBytes` UTF-8 bytes without splitting a surrogate pair. */
export function truncateUtf8(s: string, maxBytes: number): string {
  if (s.length <= maxBytes / 4) return s;
  if (utf8Length(s) <= maxBytes) return s;
  const suffix = '…';
  const budget = Math.max(0, maxBytes - 3);
  let n = 0;
  let i = 0;
  for (; i < s.length; i++) {
    const c = s.charCodeAt(i);
    let w: number;
    let pair = false;
    if (c < 0x80) w = 1;
    else if (c < 0x800) w = 2;
    else if (c >= 0xd800 && c <= 0xdbff && i + 1 < s.length) {
      w = 4;
      pair = true;
    } else w = 3;
    if (n + w > budget) break;
    n += w;
    if (pair) i++;
  }
  return s.slice(0, i) + suffix;
}

/**
 * At most `max` UTF-16 code units, never ending between the two halves of a surrogate pair: a
 * lone half is not valid UTF-8 on the wire, and the server refuses a request body that has one.
 */
export function truncateChars(s: string, max: number): string {
  if (s.length <= max) return s;
  let end = max;
  if (end > 0) {
    const last = s.charCodeAt(end - 1);
    const next = s.charCodeAt(end);
    if (last >= 0xd800 && last <= 0xdbff && next >= 0xdc00 && next <= 0xdfff) end--;
  }
  return s.slice(0, end);
}

/**
 * Process-wide singleton keyed on a registered symbol. Needed because the same package can be
 * loaded twice (ESM + CJS, or several CJS subpath bundles) and must still share one client.
 */
export function globalSingleton<T>(key: string, factory: () => T): T {
  const sym = Symbol.for(`argus.${key}`);
  const g = globalThis as unknown as Record<symbol, T | undefined>;
  let v = g[sym];
  if (v === undefined) {
    v = factory();
    g[sym] = v;
  }
  return v;
}

/** FNV-1a 32-bit → [0, 1). Deterministic sampling key hash. */
export function hashToUnit(s: string): number {
  let h = 0x811c9dc5;
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  // Final avalanche so that similar ids (UUIDv7 share a time prefix) spread evenly.
  h ^= h >>> 16;
  h = Math.imul(h, 0x85ebca6b);
  h ^= h >>> 13;
  h = Math.imul(h, 0xc2b2ae35);
  h ^= h >>> 16;
  return (h >>> 0) / 0x100000000;
}

export function isPlainObject(v: unknown): v is Record<string, unknown> {
  if (v === null || typeof v !== 'object') return false;
  const proto = Object.getPrototypeOf(v);
  return proto === Object.prototype || proto === null;
}

export function safeCall<T>(fn: () => T, fallback: T): T {
  try {
    return fn();
  } catch {
    return fallback;
  }
}

export type Unsubscribe = () => void;
