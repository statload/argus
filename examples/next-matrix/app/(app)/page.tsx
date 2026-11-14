'use client';
import Link from 'next/link';
import { useState } from 'react';
import { failBeforeLeaving, failInBoundary, failOnClick, failWhileOffline, failWithStorageBlocked, rejectInBackground } from '../../lib/client-sites';
import { saveDraftAction } from './actions';

function BoundaryPanel(): never {
  failInBoundary();
}

/** The browser cells of scripts/next-matrix: every button is one way an error happens in a page. */
export default function Home() {
  const [panel, setPanel] = useState(false);
  const [log, setLog] = useState('ready');
  return (
    <main>
      <h1>Argus G8 matrix</h1>
      <p id="log">{log}</p>
      <button id="uncaught" onClick={() => failOnClick()}>uncaught error</button>
      <button id="rejection" onClick={() => void rejectInBackground()}>unhandled rejection</button>
      <button id="boundary" onClick={() => setPanel(true)}>error boundary</button>
      <button
        id="action"
        onClick={async () => {
          try {
            await saveDraftAction('D-7');
          } catch {
            setLog('action:failed');
          }
        }}
      >
        server action
      </button>
      {/* Thrown, then the page goes away in the same task: only an unload-time send can deliver it. */}
      <button
        id="leave"
        onClick={() => {
          setTimeout(() => {
            window.location.href = '/work/next';
          }, 0);
          failBeforeLeaving(new URLSearchParams(window.location.search).get('cell') ?? 'leave');
        }}
      >
        error, then leave
      </button>
      {/* The same error without a navigation of its own: the tab is closed from outside (close cells). */}
      <button id="leave-stay" onClick={() => failBeforeLeaving(new URLSearchParams(window.location.search).get('cell') ?? 'leave')}>
        error, the tab is closed
      </button>
      <button id="storage" onClick={() => failWithStorageBlocked()}>error with storage blocked</button>
      <button id="offline" onClick={() => failWhileOffline()}>error while offline</button>
      <Link id="to-nav-target" href="/nav-target">navigate (client render fails)</Link>{' '}
      <Link id="to-rsc" href="/rsc">navigate (server component fails)</Link>{' '}
      <Link id="to-work" href="/work">work page</Link>
      {panel ? <BoundaryPanel /> : null}
    </main>
  );
}
