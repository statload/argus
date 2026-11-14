import { afterEach, describe, expect, it } from 'vitest';
import { MemorySpool, type ArgusEvent } from '@getargus/core';
import { close, getHealth, identify, ready, reset, startOperation, toCrashEvent, withOperation, SqliteSpool } from '../src/index';
import { nativeLossReason } from '../src/native';
import { FakeNative, FakeTransport, crashReport, networkError, nodeSqliteDriver, respond, start, tick } from './util';

const ID_A = '7b0c1c1e-6f0a-5c1e-9a55-0d5a3c1f2a10';
const ID_B = '7b0c1c1e-6f0a-5c1e-9a55-0d5a3c1f2a11';
const crashes = (t: FakeTransport) => t.events.filter((e) => e.kind === 'crash') as ArgusEvent[];

async function settle(client: { flush(): Promise<boolean> }): Promise<void> {
  await ready();
  await client.flush();
  await tick(5);
}

afterEach(() => close());

describe('crash drain → ingest → native ACK only after the server ACK', () => {
  it('sends every drained report as a stripped crash event of the CRASHED run and acks after acceptance', async () => {
    const native = new FakeNative([
      crashReport(ID_A),
      crashReport(ID_B, {
        disposition: 'observation',
        platform: 'android',
        process_run_id: undefined,
        report: { format: 'android_exit_info', version: '1', payload: { reason: 'ANR', matched_uncaught_event_id: null } },
        uncertain_reasons: ['run_unknown'],
      }),
    ]);
    const { client, transport } = start({ native, environment: 'production', release: 'app@2.0.0+9', artifactSetId: 'current-set' });
    await settle(client);
    const sent = crashes(transport);
    expect(sent.map((e) => e.event_id)).toEqual([ID_A, ID_B]);
    const a = sent[0]!;
    expect(a.kind).toBe('crash');
    // Context of the crashed run, never of the uploading run.
    expect(a).toMatchObject({ process_run_id: 'run-crashed', session_id: 'session-crashed', subject_id: 'user-crashed', artifact_set_id: 'ios-1.0.0-1-embedded', release: 'app@1.0.0+1', platform: 'ios', environment: 'production' });
    expect(a.report).toMatchObject({ format: 'kscrash_json', version: '2.0.0' });
    expect(a.crash_context).toMatchObject({ collector_report_id: `r-${ID_A}`, uncertain: false });
    for (const e of sent) {
      for (const k of ['disposition', 'duplicate_of_event_id', 'uncertain_reasons', 'report_trimmed', 'runtime_id', 'sequence']) expect(e).not.toHaveProperty(k);
    }
    expect(sent[1]!.process_run_id).toBeUndefined();
    // One native ACK per confirmed delivery cycle, with exactly the confirmed ids.
    expect(native.acked.flat().sort()).toEqual([ID_A, ID_B]);
    expect(native.reports).toEqual([]);
    expect(native.calls.indexOf('install')).toBeLessThan(native.calls.indexOf('getRunInfo'));
    expect(native.calls.indexOf('drainReports')).toBeLessThan(native.calls.indexOf('ackReports'));
  });

  it('ACK lost after server commit → restart re-sends the SAME event_id and the report is acked exactly once', async () => {
    const native = new FakeNative([crashReport(ID_A)]);
    const durable = new MemorySpool(); // stands in for the on-disk spool across the restart
    const committed = new Set<string>();

    // Run 1: the server commits but the response never arrives.
    const t1 = new FakeTransport();
    t1.fallback = (req) => {
      for (const e of req.batch.events) committed.add(e.event_id);
      return networkError(req);
    };
    const run1 = start({ native, transport: t1, spool: durable });
    await settle(run1.client);
    expect(crashes(t1).map((e) => e.event_id)).toEqual([ID_A]);
    expect(native.acked).toEqual([]); // no server ACK → the device keeps the report
    expect(native.reports).toHaveLength(1);
    close();

    // Run 2 (app restarted): same spool, same native store. The server answers `duplicate`.
    const t2 = new FakeTransport();
    t2.fallback = (req) => ({ type: 'response', status: 200, response: respond(req.batch, (id) => (committed.has(id) ? 'duplicate' : 'accepted')) });
    const run2 = start({ native, transport: t2, spool: durable });
    await settle(run2.client);
    expect(new Set(crashes(t2).map((e) => e.event_id))).toEqual(new Set([ID_A]));
    expect(native.acked).toEqual([[ID_A]]);
    expect(native.reports).toEqual([]);
    close();

    // Run 3: nothing left to drain, nothing re-sent, no further ACK.
    const t3 = new FakeTransport();
    const run3 = start({ native, transport: t3, spool: durable });
    await settle(run3.client);
    expect(crashes(t3)).toEqual([]);
    expect(native.acked).toEqual([[ID_A]]);
  });

  it('offline restart with a real SQLite spool: the crash event is stored once and delivered later with the same id', async () => {
    const native = new FakeNative([crashReport(ID_A)]);
    const driver = nodeSqliteDriver();
    const offline = new FakeTransport();
    offline.fallback = networkError;
    const run1 = start({ native, transport: offline, persist: true, sqlite: driver });
    await settle(run1.client);
    expect(native.acked).toEqual([]);
    close();
    const online = new FakeTransport();
    const run2 = start({ native, transport: online, persist: true, sqlite: driver });
    await settle(run2.client);
    await settle(run2.client);
    expect(crashes(online).map((e) => e.event_id)).toEqual([ID_A]); // drained again, but one row → one send
    expect(native.acked).toEqual([[ID_A]]);
    expect((await getHealth())!.storage).toBe('sqlite');
    const spool = await SqliteSpool.open(driver);
    expect((await spool.peekBatch({ maxEvents: 50, maxBytes: 1e9 })).filter((r) => r.kind === 'crash')).toEqual([]);
  });

  it('retryable and rejected results are not ACKs; a mixed batch acks only the confirmed id', async () => {
    const native = new FakeNative([crashReport(ID_A), crashReport(ID_B)]);
    const transport = new FakeTransport();
    transport.fallback = (req) => ({
      type: 'response',
      status: 200,
      response: respond(req.batch, (id) => (id === ID_A ? 'accepted' : id === ID_B ? 'rejected' : 'accepted'), 'invalid_schema'),
    });
    const { client } = start({ native, transport });
    await settle(client);
    expect(native.acked).toEqual([[ID_A]]);
    expect(native.reports.map((r) => r.event_id)).toEqual([ID_B]);
    expect((await getHealth())!.dropped['rejected:invalid_schema']).toBe(1);
  });

  it('a failing native ACK is reported in health and retried on the next start', async () => {
    const native = new FakeNative([crashReport(ID_A)]);
    native.failAck = true;
    const run1 = start({ native });
    await settle(run1.client);
    expect(native.reports).toHaveLength(1);
    expect((await getHealth())!.capabilities).toMatchObject({ native_bridge_last_error: 'ack_reports' });
    close();
    native.failAck = false;
    const t2 = new FakeTransport();
    t2.fallback = (req) => ({ type: 'response', status: 200, response: respond(req.batch, () => 'duplicate') });
    const run2 = start({ native, transport: t2 });
    await settle(run2.client);
    expect(native.acked).toEqual([[ID_A]]);
  });

  it('toCrashEvent: marks the exit-info companion of a tombstone and rejects unusable reports', () => {
    const companion = crashReport(ID_B, {
      disposition: 'duplicate',
      duplicate_of_event_id: ID_A,
      report: { format: 'android_exit_info', version: '1', payload: { reason: 'CRASH_NATIVE', matched_uncaught_event_id: null } },
    });
    const ev = toCrashEvent(companion)!;
    expect(ev.report!.payload).toEqual({ reason: 'CRASH_NATIVE', matched_uncaught_event_id: null, matched_event_id: ID_A });
    expect((companion.report as { payload: object }).payload).not.toHaveProperty('matched_event_id'); // input untouched
    // Already matched to the uncaught-handler report: the payload says so, nothing is added.
    const matched = crashReport(ID_B, {
      disposition: 'duplicate',
      duplicate_of_event_id: ID_A,
      report: { format: 'android_exit_info', version: '1', payload: { matched_uncaught_event_id: ID_A } },
    });
    expect(toCrashEvent(matched)!.report!.payload).toEqual({ matched_uncaught_event_id: ID_A });
    expect(toCrashEvent({ event_id: ID_A, occurred_at: 'x' })).toBeUndefined();
    expect(toCrashEvent({ occurred_at: 'x', report: {} } as never)).toBeUndefined();
  });
});

