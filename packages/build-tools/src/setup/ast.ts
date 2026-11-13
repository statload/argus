/**
 * Parsing for discovery and edits: @babel/parser (MIT) reads TS, TSX, JSX, ESM and CommonJS into
 * one AST with exact offsets. Nothing here guesses with regular expressions: a file that does not
 * parse is reported as such and never edited.
 */
import { parse } from '@babel/parser';
import type * as t from '@babel/types';
import { extname } from 'node:path';
import { readText } from './fsx';

export type { t };

export interface Parsed {
  file: string;
  source: string;
  program: t.Program;
  /** Comments of the file (for edits that keep a header comment first). */
  comments: t.Comment[];
}

export type ParseResult = { ok: true; parsed: Parsed } | { ok: false; file: string; error: string };

export function parseSource(file: string, source: string): ParseResult {
  const ext = extname(file);
  const ts = ext === '.ts' || ext === '.tsx' || ext === '.mts' || ext === '.cts';
  const plugins: NonNullable<Parameters<typeof parse>[1]>['plugins'] = ['decorators-legacy', 'explicitResourceManagement'];
  if (ts) plugins.push('typescript');
  // `.ts` files may not contain JSX (`<T>x` is a cast there); everything else may.
  if (ext !== '.ts' && ext !== '.mts' && ext !== '.cts') plugins.push('jsx');
  try {
    const ast = parse(source, {
      sourceType: 'unambiguous',
      allowAwaitOutsideFunction: true,
      allowReturnOutsideFunction: false,
      errorRecovery: false,
      plugins,
    });
    return { ok: true, parsed: { file, source, program: ast.program, comments: ast.comments ?? [] } };
  } catch (e) {
    return { ok: false, file, error: e instanceof Error ? e.message : String(e) };
  }
}

const cache = new Map<string, ParseResult | undefined>();

/** Parses a file once per process (discovery reads the same modules from several entry points). */
export function parseFile(file: string): ParseResult | undefined {
  if (cache.has(file)) return cache.get(file);
  const source = readText(file);
  const result = source === undefined ? undefined : parseSource(file, source);
  cache.set(file, result);
  return result;
}

export function clearParseCache(): void {
  cache.clear();
}

const SKIP_KEYS = new Set(['loc', 'start', 'end', 'extra', 'leadingComments', 'trailingComments', 'innerComments', 'range', 'typeAnnotation', 'returnType', 'typeParameters', 'superTypeParameters']);

/** Depth-first walk; `visit` returning false skips the node's children. Ancestors are passed nearest last. */
export function walk(node: t.Node, visit: (node: t.Node, ancestors: t.Node[]) => boolean | void, ancestors: t.Node[] = []): void {
  if (visit(node, ancestors) === false) return;
  ancestors.push(node);
  for (const key of Object.keys(node)) {
    if (SKIP_KEYS.has(key)) continue;
    const value = (node as unknown as Record<string, unknown>)[key];
    if (Array.isArray(value)) {
      for (const child of value) if (child && typeof child === 'object' && typeof (child as t.Node).type === 'string') walk(child as t.Node, visit, ancestors);
    } else if (value && typeof value === 'object' && typeof (value as t.Node).type === 'string') walk(value as t.Node, visit, ancestors);
  }
  ancestors.pop();
}

export const lineOf = (node: t.Node): number => node.loc?.start.line ?? 0;

/** Strips `x as T`, `x satisfies T`, `x!`, `<T>x` and parentheses. */
export function unwrapTs(node: t.Node): t.Node {
  let n = node;
  for (;;) {
    if (n.type === 'TSAsExpression' || n.type === 'TSSatisfiesExpression' || n.type === 'TSNonNullExpression' || n.type === 'TSTypeAssertion' || n.type === 'ParenthesizedExpression') n = n.expression;
    else return n;
  }
}

