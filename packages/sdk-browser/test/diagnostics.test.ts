import 'fake-indexeddb/auto';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { close, getDiagnostics, init } from '../src/index';

afterEach(() => {
  close();
  vi.restoreAllMocks();
});

function violation(blockedURI: string): Event {
  const e = new Event('securitypolicyviolation');
  Object.assign(e, { blockedURI, effectiveDirective: 'connect-src', violatedDirective: 'connect-src' });
  return e;
}

describe('browser diagnostics', () => {
  it('a CSP violation for the ingest origin is named, with the directive to change; other violations are not', async () => {
    window.fetch = vi.fn(async () => {
      throw new TypeError('Failed to fetch');
    }) as unknown as typeof fetch;
    init({ dsn: 'https://argus_pk_abcdef@ingest.argus.test', release: 'web@1', artifactSetId: 'web-1', healthIntervalMs: 0 });
    document.dispatchEvent(violation('https://cdn.example.com/x.js'));
    expect((await getDiagnostics()).capabilities.csp_blocked).toBeUndefined();
    document.dispatchEvent(violation('https://ingest.argus.test/v1/events'));
    const d = await getDiagnostics();
    expect(d.capabilities.csp_blocked).toBe('connect-src');
    expect(d.transport.last_failure_detail).toBe('csp');
    const p = d.problems.find((x) => x.code === 'csp_blocked');
    expect(p?.fix).toBe('add https://ingest.argus.test to the connect-src directive of the CSP');
    expect(d.config.dsn).toBe('https://argus_pk_abcd…@ingest.argus.test');
    expect(d.runtime.page?.origin).toBe(window.location.origin);
  });

  it('DSN missing at runtime in the browser: disabled, no_dsn', async () => {
    init({ dsn: '', release: 'web@1' } as never);
    const d = await getDiagnostics();
    expect(d.enabled).toBe(false);
    expect(d.problems.map((p) => p.code)).toContain('no_dsn');
  });
});
