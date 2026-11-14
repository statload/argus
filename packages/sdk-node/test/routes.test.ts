import { EventEmitter } from 'node:events';
import { afterEach, describe, expect, it } from 'vitest';
import { setClient } from '@getargus/core';
import { wrapProcessor, type JobLike } from '../src/bullmq';
import { withSpan, wrapFetchHandler, wrapHttpHandler } from '../src/index';
import { createTrpcMiddleware } from '../src/trpc';
import { makeClient } from './util';

let current: ReturnType<typeof makeClient> | undefined;
afterEach(() => {
  current?.client.close();
  setClient(undefined);
});
const fresh = () => (current = makeClient());

describe('route on server and consumer spans', () => {
  const spanOf = async (events: () => Promise<any[]>, kind: string) => (await events()).find((e) => e.kind === 'span' && e.span?.kind === kind);

  it('wrapHttpHandler: normalised path; an app template keeps its shape, loses ids and query; a throwing option falls back', async () => {
    const res = () => Object.assign(new EventEmitter(), { statusCode: 200 });
    const cases: Array<[((req: any) => string | undefined) | undefined, string, string]> = [
      [undefined, '/listings/42/offers?sort=new', '/listings/:id/offers'],
      [() => '/listings/:id/offers', '/listings/42/offers', '/listings/:id/offers'],
      [() => '/listings/42?x=1', '/listings/42', '/listings/:id'],
      [() => { throw new Error('app bug'); }, '/users/7', '/users/:id'],
    ];
    for (const [route, url, expected] of cases) {
      const { events } = fresh();
      const r = res();
      wrapHttpHandler((_req: any, rr: typeof r) => rr.emit('finish'), route ? { route } : {})({ method: 'GET', url, headers: {} }, r);
      expect((await spanOf(events, 'server')).attributes.route).toBe(expected);
      current!.client.close();
    }
  });

  it('wrapFetchHandler: normalised path, or the Next.js template passed as `route`', async () => {
    const { events } = fresh();
    const handler = async () => ({ status: 200 });
    await wrapFetchHandler(handler)({ method: 'GET', url: 'https://app.example/api/listings/550e8400-e29b-41d4-a716-446655440000?q=1', headers: {} });
    await wrapFetchHandler(handler, { route: '/api/listings/[id]' })({ method: 'GET', url: 'https://app.example/api/listings/9', headers: {} });
    const routes = (await events()).filter((e) => e.span?.kind === 'server').map((e) => e.attributes?.route);
    expect(routes).toEqual(['/api/listings/:id', '/api/listings/[id]']);
  });

  it('an unmatched URL is the client’s text: opaque tokens → `:token`, a method that is no HTTP method → OTHER', async () => {
    const token = 'cRk4Tq9-Lm2xZ7vB_Np3sW8aYf6Hd1Jg';
    const { events } = fresh();
    await wrapFetchHandler(async () => ({ status: 404 }))({ method: 'FOOZQ', url: `https://app.example/reset/${token}/confirm`, headers: {} });
    const r = Object.assign(new EventEmitter(), { statusCode: 404 });
    wrapHttpHandler((_req: any, rr: typeof r) => rr.emit('finish'))({ method: 'get', url: `/download/${token}?sig=1`, headers: {} }, r);
    const spans = (await events()).filter((e) => e.span?.kind === 'server');
    expect(spans.map((e) => [e.name, e.attributes?.method, e.attributes?.route])).toEqual([
      ['OTHER /reset/:token/confirm', 'OTHER', '/reset/:token/confirm'],
      ['GET /download/:token', 'GET', '/download/:token'],
    ]);
    expect(JSON.stringify(spans)).not.toContain(token);
  });

  it('tRPC: the procedure span carries the procedure path; it is the server span when no request span encloses it', async () => {
    const { events } = fresh();
    const mw = createTrpcMiddleware();
    const value = { ok: true, data: 1 };
    expect(await mw({ path: 'offers.create', type: 'mutation', next: async () => value })).toBe(value);
    await withSpan('POST /api/trpc/listings.get', { kind: 'server' }, () => mw({ path: 'listings.get', type: 'query', next: async () => value }));
    await mw({ path: 'not a path!', type: 'query', next: async () => value });
    const spans = (await events()).filter((e) => e.kind === 'span');
    const by = (n: string) => spans.find((s) => s.name === n)!;
    expect(by('trpc.offers.create')).toMatchObject({ span: { kind: 'server' }, attributes: { route: 'offers.create', procedure_path: 'offers.create' } });
    expect(by('trpc.offers.create').parent_span_id).toBeUndefined();
    const request = by('POST /api/trpc/listings.get');
    expect(by('trpc.listings.get')).toMatchObject({ span: { kind: 'internal' }, parent_span_id: request.span_id, attributes: { route: 'listings.get' } });
    expect(by('trpc.unknown').attributes?.route).toBeUndefined(); // client-chosen text is never a route
  });

  it('BullMQ: the attempt span carries `<queue>/<job name>`, ids replaced', async () => {
    const { events } = fresh();
    const job: JobLike = { id: '17', name: 'send-mail', queueName: 'mail', queueQualifiedName: 'bull:mail', attemptsMade: 0, timestamp: 1794477600000, opts: { attempts: 1 } };
    expect(await wrapProcessor(async () => 'ok')(job)).toBe('ok');
    await wrapProcessor(async () => 'ok')({ ...job, name: '550e8400-e29b-41d4-a716-446655440000' });
    await wrapProcessor(async () => 'ok')({ id: '1', queueQualifiedName: 'bull:mail' });
    const routes = (await events()).filter((e) => e.span?.kind === 'consumer').map((e) => e.attributes?.route);
    expect(routes).toEqual(['mail/send-mail', 'mail/:id', 'bull:mail']);
  });
});
