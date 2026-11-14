import { initTRPC, TRPCError } from '@trpc/server';
import { z } from 'zod';
import { createTrpcMiddleware, type TrpcOptions } from '@getargus/node/trpc';
import { confirmOffer, persistOffer, quoteOffer } from './offer';
import { reserveOffer } from './reserve';

const t = initTRPC.create();
/** One options object for the middleware and the adapter's onError (route.ts). */
export const argusTrpc: TrpcOptions = {};
const procedure = t.procedure.use(createTrpcMiddleware(argusTrpc));

export const appRouter = t.router({
  health: t.router({ ping: procedure.query(() => 'pong') }),
  offer: t.router({
    // Unexpected failure: a plain Error thrown below the procedure (becomes INTERNAL_SERVER_ERROR).
    submit: procedure.input(z.object({ listingId: z.string(), amount: z.number() })).mutation(({ input }) => persistOffer(input)),
    quote: procedure.input(z.object({ listingId: z.string() })).query(({ input }) => quoteOffer(input.listingId)),
    // Fails on the server; the page lets the client error go unhandled (the causal chain check).
    confirm: procedure.input(z.object({ listingId: z.string() })).mutation(({ input }) => confirmOffer(input.listingId)),
    // Fails in PostgreSQL: a statement timeout below the procedure (the dependency context check).
    reserve: procedure.input(z.object({ listingId: z.string() })).mutation(({ input }) => reserveOffer(input.listingId)),
    // Expected domain failure: must not be reported as a server defect.
    forbidden: procedure.query(() => {
      throw new TRPCError({ code: 'FORBIDDEN', message: 'not your listing' });
    }),
  }),
});

export type AppRouter = typeof appRouter;
