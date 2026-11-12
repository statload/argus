// Client-side failure sites. Line numbers here are what the browser source map must resolve to.
export function explodeInBrowser(listingId: string): never {
  throw new TypeError(`cannot render offer form for ${listingId}`);
}

export function rejectInBrowser(): Promise<never> {
  return Promise.reject(new Error('background sync failed'));
}

/** Blocks the main thread: gives the Web Vitals check an interaction with a known lower bound. */
export function burn(ms: number): void {
  const until = performance.now() + ms;
  while (performance.now() < until) {
    /* busy */
  }
}
