import { fetchRequestHandler } from '@trpc/server/adapters/fetch';
import { wrapFetchHandler } from '@getargus/node';
import { createTrpcOnError } from '@getargus/node/trpc';
import { appRouter, argusTrpc } from '../../../../server/trpc';

export const dynamic = 'force-dynamic';

// One request span per HTTP call; each procedure of a batch becomes a child span of it.
const handler = wrapFetchHandler(
  (req: Request) => fetchRequestHandler({ endpoint: '/api/trpc', req, router: appRouter, createContext: () => ({}), onError: createTrpcOnError(argusTrpc) }),
  { route: '/api/trpc/[trpc]' },
);

export { handler as GET, handler as POST };