describe('context mirror and identity', () => {
  it('stamps the native process run and mirrors session / artifact set / release', async () => {
    const native = new FakeNative();
    const { client, events } = start({ native, sessions: true, release: 'app@2.0.0+9', artifactSetId: 'ota-set-1', collect: { lifecycle: true } });
    await ready();
    client.track('offer.viewed');
    const all = await events();
    const cold = all.find((e) => e.name === 'app.cold_start')!;
    expect(cold.process_run_id).toBe('run-current');
    expect(all.find((e) => e.name === 'offer.viewed')).toMatchObject({ process_run_id: 'run-current', artifact_set_id: 'ota-set-1', platform: 'ios' });
    await tick();
    const merged = Object.assign({}, ...native.contexts.map((c) => c.patch));
    expect(merged).toMatchObject({ artifact_set_id: 'ota-set-1', release: 'app@2.0.0+9', session_id: client.getSessionId() });
    const health = (await getHealth())!;
    expect(health.capabilities).toMatchObject({
      native_module: true,
      native_crash_capture: true,
      native_installed_before_js: true,
      native_ios_kscrash: true,
      native_android_uncaught: false,
      native_pending_reports: 0,
      native_crash_store_bytes: 15,
      native_collector: 'kscrash@2.0.0',
      artifact_set_source: 'option',
    });
  });

  it('identify is a critical native write; unchanged values are not re-sent', async () => {
    const native = new FakeNative();
    const { client } = start({ native });
    await ready();
    native.contexts.length = 0;
    expect(await identify('user-1')).toBe(true);
    expect(native.contexts).toEqual([{ patch: { subject_id: 'user-1' }, critical: true }]);
    client.track('a');
    client.track('b');
    await client.flush();
    await tick();
    expect(native.contexts).toHaveLength(1);
  });

  it('a subject set directly on the client is still mirrored (critical) with the next event', async () => {
    const native = new FakeNative();
    const { client } = start({ native });
    await ready();
    native.contexts.length = 0;
    client.identify('user-direct');
    client.track('x');
    await tick();
    expect(native.contexts).toEqual([{ patch: { subject_id: 'user-direct' }, critical: true }]);
  });

  it('logout: native identity epoch bump is issued BEFORE the JS scope is cleared, and the new session is persisted after it', async () => {
    const native = new FakeNative();
    const { client } = start({ native, sessions: true });
    await ready();
    await identify('user-1');
    client.track('before');
    const oldSession = client.getSessionId();
    const seen: { subject: string | undefined; session: string | undefined }[] = [];
    native.onReset = () => seen.push({ subject: client.getSubjectId(), session: client.getSessionId() });
    await tick(); // let earlier native writes finish: an idle bridge issues the reset synchronously
    native.calls.length = 0;
    native.contexts.length = 0;
    // No await between the two statements: the native call must already be on its way.
    const done = reset();
    expect(native.calls[0]).toBe('resetIdentity');
    expect(seen).toEqual([{ subject: 'user-1', session: oldSession }]); // JS scope still intact at that moment
    expect(client.getSubjectId()).toBeUndefined(); // …and cleared synchronously afterwards
    expect(client.getSessionId()).not.toBe(oldSession);
    await done;
    await tick();
    // Everything written to native after the reset belongs to the new scope.
    expect(native.calls.filter((c) => c !== 'getCaptureHealth')).toEqual(['resetIdentity', 'persistContext']);
    expect(native.contexts).toEqual([{ patch: { session_id: client.getSessionId() }, critical: true }]);
    // The next user is identified right away and is not undone by the reset.
    await identify('user-2');
    expect(client.getSubjectId()).toBe('user-2');
    expect(native.contexts.at(-1)).toEqual({ patch: { subject_id: 'user-2', session_id: client.getSessionId() }, critical: true });
  });

  it('logout while native writes are still queued: the reset keeps its place in the native call order', async () => {
    const native = new FakeNative();
    const { client } = start({ native, sessions: true });
    await ready();
    await tick();
    native.calls.length = 0;
    void identify('user-1'); // in flight
    client.track('x'); // queues a session write behind it
    const done = reset();
    await identify('user-2');
    await done;
    await tick();
    const order = native.calls.filter((c) => c !== 'getCaptureHealth');
    const resetAt = order.indexOf('resetIdentity');
    expect(resetAt).toBeGreaterThan(0);
    // Whatever was written for user-1 precedes the reset; user-2 comes strictly after it.
    const patches = native.contexts.map((c) => c.patch.subject_id).filter(Boolean);
    expect(patches).toEqual(['user-1', 'user-2']);
    expect(order.slice(resetAt + 1).every((c) => c === 'persistContext')).toBe(true);
    expect(order.lastIndexOf('persistContext')).toBeGreaterThan(resetAt);
  });

  it('operations: once a critical start is `persisted`, its start event is in the durable queue too', async () => {
    const native = new FakeNative();
    const put: string[] = [];
    const spool = new MemorySpool();
    const slow = {
      kind: 'slow',
      put: async (records: Parameters<MemorySpool['put']>[0]) => {
        await tick(30); // a SQLite write that takes a while
        put.push(...records.map((r) => r.event.name ?? r.kind));
        return spool.put(records);
      },
      peekBatch: spool.peekBatch.bind(spool),
      ack: spool.ack.bind(spool),
      delete: spool.delete.bind(spool),
      size: spool.size.bind(spool),
      prune: spool.prune.bind(spool),
    };
    start({ native, spool: slow });
    await ready();
    const op = startOperation('checkout.pay', { cart: 'C1' }, { critical: true });
    expect(await op.persisted).toBe(true);
    // A crash may follow right now: the event that says what the operation was must survive it.
    expect(put).toContain('checkout.pay.started');
  });

  it('operations: critical start is durable, finish restores the enclosing operation or clears', async () => {
    const native = new FakeNative();
    start({ native });
    await ready();
    native.contexts.length = 0;
    const outer = startOperation('checkout');
    const inner = startOperation('payment.charge', { amount: 5 }, { critical: true });
    expect(await inner.persisted).toBe(true);
    inner.succeed();
    outer.fail('E_DECLINED');
    outer.fail('again'); // finished handles are inert
    await tick();
    expect(native.contexts).toEqual([
      { patch: { operation_id: outer.operation_id }, critical: false },
      { patch: { operation_id: inner.operation_id }, critical: true },
      { patch: { operation_id: outer.operation_id }, critical: false },
      { patch: { operation_id: null }, critical: false },
    ]);
  });

  it('operations: the critical flag reaches the server on the operation events', async () => {
    const { events } = start({ native: new FakeNative() });
    await ready();
    startOperation('payment.charge', { amount: 5 }, { critical: true }).succeed();
    startOperation('browse').succeed();
    const all = await events();
    const by = (name: string) => all.find((e) => e.name === name)!;
    const at = { operation_started_at: by('payment.charge.started').occurred_at };
    expect(by('payment.charge.started').attributes).toEqual({ amount: 5, critical: true, operation_event: 'start', ...at });
    expect(by('payment.charge.completed').attributes).toEqual({ amount: 5, critical: true, operation_event: 'result', ...at });
    expect(by('browse.started').attributes).toEqual({ operation_event: 'start', operation_started_at: by('browse.started').occurred_at });
  });
});

