import 'fake-indexeddb/auto';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { deviceContext } from '../src/device';
import { FakeTransport } from '../../sdk-core/test/helpers';
import { captureException, close, flush, init } from '../src/index';

const nav = (over: Record<string, unknown>) => ({ language: 'tr-TR', userAgent: '', ...over }) as unknown as Navigator;

describe('deviceContext', () => {
  it('reads the language, the time zone, the browser family and major version, and the connection type', () => {
    const tz = Intl.DateTimeFormat().resolvedOptions().timeZone;
    expect(deviceContext(nav({ userAgentData: { brands: [{ brand: 'Not.A/Brand', version: '99' }, { brand: 'Chromium', version: '131' }, { brand: 'Google Chrome', version: '131.0.6778.86' }] }, connection: { effectiveType: '3g' } })))
      .toEqual({ locale: 'tr-TR', timezone: tz, browser: 'Chrome', browser_version: '131', connection: '3g' });
    const ua = (userAgent: string) => deviceContext(nav({ userAgent }));
    expect(ua('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15')).toMatchObject({ browser: 'Safari', browser_version: '18' });
    expect(ua('Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1')).toMatchObject({ browser: 'Safari', browser_version: '18' });
    expect(ua('Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0')).toMatchObject({ browser: 'Firefox', browser_version: '133' });
    expect(ua('Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.2903.70')).toMatchObject({ browser: 'Edge', browser_version: '131' });
    expect(ua('Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36')).toMatchObject({ browser: 'Chrome', browser_version: '131' });
    // Nothing recognisable: nothing guessed; odd values are left out, not cut.
    const odd = deviceContext(nav({ language: 'x'.repeat(80), userAgent: 'curl/8' }));
    expect(odd.locale).toBeUndefined();
    expect(odd.browser).toBeUndefined();
    expect(Object.values(odd).every((v) => v !== undefined)).toBe(true);
  });
});

describe('device context on events', () => {
  afterEach(() => {
    close();
    vi.restoreAllMocks();
  });

  it('is on every event unless turned off, and what the app passes wins', async () => {

    let transport = new FakeTransport();
    init({ transport: transport as never, persist: false, healthIntervalMs: 0, release: 'shop@3.1.0', environment: 'production', device: { model: 'kiosk-7' } });
    captureException(new TypeError('Cannot read properties of undefined (reading \'percent\')'));
    await flush();
    const batches: any[] = transport.batches;
    const device = batches[0].defaults?.device ?? batches[0].events[0].device;
    expect(device).toMatchObject({ model: 'kiosk-7', timezone: Intl.DateTimeFormat().resolvedOptions().timeZone });
    expect(typeof device.locale).toBe('string');
    // The batch this SDK sends, as the server's tests replay it (fixtures/wire-compat).
    if (process.env.ARGUS_WRITE_WIRE_FIXTURE === '1') {
      const file = resolve(__dirname, '../../../fixtures/wire-compat/browser-device-context.json');
      mkdirSync(dirname(file), { recursive: true });
      writeFileSync(file, JSON.stringify({ sdk: '@getargus/browser', version: 'main', captured: 'packages/sdk-browser/test/device.test.ts (happy-dom)', batches }, null, 2) + '\n');
    }
    close();
    transport = new FakeTransport();
    init({ transport: transport as never, persist: false, healthIntervalMs: 0, collect: { deviceContext: false } });
    captureException(new Error('x'));
    await flush();
    const off = (transport.batches[0] as any).defaults?.device ?? (transport.batches[0] as any).events[0].device;
    expect(off).toBeUndefined();
  });
});
