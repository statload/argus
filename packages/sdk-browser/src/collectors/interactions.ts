import { normalizePath, type ArgusClient, type Unsubscribe } from '@getargus/core';

// User interactions, value-free (wire-v1 §9.1 `interaction`, ADR 0040 says what is kept and why).

const INTERACTIVE = 'button,a,input,select,textarea,summary,label,[role],[data-argus-name],';
const NAMED_BY_TEXT = /^(button|tab|menuitem|checkbox|radio|switch)$/;
const STABLE = /^[A-Za-z][\w-]{0,63}$/;
// Ids, names and texts with a run of three digits carry data, not the app's wording.
const ok = (s: string | null | undefined, max = 64): s is string => !!s && s.length <= max && !/\d{3}|["\\]/.test(s);

function short(s: string | null | undefined): string | undefined {
  const t = s?.replace(/\s+/g, ' ').trim();
  return ok(t, 48) ? t : undefined;
}

function testIdOf(el: Element, attr = 'data-testid'): string | undefined {
  const v = el.getAttribute(attr);
  return ok(v) ? v : undefined;
}

function roleOf(el: Element, tag: string, type: string): string {
  const r = el.getAttribute('role');
  if (r) return r.split(' ')[0]!;
  if (tag === 'button' || /^(submit|reset|image|button)$/.test(type)) return 'button';
  if (tag === 'input') return /^(checkbox|radio)$/.test(type) ? type : 'textbox';
  return ({ a: 'link', select: 'combobox', textarea: 'textbox' } as Record<string, string>)[tag] ?? '';
}

export function describeTarget(el: Element, attr?: string): Record<string, unknown> {
  const tag = el.tagName.toLowerCase();
  const type = (el.getAttribute('type') ?? '').toLowerCase();
  const role = roleOf(el, tag, type);
  const parts: string[] = [];
  for (let e: Element | null = el; e && e.tagName !== 'BODY' && parts.length < 3; e = e.parentElement) {
    const t = testIdOf(e, attr);
    if (t || (ok(e.id) && STABLE.test(e.id))) {
      parts.unshift(t ? `[${attr ?? 'data-testid'}="${t}"]` : `#${e.id}`);
      break;
    }
    const n = e.getAttribute('name');
    const ty = e.getAttribute('type');
    let p = e.tagName.toLowerCase();
    if (ok(n) && STABLE.test(n)) p += `[name="${n}"]`;
    else {
      if (ty && STABLE.test(ty)) p += `[type="${ty}"]`;
      // Its place among siblings of the same tag: structure, not content, when nothing else tells them apart.
      let i = 0;
      let same = 0;
      for (const c of Array.from(e.parentElement?.children ?? [])) if (c.tagName === e.tagName && ++same && c === e) i = same;
      if (same > 1 && i < 100) p += `:nth-of-type(${i})`;
    }
    parts.unshift(p);
  }
  const out: Record<string, unknown> = { tag, selector: parts.join(' > ') };
  if (role) out.role = role;
  const f = el as HTMLInputElement;
  const name =
    short(el.getAttribute('data-argus-name')) ??
    short(el.getAttribute('aria-label')) ??
    short(f.labels?.[0]?.textContent) ??
    (tag === 'input' ? (role === 'button' ? short(f.value) : undefined) : NAMED_BY_TEXT.test(role) ? short(el.textContent) : undefined);
  if (name) out.name = name;
  const tid = testIdOf(el, attr);
  if (tid) out.test_id = tid;
  const a = el as HTMLAnchorElement;
  if (tag === 'a' && a.origin === el.ownerDocument.location.origin) out.href = normalizePath(a.pathname);
  return out;
}

/** The size of a committed value, never its content. */
export const lengthClass = (n: number): string => (n === 0 ? 'empty' : n <= 8 ? '1-8' : n <= 32 ? '9-32' : n <= 256 ? '33-256' : '257+');

export function installInteractionCollector(client: ArgusClient, win: Window = window, attr?: string): Unsubscribe {
  const doc = win.document;
  const typing = (el: Element): boolean => /^(TEXTAREA|SELECT)$/.test(el.tagName) || (el.tagName === 'INPUT' && !/^(button|submit|reset|image|checkbox|radio|file|range|color)$/.test((el as HTMLInputElement).type));
  const on = (type: string, name: string, extra: (el: Element, e: Event) => Record<string, unknown> | undefined): (() => void) => {
    const fn = (e: Event): void => {
      try {
        let el = e.target as Element | null;
        if (!e.isTrusted || !el?.closest || el.closest('[data-argus-ignore]')) return;
        if (type === 'click') el = el.closest(`${INTERACTIVE}[${attr ?? 'data-testid'}]`) ?? el;
        const more = extra(el, e);
        if (more) client.interaction(name, { target: describeTarget(el, attr), ...more });
      } catch {
        client.health.sdkError();
      }
    };
    doc.addEventListener(type, fn, { capture: true, passive: true });
    return () => doc.removeEventListener(type, fn, { capture: true });
  };
  const off = [
    // A click into a text field is focus: its committed value is the `ui.input`.
    on('click', 'ui.click', (el) => (typing(el) ? undefined : {})),
    on('submit', 'ui.submit', () => ({})),
    on('change', 'ui.input', (el) => {
      const kind = el.tagName === 'INPUT' ? (el as HTMLInputElement).type : el.tagName.toLowerCase();
      // Checkbox / radio: the click is the step. Passwords and files: the kind only.
      if (!typing(el) && kind !== 'file') return undefined;
      return { input: /^(password|file)$/.test(kind) ? { kind } : { kind, length: lengthClass(((el as HTMLInputElement).value ?? '').length) } };
    }),
    on('keydown', 'ui.key', (el, e) => {
      const k = e as KeyboardEvent;
      if (k.repeat || k.ctrlKey || k.metaKey || k.altKey || !/^(Enter|Escape|Tab|Arrow(Up|Down|Left|Right))$/.test(k.key) || (typing(el) && k.key[0] === 'A')) return undefined;
      return { key: k.key };
    }),
  ];
  return () => off.forEach((u) => u());
}
