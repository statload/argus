import { describe, expect, it } from 'vitest';
import {
  isSensitiveKey,
  normalizeUrl,
  REDACTED,
  scrubAttributes,
  scrubCodeText,
  scrubEvent,
  scrubReportPayload,
  scrubText,
  stripQuery,
  type ArgusEvent,
} from '../src/index';

// These fixtures mirror crates/domain/src/scrub.rs tests: SDK and server must agree.
describe('scrubber (wire-v1 §10)', () => {
  it('sensitive keys: substring for long tokens, word segments for short ones', () => {
    for (const k of ['password', 'userPassword', 'auth_token', 'Authorization', 'apiKey', 'API_KEY', 'pin', 'userPin', 'OTPCode', 'otp_code', 'card', 'cardNumber', 'iban', 'session_id', 'set-cookie']) {
      expect(isSensitiveKey(k), k).toBe(true);
    }
    for (const k of ['shipping', 'ping', 'opinion', 'hotpath', 'session_count', 'cardinality', 'pinned', 'duration_ms', 'error_code', 'route']) {
      expect(isSensitiveKey(k), k).toBe(false);
    }
  });

  it('value patterns in order', () => {
    expect(scrubText('mail ali.veli+x@example.com.tr now')).toBe('mail [email] now');
    expect(scrubText('got eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.abcdefghijk')).toBe('got [jwt]');
    expect(scrubText('Authorization: Bearer abcdef123456.xyz')).toBe('Authorization: Bearer [redacted]');
    expect(scrubText('card 4111 1111 1111 1111 declined')).toBe('card [card] declined');
    expect(scrubText('order 4111111111111112 ok')).toBe('order 4111111111111112 ok'); // fails Luhn
    expect(scrubText('ara +90 532 123 45 67')).toBe('ara [phone]');
    expect(scrubText('tel 05321234567.')).toBe('tel [phone].');
    expect(scrubText('kimlik 10000000146')).toBe('kimlik [tckn]');
    expect(scrubText('id 12345678901')).toBe('id 12345678901'); // bad checksum
  });

  it('digit rules never touch UUID-shaped tokens', () => {
    for (const id of ['11111111-2222-3333-4444-555555555555', '40000000-0000-4111-8111-111111111111', '00000000-0000-0000-0000-053212345670']) {
      expect(scrubText(id)).toBe(id);
      expect(scrubCodeText(id)).toBe(id);
      expect(scrubText(`uuid ${id} end`)).toBe(`uuid ${id} end`);
      expect(scrubCodeText(`uuid ${id} end`)).toBe(`uuid ${id} end`);
      expect(scrubReportPayload({ images: [{ uuid: id, note: `uuid ${id} end` }] })).toEqual({ images: [{ uuid: id, note: `uuid ${id} end` }] });
    }
    // A real card next to a UUID is still scrubbed.
    expect(scrubText('11111111-2222-3333-4444-555555555555 card 4111 1111 1111 1111')).toBe('11111111-2222-3333-4444-555555555555 card [card]');
  });

  it('identifiers survive', () => {
    const uuid = '0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f';
    expect(scrubText(uuid)).toBe(uuid);
    const trace = '4bf92f3577b34da6a3ce929d0e0e4736';
    expect(scrubText(trace)).toBe(trace);
  });

  it('URL normalisation', () => {
    expect(
      normalizeUrl('https://user:pw@api.example.com:8443/users/123/offers/0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f?token=abc#x'),
    ).toBe('https://api.example.com:8443/users/:id/offers/:id');
    expect(normalizeUrl('https://x.io/u/a%40b.com/p')).toBe('https://x.io/u/:id/p');
    expect(scrubText('GET https://api.example.com/v1/users/42?email=a@b.co failed')).toBe(
      'GET https://api.example.com/v1/users/:id failed',
    );
    expect(normalizeUrl('https://x.io/blob/0123456789abcdef0123')).toBe('https://x.io/blob/:id');
    expect(stripQuery('https://a/_next/static/0123456789abcdef0123/x.js?v=1#h')).toBe(
      'https://a/_next/static/0123456789abcdef0123/x.js',
    );
  });

  it('nested attributes', () => {
    const v = scrubAttributes({
      user: { email: 'a@b.co', profile: { password: 'hunter2', note: 'tckn 10000000146' } },
      path: '/offers/987654/edit?x=1',
      list: ['ok', 'Bearer abcdefghijkl'],
      count: 3,
      deep: { a: { b: { c: { d: { e: { f: 1 } } } } } },
    }) as any;
    expect(v.user.email).toBe('[email]');
    expect(v.user.profile.password).toBe(REDACTED);
    expect(v.user.profile.note).toBe('tckn [tckn]');
    expect(v.path).toBe('/offers/:id/edit');
    expect(v.list[1]).toBe('Bearer [redacted]');
    expect(v.count).toBe(3);
    expect(v.deep.a.b.c.d).toBe('[truncated]');
  });

  it('code text keeps URLs but scrubs the rest', () => {
    const raw = 'at f (https://app.example/_next/static/chunks/a.js?v=1:1:200)\n mail a@b.co';
    const out = scrubCodeText(raw);
    expect(out).toContain('a.js?v=1:1:200');
    expect(out).toContain('[email]');
  });

  it('sanitises non-JSON input without throwing', () => {
    const cyc: any = { name: 'x' };
    cyc.self = cyc;
    const hostile = Object.defineProperty({}, 'boom', { enumerable: true, get() { throw new Error('getter'); } });
    const out = scrubAttributes({
      cyc,
      hostile,
      fn: () => 1,
      big: 10n,
      nan: NaN,
      when: new Date('2026-11-12T10:00:00.000Z'),
      err: new Error('mail me at x@y.io'),
      long: 'x'.repeat(5000),
      ['k'.repeat(65)]: 'dropped',
      shipping: 'kept',
      userPin: 1234,
      nullSecret: null,
    }) as any;
    expect(out.cyc.self).toBe('[circular]');
    expect(out.hostile).toEqual({});
    expect('fn' in out).toBe(false);
    expect(out.big).toBe('10');
    expect(out.nan).toBeNull();
    expect(out.when).toBe('2026-11-12T10:00:00.000Z');
    expect(out.err).toBe('Error: mail me at [email]');
    expect(new TextEncoder().encode(out.long).length).toBeLessThanOrEqual(2048);
    expect(Object.keys(out).some((k) => k.length > 64)).toBe(false);
    expect(out.shipping).toBe('kept');
    expect(out.userPin).toBe(REDACTED);
    expect(out.nullSecret).toBeNull();
    const many: Record<string, number> = {};
    for (let i = 0; i < 100; i++) many[`k${i}`] = i;
    expect(Object.keys(scrubAttributes(many))).toHaveLength(64);
  });

  it('exception message / raw stack / component stack / frame file leak fixtures', () => {
    const event: ArgusEvent = {
      event_id: '0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f',
      kind: 'error',
      occurred_at: '2026-11-12T10:00:00.000Z',
      subject_id: 'user-42',
      trace_id: '4bf92f3577b34da6a3ce929d0e0e4736',
      span_id: '00f067aa0ba902b7',
      exception: {
        values: [
          {
            type: 'Error',
            message:
              'Login failed for ayse@example.com with Bearer abcdef0123456789 at https://api.example.com/users/42/reset?token=s3cr3t card 4111111111111111 tel +905321234567',
            stack: {
              format: 'js',
              frames: [{ function: 'f', file: 'https://app.example/_next/static/chunks/app-0123456789abcdef.js?dpl=abc#x', line: 1, column: 2 }],
              raw: 'Error: Login failed for ayse@example.com\n    at f (https://app.example/_next/static/chunks/app-0123456789abcdef.js?dpl=abc:1:2)',
            },
          },
        ],
        component_stack: '\n    at Profile (https://app.example/c.js:1:1)\n    owner: veli@example.com',
      },
    };
    const out = scrubEvent(event);
    const json = JSON.stringify(out);
    for (const leak of ['ayse@example.com', 'veli@example.com', 'abcdef0123456789 ', 's3cr3t', '4111111111111111', '+905321234567', '/users/42/']) {
      expect(json).not.toContain(leak);
    }
    const v = out.exception!.values[0]!;
    expect(v.message).toBe(
      'Login failed for [email] with Bearer [redacted] at https://api.example.com/users/:id/reset card [card] tel [phone]',
    );
    // hashed chunk names survive; only query/fragment are removed from frame files
    expect(v.stack!.frames[0]!.file).toBe('https://app.example/_next/static/chunks/app-0123456789abcdef.js');
    // raw stack is code text: URL untouched
    expect(v.stack!.raw).toContain('app-0123456789abcdef.js?dpl=abc:1:2');
    // identifier fields are validated, never pattern-scrubbed
    expect(out.subject_id).toBe('user-42');
    expect(out.trace_id).toBe(event.trace_id);
    expect(event.exception!.values[0]!.message).toContain('ayse@example.com'); // input not mutated
  });

  it('invalid identifiers are dropped, not rewritten', () => {
    const out = scrubEvent({
      event_id: 'x',
      kind: 'domain',
      occurred_at: '2026-11-12T10:00:00.000Z',
      subject_id: 's'.repeat(129),
      trace_id: 'NOT-A-TRACE',
      span_id: '00f067aa0ba902b7',
      name: 'n'.repeat(300),
    });
    expect(out.subject_id).toBeUndefined();
    expect(out.trace_id).toBeUndefined();
    expect(out.span_id).toBeUndefined();
    expect(out.name).toHaveLength(200);
  });

  it('domain attribute allowlist', () => {
    const base: ArgusEvent = { event_id: 'x', kind: 'domain', name: 'offer.submit.failed', occurred_at: '2026-11-12T10:00:00.000Z', attributes: { amount: 5, note: 'free text', listing: 'L1' } };
    const out = scrubEvent(base, { attributeAllowlist: { 'offer.submit.failed': ['amount', 'listing'] } });
    expect(out.attributes).toEqual({ amount: 5, listing: 'L1' });
    const wild = scrubEvent({ ...base, name: 'other' }, { attributeAllowlist: { '*': ['amount'] } });
    expect(wild.attributes).toEqual({ amount: 5 });
    // non-domain kinds are not filtered
    const net = scrubEvent({ ...base, kind: 'network' }, { attributeAllowlist: { '*': ['amount'] } });
    expect(Object.keys(net.attributes!)).toHaveLength(3);
  });

  it('report payload: sensitive keys + code-text rules', () => {
    const out = scrubReportPayload({ user: { token: 'abc', note: 'a@b.co see https://x.io/u/1?q=1' } }) as any;
    expect(out.user.token).toBe(REDACTED);
    expect(out.user.note).toBe('[email] see https://x.io/u/1?q=1');
  });
});
