import { afterEach, describe, expect, it } from 'vitest';
import { initTRPC, TRPCError } from '@trpc/server';
import { z } from 'zod';
import { captureException, type ArgusEvent } from '@getargus/core';
import { createTrpcMiddleware, createTrpcOnError, type TrpcOptions } from '../src/trpc';
import { rewriteValidationMessage, summariseIssues } from '../src/validation-errors';
import { makeClient } from './util';

let current: ReturnType<typeof makeClient> | undefined;
afterEach(() => current?.client.close());

const SECRET_KEY = 'hunter2-secret-key';
const SECRET_VALUE = 'zq-submitted-value-81';

/** What Zod 3 throws: `issues` and a message that is their JSON (`received` is the input). */
class Zod3Error extends Error {
  override name = 'ZodError';
  constructor(readonly issues: unknown[]) {
    super(JSON.stringify(issues, null, 2));
  }
}

const zod3Issues = [
  { code: 'invalid_enum_value', options: ['a', 'b'], received: SECRET_VALUE, path: ['plan'], message: `Invalid enum value. Expected 'a' | 'b', received '${SECRET_VALUE}'` },
  { code: 'invalid_string', validation: 'regex', path: ['contacts', 2, 'phone'], message: 'PHONE_INVALID' },
  { code: 'custom', path: ['meta', SECRET_KEY], message: `bad ${SECRET_VALUE}` },
];

function errors(events: ArgusEvent[]): ArgusEvent[] {
  return events.filter((e) => e.kind === 'error');
}

describe('validation error messages', () => {
  it('summarises issues: field paths and codes only, indices #, client keys ?, application codes kept, bounded', () => {
    expect(summariseIssues(zod3Issues)).toBe('Invalid input\nplan: invalid_enum_value\ncontacts.#.phone: invalid_string PHONE_INVALID\nmeta.?: custom');
    expect(summariseIssues([{ code: 'too_small', path: [], message: 'x' }])).toBe('Invalid input\n(root): too_small');
    const many = Array.from({ length: 25 }, (_, i) => ({ code: 'invalid_type', path: [`f${i}`], message: 'Required' }));
    const out = summariseIssues(many)!;
    expect(out.split('\n')).toHaveLength(12);
    expect(out).toMatch(/\+15 more$/);
    expect(summariseIssues([])).toBeUndefined();
    expect(summariseIssues([{ foo: 1 }])).toBeUndefined();
    expect(summariseIssues('nope')).toBeUndefined();
  });

  it('a Zod 3 and a Zod 4 error, the error itself or its JSON copied into another message', () => {
    const z3 = new Zod3Error(zod3Issues);
    expect(rewriteValidationMessage(z3, z3.message)).toBe(summariseIssues(zod3Issues));
    const r = z.object({ name: z.string() }).strict().safeParse({ name: 1, [SECRET_KEY]: SECRET_VALUE });
    expect(r.success).toBe(false);
    const z4 = r.error!;
    expect(z4.message).toContain(SECRET_KEY); // what would be sent today
    const s4 = rewriteValidationMessage(z4, z4.message)!;
    expect(s4).toBe('Invalid input\nname: invalid_type\n(root): unrecognized_keys');
    expect(rewriteValidationMessage(new Error(z4.message), z4.message)).toBe(s4);
    expect(rewriteValidationMessage(new Error('[not json'), '[not json')).toBeUndefined();
    expect(rewriteValidationMessage(new Error(s4), s4)).toBeUndefined();
  });

  it('tRPC BAD_REQUEST from input validation: value-free message, stable title, one issue per procedure', async () => {
    current = makeClient();
    const options: TrpcOptions = {};
    const t = initTRPC.create();
    const procedure = t.procedure.use(createTrpcMiddleware(options));
    const router = t.router({
      signup: procedure.input(z.object({ email: z.email(), plan: z.enum(['free', 'pro']), tags: z.array(z.string().max(3)) }).strict()).mutation(() => 'ok'),
    });
    const caller = t.createCallerFactory(router)({});
    const inputs: unknown[] = [
      { email: `${SECRET_VALUE}`, plan: 'pro', tags: [] },
      { email: 'a@b.co', plan: SECRET_VALUE, tags: ['abcd-secret'], [SECRET_KEY]: 1 },
    ];
    for (const input of inputs) await expect(caller.signup(input as never)).rejects.toBeInstanceOf(TRPCError);
    const evs = errors(await current.events());
    expect(evs).toHaveLength(2);
    for (const ev of evs) {
      const [outer, cause] = ev.exception!.values;
      expect(outer!.type).toBe('TRPCError');
      expect(outer!.message.split('\n')[0]).toBe('Invalid input'); // the title: `TRPCError: Invalid input`
      expect(cause!.message).toBe(outer!.message);
      expect(ev.fingerprint).toEqual(['trpc', 'signup', 'invalid_input']);
      expect(ev.attributes!.trpc_code).toBe('BAD_REQUEST');
      const json = JSON.stringify(ev);
      for (const leak of [SECRET_VALUE, SECRET_KEY, 'abcd-secret']) expect(json).not.toContain(leak);
    }
    expect(evs[0]!.exception!.values[0]!.message).toBe('Invalid input\nemail: invalid_format');
    expect(evs[1]!.exception!.values[0]!.message).toBe('Invalid input\nplan: invalid_value\ntags.#: too_big\n(root): unrecognized_keys');
  });

  it('onError and an explicit capture of a TRPCError whose cause is a ZodError (no middleware)', async () => {
    current = makeClient();
    const z3 = new Zod3Error(zod3Issues);
    const err = new TRPCError({ code: 'BAD_REQUEST', cause: z3 });
    expect(err.message).toContain(SECRET_VALUE);
    createTrpcOnError()({ error: err, type: 'mutation', path: 'billing.change' });
    const other = new TRPCError({ code: 'BAD_REQUEST', cause: new Zod3Error([zod3Issues[0]]) });
    captureException(other);
    const evs = errors(await current.events());
    expect(evs).toHaveLength(2);
    expect(evs[0]!.fingerprint).toEqual(['trpc', 'billing.change', 'invalid_input']);
    expect(evs[0]!.exception!.values[0]!.message).toBe(summariseIssues(zod3Issues));
    expect(evs[1]!.exception!.values[0]!.message).toBe('Invalid input\nplan: invalid_enum_value');
    expect(JSON.stringify(evs)).not.toContain(SECRET_VALUE);
  });
});

