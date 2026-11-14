'use client';
import Link from 'next/link';
import { useEffect } from 'react';
import { burn, tag } from '../../../lib/client-sites';

/**
 * The app's own view of itself, for the "Web Vitals and route timing do not change the app" cells:
 * the matrix opens this page with the SDK on and with `?argus=off` and compares what it records.
 * Everything here is what an app might reasonably do and depend on.
 */
export interface WorkProbe {
  /** The app's own PerformanceObserver still receives the entries the SDK also observes. */
  observed: Record<string, number>;
  /** The app's window.onerror / unhandledrejection listeners still run, and nothing was prevented. */
  onerrorCalls: number;
  rejectionEvents: number;
  rejectionPrevented: boolean;
  /** Handler cost and click → next frame, in ms, of N clicks on a 20 ms task. */
  clicks: number[];
  /** What the app's own fetch got back. */
  echo?: { status: number; header: string | null; body: string };
  /** Client navigations: click → destination effect, in ms. */
  navs: number[];
  /** `pageshow.persisted` after leaving and coming back (bfcache). */
  persisted?: boolean;
}

declare global {
  interface Window {
    __work?: WorkProbe;
    __navStart?: number;
  }
}

export default function Work() {
  useEffect(() => {
    if (window.__work) return;
    const probe: WorkProbe = { observed: {}, onerrorCalls: 0, rejectionEvents: 0, rejectionPrevented: false, clicks: [], navs: [] };
    window.__work = probe;
    for (const type of ['largest-contentful-paint', 'layout-shift', 'event', 'first-input', 'paint', 'navigation']) {
      try {
        new PerformanceObserver((list) => {
          probe.observed[type] = (probe.observed[type] ?? 0) + list.getEntries().length;
        }).observe({ type, buffered: true, ...(type === 'event' ? { durationThreshold: 16 } : {}) } as PerformanceObserverInit);
      } catch {
        /* entry type not supported by this browser: same with and without the SDK */
      }
    }
    const previous = window.onerror;
    window.onerror = (...args) => {
      probe.onerrorCalls += 1;
      return typeof previous === 'function' ? previous.apply(window, args) : false;
    };
    window.addEventListener('unhandledrejection', (e) => {
      probe.rejectionEvents += 1;
      // Read after every other listener of this dispatch ran.
      setTimeout(() => {
        probe.rejectionPrevented = probe.rejectionPrevented || e.defaultPrevented;
      }, 0);
    });
    window.addEventListener('pageshow', (e) => {
      if (e.persisted) probe.persisted = true;
    });
  }, []);
  return (
    <main>
      <h1 id="work-title">work</h1>
      <button
        id="work-click"
        onClick={() => {
          const t0 = performance.now();
          burn(20);
          const handler = performance.now() - t0;
          requestAnimationFrame(() => {
            setTimeout(() => {
              window.__work?.clicks.push(+(performance.now() - t0).toFixed(2), +handler.toFixed(2));
            }, 0);
          });
        }}
      >
        20 ms of work
      </button>
      <button
        id="work-fetch"
        onClick={async () => {
          const res = await fetch('/api/echo', { method: 'POST', body: 'matrix-body' });
          if (window.__work) window.__work.echo = { status: res.status, header: res.headers.get('x-echo'), body: await res.text() };
        }}
      >
        fetch
      </button>
      <button
        id="work-throw"
        onClick={() => {
          setTimeout(() => {
            throw new Error(`matrix work: app-level error (the app counts it itself) ${tag()}`);
          }, 0);
          void Promise.reject(new Error(`matrix work: app-level rejection ${tag()}`));
        }}
      >
        throw
      </button>
      <Link id="work-nav" href="/work/next" onClick={() => (window.__navStart = performance.now())}>
        next
      </Link>
    </main>
  );
}
