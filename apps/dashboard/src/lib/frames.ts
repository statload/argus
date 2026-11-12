import type { DerivedException, DerivedFrame, FrameStatus, RawFrame, SymbolicationStatus } from '../api/types';

// ---- how much a stack can be trusted ----------------------------------------------------------

/**
 * `source`     every in-app frame is a real source location proven by an uploaded artifact
 * `premapped`  the runtime mapped the frames itself; not verified against artifacts
 * `partial`    a mix; each frame says which
 * `raw`        frames are generated/obfuscated/address locations, NOT source lines
 * `pending`    not processed yet
 * `none`       nothing to symbolicate
 */
export type StackTrust = 'source' | 'premapped' | 'partial' | 'raw' | 'pending' | 'none';

export interface StackSummary {
  trust: StackTrust;
  /** Short state name, always shown as text next to any colour. */
  label: string;
  explanation: string;
  total: number;
  inApp: number;
  resolved: number;
  /** Frames whose location is raw (missing / invalid artifact, or no mapping). */
  unresolved: number;
}

const RAW_FRAME: ReadonlySet<FrameStatus> = new Set<FrameStatus>(['missing_artifact', 'invalid_artifact', 'unmapped']);

/** True when the frame's file/line/function are what the device reported, not source. */
export function isRawLocation(frame: DerivedFrame): boolean {
  return RAW_FRAME.has(frame.status);
}

export const FRAME_STATUS_LABEL: Record<FrameStatus, string> = {
  symbolicated: 'source',
  missing_artifact: 'raw, artifact missing',
  invalid_artifact: 'raw, artifact invalid',
  unmapped: 'raw, no mapping',
  not_applicable: 'as reported',
};

export const FRAME_STATUS_HELP: Record<FrameStatus, string> = {
  symbolicated: 'Resolved to a source location with the exact build artifact.',
  missing_artifact: 'The artifact for this frame was not uploaded. This is the generated location, not a source line.',
  invalid_artifact: 'An artifact matched but failed validation. This is the generated location, not a source line.',
  unmapped: 'The artifact is valid but has no mapping for this location. This is the generated location.',
  not_applicable: 'Nothing to resolve for this frame; shown as the runtime reported it.',
};

export const SYMBOLICATION_LABEL: Record<SymbolicationStatus, string> = {
  pending: 'Pending',
  not_applicable: 'Not applicable',
  symbolicated: 'Symbolicated',
  partial: 'Partial',
  missing_artifact: 'Missing artifact',
  invalid_artifact: 'Invalid artifact',
  unsupported: 'Unsupported',
  premapped: 'Premapped',
  failed: 'Failed',
};

export const SYMBOLICATION_HELP: Record<SymbolicationStatus, string> = {
  pending: 'Not processed yet.',
  not_applicable: 'Nothing to symbolicate.',
  symbolicated: 'Every in-app frame resolved with an exact artifact.',
  partial: 'Some frames resolved; each frame says which.',
  missing_artifact: 'Required artifact not uploaded or not ready. Reprocessed when it arrives.',
  invalid_artifact: 'Artifact found but unusable or mismatching. Never yields source lines.',
  unsupported: 'Report or mapping format not supported.',
  premapped: 'The runtime already applied source maps; not mapped again or verified.',
  failed: 'Processing error.',
};

/** Order used whenever a symbolication mix is drawn, so colours and positions never shuffle. */
export const SYMBOLICATION_ORDER: SymbolicationStatus[] = [
  'symbolicated', 'premapped', 'not_applicable', 'partial', 'pending', 'missing_artifact', 'invalid_artifact', 'unsupported', 'failed',
];

export type Tone = 'good' | 'info' | 'neutral' | 'warn' | 'bad';

export function symbolicationTone(status: SymbolicationStatus): Tone {
  switch (status) {
    case 'symbolicated': return 'good';
    case 'premapped': return 'info';
    case 'not_applicable': return 'neutral';
    case 'partial':
    case 'pending': return 'warn';
    default: return 'bad';
  }
}

