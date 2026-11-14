/**
 * G9 — tRPC 11 with the real server and client: many users, many concurrent HTTP batches, mixed
 * success and failure. Every recorded event is checked against what its call really was:
 * procedure, batch member, user, backend cause, classification, and that nothing of the input or
 * the context leaves the process. Then the transport paths: retry, abort, timeout, connection
 * loss, a body that is not JSON, a subscription, errors before any procedure, and every layer
 * that may report the same error.
 *
 * Client and server run in this one process and share one SDK client (FakeTransport): the
 * client side is what the browser / mobile SDK does with the same core — the fetch instrumentation
 * links a `Response` to its request, and a captured `TRPCClientError` names it.
 */
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { afterAll, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { initTRPC, TRPCError } from '@trpc/server';
import { fetchRequestHandler } from '@trpc/server/adapters/fetch';
import { createTRPCClient, httpBatchLink, httpLink, retryLink, TRPCClientError } from '@trpc/client';
import { z } from 'zod';
import { captureException, type ArgusEvent } from '@getargus/core';
import { runWithContext, withSpan, wrapFetchHandler } from '../src/index';
import { instrumentHttp } from '../src/http-client';
import { createTrpcMiddleware, createTrpcOnError, type TrpcOptions } from '../src/trpc';
import { makeClient } from './util';

// ------------------------------------------------------------------------------------ the app

class DbError extends Error {
  override name = 'DbError';
}
class LedgerError extends Error {
  override name = 'LedgerError';
}
class OfferLimitError extends Error {
  override name = 'OfferLimitError';
}

interface Ctx {
  userId: string | undefined;
  role: string | undefined;
  /** What a real context holds and must never be recorded. */
  sessionToken: string | undefined;
}

const SESSION_TOKEN = 'sess_tok_Zq8vW3kLm9Pq';
const PASSWORD = 'Pa55w0rd-hunter-zq';
const EMAIL = 'ayse.input@example.com';
const INPUT_SECRET = 'input-secret-zq-77';

/** One options object for the middleware and onError, as the README says. */
const argusOptions: TrpcOptions<Ctx> = {
  subject: (ctx) => ctx.userId,
  // A business rule is an answer, not a fault; an anonymous call is not worth a record.
  classify: (error, call) => (error.cause instanceof OfferLimitError ? 'expected' : call.code === 'UNAUTHORIZED' ? 'ignore' : undefined),
};

const t = initTRPC.context<Ctx>().create();
const procedure = t.procedure.use(createTrpcMiddleware(argusOptions));
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const attempts = new Map<string, number>();
const started = new Map<string, () => void>();
/** Resolves when the server starts the `slow.wait` call with this tag. */
const callStarted = (tag: string) => new Promise<void>((r) => started.set(tag, r));

const appRouter = t.router({
  ok: t.router({ echo: procedure.input(z.object({ tag: z.string(), delay: z.number() })).query(async ({ input }) => (await sleep(input.delay), input.tag)) }),
  ledger: t.router({
    // A server fault two errors deep: TRPCError ← LedgerError ← DbError.
    post: procedure.input(z.object({ tag: z.string(), delay: z.number(), secret: z.string() })).mutation(async ({ input }) => {
      await sleep(input.delay);
      throw new LedgerError(`ledger rejected ${input.tag}`, { cause: new DbError(`deadlock on ${input.tag}`) });
    }),
  }),
  offer: t.router({
    // A business rule, classified `expected` by the app.
    limit: procedure.input(z.object({ tag: z.string(), delay: z.number() })).mutation(async ({ input }) => {
      await sleep(input.delay);
      throw new TRPCError({ code: 'INTERNAL_SERVER_ERROR', message: `offer limit ${input.tag}`, cause: new OfferLimitError(`limit ${input.tag}`) });
    }),
  }),
  secret: t.router({
    read: procedure.input(z.object({ tag: z.string(), delay: z.number() })).query(async ({ input, ctx }) => {
      await sleep(input.delay);
      if (ctx.role !== 'admin') throw new TRPCError({ code: 'FORBIDDEN', message: `not for ${input.tag}` });
      return input.tag;
    }),
  }),
  // Validation fails on the input: the password and e-mail are in it.
  profile: t.router({
    update: procedure.input(z.object({ tag: z.string(), delay: z.number(), email: z.email(), password: z.string().min(40) })).mutation(({ input }) => input.tag),
  }),
  // UNAUTHORIZED: classified `ignore`.
  session: t.router({ check: procedure.input(z.object({ tag: z.string(), delay: z.number() })).query(() => { throw new TRPCError({ code: 'UNAUTHORIZED' }); }) }),
  // The app reports its own error and rethrows it: still one record.
  audit: t.router({
    write: procedure.input(z.object({ tag: z.string() })).mutation(({ input }) => {
      const err = new DbError(`audit write ${input.tag}`);
      captureException(err, { attributes: { by: 'app' } });
      throw err;
    }),
  }),
  flaky: t.router({
    // Fails the first `failures` attempts of a tag, then answers.
    get: procedure.input(z.object({ tag: z.string(), failures: z.number() })).query(({ input }) => {
      const n = (attempts.get(input.tag) ?? 0) + 1;
      attempts.set(input.tag, n);
      if (n <= input.failures) throw new DbError(`flaky ${input.tag} attempt ${n}`);
      return n;
    }),
  }),
  slow: t.router({
    wait: procedure.input(z.object({ tag: z.string(), ms: z.number() })).query(async ({ input }) => {
      started.get(input.tag)?.();
      await sleep(input.ms);
      return 'done';
    }),
  }),
  ticks: t.router({
    stream: procedure.subscription(async function* () {
      yield 1;
      yield 2;
      throw new DbError('ticker broke');
    }),
  }),
});

// ------------------------------------------------------------------------------- the server

let base = '';
let server: http.Server;
let current: ReturnType<typeof makeClient>;
let removeHttp: (() => void) | undefined;

const trpcHandler = wrapFetchHandler(
  (req: Request) =>
    fetchRequestHandler({
      endpoint: '/api/trpc',
      req,
      router: appRouter,
      createContext: ({ info }) => {
        const user = req.headers.get('x-user') ?? undefined;
        if (user === 'ctx-breaks') throw new Error('context store down');
        return { userId: user, role: user?.startsWith('admin') ? 'admin' : 'user', sessionToken: info.connectionParams?.token ?? SESSION_TOKEN };
      },
      onError: createTrpcOnError(argusOptions),
    }),
  { route: '/api/trpc/[trpc]' },
);

/** Node http → fetch Request → tRPC's fetch adapter (what Next does for a route handler). */
async function serve(req: http.IncomingMessage, res: http.ServerResponse): Promise<void> {
  const url = new URL(req.url ?? '/', base);
  if (url.pathname.includes('net.drop')) return void req.socket.destroy(); // connection lost
  if (url.pathname.includes('net.html')) {
    res.writeHead(502, { 'content-type': 'text/html' }).end('<html>Bad gateway</html>'); // a proxy's page
    return;
  }
  const chunks: Buffer[] = [];
  for await (const c of req) chunks.push(c as Buffer);
  const abort = new AbortController();
  res.on('close', () => abort.abort());
  const headers = new Headers();
  for (const [k, v] of Object.entries(req.headers)) if (typeof v === 'string') headers.set(k, v);
  const method = req.method ?? 'GET';
  const request = new Request(url, { method, headers, body: method === 'GET' || method === 'HEAD' ? undefined : Buffer.concat(chunks), signal: abort.signal });
  const response = await trpcHandler(request);
  res.writeHead(response.status, Object.fromEntries(response.headers));
  if (!response.body) return void res.end();
  const reader = response.body.getReader();
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      res.write(value);
    }
  } catch {
    /* client went away */
  }
  res.end();
}

