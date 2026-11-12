import { afterEach, describe, expect, it } from 'vitest';
import type { ArgusEvent } from '@getargus/core';
import { close, getHealth, ready } from '../src/index';
import { FakeNative, FakeTransport, crashReport, start, tick } from './util';

const ID_A = '7b0c1c1e-6f0a-5c1e-9a55-0d5a3c1f2a10';
const ID_B = '7b0c1c1e-6f0a-5c1e-9a55-0d5a3c1f2a11';
const ID_C = '7b0c1c1e-6f0a-5c1e-9a55-0d5a3c1f2a12';
const ID_D = '7b0c1c1e-6f0a-5c1e-9a55-0d5a3c1f2a13';
const crashes = (t: FakeTransport) => t.events.filter((e) => e.kind === 'crash') as ArgusEvent[];

async function settle(client: { flush(): Promise<boolean> }): Promise<void> {
  await ready();
  await client.flush();
  await tick(5);
}

/** An Android uncaught-exception record whose message carries something only the app knows is secret. */
const javaCrash = (id: string, message: string) =>
  crashReport(id, {
    platform: 'android',
    report: {
      format: 'argus_android_uncaught',
      version: '1',
      payload: { thread: { name: 'main', id: 2 }, exceptions: [{ class: 'com.shop.PaymentException', message, frames: [] }], pid: 1 },
    },
  });
const messageOf = (e: ArgusEvent) => (e.report!.payload as { exceptions: { message: string }[] }).exceptions[0]!.message;

afterEach(() => close());

describe("the app's beforeSend sees drained native reports", () => {
  it('every report format passes through it before it is spooled, and its edits are what is sent', async () => {
    const native = new FakeNative([
      javaCrash(ID_A, 'charge failed for merchantRef=MR-778812 pan-suffix 4242'),
      crashReport(ID_B), // kscrash_json
      crashReport(ID_C, { platform: 'android', report: { format: 'android_exit_info', version: '1', payload: { reason: 'ANR', description: 'ref MR-1' } } }),
      crashReport(ID_D, { platform: 'android', report: { format: 'android_tombstone_pb', version: '1', payload_b64: 'AAEC' } }),
    ]);
    const seen: string[] = [];
    const sentWhenHookRan: number[] = [];
    const transport = new FakeTransport();
    const { client } = start({
      native,
      transport,
      beforeSend: (event) => {
        if (event.kind !== 'crash') return event;
        seen.push(event.report!.format);
        sentWhenHookRan.push(transport.events.length);
        // App-specific scrubbing the SDK's generic rules cannot know about.
        if (event.report!.format === 'argus_android_uncaught') {
          const payload = event.report!.payload as { exceptions: { message: string }[] };
          payload.exceptions[0]!.message = payload.exceptions[0]!.message.replace(/MR-\d+/g, '[merchant-ref]').replace(/pan-suffix \d{4}/, 'pan-suffix [redacted]');
        }
        return event;
      },
    });
    await settle(client);
    expect(seen).toEqual(['argus_android_uncaught', 'kscrash_json', 'android_exit_info', 'android_tombstone_pb']);
    expect(sentWhenHookRan).toEqual([0, 0, 0, 0]); // nothing had left the device when the hook ran
    const sent = crashes(transport);
    expect(sent).toHaveLength(4);
    expect(messageOf(sent[0]!)).toBe('charge failed for merchantRef=[merchant-ref] pan-suffix [redacted]');
    expect(JSON.stringify(transport.events)).not.toContain('MR-778812');
    expect(native.acked.flat()).toHaveLength(4);
  });

  it('the hook gets the crashed run as it is — nothing of the uploading run is stamped on first', async () => {
    const native = new FakeNative([crashReport(ID_A, { process_run_id: undefined, artifact_set_id: undefined })]);
    let given: ArgusEvent | undefined;
    const { client, transport } = start({
      native,
      artifactSetId: 'current-set',
      beforeSend: (e) => {
        if (e.kind === 'crash') given = { ...e };
        return e;
      },
    });
    await settle(client);
    expect(given).toMatchObject({ kind: 'crash', event_id: ID_A, session_id: 'session-crashed', subject_id: 'user-crashed' });
    expect(given).not.toHaveProperty('process_run_id');
    expect(given).not.toHaveProperty('artifact_set_id');
    expect(crashes(transport)[0]).not.toHaveProperty('artifact_set_id');
  });

  it('null drops the report for good: never sent, deleted natively, counted', async () => {
    const native = new FakeNative([javaCrash(ID_A, 'drop me'), crashReport(ID_B)]);
    const { client, transport } = start({ native, beforeSend: (e) => (e.event_id === ID_A ? null : e) });
    await settle(client);
    expect(crashes(transport).map((e) => e.event_id)).toEqual([ID_B]);
    expect(native.acked.flat().sort()).toEqual([ID_A, ID_B]);
    expect(native.reports).toEqual([]); // not drained and judged again on the next start
    expect((await getHealth())!.dropped.before_send).toBe(1);
  });

  it('a hook that throws fails open: the report is sent as drained, even if the hook had begun editing it', async () => {
    const native = new FakeNative([javaCrash(ID_A, 'original message')]);
    const { client, transport } = start({
      native,
      beforeSend: (e) => {
        if (e.kind !== 'crash') return e;
        (e.report!.payload as { exceptions: unknown[] }).exceptions = [];
        throw new Error('hook bug');
      },
    });
    await settle(client);
    expect(messageOf(crashes(transport)[0]!)).toBe('original message');
    expect(native.acked.flat()).toEqual([ID_A]);
  });

  it('the hook cannot change what the report is: id, kind and time are put back; a gutted event is sent as drained', async () => {
    const native = new FakeNative([crashReport(ID_A), javaCrash(ID_B, 'kept')]);
    const occurred = native.reports[0]!.occurred_at;
    const { client, transport } = start({
      native,
      beforeSend: (e) => {
        if (e.event_id === ID_A) {
          const { subject_id: _subject, ...rest } = e;
          return { ...rest, event_id: 'ffffffff-ffff-4fff-8fff-ffffffffffff', kind: 'error', occurred_at: '2001-01-01T00:00:00.000Z' } as ArgusEvent;
        }
        if (e.event_id === ID_B) return { event_id: ID_B, kind: 'crash', occurred_at: e.occurred_at } as ArgusEvent; // no report, no exception
        return e;
      },
    });
    await settle(client);
    const [a, b] = crashes(transport);
    expect(a).toMatchObject({ event_id: ID_A, kind: 'crash', occurred_at: occurred });
    expect(a).not.toHaveProperty('subject_id'); // an allowed edit: removing the subject
    expect(messageOf(b!)).toBe('kept');
    // The native ACK still finds the report: it is keyed by the id that could not be changed.
    expect(native.acked.flat().sort()).toEqual([ID_A, ID_B]);
  });

  it("the SDK's own scrubbing still runs after the hook", async () => {
    const native = new FakeNative([javaCrash(ID_A, 'x')]);
    const { client, transport } = start({
      native,
      beforeSend: (e) => {
        if (e.kind === 'crash') (e.report!.payload as { exceptions: { message: string }[] }).exceptions[0]!.message = 'mail jane@example.com';
        return e;
      },
    });
    await settle(client);
    expect(messageOf(crashes(transport)[0]!)).toBe('mail [email]');
  });

  it('without a hook nothing changes', async () => {
    const native = new FakeNative([javaCrash(ID_A, 'as drained')]);
    const { client, transport } = start({ native });
    await settle(client);
    expect(messageOf(crashes(transport)[0]!)).toBe('as drained');
  });
});