/** `a.b.c` → ['a', 'b', 'c']; undefined for anything computed. */
export function memberPath(node: t.Node): string[] | undefined {
  const n = unwrapTs(node);
  if (n.type === 'Identifier') return [n.name];
  if (n.type === 'ThisExpression') return ['this'];
  if ((n.type === 'MemberExpression' || n.type === 'OptionalMemberExpression') && !n.computed && n.property.type === 'Identifier') {
    const head = memberPath(n.object);
    return head ? [...head, n.property.name] : undefined;
  }
  if ((n.type === 'MemberExpression' || n.type === 'OptionalMemberExpression') && n.computed && n.property.type === 'StringLiteral') {
    const head = memberPath(n.object);
    return head ? [...head, n.property.value] : undefined;
  }
  return undefined;
}

/** A string the source states literally: 'x', "x" or a template without expressions. */
export function literalString(node: t.Node | null | undefined): string | undefined {
  if (!node) return undefined;
  const n = unwrapTs(node);
  if (n.type === 'StringLiteral') return n.value;
  if (n.type === 'TemplateLiteral' && n.expressions.length === 0) return n.quasis.map((q) => q.value.cooked ?? q.value.raw).join('');
  return undefined;
}

/** `process.env.NAME` / `process.env['NAME']` → NAME. */
export function envName(node: t.Node): string | undefined {
  const p = memberPath(node);
  return p && p.length === 3 && p[0] === 'process' && p[1] === 'env' ? p[2] : undefined;
}

export function propertyName(p: t.ObjectProperty | t.ObjectMethod): string | undefined {
  if (p.computed) return literalString(p.key);
  if (p.key.type === 'Identifier') return p.key.name;
  return literalString(p.key);
}

/** The value of a non-spread property `name` of an object literal. */
export function objectProperty(obj: t.ObjectExpression, name: string): t.ObjectProperty | t.ObjectMethod | undefined {
  for (const p of obj.properties) if (p.type !== 'SpreadElement' && propertyName(p) === name) return p;
  return undefined;
}

export interface ImportRecord {
  source: string;
  /** imported name ('default', '*' for a namespace, or the export name) → local binding. */
  names: { imported: string; local: string }[];
  kind: 'import' | 'require' | 'dynamic' | 'reexport' | 'side-effect';
  typeOnly: boolean;
  line: number;
  /** Position among the file's top-level statements (import order). */
  index: number;
}

function bindingNames(pattern: t.Node, imported: string): { imported: string; local: string }[] {
  if (pattern.type === 'Identifier') return [{ imported, local: pattern.name }];
  if (pattern.type === 'ObjectPattern') {
    const out: { imported: string; local: string }[] = [];
    for (const p of pattern.properties) {
      if (p.type === 'ObjectProperty') {
        const key = p.computed ? literalString(p.key) : p.key.type === 'Identifier' ? p.key.name : literalString(p.key);
        if (key && p.value.type === 'Identifier') out.push({ imported: key, local: p.value.name });
        else if (key && p.value.type === 'AssignmentPattern' && p.value.left.type === 'Identifier') out.push({ imported: key, local: p.value.left.name });
      }
    }
    return out;
  }
  return [];
}

const requireSource = (n: t.Node | null | undefined): string | undefined => {
  if (!n) return undefined;
  const u = unwrapTs(n);
  if (u.type === 'CallExpression' && u.callee.type === 'Identifier' && u.callee.name === 'require' && u.arguments.length === 1) return literalString(u.arguments[0]);
  return undefined;
};

const dynamicSource = (n: t.Node | null | undefined): string | undefined => {
  if (!n) return undefined;
  let u = unwrapTs(n);
  if (u.type === 'AwaitExpression' && u.argument) u = unwrapTs(u.argument);
  if (u.type === 'CallExpression' && u.callee.type === 'Import' && u.arguments.length >= 1) return literalString(u.arguments[0]);
  if (u.type === 'ImportExpression') return literalString(u.source);
  return undefined;
};

