/**
 * Shapes of the build configs discovery reports and setup edits: next.config.*, metro.config.*,
 * app.json / app.config.*. One analysis serves both, so what the report says about a config is
 * exactly what the editor relies on.
 */
import { parseExpression } from '@babel/parser';
import { join } from 'node:path';
import { literalString, memberPath, objectProperty, parseSource, propertyName, unwrapTs, walk, type Parsed, type t } from './ast';
import { isFile, readText } from './fsx';

export type ExportShape = 'object' | 'identifier' | 'call' | 'function' | 'function-declaration' | 'other';

export interface ExportedConfig {
  module: 'esm' | 'cjs';
  /** The exported expression (`export default <E>` / `module.exports = <E>`). */
  node: t.Node;
  statement: t.Node;
  shape: ExportShape;
  /** Callee names from the outside in: `withA(withB(cfg))` → ['withA', 'withB']. */
  wrappers: string[];
  /** The innermost config: the object literal (followed through one identifier), when there is one. */
  base: t.ObjectExpression | undefined;
}

export interface ConfigAnalysis {
  file: string;
  parsed: Parsed | undefined;
  /** Why the file cannot be edited automatically (also shown in the report). */
  refusal: string | undefined;
  exported: ExportedConfig | undefined;
  /** Local names that import `name` from `module`. */
  importsOf(module: string, name: string): string[];
}

function localDeclarations(program: t.Program): Map<string, t.Node> {
  const out = new Map<string, t.Node>();
  for (const s of program.body) {
    const d = s.type === 'ExportNamedDeclaration' && s.declaration ? s.declaration : s;
    if (d.type === 'VariableDeclaration') for (const v of d.declarations) if (v.id.type === 'Identifier' && v.init) out.set(v.id.name, v.init);
    if (d.type === 'FunctionDeclaration' && d.id) out.set(d.id.name, d);
  }
  return out;
}

export function analyzeConfig(file: string, source: string): ConfigAnalysis {
  const res = parseSource(file, source);
  const base: ConfigAnalysis = {
    file,
    parsed: res.ok ? res.parsed : undefined,
    refusal: undefined,
    exported: undefined,
    importsOf: () => [],
  };
  if (!res.ok) return { ...base, refusal: `it does not parse (${res.error})` };
  const program = res.parsed.program;
  const decls = localDeclarations(program);
  base.importsOf = (module, name) => {
    const out: string[] = [];
    for (const s of program.body) {
      if (s.type === 'ImportDeclaration' && s.source.value === module) {
        for (const sp of s.specifiers) if (sp.type === 'ImportSpecifier' && (sp.imported.type === 'Identifier' ? sp.imported.name : sp.imported.value) === name) out.push(sp.local.name);
      }
      if (s.type === 'VariableDeclaration') {
        for (const v of s.declarations) {
          const init = v.init ? unwrapTs(v.init) : undefined;
          if (init?.type === 'CallExpression' && init.callee.type === 'Identifier' && init.callee.name === 'require' && literalString(init.arguments[0]) === module && v.id.type === 'ObjectPattern') {
            for (const p of v.id.properties) if (p.type === 'ObjectProperty' && propertyName(p) === name && p.value.type === 'Identifier') out.push(p.value.name);
          }
        }
      }
    }
    return out;
  };

  const esm = program.body.filter((s): s is t.ExportDefaultDeclaration => s.type === 'ExportDefaultDeclaration');
  const cjs = program.body.filter(
    (s): s is t.ExpressionStatement & { expression: t.AssignmentExpression } =>
      s.type === 'ExpressionStatement' && s.expression.type === 'AssignmentExpression' && memberPath(s.expression.left)?.join('.') === 'module.exports',
  );
  if (esm.length + cjs.length === 0) return { ...base, refusal: 'it has no `export default` and no `module.exports =`' };
  if (esm.length + cjs.length > 1) return { ...base, refusal: 'it exports its config more than once' };
  const isEsm = esm.length === 1;
  const statement = isEsm ? esm[0]! : cjs[0]!;
  const node = isEsm ? esm[0]!.declaration : cjs[0]!.expression.right;
  if (!isEsm && program.body.some((s) => s.type === 'ExportNamedDeclaration' || s.type === 'ExportDefaultDeclaration')) return { ...base, refusal: 'it mixes `module.exports` with ES exports' };

  const wrappers: string[] = [];
  let inner: t.Node = unwrapTs(node);
  let shape: ExportShape;
  if (node.type === 'FunctionDeclaration' || node.type === 'ClassDeclaration') shape = 'function-declaration';
  else {
    const outer = unwrapTs(node);
    shape = outer.type === 'ObjectExpression' ? 'object' : outer.type === 'Identifier' ? 'identifier' : outer.type === 'CallExpression' ? 'call' : outer.type === 'ArrowFunctionExpression' || outer.type === 'FunctionExpression' ? 'function' : 'other';
    for (let i = 0; i < 10 && inner.type === 'CallExpression'; i++) {
      const name = memberPath(inner.callee)?.join('.');
      wrappers.push(name ?? '(expression)');
      if (inner.arguments.length === 0) break;
      inner = unwrapTs(inner.arguments[0]!);
    }
    if (shape === 'identifier') {
      const d = decls.get((outer as t.Identifier).name);
      if (d && (d.type === 'FunctionDeclaration' || unwrapTs(d).type === 'ArrowFunctionExpression' || unwrapTs(d).type === 'FunctionExpression')) shape = 'function';
    }
  }
  if (inner.type === 'Identifier') {
    const d = decls.get(inner.name);
    if (d) inner = unwrapTs(d);
  }
  const exported: ExportedConfig = { module: isEsm ? 'esm' : 'cjs', node, statement, shape, wrappers, base: inner.type === 'ObjectExpression' ? inner : undefined };
  return { ...base, exported };
}

