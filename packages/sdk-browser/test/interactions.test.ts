import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { FakeTransport } from '../../sdk-core/test/helpers';
import { captureException, close, flush, init, installInteractionCollector, setConsent } from '../src/index';
import { lengthClass } from '../src/collectors/interactions';
import { makeClient } from './util';

/** A user's event: the collector ignores scripted (untrusted) ones. */
function user<E extends Event>(target: EventTarget, ev: E): E {
  Object.defineProperty(ev, 'isTrusted', { value: true });
  target.dispatchEvent(ev);
  return ev;
}
const click = (el: Element) => user(el, new MouseEvent('click', { bubbles: true, cancelable: true }));
const change = (el: HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement, value: string) => {
  el.value = value;
  return user(el, new Event('change', { bubbles: true }));
};
const key = (el: Element, k: string, extra: KeyboardEventInit = {}) => user(el, new KeyboardEvent('keydown', { key: k, bubbles: true, ...extra }));

function page(html: string): void {
  document.body.innerHTML = html;
}

async function flushed(client: ReturnType<typeof makeClient>['client'], events: () => Promise<any[]>) {
  client.captureException(new TypeError("Cannot read properties of undefined (reading 'amount')"));
  return (await events()).filter((e) => e.attributes?.argus_recorder === 'interaction');
}

let uninstall: (() => void) | undefined;
afterEach(() => {
  uninstall?.();
  uninstall = undefined;
  document.body.innerHTML = '';
  close();
});

