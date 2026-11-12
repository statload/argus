import { initTRPC, TRPCError } from '@trpc/server';
import { z } from 'zod';
import { createTrpcMiddleware } from '@argus-sdk/node/trpc';
import { persistOffer, quoteOffer } from './offer';

const t = initTRPC.create();
const procedure = t.procedure.use(createTrpcMiddleware() as never);

export const appRouter = t.router({
  health: t.router({ ping: procedure.query(() => 'pong') }),
  offer: t.router({
    // Unexpected failure: a plain Error thrown below the procedure (becomes INTERNAL_SERVER_ERROR).
    submit: procedure.input(z.object({ listingId: z.string(), amount: z.number() })).mutation(({ input }) => persistOffer(input)),
    quote: procedure.input(z.object({ listingId: z.string() })).query(({ input }) => quoteOffer(input.listingId)),
    // Expected domain failure: must not be reported as a server defect.
    forbidden: procedure.query(() => {
      throw new TRPCError({ code: 'FORBIDDEN', message: 'not your listing' });
    }),
  }),
});

export type AppRouter = typeof appRouter;