/** True when the exported expression is already wrapped by `fn` imported from `module`. */
export function wrappedBy(a: ConfigAnalysis, module: string, fn: string): boolean {
  if (!a.exported) return false;
  const locals = new Set(a.importsOf(module, fn));
  return a.exported.wrappers.some((w) => locals.has(w));
}

/* ------------------------------------------------------------------------- Next */

export const NEXT_CONFIGS = ['next.config.ts', 'next.config.mts', 'next.config.mjs', 'next.config.js', 'next.config.cjs'];
export const METRO_CONFIGS = ['metro.config.js', 'metro.config.cjs', 'metro.config.mjs', 'metro.config.ts'];
export const EXPO_DYNAMIC_CONFIGS = ['app.config.ts', 'app.config.mts', 'app.config.js', 'app.config.mjs', 'app.config.cjs'];

export interface NextConfigFacts {
  file: string | undefined;
  shape: ExportShape | undefined;
  module: 'esm' | 'cjs' | undefined;
  wrappers: string[];
  argusWrapped: boolean;
  /** Statically stated values of the base object; 'expression' when computed. */
  output: string | undefined;
  distDir: string | undefined;
  /** Keys of `env: {…}` (inlined into every bundle, the browser's included). */
  envKeys: string[];
  serverExternalArgus: boolean;
  refusal: string | undefined;
}

export function nextConfigFacts(appDir: string): NextConfigFacts {
  const file = NEXT_CONFIGS.find((f) => isFile(join(appDir, f)));
  const facts: NextConfigFacts = { file, shape: undefined, module: undefined, wrappers: [], argusWrapped: false, output: undefined, distDir: undefined, envKeys: [], serverExternalArgus: false, refusal: undefined };
  if (!file) return facts;
  const a = analyzeConfig(join(appDir, file), readText(join(appDir, file)) ?? '');
  facts.refusal = a.refusal;
  if (!a.exported) return facts;
  facts.shape = a.exported.shape;
  facts.module = a.exported.module;
  facts.wrappers = a.exported.wrappers;
  facts.argusWrapped = wrappedBy(a, '@getargus/build-tools/next', 'withArgus') || wrappedBy(a, '@getargus/build-tools', 'withArgusNext');
  const obj = a.exported.base;
  if (obj) {
    const str = (name: string): string | undefined => {
      const p = objectProperty(obj, name);
      if (!p) return undefined;
      return p.type === 'ObjectProperty' ? (literalString(p.value) ?? 'expression') : 'expression';
    };
    facts.output = str('output');
    facts.distDir = str('distDir');
    const env = objectProperty(obj, 'env');
    if (env?.type === 'ObjectProperty' && unwrapTs(env.value).type === 'ObjectExpression') {
      for (const p of (unwrapTs(env.value) as t.ObjectExpression).properties) if (p.type !== 'SpreadElement') facts.envKeys.push(propertyName(p) ?? '[computed]');
    }
    const ext = objectProperty(obj, 'serverExternalPackages');
    if (ext?.type === 'ObjectProperty' && unwrapTs(ext.value).type === 'ArrayExpression') {
      facts.serverExternalArgus = (unwrapTs(ext.value) as t.ArrayExpression).elements.some((e) => e && literalString(e) === '@getargus/node');
    }
  }
  return facts;
}

