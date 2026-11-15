/**
 * Interaction capture on React Native (wire-v1 §9.2, ADR 0042): the boundary's capture listeners,
 * driven with fiber trees shaped like the ones React Native 0.86 / React 19 build for `Pressable`,
 * `Button`, `TextInput` and expo-router's `Link`, and synthetic events shaped like its own.
 */
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import type { ArgusEvent } from '@getargus/core';
import { close, createNavigationTracker, setConsent } from '../src/index';
import { ArgusIgnore, boundaryListeners as on, describeComponent, inputKind, lengthClass, type FiberLike } from '../src/interactions';
import { start } from './util';

afterEach(() => close());

/* ------------------------------------------------------------------ fake fibers */

const named = (displayName: string): { displayName: string } => ({ displayName });
const PRESSABLE = named('Pressable');
const TEXT = named('Text');
const TEXT_INPUT = named('TextInput');
const BUTTON = named('Button');
const TOUCHABLE = named('TouchableNativeFeedback');

interface Node {
  type?: unknown;
  props?: unknown;
  children?: Node[];
}

/** Builds the fiber tree (child / sibling / return) of `root`; returns it with a lookup by `id`. */
function fibers(root: Node): { root: FiberLike; byId: (id: string) => FiberLike } {
  const ids = new Map<string, FiberLike>();
  const build = (n: Node, parent: FiberLike | null): FiberLike => {
    const f: FiberLike & { _id?: string } = { return: parent, memoizedProps: n.props, elementType: n.type, type: n.type, child: null, sibling: null };
    const id = (n.props as { _id?: string } | undefined)?._id;
    if (id) ids.set(id, f);
    let prev: FiberLike | null = null;
    for (const c of n.children ?? []) {
      const cf = build(c, f);
      if (prev) prev.sibling = cf;
      else f.child = cf;
      prev = cf;
    }
    return f;
  };
  const r = build(root, null);
  return { root: r, byId: (id) => ids.get(id)! };
}

const host = (props: Record<string, unknown>, children: Node[] = []): Node => ({ type: 'RCTView', props, children });
const text = (s: string): Node => ({ type: 'RCTText', props: { _: 1 }, children: [{ type: undefined, props: s }] });
/** The boundary's own View: what the walk stops at. */
const boundary = (children: Node[]): Node => host({ onTouchEndCapture: on.onTouchEndCapture, pointerEvents: 'box-none' }, children);
/** React Native's app root above the boundary. */
const appRoot = (children: Node[]): Node => host({ style: { flex: 1 } }, children);

/** `<Pressable {...props}>` as React builds it: the memo fiber, then the host View it renders. */
function pressable(props: Record<string, unknown>, children: Node[], hostId?: string): Node {
  return { type: PRESSABLE, props, children: [host({ testID: props.testID, accessibilityLabel: props.accessibilityLabel, _id: hostId }, children)] };
}

let seq = 0;
function tap(target: FiberLike, opts: { move?: number; touches?: number } = {}): void {
  const id = ++seq;
  on.onTouchStartCapture({ _targetInst: target, nativeEvent: { identifier: id, pageX: 100, pageY: 200, touches: [{}] } });
  if (opts.touches && opts.touches > 1) on.onTouchStartCapture({ _targetInst: target, nativeEvent: { identifier: id + 1000, pageX: 150, pageY: 200, touches: [{}, {}] } });
  on.onTouchEndCapture({ _targetInst: target, nativeEvent: { identifier: id, pageX: 100 + (opts.move ?? 0), pageY: 200, touches: [] } });
}
function type(field: FiberLike, value: string): void {
  for (let i = 1; i <= value.length; i++) on.onChangeCapture({ _targetInst: field, nativeEvent: { text: value.slice(0, i) } });
}
const endEditing = (field: FiberLike, value: string) => on.onEndEditingCapture({ _targetInst: field, nativeEvent: { text: value } });
const submit = (field: FiberLike, value: string) => on.onSubmitEditingCapture({ _targetInst: field, nativeEvent: { text: value } });

