import { PRIORITY, type Priority } from './adapters';
import { LIMITS, type ArgusEvent, type JsonValue } from './wire';
import { truncateChars, utf8Length } from './util';

export function priorityOf(event: Pick<ArgusEvent, 'kind' | 'level'>): Priority {
  switch (event.kind) {
    case 'crash':
      return PRIORITY.CRASH;
    case 'error':
      return PRIORITY.ERROR;
    case 'network':
    case 'navigation':
    case 'lifecycle':
    case 'health':
      return PRIORITY.LOW;
    default:
      return event.level === 'debug' ? PRIORITY.LOW : PRIORITY.NORMAL;
  }
}

export function maxBytesFor(event: Pick<ArgusEvent, 'kind'>): number {
  return event.kind === 'crash' ? LIMITS.MAX_CRASH_EVENT_BYTES : LIMITS.MAX_EVENT_BYTES;
}

const KEEP_TOP = 48;
const KEEP_BOTTOM = 16;

/**
 * Makes an event fit the serialized size limit by progressively removing the least valuable
 * parts: raw stacks → middle frames → component stack → large attribute strings → attributes.
 * Returns undefined when it cannot fit (caller counts a `too_large` drop).
 */
export function fitEvent(event: ArgusEvent, maxBytes = maxBytesFor(event)): { event: ArgusEvent; bytes: number } | undefined {
  let json: string;
  try {
    json = JSON.stringify(event);
  } catch {
    return undefined;
  }
  let bytes = utf8Length(json);
  if (bytes <= maxBytes) return { event, bytes };

  const e: ArgusEvent = JSON.parse(json) as ArgusEvent;
  const measure = (): boolean => {
    bytes = utf8Length(JSON.stringify(e));
    return bytes <= maxBytes;
  };
  const mark = (): void => {
    e.attributes = { ...(e.attributes ?? {}), argus_truncated: true };
  };
  mark();

  if (e.exception) {
    for (const v of e.exception.values) if (v.stack) delete v.stack.raw;
    if (measure()) return { event: e, bytes };
    for (const v of e.exception.values) {
      if (v.stack && v.stack.frames.length > KEEP_TOP + KEEP_BOTTOM) {
        v.stack.frames = [...v.stack.frames.slice(0, KEEP_TOP), ...v.stack.frames.slice(-KEEP_BOTTOM)];
      }
    }
    if (measure()) return { event: e, bytes };
    if (e.exception.component_stack && e.exception.component_stack.length > 1024) {
      e.exception.component_stack = truncateChars(e.exception.component_stack, 1024);
      if (measure()) return { event: e, bytes };
    }
  }
  if (e.attributes) {
    for (const limit of [512, 128]) {
      shrinkStrings(e.attributes, limit);
      if (measure()) return { event: e, bytes };
    }
    e.attributes = { argus_truncated: true };
    if (measure()) return { event: e, bytes };
  }
  if (e.exception) {
    for (const v of e.exception.values) {
      if (v.stack) v.stack.frames = v.stack.frames.slice(0, 16);
      if (v.message.length > 256) v.message = truncateChars(v.message, 256);
    }
    delete e.exception.component_stack;
    if (measure()) return { event: e, bytes };
  }
  return undefined;
}

function shrinkStrings(value: JsonValue, limit: number): void {
  if (value === null || typeof value !== 'object') return;
  if (Array.isArray(value)) {
    for (let i = 0; i < value.length; i++) {
      const v = value[i]!;
      if (typeof v === 'string') {
        if (v.length > limit) value[i] = truncateChars(v, limit) + '…';
      } else shrinkStrings(v, limit);
    }
    return;
  }
  for (const k of Object.keys(value)) {
    const v = value[k]!;
    if (typeof v === 'string') {
      if (v.length > limit) value[k] = truncateChars(v, limit) + '…';
    } else shrinkStrings(v, limit);
  }
}
