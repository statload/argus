import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ArgusClient, LIMITS, MemorySpool, openFeatureHook, scrubEvent, scrubFlags, type ArgusEvent, type ArgusOptions } from '../src/index';
import { FakeTransport, fakeClock } from './helpers';

function make(opts: Partial<ArgusOptions> = {}) {
  const transport = new FakeTransport();
  const client = new ArgusClient({ transport, spool: new MemorySpool(), clock: fakeClock(), release: 'app@1.2.0+34', platform: 'web', healthIntervalMs: 0, ...opts });
  return { client, transport };
}

const named = (events: ArgusEvent[], name: string) => events.filter((e) => (e.name ?? e.kind) === name);

describe('feature flags', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-11-12T10:00:00.000Z'));
  });
  afterEach(() => vi.useRealTimers());

  it('bounds: 64 flags, key and variant length, only string / boolean / number variants', () => {
    const many = Object.fromEntries(Array.from({ length: 70 }, (_, i) => [`flag_${i}`, i % 2 === 0]));
    expect(Object.keys(scrubFlags(many)!)).toHaveLength(LIMITS.MAX_FLAGS);
    expect(Object.keys(scrubFlags(many)!)[63]).toBe('flag_63'); // the first 64, in order
    expect(
      scrubFlags({
        ok: 'on',
        num: 3,
        frac: 0.25,
        yes: true,
        no: false,
        '': 'empty key',
        ['k'.repeat(65)]: 'key too long',
        ['k'.repeat(64)]: 'fits',
        long: 'v'.repeat(100),
        obj: { a: 1 },
        list: ['a'],
        nil: null,
        undef: undefined,
        nan: Number.NaN,
        inf: Number.POSITIVE_INFINITY,
        fn: () => 1,
      }),
    ).toEqual({ ok: 'on', num: 3, frac: 0.25, yes: true, no: false, ['k'.repeat(64)]: 'fits', long: 'v'.repeat(64) });
    for (const bad of [null, undefined, 'x', 5, ['a'], {}]) expect(scrubFlags(bad)).toBeUndefined();
  });

  it('flag keys are configuration, not secrets; string variants still go through the value rules', () => {
    expect(scrubFlags({ new_token_flow: true, password_reset_v2: 'on', card_form: 'b' })).toEqual({ new_token_flow: true, password_reset_v2: 'on', card_form: 'b' });
    expect(scrubFlags({ owner: 'ali@example.com', jwt: 'eyJhbGciOi.eyJzdWIiOi.SflKxwRJSM', auth: 'Bearer abcdefgh12345678' })).toEqual({
      owner: '[email]',
      jwt: '[jwt]',
      auth: 'Bearer [redacted]',
    });
    const e = scrubEvent({ event_id: 'e', kind: 'error', occurred_at: 't', flags: { a: 'ali@example.com', b: { nested: 1 } } } as unknown as ArgusEvent);
    expect(e.flags).toEqual({ a: '[email]' });
    expect(scrubEvent({ event_id: 'e', kind: 'error', occurred_at: 't', flags: [] } as unknown as ArgusEvent)).not.toHaveProperty('flags');
    expect(scrubEvent({ event_id: 'e', kind: 'error', occurred_at: 't', flags: { x: null } } as unknown as ArgusEvent)).not.toHaveProperty('flags');
  });

  it('flags travel on errors and session events only — never on other telemetry', async () => {
    const { client, transport } = make();
    client.setFlags({ checkout_v2: 'on', new_nav: true, price_test: 2 });
    client.track('cart.add');
    client.emit({ kind: 'network', name: 'http.client' });
    client.breadcrumb('crumb');
    client.captureException(new Error('boom'));
    client.captureMessage('alarm');
    await client.flush();
    const events = transport.events;
    for (const e of events) {
      if (e.kind === 'error' || e.name === 'session.start') expect(e.flags).toEqual({ checkout_v2: 'on', new_nav: true, price_test: 2 });
      else expect(e.flags).toBeUndefined();
    }
    expect(events.filter((e) => e.flags)).toHaveLength(3);
  });

  it('an error reports the set in effect when it happened: setFlag, removal, clearFlags, replace', async () => {
    const { client, transport } = make({ sessions: false });
    const capture = async (): Promise<unknown> => {
      client.captureException(new Error(`boom ${transport.events.length}`));
      await client.flush();
      return transport.events.at(-1)!.flags;
    };
    expect(await capture()).toBeUndefined();
    client.setFlag('checkout_v2', 'on');
    expect(await capture()).toEqual({ checkout_v2: 'on' });
    client.setFlag('new_nav', true);
    client.setFlag('checkout_v2', 'off');
    expect(await capture()).toEqual({ checkout_v2: 'off', new_nav: true });
    client.setFlag('new_nav', null);
    expect(await capture()).toEqual({ checkout_v2: 'off' });
    client.setFlags({ only: 'this' }); // replaces the set
    expect(await capture()).toEqual({ only: 'this' });
    expect(client.getFlags()).toEqual({ only: 'this' });
    client.clearFlags();
    expect(await capture()).toBeUndefined();
    // an event that was already built keeps the set it was built with
    expect(transport.events.filter((e) => e.flags).map((e) => e.flags)).toEqual([{ checkout_v2: 'on' }, { checkout_v2: 'off', new_nav: true }, { checkout_v2: 'off' }, { only: 'this' }]);
  });

  it('per-capture and ambient flags are merged over the client set (servers)', async () => {
    let ambient: { flags?: Record<string, unknown> } | undefined;
    const { client, transport } = make({ sessions: false, contextProvider: () => ambient });
    client.setFlags({ region: 'eu', a: 1 });
    ambient = { flags: { a: 2, per_request: 'x' } };
    client.captureException(new Error('one'), { flags: { per_capture: true, a: 3 } });
    ambient = undefined;
    client.captureMessage('two', { flags: { m: 'y' } });
    await client.flush();
    expect(transport.events.map((e) => e.flags)).toEqual([
      { region: 'eu', a: 3, per_request: 'x', per_capture: true },
      { region: 'eu', a: 1, m: 'y' },
    ]);
  });

  it('exposure: session.start carries the set; a later change sends one session.flags for the settled set', async () => {
    const { client, transport } = make();
    client.setFlags({ before_session: true }); // no session yet: nothing to send
    await vi.advanceTimersByTimeAsync(2000);
    await client.flush();
    expect(transport.events).toEqual([]);
    client.track('first'); // starts the session
    await client.flush();
    expect(named(transport.events, 'session.start')[0]!.flags).toEqual({ before_session: true });

    // a provider delivering flags one by one: one event, with the final set
    client.setFlag('a', 'x');
    client.setFlag('b', 'y');
    client.setFlags({ a: 'x', b: 'z' });
    await vi.advanceTimersByTimeAsync(999);
    await client.flush();
    expect(named(transport.events, 'session.flags')).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(1);
    await client.flush();
    const exposure = named(transport.events, 'session.flags');
    expect(exposure).toHaveLength(1);
    expect(exposure[0]).toMatchObject({ kind: 'session', flags: { a: 'x', b: 'z' }, session_id: client.getSessionId() });

    // setting the same set again is not a change
    client.setFlags({ a: 'x', b: 'z' });
    await vi.advanceTimersByTimeAsync(5000);
    await client.flush();
    expect(named(transport.events, 'session.flags')).toHaveLength(1);

    // an emptied set is not reported as exposure
    client.clearFlags();
    await vi.advanceTimersByTimeAsync(1000);
    await client.flush();
    expect(named(transport.events, 'session.flags')).toHaveLength(1);
  });

  it('exposure is bounded per session and can be switched off', async () => {
    const { client, transport } = make();
    client.track('first');
    for (let i = 0; i < 30; i++) {
      client.setFlag('n', i);
      await vi.advanceTimersByTimeAsync(1000);
    }
    await client.flush();
    expect(named(transport.events, 'session.flags')).toHaveLength(20);

    const off = make({ flagExposure: false });
    off.client.track('first');
    off.client.setFlags({ a: 1 });
    await vi.advanceTimersByTimeAsync(2000);
    off.client.captureException(new Error('boom'));
    await off.client.flush();
    expect(named(off.transport.events, 'session.flags')).toHaveLength(0);
    expect(named(off.transport.events, 'error')[0]!.flags).toEqual({ a: 1 }); // errors still carry them
  });

  it('logout clears the flags of the previous user', async () => {
    const { client, transport } = make();
    client.track('first');
    client.setFlags({ a: 'x' });
    client.reset();
    client.captureException(new Error('boom'));
    await client.flush();
    expect(named(transport.events, 'error')[0]!.flags).toBeUndefined();
    expect(named(transport.events, 'session.start')[1]!.flags).toBeUndefined();
  });

  it('too many or unusable flags are counted in health', async () => {
    const { client } = make({ sessions: false });
    client.setFlags({ ok: 'a', bad: { nested: true }, worse: ['x'] });
    expect(client.getFlags()).toEqual({ ok: 'a' });
    expect((await client.getHealth()).capabilities.flags_dropped).toBe(2);
  });

  it('watchFlags follows a provider: getAll now, again on change, and stops on unsubscribe', async () => {
    const { client, transport } = make({ sessions: false });
    let current: Record<string, unknown> = { a: 'x' };
    let listener: (() => void) | undefined;
    let unsubscribed = 0;
    const stop = client.watchFlags({
      getAll: () => current,
      onChange: (l) => {
        listener = l;
        return { unsubscribe: () => void unsubscribed++ };
      },
    });
    expect(client.getFlags()).toEqual({ a: 'x' });
    current = { a: 'y', b: true };
    listener!();
    client.captureException(new Error('boom'));
    await client.flush();
    expect(transport.events[0]!.flags).toEqual({ a: 'y', b: true });
    stop();
    expect(unsubscribed).toBe(1);
    // a provider that throws or returns nothing never reaches the host and keeps the last set
    expect(() =>
      client.watchFlags({
        getAll: () => {
          throw new Error('provider');
        },
      }),
    ).not.toThrow();
    client.watchFlags({ getAll: () => null });
    expect(client.getFlags()).toEqual({ a: 'y', b: true });
    // function-style unsubscribe
    let stopped = false;
    client.watchFlags({ getAll: () => ({ c: 1 }), onChange: () => () => void (stopped = true) })();
    expect(stopped).toBe(true);
  });

  it('openFeatureHook reports evaluations: the variant name when there is one, else a primitive value', () => {
    const { client } = make({ sessions: false });
    const hook = openFeatureHook((k, v) => client.setFlag(k, v));
    hook.after({ flagKey: 'checkout' }, { value: true, variant: 'treatment-b' });
    hook.after({ flagKey: 'limit' }, { value: 25 });
    hook.after({ flagKey: 'theme' }, { value: 'dark' });
    hook.after({ flagKey: 'config' }, { value: { a: 1 } }); // no variant form
    hook.after({ flagKey: '' }, { value: true });
    expect(() => hook.after(undefined as never, undefined as never)).not.toThrow();
    expect(client.getFlags()).toEqual({ checkout: 'treatment-b', limit: 25, theme: 'dark' });
  });

  it('a disabled client ignores flags', () => {
    const c = new ArgusClient({ enabled: false });
    c.setFlags({ a: 1 });
    c.setFlag('b', 2);
    expect(c.getFlags()).toEqual({});
  });
});