describe('interaction collector', () => {
  it('records what was pressed, by role, the name the app gave it, test id and a short selector', async () => {
    const { client, events } = makeClient();
    uninstall = installInteractionCollector(client, window);
    page(`<form id="offer" data-testid="offer-form">
            <label for="amount">Offer amount</label><input id="amount" name="amount" type="number">
            <input name="email" type="email" aria-label="E-mail">
            <input name="password" type="password">
            <button type="submit"><span>Send offer</span></button>
          </form>
          <a href="/listings/8841?ref=mail" id="l1">Ali Yılmaz's flat at Bağdat Cd. 12</a>
          <div role="row"><span data-testid="cell">0532 111 22 33</span></div>`);
    change(document.querySelector('#amount') as HTMLInputElement, '950000');
    change(document.querySelector('[name=email]') as HTMLInputElement, 'ali@example.com');
    change(document.querySelector('[name=password]') as HTMLInputElement, 'hunter2hunter2');
    click(document.querySelector('button span')!);
    user(document.querySelector('form')!, new Event('submit', { bubbles: true, cancelable: true }));
    click(document.querySelector('a')!);
    click(document.querySelector('[data-testid=cell]')!);
    const got = await flushed(client, events);
    expect(got.map((e) => [e.kind, e.name])).toEqual([
      ['domain', 'ui.input'],
      ['domain', 'ui.input'],
      ['domain', 'ui.input'],
      ['domain', 'ui.click'],
      ['domain', 'ui.submit'],
      ['domain', 'ui.click'],
      ['domain', 'ui.click'],
    ]);
    expect(got[0]!.attributes).toMatchObject({ target: { tag: 'input', role: 'textbox', name: 'Offer amount', selector: '#amount' }, input: { kind: 'number', length: '1-8' } });
    expect(got[1]!.attributes).toMatchObject({ target: { name: 'E-mail', selector: '[data-testid="offer-form"] > input[name="email"]' }, input: { kind: 'email', length: '9-32' } });
    // A password: its kind only.
    expect(got[2]!.attributes.input).toEqual({ kind: 'password' });
    // The click inside the button is the button's: its text is the app's wording.
    expect(got[3]!.attributes.target).toEqual({ tag: 'button', role: 'button', name: 'Send offer', selector: '[data-testid="offer-form"] > button[type="submit"]' });
    expect(got[4]!.attributes.target).toMatchObject({ tag: 'form', test_id: 'offer-form', selector: '[data-testid="offer-form"]' });
    // A link is its route shape, never its text; a cell's text never.
    expect(got[5]!.attributes.target).toEqual({ tag: 'a', role: 'link', selector: '#l1', href: '/listings/:id' });
    expect(got[6]!.attributes.target).toEqual({ tag: 'span', test_id: 'cell', selector: '[data-testid="cell"]' });
    const sent = JSON.stringify(got);
    for (const leaked of ['950000', 'ali@example.com', 'hunter2', 'Yılmaz', 'Bağdat', '8841', 'ref=mail', '0532', '111 22 33']) expect(sent).not.toContain(leaked);
  });

  it('drops names and ids that carry data, and keeps nothing of an ignored element', async () => {
    const { client, events } = makeClient();
    uninstall = installInteractionCollector(client, window);
    page(`<button id="buy-41237" data-testid="row-88412">Pay ₺950.000 now</button>
          <button aria-label="Delete">x</button>
          <div data-argus-ignore><button id="secret">Reveal card</button></div>
          <button data-argus-ignore id="x">Hidden</button>
          <textarea name="note"></textarea>`);
    click(document.querySelector('#buy-41237')!);
    click(document.querySelector('[aria-label=Delete]')!);
    click(document.querySelector('#secret')!);
    click(document.querySelector('#x')!);
    // Scripted, not a user's: not recorded.
    (document.querySelector('[aria-label=Delete]') as HTMLButtonElement).click();
    // A click into a field is focus; its committed value is recorded once.
    click(document.querySelector('textarea')!);
    change(document.querySelector('textarea')!, 'x'.repeat(300));
    const got = await flushed(client, events);
    expect(got.map((e) => e.attributes.target)).toEqual([
      { tag: 'button', role: 'button', selector: 'button:nth-of-type(1)' },
      { tag: 'button', role: 'button', name: 'Delete', selector: 'button:nth-of-type(2)' },
      { tag: 'textarea', role: 'textbox', selector: 'textarea[name="note"]' },
    ]);
    expect(got[2]!.attributes.input).toEqual({ kind: 'textarea', length: '257+' });
    expect(JSON.stringify(got)).not.toMatch(/41237|88412|950|Reveal|Hidden/);
  });

  it('records named keys only, never a character', async () => {
    const { client, events } = makeClient();
    uninstall = installInteractionCollector(client, window);
    page(`<input name="q" type="search"><div role="listbox" data-testid="results" tabindex="0"></div>`);
    const q = document.querySelector('input')!;
    for (const k of ['a', '1', 'ArrowLeft', 'Enter']) key(q, k);
    key(q, 'Enter', { repeat: true });
    key(q, 'Escape', { ctrlKey: true });
    const list = document.querySelector('[data-testid=results]')!;
    key(list, 'ArrowDown');
    key(list, 'Escape');
    const got = await flushed(client, events);
    expect(got.map((e) => [e.attributes.key, e.attributes.target.selector])).toEqual([
      ['Enter', 'input[name="q"]'],
      ['ArrowDown', '[data-testid="results"]'],
      ['Escape', '[data-testid="results"]'],
    ]);
  });

  it('is bounded: the newest interactions before the failure are kept, the older ones counted', async () => {
    const { client, events } = makeClient();
    uninstall = installInteractionCollector(client, window);
    page(`<button data-testid="more">More</button><button data-testid="pay">Pay</button>`);
    for (let i = 0; i < 100; i++) click(document.querySelector('[data-testid=more]')!);
    click(document.querySelector('[data-testid=pay]')!);
    const t0 = performance.now();
    for (let i = 0; i < 1000; i++) click(document.querySelector('[data-testid=more]')!);
    const perClickUs = ((performance.now() - t0) * 1000) / 1000;
    click(document.querySelector('[data-testid=pay]')!);
    client.captureException(new Error('x'));
    const all: any[] = await events();
    const got = all.filter((e) => e.attributes?.argus_recorder === 'interaction');
    expect(got).toHaveLength(30);
    expect(got.at(-1)!.attributes.target.test_id).toBe('pay');
    const error = all.find((e) => e.kind === 'error')!;
    expect(error.recorder.classes.interaction).toMatchObject({ count: 30, evicted: 1072 });
    // happy-dom is far slower than a browser; this only guards against a pathological walk.
    expect(perClickUs).toBeLessThan(2000);
  });

  it('go along with a request that got no answer or a 5xx, once, and never with a 4xx', async () => {
    const { client, events } = makeClient();
    uninstall = installInteractionCollector(client, window);
    page(`<button data-testid="save">Save</button>`);
    const failed = (status: number, outcome: 'error' | 'timeout' = 'error') =>
      client.emit({ kind: 'network', name: 'http.client', level: 'warning', outcome, attributes: { method: 'POST', host: 'app', route: '/save', status_code: status } });
    const sent = async () => (await events()).filter((e: any) => e.attributes?.argus_recorder === 'interaction').length;
    click(document.querySelector('button')!);
    failed(404);
    expect(await sent()).toBe(0);
    failed(503);
    expect(await sent()).toBe(1);
    // Taken once: the next failure carries only what was pressed since.
    failed(0);
    expect(await sent()).toBe(1);
    click(document.querySelector('button')!);
    failed(0, 'timeout');
    const all: any[] = await events();
    expect(all.filter((e) => e.attributes?.argus_recorder === 'interaction')).toHaveLength(2);
    // The interaction is sent ahead of the request it led to; the request carries no recorder account.
    const i = all.findIndex((e) => e.attributes?.argus_recorder === 'interaction');
    expect(all[i + 1]).toMatchObject({ kind: 'network', attributes: { status_code: 503 } });
    expect(all.every((e) => e.kind !== 'network' || e.recorder === undefined)).toBe(true);
  });

  it('length classes say how long a value was, never what it was', () => {
    expect([0, 1, 8, 9, 32, 33, 256, 257].map(lengthClass)).toEqual(['empty', '1-8', '1-8', '9-32', '9-32', '33-256', '33-256', '257+']);
  });
});