/** Every module the file loads: static imports, re-exports, `require()`, and `import()` with a literal specifier. */
export function importsOf(program: t.Program): ImportRecord[] {
  const out: ImportRecord[] = [];
  program.body.forEach((stmt, index) => {
    if (stmt.type === 'ImportDeclaration') {
      const names = stmt.specifiers.map((s) =>
        s.type === 'ImportDefaultSpecifier'
          ? { imported: 'default', local: s.local.name }
          : s.type === 'ImportNamespaceSpecifier'
            ? { imported: '*', local: s.local.name }
            : { imported: s.imported.type === 'Identifier' ? s.imported.name : s.imported.value, local: s.local.name },
      );
      const typeOnly = stmt.importKind === 'type' || (stmt.specifiers.length > 0 && stmt.specifiers.every((s) => s.type === 'ImportSpecifier' && s.importKind === 'type'));
      out.push({ source: stmt.source.value, names, kind: names.length === 0 ? 'side-effect' : 'import', typeOnly, line: lineOf(stmt), index });
    } else if ((stmt.type === 'ExportNamedDeclaration' || stmt.type === 'ExportAllDeclaration') && stmt.source) {
      const names =
        stmt.type === 'ExportAllDeclaration'
          ? [{ imported: '*', local: '*' }]
          : stmt.specifiers.map((s) => ({
              imported: s.type === 'ExportSpecifier' ? (s.local.type === 'Identifier' ? s.local.name : 'default') : s.type === 'ExportDefaultSpecifier' ? 'default' : '*',
              local: s.exported.type === 'Identifier' ? s.exported.name : s.exported.value,
            }));
      out.push({ source: stmt.source.value, names, kind: 'reexport', typeOnly: stmt.exportKind === 'type', line: lineOf(stmt), index });
    }
  });
  // require() and import() anywhere (an `if` around a require still loads it when it runs).
  walk(program, (node) => {
    if (node.type === 'VariableDeclarator' && node.init) {
      const src = requireSource(node.init) ?? dynamicSource(node.init);
      if (src !== undefined) {
        const kind = requireSource(node.init) !== undefined ? 'require' : 'dynamic';
        // `const x = require('m')` binds the namespace; `const { a } = …` binds names.
        out.push({ source: src, names: bindingNames(node.id, '*'), kind, typeOnly: false, line: lineOf(node), index: topIndex(program, node) });
        return false;
      }
    }
    if (node.type === 'CallExpression') {
      const src = requireSource(node) ?? dynamicSource(node);
      if (src !== undefined) out.push({ source: src, names: [], kind: requireSource(node) !== undefined ? 'require' : 'dynamic', typeOnly: false, line: lineOf(node), index: topIndex(program, node) });
    }
    if (node.type === 'ImportExpression') {
      const src = literalString(node.source);
      if (src !== undefined) out.push({ source: src, names: [], kind: 'dynamic', typeOnly: false, line: lineOf(node), index: topIndex(program, node) });
    }
    return undefined;
  });
  return out;
}

function topIndex(program: t.Program, node: t.Node): number {
  const start = node.start ?? 0;
  return program.body.findIndex((s) => (s.start ?? 0) <= start && (s.end ?? 0) >= start);
}

export type ExportTarget =
  | { kind: 'local'; local: string; node?: t.Node }
  | { kind: 'reexport'; source: string; imported: string }
  | { kind: 'default-expression'; node: t.Node };

