import { afterEach, describe, expect, it, vi } from 'vitest';
import { ArgusClient, MemorySpool } from '@getargus/core';
import {
  ArgusErrorBoundary,
  close,
  getDiagnostics,
  getHealth,
  installGlobalErrorHandler,
  installRejectionTracker,
  type ErrorUtilsLike,
  type GlobalErrorHandler,
  type HermesInternalLike,
  type RejectionTrackerOptions,
} from '../src/index';
import { acceptAll } from '../../sdk-core/test/helpers';
import { FakeTransport, start, tick } from './util';

function fakeErrorUtils(previous?: GlobalErrorHandler) {
  let handler = previous;
  let sets = 0;
  const utils: ErrorUtilsLike = {
    getGlobalHandler: () => handler,
    setGlobalHandler: (h) => {
      sets++;
      handler = h;
    },
  };
  return { utils, report: (e: unknown, fatal?: boolean) => handler!(e, fatal), sets: () => sets, current: () => handler };
}

function fakeHermes(over: Partial<HermesInternalLike> = {}) {
  const enabled: RejectionTrackerOptions[] = [];
  const hermes: HermesInternalLike = { hasPromise: () => true, enablePromiseRejectionTracker: (o) => void enabled.push(o), ...over };
  return { hermes, enabled };
}

const errorsOf = (events: { kind: string }[]) => events.filter((e) => e.kind === 'error') as unknown as { exception: { mechanism: string; fatal: boolean; handled: boolean; capture_id: string; values: { type: string; message: string; stack?: { format: string } }[] }; level: string }[];

afterEach(() => close());

