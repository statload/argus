import { afterEach, describe, expect, it, vi } from 'vitest';
import { createElement } from 'react';
import type { Unsubscribe } from '@argus-sdk/core';
import { installErrorCollectors, installNavigationCollector } from '../src/index';
import { captureNextError, onRouterTransitionStart } from '../src/next';
import { ArgusErrorBoundary } from '../src/react';
import { makeClient } from './util';

let uninstall: Unsubscribe | undefined;
afterEach(() => {
  uninstall?.();
  uninstall = undefined;
});

function errorEvent(init: Record<string, unknown>): Event {
  const ev = new Event('error', { cancelable: true });
  Object.assign(ev, init);
  return ev;
}
function rejectionEvent(type: string, promise: Promise<unknown>, reason: unknown): Event {
  const ev = new Event(type, { cancelable: true });
  Object.assign(ev, { promise, reason });
  return ev;
}

describe('error collectors', () => {
  it('script exception → one unhandled error event; default behaviour not prevented', async () => {
    const { client, events } = makeClient();
    uninstall = installErrorCollectors(client);
    const err = new TypeError('x is not a function');
    const ev = errorEvent({ error: err, message: 'Uncaught TypeError', filename: 'https://app.example.com/a.js', lineno: 1, colno: 2 });
    window.dispatchEvent(ev);
    expect(ev.defaultPrevented).toBe(false);
    const errors = (await events()).filter((e) => e.kind === 'error');
    expect(errors).toHaveLength(1);
    expect(errors[0]!.exception).toMatchObject({ mechanism: 'onerror', handled: false, values: [{ type: 'TypeError', message: 'x is not a function' }] });
  });

  it('resource error is distinguished from a script exception', async () => {
    const { client, events } = makeClient();
    uninstall = installErrorCollectors(client);
    const img = document.createElement('img');
    document.body.appendChild(img);
    Object.defineProperty(img, 'src', { value: 'https://cdn.other.io/users/42/avatar.png?sig=abc' });
    img.dispatchEvent(new Event('error')); // does not bubble; seen via capture phase
    const script = document.createElement('script');
    document.body.appendChild(script);
    Object.defineProperty(script, 'src', { value: `${window.location.origin}/static/1234/app.js?v=2` });
    script.dispatchEvent(new Event('error'));
    const all = await events();
    expect(all.filter((e) => e.kind === 'error')).toHaveLength(0);
    const res = all.filter((e) => e.name === 'resource.error');
    expect(res).toHaveLength(2);
    expect(res[0]).toMatchObject({ kind: 'network', outcome: 'error', attributes: { tag: 'img', host: '[external]' } });
    expect(res[1]!.attributes).toMatchObject({ tag: 'script', host: window.location.host, route: '/static/:id/app.js' });
    expect(JSON.stringify(res)).not.toContain('sig=abc');
  });

  it('cross-origin "Script error." without an error object is still recorded', async () => {
    const { client, events } = makeClient();
    uninstall = installErrorCollectors(client);
    window.dispatchEvent(errorEvent({ error: null, message: 'Script error.', filename: '', lineno: 0, colno: 0 }));
    window.dispatchEvent(errorEvent({ error: undefined, message: 'ResizeObserver loop limit exceeded', filename: 'https://app.example.com/b.js', lineno: 10, colno: 5 }));
    const errors = (await events()).filter((e) => e.kind === 'error');
    expect(errors.map((e) => e.exception!.values[0]!.message)).toEqual(['Script error.', 'ResizeObserver loop limit exceeded']);
    expect(errors[1]!.exception!.values[0]!.stack!.frames[0]).toMatchObject({ file: 'https://app.example.com/b.js', line: 10, column: 5 });
  });

  it('unhandledrejection (Error and non-Error) + late rejectionhandled; never preventDefault', async () => {
    const { client, events } = makeClient();
    uninstall = installErrorCollectors(client);
    const p1 = Promise.reject(new Error('async boom'));
    p1.catch(() => {});
    const e1 = rejectionEvent('unhandledrejection', p1, new Error('async boom'));
    window.dispatchEvent(e1);
    const p2 = Promise.reject('string reason');
    p2.catch(() => {});
    window.dispatchEvent(rejectionEvent('unhandledrejection', p2, 'string reason'));
    window.dispatchEvent(rejectionEvent('unhandledrejection', Promise.resolve(), undefined));
    expect(e1.defaultPrevented).toBe(false);
    window.dispatchEvent(rejectionEvent('rejectionhandled', p1, undefined));
    const all = await events();
    const errors = all.filter((e) => e.kind === 'error');
    expect(errors).toHaveLength(3);
    expect(errors[0]!.exception).toMatchObject({ mechanism: 'unhandledrejection', handled: false, values: [{ type: 'Error', message: 'async boom' }] });
    expect(errors[1]!.exception!.values[0]).toEqual({ type: 'NonError', message: 'string reason' });
    expect(errors[2]!.exception!.values[0]!.message).toBe('undefined');
    const late = all.filter((e) => e.name === 'argus.rejection_handled');
    expect(late).toHaveLength(1);
    expect(late[0]!.attributes).toEqual({ capture_id: errors[0]!.exception!.capture_id });
  });

  it('same Error via explicit capture + window error + rejection + React boundary → ONE event', async () => {
    const { client, events } = makeClient();
    uninstall = installErrorCollectors(client);
    const err = new Error('render failed');
    const explicit = client.captureException(err);
    window.dispatchEvent(errorEvent({ error: err }));
    window.dispatchEvent(rejectionEvent('unhandledrejection', Promise.resolve(), err));
    const boundary = new ArgusErrorBoundary({});
    boundary.setState = () => {};
    boundary.componentDidCatch(err, { componentStack: '\n    at Broken\n    at App' });
    const errors = (await events()).filter((e) => e.kind === 'error');
    expect(errors).toHaveLength(1);
    expect(errors[0]!.exception!.capture_id).toBe(explicit);
  });
});

