import { initTRPC } from '@trpc/server';
import { z } from 'zod';
import { createOffer, listOffers } from './offer';

const t = initTRPC.create();

export const appRouter = t.router({
  offer: t.router({
    list: t.procedure.query(() => listOffers()),
    create: t.procedure.input(z.object({ listingId: z.string(), amount: z.number() })).mutation(({ input }) => createOffer(input)),
  }),
});

export type AppRouter = typeof appRouter;
