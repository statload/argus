// Client-side failure sites. Line numbers here are what the browser source map must resolve to.
export function explodeInBrowser(listingId: string): never {
  throw new TypeError(`cannot render offer form for ${listingId}`);
}

export function rejectInBrowser(): Promise<never> {
  return Promise.reject(new Error('background sync failed'));
}

/** Thrown after the page recorded breadcrumbs, a state mark and flags: the flight recorder check. */
export function failPaymentSheet(): never {
  throw new Error('payment sheet failed to open');
}

/** Thrown by a freshly loaded page whose previous document left breadcrumbs behind. */
export function failAfterReload(): never {
  throw new Error('stale basket after reload');
}

/** Blocks the main thread: gives the Web Vitals check an interaction with a known lower bound. */
export function burn(ms: number): void {
  const until = performance.now() + ms;
  while (performance.now() < until) {
    /* busy */
  }
}
