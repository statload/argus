import 'fake-indexeddb/auto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { setClient } from '@getargus/core';
import { close, getClient, getHealth } from '../src/index';
import { initClient, readRuntimeConfig } from '../src/next';

const META_DSN = 'https://pk_meta@meta.argus.test';
const BUILD_DSN = 'https://pk_build@build.argus.test';
const OPTION_DSN = 'https://pk_option@option.argus.test';

function meta(name: string, content: string, parent: Element = document.head): HTMLMetaElement {
  const el = document.createElement('meta');
  el.setAttribute('name', name);
  el.setAttribute('content', content);
  parent.appendChild(el);
  return el;
}
function setReadyState(state: DocumentReadyState): void {
  Object.defineProperty(document, 'readyState', { value: state, configurable: true });
}
const quiet = { healthIntervalMs: 0, webVitals: false, collect: { navigation: false, fetch: false, xhr: false, lifecycle: false, errors: false } } as const;
const source = async (): Promise<unknown> => (await getHealth())?.capabilities.dsn_source;

beforeEach(() => {
  window.fetch = vi.fn(async () => new Response('{}', { status: 200 })) as unknown as typeof fetch;
});
afterEach(() => {
  close();
  setClient(undefined);
  document.querySelectorAll('meta[name^="argus-"]').forEach((el) => el.remove());
  vi.unstubAllEnvs();
  setReadyState('complete');
});

