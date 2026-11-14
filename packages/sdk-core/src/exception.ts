import { LIMITS, type ExceptionValue } from './wire';
import { isRequestCarrier } from './request-link';
import { parseStack, type StackParseOptions } from './stack';
import { trpcClientCall } from './trpc-client';
import { globalSingleton } from './util';

function typeName(err: object): string {
  const e = err as { name?: unknown; constructor?: { name?: unknown } };
  try {
    if (typeof e.name === 'string' && e.name) return e.name;
    if (e.constructor && typeof e.constructor.name === 'string' && e.constructor.name) return e.constructor.name;
  } catch {
    /* hostile getters */
  }
  return 'Error';
}

function describeNonError(value: unknown): { type: string; message: string } {
  switch (typeof value) {
    case 'string':
      return { type: 'NonError', message: value };
    case 'number':
    case 'boolean':
    case 'bigint':
      return { type: 'NonError', message: String(value) };
    case 'undefined':
      return { type: 'NonError', message: 'undefined' };
    case 'symbol':
      return { type: 'NonError', message: value.toString() };
    case 'function':
      return { type: 'NonError', message: `[function ${value.name || 'anonymous'}]` };
  }
  if (value === null) return { type: 'NonError', message: 'null' };
  const obj = value as Record<string, unknown>;
  try {
    if (typeof obj.message === 'string') return { type: typeName(obj), message: obj.message };
    // Only key names are recorded: values of an arbitrary thrown object are not safe to ship.
    const keys = Object.keys(obj).slice(0, 20).join(', ');
    return { type: 'NonError', message: `Non-Error object thrown with keys: ${keys}` };
  } catch {
    return { type: 'NonError', message: 'Non-Error object thrown' };
  }
}

/**
 * Rewrites what a throwable's message says before it is captured: for errors whose message is
 * built from data the scrubber cannot recognise (a driver error that quotes its statement and
 * bind parameters). Returns the new message, or undefined to leave it. Registered by server
 * integrations; process-wide, like the capture marks.
 */
export type MessageRewriter = (error: object, message: string) => string | undefined;
const rewriters = (): MessageRewriter[] => globalSingleton('messageRewriters', () => [] as MessageRewriter[]);

/** Adds a rewriter once (by identity). Returns a function that removes it. */
export function addMessageRewriter(fn: MessageRewriter): () => void {
  const list = rewriters();
  if (!list.includes(fn)) list.push(fn);
  return () => {
    const i = list.indexOf(fn);
    if (i >= 0) list.splice(i, 1);
  };
}

function rewritten(error: object, message: string): string {
  const call = trpcClientCall(error);
  if (call) return call.message;
  for (const fn of rewriters()) {
    try {
      const out = fn(error, message);
      if (typeof out === 'string') return out;
    } catch {
      /* a failing rewriter leaves the message to the scrubber */
    }
  }
  return message;
}

function isErrorLike(v: unknown): v is { name?: unknown; message?: unknown; stack?: unknown; cause?: unknown } {
  if (v === null || typeof v !== 'object') return false;
  if (v instanceof Error) return true;
  const o = v as Record<string, unknown>;
  try {
    return typeof o.message === 'string' && (typeof o.stack === 'string' || typeof o.name === 'string');
  } catch {
    return false;
  }
}

interface Link {
  error: object | undefined;
  type: string;
  message: string;
  stack: string | undefined;
}

const replaceAll = (s: string, from: string, to: string): string => s.split(from).join(to);

/**
 * Error → `exception.values[]`: values[0] is the thrown value, then the `cause` chain
 * (bounded, cycle-safe). Non-Error throwables are normalised and never throw.
 *
 * Rewritten messages hold along the whole chain: the chain is rewritten from its innermost
 * cause outwards, and a wrapper whose message (or raw stack) repeats a cause's original message —
 * tRPC's `TRPCError` copies its cause's message and stack — gets the cause's rewritten text in
 * its place before its own rewriters run.
 */