beforeAll(async () => {
  server = http.createServer((req, res) => void serve(req, res).catch(() => res.destroy()));
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
  base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
});
afterAll(async () => {
  removeHttp?.();
  await new Promise((r) => server.close(r));
});
beforeEach(() => {
  current?.client.close();
  removeHttp?.();
  current = makeClient({ tracePropagationTargets: [base] });
  removeHttp = instrumentHttp({ sampleRate: 1, maxSentPerMinute: 100_000 });
  attempts.clear();
});

const client = (user: string, link: 'batch' | 'single' = 'batch') =>
  createTRPCClient<typeof appRouter>({ links: [(link === 'batch' ? httpBatchLink : httpLink)({ url: `${base}/api/trpc`, headers: { 'x-user': user } })] });

// ------------------------------------------------------------------------------------ helpers

type Ev = ArgusEvent & Record<string, unknown>;
const attrs = (e: Ev) => (e.attributes ?? {}) as Record<string, unknown>;
const errorsOf = (ev: Ev[]) => ev.filter((e) => e.kind === 'error');
const serverErrors = (ev: Ev[]) => errorsOf(ev).filter((e) => e.exception?.mechanism === 'trpc');
const clientErrors = (ev: Ev[]) => errorsOf(ev).filter((e) => e.exception?.mechanism === 'explicit' && attrs(e).side === 'client');
const spansNamed = (ev: Ev[], prefix: string) => ev.filter((e) => e.kind === 'span' && e.name?.startsWith(prefix));

/** Waits for a condition (never a fixed time): the machine may be slow. */
async function until(cond: () => boolean, timeoutMs = 15_000): Promise<void> {
  const end = Date.now() + timeoutMs;
  for (;;) {
    await current.client.flush();
    if (cond()) return;
    if (Date.now() > end) throw new Error('condition not reached');
    await new Promise((r) => setTimeout(r, 5));
  }
}

/** A client call inside a page / screen span, as the browser and mobile SDKs record requests. */
const inPage = <T,>(fn: () => Promise<T>) => withSpan('page', {}, fn);

/** Deterministic pseudo random numbers (mulberry32). */
function rng(seed: number): () => number {
  let a = seed;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let x = Math.imul(a ^ (a >>> 15), 1 | a);
    x = (x + Math.imul(x ^ (x >>> 7), 61 | x)) ^ x;
    return ((x ^ (x >>> 14)) >>> 0) / 4294967296;
  };
}