export function summarizeStack(status: SymbolicationStatus, exceptions: DerivedException[] | undefined): StackSummary {
  const frames = (exceptions ?? []).flatMap((e) => e.frames ?? []);
  const total = frames.length;
  const inApp = frames.filter((f) => f.in_app).length;
  const resolved = frames.filter((f) => f.status === 'symbolicated').length;
  const unresolved = frames.filter(isRawLocation).length;
  const rawInApp = frames.filter((f) => f.in_app && isRawLocation(f)).length;
  const base = { total, inApp, resolved, unresolved };

  // The per-frame facts win over the event-level label: a stack is only "source" when no in-app
  // frame is raw, whatever the status string claims.
  let effective = status;
  if (status === 'symbolicated' && rawInApp > 0) effective = 'partial';

  switch (effective) {
    case 'symbolicated':
      return {
        ...base, trust: 'source', label: 'Symbolicated',
        explanation: unresolved > 0
          ? `Every in-app frame is a source location. ${unresolved} library or system ${unresolved === 1 ? 'frame is' : 'frames are'} still raw.`
          : 'Every in-app frame is a source location resolved with the exact build artifact.',
      };
    case 'premapped':
      return { ...base, trust: 'premapped', label: 'Mapped by the runtime', explanation: 'The runtime applied source maps before sending. Locations were not verified against uploaded artifacts.' };
    case 'partial':
      return {
        ...base, trust: 'partial', label: 'Partially symbolicated',
        explanation: `${resolved} of ${total} frames are source locations. The rest are raw generated locations; each frame is labelled.`,
      };
    case 'missing_artifact':
      return { ...base, trust: 'raw', label: 'Not symbolicated', explanation: 'The exact build artifact is missing. These are raw generated or obfuscated locations, not source lines. The event is reprocessed when the artifact is uploaded.' };
    case 'invalid_artifact':
      return { ...base, trust: 'raw', label: 'Not symbolicated', explanation: 'An artifact matched by identity but failed validation. These are raw locations, not source lines.' };
    case 'unsupported':
      return { ...base, trust: 'raw', label: 'Not symbolicated', explanation: 'The report or mapping format is not supported by this server version. Frames are shown as reported.' };
    case 'failed':
      return { ...base, trust: 'raw', label: 'Not symbolicated', explanation: 'Processing failed. Frames are shown as reported, not as source lines.' };
    case 'pending':
      return { ...base, trust: 'pending', label: 'Not processed yet', explanation: 'Symbolication has not run for this event. Frames, if any, are raw.' };
    default:
      return { ...base, trust: 'none', label: 'No symbolication needed', explanation: 'There is nothing to symbolicate for this event.' };
  }
}

// ---- grouping / collapsing --------------------------------------------------------------------

export interface IndexedFrame {
  frame: DerivedFrame;
  /** Position in the exception's frame list; 0 is the top of the stack. */
  index: number;
}

export type StackItem =
  | ({ kind: 'frame' } & IndexedFrame)
  | { kind: 'collapsed'; frames: IndexedFrame[]; label: string; key: string };

/** Runs of library/system frames shorter than this stay visible (dimmed) instead of folding. */
export const MIN_COLLAPSE_RUN = 2;

function packageOf(frame: DerivedFrame): string | null {
  if (frame.raw?.package) return frame.raw.package;
  const mod = frame.module ?? frame.raw?.module;
  if (mod) {
    const parts = mod.split('.');
    return parts.length > 2 ? parts.slice(0, 2).join('.') : mod;
  }
  const file = frame.file ?? frame.raw?.file;
  if (file) {
    const m = /node_modules\/((?:@[^/]+\/)?[^/]+)/.exec(file);
    if (m) return m[1] ?? null;
    if (file.startsWith('node:')) return 'node';
  }
  return null;
}

