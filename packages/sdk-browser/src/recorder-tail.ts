/**
 * The flight recorder across a full page load (ADR 0015).
 *
 * In a browser an error is captured by JavaScript, and capturing it flushes the recorder into the
 * IndexedDB spool at that moment — nothing has to be persisted for the error itself. What a page
 * loses is the recorder of the PREVIOUS document: a reload, or a hard navigation in a multi-page
 * app, starts with an empty one, and "the user did X, the page reloaded, then it broke" has no X.
 *
 * So the newest entries are written to `sessionStorage` once, on `pagehide`, and read back by the
 * next document of the same tab and product session. Deliberately not more than that:
 *  - bounded: the newest 50 entries / 32 KiB — one synchronous write when the page goes away
 *    (0.5–0.6 ms in Chrome for a full tail of 50 entries / 29.5 KB, scrubbing included; measured in
 *    the real run by `scripts/p1-drive-browser.mjs`);
 *  - scrubbed before it is written, like everything that leaves memory;
 *  - `sessionStorage`, not IndexedDB: synchronous (an async write may never finish in `pagehide`),
 *    per tab, and gone when the tab closes — a tail must not reach another tab or a later visit;
 *  - nothing is written while the page is alive: there is no periodic I/O and no write on error.
 */
import type { ArgusClient, ArgusEvent, Unsubscribe } from '@getargus/core';

export const RECORDER_TAIL_KEY = 'argus.recorder.v1';
export const RECORDER_TAIL_MAX_ENTRIES = 50;
export const RECORDER_TAIL_MAX_BYTES = 32 * 1024;

interface StoredTail {
  session: string;
  saved_at: number;
  entries: ArgusEvent[];
}

/** Writes the newest recorder entries of `sessionId`. Returns what was written; never throws. */
export function saveRecorderTail(client: ArgusClient, win: Window = window, sessionId = client.getSessionId()): { entries: number; bytes: number } {
  try {
    if (!sessionId) return { entries: 0, bytes: 0 };
    const all = client.getRecorderEntries(RECORDER_TAIL_MAX_ENTRIES); // only these are scrubbed, here
    const tail: ArgusEvent[] = [];
    let bytes = 0;
    for (let i = all.length - 1; i >= 0 && tail.length < RECORDER_TAIL_MAX_ENTRIES; i--) {
      const size = JSON.stringify(all[i]).length;
      if (bytes + size > RECORDER_TAIL_MAX_BYTES) break;
      bytes += size;
      tail.unshift(all[i]!);
    }
    if (tail.length === 0) {
      win.sessionStorage.removeItem(RECORDER_TAIL_KEY);
      return { entries: 0, bytes: 0 };
    }
    const stored: StoredTail = { session: sessionId, saved_at: Date.now(), entries: tail };
    win.sessionStorage.setItem(RECORDER_TAIL_KEY, JSON.stringify(stored));
    return { entries: tail.length, bytes };
  } catch {
    return { entries: 0, bytes: 0 }; // storage blocked or full: the next page starts empty, as before
  }
}

/**
 * Takes the stored tail out of `sessionStorage` (it is consumed either way) and seeds the
 * recorder with it when it belongs to the session that is continuing. Returns how many entries
 * were taken.
 */
export function restoreRecorderTail(client: ArgusClient, win: Window, session: { id: string; lastActivityAt: number } | null | undefined, timeoutMs: number): number {
  try {
    const raw = win.sessionStorage.getItem(RECORDER_TAIL_KEY);
    if (!raw) return 0;
    win.sessionStorage.removeItem(RECORDER_TAIL_KEY);
    const stored = JSON.parse(raw) as Partial<StoredTail> | null;
    if (!stored || typeof stored !== 'object' || !Array.isArray(stored.entries) || typeof stored.session !== 'string') return 0;
    const now = Date.now();
    // Only the same product session, still within its inactivity window: after that the next
    // error belongs to a new session and context from the old one would mislead.
    if (!session || session.id !== stored.session || now - session.lastActivityAt >= timeoutMs) return 0;
    return client.seedRecorder(stored.entries.slice(-RECORDER_TAIL_MAX_ENTRIES));
  } catch {
    return 0;
  }
}

/** `pagehide` → save. A page restored from the back/forward cache still has its recorder: drop the copy. */
export function installRecorderTail(client: ArgusClient, win: Window = window): Unsubscribe {
  const onHide = (): void => void saveRecorderTail(client, win);
  const onShow = (e: Event): void => {
    if ((e as PageTransitionEvent).persisted) {
      try {
        win.sessionStorage.removeItem(RECORDER_TAIL_KEY);
      } catch {
        /* ignore */
      }
    }
  };
  win.addEventListener('pagehide', onHide);
  win.addEventListener('pageshow', onShow);
  return () => {
    win.removeEventListener('pagehide', onHide);
    win.removeEventListener('pageshow', onShow);
  };
}
