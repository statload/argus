'use client';
import { failUnderCsp } from '../../../lib/client-sites';

// next.config sends `Content-Security-Policy: connect-src 'self'` for this path only: the browser
// refuses every send to Argus, and the SDK must say so (csp_blocked) in every browser.
export default function Page() {
  return (
    <button id="csp-throw" onClick={() => failUnderCsp()}>
      error under a strict CSP
    </button>
  );
}