/** Named exports of an ES module or `module.exports.x =` / `exports.x =` of a CommonJS file; plus `export * from` sources. */
export function exportsOf(program: t.Program): { names: Map<string, ExportTarget>; stars: string[] } {
  const names = new Map<string, ExportTarget>();
  const stars: string[] = [];
  for (const stmt of program.body) {
    if (stmt.type === 'ExportNamedDeclaration') {
      if (stmt.declaration) {
        const d = stmt.declaration;
        if (d.type === 'VariableDeclaration') {
          for (const v of d.declarations) if (v.id.type === 'Identifier') names.set(v.id.name, { kind: 'local', local: v.id.name, ...(v.init ? { node: v.init } : {}) });
        } else if ((d.type === 'FunctionDeclaration' || d.type === 'ClassDeclaration') && d.id) names.set(d.id.name, { kind: 'local', local: d.id.name, node: d });
      }
      for (const s of stmt.specifiers) {
        if (s.type !== 'ExportSpecifier') continue;
        const exported = s.exported.type === 'Identifier' ? s.exported.name : s.exported.value;
        const local = s.local.type === 'Identifier' ? s.local.name : 'default';
        names.set(exported, stmt.source ? { kind: 'reexport', source: stmt.source.value, imported: local } : { kind: 'local', local });
      }
    } else if (stmt.type === 'ExportAllDeclaration') stars.push(stmt.source.value);
    else if (stmt.type === 'ExportDefaultDeclaration') {
      const d = stmt.declaration;
      if ((d.type === 'FunctionDeclaration' || d.type === 'ClassDeclaration') && d.id) names.set('default', { kind: 'local', local: d.id.name, node: d });
      else if (d.type === 'Identifier') names.set('default', { kind: 'local', local: d.name });
      else names.set('default', { kind: 'default-expression', node: d });
    } else if (stmt.type === 'ExpressionStatement' && stmt.expression.type === 'AssignmentExpression' && stmt.expression.operator === '=') {
      const target = memberPath(stmt.expression.left);
      const right = stmt.expression.right;
      if (target && ((target[0] === 'module' && target[1] === 'exports' && target.length === 3) || (target[0] === 'exports' && target.length === 2))) {
        const name = target[target.length - 1]!;
        names.set(name, right.type === 'Identifier' ? { kind: 'local', local: right.name } : { kind: 'default-expression', node: right });
      } else if (target && target.length === 2 && target[0] === 'module' && target[1] === 'exports') {
        names.set('default', right.type === 'Identifier' ? { kind: 'local', local: right.name } : { kind: 'default-expression', node: right });
        if (right.type === 'ObjectExpression') {
          for (const p of right.properties) {
            if (p.type === 'ObjectProperty') {
              const key = propertyName(p);
              if (key && p.value.type === 'Identifier') names.set(key, { kind: 'local', local: p.value.name });
              else if (key) names.set(key, { kind: 'default-expression', node: p.value });
            }
          }
        }
      }
    }
  }
  return { names, stars };
}

/** Top-level `const x = <init>` / `function x` / `class x` of a file, by name. */
export function topLevelDeclarations(program: t.Program): Map<string, t.Node> {
  const out = new Map<string, t.Node>();
  for (const raw of program.body) {
    const stmt = raw.type === 'ExportNamedDeclaration' && raw.declaration ? raw.declaration : raw.type === 'ExportDefaultDeclaration' ? raw.declaration : raw;
    if (stmt.type === 'VariableDeclaration') {
      for (const v of stmt.declarations) if (v.id.type === 'Identifier' && v.init) out.set(v.id.name, v.init);
    } else if ((stmt.type === 'FunctionDeclaration' || stmt.type === 'ClassDeclaration' || stmt.type === 'TSEnumDeclaration') && stmt.id) out.set(stmt.id.name, stmt);
  }
  return out;
}

/** Where a call sits: at module level, at module level under a condition, or inside a named function. */
export type Placement = { kind: 'top-level' } | { kind: 'conditional' } | { kind: 'in-function'; name: string | undefined; conditional?: boolean };

export function placementOf(ancestors: t.Node[]): Placement {
  let conditional = false;
  for (let i = ancestors.length - 1; i >= 0; i--) {
    const a = ancestors[i]!;
    if (a.type === 'FunctionDeclaration' || a.type === 'FunctionExpression' || a.type === 'ArrowFunctionExpression' || a.type === 'ObjectMethod' || a.type === 'ClassMethod') {
      let name: string | undefined;
      if (a.type === 'FunctionDeclaration' && a.id) name = a.id.name;
      else if (a.type === 'ObjectMethod' || a.type === 'ClassMethod') name = a.key.type === 'Identifier' ? a.key.name : undefined;
      else {
        const parent = ancestors[i - 1];
        if (parent?.type === 'VariableDeclarator' && parent.id.type === 'Identifier') name = parent.id.name;
        else if (parent?.type === 'ObjectProperty') name = propertyName(parent);
      }
      return conditional ? { kind: 'in-function', name, conditional } : { kind: 'in-function', name };
    }
    if (a.type === 'IfStatement' || a.type === 'ConditionalExpression' || a.type === 'LogicalExpression' || a.type === 'SwitchStatement') conditional = true;
  }
  return conditional ? { kind: 'conditional' } : { kind: 'top-level' };
}
