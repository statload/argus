// The backend of the tRPC load run: a real tRPC 11 router behind the fetch adapter (what a Next
// route handler runs), served by node:http, instrumented as the @getargus/node README says.
//   ARGUS_DSN=… node scripts/trpc-load/server.mjs <port>
// GET /__flush delivers everything the SDK holds and answers when it is done.
import http from 'node:http';
import { load, loadSdk, SECRETS } from './lib.mjs';

const { initTRPC, TRPCError } = await load('@trpc/server');
const { fetchRequestHandler } = await load('@trpc/server/adapters/fetch');
const { z } = await load('zod');
const argus = await loadSdk('index');
const { createTrpcMiddleware, createTrpcOnError } = await loadSdk('trpc');

argus.init({ dsn: process.env.ARGUS_DSN, release: 'trpc-load-server@1.0.0', environment: 'e2e', captureProcessErrors: false });

class DbError extends Error {
  name = 'DbError';
}
class LedgerError extends Error {
  name = 'LedgerError';
}
class OfferLimitError extends Error {
  name = 'OfferLimitError';
}

const options = {
  subject: (ctx) => ctx.userId,
  classify: (error, call) => (error.cause instanceof OfferLimitError ? 'expected' : call.code === 'UNAUTHORIZED' ? 'ignore' : undefined),
};
const t = initTRPC.context().create();
const procedure = t.procedure.use(createTrpcMiddleware(options));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const input = z.object({ tag: z.string(), delay: z.number() });

const router = t.router({
  ok: t.router({ echo: procedure.input(input).query(async ({ input }) => (await sleep(input.delay), input.tag)) }),
  ledger: t.router({
    post: procedure.input(input.extend({ secret: z.string() })).mutation(async ({ input }) => {
      await sleep(input.delay);
      throw new LedgerError(`ledger rejected ${input.tag}`, { cause: new DbError(`deadlock on ${input.tag}`) });
    }),
  }),
  offer: t.router({
    limit: procedure.input(input).mutation(async ({ input }) => {
      await sleep(input.delay);
      throw new TRPCError({ code: 'INTERNAL_SERVER_ERROR', message: `offer limit ${input.tag}`, cause: new OfferLimitError(`limit ${input.tag}`) });
    }),
  }),
  secret: t.router({
    read: procedure.input(input).query(async ({ input, ctx }) => {
      await sleep(input.delay);
      if (ctx.role !== 'admin') throw new TRPCError({ code: 'FORBIDDEN', message: `not for ${input.tag}` });
      return input.tag;
    }),
  }),
  profile: t.router({
    update: procedure.input(input.extend({ email: z.email(), password: z.string().min(40) })).mutation(({ input }) => input.tag),
  }),
  session: t.router({
    check: procedure.input(input).query(() => {
      throw new TRPCError({ code: 'UNAUTHORIZED' });
    }),
  }),
});

const handler = argus.wrapFetchHandler(
  (req) =>
    fetchRequestHandler({
      endpoint: '/api/trpc',
      req,
      router,
      createContext: () => {
        const user = req.headers.get('x-user') ?? undefined;
        return { userId: user, role: user?.startsWith('admin') ? 'admin' : 'user', sessionToken: SECRETS.sessionToken };
      },
      onError: createTrpcOnError(options),
    }),
  { route: '/api/trpc/[trpc]' },
);

const port = Number(process.argv[2]);
const server = http.createServer(async (req, res) => {
  try {
    const url = new URL(req.url ?? '/', `http://127.0.0.1:${port}`);
    if (url.pathname === '/__flush') {
      // A cycle can end early (the server's rate limit answers 429 and the SDK backs off): repeat
      // until the queue is empty, bounded.
      const end = Date.now() + 120_000;
      let h = await argus.getHealth();
      while (h && h.queue_depth > 0 && Date.now() < end) {
        await argus.flush({ timeoutMs: 30_000, ignoreBackoff: true });
        h = await argus.getHealth();
        if (h && h.queue_depth > 0) await new Promise((r) => setTimeout(r, 250));
      }
      res.end(JSON.stringify({ queue_depth: h?.queue_depth, delivered: h?.delivered, dropped: h?.dropped }));
      return;
    }
    const chunks = [];
    for await (const c of req) chunks.push(c);
    const headers = new Headers();
    for (const [k, v] of Object.entries(req.headers)) if (typeof v === 'string') headers.set(k, v);
    const method = req.method ?? 'GET';
    const response = await handler(new Request(url, { method, headers, body: method === 'GET' ? undefined : Buffer.concat(chunks) }));
    res.writeHead(response.status, Object.fromEntries(response.headers));
    res.end(Buffer.from(await response.arrayBuffer()));
  } catch (e) {
    console.error('bridge failed', e);
    res.statusCode = 500;
    res.end();
  }
});
server.listen(port, '127.0.0.1', () => console.log(`listening ${port}`));