async function interactionsSentWithAnError(client: ReturnType<typeof start>['client'], events: ReturnType<typeof start>['events']): Promise<ArgusEvent[]> {
  client.captureException(new Error('after the taps'));
  const all = await events();
  const err = all.findIndex((e) => e.kind === 'error');
  expect(err).toBeGreaterThanOrEqual(0);
  return all.slice(0, err).filter((e) => e.attributes?.argus_recorder === 'interaction');
}

/* ------------------------------------------------------------------ the screen */

/** A screen with the kinds of target an app has: a Pressable, a Button, a list row, a form, a Link. */
function screen() {
  return fibers(
    appRoot([
      boundary([
        host({}, [
          pressable({ testID: 'offer-send', accessibilityLabel: 'Send offer', accessibilityRole: 'button', onPress: () => {} }, [text('Send')], 'send-host'),
          // RN's Button: Button → TouchableNativeFeedback (same onPress, role button) → View → Text "SAVE".
          ((onPress) => ({ type: BUTTON, props: { title: 'Save', onPress }, children: [{ type: TOUCHABLE, props: { onPress, accessibilityRole: 'button' }, children: [host({ _id: 'save-host' }, [text('SAVE')])] }] }))(() => {}),
          // A list row: its text is the user's content, never a name.
          pressable({ onPress: () => {} }, [text('Ayşe Yılmaz — Kadıköy')], 'row-host'),
          pressable({ testID: 'row-88412', accessibilityLabel: 'Order 4411852', onPress: () => {} }, [], 'numbered-host'),
          pressable({ testID: 'pay', disabled: true, onPress: () => {} }, [], 'disabled-host'),
          { type: TEXT_INPUT, props: { testID: 'email', placeholder: 'E-posta', keyboardType: 'email-address', _id: 'email' }, children: [{ type: 'AndroidTextInput', props: { _id: 'email-host' } }] },
          { type: TEXT_INPUT, props: { testID: 'password', secureTextEntry: true }, children: [{ type: 'AndroidTextInput', props: { _id: 'password-host' } }] },
          { type: TEXT, props: { href: '/offers/8841?ref=push', onPress: () => {}, accessibilityRole: 'link' }, children: [host({ _id: 'link-host' }, [text('Teklif 8841')])] },
          host({ 'data-argus-ignore': true }, [pressable({ testID: 'secret-thing', onPress: () => {} }, [], 'ignored-host')]),
          { type: ArgusIgnore, props: {}, children: [pressable({ testID: 'secret-too', onPress: () => {} }, [], 'ignored2-host')] },
          host({ _id: 'plain' }),
        ]),
      ]),
    ]),
  );
}

