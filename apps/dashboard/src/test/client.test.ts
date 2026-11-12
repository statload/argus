import { describe, expect, it, vi } from 'vitest';
import { api } from '../api';
import { ApiError, buildUrl, envelope, onUnauthorized, request, setCsrfToken, setTransport } from '../api/client';
import { MOCK_USER } from '../mock/fixtures';
import { resetMock } from '../mock/handler';

const jsonResponse = (status: number, body: unknown, headers: Record<string, string> = {}) =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json', ...headers } });

describe('buildUrl', () => {
  it('prefixes the API root and drops empty parameters', () => {
    expect(buildUrl('/projects/a/issues', { state: 'new', q: '', cursor: undefined, limit: 25, errors: null })).toBe('/api/v1/projects/a/issues?state=new&limit=25');
    expect(buildUrl('/auth/me')).toBe('/api/v1/auth/me');
  });
  it('encodes values', () => {
    expect(buildUrl('/x', { release: 'app@1.2.0+34' })).toBe('/api/v1/x?release=app%401.2.0%2B34');
  });
});

describe('envelope handling', () => {
  it('returns a normalised envelope', async () => {
    setTransport(async () => jsonResponse(200, { schema_version: 1, data: [1, 2], evidence_refs: ['issue:1'], coverage: { a: 1 }, truncated: true, next_cursor: 'c~1', warnings: ['w'] }));
    const env = await envelope<number[]>('GET', '/x');
    expect(env).toEqual({ schema_version: 1, data: [1, 2], evidence_refs: ['issue:1'], coverage: { a: 1 }, truncated: true, next_cursor: 'c~1', warnings: ['w'] });
  });

  it('fills in missing envelope fields with safe defaults', async () => {
    setTransport(async () => jsonResponse(200, { schema_version: 1, data: { ok: true }, next_cursor: '' }));
    const env = await envelope<{ ok: boolean }>('GET', '/x');
    expect(env.warnings).toEqual([]);
    expect(env.evidence_refs).toEqual([]);
    expect(env.coverage).toEqual({});
    expect(env.truncated).toBe(false);
    expect(env.next_cursor).toBeNull();
  });

  it('warns when the server speaks a newer schema version', async () => {
    setTransport(async () => jsonResponse(200, { schema_version: 2, data: null, warnings: ['server warning'] }));
    const env = await envelope('GET', '/x');
    expect(env.warnings[0]).toMatch(/schema v2/);
    expect(env.warnings).toContain('server warning');
  });

  it('rejects a 200 that is not an envelope', async () => {
    setTransport(async () => jsonResponse(200, { hello: 'world' }));
    await expect(envelope('GET', '/x')).rejects.toMatchObject({ code: 'invalid_response' });
  });

  it('rejects a body that is not JSON', async () => {
    setTransport(async () => new Response('<html>proxy error</html>', { status: 200 }));
    await expect(request('GET', '/x')).rejects.toMatchObject({ code: 'invalid_response', status: 200 });
  });
});

describe('error handling', () => {
  it('maps the server error body to ApiError', async () => {
    setTransport(async () => jsonResponse(400, { error: { code: 'invalid_cursor', message: 'cursor is not valid; restart pagination', detail: { hint: 1 } } }));
    const err = await envelope('GET', '/x').catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect(err).toMatchObject({ status: 400, code: 'invalid_cursor', message: 'cursor is not valid; restart pagination', detail: { hint: 1 } });
  });

  it('keeps Retry-After for throttling', async () => {
    setTransport(async () => jsonResponse(429, { error: { code: 'throttled', message: 'rate limit exceeded' } }, { 'Retry-After': '30' }));
    await expect(request('GET', '/x')).rejects.toMatchObject({ status: 429, retryAfter: 30 });
  });

  it('survives an error response without a JSON body', async () => {
    setTransport(async () => new Response('Bad Gateway', { status: 502 }));
    await expect(request('GET', '/x')).rejects.toMatchObject({ status: 502, code: 'http_error' });
  });

  it('reports a network failure as status 0', async () => {
    setTransport(async () => { throw new TypeError('Failed to fetch'); });
    await expect(request('GET', '/x')).rejects.toMatchObject({ status: 0, code: 'network_error' });
  });

  it('calls the unauthorized handler on 401, except where 401 is an answer', async () => {
    const handler = vi.fn();
    onUnauthorized(handler);
    setTransport(async () => jsonResponse(401, { error: { code: 'unauthorized', message: 'missing or invalid credential' } }));
    await expect(envelope('GET', '/projects/a/issues')).rejects.toMatchObject({ status: 401, unauthorized: true });
    expect(handler).toHaveBeenCalledTimes(1);
    await expect(request('POST', '/auth/login', { body: {}, quiet401: true })).rejects.toMatchObject({ status: 401 });
    expect(handler).toHaveBeenCalledTimes(1);
  });
});

