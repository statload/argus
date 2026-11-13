/**
 * Migration layer: the call shapes applications already use with Sentry-style SDKs
 * (`captureException(err, { tags, extra, level, fingerprint })`, `addBreadcrumb`, `withScope`,
 * `setUser`, …) on top of the Argus client. It is an API shim for moving call sites over by
 * changing an import; it is not protocol compatibility and accepts no foreign DSN.
 *
 * Platform packages expose it as `@getargus/<platform>/compat`.
 */
import type { ArgusClient, ArgusOptions, CaptureOptions } from './client';
import type { Level } from './wire';

export type CompatLevel = 'fatal' | 'error' | 'warning' | 'log' | 'info' | 'debug';
type Primitive = string | number | boolean | bigint | symbol | null | undefined;

export interface CompatUser {
  id?: string | number;
  [key: string]: unknown;
}

export interface CompatContext {
  level?: CompatLevel;
  tags?: Record<string, Primitive>;
  extra?: Record<string, unknown>;
  contexts?: Record<string, Record<string, unknown> | null | undefined>;
  fingerprint?: string[];
  user?: CompatUser | null;
}

export interface CompatBreadcrumb {
  type?: string;
  category?: string;
  message?: string;
  level?: CompatLevel;
  data?: Record<string, unknown>;
  timestamp?: number;
}

export interface CompatScope {
  setTag(key: string, value: Primitive): CompatScope;
  setTags(tags: Record<string, Primitive>): CompatScope;
  setExtra(key: string, value: unknown): CompatScope;
  setExtras(extras: Record<string, unknown>): CompatScope;
  setContext(name: string, context: Record<string, unknown> | null): CompatScope;
  setLevel(level: CompatLevel): CompatScope;
  setFingerprint(fingerprint: string[]): CompatScope;
  setUser(user: CompatUser | null): CompatScope;
  clear(): CompatScope;
}

export type CompatInitOptions<O extends ArgusOptions> = O & {
  /** Accepted and ignored: Argus scrubs in the SDK and again on the server. */
  sendDefaultPii?: boolean;
  /** Accepted and ignored: Argus has no transaction sampling. */
  tracesSampleRate?: number;
  integrations?: unknown;
};

export interface CompatApi<O extends ArgusOptions> {
  init(options: CompatInitOptions<O>): ArgusClient;
  captureException(error: unknown, context?: CompatContext | ((scope: CompatScope) => unknown)): string;
  captureMessage(message: string, context?: CompatContext | CompatLevel | ((scope: CompatScope) => unknown)): string;
  /** Held in memory and sent only if an error follows (see `ArgusClient.breadcrumb`). */
  addBreadcrumb(breadcrumb: CompatBreadcrumb): void;
  setUser(user: CompatUser | null): void;
  setTag(key: string, value: Primitive): void;
  setTags(tags: Record<string, Primitive>): void;
  setExtra(key: string, value: unknown): void;
  setExtras(extras: Record<string, unknown>): void;
  setContext(name: string, context: Record<string, unknown> | null): void;
  withScope<T>(callback: (scope: CompatScope) => T): T;
  flush(timeoutMs?: number): Promise<boolean>;
  close(timeoutMs?: number): Promise<boolean>;
  getClient(): ArgusClient | undefined;
}

const LEVELS: Record<CompatLevel, Level> = { fatal: 'fatal', error: 'error', warning: 'warning', log: 'info', info: 'info', debug: 'debug' };
const levelOf = (l: CompatLevel | undefined): Level | undefined => (l === undefined ? undefined : (LEVELS[l] ?? 'info'));

interface ScopeState {
  level?: CompatLevel;
  tags: Record<string, Primitive>;
  extra: Record<string, unknown>;
  contexts: Record<string, Record<string, unknown>>;
  fingerprint?: string[];
}

const emptyState = (): ScopeState => ({ tags: {}, extra: {}, contexts: {} });
const cloneState = (s: ScopeState): ScopeState => {
  const out: ScopeState = { tags: { ...s.tags }, extra: { ...s.extra }, contexts: { ...s.contexts } };
  if (s.level) out.level = s.level;
  if (s.fingerprint) out.fingerprint = [...s.fingerprint];
  return out;
};

function applyContext(state: ScopeState, ctx: CompatContext): void {
  if (ctx.level) state.level = ctx.level;
  if (ctx.tags) Object.assign(state.tags, ctx.tags);
  if (ctx.extra) Object.assign(state.extra, ctx.extra);
  if (ctx.contexts) for (const [k, v] of Object.entries(ctx.contexts)) v ? (state.contexts[k] = v) : delete state.contexts[k];
  if (ctx.fingerprint) state.fingerprint = [...ctx.fingerprint];
}