describe('interactions through init', () => {
  it('are on by default, off per app, and nothing is recorded while consent is withheld', async () => {
    page(`<button data-testid="go">Go</button>`);
    let transport = new FakeTransport();
    init({ transport: transport as never, persist: false, healthIntervalMs: 0, release: 'shop@3.1.0' });
    click(document.querySelector('button')!);
    captureException(new TypeError("Cannot read properties of undefined (reading 'amount')"));
    await flush();
    const batches: any[] = transport.batches;
    const events = batches.flatMap((b) => b.events);
    expect(events.filter((e) => e.name === 'ui.click')).toHaveLength(1);
    if (process.env.ARGUS_WRITE_WIRE_FIXTURE === '1') {
      const file = resolve(__dirname, '../../../fixtures/wire-compat/browser-interactions.json');
      mkdirSync(dirname(file), { recursive: true });
      writeFileSync(file, JSON.stringify({ sdk: '@getargus/browser', version: 'main', captured: 'packages/sdk-browser/test/interactions.test.ts (happy-dom)', batches }, null, 2) + '\n');
    }
    close();

    transport = new FakeTransport();
    init({ transport: transport as never, persist: false, healthIntervalMs: 0, collect: { interactions: false } });
    click(document.querySelector('button')!);
    captureException(new Error('x'));
    await flush();
    expect((transport.batches as any[]).flatMap((b) => b.events).filter((e) => e.name === 'ui.click')).toHaveLength(0);
    close();

    transport = new FakeTransport();
    init({ transport: transport as never, persist: false, healthIntervalMs: 0, consent: 'withheld' });
    click(document.querySelector('button')!);
    setConsent('granted');
    captureException(new Error('x'));
    await flush();
    expect((transport.batches as any[]).flatMap((b) => b.events).filter((e) => e.name === 'ui.click')).toHaveLength(0);
  });

  it('a custom test id attribute names the target', async () => {
    page(`<button data-qa="checkout">Checkout</button>`);
    const transport = new FakeTransport();
    init({ transport: transport as never, persist: false, healthIntervalMs: 0, testIdAttribute: 'data-qa' });
    click(document.querySelector('button')!);
    captureException(new Error('x'));
    await flush();
    const ev = (transport.batches as any[]).flatMap((b) => b.events).find((e) => e.name === 'ui.click');
    expect(ev.attributes.target).toMatchObject({ test_id: 'checkout', selector: '[data-qa="checkout"]', name: 'Checkout' });
  });
});
