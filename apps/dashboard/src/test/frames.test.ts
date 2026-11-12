import { describe, expect, it } from 'vitest';
import type { DerivedException, DerivedFrame, FrameStatus } from '../api/types';
import { derivedLocation, differsFromRaw, formatLocation, groupFrames, isRawLocation, rawLocation, summarizeStack } from '../lib/frames';
import { api } from '../api';
import { EVENT } from '../mock/fixtures';

const f = (fn: string, inApp: boolean, status: FrameStatus = 'symbolicated', extra: Partial<DerivedFrame> = {}): DerivedFrame => ({
  function: fn, file: `${fn}.ts`, line: 1, column: 1, in_app: inApp, status, raw: { function: fn, file: `${fn}.ts`, line: 1, column: 1 }, ...extra,
});
const shape = (frames: DerivedFrame[]) => groupFrames(frames).map((i) => (i.kind === 'frame' ? i.frame.function : `[${i.frames.map((x) => x.frame.function).join(',')}]`));

describe('groupFrames', () => {
  it('keeps in-app frames and folds runs of library frames', () => {
    expect(shape([f('a', true), f('l1', false), f('l2', false), f('l3', false), f('b', true), f('l4', false), f('l5', false)])).toEqual(['a', '[l1,l2,l3]', 'b', '[l4,l5]']);
  });

  it('leaves a single library frame visible instead of folding it', () => {
    expect(shape([f('a', true), f('l1', false), f('b', true)])).toEqual(['a', 'l1', 'b']);
  });

  it('does not fold anything when the stack has no in-app frame', () => {
    expect(shape([f('l1', false), f('l2', false), f('l3', false)])).toEqual(['l1', 'l2', 'l3']);
  });

  it('folds a leading and a trailing run', () => {
    expect(shape([f('l1', false), f('l2', false), f('a', true), f('l3', false), f('l4', false)])).toEqual(['[l1,l2]', 'a', '[l3,l4]']);
  });

  it('preserves original indexes so frames keep their identity when expanded', () => {
    const items = groupFrames([f('a', true), f('l1', false), f('l2', false), f('b', true)]);
    expect(items.map((i) => (i.kind === 'frame' ? i.index : i.frames.map((x) => x.index)))).toEqual([0, [1, 2], 3]);
  });

  it('labels a fold with the count and the packages involved', () => {
    const items = groupFrames([
      f('a', true),
      f('x', false, 'symbolicated', { file: 'node_modules/react-dom/cjs/react-dom.js' }),
      f('y', false, 'symbolicated', { file: '/srv/app/node_modules/@trpc/server/dist/index.js' }),
      f('z', false, 'not_applicable', { file: 'node:internal/process/task_queues' }),
    ]);
    const fold = items[1]!;
    expect(fold.kind).toBe('collapsed');
    expect(fold.kind === 'collapsed' && fold.label).toBe('3 library or system frames (react-dom, @trpc/server, node)');
  });

  it('handles an empty stack', () => {
    expect(groupFrames([])).toEqual([]);
  });
});

describe('summarizeStack', () => {
  const exc = (frames: DerivedFrame[]): DerivedException[] => [{ type: 'E', frames }];

  it('calls a fully resolved stack source', () => {
    const s = summarizeStack('symbolicated', exc([f('a', true), f('l', false)]));
    expect(s).toMatchObject({ trust: 'source', label: 'Symbolicated', total: 2, inApp: 1, resolved: 2, unresolved: 0 });
  });

  it('never calls a missing-artifact stack anything but raw', () => {
    const s = summarizeStack('missing_artifact', exc([f('a', true, 'missing_artifact'), f('b', true, 'missing_artifact')]));
    expect(s.trust).toBe('raw');
    expect(s.label).toBe('Not symbolicated');
    expect(s.explanation).toMatch(/not source lines/);
    expect(s.unresolved).toBe(2);
  });

  it('downgrades a "symbolicated" label when an in-app frame is still raw', () => {
    const s = summarizeStack('symbolicated', exc([f('a', true), f('b', true, 'missing_artifact')]));
    expect(s.trust).toBe('partial');
    expect(s.label).toBe('Partially symbolicated');
  });

  it('keeps "source" but mentions raw library frames', () => {
    const s = summarizeStack('symbolicated', exc([f('a', true), f('sys', false, 'missing_artifact')]));
    expect(s.trust).toBe('source');
    expect(s.explanation).toMatch(/1 library or system frame is still raw/);
  });

  it.each([
    ['partial', 'partial'], ['invalid_artifact', 'raw'], ['failed', 'raw'], ['unsupported', 'raw'], ['pending', 'pending'], ['premapped', 'premapped'], ['not_applicable', 'none'],
  ] as const)('maps %s to %s', (status, trust) => {
    expect(summarizeStack(status, exc([f('a', true, 'not_applicable')])).trust).toBe(trust);
  });

  it('tolerates a missing exception list', () => {
    expect(summarizeStack('pending', undefined)).toMatchObject({ total: 0, trust: 'pending' });
  });
});

