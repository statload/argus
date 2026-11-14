// Browser-side failure sites (and the one SSR site of a client component). The matrix locates each
// expected source line by the text of its message. Every browser message ends with the `e` query
// parameter of the page (`[chromium]`, `[webkit]`, …), so one project can hold the runs of several
// browsers and each occurrence still says which browser sent it.

/** `[<engine>]` from the `e` parameter of the URL the tab was opened with (kept across client navigations). */
export function tag(): string {
  try {
    const w = window as Window & { __matrixEngine?: string };
    w.__matrixEngine ??= new URLSearchParams(window.location.search).get('e') ?? 'none';
    return `[${w.__matrixEngine}]`;
  } catch {
    return '[none]';
  }
}
if (typeof window !== 'undefined') tag();

/** Runs while a client component renders. On the server it throws: only the SSR pass fails. */
export function ssrOnlyRow(): string {
  if (typeof window === 'undefined') throw new Error('matrix ssr: row could not be rendered on the server');
  return 'rendered in the browser';
}

export function failOnClick(): never {
  throw new TypeError(`matrix browser: click handler failed ${tag()}`);
}

export function rejectInBackground(): Promise<never> {
  return Promise.reject(new Error(`matrix browser: background refresh rejected ${tag()}`));
}

export function failInBoundary(): never {
  throw new Error(`matrix boundary: panel render failed ${tag()}`);
}

export function failAfterNavigation(): never {
  throw new Error(`matrix navigation: destination page render failed ${tag()}`);
}

export function failInRootLayout(): never {
  throw new Error(`matrix global: root layout render failed ${tag()}`);
}

/** Thrown right before the page goes away (unload / close / beacon cells): `cell` names the cell. */
export function failBeforeLeaving(cell: string): never {
  throw new Error(`matrix delivery: error just before the page went away (${cell}) ${tag()}`);
}

export function failWithStorageBlocked(): never {
  throw new Error(`matrix storage: error while storage was blocked ${tag()}`);
}

export function failWhileOffline(): never {
  throw new Error(`matrix offline: error while the browser was offline ${tag()}`);
}

export function failUnderCsp(): never {
  throw new Error(`matrix csp: error on a page whose CSP blocks Argus ${tag()}`);
}

/** Blocks the main thread for `ms`: work with a known cost for the "does not change the app" cells. */
export function burn(ms: number): void {
  const until = performance.now() + ms;
  while (performance.now() < until) {
    /* busy */
  }
}
