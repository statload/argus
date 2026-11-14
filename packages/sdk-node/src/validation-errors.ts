/**
 * Validation errors (Zod 3 and 4, and any Standard Schema error with `issues`) without the values
 * they quote. A `ZodError`'s message is its issues as JSON: `received` (Zod 3), `input` (Zod 4
 * with `reportInput`), the unrecognised keys a client sent, custom messages built from the input.
 * tRPC copies that text into the `TRPCError` it throws for bad input, whose title would read
 * `TRPCError: [`.
 *
 * The message becomes a value-free summary: a stable first line (`Invalid input`, the title) and
 * one line per issue (at most 10) with its field path and issue code only. Path parts are kept
 * when they look like field names (letters, digits, `_`, `$`, at most 40; anything else is a
 * record key the client chose: `?` — a record key that looks like a field name is kept), array
 * indices become `#`. An issue message that is an application code (`PHONE_INVALID`, upper case and
 * underscores) is kept after the code. Nothing is imported from zod: an error is recognised by
 * its `issues` (every one with a string `code` or `message` and an array `path`), a message by
 * the same JSON.
 */
import { addMessageRewriter } from '@getargus/core';

export const VALIDATION_TITLE = 'Invalid input';
const MAX_ISSUES = 10;
const MAX_CHARS = 1000;
const MAX_JSON = 64 * 1024;
const RE_FIELD = /^[A-Za-z_$][A-Za-z0-9_$]{0,39}$/;
const RE_CODE = /^[a-z][a-z0-9_]{0,63}$/;
const RE_APP_CODE = /^[A-Z][A-Z0-9_]{2,63}$/;

interface Issue {
  code?: unknown;
  path?: unknown;
  message?: unknown;
}

function isIssues(v: unknown): v is Issue[] {
  if (!Array.isArray(v) || v.length === 0) return false;
  return v.every((i) => i !== null && typeof i === 'object' && Array.isArray((i as Issue).path) && (typeof (i as Issue).code === 'string' || typeof (i as Issue).message === 'string'));
}

function pathOf(path: unknown[]): string {
  const parts = path.slice(0, 16).map((p) => {
    const key = p !== null && typeof p === 'object' && 'key' in p ? (p as { key: unknown }).key : p; // Standard Schema path segments
    return typeof key === 'number' ? '#' : typeof key === 'string' && RE_FIELD.test(key) ? key : '?';
  });
  return parts.length === 0 ? '(root)' : parts.join('.') + (path.length > 16 ? '.…' : '');
}

/** The value-free summary of a list of issues. */
export function summariseIssues(issues: unknown): string | undefined {
  if (!isIssues(issues)) return undefined;
  const lines = issues.slice(0, MAX_ISSUES).map((i) => {
    const code = typeof i.code === 'string' && RE_CODE.test(i.code) ? i.code : 'invalid';
    const app = typeof i.message === 'string' && RE_APP_CODE.test(i.message) ? ` ${i.message}` : '';
    return `${pathOf(i.path as unknown[])}: ${code}${app}`;
  });
  if (issues.length > MAX_ISSUES) lines.push(`+${issues.length - MAX_ISSUES} more`);
  const out = `${VALIDATION_TITLE}\n${lines.join('\n')}`;
  return out.length > MAX_CHARS ? `${out.slice(0, MAX_CHARS - 2)} …` : out;
}

function issuesOf(error: unknown): unknown {
  try {
    return error !== null && typeof error === 'object' ? (error as { issues?: unknown }).issues : undefined;
  } catch {
    return undefined;
  }
}

/** The issues JSON as text (a ZodError's message, copied or wrapped). */
function issuesText(message: string): unknown {
  const s = message.trimStart();
  if (!s.startsWith('[') || s.length > MAX_JSON) return undefined;
  try {
    return JSON.parse(s);
  } catch {
    return undefined;
  }
}

export function rewriteValidationMessage(error: object, message: string): string | undefined {
  if (message.startsWith(`${VALIDATION_TITLE}\n`)) return undefined;
  return summariseIssues(issuesOf(error)) ?? summariseIssues(issuesText(message));
}

/** Whether the error or a cause of it is a validation error (by its issues or its message). */
export function isValidationError(error: unknown): boolean {
  let cur: unknown = error;
  for (let n = 0; n < 8 && cur !== null && typeof cur === 'object'; n++) {
    if (isIssues(issuesOf(cur))) return true;
    try {
      const m = (cur as { message?: unknown }).message;
      if (typeof m === 'string' && isIssues(issuesText(m))) return true;
      cur = (cur as { cause?: unknown }).cause;
    } catch {
      return false;
    }
  }
  return false;
}

let installed: (() => void) | undefined;

/** Registers the rewriter (idempotent). */
export function installValidationMessageRewriter(): void {
  installed ??= addMessageRewriter(rewriteValidationMessage);
}
