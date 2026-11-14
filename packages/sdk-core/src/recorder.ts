/**
 * Flight recorder (wire-v1 §9.1, ADR 0015): the bounded in-memory record of what happened before
 * an error. Nothing in it is sent unless an error or crash follows; then it is flushed in creation
 * order, together with an honest account of what it held and what it had already evicted.
 *
 * Every record class has its own budget in entries AND bytes, so a chatty class (a polling
 * request, a noisy console) can only push out its own older entries, never the last navigation or
 * the state marks.
 *
 * Privacy: an entry is held as the application gave it — a bounded structural copy, taken when it
 * is recorded so later mutation cannot change it — and is scrubbed when it LEAVES memory: when it
 * is flushed to the spool, written to a `RecorderStore`, or read through `getRecorder()`. There is
 * no other way out of this module, which is what makes deferring the scrubber safe: until then the
 * data sits where the application already had it. See `materialize` in client.ts.
 */
import type { ArgusEvent } from './wire';
import { TRUNCATED } from './scrub';
import { LIMITS } from './wire';

export const RECORDER_CLASSES = ['navigation', 'network', 'operation', 'dependency', 'breadcrumb', 'state', 'console', 'interaction'] as const;
/**
 * - `navigation`: route changes, vitals and lifecycle events held back by sampling;
 * - `network`: request summaries held back by sampling (failures included);
 * - `operation`: domain events and spans held back by sampling;
 * - `dependency`: events a collector asked to hold (`EventInput.delivery: 'ring'`) — successful
 *   database / cache / outgoing HTTP calls. High volume on servers, so they have a budget of
 *   their own and can evict neither breadcrumbs nor operations;
 * - `breadcrumb`: `breadcrumb()`;
 * - `state`: `mark()` — connectivity, memory warnings, auth state (never the identity);
 * - `console`: console errors / warnings, when the app opted in;
 * - `interaction`: user interactions (`ui.*`).
 */
export type RecorderClass = (typeof RECORDER_CLASSES)[number];

export interface RecorderBudget {
  maxEntries: number;
  maxBytes: number;
}

export type RecorderBudgets = Record<RecorderClass, RecorderBudget>;

const KIB = 1024;

/**
 * Defaults for one user per runtime (browser, mobile): at most 290 entries / 200 KiB in all.
 * Breadcrumbs keep the 100 of the ring that preceded the recorder.
 */
export const DEFAULT_RECORDER_BUDGETS: RecorderBudgets = {
  navigation: { maxEntries: 30, maxBytes: 16 * KIB },
  network: { maxEntries: 40, maxBytes: 32 * KIB },
  operation: { maxEntries: 40, maxBytes: 32 * KIB },
  dependency: { maxEntries: 40, maxBytes: 32 * KIB },
  breadcrumb: { maxEntries: LIMITS.BREADCRUMB_RING, maxBytes: 64 * KIB },
  state: { maxEntries: 20, maxBytes: 8 * KIB },
  console: { maxEntries: 20, maxBytes: 16 * KIB },
  interaction: { maxEntries: 30, maxBytes: 16 * KIB },
};

/**
 * Defaults for servers (`ringScope: 'trace'`): the recorder is shared by every request in the
 * process and an error takes only its own trace, so the request-scoped classes are larger.
 */
export const SERVER_RECORDER_BUDGETS: RecorderBudgets = {
  navigation: { maxEntries: 30, maxBytes: 16 * KIB },
  network: { maxEntries: 200, maxBytes: 128 * KIB },
  operation: { maxEntries: 200, maxBytes: 128 * KIB },
  // A request makes many calls and many requests are in flight: the largest class on a server.
  dependency: { maxEntries: 400, maxBytes: 256 * KIB },
  breadcrumb: { maxEntries: 200, maxBytes: 128 * KIB },
  state: { maxEntries: 20, maxBytes: 8 * KIB },
  console: { maxEntries: 50, maxBytes: 32 * KIB },
  interaction: { maxEntries: 30, maxBytes: 16 * KIB },
};

