import type { ApiErrorBody, Envelope, Json } from './types';

/** A failed API call. `status` 0 means the request never produced an HTTP response. */
export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly detail?: Json;
  readonly retryAfter?: number;

  constructor(status: number, code: string, message: string, detail?: Json, retryAfter?: number) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.code = code;
    this.detail = detail;
    this.retryAfter = retryAfter;
  }

  get unauthorized(): boolean {
    return this.status === 401;
  }
  get notFound(): boolean {
    return this.status === 404;
  }
}

export type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;
export type Query = Record<string, string | number | boolean | null | undefined>;

interface ClientState {
  fetch: FetchLike;
  csrf: string | null;
  onUnauthorized: (() => void) | null;
}

const state: ClientState = {
  fetch: (input, init) => globalThis.fetch(input, init),
  csrf: null,
  onUnauthorized: null,
};

/** Replace the transport (mock mode, tests). */
export function setTransport(fetchImpl: FetchLike): void {
  state.fetch = fetchImpl;
}
export function setCsrfToken(token: string | null): void {
  state.csrf = token;
}
export function getCsrfToken(): string | null {
  return state.csrf;
}
/** Called once for every 401 so the app can fall back to the login screen. */
export function onUnauthorized(handler: (() => void) | null): void {
  state.onUnauthorized = handler;
}

export function buildUrl(path: string, query?: Query): string {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query ?? {})) {
    if (value === undefined || value === null || value === '') continue;
    params.set(key, String(value));
  }
  const qs = params.toString();
  return `/api/v1${path}${qs ? `?${qs}` : ''}`;
}

export const seg = (value: string | number): string => encodeURIComponent(String(value));

interface RequestOptions {
  query?: Query;
  body?: unknown;
  signal?: AbortSignal;
  /** A read the server gates like a change (admin-only reads): sends the CSRF token too. */
  csrf?: boolean;
  /** Login is the one call where a 401 is an answer, not a lost session. */
  quiet401?: boolean;
}

const MUTATING = new Set(['POST', 'PATCH', 'PUT', 'DELETE']);

function isErrorBody(value: unknown): value is ApiErrorBody {
  if (typeof value !== 'object' || value === null) return false;
  const error = (value as { error?: unknown }).error;
  return typeof error === 'object' && error !== null && typeof (error as { code?: unknown }).code === 'string';
}

/** Low level call: returns the parsed JSON body or throws `ApiError`. */
export async function request<T>(method: string, path: string, options: RequestOptions = {}): Promise<T> {
  const headers: Record<string, string> = { Accept: 'application/json' };
  if (options.body !== undefined) headers['Content-Type'] = 'application/json';
  if ((MUTATING.has(method) || options.csrf) && state.csrf) headers['X-Argus-CSRF'] = state.csrf;

  let response: Response;
  try {
    response = await state.fetch(buildUrl(path, options.query), {
      method,
      headers,
      credentials: 'same-origin',
      body: options.body === undefined ? undefined : JSON.stringify(options.body),
      signal: options.signal,
    });
  } catch (cause) {
    if (cause instanceof DOMException && cause.name === 'AbortError') throw cause;
    throw new ApiError(0, 'network_error', 'The server could not be reached. Check that it is running and retry.');
  }

  let parsed: unknown;
  let parseFailed = false;
  try {
    const text = await response.text();
    parsed = text === '' ? null : JSON.parse(text);
  } catch {
    parseFailed = true;
  }

  if (!response.ok) {
    const retryHeader = Number(response.headers.get('Retry-After'));
    const retryAfter = Number.isFinite(retryHeader) && retryHeader > 0 ? retryHeader : undefined;
    const error = isErrorBody(parsed)
      ? new ApiError(response.status, parsed.error.code, String(parsed.error.message ?? ''), parsed.error.detail, retryAfter)
      : new ApiError(response.status, 'http_error', `The server answered with HTTP ${response.status}.`, undefined, retryAfter);
    if (response.status === 401 && !options.quiet401) state.onUnauthorized?.();
    throw error;
  }
  if (parseFailed) {
    throw new ApiError(response.status, 'invalid_response', 'The server sent a response that is not JSON.');
  }
  return parsed as T;
}

export const SUPPORTED_SCHEMA_VERSION = 1;

function isEnvelope(value: unknown): value is Envelope<unknown> {
  return typeof value === 'object' && value !== null && 'data' in value && 'schema_version' in value;
}

/**
 * Query API call. Normalises the envelope so pages can rely on every field being present, and
 * surfaces a newer `schema_version` as a warning instead of guessing at changed shapes silently.
 */
export async function envelope<T, C = Record<string, Json>>(method: string, path: string, options: RequestOptions = {}): Promise<Envelope<T, C>> {
  const body = await request<unknown>(method, path, options);
  if (!isEnvelope(body)) {
    throw new ApiError(200, 'invalid_response', 'The server response is missing the query envelope.');
  }
  const raw = body as Partial<Envelope<T, C>> & { data: T };
  const warnings = Array.isArray(raw.warnings) ? raw.warnings.filter((w): w is string => typeof w === 'string') : [];
  const version = typeof raw.schema_version === 'number' ? raw.schema_version : 0;
  if (version > SUPPORTED_SCHEMA_VERSION) {
    warnings.unshift(`The server uses query schema v${version}; this dashboard understands v${SUPPORTED_SCHEMA_VERSION}. Some fields may be shown incorrectly until the dashboard is updated.`);
  }
  return {
    schema_version: version,
    data: raw.data,
    evidence_refs: Array.isArray(raw.evidence_refs) ? raw.evidence_refs : [],
    coverage: (raw.coverage ?? {}) as C,
    truncated: raw.truncated === true,
    next_cursor: typeof raw.next_cursor === 'string' && raw.next_cursor !== '' ? raw.next_cursor : null,
    warnings,
  };
}