type Kind = 'ok' | 'ledger' | 'limit' | 'forbidden' | 'invalid' | 'ignored';
const KINDS: Kind[] = ['ok', 'ledger', 'limit', 'forbidden', 'invalid', 'ignored'];
const PATH: Record<Kind, string> = { ok: 'ok.echo', ledger: 'ledger.post', limit: 'offer.limit', forbidden: 'secret.read', invalid: 'profile.update', ignored: 'session.check' };
const TYPE: Record<Kind, 'query' | 'mutation'> = { ok: 'query', ledger: 'mutation', limit: 'mutation', forbidden: 'query', invalid: 'mutation', ignored: 'query' };
const CODE: Record<Kind, string | undefined> = { ok: undefined, ledger: 'INTERNAL_SERVER_ERROR', limit: 'INTERNAL_SERVER_ERROR', forbidden: 'FORBIDDEN', invalid: 'BAD_REQUEST', ignored: 'UNAUTHORIZED' };
const CLASS: Record<Kind, 'ok' | 'error' | 'expected' | 'ignore'> = { ok: 'ok', ledger: 'error', limit: 'expected', forbidden: 'expected', invalid: 'expected', ignored: 'ignore' };

/** What a call ends as: admins pass the `secret.read` check. */
const classOf = (c: PlannedCall) => (c.kind === 'forbidden' && c.user.startsWith('admin') ? 'ok' : CLASS[c.kind]);
const codeOf = (c: PlannedCall) => (classOf(c) === 'ok' ? undefined : CODE[c.kind]);

interface PlannedCall {
  user: string;
  batch: string;
  kind: Kind;
  tag: string;
  /** Position among the calls of its type in its batch: queries and mutations travel apart. */
  index: number;
}

function call(api: ReturnType<typeof client>, c: PlannedCall, delay: number): Promise<unknown> {
  const p = { tag: c.tag, delay };
  switch (c.kind) {
    case 'ok':
      return api.ok.echo.query(p);
    case 'ledger':
      return api.ledger.post.mutate({ ...p, secret: INPUT_SECRET });
    case 'limit':
      return api.offer.limit.mutate(p);
    case 'forbidden':
      return api.secret.read.query(p);
    case 'invalid':
      return api.profile.update.mutate({ ...p, email: EMAIL, password: PASSWORD });
    case 'ignored':
      return api.session.check.query(p);
  }
}

// -------------------------------------------------------------------------------------- tests

