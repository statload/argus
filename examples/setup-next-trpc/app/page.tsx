'use client';
import { createTRPCClient, httpBatchLink } from '@trpc/client';
import { useState } from 'react';
import type { AppRouter } from '../server/router';

const trpc = createTRPCClient<AppRouter>({ links: [httpBatchLink({ url: '/api/trpc' })] });

export default function Page() {
  const [log, setLog] = useState('');
  return (
    <main>
      <h1>Offers</h1>
      <button id="create" onClick={() => trpc.offer.create.mutate({ listingId: 'L-1', amount: 120 }).then(() => setLog('created'), (e: Error) => setLog(e.message))}>
        Create offer
      </button>
      <p id="log">{log}</p>
    </main>
  );
}
