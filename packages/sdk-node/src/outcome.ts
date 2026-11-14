/**
 * Outcome expectations (docs/adr/0039): `expect` where something happened, `fulfil` where its
 * consequence is durably done; the server reports what was not fulfilled in time or was wrong.
 * One `health` event per call; never throws, a disabled SDK sends nothing.
 */
import { emit, getClient } from '@getargus/core';

export const OUTCOME_EVENT_NAME = 'argus.outcome';

/** A compared value: equal on both sides means a correct result. Numbers and decimal text compare as numbers. */
export type OutcomeValue = string | number | boolean | null | undefined;
export type OutcomeValues = Record<string, OutcomeValue>;

export interface ExpectOptions<V extends OutcomeValues = OutcomeValues, S extends string = string> {
  /** Names ONE occurrence: an order id, an invoice id — never personal data. */
  key: string | number;
  /** Deadline: milliseconds, or `'30s'`, `'2m'`, `'6h'`, `'7d'` (1 s … 7 d). */
  within: number | string;
  /** What the fulfilment must report equal (compared on the server, never stored). */
  values?: Partial<V>;
  /** The states that are a correct result (`fulfil`'s `state`). */
  states?: readonly S[];
  /** An unmet one ranks like a broken critical flow. */
  critical?: boolean;
  /** Keep the key as text on the server (scrubbed), to see it in examples. Default: a digest only. */
  showKey?: boolean;
}

export interface FulfilOptions<V extends OutcomeValues = OutcomeValues, S extends string = string> {
  key: string | number;
  values?: Partial<V>;
  state?: S;
  showKey?: boolean;
}

const UNIT: Record<string, number> = { ms: 1, s: 1e3, m: 6e4, h: 36e5, d: 864e5 };

/** `'2m'` → 120000; a number is milliseconds. `undefined` when unusable. */
export function outcomeWithinMs(within: number | string): number | undefined {
  const m = typeof within === 'string' ? /^\s*(\d+(?:\.\d+)?)\s*(ms|s|m|h|d)\s*$/.exec(within) : null;
  const ms = typeof within === 'number' ? within : m ? Number(m[1]) * UNIT[m[2]!]! : NaN;
  return Number.isFinite(ms) && ms >= 1e3 && ms <= 7 * 864e5 ? Math.round(ms) : undefined;
}

function values(v: OutcomeValues | undefined): Record<string, unknown> | undefined {
  if (!v || typeof v !== 'object') return undefined;
  const out: Record<string, unknown> = {};
  for (const [k, x] of Object.entries(v)) {
    // A decimal object (Prisma, decimal.js) as its text; anything else that is not a scalar is left out.
    const s = x !== null && typeof x === 'object' && typeof (x as { toFixed?: unknown }).toFixed === 'function' ? String(x) : x;
    if (s === null || ['string', 'number', 'boolean'].includes(typeof s)) out[k] = s;
  }
  return out;
}

function send(name: string, side: 'expect' | 'fulfil', key: unknown, attrs: Record<string, unknown>, showKey: unknown): boolean {
  try {
    if (!getClient()?.enabled || typeof name !== 'string' || (typeof key !== 'string' && typeof key !== 'number') || key === '') return false;
    const a: Record<string, unknown> = { ...attrs };
    if (showKey === true) a.show_key = true;
    // Set last: an app attribute of these names cannot change what the event is.
    Object.assign(a, { outcome: name, outcome_event: side, key });
    return emit({ kind: 'health', name: OUTCOME_EVENT_NAME, level: 'info', attributes: a }) !== undefined;
  } catch {
    return false;
  }
}

/**
 * Something happened that must be followed by `name` within `within`. Returns whether it was
 * sent (false: SDK disabled, unusable arguments). Call it after the fact is durable (after the
 * commit), not before: an expectation of something that was rolled back cannot be met.
 */
export function expectOutcome<V extends OutcomeValues = OutcomeValues, S extends string = string>(name: string, opts: ExpectOptions<V, S>): boolean {
  try {
    const ms = outcomeWithinMs(opts.within);
    if (ms === undefined) return false;
    const attrs: Record<string, unknown> = { within_ms: ms };
    const v = values(opts.values as OutcomeValues);
    if (v) attrs.values = v;
    if (Array.isArray(opts.states) && opts.states.length) attrs.states = [...opts.states];
    if (opts.critical === true) attrs.critical = true;
    return send(name, 'expect', opts.key, attrs, opts.showKey);
  } catch {
    return false;
  }
}

/**
 * `name` is durably done for `key` (after the commit, after the external API accepted). The
 * first fulfilment decides; repeats (retries, re-deliveries) are counted, never a second verdict.
 */
export function fulfilOutcome<V extends OutcomeValues = OutcomeValues, S extends string = string>(name: string, opts: FulfilOptions<V, S>): boolean {
  try {
    const attrs: Record<string, unknown> = {};
    const v = values(opts.values as OutcomeValues);
    if (v) attrs.values = v;
    if (typeof opts.state === 'string') attrs.state = opts.state;
    return send(name, 'fulfil', opts.key, attrs, opts.showKey);
  } catch {
    return false;
  }
}

export interface Outcome<V extends OutcomeValues, S extends string> {
  readonly name: string;
  expect(key: string | number, values?: Partial<V>): boolean;
  fulfil(key: string | number, values?: Partial<V>, state?: S): boolean;
}

/**
 * One expectation, typed once and shared by both sides (the tRPC procedure that expects and the
 * BullMQ job that fulfils import the same constant), so a renamed value or state is a type error.
 */
export function defineOutcome<V extends OutcomeValues = OutcomeValues, S extends string = string>(
  name: string,
  opts: { within: number | string; states?: readonly S[]; critical?: boolean; showKey?: boolean },
): Outcome<V, S> {
  return {
    name,
    expect: (key, values) => expectOutcome<V, S>(name, { ...opts, key, values }),
    fulfil: (key, values, state) => fulfilOutcome<V, S>(name, { key, values, state, showKey: opts?.showKey }),
  };
}