describe('ArgusErrorBoundary', () => {
  it('reports with a scrubbed component stack and renders the fallback', async () => {
    const { events } = makeClient();
    const onError = vi.fn();
    const fallback = vi.fn(({ captureId }: { captureId: string | undefined }) => createElement('p', null, captureId));
    const boundary = new ArgusErrorBoundary({ onError, fallback, attributes: { screen: 'offer', email: 'a@b.co' }, children: 'child' });
    const states: object[] = [];
    boundary.setState = (s: unknown) => {
      states.push(s as object);
      Object.assign(boundary.state, s);
    };
    expect(boundary.render()).toBe('child');
    const err = new Error('boom in render');
    Object.assign(boundary.state, ArgusErrorBoundary.getDerivedStateFromError(err));
    boundary.componentDidCatch(err, { componentStack: '\n    at Profile (https://app.example.com/c.js:1:1)\n    at Layout user=veli@example.com' });
    const errors = (await events()).filter((e) => e.kind === 'error');
    expect(errors).toHaveLength(1);
    const ex = errors[0]!.exception!;
    expect(ex).toMatchObject({ mechanism: 'error_boundary', handled: true });
    expect(ex.component_stack).toContain('at Profile (https://app.example.com/c.js:1:1)');
    expect(ex.component_stack).toContain('user=[email]');
    expect(errors[0]!.attributes).toEqual({ screen: 'offer', email: '[email]' });
    expect(onError).toHaveBeenCalledWith(err, expect.anything(), ex.capture_id);
    boundary.render();
    expect(fallback).toHaveBeenCalledWith(expect.objectContaining({ error: err, captureId: ex.capture_id }));
    boundary.reset();
    expect(boundary.render()).toBe('child');
  });

  it('works (as a no-op reporter) before init', () => {
    const boundary = new ArgusErrorBoundary({ fallback: 'oops' });
    boundary.setState = (s: unknown) => void Object.assign(boundary.state, s);
    Object.assign(boundary.state, ArgusErrorBoundary.getDerivedStateFromError(new Error('x')));
    expect(() => boundary.componentDidCatch(new Error('x'), { componentStack: '' })).not.toThrow();
    expect(boundary.render()).toBe('oops');
  });
});

describe('Next.js client helpers', () => {
  it('error with a server digest is correlated, not counted as a new occurrence', async () => {
    const { events } = makeClient();
    const reflected = Object.assign(new Error('An error occurred in the Server Components render.'), { digest: '2877094732' });
    const r1 = captureNextError(reflected, 'error');
    const r2 = captureNextError(reflected, 'global-error');
    expect(r1).toEqual({ captureId: undefined, digest: '2877094732', correlated: true });
    expect(r2.correlated).toBe(true);
    const all = await events();
    expect(all.filter((e) => e.kind === 'error')).toHaveLength(0);
    const seen = all.filter((e) => e.name === 'next.server_error.observed');
    expect(seen[0]).toMatchObject({ kind: 'domain', outcome: 'error', attributes: { digest: '2877094732', boundary: 'error' } });
    expect(seen[1]!.attributes).toMatchObject({ boundary: 'global-error' });
  });

  it('client render error (no digest) is captured once across error.tsx and global listeners', async () => {
    const { client, events } = makeClient();
    uninstall = installErrorCollectors(client);
    const err = new Error('client render');
    window.dispatchEvent(errorEvent({ error: err }));
    const r = captureNextError(err);
    expect(r.correlated).toBe(false);
    const errors = (await events()).filter((e) => e.kind === 'error');
    expect(errors).toHaveLength(1);
    expect(r.captureId).toBe(errors[0]!.exception!.capture_id);
  });

  it('onRouterTransitionStart records a normalised target', async () => {
    const { events } = makeClient();
    onRouterTransitionStart('https://app.example.com/listings/42/edit?draft=1', 'push');
    onRouterTransitionStart('/offers/0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f');
    const nav = (await events()).filter((e) => e.kind === 'navigation');
    expect(nav.map((e) => e.attributes!.to)).toEqual(['/listings/:id/edit', '/offers/:id']);
    expect(nav[0]!.attributes!.navigation_type).toBe('push');
  });
});

describe('navigation collector', () => {
  it('History API + popstate with normalised routes, params off', async () => {
    window.happyDOM?.setURL?.('https://app.example.com/home');
    const { client, events } = makeClient();
    const originalPush = history.pushState;
    uninstall = installNavigationCollector(client);
    history.pushState({}, '', '/listings/42?tab=photos');
    history.pushState({}, '', '/listings/42?tab=price'); // same route → no event
    history.replaceState({}, '', '/users/a@b.co/profile');
    window.happyDOM?.setURL?.('https://app.example.com/home');
    window.dispatchEvent(new Event('popstate'));
    const nav = (await events()).filter((e) => e.kind === 'navigation');
    expect(nav.map((e) => e.attributes)).toEqual([
      { to: '/home', initial: true },
      { from: '/home', to: '/listings/:id' },
      { from: '/listings/:id', to: '/users/:id/profile' },
      { from: '/users/:id/profile', to: '/home' },
    ]);
    expect(nav[1]!.duration_ms).toBeTypeOf('number');
    uninstall();
    uninstall = undefined;
    expect(history.pushState).toBe(originalPush);
  });
});