describe('tRPC 11.28 load: many users, concurrent HTTP batches, mixed outcomes', () => {
  it('every event names its own call, user, batch member and backend cause; nothing crosses requests', async () => {
    const { events } = current;
    const random = rng(9);
    const USERS = 16;
    const BATCHES = 5;
    const plan: PlannedCall[] = [];
    const runs: Promise<void>[] = [];
    for (let u = 0; u < USERS; u++) {
      const user = `${u % 4 === 0 ? 'admin' : 'user'}${u}`;
      for (let b = 0; b < BATCHES; b++) {
        const batch = `${user}b${b}`;
        const size = 2 + Math.floor(random() * 5);
        const calls: PlannedCall[] = [];
        const seen = { query: 0, mutation: 0 };
        for (let i = 0; i < size; i++) {
          const kind = KINDS[Math.floor(random() * KINDS.length)]!;
          calls.push({ user, batch, kind, tag: `${batch}c${i}`, index: seen[TYPE[kind]]++ });
        }
        plan.push(...calls);
        // One client per batch (a tab, a device): the calls of one tick go out as one HTTP batch per type.
        const api = client(user);
        const delays = calls.map(() => Math.floor(random() * 25));
        runs.push(
          runWithContext({ subject_id: `client-${user}` }, async () => {
            const settled = await Promise.allSettled(calls.map((c, i) => call(api, c, delays[i]!)));
            settled.forEach((s, i) => {
              if (s.status === 'rejected') captureException(s.reason, { attributes: { side: 'client', tag: calls[i]!.tag } });
            });
          }),
        );
      }
    }
    await Promise.all(runs);
    const ev = (await events()) as Ev[];

    const sErrors = serverErrors(ev);
    const cErrors = clientErrors(ev);
    const procSpans = spansNamed(ev, 'trpc.');
    const requestSpans = ev.filter((e) => e.kind === 'span' && e.name === 'POST /api/trpc/[trpc]' || e.kind === 'span' && e.name === 'GET /api/trpc/[trpc]');
    const byTag = (list: Ev[], tag: string) =>
      list.filter((e) => JSON.stringify(e.exception?.values ?? []).includes(tag) || attrs(e).tag === tag);

    // Bookkeeping first: every call ran, and only the planned failures were recorded.
    expect(procSpans).toHaveLength(plan.length);
    const failing = plan.filter((c) => classOf(c) !== 'ok');
    const reported = plan.filter((c) => classOf(c) === 'error' || classOf(c) === 'expected');
    expect(cErrors).toHaveLength(failing.length);
    expect(sErrors).toHaveLength(reported.length); // no double records, nothing for `ignore`
    expect(new Set(sErrors.map((e) => e.exception!.capture_id)).size).toBe(sErrors.length);
    expect(errorsOf(ev)).toHaveLength(failing.length + reported.length);

    const spanById = new Map(ev.filter((e) => e.kind === 'span').map((e) => [e.span_id, e]));
    let checked = 0;
    for (const c of plan) {
      // The client error: in the request's span, naming its batch member.
      const ce = cErrors.filter((e) => attrs(e).tag === c.tag);
      expect(ce).toHaveLength(classOf(c) === 'ok' ? 0 : 1);
      if (classOf(c) === 'ok') continue;
      const clientError = ce[0]!;
      expect(clientError.subject_id).toBe(`client-${c.user}`);
      expect(attrs(clientError).procedure_path).toBe(PATH[c.kind]);
      expect(clientError.parent_span_id).toBeUndefined();
      // The server handling of exactly that request, and the call inside it.
      const handling = requestSpans.find((s) => s.trace_id === clientError.trace_id && s.parent_span_id === clientError.span_id);
      expect(handling, `handling of ${c.tag}`).toBeDefined();
      const calls = procSpans.filter((s) => s.parent_span_id === handling!.span_id);
      const mine = calls.filter((s) => attrs(s).procedure_path === PATH[c.kind] && attrs(s).batch_index === c.index);
      expect(mine, `span of ${c.tag}`).toHaveLength(1);
      const span = mine[0]!;
      expect(span).toMatchObject({ name: `trpc.${PATH[c.kind]}`, trace_id: clientError.trace_id, subject_id: c.user });
      expect(attrs(span)).toMatchObject({ procedure_type: TYPE[c.kind], trpc_code: codeOf(c) });
      expect(span.span!.status).toBe(classOf(c) === 'error' ? 'error' : 'unset');
      // Every call of that request is one of this batch, of this user.
      const batchCalls = plan.filter((p) => p.batch === c.batch && TYPE[p.kind] === TYPE[c.kind]);
      expect(calls.map((s) => `${attrs(s).batch_index}:${attrs(s).procedure_path}`).sort()).toEqual(batchCalls.map((p) => `${p.index}:${PATH[p.kind]}`).sort());
      expect(calls.every((s) => s.subject_id === c.user)).toBe(true);

      const serverSide = sErrors.filter((e) => e.span_id === span.span_id);
      if (classOf(c) === 'ignore') {
        expect(serverSide).toHaveLength(0);
        continue;
      }
      expect(serverSide).toHaveLength(1);
      const se = serverSide[0]!;
      expect(se).toMatchObject({ name: `trpc.${PATH[c.kind]}`, trace_id: clientError.trace_id, subject_id: c.user, error_code: codeOf(c) });
      expect(attrs(se)).toMatchObject({ procedure_path: PATH[c.kind], procedure_type: TYPE[c.kind], batch_index: c.index, trpc_code: codeOf(c), expected: classOf(c) === 'expected' });
      expect(se.level).toBe(classOf(c) === 'expected' ? 'warning' : 'error');
      expect(se.exception!.handled).toBe(classOf(c) === 'expected');
      expect(spanById.get(se.span_id)?.parent_span_id).toBe(handling!.span_id);
      // The backend cause: the chain the procedure threw, with the real origin kept.
      const values = se.exception!.values!;
      if (c.kind === 'ledger') {
        expect(values.map((v) => [v.type, v.message])).toEqual([
          ['TRPCError', `ledger rejected ${c.tag}`],
          ['LedgerError', `ledger rejected ${c.tag}`],
          ['DbError', `deadlock on ${c.tag}`],
        ]);
        expect(JSON.stringify(values[1]!.stack)).toContain('trpc.real.test.ts');
      }
      if (c.kind === 'limit') expect(values.map((v) => v.type)).toEqual(['TRPCError', 'OfferLimitError']);
      if (c.kind === 'forbidden') expect(values[0]!.message).toBe(`not for ${c.tag}`);
      if (c.kind === 'invalid') expect(values.map((v) => v.type)).toEqual(['TRPCError', 'ZodError']);
      // …and no other call's text anywhere in it.
      for (const other of plan) if (other.tag !== c.tag && !other.tag.startsWith(`${c.tag}`)) expect(JSON.stringify(se)).not.toContain(`${other.tag}"`);
      checked++;
    }
    expect(checked).toBe(reported.length);
    // Admins passed the FORBIDDEN check: their `secret.read` calls answered, in their own context.
    const adminReads = plan.filter((c) => c.kind === 'forbidden' && c.user.startsWith('admin'));
    expect(adminReads.length).toBeGreaterThan(0);
    for (const c of adminReads) expect(byTag(cErrors, c.tag)).toHaveLength(0);

    // Neither input nor context left the process.
    const json = JSON.stringify(ev);
    for (const leak of [PASSWORD, EMAIL, INPUT_SECRET, SESSION_TOKEN]) expect(json).not.toContain(leak);
  }, 60_000);
});