describe('withOperation (React Native)', () => {
  it('mirrors the run into the native context while fn runs; value and error pass through unchanged', async () => {
    const native = new FakeNative();
    const { events } = start({ native });
    await ready();
    native.contexts.length = 0;
    const value = { sent: true };
    let id = '';
    const out = await withOperation('offer.submit', async (op) => {
      id = op.operation_id;
      expect(await op.persisted).toBe(true);
      return value;
    }, { critical: true });
    expect(out).toBe(value);
    const err = new Error('declined');
    expect(() =>
      withOperation('offer.withdraw', () => {
        throw err;
      }),
    ).toThrow(err);
    await tick();
    expect(native.contexts.slice(0, 2)).toEqual([
      { patch: { operation_id: id }, critical: true },
      { patch: { operation_id: null }, critical: false },
    ]);
    expect(native.contexts[native.contexts.length - 1]).toEqual({ patch: { operation_id: null }, critical: false });
    const all = await events();
    expect(all.find((e) => e.name === 'offer.submit.completed')).toMatchObject({ operation_id: id, attributes: { critical: true, operation_event: 'result' } });
    expect(all.find((e) => e.name === 'offer.withdraw.failed')).toMatchObject({ outcome: 'error' });
  });
});

describe('native module unavailable', () => {
  it('JS capture keeps working and health says native capture is absent', async () => {
    for (const native of [null, Object.assign(new FakeNative([crashReport(ID_A)]), { available: false })]) {
      const { client, events } = start({ native, collect: { lifecycle: true } });
      await ready();
      client.captureException(new Error('js still works'));
      expect(await identify('u')).toBe(false);
      await reset();
      const op = startOperation('op', undefined, { critical: true });
      expect(await op.persisted).toBe(false);
      op.succeed();
      const all = await events();
      expect(all.some((e) => e.kind === 'error')).toBe(true);
      expect(all.some((e) => e.name === 'app.cold_start')).toBe(true);
      expect(all.some((e) => e.kind === 'crash')).toBe(false);
      expect(all.every((e) => e.process_run_id === undefined)).toBe(true);
      const health = (await getHealth())!;
      expect(health.capabilities).toMatchObject({ native_module: false, native_crash_capture: false });
      if (native) expect(native.calls).toEqual([]);
      close();
    }
  });

  it('a native module that throws on every call degrades without breaking init', async () => {
    const native = new FakeNative();
    native.install = async () => {
      throw new Error('ERR_ARGUS_NATIVE_UNAVAILABLE');
    };
    native.getRunInfo = native.install;
    native.drainReports = native.install as never;
    const { client, events } = start({ native });
    await ready();
    client.track('still.fine');
    expect((await events()).some((e) => e.name === 'still.fine')).toBe(true);
    expect((await getHealth())!.capabilities.native_bridge_errors).toBeGreaterThan(0);
  });
});