function runLabel(run: IndexedFrame[]): string {
  const names: string[] = [];
  for (const { frame } of run) {
    const name = packageOf(frame);
    if (name && !names.includes(name)) names.push(name);
  }
  const count = `${run.length} library or system ${run.length === 1 ? 'frame' : 'frames'}`;
  if (names.length === 0) return count;
  const shown = names.slice(0, 3).join(', ');
  return `${count} (${shown}${names.length > 3 ? ', …' : ''})`;
}

/**
 * Turns a frame list into what the stack view renders: in-app frames stay, consecutive runs of
 * non-app frames fold into one expandable row. A stack with no in-app frame at all is left fully
 * expanded: there is nothing to emphasise, and hiding everything would hide the stack.
 */
export function groupFrames(frames: DerivedFrame[], minRun: number = MIN_COLLAPSE_RUN): StackItem[] {
  const indexed: IndexedFrame[] = frames.map((frame, index) => ({ frame, index }));
  if (!frames.some((f) => f.in_app)) return indexed.map((f) => ({ kind: 'frame', ...f }));

  const items: StackItem[] = [];
  let run: IndexedFrame[] = [];
  const flush = () => {
    if (run.length === 0) return;
    if (run.length >= minRun) {
      items.push({ kind: 'collapsed', frames: run, label: runLabel(run), key: `run-${run[0]!.index}` });
    } else {
      for (const f of run) items.push({ kind: 'frame', ...f });
    }
    run = [];
  };
  for (const f of indexed) {
    if (f.frame.in_app) {
      flush();
      items.push({ kind: 'frame', ...f });
    } else {
      run.push(f);
    }
  }
  flush();
  return items;
}

// ---- display helpers --------------------------------------------------------------------------

export interface FrameLocation {
  fn: string;
  file: string | null;
  line: number | null;
  column: number | null;
  /** Native-only: `0x…` when there is no file. */
  address: string | null;
}

function basename(path: string): string {
  const clean = path.split(/[?#]/)[0] ?? path;
  const i = clean.lastIndexOf('/');
  return i >= 0 && i < clean.length - 1 ? clean.slice(i + 1) : clean;
}

export function rawLocation(raw: RawFrame | undefined): FrameLocation {
  const r = raw ?? {};
  const fn = r.function ? (r.module ? `${r.module}.${r.function}` : r.function) : r.module ?? '';
  return {
    fn: fn || (r.instruction_addr ? '' : '<anonymous>'),
    file: r.file ?? r.package ?? null,
    line: r.line ?? null,
    column: r.column ?? null,
    address: r.instruction_addr ?? null,
  };
}

export function derivedLocation(frame: DerivedFrame): FrameLocation {
  const fn = frame.function ? (frame.module ? `${frame.module}.${frame.function}` : frame.function) : frame.module ?? '';
  return {
    fn: fn || (frame.raw?.instruction_addr && !frame.file ? '' : '<anonymous>'),
    file: frame.file ?? frame.raw?.package ?? null,
    line: frame.line ?? null,
    column: frame.column ?? null,
    address: !frame.file && !frame.function ? frame.raw?.instruction_addr ?? null : null,
  };
}

export function formatLocation(loc: FrameLocation, short = false): string {
  if (!loc.file) return loc.address ?? '';
  const file = short ? basename(loc.file) : loc.file;
  let out = file;
  if (loc.line !== null) out += `:${loc.line}`;
  if (loc.line !== null && loc.column !== null) out += `:${loc.column}`;
  if (loc.address && loc.line === null) out += ` ${loc.address}`;
  return out;
}

/** Whether the derived frame differs from what the device sent (so "raw frames" shows something new). */
export function differsFromRaw(frame: DerivedFrame): boolean {
  const a = derivedLocation(frame);
  const b = rawLocation(frame.raw);
  return a.fn !== b.fn || a.file !== b.file || a.line !== b.line || a.column !== b.column;
}

export function shortSha(sha: string | undefined | null): string {
  return sha ? sha.slice(0, 10) : '';
}