/* ------------------------------------------------------------------------- Metro */

export interface MetroConfigFacts {
  file: string | undefined;
  shape: ExportShape | undefined;
  wrappers: string[];
  argusWrapped: boolean;
  refusal: string | undefined;
}

export function metroConfigFacts(appDir: string): MetroConfigFacts {
  const file = METRO_CONFIGS.find((f) => isFile(join(appDir, f)));
  const facts: MetroConfigFacts = { file, shape: undefined, wrappers: [], argusWrapped: false, refusal: undefined };
  if (!file) return facts;
  const a = analyzeConfig(join(appDir, file), readText(join(appDir, file)) ?? '');
  facts.refusal = a.refusal;
  if (!a.exported) return facts;
  facts.shape = a.exported.shape;
  facts.wrappers = a.exported.wrappers;
  facts.argusWrapped = wrappedBy(a, '@getargus/build-tools/metro', 'withArgus') || wrappedBy(a, '@getargus/build-tools', 'withArgusMetro');
  return facts;
}

/* ------------------------------------------------------------------------- Expo app config */

export interface JsonNode {
  /** The parsed JSON as an expression AST: exact offsets for in-place edits. */
  ast: t.ObjectExpression;
  source: string;
}

export function parseJsonAst(source: string): JsonNode | undefined {
  try {
    const ast = parseExpression(source, { sourceType: 'script' });
    if (ast.type !== 'ObjectExpression') return undefined;
    JSON.parse(source);
    return { ast, source };
  } catch {
    return undefined;
  }
}

export interface ExpoConfigFacts {
  appJson: boolean;
  /** `expo.plugins` of app.json (or of a static app.config object), names only. */
  plugins: string[] | undefined;
  /** Props given to `@getargus/expo` in app.json: names only. */
  argusPluginProps: string[];
  dynamicFile: string | undefined;
  /** object: a static export; function: Expo calls it with app.json's config; other: could not tell. */
  dynamicShape: ExportShape | undefined;
  /** A function config that returns `{ ...config, … }` without its own `plugins` key keeps app.json's plugins. */
  dynamicKeepsPlugins: boolean | undefined;
  dynamicAddsArgusPlugin: boolean;
  refusal: string | undefined;
}

export function pluginName(el: t.Node | null): string | undefined {
  if (!el) return undefined;
  const e = unwrapTs(el);
  if (e.type === 'StringLiteral') return e.value;
  if (e.type === 'ArrayExpression' && e.elements[0]) return literalString(e.elements[0]);
  return undefined;
}

/** `expo` object of app.json (`{ "expo": {…} }`, or the bare form Expo also accepts). */
export function expoObject(root: t.ObjectExpression): t.ObjectExpression {
  const expo = objectProperty(root, 'expo');
  return expo?.type === 'ObjectProperty' && expo.value.type === 'ObjectExpression' ? expo.value : root;
}

