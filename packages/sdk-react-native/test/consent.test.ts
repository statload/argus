import { afterEach, describe, expect, it } from 'vitest';
import { captureException, close, getDiagnostics, getHealth, ready, setConsent } from '../src/index';
import { FakeNative, FakeTransport, crashReport, networkError, start, tick } from './util';

const ID_A = '7b0c1c1e-6f0a-5c1e-9a55-0d5a3c1f2a20';
const ID_B = '7b0c1c1e-6f0a-5c1e-9a55-0d5a3c1f2a21';

/**
 * The native side of consent as `@getargus/expo` implements it: the decision is persisted, every
 * run records the consent it had, and a report is deleted unsent when consent is withheld now or
 * was withheld when its run ended (`ConsentPolicy.mustDelete` in Swift and Kotlin).
 */
class ConsentNative extends FakeNative {
  consent: 'granted' | 'withheld' | undefined;
  runConsent = new Map<string, 'granted' | 'withheld'>();
  deleted: string[] = [];
  consentCalls: boolean[] = [];

  async setConsent(granted: boolean) {
    this.calls.push('setConsent');
    this.consentCalls.push(granted);
    this.consent = granted ? 'granted' : 'withheld';
    this.runConsent.set(String(this.runInfo.process_run_id), this.consent);
    if (!granted) this.purge();
    return { consent: this.consent, durable: true };
  }
  private purge() {
    const keep = this.reports.filter((r) => !(this.consent === 'withheld' || this.runConsent.get(String(r.process_run_id)) === 'withheld'));
    this.deleted.push(...this.reports.filter((r) => !keep.includes(r)).map((r) => r.event_id));
    this.reports = keep;
  }
  override async drainReports() {
    this.purge();
    return super.drainReports();
  }
}

async function settle(client: { flush(): Promise<boolean> }): Promise<void> {
  await ready();
  await client.flush();
  await tick(5);
}

afterEach(() => close());

describe('consent', () => {
  it('without a consent option nothing changes: no native call, reports are sent', async () => {
    const native = new ConsentNative([crashReport(ID_A)]);
    const { client, transport } = start({ native });
    await settle(client);
    expect(native.consentCalls).toEqual([]);
    expect(transport.events.filter((e) => e.kind === 'crash').map((e) => e.event_id)).toEqual([ID_A]);
  });

  it('withheld at init: native code learns it BEFORE the drain, reports are deleted unsent, JS events are dropped', async () => {
    const native = new ConsentNative([crashReport(ID_A)]);
    const { client, transport } = start({ native, consent: 'withheld' });
    captureException(new Error('while consent is withheld'));
    await settle(client);
    expect(native.calls.indexOf('setConsent')).toBeGreaterThan(-1);
    expect(native.calls.indexOf('setConsent')).toBeLessThan(native.calls.indexOf('drainReports'));
    expect(native.deleted).toEqual([ID_A]);
    expect(transport.events).toEqual([]);
    const h = await getHealth();
    expect(h!.capabilities.consent).toBe('withheld');
    expect(h!.dropped.consent).toBeGreaterThanOrEqual(1);
  });

  it('withheld: no sdk.health self-report is sent, and getDiagnostics names the state', async () => {
    const native = new ConsentNative([]);
    const { client, transport } = start({ native, consent: 'withheld', healthIntervalMs: 0 });
    await ready();
    await client.emitHealth();
    await client.flush();
    await tick(5);
    expect(transport.events.filter((e) => e.kind === 'health')).toEqual([]);
    const before = (await getHealth())!.dropped.consent ?? 0;
    await client.emitHealth(); // skipped, not dropped: the self-report does not count itself
    expect((await getHealth())!.dropped.consent ?? 0).toBe(before);
    const d = await getDiagnostics();
    expect(d.problems.map((p) => p.code)).toContain('consent_withheld');
  });

  it('withdrawing at run time clears what is queued and drops what follows', async () => {
    const transport = new FakeTransport();
    const online = transport.fallback;
    transport.fallback = networkError;
    const native = new ConsentNative([]);
    const { client } = start({ native, transport, consent: 'granted' });
    await ready();
    captureException(new Error('queued while offline'));
    await client.flush();
    await tick(5);
    expect(await setConsent('withheld')).toBe(true);
    captureException(new Error('after withdrawal'));
    await tick(5);
    const before = transport.requests.length;
    transport.fallback = online;
    await client.flush();
    await tick(5);
    // Nothing is sent once consent is withdrawn: neither what was queued nor what came after.
    expect(transport.requests.slice(before).flatMap((r) => r.batch.events).filter((e) => e.kind === 'error')).toEqual([]);
    expect(native.consentCalls).toEqual([true, false]);
    expect((await getHealth())!.dropped.consent).toBeGreaterThanOrEqual(2);
  });

  it('a report of a run that ended while consent was withheld is never sent, even after consent is granted again', async () => {
    const native = new ConsentNative([crashReport(ID_A, { process_run_id: 'run-old-withheld' }), crashReport(ID_B, { process_run_id: 'run-old-granted' })]);
    native.runConsent.set('run-old-withheld', 'withheld');
    native.runConsent.set('run-old-granted', 'granted');
    const { client, transport } = start({ native, consent: 'granted' });
    await settle(client);
    expect(native.deleted).toEqual([ID_A]);
    expect(transport.events.filter((e) => e.kind === 'crash').map((e) => e.event_id)).toEqual([ID_B]);
  });
});