describe('taps', () => {
  it('records a tap on a pressable by its testID, label, role and kind', async () => {
    const { client, events } = start();
    const s = screen();
    tap(s.byId('send-host'));
    tap(s.byId('save-host'));
    tap(s.byId('row-host'));
    tap(s.byId('link-host'));
    const got = await interactionsSentWithAnError(client, events);
    expect(got.map((e) => [e.name, e.attributes?.target])).toEqual([
      ['ui.click', { tag: 'Pressable', role: 'button', name: 'Send offer', test_id: 'offer-send' }],
      // A button's own text is the app's wording (as on the web); the kind is the outermost component with the handler.
      ['ui.click', { tag: 'Button', role: 'button', name: 'SAVE' }],
      // The row's text is never read: a row without testID or label is described by its kind only.
      ['ui.click', { tag: 'Pressable' }],
      // A link's text never; its route shape, as on the web.
      ['ui.click', { tag: 'Text', role: 'link', href: '/offers/:id' }],
    ]);
    expect(JSON.stringify(got)).not.toMatch(/Ayşe|Kadıköy|8841|Teklif/);
    expect(got.every((e) => e.kind === 'domain')).toBe(true);
  });

  it('drops ids and names that carry data, and taps that were not taps', async () => {
    const { client, events } = start();
    const s = screen();
    tap(s.byId('numbered-host'));
    tap(s.byId('send-host'), { move: 40 }); // a scroll that started on the button
    tap(s.byId('send-host'), { touches: 2 }); // a pinch
    tap(s.byId('disabled-host'));
    tap(s.byId('plain')); // nothing pressable under the finger
    tap(s.byId('ignored-host'));
    tap(s.byId('ignored2-host'));
    const got = await interactionsSentWithAnError(client, events);
    expect(got.map((e) => e.attributes?.target)).toEqual([{ tag: 'Pressable' }]);
  });

  it('records nothing when the event or the tree is not what it expects, and never throws', async () => {
    const { client, events } = start();
    const s = screen();
    // No fiber on the event (a renderer that stopped exposing it).
    on.onTouchStartCapture({ nativeEvent: { identifier: 1, pageX: 1, pageY: 1, touches: [{}] } });
    on.onTouchEndCapture({ nativeEvent: { identifier: 1, pageX: 1, pageY: 1, touches: [] } });
    // A tree that never reaches this boundary (another root).
    const stray = fibers(host({}, [pressable({ testID: 'elsewhere', onPress: () => {} }, [], 'h')]));
    tap(stray.byId('h'));
    // A cycle: the walk is bounded.
    const loop: FiberLike = { memoizedProps: { onPress: () => {} } };
    loop.return = loop;
    tap(loop);
    // Props whose getters throw.
    const hostile = fibers(appRoot([boundary([{ type: PRESSABLE, props: { onPress: () => {}, get testID(): string { throw new Error('boom'); } }, children: [host({ _id: 'x' })] }])]));
    expect(() => tap(hostile.byId('x'))).not.toThrow();
    expect(() => on.onTouchEndCapture(undefined as never)).not.toThrow();
    expect(() => on.onChangeCapture({ _targetInst: 7, nativeEvent: { text: 'abc' } })).not.toThrow();
    tap(s.byId('send-host'));
    const got = await interactionsSentWithAnError(client, events);
    expect(got.map((e) => e.attributes?.target)).toEqual([{ tag: 'Pressable', role: 'button', name: 'Send offer', test_id: 'offer-send' }]);
    expect((await client.getHealth()).sdk_errors).toBe(1);
  });

  it('counts a native event once when two boundaries see it', async () => {
    const { client, events } = start();
    const s = fibers(appRoot([boundary([boundary([pressable({ testID: 'inner', onPress: () => {} }, [], 'h')])])]));
    const t = s.byId('h');
    const start1 = { _targetInst: t, nativeEvent: { identifier: 1, pageX: 5, pageY: 5, touches: [{}] } };
    const end1 = { _targetInst: t, nativeEvent: { identifier: 1, pageX: 5, pageY: 5, touches: [] } };
    on.onTouchStartCapture(start1);
    on.onTouchStartCapture(start1);
    on.onTouchEndCapture(end1);
    on.onTouchEndCapture(end1);
    const got = await interactionsSentWithAnError(client, events);
    expect(got).toHaveLength(1);
  });
});

