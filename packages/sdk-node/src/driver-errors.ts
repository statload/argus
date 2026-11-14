/**
 * Messages of database errors that are built from data. The scrubber removes what it can
 * recognise (an e-mail address, a card number); a bind parameter or a string literal looks like
 * anything. Two sources quote them:
 *
 *  - Drizzle ORM wraps every failed statement in `DrizzleQueryError`:
 *    `Failed query: <the statement>\nparams: <every bind parameter, comma-joined>`.
 *    The statement is replaced by its literal-free shape (the same normaliser as the dependency
 *    spans) and the parameters by their count. The error's `cause` (the driver's error) is kept.
 *    The same text is rewritten wherever it appears, also in an error that is not the
 *    `DrizzleQueryError` (an application that wraps it in `new Error(err.message)`): from
 *    `Failed query: ` on, the statement becomes its shape and everything after `params:` is
 *    withheld.
 *  - PostgreSQL data exceptions (SQLSTATE class 22) quote the offending input:
 *    `invalid input syntax for type uuid: "…"`, `value "…" is out of range for type integer`.
 *    Double-quoted segments of such a message become `"?"`, quoted bytes (`0x…`) `0x?`. Other
 *    classes quote identifiers (constraint, table, column names), which are kept. Without the
 *    driver's error (its `code` and `severity`), a line that reads like a data exception's
 *    English server text is rewritten the same way.
 *
 * Applied to every captured throwable and its cause chain (`addMessageRewriter` in the core);
 * a wrapper that copies a rewritten message gets the rewritten text (core `normalizeException`).
 */
import { addMessageRewriter } from '@getargus/core';
import { normalizeSql } from './sql-normalize';

const DRIZZLE_PREFIX = 'Failed query: ';
const PARAMS = '\nparams: ';
const WITHHELD = /^\[(?:\d+ )?withheld\]$/;

function shapeOf(statement: string): string {
  try {
    return normalizeSql(statement).shape;
  } catch {
    return '[statement withheld]';
  }
}

function drizzle(error: Record<string, unknown>, message: string): string | undefined {
  if (!message.startsWith(DRIZZLE_PREFIX) || typeof error.query !== 'string') return undefined;
  const params = error.params;
  const count = Array.isArray(params) ? params.length : undefined;
  return `${DRIZZLE_PREFIX}${shapeOf(error.query)}${PARAMS}[${count === undefined ? 'withheld' : `${count} withheld`}]`;
}

/** The `Failed query: … params: …` text anywhere in a message, without the typed error. */
function drizzleText(message: string): string | undefined {
  const at = message.indexOf(DRIZZLE_PREFIX);
  if (at < 0) return undefined;
  const rest = message.slice(at + DRIZZLE_PREFIX.length);
  const p = rest.indexOf(PARAMS);
  // Already rewritten (by the typed rule, or copied from a cause that was).
  if (p >= 0 && WITHHELD.test(rest.slice(p + PARAMS.length))) return undefined;
  return `${message.slice(0, at)}${DRIZZLE_PREFIX}${shapeOf(p < 0 ? rest : rest.slice(0, p))}${PARAMS}[withheld]`;
}

const RE_DATA_EXCEPTION = /^22[0-9A-Z]{3}$/;
const RE_QUOTED = /"(?:[^"]|"")*"/g;
const RE_BYTES = /0x[0-9a-fA-F]{2}(?: 0x[0-9a-fA-F]{2})*/g;
/** How the PostgreSQL class-22 messages that quote input read (English server messages). */
const RE_DATA_LINE =
  /(?:^|: )(?:invalid input (?:syntax|value) for |value "|date\/time field value out of range|malformed (?:array|range|record) literal|time zone "|invalid byte sequence for encoding|character with byte sequence )/;

const unquote = (text: string): string => text.replace(RE_QUOTED, '"?"').replace(RE_BYTES, '0x?');

function dataException(error: Record<string, unknown>, message: string): string | undefined {
  // `severity` is set by both `pg` and `postgres` on errors that came from the server.
  if (typeof error.code !== 'string' || !RE_DATA_EXCEPTION.test(error.code) || typeof error.severity !== 'string') return undefined;
  const out = unquote(message);
  return out === message ? undefined : out;
}

function dataText(message: string): string | undefined {
  if (!RE_DATA_LINE.test(message)) return undefined;
  const out = message
    .split('\n')
    .map((line) => (RE_DATA_LINE.test(line) ? unquote(line) : line))
    .join('\n');
  return out === message ? undefined : out;
}

export function rewriteDriverMessage(error: object, message: string): string | undefined {
  const e = error as Record<string, unknown>;
  return drizzle(e, message) ?? drizzleText(message) ?? dataException(e, message) ?? dataText(message);
}

let installed: (() => void) | undefined;

/** Registers the rewriter (idempotent). */
export function installDriverMessageRewriter(): void {
  installed ??= addMessageRewriter(rewriteDriverMessage);
}