/** `extra` keys at the top level (what the dashboards read), `tags` / `contexts` as sub-objects. */
function captureOptions(state: ScopeState, fallbackLevel?: Level): CaptureOptions {
  const out: CaptureOptions = {};
  const level = levelOf(state.level) ?? fallbackLevel;
  if (level) out.level = level;
  const attributes: Record<string, unknown> = { ...state.extra };
  if (Object.keys(state.tags).length > 0) attributes.tags = { ...state.tags };
  if (Object.keys(state.contexts).length > 0) attributes.contexts = { ...state.contexts };
  if (Object.keys(attributes).length > 0) out.attributes = attributes;
  // "{{ default }}" asks for the computed grouping: no custom key then.
  if (state.fingerprint && state.fingerprint.length > 0 && !state.fingerprint.some((p) => /^\{\{\s*default\s*\}\}$/.test(p))) {
    out.fingerprint = [...state.fingerprint];
  }
  return out;
}

export function createCompat<O extends ArgusOptions>(deps: { init: (options: O) => ArgusClient; getClient: () => ArgusClient | undefined }): CompatApi<O> {
  const globalScope = emptyState();
  // `withScope` callbacks are synchronous: a plain stack is enough and works on every platform.
  const stack: ScopeState[] = [];
  const current = (): ScopeState => stack[stack.length - 1] ?? globalScope;

  const setUser = (user: CompatUser | null): void => {
    const client = deps.getClient();
    if (!client) return;
    // Only the opaque id is kept: e-mail, name and IP address are personal data Argus does not take.
    if (user && user.id !== undefined && user.id !== null && String(user.id) !== '') client.identify(String(user.id));
    else client.reset();
  };

  const scopeFor = (state: ScopeState): CompatScope => {
    const scope: CompatScope = {
      setTag: (k, v) => ((state.tags[k] = v), scope),
      setTags: (t) => (Object.assign(state.tags, t), scope),
      setExtra: (k, v) => ((state.extra[k] = v), scope),
      setExtras: (e) => (Object.assign(state.extra, e), scope),
      setContext: (n, c) => (c ? (state.contexts[n] = c) : delete state.contexts[n], scope),
      setLevel: (l) => ((state.level = l), scope),
      setFingerprint: (f) => ((state.fingerprint = [...f]), scope),
      setUser: (u) => (setUser(u), scope),
      clear: () => {
        const fresh = emptyState();
        state.tags = fresh.tags;
        state.extra = fresh.extra;
        state.contexts = fresh.contexts;
        delete state.level;
        delete state.fingerprint;
        return scope;
      },
    };
    return scope;
  };

  const resolve = (context: CompatContext | CompatLevel | ((scope: CompatScope) => unknown) | undefined): ScopeState => {
    const state = cloneState(current());
    if (typeof context === 'string') state.level = context;
    else if (typeof context === 'function') {
      try {
        context(scopeFor(state));
      } catch {
        /* a throwing scope callback must not lose the capture */
      }
    } else if (context) {
      applyContext(state, context);
      if (context.user !== undefined) setUser(context.user);
    }
    return state;
  };

  return {
    init(options) {
      // `debug` is Argus's own option too (delivery failures as one log line each): passed on.
      const { sendDefaultPii: _pii, tracesSampleRate: _rate, integrations: _integrations, ...rest } = options;
      void _pii, void _rate, void _integrations;
      return deps.init(rest as unknown as O);
    },
    captureException: (error, context) => deps.getClient()?.captureException(error, captureOptions(resolve(context))) ?? '',
    // A message without a level is `info`, as call sites migrated from Sentry expect.
    captureMessage: (message, context) => deps.getClient()?.captureMessage(String(message), captureOptions(resolve(context), 'info')) ?? '',
    addBreadcrumb(breadcrumb) {
      const client = deps.getClient();
      if (!client || !breadcrumb) return;
      const attrs: Record<string, unknown> = { ...breadcrumb.data };
      if (typeof breadcrumb.message === 'string') attrs.message = breadcrumb.message;
      if (breadcrumb.type && breadcrumb.category) attrs.type = breadcrumb.type;
      const level = levelOf(breadcrumb.level);
      client.breadcrumb((breadcrumb.category ?? breadcrumb.type ?? 'breadcrumb').slice(0, 200), attrs, level ? { level } : {});
    },
    setUser,
    setTag: (k, v) => void (current().tags[k] = v),
    setTags: (t) => void Object.assign(current().tags, t),
    setExtra: (k, v) => void (current().extra[k] = v),
    setExtras: (e) => void Object.assign(current().extra, e),
    setContext: (n, c) => void (c ? (current().contexts[n] = c) : delete current().contexts[n]),
    withScope(callback) {
      const state = cloneState(current());
      stack.push(state);
      try {
        return callback(scopeFor(state));
      } finally {
        stack.splice(stack.lastIndexOf(state), 1);
      }
    },
    flush: (timeoutMs) => deps.getClient()?.flush(timeoutMs ?? 2000) ?? Promise.resolve(true),
    async close(timeoutMs) {
      const client = deps.getClient();
      if (!client) return true;
      const ok = await client.flush(timeoutMs ?? 2000);
      client.close();
      return ok;
    },
    getClient: deps.getClient,
  };
}