describe('text fields', () => {
  it('records a committed change by kind and length class, never the value', async () => {
    const { client, events } = start();
    const s = screen();
    type(s.byId('email-host'), 'ali.veli@example.com');
    endEditing(s.byId('email-host'), 'ali.veli@example.com');
    type(s.byId('password-host'), 'hunter22-secret');
    submit(s.byId('password-host'), 'hunter22-secret');
    // Focus in and out without typing is no step.
    endEditing(s.byId('email-host'), 'ali.veli@example.com');
    const got = await interactionsSentWithAnError(client, events);
    expect(got.map((e) => [e.name, e.attributes?.target, e.attributes?.input ?? e.attributes?.key])).toEqual([
      ['ui.input', { tag: 'TextInput', role: 'textbox', name: 'E-posta', test_id: 'email' }, { kind: 'email', length: '9-32' }],
      ['ui.input', { tag: 'TextInput', role: 'textbox', test_id: 'password' }, { kind: 'password' }],
      ['ui.key', { tag: 'TextInput', role: 'textbox', test_id: 'password' }, 'Enter'],
    ]);
    expect(JSON.stringify(got)).not.toMatch(/ali\.veli|example\.com|hunter/);
  });

  it('a tap after typing commits the field first: the change is the step before the tap', async () => {
    const { client, events } = start();
    const s = screen();
    type(s.byId('email-host'), 'a@b.co');
    tap(s.byId('send-host'));
    const got = await interactionsSentWithAnError(client, events);
    expect(got.map((e) => e.name)).toEqual(['ui.input', 'ui.click']);
    expect(got[0]!.attributes?.input).toEqual({ kind: 'email', length: '1-8' });
  });

  it("a wrapper component's props passed on with ...rest name the kind, wherever they sit; a secret one never gets a length", async () => {
    // RN 0.86: an app's wrapper → TextInput (displayName) → InternalTextInput → the native view. Which
    // fiber carries keyboardType / textContentType / autoComplete / secureTextEntry is not fixed.
    const INTERNAL = (): null => null; // no displayName, as in React Native
    const field = (wrapper: Record<string, unknown>, input: Record<string, unknown>, native: Record<string, unknown>, id: string): Node => ({
      type: () => null,
      props: wrapper,
      children: [{ type: TEXT_INPUT, props: input, children: [{ type: INTERNAL, props: input, children: [{ type: 'AndroidTextInput', props: { ...native, _id: id } }] }] }],
    });
    const email = { keyboardType: 'email-address', textContentType: 'emailAddress', autoComplete: 'email' };
    const s = fibers(
      appRoot([
        boundary([
          host({}, [
            field({ ...email, placeholder: 'E-posta' }, { testID: 'mail', placeholder: 'E-posta' }, {}, 'on-wrapper'),
            field({}, { testID: 'mail2' }, { keyboardType: 'email-address', autoComplete: 'emailAddress' }, 'on-native'),
            field({ secureTextEntry: true }, { testID: 'pin' }, {}, 'secret-on-wrapper'),
            field({}, { testID: 'pin2', keyboardType: 'number-pad' }, { secureTextEntry: true }, 'secret-on-native'),
            // A wrapper above a native View is another component: its props are not this field's.
            { type: () => null, props: { secureTextEntry: true }, children: [host({}, [field({}, { testID: 'note', multiline: true }, {}, 'outside')])] },
          ]),
        ]),
      ]),
    );
    const { client, events } = start();
    for (const id of ['on-wrapper', 'on-native', 'secret-on-wrapper', 'secret-on-native', 'outside']) {
      type(s.byId(id), 'ali.veli@example.com');
      endEditing(s.byId(id), 'ali.veli@example.com');
    }
    const got = await interactionsSentWithAnError(client, events);
    expect(got.map((e) => [(e.attributes?.target as { test_id?: string }).test_id, e.attributes?.input])).toEqual([
      ['mail', { kind: 'email', length: '9-32' }],
      ['mail2', { kind: 'email', length: '9-32' }],
      ['pin', { kind: 'password' }],
      ['pin2', { kind: 'password' }],
      ['note', { kind: 'textarea', length: '9-32' }],
    ]);
    expect(JSON.stringify(got)).not.toMatch(/ali\.veli|example\.com/);
  });

  it('tells field kinds apart from their props', () => {
    expect(inputKind({ secureTextEntry: true, keyboardType: 'email-address' })).toEqual({ kind: 'password', secret: true });
    expect(inputKind({ textContentType: 'oneTimeCode' })).toEqual({ kind: 'one-time-code', secret: true });
    expect(inputKind({ autoComplete: 'cc-number' })).toEqual({ kind: 'cc-number', secret: true });
    expect(inputKind({ inputMode: 'tel' })).toEqual({ kind: 'tel', secret: false });
    expect(inputKind({ keyboardType: 'number-pad' })).toEqual({ kind: 'number', secret: false });
    expect(inputKind({ keyboardType: 'url' })).toEqual({ kind: 'url', secret: false });
    expect(inputKind({ multiline: true })).toEqual({ kind: 'textarea', secret: false });
    expect(inputKind({})).toEqual({ kind: 'text', secret: false });
    expect([0, 1, 8, 9, 32, 33, 256, 257].map(lengthClass)).toEqual(['empty', '1-8', '1-8', '9-32', '9-32', '33-256', '33-256', '257+']);
  });

  it('a name comes from the app’s wording only, within the browser’s rules', () => {
    const d = (props: Record<string, unknown>, role?: string) => describeComponent([{ memoizedProps: props, elementType: PRESSABLE }], 0, role);
    expect(d({ 'data-argus-name': 'Kaydet', accessibilityLabel: 'x' })).toEqual({ tag: 'Pressable', name: 'Kaydet' });
    expect(d({ 'aria-label': '  Sepete   ekle ' })).toEqual({ tag: 'Pressable', name: 'Sepete ekle' });
    expect(d({ accessibilityLabel: 'a'.repeat(49) })).toEqual({ tag: 'Pressable' });
    expect(d({ accessibilityLabel: 'Say "hi"' })).toEqual({ tag: 'Pressable' });
    expect(d({ testID: 'has space' })).toEqual({ tag: 'Pressable' });
    expect(d({ role: 'Tab', testID: 't-home' })).toEqual({ tag: 'Pressable', role: 'tab', test_id: 't-home' });
    expect(d({ href: '//evil.example/x' })).toEqual({ tag: 'Pressable' });
  });
});