/** An entry larger than this is scrubbed (which bounds its strings) before it is held. */
export const RECORDER_EAGER_SCRUB_BYTES = 16 * KIB;
/** Fixed part of an entry's size estimate: ids, timestamps and field names of the event envelope. */
const ENVELOPE_BYTES = 320;
/** Traces whose evictions are remembered for the `trace` scope. */
const MAX_TRACKED_TRACES = 2048;

export interface RecorderOptions {
  /** Default true. `false` holds nothing: sampled-out telemetry is dropped and breadcrumbs are no-ops. */
  enabled?: boolean;
  /** Cap on entries across all classes. Default: the sum of the class budgets. */
  maxEntries?: number;
  /** Per-class overrides of the platform defaults. `maxEntries: 0` switches a class off. */
  classes?: Partial<Record<RecorderClass, Partial<RecorderBudget>>>;
  /**
   * Record `console.error` / `console.warn` calls (class `console`). Off by default: console
   * output is free text and often holds what an application would not send on purpose.
   */
  console?: boolean | readonly ('error' | 'warn')[];
  /** Where the recorder is mirrored so it survives the process (mobile). Platform packages set it. */
  store?: RecorderStore;
  /** Upper bound in ms between recording an entry and its write to `store`. Default 1000. */
  persistIntervalMs?: number;
  /** Entries waiting for the store that force a write before the interval ends. Default 32. */
  persistBatch?: number;
}

/* ------------------------------------------------------------------ store */

/** One recorder entry as written to a store: already scrubbed. */
export interface PersistedRecorderEntry {
  seq: number;
  cls: RecorderClass;
  bytes: number;
  event: ArgusEvent;
}

/** Small per-run state that must describe the run at the moment it died. */
export interface RecorderHead {
  /** Flag evaluations in effect (already bounded and scrubbed). */
  flags?: { [key: string]: string | number | boolean };
  /** Entries evicted per class since the last flush. */
  evicted?: Partial<Record<RecorderClass, number>>;
  /** Wall-clock ms of this write. */
  updated_at: number;
}

export interface PersistedRecorderRun {
  run: string;
  head?: RecorderHead;
  /** Any order; the reader sorts by `seq`. */
  entries: PersistedRecorderEntry[];
}

/**
 * Crash-safe mirror of the recorder, keyed by run (mobile: the native `process_run_id`). The
 * recorder calls `write` with batches — never once per entry — and only with scrubbed entries.
 * Every method may throw or reject: persistence is then switched off for the run and health says
 * so; recording in memory continues.
 */
export interface RecorderStore {
  /** Reported in health as `recorder_store`. */
  readonly kind: string;
  write(run: string, batch: { put?: PersistedRecorderEntry[]; remove?: number[]; head?: RecorderHead }): void | Promise<void>;
  /** Runs present in the store, in any order. */
  list(): string[] | Promise<string[]>;
  read(run: string): PersistedRecorderRun | undefined | Promise<PersistedRecorderRun | undefined>;
  delete(run: string): void | Promise<void>;
}

/* --------------------------------------------------------------- snapshot */

const MAX_ARRAY_LEN = 64;
/** Keys copied per object: four times what the scrubber keeps, so its own limit decides. */
const MAX_SNAPSHOT_KEYS = 4 * LIMITS.MAX_ATTRIBUTE_KEYS;

interface Walk {
  bytes: number;
  seen: Set<object>;
}

