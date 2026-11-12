/**
 * JS stack string parser: V8/Chrome/Node, Firefox, Safari (JavaScriptCore) and Hermes
 * (incl. the bytecode `address at` form). Output frames are top-first (frames[0] = most recent call).
 */
import { LIMITS, type Stack, type StackFormat, type StackFrame } from './wire';

export interface StackParseOptions {
  /** Force the stack format (e.g. `hermes` when `globalThis.HermesInternal` exists). */
  format?: Extract<StackFormat, 'js' | 'hermes'>;
  /** Runtime already applied source maps (node --enable-source-maps). */
  premapped?: boolean;
  /** Overrides the default in-app heuristic. */
  inApp?: (frame: StackFrame) => boolean;
  /** Keep the raw stack string (scrubbed + bounded later). Default true. */
  includeRaw?: boolean;
  maxFrames?: number;
}

const RE_V8_FRAME = /^\s*at\s+/;
const RE_LOCATION = /^(.*?):(\d+)(?::(\d+))?$/;
const RE_SCHEME = /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//;
const RE_GECKO_EVAL = /^(.*?) line (\d+)(?: > (?:eval|Function))+$/;

const RE_SDK_FILE = /[\\/](?:@argus-sdk[\\/][^\\/]+|sdk-(?:core|node|browser|react-native))[\\/]dist[\\/]/;

export function defaultInApp(frame: StackFrame): boolean {
  const f = frame.file;
  if (!f) return false;
  if (f === '[native code]' || f === 'native') return false;
  if (f.startsWith('node:') || f.startsWith('internal/')) return false;
  if (f.includes('/node_modules/') || f.includes('\\node_modules\\')) return false;
  // The SDK's own frames (wrappers around user callbacks) are never the application's code,
  // also when the package is linked from a workspace instead of installed under node_modules.
  if (RE_SDK_FILE.test(f)) return false;
  return true;
}

function cleanFunction(fn: string | undefined): string | undefined {
  if (!fn) return undefined;
  let f = fn.trim();
  if (f.startsWith('async ')) f = f.slice(6).trim();
  if (!f || f === '<anonymous>' || f === 'anonymous' || f === '?') return undefined;
  return f;
}

function applyLocation(frame: StackFrame, loc: string): void {
  const m = RE_LOCATION.exec(loc);
  if (m) {
    if (m[1]) frame.file = m[1];
    frame.line = Number(m[2]);
    if (m[3] !== undefined) frame.column = Number(m[3]);
  } else if (loc && loc !== '<anonymous>' && loc !== 'unknown location') {
    frame.file = loc;
  }
}

function parseV8Line(line: string): { frame: StackFrame; hermesBytecode: boolean } | null {
  let body = line.replace(RE_V8_FRAME, '').trim();
  if (!body) return null;
  let fn: string | undefined;
  let loc: string;
  // "fn (location)" — the function part may itself contain parentheses/spaces ("new Foo", "a.<computed> [as b]").
  if (body.endsWith(')')) {
    const open = findLocationOpen(body);
    if (open > 0) {
      fn = body.slice(0, open).trim();
      loc = body.slice(open + 1, -1);
    } else if (open === 0) {
      loc = body.slice(1, -1);
    } else {
      loc = body;
    }
  } else {
    loc = body;
  }
  if (fn === undefined && loc.startsWith('async ')) loc = loc.slice(6).trim();
  let hermesBytecode = false;
  const frame: StackFrame = {};
  const name = cleanFunction(fn);
  if (name) frame.function = name;
  if (loc.startsWith('eval at ')) {
    // "eval at outer (file:1:2), <anonymous>:3:4" → attribute to the enclosing real location.
    const inner = /\(([^()]+)\)/.exec(loc);
    loc = inner ? inner[1]! : loc.slice(loc.lastIndexOf(' ') + 1);
  }
  if (loc.startsWith('address at ')) {
    hermesBytecode = true;
    loc = loc.slice('address at '.length);
  }
  if (loc === 'native' || loc === '[native code]') {
    frame.file = '[native code]';
  } else {
    applyLocation(frame, loc);
  }
  if (frame.function === undefined && frame.file === undefined) return null;
  return { frame, hermesBytecode };
}

/** Index of the "(" that opens the trailing location group, honouring nested parentheses. */
function findLocationOpen(body: string): number {
  let depth = 0;
  for (let i = body.length - 1; i >= 0; i--) {
    const c = body[i];
    if (c === ')') depth++;
    else if (c === '(') {
      depth--;
      if (depth === 0) return i === 0 || body[i - 1] === ' ' ? i : -1;
    }
  }
  return -1;
}

function parseGeckoLine(raw: string): StackFrame | null {
  const line = raw.trim();
  if (!line) return null;
  let fn: string | undefined;
  let loc = line;
  if (!RE_SCHEME.test(line)) {
    const at = line.indexOf('@');
    if (at !== -1) {
      fn = line.slice(0, at);
      loc = line.slice(at + 1);
    }
  }
  const frame: StackFrame = {};
  if (loc === '[native code]') {
    frame.file = '[native code]';
  } else {
    const m = RE_LOCATION.exec(loc);
    if (!m) return null; // not a frame (e.g. a message line)
    const ev = RE_GECKO_EVAL.exec(m[1]!);
    if (ev) {
      frame.file = ev[1]!;
      frame.line = Number(ev[2]);
    } else {
      if (m[1]) frame.file = m[1];
      frame.line = Number(m[2]);
      if (m[3] !== undefined) frame.column = Number(m[3]);
    }
  }
  // Firefox decorates names: "foo/<", "foo/bar<"; Safari uses "global code"/"module code"/"eval code".
  const name = cleanFunction(fn);
  if (name && name !== 'global code' && name !== 'module code' && name !== 'eval code') frame.function = name;
  return frame;
}

export function parseStack(stack: string | undefined | null, opts: StackParseOptions = {}): Stack | undefined {
  if (typeof stack !== 'string' || !stack) return undefined;
  const max = opts.maxFrames ?? LIMITS.MAX_FRAMES;
  // Bound the work on pathological inputs before splitting.
  const text = stack.length > 256 * 1024 ? stack.slice(0, 256 * 1024) : stack;
  const lines = text.split('\n');
  const isV8 = lines.some((l) => RE_V8_FRAME.test(l) && /(?::\d+\)?|native\)|<anonymous>\)?|\[native code\]\)?)\s*$/.test(l));
  const frames: StackFrame[] = [];
  let hermes = opts.format === 'hermes';
  for (const line of lines) {
    if (frames.length >= max) break;
    let frame: StackFrame | null = null;
    if (isV8) {
      if (!RE_V8_FRAME.test(line)) continue;
      const r = parseV8Line(line);
      if (r) {
        frame = r.frame;
        if (r.hermesBytecode) hermes = true;
      }
    } else {
      frame = parseGeckoLine(line);
    }
    if (!frame) continue;
    frame.in_app = opts.inApp ? !!opts.inApp(frame) : defaultInApp(frame);
    frames.push(frame);
  }
  const out: Stack = { format: hermes ? 'hermes' : 'js', frames };
  if (opts.premapped) out.premapped = true;
  if (opts.includeRaw !== false) out.raw = stack;
  return out;
}