describe('when it records', () => {
  const tapAndSend = async (over: Parameters<typeof start>[0]) => {
    const { client, events } = start(over);
    tap(screen().byId('send-host'));
    client.captureException(new Error('x'));
    return (await events()).filter((e) => e.attributes?.argus_recorder === 'interaction');
  };

  it('is on by default and off with collect.interactions: false', async () => {
    expect(await tapAndSend({})).toHaveLength(1);
    expect(await tapAndSend({ collect: { interactions: false } })).toHaveLength(0);
    expect(await tapAndSend({ recorder: { classes: { interaction: { maxEntries: 0 } } } })).toHaveLength(0);
  });

  it('records nothing while disabled or consent is withheld, and starts when consent is granted', async () => {
    expect(await tapAndSend({ enabled: false })).toHaveLength(0);
    const { client, events } = start({ consent: 'withheld' });
    tap(screen().byId('send-host'));
    expect((await client.getHealth()).capabilities.interactions).toBeUndefined();
    await setConsent('granted');
    tap(screen().byId('send-host'));
    client.captureException(new Error('x'));
    const got = (await events()).filter((e) => e.attributes?.argus_recorder === 'interaction');
    expect(got).toHaveLength(1);
    expect((await client.getHealth()).capabilities.interactions).toBe(true);
    await setConsent('withheld');
    tap(screen().byId('send-host'));
  });

  it('stops with close(): a tap after it is not held for the next client', async () => {
    start();
    close();
    tap(screen().byId('send-host'));
    const { client, events } = start();
    client.captureException(new Error('x'));
    expect((await events()).filter((e) => e.attributes?.argus_recorder === 'interaction')).toHaveLength(0);
  });
});

describe('a session through init (the wire fixture)', () => {
  it('sends the taps and the field change ahead of the error, value-free', async () => {
    const { client, events, transport } = start({ platform: 'android', release: 'app@1.2.0+34', environment: 'production', sessions: true });
    const tracker = createNavigationTracker(null, { client });
    tracker.track('Home');
    const s = screen();
    tap(s.byId('save-host'));
    tracker.track('Offer');
    type(s.byId('email-host'), 'ali.veli@example.com');
    endEditing(s.byId('email-host'), 'ali.veli@example.com');
    tap(s.byId('row-host'));
    tap(s.byId('send-host'));
    client.captureException(new TypeError("Cannot read properties of undefined (reading 'price')"), { mechanism: 'errorutils', handled: false });
    const all = await events();
    // Navigation is sent as it happens; the interactions wait in the recorder and go with the error.
    // Their sequence numbers keep the order in which they happened.
    const timeline = all.filter((e) => e.kind !== 'session' && e.kind !== 'health').sort((a, b) => (a.sequence ?? 0) - (b.sequence ?? 0));
    expect(timeline.map((e) => e.name ?? e.kind)).toEqual(['navigation', 'ui.click', 'navigation', 'ui.input', 'ui.click', 'ui.click', 'error']);
    expect(JSON.stringify(transport.batches)).not.toMatch(/ali\.veli|example\.com|Ayşe/);
    if (process.env.ARGUS_WRITE_WIRE_FIXTURE === '1') {
      const file = resolve(__dirname, '../../../fixtures/wire-compat/react-native-interactions.json');
      mkdirSync(dirname(file), { recursive: true });
      const captured = 'packages/sdk-react-native/test/interactions.test.ts (fiber trees shaped like React Native 0.86)';
      writeFileSync(file, JSON.stringify({ sdk: '@getargus/react-native', version: 'main', captured, batches: transport.batches }, null, 2) + '\n');
    }
  });
});
