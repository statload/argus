/**
 * SQL statement → literal-free shape + fingerprint (wire-v1 §3 "Dependency calls", ADR 0016).
 *
 * The shape is BUILT, never filtered: the lexer classifies every character of the statement and
 * the output is assembled only from token classes that cannot hold a value — keywords,
 * identifiers, operators, punctuation — plus `?` where a literal or a bind placeholder stood.
 * String constants (plain, `E''`, `B''`, `X''`, `U&''`, dollar-quoted), numbers and comments
 * contribute nothing but their position. So "no literal leaves the process" does not depend on
 * recognising what a secret looks like.
 *
 * Failing closed. Whenever the lexer cannot be sure where a literal ends, it stops and the rest
 * of the statement is dropped (`unparsed`):
 *   - an unterminated string, dollar quote, quoted identifier or block comment;
 *   - a backslash inside a plain `'…'` string: with `standard_conforming_strings = off` it
 *     escapes the next quote, with `on` it does not, and the SDK cannot know the setting;
 *   - a character that belongs to no PostgreSQL token.
 * Statements that are not SELECT / INSERT / UPDATE / DELETE / MERGE (SET, LISTEN, COPY, DDL, …)
 * are reduced to their first keyword: outside DML an identifier can be a value
 * (`SET search_path TO tenant_acme`, `CREATE USER … PASSWORD …`).
 *
 * Known gaps (deliberate): identifiers are kept as written, so a value that application code
 * concatenates into the statement AS AN IDENTIFIER (`"report for alice"` as a column alias, a
 * table name per tenant) is part of the shape; `TRUE` / `FALSE` / `NULL` are kept; a unary minus
 * is folded only next to an operator or a bracket.
 */
import { createHash } from 'node:crypto';

export interface NormalizedSql {
  /** First keyword, upper-cased (`SELECT`, `INSERT`, …, `BEGIN`); `OTHER` when there is none. */
  verb: string;
  /** Tables the statement names, lower-cased unless quoted; at most 8. CTE names are left out. */
  tables: string[];
  /** Literal-free statement, bounded to `MAX_SHAPE_CHARS` (select list elided first, then cut). */
  shape: string;
  /** `dp1` + 32 letters `a`–`p`, over the WHOLE normalised statement (not the bounded shape). */
  fingerprint: string;
  /** True when the lexer stopped early; the shape then ends in `…`. */
  unparsed: boolean;
  /** The statement opens (`BEGIN`, `START TRANSACTION`) or closes (`COMMIT`, `ROLLBACK`, …) a transaction. */
  transaction?: 'begin' | 'end';
}

export const MAX_SHAPE_CHARS = 300;
const MAX_TABLES = 8;
const MAX_IDENT_CHARS = 64;
/** Longer statements are lexed up to here and marked `unparsed`: the cost per query is bounded. */
const MAX_INPUT_CHARS = 16_384;

const DML = new Set(['SELECT', 'INSERT', 'UPDATE', 'DELETE', 'MERGE', 'VALUES', 'TABLE']);
/** Upper-cased in the shape. Everything else that looks like a word is an identifier. */
const KEYWORDS = new Set(
  (
    'SELECT FROM WHERE AND OR NOT IN IS NULL TRUE FALSE LIKE ILIKE SIMILAR BETWEEN EXISTS ANY ALL SOME AS ON USING JOIN LEFT RIGHT FULL INNER OUTER CROSS NATURAL LATERAL ' +
    'GROUP BY ORDER HAVING LIMIT OFFSET FETCH FIRST NEXT ROW ROWS ONLY UNION INTERSECT EXCEPT DISTINCT CASE WHEN THEN ELSE END ASC DESC NULLS LAST ' +
    'INSERT INTO VALUES DEFAULT UPDATE SET DELETE MERGE MATCHED RETURNING CONFLICT DO NOTHING WITH RECURSIVE MATERIALIZED FOR SHARE NOWAIT SKIP LOCKED OF ' +
    'OVER PARTITION WINDOW FILTER WITHIN ARRAY CAST COLLATE AT TIME ZONE INTERVAL ESCAPE TABLE ONLY TABLESAMPLE ' +
    'BEGIN START TRANSACTION COMMIT ROLLBACK ABORT SAVEPOINT RELEASE'
  ).split(' '),
);

