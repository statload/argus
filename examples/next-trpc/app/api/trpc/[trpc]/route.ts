import { fetchRequestHandler } from '@trpc/server/adapters/fetch';
import { wrapFetchHandler } from '@argus-sdk/node';
import { createTrpcOnError } from '@argus-sdk/node/trpc';
import { appRouter } from '../../../../server/trpc';

export const dynamic = 'force-dynamic';

// One request span per HTTP call; each procedure of a batch becomes a child span of it.
const handler = wrapFetchHandler(
  (req: Request) => fetchRequestHandler({ endpoint: '/api/trpc', req, router: appRouter, createContext: () => ({}), onError: createTrpcOnError() as never }),
  { route: '/api/trpc/[trpc]' },
);

export { handler as GET, handler as POST };
