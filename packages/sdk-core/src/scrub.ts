/**
 * PII scrubbing, wire-v1 §10. Runs BEFORE anything is written to the local spool.
 * Mirrors crates/domain/src/scrub.rs — the two implementations must agree on fixtures.
 */
import { LIMITS, type ArgusEvent, type Attributes, type Exception, type Flags, type JsonValue } from './wire';
import { truncateChars, truncateUtf8, utf8Length } from './util';
import { maskCredentials, maskIbans, maskIps, maskNamedSecrets } from './shapes';

export const REDACTED = '[redacted]';
export const TRUNCATED = '[truncated]';

const SUBSTRING_KEYS = [
  'password',
  'passwd',
  'secret',
  'token',
  'authorization',
  'cookie',
  'api_key',
  'apikey',
  'sessionid',
  'session_id',
  'creditcard',
  'credit_card',
  'cardnumber',
  'card_number',
];
const WORD_KEYS = new Set(['pin', 'otp', 'cvv', 'cvc', 'ssn', 'tckn', 'iban', 'card']);
const MAX_ARRAY_LEN = 64;

const isUpper = (c: string): boolean => c !== c.toLowerCase() && c === c.toUpperCase();
const isLower = (c: string): boolean => c !== c.toUpperCase() && c === c.toLowerCase();
const isDigit = (c: string): boolean => c >= '0' && c <= '9';

/** Splits on non-alphanumerics and camelCase boundaries (`userPin`, `OTPCode`). */
export function keySegments(key: string): string[] {
  const pieces: string[] = [];
  let start = 0;
  for (let i = 1; i < key.length; i++) {
    const prev = key[i - 1]!;
    const cur = key[i]!;
    const next = key[i + 1];
    const lowerToUpper = (isLower(prev) || isDigit(prev)) && isUpper(cur);
    const acronymEnd = isUpper(prev) && isUpper(cur) && next !== undefined && isLower(next);
    if (lowerToUpper || acronymEnd) {
      pieces.push(key.slice(start, i));
      start = i;
    }
  }
  pieces.push(key.slice(start));
  const out: string[] = [];
  for (const p of pieces) {
    for (const s of p.split(/[^\p{L}\p{N}]+/u)) if (s) out.push(s);
  }
  return out;
}

/**
 * Verdicts per key, per `extra` list. An application uses a small, fixed set of attribute keys
 * and every event repeats them, so splitting each key again (`keySegments`) was the largest
 * allocation of an event. Bounded: a cache is cleared when full. A list is checked against the
 * copy its verdicts were made with, so changing it in place cannot leave a stale verdict.
 */
const KEY_VERDICTS_MAX = 2048;
const KEY_VERDICT_MAX_CHARS = 128;
const defaultVerdicts = new Map<string, number>();
const extraVerdicts = new WeakMap<readonly string[], { list: string[]; verdicts: Map<string, number> }>();
/** Verdict bits: the value is redacted; the value is a version (rule 8 does not apply). */
const SENSITIVE = 1;
const VERSION = 2;

function verdictsFor(extra: readonly string[]): Map<string, number> {
  let entry = extraVerdicts.get(extra);
  let same = entry !== undefined && entry.list.length === extra.length;
  for (let i = 0; same && i < extra.length; i++) same = entry!.list[i] === extra[i];
  if (!same) {
    entry = { list: [...extra], verdicts: new Map() };
    extraVerdicts.set(extra, entry);
  }
  return entry!.verdicts;
}

function keyVerdict(key: string, extra?: readonly string[]): number {
  const cache = extra && extra.length > 0 ? verdictsFor(extra) : defaultVerdicts;
  if (key.length > KEY_VERDICT_MAX_CHARS) return computeKeyVerdict(key, extra);
  const known = cache.get(key);
  if (known !== undefined) return known;
  const verdict = computeKeyVerdict(key, extra);
  if (cache.size >= KEY_VERDICTS_MAX) cache.clear();
  cache.set(key, verdict);
  return verdict;
}