export function normalizeException(thrown: unknown, opts: StackParseOptions = {}): ExceptionValue[] {
  const links: Link[] = [];
  const seen = new Set<unknown>();
  let current: unknown = thrown;
  let first = true;
  while (links.length < LIMITS.MAX_CAUSE_CHAIN) {
    if (!first && (current === undefined || current === null)) break;
    // `new Error('HTTP 500', { cause: response })` names the request the error came from
    // (request-link.ts); the response is not a second exception.
    if (!first && isRequestCarrier(current)) break;
    if (typeof current === 'object' && current !== null) {
      if (seen.has(current)) break;
      seen.add(current);
    }
    if (isErrorLike(current)) {
      const link: Link = { error: current, type: typeName(current), message: '', stack: undefined };
      let cause: unknown;
      try {
        link.message = typeof current.message === 'string' ? current.message : String(current.message ?? '');
        link.stack = typeof current.stack === 'string' ? current.stack : undefined;
        cause = current.cause;
      } catch {
        /* hostile getters */
      }
      links.push(link);
      current = cause;
    } else {
      const d = describeNonError(current);
      links.push({ error: typeof current === 'object' && current !== null ? current : undefined, type: d.type, message: d.message, stack: undefined });
      current = undefined;
    }
    first = false;
  }
  // Innermost first: [original, rewritten] of every cause already done.
  const done: [string, string][] = [];
  for (let i = links.length - 1; i >= 0; i--) {
    const link = links[i]!;
    const original = link.message;
    let message = original;
    let stack = link.stack;
    for (const [from, to] of done) {
      if (message.includes(from)) message = replaceAll(message, from, to);
      if (stack?.includes(from)) stack = replaceAll(stack, from, to);
    }
    if (link.error) {
      try {
        const out = rewritten(link.error, message);
        // The raw stack repeats the message in its first line.
        if (out !== message && message && stack) stack = replaceAll(stack, message, out);
        message = out;
      } catch {
        /* hostile getters */
      }
    }
    if (message !== original && original) done.push([original, message]);
    link.message = message;
    link.stack = stack;
  }
  return links.map((link) => {
    const value: ExceptionValue = { type: link.type, message: link.message };
    const stack = parseStack(link.stack, opts);
    if (stack) value.stack = stack;
    return value;
  });
}

/* --------------------------------------------------------- capture dedup */

export interface CaptureMark {
  captureId: string;
  /** The event that reported this error, once one has been emitted. */
  eventId?: string;
}

// Process-wide so that explicit capture, global handlers, boundaries and server integrations
// loaded from different bundles still agree on "already captured".
const marks = (): WeakMap<object, CaptureMark> => globalSingleton('captureMarks', () => new WeakMap<object, CaptureMark>());

function markable(v: unknown): v is object {
  return (typeof v === 'object' && v !== null) || typeof v === 'function';
}

export function getCaptureMark(thrown: unknown): CaptureMark | undefined {
  return markable(thrown) ? marks().get(thrown) : undefined;
}

/** Capture id already assigned to this throwable (or any error in its cause chain), if any. */
export function getCaptureId(thrown: unknown): string | undefined {
  return getCaptureMark(thrown)?.captureId;
}

/**
 * Associates a throwable with a capture id. All objects sharing the mark (e.g. a wrapper error
 * and its cause) are treated as one occurrence.
 */
export function markCaptured(thrown: unknown, mark: CaptureMark): void {
  if (markable(thrown)) marks().set(thrown, mark);
}

/** The throwable plus its cause chain (bounded, cycle-safe) — the set that shares one capture id. */
export function causeChain(thrown: unknown): object[] {
  const out: object[] = [];
  let cur: unknown = thrown;
  while (markable(cur) && out.length < LIMITS.MAX_CAUSE_CHAIN && !out.includes(cur)) {
    // A response given as `cause` is where the error came from, not a throwable: marking it
    // captured would swallow the next error made from the same response (a tRPC batch).
    if (out.length > 0 && isRequestCarrier(cur)) break;
    out.push(cur);
    try {
      cur = (cur as { cause?: unknown }).cause;
    } catch {
      break;
    }
  }
  return out;
}