describe('ErrorUtils global handler', () => {
  it('records a non-fatal error and calls the previous handler synchronously with the same arguments', async () => {
    const previous = vi.fn();
    const eu = fakeErrorUtils(previous);
    const { events } = start({ runtime: { errorUtils: eu.utils } });
    const err = new Error('boom');
    eu.report(err, false);
    expect(previous).toHaveBeenCalledTimes(1);
    expect(previous).toHaveBeenCalledWith(err, false);
    const [e] = errorsOf(await events());
    expect(e!.exception).toMatchObject({ mechanism: 'errorutils', fatal: false, handled: false });
    expect(e!.level).toBe('error');
    expect((await getHealth())!.capabilities.js_global_handler).toBe(true);
  });

  it('fatal: the event is spooled first, then the framework handler still runs with isFatal=true', async () => {
    const order: string[] = [];
    const spool = new MemorySpool();
    const put = spool.put.bind(spool);
    spool.put = async (r) => {
      await tick(5);
      await put(r);
      if (r.some((x) => x.kind === 'error')) order.push('spooled');
    };
    const previous = vi.fn(() => void order.push('previous'));
    const eu = fakeErrorUtils(previous);
    const { events } = start({ runtime: { errorUtils: eu.utils }, spool });
    const err = new Error('fatal boom');
    eu.report(err, true);
    expect(previous).not.toHaveBeenCalled(); // deferred, bounded
    await tick(50);
    expect(previous).toHaveBeenCalledTimes(1);
    expect(previous).toHaveBeenCalledWith(err, true);
    expect(order).toEqual(['spooled', 'previous']);
    const [e] = errorsOf(await events());
    expect(e!.exception).toMatchObject({ mechanism: 'errorutils', fatal: true, handled: false });
    expect(e!.level).toBe('fatal');
  });

  it('fatal: a stuck spool cannot hold the framework handler back longer than the bound', async () => {
    const spool = new MemorySpool();
    spool.put = () => new Promise(() => {}); // never settles
    const previous = vi.fn();
    const eu = fakeErrorUtils(previous);
    start({ runtime: { errorUtils: eu.utils }, spool, fatalPersistTimeoutMs: 20 });
    eu.report(new Error('x'), true);
    await tick(60);
    expect(previous).toHaveBeenCalledTimes(1);
  });

  it('fatal with an in-memory queue (persist: false): the error is sent before the framework handler ends the runtime; health and diagnostics say it is best effort', async () => {
    const transport = new FakeTransport();
    const order: string[] = [];
    transport.fallback = async (req) => {
      await tick(10); // the request takes a moment
      if (req.batch.events.some((e) => e.kind === 'error')) order.push('sent');
      return acceptAll(req);
    };
    const previous = vi.fn(() => void order.push('previous'));
    const eu = fakeErrorUtils(previous);
    start({ runtime: { errorUtils: eu.utils }, transport, platform: 'android' });
    eu.report(new Error('fatal in memory'), true);
    expect(previous).not.toHaveBeenCalled();
    await tick(80);
    expect(order).toEqual(['sent', 'previous']);
    const health = (await getHealth())!;
    expect(health.capabilities).toMatchObject({ durable_spool: false, fatal_delivery: 'best_effort' });
    const problems = (await getDiagnostics()).problems.map((p) => p.code);
    expect(problems).toContain('fatal_error_not_kept');
  });

  it('fatal with an in-memory queue and the server unreachable: the framework handler still runs within the bound', async () => {
    const transport = new FakeTransport();
    transport.fallback = () => new Promise(() => {}); // the request never ends
    const previous = vi.fn();
    const eu = fakeErrorUtils(previous);
    start({ runtime: { errorUtils: eu.utils }, transport, fatalPersistTimeoutMs: 30 });
    eu.report(new Error('x'), true);
    await tick(10);
    expect(previous).not.toHaveBeenCalled();
    await tick(80);
    expect(previous).toHaveBeenCalledTimes(1);
  });

  it('fatal with a durable queue: nothing is sent before the framework handler (the queue keeps it for the next start)', async () => {
    const transport = new FakeTransport();
    const spool = new MemorySpool(); // an app-given spool counts as durable
    const previous = vi.fn();
    const eu = fakeErrorUtils(previous);
    start({ runtime: { errorUtils: eu.utils }, transport, spool });
    eu.report(new Error('kept'), true);
    await tick(50);
    expect(previous).toHaveBeenCalledTimes(1);
    expect(transport.requests.some((r) => r.batch.events.some((e) => e.kind === 'error'))).toBe(false);
    expect((await getHealth())!.capabilities.fatal_delivery).toBe('next_start');
  });

  it('fatalPersistTimeoutMs: 0 chains synchronously', () => {
    const previous = vi.fn();
    const eu = fakeErrorUtils(previous);
    start({ runtime: { errorUtils: eu.utils }, fatalPersistTimeoutMs: 0 });
    eu.report(new Error('x'), true);
    expect(previous).toHaveBeenCalledTimes(1);
  });

  it('a failing SDK never swallows the framework handler', () => {
    const previous = vi.fn();
    const eu = fakeErrorUtils(previous);
    const { client } = start({ runtime: { errorUtils: eu.utils } });
    client.captureException = () => {
      throw new Error('sdk bug');
    };
    const err = new Error('app error');
    eu.report(err, true);
    expect(previous).toHaveBeenCalledWith(err, true);
  });

  it('is installed once per runtime: a second install swaps the owner instead of stacking wrappers', async () => {
    const previous = vi.fn();
    const eu = fakeErrorUtils(previous);
    const mk = () => {
      const transport = new FakeTransport();
      return { transport, client: new ArgusClient({ transport, healthIntervalMs: 0, sessions: false }) };
    };
    const a = mk();
    const b = mk();
    const first = installGlobalErrorHandler(a.client, eu.utils);
    const wrapper = eu.current();
    const second = installGlobalErrorHandler(b.client, eu.utils);
    expect(eu.current()).toBe(wrapper);
    expect(eu.sets()).toBe(1);
    eu.report(new Error('once'), false);
    await a.client.flush();
    await b.client.flush();
    expect(previous).toHaveBeenCalledTimes(1);
    expect(a.transport.events).toHaveLength(0);
    expect(errorsOf(b.transport.events)).toHaveLength(1);
    first.uninstall(); // stale owner: must not remove the live hook
    expect(eu.current()).toBe(wrapper);
    second.uninstall();
    expect(eu.current()).toBe(previous);
  });

  it('re-init does not stack: one error → one event, previous handler called once', async () => {
    const previous = vi.fn();
    const eu = fakeErrorUtils(previous);
    start({ runtime: { errorUtils: eu.utils } });
    const { events } = start({ runtime: { errorUtils: eu.utils } });
    eu.report(new Error('after re-init'), false);
    expect(previous).toHaveBeenCalledTimes(1);
    expect(errorsOf(await events())).toHaveLength(1);
  });

  it('stays in the chain as a pass-through when someone wrapped us before close()', () => {
    const previous = vi.fn();
    const eu = fakeErrorUtils(previous);
    start({ runtime: { errorUtils: eu.utils } });
    const ours = eu.current()!;
    const outer: GlobalErrorHandler = (e, f) => ours(e, f);
    eu.utils.setGlobalHandler(outer);
    close();
    expect(eu.current()).toBe(outer);
    eu.report(new Error('late'), false);
    expect(previous).toHaveBeenCalledTimes(1);
  });

  it('reports the hook as missing when ErrorUtils does not exist', async () => {
    start({ runtime: { errorUtils: null } });
    expect((await getHealth())!.capabilities.js_global_handler).toBe(false);
  });

  it('the same Error via error boundary and global handler is one event with one capture id', async () => {
    const eu = fakeErrorUtils(vi.fn());
    const { events } = start({ runtime: { errorUtils: eu.utils } });
    const err = new Error('render failed for a@b.co');
    const boundary = new ArgusErrorBoundary({});
    const states: unknown[] = [];
    boundary.setState = ((s: unknown) => void states.push(s)) as typeof boundary.setState;
    boundary.componentDidCatch(err, { componentStack: '\n    in Offer (user a@b.co)\n    in App' });
    eu.report(err, false);
    const errors = errorsOf(await events());
    expect(errors).toHaveLength(1);
    expect(errors[0]!.exception.mechanism).toBe('error_boundary');
    expect((errors[0]!.exception as unknown as { component_stack: string }).component_stack).toContain('in Offer (user [email])');
    expect(states).toEqual([{ captureId: errors[0]!.exception.capture_id }]);
    expect(ArgusErrorBoundary.getDerivedStateFromError(err)).toEqual({ error: err, hasError: true });
  });

  it('labels a stack hermes only when it has bytecode frames', async () => {
    const eu = fakeErrorUtils(vi.fn());
    const { events } = start({ runtime: { errorUtils: eu.utils, hermesInternal: fakeHermes().hermes } });
    const bytecode = new Error('release');
    bytecode.stack = 'Error: release\n    at submitOffer (address at index.android.bundle:1:53211)\n    at anonymous (address at index.android.bundle:1:1042)';
    const source = new Error('dev');
    source.stack = 'Error: dev\n    at submitOffer (http://10.0.2.2:8081/index.bundle?platform=android:1234:17)';
    eu.report(bytecode, false);
    eu.report(source, false);
    const errors = errorsOf(await events());
    expect(errors[0]!.exception.values[0]!.stack).toMatchObject({ format: 'hermes', frames: [{ function: 'submitOffer', file: 'index.android.bundle', line: 1, column: 53211 }, {}] });
    expect(errors[1]!.exception.values[0]!.stack!.format).toBe('js');
  });
});

