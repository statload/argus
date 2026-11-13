import { describe, expect, it } from 'vitest';
import { scrubAttributes } from '@getargus/core';
import { MAX_SHAPE_CHARS, fingerprintOf, normalizeSql } from '../src/sql-normalize';

const shape = (sql: string) => normalizeSql(sql).shape;

describe('statement shape', () => {
  it('keeps verb, tables and columns; literals and placeholders become ?', () => {
    const n = normalizeSql("SELECT id, title FROM offers WHERE id = $1 AND status = 'open' AND price > 12.50");
    expect(n.shape).toBe('SELECT id, title FROM offers WHERE id = ? AND status = ? AND price > ?');
    expect(n.verb).toBe('SELECT');
    expect(n.tables).toEqual(['offers']);
    expect(n.unparsed).toBe(false);
    expect(n.fingerprint).toMatch(/^dp1[a-p]{32}$/);
  });

  it('the same statement with other literals, case or spacing has the same fingerprint', () => {
    const a = normalizeSql("select *  from Offers where id = 5 and status = 'open'");
    const b = normalizeSql("SELECT * FROM offers\n WHERE id = $1 -- by id\n AND status = $2");
    const c = normalizeSql("SELECT * FROM offers WHERE id = -17 AND status = E'clo\\'sed'");
    expect(new Set([a.fingerprint, b.fingerprint, c.fingerprint]).size).toBe(1);
    expect(normalizeSql('SELECT * FROM offers WHERE id = 5 AND state = 1').fingerprint).not.toBe(a.fingerprint);
    // Quoted identifiers are case-sensitive in PostgreSQL, so they are in the fingerprint.
    expect(normalizeSql('SELECT * FROM "Offers"').fingerprint).not.toBe(normalizeSql('SELECT * FROM "offers"').fingerprint);
  });

  it('IN lists, VALUES rows and arrays collapse, whatever their length', () => {
    expect(shape('SELECT * FROM t WHERE id IN (1, 2, 3, 4)')).toBe('SELECT * FROM t WHERE id IN (?)');
    expect(shape("SELECT * FROM t WHERE id IN ($1,$2) AND k = ANY(ARRAY['a','b','c'])")).toBe('SELECT * FROM t WHERE id IN (?) AND k = ANY(ARRAY[?])');
    const one = normalizeSql('INSERT INTO t (a, b) VALUES ($1, $2)');
    const many = normalizeSql("INSERT INTO t (a, b) VALUES ($1, $2), ($3, $4), (5, 'x')");
    expect(one.shape).toBe('INSERT INTO t (a, b) VALUES (?)');
    expect(many.fingerprint).toBe(one.fingerprint);
    expect(one.tables).toEqual(['t']);
  });

  it.each([
    ["SELECT 'it''s' FROM t", 'SELECT ? FROM t'],
    ["SELECT E'a\\'b -- not a comment', 1 FROM t", 'SELECT ? FROM t'],
    ["SELECT $$it's $1 'quoted'$$, $tag$ $$ nested $x$ $tag$ FROM t", 'SELECT ? FROM t'],
    ["SELECT B'1010', X'1F', N'x', U&'d\\0061t\\+000061' FROM t", 'SELECT ? FROM t'],
    ["SELECT 1 /* it's a 'comment' /* nested */ still */ FROM t -- trailing 'x", 'SELECT ? FROM t'],
    ['SELECT 1e10, 1.5E-3, .5, 0x1F, 0b101, 0o17, 1_000_000, 42. FROM t', 'SELECT ? FROM t'],
    ["SELECT data->'a'->>'b', data #>> '{a,b}', tags @> ARRAY['x'], doc ? 'key' FROM t", 'SELECT data -> ? ->> ?, data #>> ?, tags @> ARRAY[?], doc ? ? FROM t'],
    ["SELECT '5'::int, CAST('2020-01-01' AS date), DATE '2020-01-01', INTERVAL '1 day' FROM t", 'SELECT ?::int, CAST(? AS date), DATE ?, INTERVAL ? FROM t'],
    ['SELECT "weird ""col""", "Ünï" FROM "My Table" WHERE "a" = \'ö💥\'', 'SELECT "weird ""col""", "Ünï" FROM "My Table" WHERE "a" = ?'],
    ['SELECT a FROM t WHERE x=-5 AND y = a - 5 AND z IN (-1, +2)', 'SELECT a FROM t WHERE x = ? AND y = a - ? AND z IN (?)'],
    ['select count(*) from t where a <> $1 and b >= $2 limit 10 offset 20', 'SELECT count(*) FROM t WHERE a <> ? AND b >= ? LIMIT ? OFFSET ?'],
  ])('%s', (sql, expected) => {
    expect(shape(sql)).toBe(expected);
  });

  it('fails closed where a literal may not have ended', () => {
    // A backslash in a plain string: the next quote ends it, or not, depending on a server setting.
    const ambiguous = normalizeSql("SELECT * FROM t WHERE a = 'x\\' OR secret = 'hunter2'");
    expect(ambiguous).toMatchObject({ unparsed: true, shape: 'SELECT * FROM t WHERE a = …' });
    for (const sql of ["SELECT * FROM t WHERE a = 'unterminated", 'SELECT $q$ never closed', 'SELECT 1 /* open', 'SELECT "open ident', 'SELECT 1 \u0001 secret']) {
      const n = normalizeSql(sql);
      expect(n.unparsed, sql).toBe(true);
      expect(n.shape, sql).not.toMatch(/unterminated|never|open|secret/);
    }
  });

  it('statements that are not DML are reduced to their keyword', () => {
    expect(shape("SET search_path TO tenant_acme, 'public'")).toBe('SET …');
    expect(shape("CREATE USER bob PASSWORD 'hunter2'")).toBe('CREATE …');
    expect(shape('LISTEN order_events_for_alice')).toBe('LISTEN …');
    expect(normalizeSql('BEGIN')).toMatchObject({ shape: 'BEGIN', verb: 'BEGIN', transaction: 'begin' });
    expect(normalizeSql('start transaction isolation level serializable').transaction).toBe('begin');
    expect(normalizeSql('COMMIT').transaction).toBe('end');
    expect(normalizeSql('rollback').transaction).toBe('end');
    expect(normalizeSql('ROLLBACK TO SAVEPOINT sp1').transaction).toBeUndefined();
    expect(normalizeSql('SAVEPOINT sp1').transaction).toBeUndefined();
    expect(normalizeSql('').verb).toBe('OTHER');
    expect(normalizeSql('   -- only a comment').shape).toBe('OTHER');
  });

  it('tables: joins, schemas, comma lists, DML targets; not CTE names, functions or EXTRACT(… FROM …)', () => {
    expect(normalizeSql('SELECT * FROM public.offers o JOIN "Users" u ON u.id = o.user_id LEFT JOIN audit.log l ON true').tables).toEqual(['offers', 'Users', 'log']);
    expect(normalizeSql('SELECT * FROM a, b AS x, c').tables).toEqual(['a', 'b', 'c']);
    expect(normalizeSql('UPDATE offers SET status = $1 WHERE id = $2 RETURNING id').tables).toEqual(['offers']);
    expect(normalizeSql('DELETE FROM ONLY offers WHERE id = 1').tables).toEqual(['offers']);
    expect(normalizeSql('INSERT INTO offers (a) SELECT a FROM staging ON CONFLICT (a) DO UPDATE SET a = 1').tables).toEqual(['offers', 'staging']);
    const cte = normalizeSql('WITH recent AS (SELECT * FROM offers WHERE created > now()) SELECT * FROM recent JOIN users ON true');
    expect(cte.tables).toEqual(['offers', 'users']);
    expect(cte.verb).toBe('SELECT');
    expect(normalizeSql('WITH x AS (SELECT 1) INSERT INTO t SELECT * FROM x').verb).toBe('INSERT');
    expect(normalizeSql('SELECT extract(year FROM created), substring(name FROM 2) FROM offers, generate_series(1, 3)').tables).toEqual(['offers']);
    expect(normalizeSql('SELECT * FROM (SELECT * FROM inner_t) s').tables).toEqual(['inner_t']);
  });

  it('is bounded: a long select list is elided first, then the shape is cut; the fingerprint covers all of it', () => {
    const cols = Array.from({ length: 80 }, (_, i) => `"column_${i}"`).join(', ');
    const a = normalizeSql(`select ${cols} from "offers" where "offers"."id" = $1`);
    expect(a.shape).toBe('SELECT … FROM "offers" WHERE "offers"."id" = ?');
    const b = normalizeSql(`select ${cols}, "one_more" from "offers" where "offers"."id" = $1`);
    expect(b.shape).toBe(a.shape);
    expect(b.fingerprint).not.toBe(a.fingerprint);
    const long = normalizeSql(`SELECT a FROM t WHERE ${Array.from({ length: 200 }, (_, i) => `c${i} = $${i + 1}`).join(' AND ')}`);
    expect(long.shape.length).toBeLessThanOrEqual(MAX_SHAPE_CHARS);
    expect(long.shape.endsWith('…')).toBe(true);
    // Cost is bounded too: a megabyte of VALUES is lexed up to a limit and marked.
    const huge = normalizeSql(`INSERT INTO t (a) VALUES ${"('x'),".repeat(200_000)}('y')`);
    expect(huge).toMatchObject({ unparsed: true, tables: ['t'] });
    expect(huge.shape).toBe('INSERT INTO t (a) VALUES (?), ( …');
  });

  it('never throws on arbitrary input', () => {
    for (const sql of ['', "'", '$', '$$', '\\', ';;;', '((((', 'SELECT', "E'", 'U&', '"', '/*', '--', '1e', '.', '::', '\u0000', '😀'.repeat(50), null as unknown as string, 5 as unknown as string]) {
      expect(() => normalizeSql(sql)).not.toThrow();
    }
  });
});

