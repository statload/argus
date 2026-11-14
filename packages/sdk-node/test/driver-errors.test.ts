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
    expect(rewriteDriverMessage(new Error('Failed query: but no query property'), 'Failed query: but no query property')).toBeUndefined();
    expect(rewriteDriverMessage(pgError('22003', 'value "99999999999" is out of range for type integer'), 'value "99999999999" is out of range for type integer')).toBe('value "?" is out of range for type integer');
    // an unparseable statement fails closed in the normaliser
    const odd = new DrizzleQueryError("select 'unterminated", []);
    expect(rewriteDriverMessage(odd, odd.message)).not.toContain('unterminated');
  });
});