describe('frame display helpers', () => {
  it('knows which frame statuses are raw locations', () => {
    expect((['symbolicated', 'missing_artifact', 'invalid_artifact', 'unmapped', 'not_applicable'] as const).map((s) => isRawLocation(f('a', true, s)))).toEqual([false, true, true, true, false]);
  });

  it('formats js, java and native locations', () => {
    expect(formatLocation(derivedLocation(f('a', true, 'symbolicated', { file: 'src/a.ts', line: 87, column: 23 })))).toBe('src/a.ts:87:23');
    const java = derivedLocation({ module: 'com.x.Y', function: 'run', file: 'Y.kt', line: 12, in_app: true, status: 'symbolicated', raw: { module: 'a.b', function: 'c', file: 'SourceFile', line: 3 } });
    expect(java.fn).toBe('com.x.Y.run');
    expect(formatLocation(java)).toBe('Y.kt:12');
    const native = rawLocation({ instruction_addr: '0x1042a4f10', package: 'Atlas' });
    expect(native.fn).toBe('');
    expect(formatLocation(native)).toBe('Atlas 0x1042a4f10');
  });

  it('detects whether symbolication changed a frame', () => {
    expect(differsFromRaw(f('a', true))).toBe(false);
    expect(differsFromRaw(f('submitOffer', true, 'symbolicated', { raw: { function: 'x', file: 'app.js', line: 1, column: 53211 } }))).toBe(true);
  });
});

describe('fixture events through the same logic', () => {
  it('symbolicated JS error: source, with library frames folded', async () => {
    const { data } = await api.getEvent('atlas', EVENT.webError);
    expect(summarizeStack(data.symbolication_status, data.derived!.exceptions).trust).toBe('source');
    const items = groupFrames(data.derived!.exceptions[0]!.frames);
    expect(items.filter((i) => i.kind === 'collapsed')).toHaveLength(1);
    expect(items.filter((i) => i.kind === 'frame' && i.frame.in_app)).toHaveLength(3);
  });

  it('Hermes error with a missing map: raw', async () => {
    const env = await api.getEvent('atlas', EVENT.hermesError);
    const s = summarizeStack(env.data.symbolication_status, env.data.derived!.exceptions);
    expect(s).toMatchObject({ trust: 'raw', resolved: 0 });
    expect(env.warnings.some((w) => w.includes('NOT symbolicated'))).toBe(true);
    expect(env.coverage.symbolication_status).toBe('missing_artifact');
  });

  it('iOS crash: app frames are source, system frames stay raw, context is uncertain', async () => {
    const env = await api.getEvent('atlas', EVENT.iosCrash);
    const s = summarizeStack(env.data.symbolication_status, env.data.derived!.exceptions);
    expect(s.trust).toBe('source');
    expect(s.unresolved).toBe(4);
    expect(env.warnings.some((w) => w.includes('Crash context is uncertain'))).toBe(true);
  });

  it('Android R8 crash: deobfuscated names differ from the raw frames', async () => {
    const { data } = await api.getEvent('atlas', EVENT.androidCrash);
    const top = data.derived!.exceptions[0]!.frames[0]!;
    expect(derivedLocation(top).fn).toBe('com.atlas.checkout.PaymentSheetFragment.showResult');
    expect(rawLocation(top.raw).fn).toBe('a.b.c.d');
    expect(differsFromRaw(top)).toBe(true);
  });
});