describe('request shape', () => {
  it('sends same-origin credentials and the CSRF header on mutations only', async () => {
    const calls: Array<{ url: string; init: RequestInit }> = [];
    setTransport(async (url, init) => { calls.push({ url, init: init ?? {} }); return jsonResponse(200, { schema_version: 1, data: null }); });
    setCsrfToken('tok123');
    await envelope('GET', '/projects/a/issues');
    await envelope('PATCH', '/projects/a/issues/1', { body: { state: 'resolved' } });
    const [get, patch] = calls;
    expect(get!.init.credentials).toBe('same-origin');
    expect((get!.init.headers as Record<string, string>)['X-Argus-CSRF']).toBeUndefined();
    expect(get!.init.body).toBeUndefined();
    expect((patch!.init.headers as Record<string, string>)['X-Argus-CSRF']).toBe('tok123');
    expect((patch!.init.headers as Record<string, string>)['Content-Type']).toBe('application/json');
    expect(patch!.init.body).toBe('{"state":"resolved"}');
  });
});

describe('against the mock server', () => {
  it('me() stores the CSRF token so a later PATCH is accepted', async () => {
    await expect(api.patchIssue('atlas', '412', { state: 'acknowledged' })).rejects.toMatchObject({ status: 403, code: 'forbidden' });
    const me = await api.me();
    expect(me).toMatchObject({ kind: 'user', email: MOCK_USER.email });
    const res = await api.patchIssue('atlas', '412', { state: 'acknowledged' });
    expect(res.data).toMatchObject({ state: 'acknowledged', previous_state: 'new' });
    expect((await api.getIssue('atlas', '412')).data.state).toBe('acknowledged');
  });

  it('login rejects a wrong password without triggering the session-lost handler', async () => {
    resetMock({ loggedIn: false });
    const handler = vi.fn();
    onUnauthorized(handler);
    await expect(api.login('a@b.example', 'wrong')).rejects.toMatchObject({ status: 401, code: 'invalid_credentials' });
    expect(handler).not.toHaveBeenCalled();
    await expect(api.listIssues('atlas')).rejects.toMatchObject({ status: 401 });
    expect(handler).toHaveBeenCalledTimes(1);
  });

  it('paginates issue occurrences with cursors and reports truncation', async () => {
    const first = await api.issueEvents('atlas', '412', { limit: 25 });
    expect(first.data).toHaveLength(25);
    expect(first.truncated).toBe(true);
    expect(first.next_cursor).toBeTruthy();
    const second = await api.issueEvents('atlas', '412', { limit: 25, cursor: first.next_cursor! });
    expect(second.data).toHaveLength(25);
    expect(new Set([...first.data, ...second.data].map((o) => o.event_id)).size).toBe(50);
    await expect(api.issueEvents('atlas', '412', { cursor: 'garbage' })).rejects.toMatchObject({ code: 'invalid_cursor' });
  });

  it('answers 404 for unknown ids', async () => {
    await expect(api.getEvent('atlas', 'not-a-uuid')).rejects.toMatchObject({ status: 404, notFound: true });
    await expect(api.getTrace('atlas', 'XYZ')).rejects.toMatchObject({ status: 404 });
    await expect(api.listIssues('nope')).rejects.toMatchObject({ status: 404 });
  });
});