describe('tRPC transport paths', () => {
  it('retry: each failed attempt is its own server failure; the final client error names the last attempt; retry semantics unchanged', async () => {
    const { events } = current;
    const api = (user: string) =>
      createTRPCClient<typeof appRouter>({
        links: [retryLink({ retry: (o) => o.attempts < 3 }), httpBatchLink({ url: `${base}/api/trpc`, headers: { 'x-user': user } })],
      });
    // Succeeds on the third attempt: the app never sees an error.
    expect(await api('u-retry').flaky.get.query({ tag: 'rt-ok', failures: 2 })).toBe(3);
    // Fails all three: one client error, from the last attempt.
    const err = await api('u-retry').flaky.get.query({ tag: 'rt-bad', failures: 9 }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(TRPCClientError);
    captureException(err, { attributes: { side: 'client', tag: 'rt-bad' } });
    expect(attempts.get('rt-ok')).toBe(3);
    expect(attempts.get('rt-bad')).toBe(3);
    const ev = (await events()) as Ev[];
    const server = serverErrors(ev);
    expect(server.filter((e) => e.exception!.values![0]!.message!.startsWith('flaky rt-ok'))).toHaveLength(2);
    const bad = server.filter((e) => e.exception!.values![0]!.message!.startsWith('flaky rt-bad'));
    expect(bad).toHaveLength(3);
    const ce = clientErrors(ev);
    expect(ce).toHaveLength(1);
    const handlings = ev.filter((e) => e.kind === 'span' && e.name === 'GET /api/trpc/[trpc]' && bad.some((b) => b.trace_id === e.trace_id));
    expect(handlings).toHaveLength(3);
    const last = bad.find((b) => b.exception!.values![0]!.message!.endsWith('attempt 3'))!;
    const lastHandling = handlings.find((h) => h.trace_id === last.trace_id)!;
    expect(ce[0]!.span_id).toBe(lastHandling.parent_span_id);
    expect(attrs(ce[0]!).procedure_path).toBe('flaky.get');
  });

  it('client errors: the message is the procedure and its code, not the server text; one group per procedure and code', async () => {
    const { events } = current;
    const api = createTRPCClient<typeof appRouter>({ links: [httpBatchLink({ url: `${base}/api/trpc`, headers: { 'x-user': 'u-client' } })] });
    const errs = await Promise.all([
      api.profile.update.mutate({ tag: 'c1', delay: 0, email: 'not-an-email-zq', password: PASSWORD }).catch((e: unknown) => e),
      api.secret.read.query({ tag: 'c-secret-tag', delay: 0 }).catch((e: unknown) => e),
      api.ledger.post.mutate({ tag: 'c3', delay: 0, secret: INPUT_SECRET }).catch((e: unknown) => e),
    ]);
    for (const e of errs) captureException(e, { attributes: { side: 'client' } });
    const ce = clientErrors((await events()) as Ev[]);
    expect(ce.map((e) => e.exception!.values![0]!.message)).toEqual(['profile.update BAD_REQUEST', 'secret.read FORBIDDEN', 'ledger.post INTERNAL_SERVER_ERROR']);
    expect(ce.map((e) => e.fingerprint)).toEqual([
      ['trpc', 'profile.update', 'BAD_REQUEST'],
      ['trpc', 'secret.read', 'FORBIDDEN'],
      ['trpc', 'ledger.post', 'INTERNAL_SERVER_ERROR'],
    ]);
    expect(ce.map((e) => attrs(e).trpc_code)).toEqual(['BAD_REQUEST', 'FORBIDDEN', 'INTERNAL_SERVER_ERROR']);
    expect(JSON.stringify(ce)).not.toMatch(/not-an-email-zq|c-secret-tag|zq-77|Pa55w0rd/);
  });

  it('abort: the request is cancelled, the client error is not stamped with it; the server call is not a failure', async () => {
    const { events } = current;
    const ac = new AbortController();
    const started = callStarted('ab1');
    const pending = inPage(() => client('u-abort').slow.wait.query({ tag: 'ab1', ms: 300 }, { signal: ac.signal })).catch((e: unknown) => e);
    await started;
    ac.abort();
    const err = await pending;
    expect(err).toBeInstanceOf(TRPCClientError);
    captureException(err, { attributes: { side: 'client', tag: 'abort' } });
    await until(() => current.transport.events.some((e) => e.name === 'trpc.slow.wait')); // the server call runs to its end
    const ev = (await events()) as Ev[];
    const ce = clientErrors(ev)[0]!;
    expect(ce.exception!.values!.map((v) => v.type)).toEqual(['TRPCClientError', 'AbortError']);
    expect(ce.span_id).not.toBe(ev.find((e) => e.kind === 'network')?.span_id);
    expect(ev.filter((e) => e.kind === 'network' && e.outcome === 'cancelled')).toHaveLength(1);
    expect(serverErrors(ev)).toHaveLength(0);
    expect(spansNamed(ev, 'trpc.slow.wait')[0]!.span!.status).toBe('ok');
  });

  it('timeout through the tRPC client signal: tRPC aborts the fetch without the reason, so it is recorded as a cancellation', async () => {
    const { events } = current;
    const err = await inPage(() => client('u-timeout').slow.wait.query({ tag: 'to1', ms: 300 }, { signal: AbortSignal.timeout(60) })).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(TRPCClientError);
    captureException(err, { attributes: { side: 'client', tag: 'timeout' } });
    await until(() => current.transport.events.some((e) => e.name === 'trpc.slow.wait'));
    const ev = (await events()) as Ev[];
    const ce = clientErrors(ev)[0]!;
    // httpBatchLink 11.28 combines the call signals into a new controller and aborts it bare:
    // fetch rejects with AbortError, not the TimeoutError of the app's signal.
    expect(ce.exception!.values!.map((v) => v.type)).toEqual(['TRPCClientError', 'AbortError']);
    const net = ev.filter((e) => e.kind === 'network');
    expect(net).toHaveLength(1);
    expect(net[0]).toMatchObject({ outcome: 'cancelled' });
    expect(ce.span_id).not.toBe(net[0]!.span_id);
    expect(ev.find((e) => e.kind === 'span' && e.parent_span_id === net[0]!.span_id)).toBeDefined(); // the server got it, answered later
    expect(serverErrors(ev)).toHaveLength(0);
  });

  it('timeout in fetch itself (a fetch wrapper with a deadline): the client error is stamped with the request that timed out', async () => {
    const { events } = current;
    // The pattern an app uses when it wants a hard deadline: tRPC's `fetch` option.
    const api = createTRPCClient<typeof appRouter>({
      links: [httpBatchLink({ url: `${base}/api/trpc`, headers: { 'x-user': 'u-deadline' }, fetch: (url, init) => fetch(url, { ...init, signal: AbortSignal.timeout(60) }) })],
    });
    const err = await inPage(() => api.slow.wait.query({ tag: 'to2', ms: 300 })).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(TRPCClientError);
    captureException(err, { attributes: { side: 'client', tag: 'deadline' } });
    await until(() => current.transport.events.some((e) => e.name === 'trpc.slow.wait'));
    const ev = (await events()) as Ev[];
    const ce = clientErrors(ev)[0]!;
    expect(ce.exception!.values!.map((v) => v.type)).toEqual(['TRPCClientError', 'TimeoutError']);
    const net = ev.find((e) => e.kind === 'network' && e.span_id === ce.span_id)!;
    expect(net).toMatchObject({ outcome: 'timeout' });
    expect(ev.find((e) => e.kind === 'span' && e.parent_span_id === net.span_id)).toBeDefined();
    expect(serverErrors(ev)).toHaveLength(0);
  });

  it('connection lost: one failure of the request, both batch members name it; no server record', async () => {
    const { events } = current;
    // `net.drop` makes the bridge cut the socket before answering.
    const api = createTRPCClient<typeof appRouter>({ links: [httpBatchLink({ url: `${base}/api/trpc/net.drop`, headers: { 'x-user': 'u-drop' } })] });
    const results = await Promise.allSettled([api.ok.echo.query({ tag: 'd1', delay: 0 }), api.secret.read.query({ tag: 'd2', delay: 0 })]);
    const reasons = results.map((r) => (r.status === 'rejected' ? r.reason : undefined));
    expect(reasons.every((r) => r instanceof TRPCClientError)).toBe(true);
    const ids = reasons.map((r) => captureException(r, { attributes: { side: 'client' } }));
    expect(ids[0]).toBe(ids[1]); // one socket error behind both: one occurrence
    const ev = (await events()) as Ev[];
    const ce = clientErrors(ev);
    expect(ce).toHaveLength(1);
    const net = ev.find((e) => e.kind === 'network' && e.span_id === ce[0]!.span_id)!;
    expect(net).toMatchObject({ outcome: 'error' });
    expect(attrs(net)['error.type']).toBe('connection');
    expect(attrs(ce[0]!).procedure_path).toBeUndefined(); // no answer, so no call to name
    expect(serverErrors(ev)).toHaveLength(0);
  });

  it('a body that is not JSON (a proxy page): the request records the 502; the client error is not linked to it (no object ties them)', async () => {
    const { events } = current;
    const api = createTRPCClient<typeof appRouter>({ links: [httpLink({ url: `${base}/api/trpc/net.html`, headers: { 'x-user': 'u-html' } })] });
    const err = await api.ok.echo.query({ tag: 'h1', delay: 0 }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(TRPCClientError);
    expect((err as Error).cause).toBeInstanceOf(SyntaxError);
    captureException(err, { attributes: { side: 'client', tag: 'html' } });
    const ev = (await events()) as Ev[];
    expect(ev.filter((e) => e.kind === 'network' && attrs(e).status_code === 502 && e.outcome === 'error')).toHaveLength(1);
    const ce = clientErrors(ev)[0]!;
    expect(ce.span_id).toBeUndefined();
    expect(ce.exception!.values!.map((v) => v.type)).toEqual(['TRPCClientError', 'SyntaxError']);
  });

  it('subscription (SSE): no span claimed; the stream error is captured once through onError, with its user', async () => {
    const { events } = current;
    const res = await fetch(`${base}/api/trpc/ticks.stream`, { headers: { 'x-user': 'u-sse', accept: 'text/event-stream' } });
    const text = await res.text();
    expect(text).toContain('data: 1');
    expect(text).toContain('ticker broke');
    const ev = (await events()) as Ev[];
    expect(spansNamed(ev, 'trpc.ticks')).toHaveLength(0);
    const se = serverErrors(ev);
    expect(se).toHaveLength(1);
    expect(se[0]).toMatchObject({ name: 'trpc.ticks.stream', subject_id: 'u-sse', exception: { handled: false } });
    expect(attrs(se[0]!)).toMatchObject({ procedure_path: 'ticks.stream', procedure_type: 'subscription' });
    expect(se[0]!.exception!.values!.map((v) => v.type)).toEqual(['TRPCError', 'DbError']);
  });

  it('errors before any procedure: unknown path, a path that is not a procedure name, a failing createContext', async () => {
    const { events } = current;
    await fetch(`${base}/api/trpc/does.notExist`, { headers: { 'x-user': 'u-pre' } });
    await fetch(`${base}/api/trpc/${encodeURIComponent('jane.doe@example.com')}`, { headers: { 'x-user': 'u-pre' } });
    await fetch(`${base}/api/trpc/ok.echo?input=${encodeURIComponent(JSON.stringify({ tag: 'x', delay: 0 }))}`, { headers: { 'x-user': 'ctx-breaks' } });
    const ev = (await events()) as Ev[];
    const se = serverErrors(ev);
    expect(se.map((e) => e.name)).toEqual(['trpc.unknown', 'trpc.unknown', 'trpc.ok.echo']);
    expect(se[0]).toMatchObject({ subject_id: 'u-pre', level: 'warning', error_code: 'NOT_FOUND', fingerprint: ['trpc', 'unknown_procedure'] });
    expect(attrs(se[0]!)).toMatchObject({ requested_path: 'does.notExist', procedure_type: 'unknown' });
    expect(attrs(se[0]!).procedure_path).toBeUndefined();
    expect(attrs(se[1]!).procedure_path).toBeUndefined();
    expect(se[2]).toMatchObject({ level: 'error', error_code: 'INTERNAL_SERVER_ERROR' });
    expect(se[2]!.subject_id).toBeUndefined(); // no context, no user
    expect(se[2]!.exception!.values!.map((v) => v.message)).toEqual(['context store down', 'context store down']);
    expect(JSON.stringify(ev)).not.toContain('jane.doe');
    // Each sits in its own request span.
    for (const e of se) expect(ev.find((s) => s.kind === 'span' && s.span_id === e.span_id)?.name).toBe('GET /api/trpc/[trpc]');
  });

  it('unknown procedure: one issue per app whatever path was asked (valid-looking, a token, an e-mail, very long, in a batch with real calls); the path only as a bounded, normalised attribute', async () => {
    const { events } = current;
    const token = 'cRk4Tq9-Lm2xZ7vB_Np3sW8aYf6Hd1Jg';
    const asked = [
      'yok.boyle.bir.sey',
      'admin.users.deleteAll',
      `reset.${token}.confirm`,
      encodeURIComponent('jane.doe@example.com'),
      `${'probe.'.repeat(60)}end`,
      encodeURIComponent('../../etc/passwd'),
    ];
    for (const p of asked) expect((await fetch(`${base}/api/trpc/${p}`, { headers: { 'x-user': 'u-probe' } })).status).toBe(404);
    // A batch: a real query, an unknown one, a real failing one.
    const batch = await fetch(`${base}/api/trpc/ok.echo,nope.gone,secret.read?batch=1&input=${encodeURIComponent(JSON.stringify({ 0: { tag: 'b0', delay: 0 }, 2: { tag: 'b2', delay: 0 } }))}`, { headers: { 'x-user': 'u-probe' } });
    expect(batch.status).toBe(207);
    const ev = (await events()) as Ev[];
    const se = serverErrors(ev);
    const unknown = se.filter((e) => e.name === 'trpc.unknown');
    expect(unknown).toHaveLength(asked.length + 1);
    for (const e of unknown) {
      expect(e).toMatchObject({ level: 'warning', error_code: 'NOT_FOUND', subject_id: 'u-probe', fingerprint: ['trpc', 'unknown_procedure'], exception: { handled: true } });
      expect(e.exception!.values!.map((v) => [v.type, v.message])).toEqual([['TRPCError', 'unknown procedure']]);
      expect(JSON.stringify(e.exception)).not.toContain('No procedure found');
      expect(attrs(e)).toMatchObject({ procedure_type: 'unknown', trpc_code: 'NOT_FOUND', expected: true });
      expect(attrs(e).procedure_path).toBeUndefined();
      expect(String(attrs(e).requested_path).length).toBeLessThanOrEqual(128);
    }
    expect(unknown.map((e) => attrs(e).requested_path)).toEqual([
      'yok.boyle.bir.sey',
      'admin.users.deleteAll',
      'reset.:token.confirm',
      'jane.:id.com',
      `${'probe.'.repeat(21)}p…`,
      '../../etc/passwd',
      'nope.gone',
    ]);
    const json = JSON.stringify(ev);
    for (const leak of [token, 'jane.doe', 'doe@example']) expect(json).not.toContain(leak);
    // The batch's real calls are reported as themselves, in their own spans.
    const forbidden = se.filter((e) => e.name === 'trpc.secret.read');
    expect(forbidden).toHaveLength(1);
    expect(attrs(forbidden[0]!)).toMatchObject({ procedure_path: 'secret.read', batch_index: 2 });
    expect(spansNamed(ev, 'trpc.ok.echo')).toHaveLength(1);
  });

  it('unknown procedure: expected by default, classify decides, expectedPerMinute counts it', async () => {
    const { events } = current;
    const seen: unknown[] = [];
    const options: TrpcOptions<Ctx> = {
      expectedPerMinute: 2,
      classify: (_, call) => (seen.push(call), undefined),
    };
    const handler = (p: string) =>
      fetchRequestHandler({ endpoint: '/api/trpc', req: new Request(`${base}/api/trpc/${p}`), router: appRouter, createContext: () => ({ userId: 'u-lim', role: 'user', sessionToken: SESSION_TOKEN }), onError: createTrpcOnError(options) });
    for (let i = 0; i < 5; i++) expect((await handler(`scan.p${i}`)).status).toBe(404);
    const se = serverErrors((await events()) as Ev[]);
    expect(se).toHaveLength(2);
    expect(current.client.health.dropped.throttled).toBe(3);
    expect(seen[0]).toEqual({ path: undefined, type: 'unknown', code: 'NOT_FOUND' });
  });

  it('other answers before a procedure that quote the client: content type, URL encoding, JSON input, a non-standard method', async () => {
    const { events } = current;
    const req = (path: string, init: RequestInit = {}) =>
      trpcHandler(new Request(`${base}/api/trpc/${path}`, { ...init, headers: { 'x-user': 'u-quote', ...(init.headers as Record<string, string> | undefined) } }));
    expect((await req('ledger.post', { method: 'POST', headers: { 'content-type': 'text/x-zq-evil; boundary=secret-zq' }, body: 'x' })).status).toBe(415);
    expect((await req('%E0%A4%A-secret-zq')).status).toBe(400);
    expect((await req(`ok.echo?input=${encodeURIComponent('bad-secret-zq')}`)).status).toBe(400);
    expect((await req('ledger.post', { method: 'FOOZQ', headers: { 'content-type': 'application/json' }, body: '{}' })).status).toBe(405);
    expect((await req('ledger.post')).status).toBe(405); // GET to a mutation: the method is a standard one, kept
    const ev = (await events()) as Ev[];
    const se = serverErrors(ev);
    expect(se.map((e) => [e.error_code, e.exception!.values!.map((v) => v.message)])).toEqual([
      ['UNSUPPORTED_MEDIA_TYPE', ['Unsupported content-type']],
      ['BAD_REQUEST', ['Invalid URL-encoding in path', 'URI malformed']],
      ['BAD_REQUEST', ['Invalid JSON input', 'Invalid JSON input']],
      ['METHOD_NOT_SUPPORTED', ['Unsupported non-standard request to mutation procedure at path "ledger.post"']],
      ['METHOD_NOT_SUPPORTED', ['Unsupported GET-request to mutation procedure at path "ledger.post"']],
    ]);
    expect(attrs(se[0]!).content_type).toBe('text/x-zq-evil');
    expect(attrs(se[2]!).procedure_path).toBe('ok.echo'); // reported by the middleware, in its call's span
    expect(JSON.stringify(ev)).not.toMatch(/secret-zq|FOOZQ/);
  });

  it('client side: the TRPCClientError of an unknown path keeps the path the app code asked for (the app’s own bug, a bounded set)', async () => {
    const { events } = current;
    // eslint-disable-next-line @typescript-eslint/no-explicit-any -- a path the router does not have
    const api = createTRPCClient<typeof appRouter>({ links: [httpLink({ url: `${base}/api/trpc`, headers: { 'x-user': 'u-typo' } })] }) as any;
    const err = await api.profile.updat.mutate({ tag: 'typo' }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(TRPCClientError);
    captureException(err, { attributes: { side: 'client' } });
    const ev = (await events()) as Ev[];
    const ce = clientErrors(ev)[0]!;
    expect(ce.exception!.values![0]!.message).toBe('profile.updat NOT_FOUND');
    expect(ce.fingerprint).toEqual(['trpc', 'profile.updat', 'NOT_FOUND']);
    expect(serverErrors(ev)[0]).toMatchObject({ name: 'trpc.unknown', fingerprint: ['trpc', 'unknown_procedure'] });
  });

  it('no double records: the app captures before tRPC sees it, and the app’s own onError captures again', async () => {
    const { events } = current;
    const onError = createTrpcOnError(argusOptions);
    // An app that keeps its own onError and calls ours, then captures itself as well.
    const appHandler = wrapFetchHandler((req: Request) =>
      fetchRequestHandler({
        endpoint: '/api/trpc',
        req,
        router: appRouter,
        createContext: () => ({ userId: 'u-dup', role: 'user', sessionToken: SESSION_TOKEN }),
        onError: (opts) => {
          onError(opts);
          captureException(opts.error);
        },
      }),
    );
    const res = await appHandler(new Request(`${base}/api/trpc/audit.write,ledger.post?batch=1`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ 0: { tag: 'dup1' }, 1: { tag: 'dup2', delay: 0, secret: INPUT_SECRET } }) }));
    expect(res.status).toBe(500);
    const ev = (await events()) as Ev[];
    const errs = errorsOf(ev);
    expect(errs).toHaveLength(2);
    const audit = errs.find((e) => JSON.stringify(e.exception).includes('audit write dup1'))!;
    expect(audit).toMatchObject({ exception: { mechanism: 'explicit' }, subject_id: 'u-dup', attributes: { by: 'app' } });
    expect(ev.find((s) => s.kind === 'span' && s.span_id === audit.span_id)?.name).toBe('trpc.audit.write'); // still in its call's span
    const ledger = errs.find((e) => e !== audit)!;
    expect(ledger).toMatchObject({ name: 'trpc.ledger.post', exception: { mechanism: 'trpc' } });
  });
});
