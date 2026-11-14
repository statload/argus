import { afterEach, describe, expect, it } from 'vitest';
import { deviceStorage, storageChecks, type DeviceStorage } from '../src/setup/doctor';

const none: DeviceStorage = { found: [], listed: true };
const g = globalThis as Record<string, unknown>;
const saved = { indexedDB: g.indexedDB, localStorage: g.localStorage, sessionStorage: g.sessionStorage, document: g.document };
afterEach(() => Object.assign(g, saved));

describe('doctor, in the page: what the SDK stored on the device', () => {
  it('disabled without a DSN and nothing stored: "SDK disabled: no DSN; nothing stored on this device"', () => {
    const [check] = storageChecks({ enabled: false, disabled_reason: 'no_dsn', capabilities: {} }, none, 'http://app');
    expect(check).toMatchObject({ id: 'app:device_storage', status: 'pass', detail: 'SDK disabled: no DSN; nothing stored on this device' });
  });

  it('disabled but the origin holds an Argus database (an older SDK): a warning', () => {
    const [check] = storageChecks({ enabled: false, disabled_reason: 'no_dsn', capabilities: {} }, { found: ['IndexedDB argus-spool-default'], listed: true }, 'http://app');
    expect(check).toMatchObject({ status: 'warn', detail: 'SDK disabled: no DSN, but stored on this device: IndexedDB argus-spool-default' });
  });

  it('consent withheld is reported like disabled; enabled lists what is stored', () => {
    expect(storageChecks({ enabled: true, capabilities: { consent: 'withheld' } }, none, 'p')[0]!.detail).toBe('consent withheld; nothing stored on this device');
    const [enabled] = storageChecks({ enabled: true, capabilities: {} }, { found: ['IndexedDB argus-spool-x1', 'sessionStorage argus.session.v1'], listed: true }, 'p');
    expect(enabled).toMatchObject({ status: 'pass', detail: 'stored on this device: IndexedDB argus-spool-x1, sessionStorage argus.session.v1' });
  });

  it('a browser that cannot list its databases leaves that part unknown', () => {
    expect(storageChecks({ enabled: false, disabled_reason: 'no_dsn', capabilities: {} }, { found: [], listed: false }, 'p')[0]!.status).toBe('unknown');
  });

  it('the in-page probe lists by name only and opens nothing', async () => {
    let opened = 0;
    const store = (keys: Record<string, string>) => Object.assign(Object.create(null), keys) as Storage;
    Object.assign(g, {
      indexedDB: { databases: async () => [{ name: 'argus-spool-default' }, { name: 'app-db' }], open: () => void opened++ },
      localStorage: store({ theme: 'dark' }),
      sessionStorage: store({ 'argus.session.v1': '{}', other: '1' }),
      document: { cookie: 'a=1; argus_x=2; argusy=3' },
    });
    expect(await deviceStorage()).toEqual({ found: ['IndexedDB argus-spool-default', 'sessionStorage argus.session.v1', 'cookie argus_x'], listed: true });
    expect(opened).toBe(0);
    // Serialized into the page by the doctor: it must not depend on anything outside itself.
    expect(deviceStorage.toString()).not.toMatch(/\bimport\b|require\(/);
  });
});
