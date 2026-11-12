import { hostOf, normalizePath, type ArgusClient, type Unsubscribe } from '@argus-sdk/core';

export interface ErrorCollectorOptions {
  /** Record failed <script>/<img>/<link> loads as low-priority `resource.error` network events. Default true. */
  resourceErrors?: boolean;
  unhandledRejections?: boolean;
}

function pathOf(url: string): string {
  const m = /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\/[^/?#]*([^?#]*)/.exec(url);
  return normalizePath(m ? m[1] || '/' : url);
}

/**
 * Global `error` (capture phase, so resource errors are seen too) and promise rejection
 * listeners. They only observe: default browser behaviour is never prevented.
 */
export function installErrorCollectors(client: ArgusClient, opts: ErrorCollectorOptions = {}, win: Window = window): Unsubscribe {
  const rejections = new WeakMap<object, string>();

  const onError = (ev: Event): void => {
    try {
      const target = ev.target as (Element & { src?: string; href?: string }) | Window | null;
      const isElement = !!target && target !== win && typeof (target as Element).tagName === 'string';
      if (isElement) {
        // Resource load failure: not a script exception, never reported as an error occurrence.
        if (opts.resourceErrors === false) return;
        const el = target as Element & { src?: string; href?: string };
        const url = String(el.src || el.href || '');
        const host = hostOf(url);
        const sameHost = host !== undefined && host === win.location.host;
        client.emit({
          kind: 'network',
          name: 'resource.error',
          level: 'warning',
          outcome: 'error',
          attributes: { tag: el.tagName.toLowerCase(), host: sameHost ? host : host ? '[external]' : undefined, route: sameHost ? pathOf(url) : undefined },
        });
        return;
      }
      const e = ev as ErrorEvent;
      if (e.error !== undefined && e.error !== null) {
        client.captureException(e.error, { mechanism: 'onerror', handled: false });
        return;
      }
      // Cross-origin "Script error." or a browser that gives no error object: keep what is known.
      const message = typeof e.message === 'string' && e.message ? e.message : 'Script error.';
      const synthetic: { name: string; message: string; stack?: string } = { name: 'Error', message };
      if (e.filename) synthetic.stack = `@${e.filename}:${e.lineno || 0}:${e.colno || 0}`;
      client.captureException(synthetic, { mechanism: 'onerror', handled: false, attributes: { synthetic: true } });
    } catch {
      client.health.sdkError();
    }
  };

  const onRejection = (ev: Event): void => {
    try {
      const e = ev as PromiseRejectionEvent;
      const id = client.captureException(e.reason, { mechanism: 'unhandledrejection', handled: false });
      if (id && e.promise && typeof e.promise === 'object') rejections.set(e.promise, id);
      // No preventDefault(): the browser still logs the rejection as usual.
    } catch {
      client.health.sdkError();
    }
  };

  const onRejectionHandled = (ev: Event): void => {
    try {
      const e = ev as PromiseRejectionEvent;
      const id = e.promise && typeof e.promise === 'object' ? rejections.get(e.promise) : undefined;
      // Late-handled: the earlier report stands, this records that a handler was attached afterwards.
      client.emit({ kind: 'domain', name: 'argus.rejection_handled', level: 'info', attributes: { capture_id: id ?? null } });
    } catch {
      client.health.sdkError();
    }
  };

  win.addEventListener('error', onError, true);
  const rej = opts.unhandledRejections !== false;
  if (rej) {
    win.addEventListener('unhandledrejection', onRejection);
    win.addEventListener('rejectionhandled', onRejectionHandled);
  }
  return () => {
    win.removeEventListener('error', onError, true);
    if (rej) {
      win.removeEventListener('unhandledrejection', onRejection);
      win.removeEventListener('rejectionhandled', onRejectionHandled);
    }
  };
}
