import type { BrowserOptions } from '@getargus/browser';
import { initClient } from '@getargus/browser/next';

// DSN, environment and release: the <meta> tags the root layout renders at request time. The
// artifact set id: compiled in by withArgus.
//
// Two switches exist for the matrix only (scripts/next-matrix), read from the page URL:
//   ?argus=off        the SDK is not started: the baseline the "does not change the app" cells compare against;
//   ?keepalive=fails  the transport is given a fetch that refuses keepalive requests, as a browser
//                     does when the page's 64 KiB keepalive budget is used up: the SDK must fall back to sendBeacon.
const mode = typeof location === 'undefined' ? '' : location.search;
if (!/[?&]argus=off\b/.test(mode)) {
  const refuseKeepalive = /[?&]keepalive=fails\b/.test(mode);
  const nativeFetch = window.fetch.bind(window); // before the SDK's network collector wraps it
  const refusing = (url: string, init: RequestInit) =>
    init.keepalive ? Promise.reject(new TypeError('Failed to fetch (keepalive refused by the matrix)')) : nativeFetch(url, init);
  initClient(refuseKeepalive ? { fetch: refusing as unknown as NonNullable<BrowserOptions['fetch']> } : {});
}

export { onRouterTransitionStart } from '@getargus/browser/next';
