/**
 * tRPC's client error (`TRPCClientError`, browser / React Native) without the server's text. Its
 * message is whatever the server's error said — a ZodError's issues JSON for bad input (title
 * `TRPCClientError: [`), a message built from data — and its stack is the tRPC client's, the same
 * for every procedure, so every call grouped into one issue. Recognised by shape (no import):
 * name `TRPCClientError` and `data.code` (the error shape tRPC sends).
 *
 * The message becomes `<procedure path> <code>` (an application code the server sent as its
 * message, `ACCOUNT_FROZEN`, is kept after it); the event groups per procedure and code.
 */
const RE_PATH = /^[\w$-]{1,64}(?:\.[\w$-]{1,64}){0,15}$/;
const RE_CODE = /^[A-Z][A-Z0-9_]{1,63}$/;

export interface TrpcClientCall {
  path: string | undefined;
  code: string;
  message: string;
}

export function trpcClientCall(err: unknown): TrpcClientCall | undefined {
  try {
    const e = err as { name?: unknown; message?: unknown; data?: { code?: unknown; path?: unknown } | null } | null;
    if (!e || typeof e !== 'object' || e.name !== 'TRPCClientError') return undefined;
    const code = e.data?.code;
    if (typeof code !== 'string' || !RE_CODE.test(code)) return undefined;
    const p = e.data?.path;
    const path = typeof p === 'string' && RE_PATH.test(p) ? p : undefined;
    const m = e.message;
    const app = typeof m === 'string' && RE_CODE.test(m) && m !== code && m.length > 2 ? ` ${m}` : '';
    return { path, code, message: `${path ?? 'unknown procedure'} ${code}${app}` };
  } catch {
    return undefined;
  }
}