/** For a function config: does every returned object spread the `config` parameter and leave `plugins` alone? */
export function functionKeepsPlugins(fn: t.Node): boolean | undefined {
  const f = unwrapTs(fn);
  if (f.type !== 'ArrowFunctionExpression' && f.type !== 'FunctionExpression' && f.type !== 'FunctionDeclaration') return undefined;
  const param = f.params[0];
  let configName: string | undefined;
  if (param?.type === 'ObjectPattern') {
    const p = param.properties.find((x): x is t.ObjectProperty => x.type === 'ObjectProperty' && propertyName(x) === 'config');
    configName = p && p.value.type === 'Identifier' ? p.value.name : undefined;
  }
  if (!configName) return undefined;
  const returns: t.Node[] = [];
  if (f.body.type !== 'BlockStatement') returns.push(f.body);
  else {
    const visit = (n: t.Node): void => {
      if (n.type === 'ReturnStatement' && n.argument) returns.push(n.argument);
      if (n.type === 'FunctionDeclaration' || n.type === 'ArrowFunctionExpression' || n.type === 'FunctionExpression') return;
      for (const k of Object.keys(n)) {
        const v = (n as unknown as Record<string, unknown>)[k];
        if (k === 'loc' || !v || typeof v !== 'object') continue;
        if (Array.isArray(v)) v.forEach((c) => c && typeof c === 'object' && typeof (c as t.Node).type === 'string' && visit(c as t.Node));
        else if (typeof (v as t.Node).type === 'string') visit(v as t.Node);
      }
    };
    visit(f.body);
  }
  if (returns.length === 0) return undefined;
  for (const r of returns) {
    const o = unwrapTs(r);
    if (o.type !== 'ObjectExpression') return undefined;
    const spreads = o.properties.some((p) => p.type === 'SpreadElement' && unwrapTs(p.argument).type === 'Identifier' && (unwrapTs(p.argument) as t.Identifier).name === configName);
    if (!spreads) return false;
    if (objectProperty(o, 'plugins')) return false;
  }
  return true;
}

export function expoConfigFacts(appDir: string): ExpoConfigFacts {
  const facts: ExpoConfigFacts = { appJson: false, plugins: undefined, argusPluginProps: [], dynamicFile: undefined, dynamicShape: undefined, dynamicKeepsPlugins: undefined, dynamicAddsArgusPlugin: false, refusal: undefined };
  const appJsonText = readText(join(appDir, 'app.json'));
  if (appJsonText !== undefined) {
    facts.appJson = true;
    const j = parseJsonAst(appJsonText);
    if (!j) facts.refusal = 'app.json is not valid JSON';
    else {
      const expo = expoObject(j.ast);
      const plugins = objectProperty(expo, 'plugins');
      facts.plugins = plugins?.type === 'ObjectProperty' && plugins.value.type === 'ArrayExpression' ? plugins.value.elements.map((e) => pluginName(e) ?? '(unknown)') : plugins ? undefined : [];
      if (plugins?.type === 'ObjectProperty' && plugins.value.type === 'ArrayExpression') {
        for (const el of plugins.value.elements) {
          if (el?.type === 'ArrayExpression' && pluginName(el) === '@getargus/expo' && el.elements[1]?.type === 'ObjectExpression') {
            facts.argusPluginProps = el.elements[1].properties.flatMap((p) => (p.type === 'ObjectProperty' ? [propertyName(p) ?? '?'] : []));
          }
        }
      }
    }
  }
  const dyn = EXPO_DYNAMIC_CONFIGS.find((f) => isFile(join(appDir, f)));
  if (dyn) {
    facts.dynamicFile = dyn;
    const source = readText(join(appDir, dyn)) ?? '';
    const a = analyzeConfig(join(appDir, dyn), source);
    if (!a.exported) facts.refusal = `${dyn}: ${a.refusal}`;
    else {
      facts.dynamicShape = a.exported.shape;
      let fn: t.Node | undefined = a.exported.node;
      if (a.exported.shape === 'identifier' && a.parsed) fn = localDeclarations(a.parsed.program).get((unwrapTs(a.exported.node) as t.Identifier).name);
      if (a.exported.shape === 'function' || a.exported.shape === 'function-declaration' || (fn && unwrapTs(fn).type !== 'Identifier' && a.exported.shape === 'identifier')) {
        facts.dynamicKeepsPlugins = fn ? functionKeepsPlugins(fn) : undefined;
      }
      if (a.exported.shape === 'object' && a.exported.base) {
        const expo = expoObject(a.exported.base);
        const plugins = objectProperty(expo, 'plugins');
        if (plugins?.type === 'ObjectProperty' && plugins.value.type === 'ArrayExpression') facts.plugins = [...(facts.plugins ?? []), ...plugins.value.elements.map((e) => pluginName(e) ?? '(unknown)')];
      }
      // The plugin's name appears as a string in the code (SNK adds it when app.json lacks it).
      if (a.parsed) walk(a.parsed.program, (n) => {
        if (n.type === 'StringLiteral' && n.value === '@getargus/expo') facts.dynamicAddsArgusPlugin = true;
      });
    }
  }
  return facts;
}