describe('values that travel in scrubbed attributes', () => {
  it('the encoding is the one the server derives (crates/server/src/dependencies/model.rs asserts the same vector)', () => {
    expect(fingerprintOf(['postgresql', 'select 1'])).toBe('dp1aohoandnflmmeikoafiacdjlbidjhcde');
  });

  it('a fingerprint is letters only, so no digit rule of the scrubber can rewrite it', () => {
    for (let i = 0; i < 2000; i++) {
      const fp = fingerprintOf(['postgresql', `select ${i}`]);
      expect(fp).toMatch(/^dp1[a-p]{32}$/);
      expect((scrubAttributes({ 'db.statement_fingerprint': fp }) as Record<string, unknown>)['db.statement_fingerprint']).toBe(fp);
    }
  });

  it('shapes pass both scrubbers unchanged: there is nothing left for a string rule to match', () => {
    const shapes = [
      "SELECT * FROM users WHERE email = 'a@example.com' AND phone = '+90 532 123 45 67' AND card = '4111 1111 1111 1111'",
      "SELECT * FROM t WHERE url = 'https://example.com/users/42?token=abc' AND tckn = 10000000146",
      'SELECT a.b, c FROM "users" u WHERE u.id = $1 AND u.token = $2',
    ].map(shape);
    for (const s of shapes) {
      expect((scrubAttributes({ 'db.statement_shape': s }) as Record<string, unknown>)['db.statement_shape']).toBe(s);
      expect(s).not.toMatch(/example|532|4111|token=|10000000146/);
    }
  });
});