describe('initClient: where the DSN comes from', () => {
  it('explicit option → runtime meta tag → build-time NEXT_PUBLIC_ARGUS_DSN', async () => {
    vi.stubEnv('NEXT_PUBLIC_ARGUS_DSN', BUILD_DSN);
    meta('argus-dsn', META_DSN);

    let client = initClient({ dsn: OPTION_DSN, ...quiet });
    expect(client.ingestUrl).toBe('https://option.argus.test/v1/events');
    expect(await source()).toBe('option');
    close();
    setClient(undefined);

    client = initClient(quiet);
    expect(client.ingestUrl).toBe('https://meta.argus.test/v1/events');
    expect(await source()).toBe('meta');
    close();
    setClient(undefined);

    document.querySelector('meta[name="argus-dsn"]')!.remove();
    client = initClient(quiet);
    expect(client.ingestUrl).toBe('https://build.argus.test/v1/events');
    expect(await source()).toBe('build');
  });

  it('an explicit endpoint counts as explicit: the meta DSN is not mixed in', () => {
    meta('argus-dsn', META_DSN);
    const client = initClient({ endpoint: 'https://ep.argus.test', ingestKey: 'pk_ep', ...quiet });
    expect(client.ingestUrl).toBe('https://ep.argus.test/v1/events');
  });

  it('no meta tag and nothing inlined → disabled client, no throw', () => {
    const client = initClient(quiet);
    expect(client.enabled).toBe(false);
    expect(() => client.captureException(new Error('x'))).not.toThrow();
  });

  it('a malformed or empty meta DSN is ignored (falls through to the build-time DSN)', () => {
    vi.stubEnv('NEXT_PUBLIC_ARGUS_DSN', BUILD_DSN);
    const tag = meta('argus-dsn', 'not a dsn');
    expect(readRuntimeConfig()).toEqual({});
    tag.setAttribute('content', '   ');
    expect(readRuntimeConfig()).toEqual({});
    expect(initClient(quiet).ingestUrl).toBe('https://build.argus.test/v1/events');
  });

  it('reads the tag wherever it is in the document, not only in <head>', () => {
    meta('argus-dsn', META_DSN, document.body);
    expect(readRuntimeConfig().dsn).toBe(META_DSN);
  });

  it('environment and release come from meta unless the options set them', async () => {
    const batches: any[] = [];
    window.fetch = vi.fn(async (_url: unknown, init?: RequestInit) => {
      const batch = JSON.parse(String(init?.body));
      batches.push(batch);
      return new Response(JSON.stringify({ schema_version: 1, batch_id: batch.batch_id, results: batch.events.map((e: any) => ({ event_id: e.event_id, status: 'accepted' })) }), { status: 200 });
    }) as unknown as typeof fetch;
    meta('argus-dsn', META_DSN);
    meta('argus-environment', 'staging');
    meta('argus-release', 'web@9.9.9');
    expect(readRuntimeConfig()).toEqual({ dsn: META_DSN, environment: 'staging', release: 'web@9.9.9' });

    const client = initClient({ release: 'web@1.0.0', ...quiet });
    client.track('probe');
    await client.flush();
    const events = batches.flatMap((b) => b.events.map((e: any) => ({ ...b.defaults, ...e })));
    const probe = events.find((e) => e.name === 'probe');
    expect(probe).toMatchObject({ environment: 'staging', release: 'web@1.0.0' });
  });

  // `withArgus` puts the id into Next's `env`; the bundler replaces the literal inside the SDK
  // (asserted on the real build by scripts/p1-real-e2e.sh). stubEnv stands in for the replacement.
  it('artifactSetId defaults to the build’s NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID; an explicit option wins', async () => {
    const batches: any[] = [];
    window.fetch = vi.fn(async (_url: unknown, init?: RequestInit) => {
      const batch = JSON.parse(String(init?.body));
      batches.push(batch);
      return new Response(JSON.stringify({ schema_version: 1, batch_id: batch.batch_id, results: batch.events.map((e: any) => ({ event_id: e.event_id, status: 'accepted' })) }), { status: 200 });
    }) as unknown as typeof fetch;
    const setId = async (options: Parameters<typeof initClient>[0]): Promise<unknown> => {
      batches.length = 0;
      const client = initClient({ dsn: OPTION_DSN, ...quiet, ...options });
      client.track('probe');
      await client.flush();
      close();
      setClient(undefined);
      return batches.flatMap((b) => b.events.map((e: any) => ({ ...b.defaults, ...e }))).find((e) => e.name === 'probe').artifact_set_id;
    };
    expect(await setId({})).toBeUndefined(); // not a withArgus build
    vi.stubEnv('NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID', 'next-build-1');
    expect(await setId({})).toBe('next-build-1');
    expect(await setId({ artifactSetId: 'explicit' })).toBe('explicit');
  });

  it('a second call keeps the running client (fast refresh / duplicate import)', () => {
    meta('argus-dsn', META_DSN);
    const first = initClient(quiet);
    document.querySelector('meta[name="argus-dsn"]')!.setAttribute('content', 'https://pk_other@other.argus.test');
    expect(initClient(quiet)).toBe(first);
  });

  it('document still loading and no DSN yet: looks once more at DOMContentLoaded', () => {
    setReadyState('loading');
    const early = initClient(quiet);
    expect(early.enabled).toBe(false);
    meta('argus-dsn', META_DSN); // streamed in after the script ran
    setReadyState('interactive');
    document.dispatchEvent(new Event('DOMContentLoaded'));
    expect(getClient()!.enabled).toBe(true);
    expect(getClient()!.ingestUrl).toBe('https://meta.argus.test/v1/events');
  });

  it('DOMContentLoaded without a tag leaves the client disabled; `enabled: false` never retries', () => {
    setReadyState('loading');
    initClient(quiet);
    document.dispatchEvent(new Event('DOMContentLoaded'));
    expect(getClient()!.enabled).toBe(false);

    setClient(undefined);
    const add = vi.spyOn(document, 'addEventListener');
    initClient({ ...quiet, enabled: false });
    expect(add.mock.calls.filter((c) => c[0] === 'DOMContentLoaded')).toHaveLength(0);
    add.mockRestore();
  });

  it('never throws when the document cannot be queried', () => {
    const broken = { querySelector: () => { throw new Error('detached'); } } as unknown as Document;
    expect(readRuntimeConfig(broken)).toEqual({});
    const spy = vi.spyOn(document, 'querySelector').mockImplementation(() => {
      throw new Error('detached');
    });
    expect(() => initClient(quiet)).not.toThrow();
    spy.mockRestore();
  });
});