function snapshotAny(value: unknown, depth: number, w: Walk): unknown {
  switch (typeof value) {
    case 'string':
      w.bytes += value.length + 2;
      return value;
    case 'number':
      w.bytes += 8;
      return value;
    case 'boolean':
      w.bytes += 5;
      return value;
    case 'bigint':
      w.bytes += 20;
      return value;
    case 'undefined':
    case 'function':
    case 'symbol':
      return undefined;
  }
  if (value === null) {
    w.bytes += 4;
    return null;
  }
  const obj = value as object;
  if (obj instanceof Date) {
    w.bytes += 26;
    return new Date(obj.getTime());
  }
  if (obj instanceof Error) {
    const text = `${obj.name}: ${obj.message}`;
    w.bytes += text.length + 2;
    return text;
  }
  // The same markers the scrubber would put there, placed now so the copy is bounded.
  if (depth >= LIMITS.MAX_ATTRIBUTE_DEPTH - 1) {
    w.bytes += TRUNCATED.length + 2;
    return TRUNCATED;
  }
  if (w.seen.has(obj)) {
    w.bytes += 12;
    return '[circular]';
  }
  w.seen.add(obj);
  try {
    if (Array.isArray(obj)) {
      const n = Math.min(obj.length, MAX_ARRAY_LEN);
      const out: unknown[] = new Array(n);
      w.bytes += 2 + n;
      for (let i = 0; i < n; i++) out[i] = snapshotAny(obj[i], depth + 1, w);
      return out;
    }
    return snapshotObject(obj as Record<string, unknown>, depth + 1, w);
  } finally {
    w.seen.delete(obj);
  }
}

function snapshotObject(obj: Record<string, unknown>, depth: number, w: Walk): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  w.bytes += 2;
  let keys: string[];
  try {
    keys = Object.keys(obj);
  } catch {
    return out;
  }
  let count = 0;
  for (const key of keys) {
    if (count >= MAX_SNAPSHOT_KEYS) break;
    if (key.length > LIMITS.MAX_ATTRIBUTE_KEY_CHARS) continue;
    let raw: unknown;
    try {
      raw = obj[key];
    } catch {
      continue; // throwing getter
    }
    const t = typeof raw;
    if (t === 'undefined' || t === 'function' || t === 'symbol') continue;
    out[key] = snapshotAny(raw, depth, w);
    w.bytes += key.length + 4;
    count++;
  }
  return out;
}

/**
 * Bounded structural copy of an attribute object plus an estimate of its serialized size, in one
 * walk and without running a pattern: strings are shared (they are immutable), containers are
 * copied, getters are read once. What the scrubber later makes of the copy is what it would have
 * made of the original at this moment.
 */
export function snapshotAttributes(attrs: unknown): { value: Record<string, unknown>; bytes: number } {
  const w: Walk = { bytes: 0, seen: new Set() };
  if (attrs === null || typeof attrs !== 'object' || Array.isArray(attrs)) return { value: {}, bytes: 2 };
  const value = snapshotObject(attrs as Record<string, unknown>, 1, w);
  return { value, bytes: w.bytes };
}

/** Size estimate of an entry whose attribute tree is estimated at `attributeBytes`. */
export function estimateEntryBytes(event: Pick<ArgusEvent, 'name'>, attributeBytes: number): number {
  return ENVELOPE_BYTES + (event.name ? event.name.length : 0) + attributeBytes;
}

/* --------------------------------------------------------------- recorder */

export interface RecorderEntry {
  /** Creation order across all classes. */
  readonly seq: number;
  readonly cls: RecorderClass;
  /** Estimated serialized size (exact once `scrubbed`). */
  bytes: number;
  /** Wall-clock ms of the recorded moment. */
  readonly at: number;
  /** Held back by sampling: evicting it is a `sampled_out` drop. A breadcrumb was never owed to the server. */
  readonly telemetry: boolean;
  /** Unscrubbed until `scrubbed`; only client.ts' `materialize` may let it out. */
  event: ArgusEvent;
  scrubbed: boolean;
  /** Already written to the store (so a removal has to be written too). */
  stored: boolean;
}

export interface RecorderClassStats {
  count: number;
  bytes: number;
  /** Entries of this class evicted since the last flush (scope `trace`: of this trace). */
  evicted: number;
}

