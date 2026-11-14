import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { afterEach, describe, expect, it } from 'vitest';
import { setClient } from '@getargus/core';
import { handleVerifyRequest } from '../src/index';
import { makeClient } from './util';

/**
 * The release check route of a plain Node service (`argus-build verify --release <r> --platform
 * node`): one error carrying the token and a 500, only while ARGUS_VERIFY=1 and the SDK is enabled;
 * otherwise it does nothing and the app answers as it always does.
 */
const VERIFY_PATH = '/api/argus-verify';
const TOKEN = `argus-canary-${'0123456789abcdef'.repeat(2)}`;
const PROCESS_EVENTS = ['uncaughtException', 'uncaughtExceptionMonitor', 'unhandledRejection', 'exit', 'beforeExit'] as const;
const servers: http.Server[] = [];
const saved = process.env.ARGUS_VERIFY;

afterEach(async () => {
  for (const s of servers.splice(0)) await new Promise((r) => s.close(r));
  if (saved === undefined) delete process.env.ARGUS_VERIFY;
  else process.env.ARGUS_VERIFY = saved;
  setClient(undefined);
});

/** A plain `http` service: the one line first, its own 404 for everything else. */
async function service(handler: http.RequestListener = (req, res) => {
  if (handleVerifyRequest(req, res)) return;
  res.statusCode = 404;
  res.end('the app');
}): Promise<string> {
  const s = http.createServer(handler);
  servers.push(s);
  await new Promise<void>((r) => s.listen(0, '127.0.0.1', r));
  return `http://127.0.0.1:${(s.address() as AddressInfo).port}`;
}

type ErrorEvent = { kind: string; exception?: { handled?: boolean; values: { message: string }[] } };
const errors = async (events: () => Promise<unknown[]>) => ((await events()) as ErrorEvent[]).filter((e) => e.kind === 'error');

describe('handleVerifyRequest: the check route of a plain Node service', () => {
  it('ARGUS_VERIFY=1 and an enabled SDK: one error carrying the token, answered 500', async () => {
    process.env.ARGUS_VERIFY = '1';
    const { events } = makeClient();
    const listeners = PROCESS_EVENTS.map((e) => process.listenerCount(e));
    const url = await service();
    const res = await fetch(`${url}${VERIFY_PATH}?nonce=${TOKEN}`);
    expect(res.status).toBe(500);
    const sent = await errors(events);
    expect(sent).toHaveLength(1);
    expect(sent[0]!.exception!.values[0]!.message).toBe(`Argus verification error (server) ${TOKEN}`);
    expect(sent[0]!.exception!.handled).toBe(false);
    // Every other request is the app's; no process listener was added.
    expect((await fetch(`${url}/api/other?nonce=${TOKEN}`)).status).toBe(404);
    expect((await fetch(`${url}${VERIFY_PATH}`, { method: 'POST' })).status).toBe(404);
    expect(await errors(events)).toHaveLength(1);
    expect(PROCESS_EVENTS.map((e) => process.listenerCount(e))).toEqual(listeners);
  });

  it('keeps the token as the Next route template does: [A-Za-z0-9-], at most 64 characters', async () => {
    process.env.ARGUS_VERIFY = '1';
    const { events } = makeClient();
    const url = await service();
    await fetch(`${url}${VERIFY_PATH}?nonce=${encodeURIComponent(`<b>${TOKEN}</b>${'x'.repeat(80)}`)}`);
    const msg = (await errors(events))[0]!.exception!.values[0]!.message;
    expect(msg.startsWith(`Argus verification error (server) b${TOKEN}b`)).toBe(true);
    expect(msg.length).toBe('Argus verification error (server) '.length + 64);
  });

  it('inert without ARGUS_VERIFY=1, with a disabled SDK, and without an SDK: the app answers, nothing is sent', async () => {
    const url = await service();
    for (const env of [undefined, '0', 'true']) {
      if (env === undefined) delete process.env.ARGUS_VERIFY;
      else process.env.ARGUS_VERIFY = env;
      const { events } = makeClient();
      const res = await fetch(`${url}${VERIFY_PATH}?nonce=${TOKEN}`);
      expect([res.status, await res.text()]).toEqual([404, 'the app']);
      expect(await errors(events)).toHaveLength(0);
    }
    process.env.ARGUS_VERIFY = '1';
    const disabled = makeClient({ enabled: false });
    expect((await fetch(`${url}${VERIFY_PATH}?nonce=${TOKEN}`)).status).toBe(404);
    expect(disabled.transport.requests).toHaveLength(0);
    setClient(undefined);
    expect((await fetch(`${url}${VERIFY_PATH}?nonce=${TOKEN}`)).status).toBe(404);
  });

  it('Express / Connect middleware: next() for everything that is not the check, also when mounted under a path', async () => {
    process.env.ARGUS_VERIFY = '1';
    const { events } = makeClient();
    // Express strips the mount path from req.url: app.use('/internal', handleVerifyRequest).
    const url = await service((req, res) => {
      const mounted = req.url?.startsWith('/internal/') ? { url: req.url.slice('/internal'.length), method: req.method } : req;
      handleVerifyRequest(mounted, res, () => {
        res.statusCode = 204;
        res.end();
      });
    });
    expect((await fetch(`${url}/api/other`)).status).toBe(204);
    expect((await fetch(`${url}/internal/api/argus-verify?nonce=${TOKEN}`)).status).toBe(500);
    expect(await errors(events)).toHaveLength(1);
    delete process.env.ARGUS_VERIFY;
    expect((await fetch(`${url}/internal/api/argus-verify?nonce=${TOKEN}`)).status).toBe(204);
    expect(await errors(events)).toHaveLength(1);
  });

  it('a response already sent, or a broken request, is left alone and never throws', () => {
    process.env.ARGUS_VERIFY = '1';
    makeClient();
    const res = { headersSent: true, statusCode: 200, end: () => expect.fail('must not answer') };
    expect(handleVerifyRequest({ url: VERIFY_PATH }, res)).toBe(false);
    const throwing = { statusCode: 200, end: () => { throw new Error('socket gone'); } };
    expect(handleVerifyRequest({ url: `${VERIFY_PATH}?nonce=x` }, throwing)).toBe(true);
    expect(handleVerifyRequest({ url: 'http://[bad' }, { statusCode: 200, end: () => undefined })).toBe(false);
  });
});
