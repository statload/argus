'use client';
import Link from 'next/link';
import { useEffect, useState } from 'react';
import { createTRPCClient, httpBatchLink } from '@trpc/client';
import { breadcrumb, flush, getClient, mark, saveRecorderTail, setFlags } from '@getargus/browser';
import type { AppRouter } from '../server/trpc';
import { burn, explodeInBrowser, failAfterReload, failPaymentSheet, rejectInBrowser } from './client-lib';
import { failingAction } from './action/actions';

const trpc = createTRPCClient<AppRouter>({ links: [httpBatchLink({ url: '/api/trpc' })] });

/**
 * What the flight recorder costs in this browser: µs per recorded breadcrumb, µs per entry for
 * the scrubbing that now happens at flush, and ms for the one `sessionStorage` write on pagehide.
 */
function benchRecorder(): string {
  const client = getClient();
  if (!client) return 'bench:no-client';
  const attrs = { route: '/checkout/payment', method: 'POST', status_code: 502, order: 'ord_8231', note: 'user tapped pay while offline', retry: 2, flags: { fast: true } };
  const N = 50_000;
  for (let i = 0; i < 5000; i++) breadcrumb('bench.step', attrs);
  let record = Infinity;
  for (let round = 0; round < 5; round++) {
    const t0 = performance.now();
    for (let i = 0; i < N; i++) breadcrumb('bench.step', attrs);
    record = Math.min(record, ((performance.now() - t0) * 1000) / N);
  }
  // Scrub at flush: the 100 held breadcrumbs are unscrubbed until something reads them.
  let scrubMs = 0;
  let scrubbed = 0;
  for (let round = 0; round < 50; round++) {
    for (let i = 0; i < 100; i++) breadcrumb('bench.step', attrs);
    const t0 = performance.now();
    scrubbed += client.getRecorderEntries().filter((e) => e.name === 'bench.step').length;
    scrubMs += performance.now() - t0;
  }
  // The pagehide write: a full recorder, nothing scrubbed yet.
  let tailMs = Infinity;
  let tail = { entries: 0, bytes: 0 };
  for (let round = 0; round < 20; round++) {
    for (let i = 0; i < 100; i++) breadcrumb('bench.step', attrs);
    const t0 = performance.now();
    tail = saveRecorderTail(client);
    tailMs = Math.min(tailMs, performance.now() - t0);
  }
  return `bench:${JSON.stringify({ record_us: +record.toFixed(3), scrub_at_flush_us: +((scrubMs * 1000) / scrubbed).toFixed(3), tail_ms: +tailMs.toFixed(3), tail_entries: tail.entries, tail_bytes: tail.bytes, isolated: globalThis.crossOriginIsolated === true })}`;
}

function RenderBomb(): never {
  throw new Error('render exploded in <RenderBomb>');
}

export default function Home() {
  const [bomb, setBomb] = useState(false);
  const [log, setLog] = useState('idle');
  const [banner, setBanner] = useState(false);
  const [work, setWork] = useState(0);
  // A late insert above the content: a real layout shift for the Web Vitals check (CLS > 0).
  // Counted from the first paint, not from mount: a shift before anything was painted is no
  // shift, and on a loaded machine hydration can finish before Chrome paints at all.
  useEffect(() => {
    let t: ReturnType<typeof setTimeout> | undefined;
    const later = () => (t = setTimeout(() => setBanner(true), 400));
    let po: PerformanceObserver | undefined;
    if (performance.getEntriesByName('first-contentful-paint').length > 0 || typeof PerformanceObserver === 'undefined') later();
    else {
      po = new PerformanceObserver(() => {
        po?.disconnect();
        later();
      });
      po.observe({ type: 'paint', buffered: true });
    }
    return () => {
      po?.disconnect();
      if (t) clearTimeout(t);
    };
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
      <button
        id="recorder"
        onClick={() => {
          // What a user did before it broke: none of this is sent unless an error follows.
          setFlags({ checkout_v2: 'on', new_nav: true });
          mark('auth.signed_in', { method: 'password' });
          breadcrumb('cart.opened', { items: 2 });
          for (let i = 0; i < 130; i++) breadcrumb('cart.scroll', { position: i });
          breadcrumb('cart.pay.tapped', { contact: 'buyer@example.com' });
          setTimeout(() => done('recorder'), 50);
          failPaymentSheet();
        }}
      >
        error after activity
      </button>
      <button
        id="seed"
        onClick={() => {
          mark('auth.token_refreshed');
          breadcrumb('basket.item.added', { sku: 'A-1' });
          breadcrumb('basket.item.removed', { sku: 'A-1' });
          setLog('seed:recorded');
        }}
      >
        activity, then the page reloads
      </button>
      <button id="after-reload" onClick={() => { setTimeout(() => done('after-reload'), 50); failAfterReload(); }}>error after reload</button>
      <button id="bench" onClick={() => setLog(benchRecorder())}>recorder cost</button>
      <button id="work" onClick={() => { burn(80); setWork(work + 1); }}>work ({work})</button>
      <input id="note" aria-label="note" />
      <Link id="to-listing" href="/listings/42">listing 42</Link>
      {bomb ? <RenderBomb /> : null}
    </main>
  );
}