/** What a flushed recorder says about itself; travels as `recorder` on the error event (wire-v1 §3.1). */
export interface RecorderMeta {
  /** Time between the oldest flushed entry and the error, in ms. */
  window_ms: number;
  scope: 'process' | 'trace';
  /** Only classes that held or evicted something. */
  classes: Partial<Record<RecorderClass, RecorderClassStats>>;
  /** `false` when evictions of this trace can no longer be told apart (too many concurrent traces). */
  evicted_exact?: boolean;
  /** The entries were read back from the store after the run died (crash events). */
  recovered?: boolean;
}

export interface RecorderSnapshot {
  enabled: boolean;
  entries: number;
  bytes: number;
  maxEntries: number;
  classes: Record<RecorderClass, RecorderClassStats & RecorderBudget>;
}

type Counts = Partial<Record<RecorderClass, number>>;

export function resolveBudgets(base: RecorderBudgets, options: RecorderOptions | undefined, legacyRingSize: number | undefined): { budgets: RecorderBudgets; maxEntries: number } {
  const budgets = {} as RecorderBudgets;
  const whole = (n: unknown, fallback: number): number => (typeof n === 'number' && Number.isFinite(n) ? Math.max(0, Math.floor(n)) : fallback);
  const disabled = options?.enabled === false;
  for (const cls of RECORDER_CLASSES) {
    let b: RecorderBudget = { ...base[cls] };
    if (legacyRingSize !== undefined) {
      // `ringSize` was one ring for everything: any class may fill it, and it still caps the total.
      b = { maxEntries: legacyRingSize, maxBytes: Math.max(b.maxBytes, Math.ceil((b.maxBytes * legacyRingSize) / Math.max(1, b.maxEntries))) };
    }
    const over = options?.classes?.[cls];
    if (over) b = { maxEntries: whole(over.maxEntries, b.maxEntries), maxBytes: whole(over.maxBytes, b.maxBytes) };
    if (disabled) b = { maxEntries: 0, maxBytes: 0 };
    budgets[cls] = b;
  }
  let sum = 0;
  for (const cls of RECORDER_CLASSES) sum += budgets[cls].maxEntries;
  const maxEntries = Math.min(sum, whole(options?.maxEntries, legacyRingSize ?? sum));
  return { budgets, maxEntries };
}

/** Over the total cap, the class that gives way first: the chattiest, then the least telling. */
const EVICTION_ORDER: readonly RecorderClass[] = ['console', 'dependency', 'network', 'interaction', 'breadcrumb', 'operation', 'navigation', 'state'];

/**
 * A key step is a failure: an `outcome` of `error` / `timeout`, a span with status `error`, a
 * level `error` / `fatal`, or an HTTP status of 500 or more. It is evicted after the ordinary
 * entries of its class. A console line is never one: `console.error` output is noise this
 * ordering exists to shed.
 */
function isKeyStep(e: ArgusEvent): boolean {
  if (e.outcome === 'error' || e.outcome === 'timeout' || e.level === 'error' || e.level === 'fatal' || e.span?.status === 'error') return true;
  const status = e.attributes?.status_code;
  return typeof status === 'number' && status >= 500;
}

function keyEntry(e: RecorderEntry): boolean {
  return e.cls !== 'console' && isKeyStep(e.event);
}

/** The data structure. No clock, no scrubber, no I/O: client.ts owns those. */
export class FlightRecorder {
  readonly budgets: RecorderBudgets;
  readonly maxEntries: number;
  private readonly rings: Record<RecorderClass, RecorderEntry[]>;
  private readonly bytes: Record<RecorderClass, number>;
  /** Key steps held per class: with none (the usual case) the oldest entry goes, without a scan. */
  private readonly keys: Record<RecorderClass, number>;
  private evicted: Counts = {};
  /** Scope `trace`: evictions per trace (`''` = entries without a trace). */
  private readonly evictedByTrace = new Map<string, Counts>();
  private traceAccountingLost = false;
  private seq = 0;
  private total = 0;