describe('promise rejection tracker', () => {
  it('captures unhandled rejections (Error and non-Error) and records late-handled ones', async () => {
    const { hermes, enabled } = fakeHermes();
    const { events } = start({ runtime: { hermesInternal: hermes } });
    expect(enabled).toHaveLength(1);
    expect(enabled[0]!.allRejections).toBe(true);
    enabled[0]!.onUnhandled(1, new TypeError('rejected'));
    enabled[0]!.onUnhandled(2, 'plain string');
    enabled[0]!.onUnhandled(3, { code: 7, secret: 'x' });
    enabled[0]!.onHandled(1);
    enabled[0]!.onHandled(1); // only once
    enabled[0]!.onHandled(99); // never reported as unhandled → nothing
    const all = await events();
    const errors = errorsOf(all);
    expect(errors.map((e) => [e.exception.mechanism, e.exception.handled, e.exception.values[0]!.type, e.exception.values[0]!.message])).toEqual([
      ['unhandledrejection', false, 'TypeError', 'rejected'],
      ['unhandledrejection', false, 'NonError', 'plain string'],
      ['unhandledrejection', false, 'NonError', 'Non-Error object thrown with keys: code, secret'],
    ]);
    const handled = all.filter((e) => e.name === 'argus.rejection_handled');
    expect(handled).toHaveLength(1);
    expect(handled[0]!.attributes).toEqual({ capture_id: errors[0]!.exception.capture_id, rejection_id: 1 });
    const health = (await getHealth())!;
    expect(health.capabilities).toMatchObject({ unhandled_rejections: true, rejection_tracker: 'hermes', hermes: true });
  });

  it('one telemetry owner per runtime: re-init does not enable a second tracker and only the live client reports', async () => {
    const { hermes, enabled } = fakeHermes();
    const first = start({ runtime: { hermesInternal: hermes } });
    const second = start({ runtime: { hermesInternal: hermes } });
    expect(enabled).toHaveLength(1);
    enabled[0]!.onUnhandled(1, new Error('only once'));
    expect(errorsOf(await second.events())).toHaveLength(1);
    expect(first.transport.events).toHaveLength(0);
    close();
    enabled[0]!.onUnhandled(2, new Error('after close')); // callbacks stay registered but are no-ops
    expect(errorsOf(second.transport.events)).toHaveLength(1);
  });

  it('an Error rejected and also captured explicitly yields one event', async () => {
    const { hermes, enabled } = fakeHermes();
    const { client, events } = start({ runtime: { hermesInternal: hermes } });
    const err = new Error('dup');
    client.captureException(err);
    enabled[0]!.onUnhandled(1, err);
    expect(errorsOf(await events())).toHaveLength(1);
  });

  it('never claims coverage when the tracker API is unavailable', async () => {
    for (const hermesInternal of [null, {}, { hasPromise: () => false, enablePromiseRejectionTracker: vi.fn() }] as (HermesInternalLike | null)[]) {
      start({ runtime: { hermesInternal } });
      const health = (await getHealth())!;
      expect(health.capabilities).toMatchObject({ unhandled_rejections: false, rejection_tracker: 'unavailable' });
    }
    expect((await (start({ collect: { unhandledRejections: false } }), getHealth()))!.capabilities.rejection_tracker).toBe('disabled');
  });

  it('uses an injected tracking module when Hermes Promise is not in use', async () => {
    const enabled: RejectionTrackerOptions[] = [];
    const { events } = start({ runtime: { hermesInternal: null, rejectionTracking: { enable: (o) => void enabled.push(o) } } });
    enabled[0]!.onUnhandled(1, new Error('polyfill'));
    expect(errorsOf(await events())).toHaveLength(1);
    expect((await getHealth())!.capabilities.rejection_tracker).toBe('polyfill');
  });

  it('keeps a dev warning because enabling the tracker replaces the framework one', () => {
    const transport = new FakeTransport();
    const client = new ArgusClient({ transport, healthIntervalMs: 0, sessions: false });
    const { hermes, enabled } = fakeHermes();
    const warn = vi.fn();
    installRejectionTracker(client, { hermes, warn });
    enabled[0]!.onUnhandled(4, new Error('dev'));
    expect(warn).toHaveBeenCalledWith('Possible unhandled promise rejection (id: 4): dev');
  });
});