/** `glued`: no whitespace before it in the statement — `count(*)` is rendered as it was written. */
type Tok = { t: 'word' | 'kw' | 'qid' | 'op' | 'punct' | 'lit'; v: string; glued?: boolean };

const isSpace = (c: number): boolean => c === 32 || (c >= 9 && c <= 13);
const isDigit = (c: number): boolean => c >= 48 && c <= 57;
const isIdentStart = (c: number): boolean => (c >= 65 && c <= 90) || (c >= 97 && c <= 122) || c === 95 || c >= 0x80;
const isIdentPart = (c: number): boolean => isIdentStart(c) || isDigit(c) || c === 36;
const OP_CHARS = '+-*/<>=~!@#%^&|`?';

/** End index (exclusive) of a quoted run that doubles its quote to escape it; -1 if unterminated. */
function quotedEnd(s: string, from: number, quote: string, backslash: 'escape' | 'literal' | 'ambiguous'): number {
  let i = from;
  while (i < s.length) {
    const ch = s[i]!;
    if (ch === '\\') {
      if (backslash === 'ambiguous') return -1;
      if (backslash === 'escape') {
        i += 2;
        continue;
      }
    } else if (ch === quote) {
      if (s[i + 1] === quote) {
        i += 2;
        continue;
      }
      return i + 1;
    }
    i++;
  }
  return -1;
}

