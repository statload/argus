import { describe, expect, it } from 'vitest';
import { argusBrowserConfig, argusConnectSrc, argusMetaHtml, argusMetaTags } from '../src/next';
import * as edge from '../src/next-edge';

const BROWSER = 'https://pk_browser@ingest.example.com';
const SERVER = 'https://pk_server@ingest.internal.example.com:8443';

describe('runtime browser config', () => {
  it('reads ARGUS_BROWSER_DSN, ARGUS_ENVIRONMENT and ARGUS_RELEASE when called', () => {
    const env: Record<string, string | undefined> = { ARGUS_BROWSER_DSN: BROWSER, ARGUS_ENVIRONMENT: 'staging', ARGUS_RELEASE: 'web@1.2.0', NODE_ENV: 'production' };
    expect(argusBrowserConfig({ env })).toEqual({ dsn: BROWSER, origin: 'https://ingest.example.com', environment: 'staging', release: 'web@1.2.0' });
    expect(argusMetaTags({ env })).toEqual([
      { name: 'argus-dsn', content: BROWSER },
      { name: 'argus-environment', content: 'staging' },
      { name: 'argus-release', content: 'web@1.2.0' },
    ]);
    env.ARGUS_BROWSER_DSN = 'https://pk_prod@argus.example.org'; // same code, another deployment
    expect(argusConnectSrc({ env })).toBe('https://argus.example.org');
  });

  it('does not publish ARGUS_DSN unless asked to', () => {
    const env = { ARGUS_DSN: SERVER };
    expect(argusBrowserConfig({ env })).toEqual({});
    expect(argusMetaTags({ env })).toEqual([]);
    expect(argusMetaHtml({ env })).toBe('');
    expect(argusConnectSrc({ env })).toBeUndefined();
    expect(argusBrowserConfig({ env, fallbackToServerDsn: true })).toEqual({ dsn: SERVER, origin: 'https://ingest.internal.example.com:8443' });
    // The browser variable still wins over the fallback.
    expect(argusBrowserConfig({ env: { ...env, ARGUS_BROWSER_DSN: BROWSER }, fallbackToServerDsn: true }).dsn).toBe(BROWSER);
  });

  it('explicit options win; NODE_ENV is not used as the environment', () => {
    const env = { ARGUS_BROWSER_DSN: BROWSER, ARGUS_ENVIRONMENT: 'staging', NODE_ENV: 'production' };
    expect(argusBrowserConfig({ env, dsn: SERVER, environment: 'preview', release: 'r1' })).toEqual({
      dsn: SERVER,
      origin: 'https://ingest.internal.example.com:8443',
      environment: 'preview',
      release: 'r1',
    });
    expect(argusBrowserConfig({ env: { NODE_ENV: 'production' } })).toEqual({});
  });

  it('a malformed or blank DSN publishes nothing and never throws', () => {
    expect(argusBrowserConfig({ env: { ARGUS_BROWSER_DSN: 'ingest.example.com' } })).toEqual({});
    expect(argusBrowserConfig({ env: { ARGUS_BROWSER_DSN: '  ', ARGUS_ENVIRONMENT: ' ' } })).toEqual({});
    expect(argusConnectSrc({ env: { ARGUS_BROWSER_DSN: 'https://no-key.example.com' } })).toBeUndefined();
  });

  it('argusMetaHtml escapes attribute values', () => {
    const html = argusMetaHtml({ env: { ARGUS_BROWSER_DSN: BROWSER, ARGUS_RELEASE: 'web@"1"<script>&' } });
    expect(html).toBe(
      `<meta name="argus-dsn" content="${BROWSER}"><meta name="argus-release" content="web@&quot;1&quot;&lt;script&gt;&amp;">`,
    );
  });

  it('reads process.env by default, and is exported from the Edge entry too', () => {
    const before = process.env.ARGUS_BROWSER_DSN;
    process.env.ARGUS_BROWSER_DSN = BROWSER;
    try {
      expect(argusConnectSrc()).toBe('https://ingest.example.com');
      expect(edge.argusConnectSrc()).toBe('https://ingest.example.com');
      expect(edge.argusMetaTags()[0]).toEqual({ name: 'argus-dsn', content: BROWSER });
    } finally {
      if (before === undefined) delete process.env.ARGUS_BROWSER_DSN;
      else process.env.ARGUS_BROWSER_DSN = before;
    }
  });
});
