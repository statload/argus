/**
 * User interactions on React Native, value-free: the same events, fields and recorder class as the
 * browser SDK (wire-v1 §9.2, ADR 0042 says how and why).
 *
 * React Native has no event delegation an SDK can listen to. `<ArgusTouchBoundary>` is one View
 * around the app's root whose *capture* listeners see every touch and text-input event of the tree
 * (React dispatches them along the host ancestors of the touched view, whatever the native view
 * hierarchy looks like). The touched component is found by reading React's fiber of the event
 * target — the one internal this file relies on, read-only and bounded:
 *
 *   `event._targetInst` (the target's fiber), and on each fiber `return`, `memoizedProps`,
 *   `elementType` / `type` (`displayName` only), `child` / `sibling` (button text only).
 *
 * Every read is guarded. When the shape is not what is expected (the event has no fiber, the walk
 * does not reach this boundary within its bound, a prop is not of its type) nothing is recorded,
 * nothing throws into the app and the touch is never delayed: the listeners only read, and they
 * never return a value React acts on.
 */
import { normalizePath, type Unsubscribe } from '@getargus/core';
import { createElement, useEffect, type ReactNode } from 'react';
import { loadReactNative } from './optional';

/** What `client.interaction` receives; the client holds it in the recorder (class `interaction`). */
export type InteractionSink = (name: string, attrs: Record<string, unknown>) => void;

interface Capture {
  sink: InteractionSink;
  /** An unexpected internal shape or a failed read: counted as the SDK's own error. */
  failed: () => void;
  boundary: (mounted: boolean) => void;
}

let capture: Capture | undefined;
let mountedBoundaries = 0;

/**
 * Turns capture on for one client: the boundary records only while this is installed, i.e. while
 * the client is active and `collect.interactions` is not `false`. Returns the uninstall function.
 */
export function installInteractionCapture(sink: InteractionSink, failed: () => void = () => {}, boundary: (mounted: boolean) => void = () => {}): Unsubscribe {
  let reported = false;
  // Once per installation: a shape this file does not understand would otherwise count every touch.
  const once = (): void => {
    if (reported) return;
    reported = true;
    failed();
  };
  const mine: Capture = { sink, failed: once, boundary };
  capture = mine;
  resetInteractionState();
  boundary(mountedBoundaries > 0);
  return () => {
    if (capture !== mine) return;
    capture = undefined;
    resetInteractionState();
  };
}

/* ------------------------------------------------------------------ the fiber, read-only */

/** The fields of a React fiber this file reads. Anything else about it is never touched. */
export interface FiberLike {
  return?: FiberLike | null;
  child?: FiberLike | null;
  sibling?: FiberLike | null;
  alternate?: FiberLike | null;
  memoizedProps?: unknown;
  elementType?: unknown;
  type?: unknown;
}

type Props = Record<string, unknown>;

/** Ancestors examined before giving up: a deep app is ~300; more means the shape is not understood. */
const MAX_DEPTH = 2000;
/** Fibers examined below a button for its text. */
const MAX_TEXT_FIBERS = 40;
/** A touch that moved further than this (dp) between start and end was a scroll or a drag, not a tap. */
const TAP_SLOP = 12;
const NAMED_BY_TEXT = /^(button|tab|menuitem|checkbox|radio|switch|togglebutton)$/;
const TOKEN = /^[A-Za-z][A-Za-z0-9_-]{0,31}$/;
const IGNORE = 'data-argus-ignore';
const NAME = 'data-argus-name';