function lex(input: string): { tokens: Tok[]; unparsed: boolean } {
  const tokens: Tok[] = [];
  const s = input.length > MAX_INPUT_CHARS ? input.slice(0, MAX_INPUT_CHARS) : input;
  let unparsed = s.length !== input.length;
  let i = 0;
  const lit = (): void => void tokens.push({ t: 'lit', v: '?' });
  scan: while (i < s.length) {
    const c = s.charCodeAt(i);
    const ch = s[i]!;
    if (isSpace(c)) {
      i++;
      continue;
    }
    // Comments: a line comment runs to the newline, block comments nest (PostgreSQL).
    if (ch === '-' && s[i + 1] === '-') {
      const nl = s.indexOf('\n', i);
      i = nl === -1 ? s.length : nl + 1;
      continue;
    }
    if (ch === '/' && s[i + 1] === '*') {
      let depth = 1;
      let j = i + 2;
      while (j < s.length && depth > 0) {
        if (s[j] === '/' && s[j + 1] === '*') {
          depth++;
          j += 2;
        } else if (s[j] === '*' && s[j + 1] === '/') {
          depth--;
          j += 2;
        } else j++;
      }
      if (depth > 0) {
        unparsed = true;
        break scan;
      }
      i = j;
      continue;
    }
    if (ch === "'") {
      const end = quotedEnd(s, i + 1, "'", 'ambiguous');
      if (end === -1) {
        unparsed = true;
        break scan;
      }
      lit();
      i = end;
      continue;
    }
    if (ch === '"') {
      const end = quotedEnd(s, i + 1, '"', 'literal');
      if (end === -1) {
        unparsed = true;
        break scan;
      }
      const text = s.slice(i, end);
      tokens.push({ t: 'qid', v: text.length > MAX_IDENT_CHARS + 2 ? '"…"' : text });
      i = end;
      continue;
    }
    if (ch === '$') {
      // `$1` is a bind placeholder; `$tag$ … $tag$` a string constant (the tag may be empty).
      if (isDigit(s.charCodeAt(i + 1))) {
        let j = i + 1;
        while (isDigit(s.charCodeAt(j))) j++;
        lit();
        i = j;
        continue;
      }
      let j = i + 1;
      while (j < s.length && isIdentPart(s.charCodeAt(j)) && s[j] !== '$') j++;
      if (s[j] === '$') {
        const tag = s.slice(i, j + 1);
        const close = s.indexOf(tag, j + 1);
        if (close === -1) {
          unparsed = true;
          break scan;
        }
        lit();
        i = close + tag.length;
        continue;
      }
      unparsed = true;
      break scan;
    }
    if (isDigit(c) || (ch === '.' && isDigit(s.charCodeAt(i + 1)))) {
      // Any numeric form: decimal, exponent, 0x / 0o / 0b, digit separators. A number runs on
      // through letters, digits, `_` and `.` — and through the sign of an exponent.
      let j = i + 1;
      while (j < s.length) {
        const d = s.charCodeAt(j);
        if (isDigit(d) || isIdentStart(d) || d === 46) j++;
        else if ((d === 43 || d === 45) && (s[j - 1] === 'e' || s[j - 1] === 'E') && isDigit(s.charCodeAt(j + 1)) && !/^0[xX]/.test(s.slice(i, i + 2))) j++;
        else break;
      }
      lit();
      i = j;
      continue;
    }
    if (isIdentStart(c)) {
      let j = i + 1;
      while (j < s.length && isIdentPart(s.charCodeAt(j))) j++;
      const word = s.slice(i, j);
      const next = s[j];
      // String constants with a prefix: E'…' (backslash escapes), B'…', X'…', N'…', U&'…' / U&"…".
      if (next === "'" && /^[eEbBxXnN]$/.test(word)) {
        const end = quotedEnd(s, j + 1, "'", word === 'e' || word === 'E' ? 'escape' : 'ambiguous');
        if (end === -1) {
          unparsed = true;
          break scan;
        }
        lit();
        i = end;
        continue;
      }
      if ((word === 'u' || word === 'U') && next === '&' && (s[j + 1] === "'" || s[j + 1] === '"')) {
        const quote = s[j + 1]!;
        const end = quotedEnd(s, j + 2, quote, 'literal');
        if (end === -1) {
          unparsed = true;
          break scan;
        }
        if (quote === "'") lit();
        else tokens.push({ t: 'qid', v: '"…"' }); // escapes inside: not worth decoding for a name
        i = end;
        continue;
      }
      const upper = word.toUpperCase();
      if (KEYWORDS.has(upper)) tokens.push({ t: 'kw', v: upper });
      else tokens.push({ t: 'word', v: word.length > MAX_IDENT_CHARS ? `${word.slice(0, MAX_IDENT_CHARS)}…` : word });
      i = j;
      continue;
    }
    if (ch === ':' && s[i + 1] === ':') {
      tokens.push({ t: 'punct', v: '::' });
      i += 2;
      continue;
    }
    if ('(),;[].:'.includes(ch)) {
      tokens.push(ch === '(' && i > 0 && !isSpace(s.charCodeAt(i - 1)) ? { t: 'punct', v: ch, glued: true } : { t: 'punct', v: ch });
      i++;
      continue;
    }
    if (OP_CHARS.includes(ch)) {
      // An operator never contains the start of a comment.
      let j = i + 1;
      while (j < s.length && OP_CHARS.includes(s[j]!) && !(s[j] === '-' && s[j + 1] === '-') && !(s[j] === '/' && s[j + 1] === '*')) j++;
      // PostgreSQL: a multi-character operator ends in `+` or `-` only if it also holds one of
      // ~ ! @ # % ^ & | ` ? — so `=-5` is `=` and `-5`.
      while (j - i > 1 && (s[j - 1] === '+' || s[j - 1] === '-') && !/[~!@#%^&|`?]/.test(s.slice(i, j))) j--;
      tokens.push({ t: 'op', v: s.slice(i, j) });
      i = j;
      continue;
    }
    unparsed = true; // a control character, a stray backslash, …
    break scan;
  }
  return { tokens, unparsed };
}

/** `? , ? , ?` → `?`; `( ? ) , ( ? )` → `( ? )`; a sign in front of a literal is part of it. */
function collapse(tokens: Tok[]): Tok[] {
  const out: Tok[] = [];
  const is = (k: number, t: Tok['t'], v: string): boolean => out[k]?.t === t && out[k]!.v === v;
  for (const tok of tokens) {
    const n = out.length;
    if (tok.t === 'lit') {
      // Unary sign: only where a value cannot be an operand to its left.
      if (n >= 1 && out[n - 1]!.t === 'op' && (out[n - 1]!.v === '-' || out[n - 1]!.v === '+')) {
        const before = out[n - 2];
        if (!before || before.t === 'op' || before.t === 'kw' || (before.t === 'punct' && '(,['.includes(before.v))) out.pop();
      }
      const m = out.length;
      if (m >= 2 && is(m - 1, 'punct', ',') && is(m - 2, 'lit', '?')) {
        out.pop(); // the list keeps one placeholder
        continue;
      }
      out.push(tok);
      continue;
    }
    out.push(tok);
    // `( ? ) , ( ? )` just completed → drop the second group.
    const m = out.length;
    if (m >= 7 && is(m - 1, 'punct', ')') && is(m - 2, 'lit', '?') && is(m - 3, 'punct', '(') && is(m - 4, 'punct', ',') && is(m - 5, 'punct', ')') && is(m - 6, 'lit', '?') && is(m - 7, 'punct', '(')) {
      out.length = m - 4;
    }
  }
  return out;
}

function render(tokens: Tok[]): string {
  let out = '';
  let prev: Tok | undefined;
  for (const tok of tokens) {
    const tightBefore = tok.t === 'punct' && ',);].['.includes(tok.v);
    const tightAfter = prev !== undefined && prev.t === 'punct' && ('([.'.includes(prev.v) || prev.v === '::');
    const call = tok.glued === true && prev !== undefined && (prev.t === 'word' || prev.t === 'qid' || prev.t === 'kw');
    if (out && !tightBefore && !tightAfter && !call && !(tok.t === 'punct' && tok.v === '::')) out += ' ';
    out += tok.v;
    prev = tok;
  }
  return out;
}

function unquote(tok: Tok): string {
  if (tok.t === 'qid') return tok.v.slice(1, -1).replace(/""/g, '"');
  return tok.v.toLowerCase();
}

const TABLE_INTRO = new Set(['FROM', 'JOIN', 'INTO', 'UPDATE', 'TABLE']);

function tablesOf(tokens: Tok[]): string[] {
  // Names a WITH clause defines are not tables.
  const cte = new Set<string>();
  for (let i = 0; i + 2 < tokens.length; i++) {
    const a = tokens[i]!;
    if ((a.t !== 'word' && a.t !== 'qid') || tokens[i + 1]!.v !== 'AS') continue;
    let j = i + 2;
    if (tokens[j]?.v === 'NOT') j++;
    if (tokens[j]?.v === 'MATERIALIZED') j++;
    if (tokens[j]?.v === '(' && (tokens[j + 1]?.v === 'SELECT' || tokens[j + 1]?.v === 'WITH' || tokens[j + 1]?.v === 'INSERT' || tokens[j + 1]?.v === 'UPDATE' || tokens[j + 1]?.v === 'DELETE' || tokens[j + 1]?.v === 'VALUES')) {
      cte.add(unquote(a));
    }
  }
  const out: string[] = [];
  const add = (name: string): void => {
    if (name && !cte.has(name) && !out.includes(name) && out.length < MAX_TABLES) out.push(name);
  };
  // `extract(year FROM col)`, `substring(x FROM ?)`: inside the parentheses of a call, FROM does
  // not introduce a relation. One flag per open parenthesis: does it hold a subquery?
  const parens: boolean[] = [];
  for (let i = 0; i < tokens.length; i++) {
    const tok = tokens[i]!;
    if (tok.t === 'punct' && tok.v === '(') {
      const inner = tokens[i + 1]?.v;
      parens.push(tokens[i + 1]?.t === 'kw' && (inner === 'SELECT' || inner === 'WITH' || inner === 'VALUES' || inner === 'INSERT' || inner === 'UPDATE' || inner === 'DELETE'));
      continue;
    }
    if (tok.t === 'punct' && tok.v === ')') {
      parens.pop();
      continue;
    }
    if (tok.t !== 'kw' || !TABLE_INTRO.has(tok.v)) continue;
    if (parens.length > 0 && !parens[parens.length - 1]) continue;
    // `DELETE FROM x`, `INSERT INTO x`, `FROM a, b AS c, d` — but not `FROM (subquery)` or `FROM fn(…)`.
    let j = i + 1;
    for (;;) {
      while (tokens[j]?.t === 'kw' && (tokens[j]!.v === 'ONLY' || tokens[j]!.v === 'LATERAL')) j++;
      const first = tokens[j];
      if (!first || (first.t !== 'word' && first.t !== 'qid')) break;
      let name = unquote(first);
      j++;
      while (tokens[j]?.v === '.' && tokens[j + 1] && (tokens[j + 1]!.t === 'word' || tokens[j + 1]!.t === 'qid')) {
        name = unquote(tokens[j + 1]!); // schema-qualified: the last part is the table
        j += 2;
      }
      if (tokens[j]?.v === '(' && (tok.v === 'FROM' || tok.v === 'JOIN')) break; // a function call, not a relation
      add(name.slice(0, MAX_IDENT_CHARS));
      if (tok.v !== 'FROM') break;
      if (tokens[j]?.v === 'AS') j++;
      if (tokens[j] && (tokens[j]!.t === 'word' || tokens[j]!.t === 'qid')) j++; // alias
      if (tokens[j]?.v !== ',') break;
      j++;
    }
  }
  return out;
}

/** `SELECT a, b, … FROM` → `SELECT … FROM`, for the outermost select list only. */
function elideSelectList(tokens: Tok[]): Tok[] {
  const start = tokens.findIndex((t) => t.t === 'kw' && t.v === 'SELECT');
  if (start === -1) return tokens;
  let depth = 0;
  for (let i = start + 1; i < tokens.length; i++) {
    const t = tokens[i]!;
    if (t.t === 'punct' && (t.v === '(' || t.v === '[')) depth++;
    else if (t.t === 'punct' && (t.v === ')' || t.v === ']')) depth--;
    else if (depth === 0 && t.t === 'kw' && t.v === 'FROM') {
      return i - start > 2 ? [...tokens.slice(0, start + 1), { t: 'op', v: '…' }, ...tokens.slice(i)] : tokens;
    }
    if (depth < 0) break;
  }
  return tokens;
}

/** Letters-only encoding of a hash (wire-v1 §10.1): no digit rule of the scrubber can match it. */
export function fingerprintOf(parts: readonly string[]): string {
  const digest = createHash('sha256').update(parts.join('\n')).digest();
  let out = 'dp1';
  for (let i = 0; i < 16; i++) out += String.fromCharCode(97 + (digest[i]! >> 4), 97 + (digest[i]! & 15));
  return out;
}

function verbOf(tokens: Tok[]): string {
  const first = tokens[0];
  if (!first || (first.t !== 'kw' && first.t !== 'word')) return 'OTHER';
  let verb = first.v.toUpperCase();
  if (verb === 'WITH') {
    // The statement a WITH clause belongs to: the first DML keyword outside any parenthesis.
    let depth = 0;
    for (const t of tokens.slice(1)) {
      if (t.t === 'punct' && t.v === '(') depth++;
      else if (t.t === 'punct' && t.v === ')') depth--;
      else if (depth === 0 && t.t === 'kw' && DML.has(t.v)) {
        verb = t.v;
        break;
      }
    }
  }
  return /^[A-Z]{1,16}$/.test(verb) ? verb : 'OTHER';
}

export function normalizeSql(sql: string): NormalizedSql {
  const lexed = lex(typeof sql === 'string' ? sql : '');
  const first = lexed.tokens[0];
  const leading = first && (first.t === 'kw' || first.t === 'word') ? first.v.toUpperCase() : '';
  const verb = verbOf(lexed.tokens);
  if (!(DML.has(leading) || leading === 'WITH')) {
    // Not DML: the keyword is the whole shape (see the header).
    const shape = lexed.tokens.length > 1 || lexed.unparsed ? `${verb} …` : verb;
    const out: NormalizedSql = { verb, tables: [], shape, fingerprint: fingerprintOf(['postgresql', verb]), unparsed: lexed.unparsed };
    const second = lexed.tokens[1]?.v.toUpperCase();
    if (verb === 'BEGIN' || (verb === 'START' && second === 'TRANSACTION')) out.transaction = 'begin';
    // `ROLLBACK TO SAVEPOINT` stays inside the transaction; `… PREPARED` is not this session's.
    else if ((verb === 'COMMIT' || verb === 'END' || verb === 'ABORT' || verb === 'ROLLBACK') && second !== 'TO' && second !== 'PREPARED') out.transaction = 'end';
    return out;
  }
  const tokens = collapse(lexed.tokens);
  // Case-insensitive for everything that is not a quoted identifier: `select` = `SELECT`.
  const canonical = tokens.map((t) => (t.t === 'word' ? t.v.toLowerCase() : t.v)).join(' ') + (lexed.unparsed ? ' …' : '');
  let shape = render(tokens);
  if (shape.length > MAX_SHAPE_CHARS) shape = render(elideSelectList(tokens));
  if (shape.length > MAX_SHAPE_CHARS) shape = `${shape.slice(0, MAX_SHAPE_CHARS - 2).trimEnd()} …`;
  else if (lexed.unparsed) shape += ' …';
  return { verb, tables: tablesOf(tokens), shape, fingerprint: fingerprintOf(['postgresql', canonical]), unparsed: lexed.unparsed };
}