  constructor(budgets: RecorderBudgets, maxEntries: number, private readonly scope: 'process' | 'trace') {
    this.budgets = budgets;
    this.maxEntries = maxEntries;
    this.rings = {} as Record<RecorderClass, RecorderEntry[]>;
    this.bytes = {} as Record<RecorderClass, number>;
    this.keys = {} as Record<RecorderClass, number>;
    for (const cls of RECORDER_CLASSES) {
      this.rings[cls] = [];
      this.bytes[cls] = 0;
      this.keys[cls] = 0;
    }
  }

  get size(): number {
    return this.total;
  }

  get enabled(): boolean {
    return this.maxEntries > 0;
  }

  /** Whether an entry of this class and size can be held at all. */
  accepts(cls: RecorderClass, bytes: number): boolean {
    const b = this.budgets[cls];
    return this.maxEntries > 0 && b.maxEntries > 0 && bytes <= b.maxBytes;
  }

  nextSeq(): number {
    return ++this.seq;
  }

  /**
   * Adds an entry and returns what had to leave for it. Within a class the oldest entry that is not
   * a key step leaves first (the oldest one when all are); over the total cap the chatty classes
   * give way first (`EVICTION_ORDER`), so a flood of console lines or polls cannot push out the
   * last navigation, a state mark or the failed request.
   */
  add(entry: RecorderEntry): RecorderEntry[] {
    const out: RecorderEntry[] = [];
    if (!this.accepts(entry.cls, entry.bytes)) {
      this.countEviction(entry);
      out.push(entry);
      return out;
    }
    const ring = this.rings[entry.cls];
    const budget = this.budgets[entry.cls];
    ring.push(entry);
    this.bytes[entry.cls] += entry.bytes;
    if (keyEntry(entry)) this.keys[entry.cls]++;
    this.total++;
    while (ring.length > budget.maxEntries || this.bytes[entry.cls] > budget.maxBytes) out.push(this.evictFrom(entry.cls, Math.max(0, this.ordinary(entry.cls))));
    while (this.total > this.maxEntries) {
      let cls: RecorderClass | undefined;
      let at = -1;
      for (const c of EVICTION_ORDER) {
        if (this.rings[c].length === 0) continue;
        cls ??= c; // the first non-empty class, should every class hold only key steps
        at = this.ordinary(c);
        if (at >= 0) {
          cls = c;
          break;
        }
      }
      if (cls === undefined) break;
      out.push(this.evictFrom(cls, Math.max(0, at)));
    }
    return out;
  }

  /** Index of the oldest entry of a class that is not a key step; -1 when there is none. */
  private ordinary(cls: RecorderClass): number {
    const ring = this.rings[cls];
    if (this.keys[cls] === 0) return ring.length > 0 ? 0 : -1;
    if (this.keys[cls] >= ring.length) return -1;
    return ring.findIndex((e) => !keyEntry(e));
  }

  private evictFrom(cls: RecorderClass, index: number): RecorderEntry {
    const gone = this.rings[cls].splice(index, 1)[0]!;
    this.bytes[cls] -= gone.bytes;
    if (keyEntry(gone)) this.keys[cls]--;
    this.total--;
    this.countEviction(gone);
    return gone;
  }

  private countEviction(entry: RecorderEntry): void {
    this.evicted[entry.cls] = (this.evicted[entry.cls] ?? 0) + 1;
    if (this.scope !== 'trace') return;
    const key = entry.event.trace_id ?? '';
    let counts = this.evictedByTrace.get(key);
    if (!counts) {
      if (this.evictedByTrace.size >= MAX_TRACKED_TRACES) {
        // Forget the trace remembered longest; from now on a count for it would be a guess.
        const first = this.evictedByTrace.keys().next().value as string;
        this.evictedByTrace.delete(first);
        this.traceAccountingLost = true;
      }
      counts = {};
      this.evictedByTrace.set(key, counts);
    }
    counts[entry.cls] = (counts[entry.cls] ?? 0) + 1;
  }

