import { afterEach, describe, expect, it } from 'vitest';
import { captureException } from '@getargus/core';
import { installDriverMessageRewriter, rewriteDriverMessage } from '../src/driver-errors';
import { makeClient } from './util';

let current: ReturnType<typeof makeClient> | undefined;
afterEach(() => current?.client.close());

/** What drizzle-orm 0.45 builds: `new DrizzleQueryError(query, params, cause)`. */
class DrizzleQueryError extends Error {
  constructor(
    readonly query: string,
    readonly params: unknown[],
    cause?: unknown,
  ) {
    super(`Failed query: ${query}\nparams: ${params}`);
    this.cause = cause;
  }
}
const pgError = (code: string, message: string) => Object.assign(new Error(message), { code, severity: 'ERROR' });

describe('driver error messages', () => {
  it('Drizzle: statement → literal-free shape, parameters → their count; message and raw stack', async () => {
    current = makeClient();
    installDriverMessageRewriter();
    installDriverMessageRewriter(); // once
    const cause = pgError('22P02', 'invalid input syntax for type uuid: "05321234567 Ayşe"');
    const err = new DrizzleQueryError(`select "id" from "users" where "users"."phone" = $1 and note = 'inline-lit-9'`, ['05321234567', 'tok_live_abc'], cause);
    captureException(err);
    const ev = (await current.events()).find((e) => e.kind === 'error')!;
    const [outer, inner] = ev.exception!.values;
    expect(outer!.message).toBe('Failed query: SELECT "id" FROM "users" WHERE "users"."phone" = ? AND note = ?\nparams: [2 withheld]');
    expect(inner!.message).toBe('invalid input syntax for type uuid: "?"');
    const json = JSON.stringify(ev);
    for (const secret of ['inline-lit-9', 'tok_live_abc', '05321234567', 'Ayşe']) expect(json).not.toContain(secret);
  });

  it('leaves everything else alone: identifiers in other SQLSTATE classes, errors without severity, plain errors', () => {
    expect(rewriteDriverMessage(pgError('23505', 'duplicate key value violates unique constraint "offers_email_key"'), 'duplicate key value violates unique constraint "offers_email_key"')).toBeUndefined();
    expect(rewriteDriverMessage(Object.assign(new Error('x "y"'), { code: '22P02' }), 'x "y"')).toBeUndefined();
    expect(rewriteDriverMessage(pgError('22003', 'value "99999999999" is out of range for type integer'), 'value "99999999999" is out of range for type integer')).toBe('value "?" is out of range for type integer');
    // an unparseable statement fails closed in the normaliser
    const odd = new DrizzleQueryError("select 'unterminated", []);
    expect(rewriteDriverMessage(odd, odd.message)).not.toContain('unterminated');
  });

  it('the shape holds along the chain: tRPC copies the Drizzle message and stack into its TRPCError (getTRPCErrorFromUnknown)', async () => {
    current = makeClient();
    installDriverMessageRewriter();
    const cause = pgError('22P02', 'invalid input syntax for type uuid: "ayse-secret-uuid"');
    const drizzleErr = new DrizzleQueryError('insert into "offers" ("id", "note") values ($1, $2)', ['tok_live_zq81', 'Ayşe Hanım, Kadıköy'], cause);
    const trpcErr = Object.assign(new Error(drizzleErr.message, { cause: drizzleErr }), { name: 'TRPCError', code: 'INTERNAL_SERVER_ERROR' });
    trpcErr.stack = drizzleErr.stack;
    // And the application's own wrapper that quotes it: `new Error(\`save failed: ${err.message}\`)`.
    const appErr = new Error(`save failed: ${drizzleErr.message}`, { cause: trpcErr });
    captureException(appErr);
    const ev = (await current.events()).find((e) => e.kind === 'error')!;
    const shape = 'Failed query: INSERT INTO "offers" ("id", "note") VALUES (?)\nparams: [2 withheld]';
    expect(ev.exception!.values.map((v) => v.message)).toEqual([`save failed: ${shape}`, shape, shape, 'invalid input syntax for type uuid: "?"']);
    const json = JSON.stringify(ev);
    for (const secret of ['tok_live_zq81', 'Ayşe', 'Kadıköy', 'ayse-secret-uuid']) expect(json).not.toContain(secret);
  });

  it('the text shapes are rewritten without the typed errors: `Failed query … params:` anywhere, class-22 texts', () => {
    const plain = (m: string) => rewriteDriverMessage(new Error(m), m);
    expect(plain(`Failed query: select * from "users" where "email" = 'x@y.z'\nparams: hunter2,05321234567`)).toBe('Failed query: SELECT * FROM "users" WHERE "email" = ?\nparams: [withheld]');
    expect(plain(`job 7 failed: Failed query: update "t" set "a" = $1\nparams: secret-zq`)).toBe('job 7 failed: Failed query: UPDATE "t" SET "a" = ?\nparams: [withheld]');
    // Already rewritten: left alone (idempotent).
    expect(plain('Failed query: SELECT 1\nparams: [3 withheld]')).toBeUndefined();
    expect(plain('Failed query: but no query property')).not.toContain('query property');
    expect(plain('invalid input syntax for type integer: "12ab-secret"')).toBe('invalid input syntax for type integer: "?"');
    expect(plain('wrapped: invalid input value for enum status: "hunter2"')).toBe('wrapped: invalid input value for enum status: "?"');
    expect(plain('invalid byte sequence for encoding "UTF8": 0xc3 0x28')).toBe('invalid byte sequence for encoding "?": 0x?');
    expect(plain('value "99999999999" is out of range for type integer')).toBe('value "?" is out of range for type integer');
    // Identifiers of other messages are kept.
    expect(plain('duplicate key value violates unique constraint "offers_email_key"')).toBeUndefined();
    expect(plain('column "secret" does not exist')).toBeUndefined();
  });
});