// Ids, names and texts with a run of three digits carry data, not the app's wording (as the browser).
const ok = (s: unknown, max = 64): s is string => typeof s === 'string' && s.length > 0 && s.length <= max && !/\d{3}|["\\]/.test(s);

function short(s: unknown): string | undefined {
  if (typeof s !== 'string') return undefined;
  const t = s.replace(/\s+/g, ' ').trim();
  return ok(t, 48) ? t : undefined;
}

const propsOf = (f: FiberLike): Props | undefined => {
  const p = f.memoizedProps;
  return p !== null && typeof p === 'object' ? (p as Props) : undefined;
};

/** The component's `displayName` (code wording; a function's `name` is minified in release builds). */
function kindOf(f: FiberLike): string | undefined {
  for (const t of [f.elementType, f.type]) {
    if (t === null || (typeof t !== 'object' && typeof t !== 'function')) continue;
    const d = (t as { displayName?: unknown }).displayName;
    if (typeof d === 'string' && TOKEN.test(d) && !/\d{3}/.test(d)) return d;
  }
  return undefined;
}

/** Marks a subtree whose interactions are never recorded (like `data-argus-ignore` on the web). */
export function ArgusIgnore(props: { children?: ReactNode }): ReactNode {
  return props.children ?? null;
}

const isIgnored = (f: FiberLike, p: Props | undefined): boolean => f.elementType === ArgusIgnore || f.type === ArgusIgnore || (!!p && !!p[IGNORE]);

/**
 * From the event target up to this boundary: `null` when the subtree is ignored or the walk did
 * not reach the boundary (an unexpected shape), else the ancestors in order, target first.
 */
function ancestors(target: FiberLike, boundaryMark: unknown): FiberLike[] | null {
  const path: FiberLike[] = [];
  for (let f: FiberLike | null | undefined = target, n = 0; f; f = f.return, n++) {
    if (n >= MAX_DEPTH || typeof f !== 'object') return null;
    const p = propsOf(f);
    if (p && p.onTouchEndCapture === boundaryMark) return path;
    if (isIgnored(f, p)) return null;
    path.push(f);
  }
  return null;
}

const fn = (v: unknown): boolean => typeof v === 'function';

function disabled(p: Props): boolean {
  const state = p.accessibilityState as { disabled?: unknown } | undefined;
  return p.disabled === true || p['aria-disabled'] === true || (!!state && typeof state === 'object' && state.disabled === true);
}

function roleOf(p: Props): string | undefined {
  const r = p.role ?? p.accessibilityRole;
  return typeof r === 'string' && TOKEN.test(r) ? r.toLowerCase() : undefined;
}

/** Text written inside a button (its `Text` children's strings), bounded. */
function textBelow(f: FiberLike): string | undefined {
  const parts: string[] = [];
  const stack: FiberLike[] = [];
  let seen = 0;
  if (f.child) stack.push(f.child);
  while (stack.length > 0 && seen < MAX_TEXT_FIBERS) {
    const c = stack.pop()!;
    seen++;
    // A host text fiber's props are its string.
    if (typeof c.memoizedProps === 'string') parts.push(c.memoizedProps);
    if (c.sibling) stack.push(c.sibling);
    if (c.child) stack.push(c.child);
  }
  if (stack.length > 0) return undefined;
  return parts.length > 0 ? short(parts.join(' ')) : undefined;
}

/**
 * The value-free description of the component at `path[i]`, from the props the app's code gave it.
 * Its kind is the outermost `displayName` of the few ancestors that share its handler (a
 * `<Button>` renders a touchable with the same `onPress`; `memo` / `forwardRef` add a fiber).
 */
export function describeComponent(path: readonly FiberLike[], i: number, implicitRole?: string): Record<string, unknown> {
  const f = path[i]!;
  const p = propsOf(f) ?? {};
  const out: Record<string, unknown> = {};
  let tag = kindOf(f);
  let href: unknown = p.href;
  const handler = p.onPress ?? p.onLongPress;
  for (let j = i + 1; j < path.length && j <= i + 4; j++) {
    const q = propsOf(path[j]!);
    if (!q) continue;
    if (handler !== undefined && (q.onPress ?? q.onLongPress) === handler) tag = kindOf(path[j]!) ?? tag;
    if (href === undefined) href = q.href;
  }
  if (tag) out.tag = tag;
  const role = roleOf(p) ?? implicitRole;
  if (role) out.role = role;
  const name =
    short(p[NAME]) ??
    short(p.accessibilityLabel) ??
    short(p['aria-label']) ??
    (implicitRole === 'textbox' ? short(p.placeholder) : undefined) ??
    (role && NAMED_BY_TEXT.test(role) ? textBelow(f) : undefined);
  if (name) out.name = name;
  if (ok(p.testID) && !/\s/.test(p.testID)) out.test_id = p.testID;
  // expo-router `<Link href="/offers/[id]">`: the route shape, as a same-origin link on the web.
  if (typeof href === 'string' && href.startsWith('/') && !href.startsWith('//')) out.href = normalizePath(href.split(/[?#]/)[0]!);
  return out;
}

/**
 * Where in `path` the touch's press is: the nearest ancestor with an `onPress` / `onLongPress`
 * handler that is not disabled. A touch inside a text field is focus, not a press (its committed
 * value is the `ui.input`). `-1`: no press to record.
 */
export function pressTarget(path: readonly FiberLike[]): number {
  for (let i = 0; i < path.length; i++) {
    const p = propsOf(path[i]!);
    if (!p) continue;
    if (kindOf(path[i]!) === 'TextInput') return -1;
    if (fn(p.onPress) || fn(p.onLongPress)) return disabled(p) ? -1 : i;
  }
  return -1;
}

/** The kind of a text field from its props; `secret` ones get their kind and never a length. */
export function inputKind(p: Props): { kind: string; secret: boolean } {
  const s = (k: string): string => (typeof p[k] === 'string' ? (p[k] as string) : '');
  const content = `${s('textContentType')} ${s('autoComplete')}`;
  if (p.secureTextEntry === true || /password|newPassword/i.test(content)) return { kind: 'password', secret: true };
  if (/oneTimeCode|one-time-code|sms-otp/.test(content)) return { kind: 'one-time-code', secret: true };
  if (/creditCard|cc-/.test(content)) return { kind: 'cc-number', secret: true };
  const kb = `${s('inputMode')} ${s('keyboardType')}`;
  if (/email/.test(kb) || /emailAddress|email/.test(content)) return { kind: 'email', secret: false };
  if (/tel|phone/.test(kb) || /telephoneNumber|tel/.test(content)) return { kind: 'tel', secret: false };
  if (/numeric|number|decimal/.test(kb)) return { kind: 'number', secret: false };
  if (/url/i.test(kb) || /URL|url/.test(content)) return { kind: 'url', secret: false };
  if (/search|web-search/.test(kb)) return { kind: 'search', secret: false };
  return { kind: p.multiline === true ? 'textarea' : 'text', secret: false };
}

/** Fibers of one text field read for its kind: a wrapper, `TextInput`, its inner component, the native view. */
const MAX_FIELD_FIBERS = 8;
const isHost = (f: FiberLike): boolean => typeof f.type === 'string';

/**
 * The kind of the text field an input event came from, read from every fiber that renders that one
 * field: from the native view the event targets up to (not including) the next native view above
 * it, so the `TextInput` element, React Native's inner component and an app's wrapper that passes
 * `keyboardType` / `textContentType` / `autoComplete` / `secureTextEntry` on with `...rest` are all
 * read, whichever of them carries the prop. Secret wins: any of them marking the field secret
 * makes it secret, so a secure field never gets a length class.
 */
export function fieldKind(path: readonly FiberLike[]): { kind: string; secret: boolean } {
  let found: { kind: string; secret: boolean } | undefined;
  let multiline = false;
  for (let j = 0; j < path.length && j < MAX_FIELD_FIBERS; j++) {
    const f = path[j]!;
    if (j > 0 && isHost(f)) break;
    const p = propsOf(f);
    if (!p) continue;
    const k = inputKind(p);
    if (k.secret) return k;
    if (p.multiline === true) multiline = true;
    if (!found && k.kind !== 'text' && k.kind !== 'textarea') found = k;
  }
  return found ?? { kind: multiline ? 'textarea' : 'text', secret: false };
}

/** The size of a committed value, never its content (as the browser). */
export const lengthClass = (n: number): string => (n === 0 ? 'empty' : n <= 8 ? '1-8' : n <= 32 ? '9-32' : n <= 256 ? '33-256' : '257+');

/** The text field an input event came from: the `TextInput` component above its native view. */
function inputTarget(path: readonly FiberLike[]): number {
  for (let i = 0; i < path.length && i < 6; i++) if (kindOf(path[i]!) === 'TextInput') return i;
  return path.length > 0 ? 0 : -1;
}

/** One component, whichever of its two fibers (current / work-in-progress) an event carries. */
const same = (a: FiberLike | undefined, b: FiberLike | undefined): boolean => !!a && !!b && (a === b || a.alternate === b);

/* ------------------------------------------------------------------ the events */

interface TouchLike {
  identifier?: unknown;
  pageX?: unknown;
  pageY?: unknown;
  touches?: unknown;
  text?: unknown;
}
interface RnEvent {
  _targetInst?: unknown;
  nativeEvent?: TouchLike;
}

let start: { id: unknown; x: number; y: number; multi: boolean } | undefined;
/** The field being typed into, committed by its end of editing, a tap elsewhere, or a submit. */
let typing: { host: FiberLike; field: FiberLike; target: Record<string, unknown>; kind: { kind: string; secret: boolean }; length: number } | undefined;
let lastNative: unknown;

const num = (v: unknown): number => (typeof v === 'number' && Number.isFinite(v) ? v : NaN);

function targetOf(e: RnEvent): FiberLike | null {
  const t = e._targetInst;
  return t !== null && typeof t === 'object' && 'return' in t ? (t as FiberLike) : null;
}

/** Runs `body` for the active capture only, once per native event, and never lets it throw. */
function guarded(e: RnEvent, body: (c: Capture, path: FiberLike[]) => void): void {
  const c = capture;
  if (!c) return;
  try {
    // Two boundaries (nested roots, a modal's own) see the same native event: it counts once.
    const native = e?.nativeEvent;
    if (native === undefined || native === lastNative) return;
    lastNative = native;
    const target = targetOf(e);
    if (!target) return c.failed();
    const path = ancestors(target, onTouchEndCapture);
    // Ignored, or the walk did not reach the boundary: nothing is recorded.
    if (path) body(c, path);
  } catch {
    c.failed();
  }
}

function commitTyping(c: Capture): void {
  const t = typing;
  typing = undefined;
  if (!t) return;
  const { kind, secret } = t.kind;
  c.sink('ui.input', { target: t.target, input: secret ? { kind } : { kind, length: lengthClass(t.length) } });
}

function onTouchStartCapture(e: RnEvent): void {
  if (!capture) return;
  const n = e?.nativeEvent;
  const touches = n?.touches;
  // A second finger makes the gesture something other than a tap.
  if (start && Array.isArray(touches) && touches.length > 1) start.multi = true;
  else start = { id: n?.identifier, x: num(n?.pageX), y: num(n?.pageY), multi: false };
}

function onTouchEndCapture(e: RnEvent): void {
  const s = start;
  const n = e?.nativeEvent;
  if (!capture || !s) return;
  if (Array.isArray(n?.touches) && n.touches.length > 0) return;
  start = undefined;
  const moved = Math.hypot(num(n?.pageX) - s.x, num(n?.pageY) - s.y);
  if (s.multi || !(moved <= TAP_SLOP)) return;
  guarded(e, (c, path) => {
    const i = pressTarget(path);
    if (i < 0) return;
    // The field typed into before this tap was left for it: its change is the step before.
    if (typing) commitTyping(c);
    c.sink('ui.click', { target: describeComponent(path, i) });
  });
}

function onTouchCancelCapture(): void {
  start = undefined;
}

function onChangeCapture(e: RnEvent): void {
  const text = e?.nativeEvent?.text;
  if (!capture || typeof text !== 'string') return;
  const c = capture;
  try {
    const target = targetOf(e);
    // The same field as the last keystroke: only its length changes, nothing is walked again.
    if (typing && same(typing.host, target ?? undefined)) {
      typing.length = text.length;
      return;
    }
    const path = target ? ancestors(target, onTouchEndCapture) : null;
    const i = path ? inputTarget(path) : -1;
    if (typing) commitTyping(c);
    if (!path || i < 0) return;
    // The length only: the text itself is not kept.
    typing = { host: target!, field: path[i]!, target: describeComponent(path, i, 'textbox'), kind: fieldKind(path), length: text.length };
  } catch {
    c.failed();
  }
}

function onEndEditingCapture(e: RnEvent): void {
  const text = e?.nativeEvent?.text;
  guarded(e, (c, path) => {
    const i = inputTarget(path);
    // Only a field that was typed into: focusing and leaving one is no step.
    if (i < 0 || !typing || !same(typing.field, path[i])) return;
    if (typeof text === 'string') typing.length = text.length;
    commitTyping(c);
  });
}

function onSubmitEditingCapture(e: RnEvent): void {
  guarded(e, (c, path) => {
    const i = inputTarget(path);
    if (i < 0) return;
    if (typing) commitTyping(c);
    c.sink('ui.key', { target: describeComponent(path, i, 'textbox'), key: 'Enter' });
  });
}

/**
 * What the boundary records for the press this event belongs to (a `Pressable`'s `onPress(event)`
 * argument, or a touch event inside the boundary), or `undefined` when it would record nothing:
 * to check what a step of a reproduction will name — and to measure what describing costs.
 * Reads the same internals as the boundary, fails the same way, and records nothing.
 */
export function describeTouch(event: unknown): Record<string, unknown> | undefined {
  try {
    const target = targetOf(event as RnEvent);
    const path = target ? ancestors(target, onTouchEndCapture) : null;
    const i = path ? pressTarget(path) : -1;
    return path && i >= 0 ? describeComponent(path, i) : undefined;
  } catch {
    return undefined;
  }
}

const FILL = { flex: 1 };

export interface ArgusTouchBoundaryProps {
  children?: ReactNode;
  /** Style of the boundary's View. Default `{ flex: 1 }`, like the root view React Native renders. */
  style?: unknown;
}

/**
 * Wrap the app's root in it (`app/_layout.tsx` with expo-router, the component passed to
 * `registerRootComponent` otherwise) to record taps and committed text-field changes, value-free.
 * Renders one `View` (`flex: 1`, `pointerEvents="box-none"`: it is never a touch target itself)
 * whose capture listeners only read. Records nothing while the SDK is disabled, consent is
 * withheld or `collect.interactions` is `false`. Without `react-native` it renders its children.
 */
export function ArgusTouchBoundary(props: ArgusTouchBoundaryProps): ReactNode {
  useEffect(() => {
    mountedBoundaries++;
    capture?.boundary(true);
    return () => {
      mountedBoundaries--;
      capture?.boundary(mountedBoundaries > 0);
    };
  }, []);
  const View = loadReactNative()?.View;
  if (!View) return props.children ?? null;
  return createElement(
    View as never,
    {
      style: props.style ?? FILL,
      pointerEvents: 'box-none',
      onTouchStartCapture,
      onTouchEndCapture,
      onTouchCancelCapture,
      onChangeCapture,
      onEndEditingCapture,
      onSubmitEditingCapture,
    } as never,
    props.children,
  );
}

/** For tests: the listeners the boundary puts on its View, and the reset of the module state. */
export const boundaryListeners = { onTouchStartCapture, onTouchEndCapture, onTouchCancelCapture, onChangeCapture, onEndEditingCapture, onSubmitEditingCapture };
export function resetInteractionState(): void {
  start = undefined;
  typing = undefined;
  lastNative = undefined;
}