export function isSensitiveKey(key: string, extra?: readonly string[]): boolean {
  return (keyVerdict(key, extra) & SENSITIVE) !== 0;
}

/**
 * A key one of whose word segments is `version` (`version`, `app_version`, `osVersion`,
 * `min.version`): its value is a version, so rule 8 does not read `1.2.3.4` there as an IP
 * address. Every other rule still applies, and the key stays sensitive if it is.
 */
export function isVersionKey(key: string): boolean {
  return (keyVerdict(key) & VERSION) !== 0;
}

function computeKeyVerdict(key: string, extra?: readonly string[]): number {
  const lower = key.toLowerCase();
  let verdict = 0;
  for (const k of SUBSTRING_KEYS) if (lower.includes(k)) verdict = SENSITIVE;
  if (extra) for (const k of extra) if (k && lower.includes(k.toLowerCase())) verdict = SENSITIVE;
  for (const seg of keySegments(key)) {
    const s = seg.toLowerCase();
    if (WORD_KEYS.has(s)) verdict |= SENSITIVE;
    else if (s === 'version') verdict |= VERSION;
  }
  return verdict;
}

const RE_JWT = /eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}/g;
const RE_BEARER = /\bbearer\s+[A-Za-z0-9._~+/=-]{8,}/gi;
const RE_EMAIL = /[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/g;
const RE_URL = /https?:\/\/[^\s"'<>)]+/g;
const RE_CARD = /\b(?:\d[ -]?){12,18}\d\b/g;
const RE_PHONE = /(?:\+90|0090|\b0)[ -]?5\d{2}[ -]?\d{3}[ -]?\d{2}[ -]?\d{2}\b/g;
const RE_TCKN = /\b[1-9]\d{10}\b/g;
const RE_UUID = /^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/;
const RE_UUID_ANY = /[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}/g;
const RE_ALL_DIGITS = /^\d+$/;
const RE_LONG_HEX = /^[0-9a-fA-F]{16,}$/;

export function luhnOk(digits: string): boolean {
  let sum = 0;
  for (let i = digits.length - 1, pos = 0; i >= 0; i--, pos++) {
    let v = digits.charCodeAt(i) - 48;
    if (pos % 2 === 1) {
      v *= 2;
      if (v > 9) v -= 9;
    }
    sum += v;
  }
  return sum % 10 === 0;
}

export function tcknOk(s: string): boolean {
  if (!/^[1-9]\d{10}$/.test(s)) return false;
  const d = Array.from(s, (c) => c.charCodeAt(0) - 48);
  const odd = d[0]! + d[2]! + d[4]! + d[6]! + d[8]!;
  const even = d[1]! + d[3]! + d[5]! + d[7]!;
  const d10 = (odd * 7 + 100 - even) % 10;
  let sum = 0;
  for (let i = 0; i < 10; i++) sum += d[i]!;
  return d10 === d[9] && sum % 10 === d[10];
}

function isIdSegment(seg: string): boolean {
  if (!seg) return false;
  return (
    RE_ALL_DIGITS.test(seg) || RE_UUID.test(seg) || RE_LONG_HEX.test(seg) || seg.includes('@') || seg.includes('%40')
  );
}

/** Removes query/fragment and replaces id-like segments with `:id`. */
export function normalizePath(path: string): string {
  const cut = path.search(/[?#]/);
  const p = cut === -1 ? path : path.slice(0, cut);
  return p
    .split('/')
    .map((seg) => (isIdSegment(seg) ? ':id' : seg))
    .join('/');
}

/** `scheme://[userinfo@]host[:port]/path?query#frag` → no userinfo/query/fragment, ids → `:id`. */
export function normalizeUrl(url: string): string {
  const i = url.indexOf('://');
  if (i === -1) return normalizePath(url);
  const scheme = url.slice(0, i);
  const rest = url.slice(i + 3);
  const j = rest.search(/[/?#]/);
  const authority = j === -1 ? rest : rest.slice(0, j);
  const path = j === -1 ? '' : rest.slice(j);
  const at = authority.lastIndexOf('@');
  const host = at === -1 ? authority : authority.slice(at + 1);
  return `${scheme}://${host}${normalizePath(path)}`;
}

/** Frame `file`: only query string and fragment are removed so hashed chunk names survive. */
export function stripQuery(file: string): string {
  const cut = file.search(/[?#]/);
  return cut === -1 ? file : file.slice(0, cut);
}

/**
 * Digit rules 9–11 never replace a match that overlaps a UUID-shaped token (wire-v1 §10): an
 * all-digit debug image UUID must survive for symbol matching. Mirrors `replace_digits` in
 * crates/domain/src/scrub.rs.
 */
function replaceDigits(re: RegExp, input: string, f: (match: string) => string | undefined): string {
  re.lastIndex = 0;
  if (!re.test(input)) return input;
  re.lastIndex = 0;
  const spans: [number, number][] = [];
  RE_UUID_ANY.lastIndex = 0;
  for (let m = RE_UUID_ANY.exec(input); m; m = RE_UUID_ANY.exec(input)) spans.push([m.index, m.index + m[0].length]);
  return input.replace(re, (m: string, ...rest: unknown[]) => {
    // The offset is the first numeric argument after the (zero) capture groups.
    const start = rest.find((a) => typeof a === 'number') as number;
    const end = start + m.length;
    for (const [a, b] of spans) if (start < b && a < end) return m;
    return f(m) ?? m;
  });
}

function scrubString(input: string, withUrls: boolean, ips = true): string {
  let s = input;
  if (s.length < 5) return s; // nothing below can match
  if (s.includes('eyJ')) s = s.replace(RE_JWT, '[jwt]');
  s = s.replace(RE_BEARER, 'Bearer [redacted]');
  s = maskCredentials(s);
  s = maskNamedSecrets(s);
  if (s.includes('@')) s = s.replace(RE_EMAIL, '[email]');
  if (withUrls && s.includes('://')) s = s.replace(RE_URL, (m) => normalizeUrl(m));
  s = maskIbans(s);
  if (ips) s = maskIps(s);
  s = replaceDigits(RE_CARD, s, (m) => {
    const digits = m.replace(/\D/g, '');
    return digits.length >= 13 && digits.length <= 19 && luhnOk(digits) ? '[card]' : undefined;
  });
  s = replaceDigits(RE_PHONE, s, () => '[phone]');
  s = replaceDigits(RE_TCKN, s, (m) => (tcknOk(m) ? '[tckn]' : undefined));
  return s;
}

/** All value rules including embedded URL normalization (messages, attribute strings). */
export function scrubText(input: string): string {
  return scrubString(input, true);
}

/** Every rule but URL normalisation (6): for code-location text (raw stacks, component stacks, report leaves). */
export function scrubCodeText(input: string): string {
  return scrubString(input, false);
}

function looksLikePath(s: string): boolean {
  return s.startsWith('/') && !/\s/.test(s);
}

/**
 * Protocol identifiers inside `attributes` (wire-v1 §10): the server validates these values as
 * identifiers and pairs events by them, so rewriting one (`[card]` for a run id that is a
 * 13-digit timestamp) loses the event. The list is closed and positional — event kind + name +
 * top-level key — never a pattern on key names: an application chooses its own attribute keys,
 * and a key it happens to call `check_in_id` on a domain event is still free text. A value
 * that does not match the identifier grammar is scrubbed like any other string.
 */
const IDENTIFIER_ATTRIBUTES: readonly { kind: string; name: string; keys: Readonly<Record<string, RegExp>> }[] = [
  { kind: 'health', name: 'argus.monitor.checkin', keys: { monitor: /^[a-z0-9][a-z0-9._-]{0,99}$/, check_in_id: /^[A-Za-z0-9_-]{1,64}$/ } },
  // An outcome's business key: the server digests it before storing (docs/adr/0039).
  { kind: 'health', name: 'argus.outcome', keys: { key: /^[\w.:-]{1,128}$/ } },
];

function identifierAttributes(kind: unknown, name: unknown): Readonly<Record<string, RegExp>> | undefined {
  for (const p of IDENTIFIER_ATTRIBUTES) if (p.kind === kind && p.name === name) return p.keys;
  return undefined;
}

export interface ScrubOptions {
  /** Extra case-insensitive substrings that mark a key as sensitive. */
  extraSensitiveKeys?: readonly string[];
  /**
   * Allowlist of top-level attribute keys per event name for `domain` events (`'*'` = any name).
   * When an entry matches, every other attribute key is removed (RFC §20: a schema allowlist is
   * safer than a regex denylist alone).
   */
  attributeAllowlist?: Readonly<Record<string, readonly string[]>>;
}

interface Walk {
  extra: readonly string[] | undefined;
  /** bounded=true → attribute limits + URL rules; false → report payload (code text). */
  bounded: boolean;
  /** Containers on the current path (cycle guard); created at the first nested container. */
  seen: Set<object> | undefined;
  /** Identifier keys of the top-level object (depth 1) only. */
  ids?: Readonly<Record<string, RegExp>> | undefined;
}

/** `ips` false: the value is under a version key (rule 8 does not apply). */
function scrubLeafString(s: string, w: Walk, ips: boolean): string {
  if (!w.bounded) return scrubString(s, false, ips);
  const out = scrubString(looksLikePath(s) ? normalizePath(s) : s, true, ips);
  return truncateUtf8(out, LIMITS.MAX_ATTRIBUTE_STRING_BYTES);
}

function scrubAny(value: unknown, depth: number, w: Walk, ips: boolean): JsonValue | undefined {
  switch (typeof value) {
    case 'string':
      return scrubLeafString(value, w, ips);
    case 'number':
      return Number.isFinite(value) ? value : null;
    case 'boolean':
      return value;
    case 'bigint':
      return scrubLeafString(value.toString(), w, ips);
    case 'undefined':
    case 'function':
    case 'symbol':
      return undefined;
  }
  if (value === null) return null;
  const obj = value as object;
  if (obj instanceof Date) return Number.isNaN(obj.getTime()) ? null : obj.toISOString();
  if (obj instanceof Error) return scrubLeafString(`${obj.name}: ${obj.message}`, w, ips);
  // Containers nested beyond the depth limit are replaced, never silently flattened.
  if (w.bounded && depth >= LIMITS.MAX_ATTRIBUTE_DEPTH - 1) return TRUNCATED;
  if (!w.bounded && depth >= LIMITS.MAX_JSON_DEPTH - 4) return TRUNCATED;
  const seen = (w.seen ??= new Set()); // only for attributes that nest containers
  if (seen.has(obj)) return '[circular]';
  seen.add(obj);
  try {
    if (Array.isArray(obj)) {
      const out: JsonValue[] = [];
      const n = w.bounded ? Math.min(obj.length, MAX_ARRAY_LEN) : obj.length;
      for (let i = 0; i < n; i++) {
        const v = scrubAny(obj[i], depth + 1, w, ips);
        out.push(v === undefined ? null : v);
      }
      return out;
    }
    return scrubObject(obj as Record<string, unknown>, depth + 1, w, ips);
  } finally {
    seen.delete(obj);
  }
}

function scrubObject(obj: Record<string, unknown>, depth: number, w: Walk, ips: boolean): { [k: string]: JsonValue } {
  const out: { [k: string]: JsonValue } = {};
  let count = 0;
  let keys: string[];
  try {
    keys = Object.keys(obj);
  } catch {
    return out;
  }
  for (const key of keys) {
    if (w.bounded) {
      if (count >= LIMITS.MAX_ATTRIBUTE_KEYS) break;
      if (key.length > LIMITS.MAX_ATTRIBUTE_KEY_CHARS) continue;
    }
    let raw: unknown;
    try {
      raw = obj[key];
    } catch {
      continue; // throwing getter
    }
    const verdict = keyVerdict(key, w.extra);
    if (verdict & SENSITIVE) {
      if (raw === undefined || typeof raw === 'function') continue;
      out[key] = raw === null ? null : REDACTED;
      count++;
      continue;
    }
    if (depth === 1 && w.ids && typeof raw === 'string' && Object.prototype.hasOwnProperty.call(w.ids, key) && w.ids[key]!.test(raw)) {
      out[key] = raw;
      count++;
      continue;
    }
    const v = scrubAny(raw, depth, w, ips && (verdict & VERSION) === 0);
    if (v !== undefined) {
      out[key] = v;
      count++;
    }
  }
  return out;
}

/** Recursive attribute scrubbing + structural bounds. Accepts arbitrary input, returns plain JSON. */
export function scrubAttributes(attrs: unknown, opts: ScrubOptions = {}, event?: { kind?: unknown; name?: unknown }): Attributes {
  if (attrs === null || typeof attrs !== 'object' || Array.isArray(attrs)) return {};
  return scrubObject(attrs as Record<string, unknown>, 1, {
    extra: opts.extraSensitiveKeys,
    bounded: true,
    seen: undefined,
    ids: event ? identifierAttributes(event.kind, event.name) : undefined,
  }, true);
}

/** Report payloads: sensitive keys + code-text rules on string leaves. */
export function scrubReportPayload(payload: unknown, opts: ScrubOptions = {}): { [k: string]: JsonValue } {
  if (payload === null || typeof payload !== 'object' || Array.isArray(payload)) return {};
  return scrubObject(payload as Record<string, unknown>, 1, {
    extra: opts.extraSensitiveKeys,
    bounded: false,
    seen: undefined,
  }, true);
}

export function scrubException(ex: Exception): Exception {
  const out: Exception = { ...ex, values: [] };
  for (const v of ex.values.slice(0, LIMITS.MAX_CAUSE_CHAIN)) {
    const value = {
      type: truncateChars(String(v.type || 'Error'), LIMITS.MAX_NAME_CHARS),
      message: truncateUtf8(scrubText(String(v.message ?? '')), LIMITS.MAX_MESSAGE_BYTES),
    } as Exception['values'][number];
    if (v.stack) {
      value.stack = {
        ...v.stack,
        frames: v.stack.frames.slice(0, LIMITS.MAX_FRAMES).map((f) => (f.file ? { ...f, file: stripQuery(f.file) } : f)),
      };
      if (v.stack.raw !== undefined) {
        value.stack.raw = truncateUtf8(scrubCodeText(v.stack.raw), LIMITS.MAX_RAW_STACK_BYTES);
      }
    }
    out.values.push(value);
  }
  if (ex.component_stack !== undefined) {
    out.component_stack = truncateUtf8(scrubCodeText(ex.component_stack), LIMITS.MAX_COMPONENT_STACK_BYTES);
  }
  return out;
}

/**
 * The wire form of a flag set (wire-v1 §3.2): at most `MAX_FLAGS` entries in the given order, keys
 * of 1 to `MAX_FLAG_KEY_CHARS` UTF-16 units, variants a string (value rules, then cut to
 * `MAX_FLAG_VARIANT_CHARS`), a boolean or a finite number. Anything else is left out; undefined
 * when nothing remains.
 *
 * Flag keys are NOT checked against the sensitive-key list: they are configuration names
 * (`new_token_flow`), and redacting the variant of one would hide exactly what is being asked.
 * Mirrored by `scrub_flags` in crates/mobile-core/src/scrub.rs.
 */
export function scrubFlags(flags: unknown): Flags | undefined {
  if (flags === null || typeof flags !== 'object' || Array.isArray(flags)) return undefined;
  const out: Flags = {};
  let count = 0;
  for (const key of Object.keys(flags)) {
    if (count >= LIMITS.MAX_FLAGS) break;
    // `__proto__` cannot be an ordinary property of the result; it is not a flag name anyone has.
    if (key.length === 0 || key.length > LIMITS.MAX_FLAG_KEY_CHARS || key === '__proto__') continue;
    const v = (flags as Record<string, unknown>)[key];
    if (typeof v === 'string') out[key] = truncateChars(scrubString(v, true, !isVersionKey(key)), LIMITS.MAX_FLAG_VARIANT_CHARS);
    else if (typeof v === 'boolean') out[key] = v;
    else if (typeof v === 'number' && Number.isFinite(v)) out[key] = v;
    else continue;
    count++;
  }
  return count > 0 ? out : undefined;
}

const RE_TRACE_ID = /^[0-9a-f]{32}$/;
const RE_SPAN_ID = /^[0-9a-f]{16}$/;

/**
 * Applies the per-field rules of wire-v1 §10 and the field bounds of §3. Returns a new event;
 * the input is not mutated. Identifier fields are validated, never pattern-scrubbed.
 */
export function scrubEvent(event: ArgusEvent, opts: ScrubOptions = {}): ArgusEvent {
  const e: ArgusEvent = { ...event };
  if (e.name !== undefined) e.name = truncateChars(String(e.name), LIMITS.MAX_NAME_CHARS);
  if (e.subject_id !== undefined) {
    // An over-long subject is not truncated (that would alias another identity) — it is removed.
    if (typeof e.subject_id !== 'string' || !e.subject_id || e.subject_id.length > LIMITS.MAX_SUBJECT_ID_CHARS) {
      delete e.subject_id;
    }
  }
  if (e.request_id !== undefined) {
    if (typeof e.request_id !== 'string' || e.request_id.length > LIMITS.MAX_REQUEST_ID_CHARS) delete e.request_id;
  }
  if (e.artifact_set_id !== undefined && String(e.artifact_set_id).length > LIMITS.MAX_ARTIFACT_SET_ID_CHARS) {
    delete e.artifact_set_id;
  }
  if (e.error_code !== undefined) e.error_code = truncateChars(String(e.error_code), LIMITS.MAX_ERROR_CODE_CHARS);
  if (e.trace_id !== undefined && !RE_TRACE_ID.test(e.trace_id)) {
    delete e.trace_id;
    delete e.span_id;
    delete e.parent_span_id;
  }
  if (e.span_id !== undefined && !RE_SPAN_ID.test(e.span_id)) delete e.span_id;
  if (e.parent_span_id !== undefined && !RE_SPAN_ID.test(e.parent_span_id)) delete e.parent_span_id;

  if (e.attributes !== undefined) {
    let attrs: unknown = e.attributes;
    if (e.kind === 'domain' && opts.attributeAllowlist && attrs && typeof attrs === 'object') {
      const allow = opts.attributeAllowlist[e.name ?? ''] ?? opts.attributeAllowlist['*'];
      if (allow) {
        const filtered: Record<string, unknown> = {};
        for (const k of allow) {
          if (Object.prototype.hasOwnProperty.call(attrs, k)) filtered[k] = (attrs as Record<string, unknown>)[k];
        }
        attrs = filtered;
      }
    }
    const scrubbed = scrubAttributes(attrs, opts, e);
    if (Object.keys(scrubbed).length > 0) e.attributes = scrubbed;
    else delete e.attributes;
  }
  if (e.flags !== undefined) {
    const flags = scrubFlags(e.flags);
    if (flags) e.flags = flags;
    else delete e.flags;
  }
  if (e.exception) e.exception = scrubException(e.exception);
  if (e.report && e.report.payload !== undefined) {
    e.report = { ...e.report, payload: scrubReportPayload(e.report.payload, opts) };
  }
  return e;
}

export { utf8Length };