  /** The size of an entry changed (it was scrubbed in place). */
  resize(entry: RecorderEntry, bytes: number): void {
    this.bytes[entry.cls] += bytes - entry.bytes;
    entry.bytes = bytes;
  }

  /**
   * Takes what an error flushes — everything (`process`), or the entries of `traceId` and those
   * without a trace (`trace`) — in creation order, with the account of it. `only`: just that class,
   * its evictions left for the next error's account.
   */
  take(traceId: string | undefined, errorAtMs: number, only?: RecorderClass): { entries: RecorderEntry[]; meta: RecorderMeta } {
    const entries: RecorderEntry[] = [];
    const classes: Partial<Record<RecorderClass, RecorderClassStats>> = {};
    const stat = (cls: RecorderClass): RecorderClassStats => (classes[cls] ??= { count: 0, bytes: 0, evicted: 0 });
    for (const cls of only ? [only] : RECORDER_CLASSES) {
      const ring = this.rings[cls];
      if (ring.length === 0) continue;
      if (this.scope === 'trace') {
        const keep: RecorderEntry[] = [];
        for (const e of ring) {
          if (e.event.trace_id === undefined || e.event.trace_id === traceId) {
            entries.push(e);
            const s = stat(cls);
            s.count++;
            s.bytes += e.bytes;
            this.bytes[cls] -= e.bytes;
            this.total--;
          } else keep.push(e);
        }
        this.rings[cls] = keep;
        this.keys[cls] = keep.filter(keyEntry).length;
      } else {
        const s = stat(cls);
        s.count = ring.length;
        s.bytes = this.bytes[cls];
        for (const e of ring) entries.push(e);
        this.total -= ring.length;
        this.rings[cls] = [];
        this.bytes[cls] = 0;
        this.keys[cls] = 0;
      }
    }
    entries.sort((a, b) => a.seq - b.seq);
    const meta: RecorderMeta = { window_ms: 0, scope: this.scope, classes };
    if (only) return { entries, meta };
    if (this.scope === 'trace') {
      for (const key of traceId === undefined ? [''] : ['', traceId]) {
        const counts = this.evictedByTrace.get(key);
        if (!counts) continue;
        for (const cls of RECORDER_CLASSES) if (counts[cls]) stat(cls).evicted += counts[cls]!;
        this.evictedByTrace.delete(key);
      }
      if (this.traceAccountingLost) meta.evicted_exact = false;
    } else {
      for (const cls of RECORDER_CLASSES) if (this.evicted[cls]) stat(cls).evicted = this.evicted[cls]!;
      this.evicted = {};
    }
    const oldest = entries[0];
    if (oldest) meta.window_ms = Math.max(0, Math.round(errorAtMs - oldest.at));
    return { entries, meta };
  }

  /** Evictions since the last flush, for the store's head. */
  evictedCounts(): Counts {
    return { ...this.evicted };
  }

  /** Every entry in creation order, without removing anything. */
  entries(): RecorderEntry[] {
    const all: RecorderEntry[] = [];
    for (const cls of RECORDER_CLASSES) for (const e of this.rings[cls]) all.push(e);
    return all.sort((a, b) => a.seq - b.seq);
  }

  /** Logout: nothing of the previous user may be flushed by a later error. */
  clear(): RecorderEntry[] {
    const all = this.entries();
    for (const cls of RECORDER_CLASSES) {
      this.rings[cls] = [];
      this.bytes[cls] = 0;
      this.keys[cls] = 0;
    }
    this.total = 0;
    this.evicted = {};
    this.evictedByTrace.clear();
    return all;
  }

  snapshot(): RecorderSnapshot {
    const classes = {} as RecorderSnapshot['classes'];
    let bytes = 0;
    for (const cls of RECORDER_CLASSES) {
      classes[cls] = { count: this.rings[cls].length, bytes: this.bytes[cls], evicted: this.evicted[cls] ?? 0, ...this.budgets[cls] };
      bytes += this.bytes[cls];
    }
    return { enabled: this.enabled, entries: this.total, bytes, maxEntries: this.maxEntries, classes };
  }
}