/* ------------------------------------------------------------------------------ property */

function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

describe('property: no literal of a generated statement survives', () => {
  // Every literal carries a marker no keyword, identifier or operator of the generator holds:
  // strings contain `Zq` + digits, numbers are at least five digits starting with 7.
  const IDENTS = ['offers', 'users', 'u', 'o', 'status', 'email', 'created_at', 'payload', '"Mixed Case"', 'public.orders', 'price', 't1', 'col2'];
  const NOISE = ["'", "''", '"', '\\', '$$', '$a$', '--', '/*', '*/', ';', '\n', ' ', 'é', '💥', '%', '_', '{', '}', ':', '@', 'x', ' OR 1=1 ', 'SELECT', 'FROM secrets'];

  it('across 4000 statements with adversarial literal content', () => {
    const rnd = mulberry32(0x5eed);
    const pick = <T>(xs: readonly T[]): T => xs[Math.floor(rnd() * xs.length)]!;
    const int = (n: number): number => Math.floor(rnd() * n);
    let checked = 0;
    let unparsed = 0;
    for (let round = 0; round < 4000; round++) {
      const markers: string[] = [];
      const marker = (): string => {
        const m = `Zq${100000 + int(899999)}`;
        markers.push(m);
        return m;
      };
      const body = (): string => {
        let out = '';
        for (let i = 0, n = 1 + int(4); i < n; i++) out += (rnd() < 0.5 ? pick(NOISE) : '') + marker();
        return out + (rnd() < 0.3 ? pick(NOISE) : '');
      };
      const stringLiteral = (): string => {
        const text = body();
        switch (int(6)) {
          case 0:
            return `'${text.replace(/'/g, "''")}'`; // may hold a backslash: the lexer must then stop
          case 1:
            return `E'${text.replace(/\\/g, '\\\\').replace(/'/g, "\\'")}'`;
          case 2: {
            const tag = pick(['$$', '$q$', '$body_1$']);
            return `${tag}${text.split(tag).join('')}${tag}`;
          }
          case 3:
            return `U&'${text.replace(/'/g, "''")}'`;
          case 4:
            return `N'${text.replace(/'/g, "''").replace(/\\/g, '')}'`;
          default:
            return `'${text.replace(/'/g, "''").replace(/\\/g, '')}'`;
        }
      };
      const number = (): string => {
        const digits = `7${1000 + int(8999)}${int(10)}`;
        markers.push(digits);
        return pick([digits, `${digits}.${digits}`, `-${digits}`, `${digits}e3`, `0x${digits}`, `${digits}::bigint`]);
      };
      const literal = (): string => (rnd() < 0.6 ? stringLiteral() : number());
      const comment = (): string => (rnd() < 0.25 ? pick([`/* ${marker()} ' */ `, `-- ${marker()} ' "\n`, `/* a /* ${marker()} */ b */ `]) : '');
      const cond = (): string => `${pick(IDENTS)} ${pick(['=', '<>', '>=', 'LIKE', '@>', '->>', 'IN'])} ${rnd() < 0.3 ? `(${literal()}, ${literal()})` : literal()}`;
      const where = Array.from({ length: 1 + int(3) }, cond).join(pick([' AND ', ' OR ', '\n  and ']));
      const table = pick(IDENTS);
      const sql = pick([
        () => `${comment()}SELECT ${pick(IDENTS)}, ${literal()} AS x FROM ${table} ${comment()}WHERE ${where} LIMIT ${number()}`,
        () => `INSERT INTO ${table} (a, b) VALUES (${literal()}, ${literal()}), (${literal()}, ${literal()}) ${comment()}RETURNING a`,
        () => `UPDATE ${table} SET a = ${literal()}, b = ${literal()} WHERE ${where}`,
        () => `DELETE FROM ${table} WHERE ${where} ${comment()}`,
        () => `WITH c AS (SELECT ${literal()} AS v) SELECT * FROM c JOIN ${table} ON ${where}`,
        () => `SET app.user = ${literal()}`,
      ])();
      const n = normalizeSql(sql);
      if (n.unparsed) unparsed++;
      const emitted = `${n.shape}\n${n.tables.join(',')}\n${n.verb}`;
      for (const m of markers) {
        if (emitted.includes(m)) throw new Error(`literal ${m} survived\n  sql:   ${sql}\n  shape: ${n.shape}`);
        checked++;
      }
      // Nothing that looks like a quoted string or a run of five digits is ever emitted.
      expect(n.shape, sql).not.toMatch(/'|\d{5}|Zq/);
    }
    expect(checked).toBeGreaterThan(20_000);
    // The property is not satisfied by refusing everything.
    expect(unparsed).toBeLessThan(4000 * 0.35);
  });
});