describe('tRPC options: attributes see the error, expectedPerMinute', () => {
  class DomainError extends Error {
    constructor(readonly reason: string) {
      super(`rule ${reason}`);
    }
  }

  it('attributes is called again on failure with the error and its classification; the result is on the event and the span', async () => {
    current = makeClient();
    const seen: unknown[] = [];
    const options: TrpcOptions = {
      attributes: (call) => {
        seen.push(call.classification ?? 'start');
        return call.error?.cause instanceof DomainError ? { reason_code: call.error.cause.reason, cls: call.classification } : { tenant_kind: 'b2b' };
      },
      classify: (e) => (e.cause instanceof DomainError ? 'expected' : undefined),
    };
    const t = initTRPC.create();
    const procedure = t.procedure.use(createTrpcMiddleware(options));
    const router = t.router({
      close: procedure.mutation(() => {
        throw new TRPCError({ code: 'PRECONDITION_FAILED', cause: new DomainError('HAS_ACTIVE_WORK') });
      }),
    });
    await expect(t.createCallerFactory(router)({}).close()).rejects.toBeInstanceOf(TRPCError);
    const all = await current.events();
    const ev = errors(all)[0]!;
    expect(ev.attributes).toMatchObject({ reason_code: 'HAS_ACTIVE_WORK', cls: 'expected', procedure_path: 'close', trpc_code: 'PRECONDITION_FAILED' });
    const span = all.find((e) => e.kind === 'span' && e.name === 'trpc.close')!;
    expect(span.attributes).toMatchObject({ reason_code: 'HAS_ACTIVE_WORK', tenant_kind: 'b2b' });
    expect(seen).toEqual(['start', 'expected']);
  });

  it('expectedPerMinute: expected events beyond the limit per code are not sent and are counted as throttled; errors are never limited', async () => {
    current = makeClient();
    const options: TrpcOptions = { expectedPerMinute: 2 };
    const t = initTRPC.create();
    const procedure = t.procedure.use(createTrpcMiddleware(options));
    const onError = createTrpcOnError(options);
    const router = t.router({
      me: procedure.query(() => {
        throw new TRPCError({ code: 'UNAUTHORIZED' });
      }),
      gone: procedure.query(() => {
        throw new TRPCError({ code: 'NOT_FOUND' });
      }),
      boom: procedure.query(() => {
        throw new Error('db down');
      }),
    });
    const caller = t.createCallerFactory(router)({});
    for (let i = 0; i < 5; i++) {
      try {
        await caller.me();
      } catch (e) {
        onError({ error: e as TRPCError, path: 'me', type: 'query' }); // the adapter's onError sees the same error: counted once
      }
    }
    for (let i = 0; i < 3; i++) await expect(caller.gone()).rejects.toThrow();
    for (let i = 0; i < 4; i++) await expect(caller.boom()).rejects.toThrow();
    const all = await current.events();
    const evs = errors(all);
    const by = (code: string) => evs.filter((e) => e.attributes!.trpc_code === code).length;
    expect(by('UNAUTHORIZED')).toBe(2);
    expect(by('NOT_FOUND')).toBe(2);
    expect(by('INTERNAL_SERVER_ERROR')).toBe(4);
    expect(current.client.health.dropped.throttled).toBe(3 + 1);
    // Every call is still on its span.
    expect(all.filter((e) => e.kind === 'span' && e.name === 'trpc.me')).toHaveLength(5);
  });
});
