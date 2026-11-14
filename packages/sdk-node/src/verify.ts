// The release check of a Node service without Next.js (`argus-build verify --release <r> --platform
// node`, docs/setup.md "Prove monitoring on every release").
import { captureException, getClient } from '@getargus/core';

/**
 * `GET /api/argus-verify?nonce=<token>`: reports one error carrying the token, answers 500, returns
 * true. Does nothing (false; `next()` when given) for any other request, or unless ARGUS_VERIFY=1
 * and the SDK is enabled. Never throws. `http`: `if (handleVerifyRequest(req, res)) return;`,
 * Express / Connect: `app.use(handleVerifyRequest)`.
 */
export function handleVerifyRequest(
  req: { method?: string | undefined; url?: string | undefined },
  res: { headersSent?: boolean; statusCode: number; end(body?: string): unknown },
  next?: () => void,
): boolean {
  let url: URL | undefined;
  try {
    if (process.env.ARGUS_VERIFY === '1' && getClient()?.enabled && (req.method ?? 'GET') === 'GET' && !res.headersSent) {
      const u = new URL(req.url ?? '/', 'http://app');
      if (u.pathname === '/api/argus-verify') url = u;
    }
  } catch {
    /* not this check's request */
  }
  if (!url) {
    next?.();
    return false;
  }
  try {
    const nonce = (url.searchParams.get('nonce') ?? 'none').replace(/[^A-Za-z0-9-]/g, '').slice(0, 64);
    captureException(new Error(`Argus verification error (server) ${nonce}`), { handled: false });
    res.statusCode = 500;
    res.end('Argus verification error');
  } catch {
    /* answered or not, the request was this check's */
  }
  return true;
}