describe('native losses reach sdk.health dropped', () => {
  it('reports removed without sending are drops, counted once per increase; bookkeeping counters are not', async () => {
    const native = new FakeNative();
    native.counters = {
      'core_report_dropped:too_large': 2,
      exit_report_dropped_quota: 1,
      exit_report_corrupt: 1,
      uncaught_record_corrupt: 1,
      consent_report_deleted: 3,
      runs_pruned: 4,
      'exit_ignored:USER_REQUESTED': 2,
      ack_unknown_id: 1,
      'error:core_call': 1,
    };
    const { client } = start({ native });
    await settle(client);
    let dropped = (await getHealth())!.dropped;
    expect(dropped).toMatchObject({
      'native_report_dropped:too_large': 2,
      'native_report_dropped:quota': 1,
      'native_report_dropped:corrupt': 1,
      'native_report_dropped:uncaught_corrupt': 1,
      consent: 3,
    });
    expect(Object.keys(dropped).filter((k) => /pruned|ignored|ack|error/.test(k))).toEqual([]);
    // A second refresh with unchanged counters adds nothing; an increase adds the difference.
    dropped = (await getHealth())!.dropped;
    expect(dropped['native_report_dropped:quota']).toBe(1);
    native.counters.exit_report_dropped_quota = 3;
    dropped = (await getHealth())!.dropped;
    expect(dropped['native_report_dropped:quota']).toBe(3);
  });

  it('maps every loss counter and bounds the reason a native side passes through', () => {
    expect(nativeLossReason('core_report_dropped:invalid_event')).toBe('native_report_dropped:invalid_event');
    expect(nativeLossReason('core_report_dropped:We!rd Reason')).toBe('native_report_dropped:we_rd_reason');
    expect(nativeLossReason('core_report_kept:spool_error')).toBeUndefined();
    expect(nativeLossReason('uncaught_record_oversized')).toBe('native_report_dropped:uncaught_oversized');
    expect(nativeLossReason('tombstone_unavailable')).toBeUndefined();
    expect(nativeLossReason('context_write_skipped')).toBeUndefined();
  });
});
