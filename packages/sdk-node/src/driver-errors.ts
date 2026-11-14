/**
 * Messages of database errors that are built from data. The scrubber removes what it can
 * recognise (an e-mail address, a card number); a bind parameter or a string literal looks like
 * anything. Two sources quote them:
 *
 *  - Drizzle ORM wraps every failed statement in `DrizzleQueryError`:
 *    `Failed query: <the statement>\nparams: <every bind parameter, comma-joined>`.
 *    The statement is replaced by its literal-free shape (the same normaliser as the dependency
 *    spans) and the parameters by their count. The error's `cause` (the driver's error) is kept.
 *  - PostgreSQL data exceptions (SQLSTATE class 22) quote the offending input:
 *    `invalid input syntax for type uuid: "…"`, `value "…" is out of range for type integer`.
 *    Double-quoted segments of such a message become `"?"`. Other classes quote identifiers
 *    (constraint, table, column names), which are kept.
 *
 * Applied to every captured throwable and its cause chain (`addMessageRewriter` in the core).
 */
import { addMessageRewriter } from '@getargus/core';
import { normalizeSql } from './sql-normalize';

const DRIZZLE_PREFIX = 'Failed query: ';

function drizzle(error: Record<string, unknown>, message: string): string | undefined {
  if (!message.startsWith(DRIZZLE_PREFIX) || typeof error.query !== 'string') return undefined;
  const params = error.params;
  const count = Array.isArray(params) ? params.length : undefined;
  let shape: string;
  try {
    shape = normalizeSql(error.query).shape;
  } catch {
    shape = '[statement withheld]';
  }
  return `${DRIZZLE_PREFIX}${shape}\nparams: [${count === undefined ? 'withheld' : `${count} withheld`}]`;
}

const RE_DATA_EXCEPTION = /^22[0-9A-Z]{3}$/;

function dataException(error: Record<string, unknown>, message: string): string | undefined {
  // `severity` is set by both `pg` and `postgres` on errors that came from the server.
  if (typeof error.code !== 'string' || !RE_DATA_EXCEPTION.test(error.code) || typeof error.severity !== 'string') return undefined;
  const out = message.replace(/"(?:[^"]|"")*"/g, '"?"');
  return out === message ? undefined : out;
}

export function rewriteDriverMessage(error: object, message: string): string | undefined {
  const e = error as Record<string, unknown>;
  return drizzle(e, message) ?? dataException(e, message);
}

let installed: (() => void) | undefined;

/** Registers the rewriter (idempotent). */
export function installDriverMessageRewriter(): void {
  installed ??= addMessageRewriter(rewriteDriverMessage);
}