/** Class of an event that sampling holds back. `session` and `health` are never held. */
export function classOfEvent(kind: ArgusEvent['kind']): RecorderClass {
  switch (kind) {
    case 'navigation':
    case 'lifecycle':
      return 'navigation';
    case 'network':
      return 'network';
    default:
      return 'operation';
  }
}

/** Metadata for entries read back from a store (the recorder of a run that died). */
export function recoveredMeta(run: PersistedRecorderRun, crashAtMs: number): RecorderMeta {
  const classes: Partial<Record<RecorderClass, RecorderClassStats>> = {};
  let oldest = Number.POSITIVE_INFINITY;
  for (const e of run.entries) {
    if (!RECORDER_CLASSES.includes(e.cls)) continue;
    const s = (classes[e.cls] ??= { count: 0, bytes: 0, evicted: 0 });
    s.count++;
    s.bytes += Number.isFinite(e.bytes) ? Math.max(0, Math.round(e.bytes)) : 0;
    const at = Date.parse(e.event.occurred_at);
    if (Number.isFinite(at) && at < oldest) oldest = at;
  }
  const evicted = run.head?.evicted;
  if (evicted && typeof evicted === 'object') {
    for (const cls of RECORDER_CLASSES) {
      const n = evicted[cls];
      if (typeof n === 'number' && Number.isFinite(n) && n > 0) (classes[cls] ??= { count: 0, bytes: 0, evicted: 0 }).evicted = Math.floor(n);
    }
  }
  return { window_ms: Number.isFinite(oldest) ? Math.max(0, Math.round(crashAtMs - oldest)) : 0, scope: 'process', classes, recovered: true };
}

/* ---------------------------------------------------------------- console */

export interface ConsoleLike {
  error?: (...args: unknown[]) => void;
  warn?: (...args: unknown[]) => void;
}

const MAX_CONSOLE_CHARS = 1024;

/** One line for a console call: primitives and errors as text, objects by their type only. */
export function formatConsoleArgs(args: readonly unknown[]): string {
  let out = '';
  for (let i = 0; i < args.length && out.length < MAX_CONSOLE_CHARS; i++) {
    const a = args[i];
    let part: string;
    if (typeof a === 'string') part = a;
    else if (a instanceof Error) part = `${a.name}: ${a.message}`;
    else if (a === null || typeof a !== 'object') part = typeof a === 'symbol' || typeof a === 'function' ? `[${typeof a}]` : String(a);
    else part = Array.isArray(a) ? `[array(${a.length})]` : '[object]';
    out += i === 0 ? part : ` ${part}`;
  }
  return out.length > MAX_CONSOLE_CHARS ? out.slice(0, MAX_CONSOLE_CHARS) : out;
}

/**
 * Wraps `console.error` / `console.warn` so each call is also recorded (class `console`). The
 * original is always called, with the original arguments, and a failure of the recorder never
 * reaches the caller. Returns the function that puts the originals back.
 */
export function captureConsole(target: ConsoleLike, levels: readonly ('error' | 'warn')[], record: (level: 'error' | 'warn', message: string) => void): () => void {
  const restore: (() => void)[] = [];
  for (const level of levels) {
    const original = target[level];
    if (typeof original !== 'function') continue;
    let busy = false;
    const wrapped = function (this: unknown, ...args: unknown[]): void {
      if (!busy) {
        busy = true; // the recorder must not record what it logs itself
        try {
          record(level, formatConsoleArgs(args));
        } catch {
          /* never break the application's logging */
        } finally {
          busy = false;
        }
      }
      original.apply(this, args);
    };
    target[level] = wrapped;
    restore.push(() => {
      if (target[level] === wrapped) target[level] = original;
    });
  }
  return () => {
    for (const r of restore) r();
  };
}
