'use client';
import Link from 'next/link';
import { useEffect, useState } from 'react';
import { createTRPCClient, httpBatchLink } from '@trpc/client';
import { flush } from '@getargus/browser';
import type { AppRouter } from '../server/trpc';
import { burn, explodeInBrowser, rejectInBrowser } from './client-lib';
import { failingAction } from './action/actions';

const trpc = createTRPCClient<AppRouter>({ links: [httpBatchLink({ url: '/api/trpc' })] });

function RenderBomb(): never {
  throw new Error('render exploded in <RenderBomb>');
}

export default function Home() {
  const [bomb, setBomb] = useState(false);
  const [log, setLog] = useState('idle');
  const [banner, setBanner] = useState(false);
  const [work, setWork] = useState(0);
  // A late insert above the content: a real layout shift for the Web Vitals check (CLS > 0).
  useEffect(() => {
    const t = setTimeout(() => setBanner(true), 400);
    return () => clearTimeout(t);
  }, []);
  const done = (label: string) => flush(3000).then(() => setLog(`${label}:flushed`));
  return (
    <main>
      {banner ? <p id="banner" style={{ height: 80, margin: 0 }}>late banner</p> : null}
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
      <button
        id="trpc-throw"
        onClick={() => {
          // Nobody handles this failure: the browser reports the tRPC client error as an unhandled
          // rejection. Nothing here tells Argus which request it came from.
          setTimeout(() => done('trpc-throw'), 1500);
          void trpc.offer.confirm.mutate({ listingId: 'L-42' });
        }}
      >
        trpc unhandled
      </button>
      <button id="action" onClick={async () => { try { await failingAction('L-42'); } catch { /* shown by Argus */ } await done('action'); }}>server action</button>
      <button id="work" onClick={() => { burn(80); setWork(work + 1); }}>work ({work})</button>
      <input id="note" aria-label="note" />
      <Link id="to-listing" href="/listings/42">listing 42</Link>
      {bomb ? <RenderBomb /> : null}
    </main>
  );
}
