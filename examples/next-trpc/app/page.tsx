'use client';
import { useState } from 'react';
import { createTRPCClient, httpBatchLink } from '@trpc/client';
import { flush } from '@argus-sdk/browser';
import type { AppRouter } from '../server/trpc';
import { explodeInBrowser, rejectInBrowser } from './client-lib';
import { failingAction } from './action/actions';

const trpc = createTRPCClient<AppRouter>({ links: [httpBatchLink({ url: '/api/trpc' })] });

function RenderBomb(): never {
  throw new Error('render exploded in <RenderBomb>');
}

export default function Home() {
  const [bomb, setBomb] = useState(false);
  const [log, setLog] = useState('idle');
  const done = (label: string) => flush(3000).then(() => setLog(`${label}:flushed`));
  return (
    <main>
      <h1>Argus P1 fixture</h1>
      <p id="log">{log}</p>
      <button id="throw" onClick={() => { setTimeout(() => done('throw'), 50); explodeInBrowser('L-42'); }}>uncaught</button>
      <button id="reject" onClick={() => { void rejectInBrowser(); setTimeout(() => done('reject'), 50); }}>unhandled rejection</button>
      <button id="render" onClick={() => { setTimeout(() => done('render'), 300); setBomb(true); }}>render error</button>
      <button
        id="trpc"
        onClick={async () => {
          // Three queries in ONE HTTP batch (two fail differently, one succeeds), plus a failing mutation.
          const results = await Promise.allSettled([
            trpc.offer.quote.query({ listingId: 'L-42' }),
            trpc.health.ping.query(),
            trpc.offer.forbidden.query(),
            trpc.offer.submit.mutate({ listingId: 'L-42', amount: 5000 }),
          ]);
          setLog(`trpc:${results.map((r) => r.status).join(',')}`);
          await done('trpc');
        }}
      >
        trpc batch
      </button>
      <button id="action" onClick={async () => { try { await failingAction('L-42'); } catch { /* shown by Argus */ } await done('action'); }}>server action</button>
      {bomb ? <RenderBomb /> : null}
    </main>
  );
}
