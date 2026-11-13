/**
 * The module graph discovery reasons over: which files an entry point loads (static imports,
 * `require`, literal `import()`), where a binding is defined across files, and where Argus is
 * initialised. Only files of the workspace are read; packages from node_modules are names.
 */
import { envName, exportsOf, importsOf, lineOf, literalString, memberPath, objectProperty, parseFile, placementOf, topLevelDeclarations, unwrapTs, walk, type ImportRecord, type Parsed, type Placement, type t } from './ast';
import { Resolver } from './resolve';

/** The SDK functions that start an Argus client, by module. */
export const ARGUS_INIT: Record<string, { fn: string[]; runtime: 'node' | 'edge' | 'browser' | 'react-native' }> = {
  '@getargus/node': { fn: ['init'], runtime: 'node' },
  '@getargus/node/compat': { fn: ['init'], runtime: 'node' },
  '@getargus/node/next': { fn: ['register'], runtime: 'node' },
  '@getargus/node/next-edge': { fn: ['register'], runtime: 'edge' },
  '@getargus/browser': { fn: ['init'], runtime: 'browser' },
  '@getargus/browser/next': { fn: ['initClient'], runtime: 'browser' },
  '@getargus/react-native': { fn: ['init'], runtime: 'react-native' },
};

export type ValueSource =
  | { kind: 'absent' }
  | { kind: 'literal'; value: string }
  | { kind: 'env'; names: string[] }
  | { kind: 'expression'; envNames: string[]; text?: string };

export interface InitSite {
  file: string;
  line: number;
  module: string;
  fn: string;
  runtime: 'node' | 'edge' | 'browser' | 'react-native';
  placement: Placement;
  options: Record<'dsn' | 'release' | 'environment' | 'artifactSetId', ValueSource> | undefined;
}

export interface ResolvedImport extends ImportRecord {
  target: ReturnType<Resolver['resolve']>;
}

export interface FileInfo {
  file: string;
  parsed: Parsed | undefined;
  parseError: string | undefined;
  imports: ResolvedImport[];
  initSites: InitSite[];
  /** Local names bound to each imported module (for call matching). */
  bindings: Map<string, { source: string; imported: string }>;
  /** Every binding of a name with its line: `const { register } = await import(…)` may appear twice in one file. */
  bindingLines: Map<string, { source: string; imported: string; line: number; static: boolean }[]>;
  /** `process.env.X` read anywhere in the file. */
  envRefs: { name: string; line: number }[];
  /** The file starts with a `'use client'` directive. */
  useClient: boolean;
}

function collectEnv(node: t.Node): string[] {
  const out = new Set<string>();
  walk(node, (n) => {
    const e = envName(n);
    if (e) out.add(e);
  });
  return [...out];
}

export function valueSource(node: t.Node | undefined, decls: Map<string, t.Node>, depth = 0, source?: string): ValueSource {
  if (!node) return { kind: 'absent' };
  const n = unwrapTs(node);
  const lit = literalString(n);
  if (lit !== undefined) return { kind: 'literal', value: lit };
  const env = envName(n);
  if (env) return { kind: 'env', names: [env] };
  if (n.type === 'Identifier' && n.name === 'undefined') return { kind: 'absent' };
  if (n.type === 'Identifier' && depth < 3) {
    const d = decls.get(n.name);
    if (d && d.type !== 'FunctionDeclaration' && d.type !== 'ClassDeclaration') return valueSource(d, decls, depth + 1, source);
  }
  if (n.type === 'LogicalExpression' || n.type === 'ConditionalExpression') {
    const parts = n.type === 'LogicalExpression' ? [n.left, n.right] : [n.consequent, n.alternate];
    const srcs = parts.map((p) => valueSource(p, decls, depth + 1, source));
    if (srcs.every((s) => s.kind === 'env' || s.kind === 'absent' || s.kind === 'literal') && srcs.some((s) => s.kind === 'env')) {
      return { kind: 'env', names: srcs.flatMap((s) => (s.kind === 'env' ? s.names : [])) };
    }
  }
  const names = collectEnv(n);
  if (n.type === 'Identifier' && depth < 3) {
    const d = decls.get(n.name);
    if (d) names.push(...collectEnv(d));
  }
  const text = source && n.start != null && n.end != null ? source.slice(n.start, n.end).replace(/\s+/g, ' ') : undefined;
  return { kind: 'expression', envNames: [...new Set(names)], ...(text ? { text: text.length > 60 ? `${text.slice(0, 57)}…` : text } : {}) };
}

export class ModuleGraph {
  private readonly files = new Map<string, FileInfo>();

  constructor(readonly resolver: Resolver) {}

  info(file: string): FileInfo {
    const cached = this.files.get(file);
    if (cached) return cached;
    const result = parseFile(file);
    const info: FileInfo = { file, parsed: undefined, parseError: undefined, imports: [], initSites: [], bindings: new Map(), bindingLines: new Map(), envRefs: [], useClient: false };
    this.files.set(file, info);
    if (!result) {
      info.parseError = 'cannot be read';
      return info;
    }
    if (!result.ok) {
      info.parseError = result.error;
      return info;
    }
    info.parsed = result.parsed;
    const imports = importsOf(result.parsed.program);
    info.imports = imports.map((i) => ({ ...i, target: this.resolver.resolve(file, i.source) }));
    for (const i of imports) {
      if (i.kind === 'reexport') continue;
      for (const n of i.names) {
        const b = { source: i.source, imported: n.imported };
        // A static import wins for file-wide lookups; local (dynamic / require) ones only fill gaps.
        if (i.kind === 'import' || !info.bindings.has(n.local)) info.bindings.set(n.local, b);
        const list = info.bindingLines.get(n.local) ?? [];
        list.push({ ...b, line: i.line, static: i.kind === 'import' });
        info.bindingLines.set(n.local, list);
      }
    }
    info.initSites = this.findInitSites(info);
    info.useClient = result.parsed.program.directives.some((d) => d.value.value === 'use client');
    walk(result.parsed.program, (n) => {
      const e = envName(n);
      if (e) info.envRefs.push({ name: e, line: lineOf(n) });
    });
    return info;
  }

  private findInitSites(info: FileInfo): InitSite[] {
    const program = info.parsed!.program;
    const decls = topLevelDeclarations(program);
    const sites: InitSite[] = [];
    walk(program, (node, ancestors) => {
      if (node.type !== 'CallExpression') return;
      const callee = memberPath(node.callee);
      let module: string | undefined;
      let fn: string | undefined;
      if (callee?.length === 1) {
        // The binding in effect at this call: the nearest one declared above it (no full scope analysis).
        const list = info.bindingLines.get(callee[0]!) ?? [];
        const line = lineOf(node);
        const b = list.filter((x) => !x.static && x.line <= line).sort((x, y) => y.line - x.line)[0] ?? list.find((x) => x.static);
        if (b && ARGUS_INIT[b.source]?.fn.includes(b.imported)) [module, fn] = [b.source, b.imported];
      } else if (callee?.length === 2) {
        const b = info.bindings.get(callee[0]!);
        if (b && (b.imported === '*' || b.imported === 'default') && ARGUS_INIT[b.source]?.fn.includes(callee[1]!)) [module, fn] = [b.source, callee[1]!];
      } else if (node.callee.type === 'MemberExpression' && !node.callee.computed && node.callee.property.type === 'Identifier') {
        // (await import('@getargus/node/next')).register(…)
        let obj = unwrapTs(node.callee.object);
        if (obj.type === 'AwaitExpression' && obj.argument) obj = unwrapTs(obj.argument);
        const src = obj.type === 'CallExpression' && obj.callee.type === 'Import' ? literalString(obj.arguments[0]) : undefined;
        if (src && ARGUS_INIT[src]?.fn.includes(node.callee.property.name)) [module, fn] = [src, node.callee.property.name];
      }
      if (!module || !fn) return;
      const arg = node.arguments[0] ? unwrapTs(node.arguments[0]) : undefined;
      const obj = arg?.type === 'ObjectExpression' ? arg : arg?.type === 'Identifier' && decls.get(arg.name)?.type === 'ObjectExpression' ? (decls.get(arg.name) as t.ObjectExpression) : undefined;
      const opt = (name: string): ValueSource => {
        if (!obj) return arg ? { kind: 'expression', envNames: [] } : { kind: 'absent' };
        if (obj.properties.some((p) => p.type === 'SpreadElement') && !objectProperty(obj, name)) return { kind: 'expression', envNames: [] };
        const p = objectProperty(obj, name);
        if (!p) return { kind: 'absent' };
        if (p.type === 'ObjectMethod') return { kind: 'expression', envNames: [] };
        return valueSource(p.value as t.Node, decls, 0, info.parsed!.source);
      };
      sites.push({
        file: info.file,
        line: lineOf(node),
        module,
        fn,
        runtime: ARGUS_INIT[module]!.runtime,
        placement: placementOf(ancestors),
        options: { dsn: opt('dsn'), release: opt('release'), environment: opt('environment'), artifactSetId: opt('artifactSetId') },
      });
    });
    return sites;
  }

  /** Every file reachable from any of `starts` (one breadth-first pass). */
  closure(starts: Iterable<string>): Set<string> {
    const seen = new Set<string>(starts);
    const queue = [...seen];
    while (queue.length > 0) {
      const file = queue.pop()!;
      for (const imp of this.info(file).imports) {
        if (imp.typeOnly || imp.target.kind !== 'file' || seen.has(imp.target.file)) continue;
        seen.add(imp.target.file);
        queue.push(imp.target.file);
      }
    }
    return seen;
  }

  /** Files reachable from `entry` (entry first, breadth first) with the import chain to each. */
  reach(entry: string, opts: { dynamic?: boolean } = {}): Map<string, string[]> {
    const chains = new Map<string, string[]>([[entry, [entry]]]);
    const queue = [entry];
    while (queue.length > 0) {
      const file = queue.shift()!;
      for (const imp of this.info(file).imports) {
        if (imp.typeOnly || imp.target.kind !== 'file') continue;
        if (imp.kind === 'dynamic' && opts.dynamic === false) continue;
        if (chains.has(imp.target.file)) continue;
        chains.set(imp.target.file, [...chains.get(file)!, imp.target.file]);
        queue.push(imp.target.file);
      }
    }
    return chains;
  }

  private readonly declCache = new Map<string, Map<string, t.Node>>();
  private readonly exportCache = new Map<string, ReturnType<typeof exportsOf>>();

  /** Top-level declarations of a file, by name. */
  declarations(file: string): Map<string, t.Node> {
    let d = this.declCache.get(file);
    if (!d) {
      const parsed = this.info(file).parsed;
      d = parsed ? topLevelDeclarations(parsed.program) : new Map();
      this.declCache.set(file, d);
    }
    return d;
  }

  /** The declaration behind `name` as seen from `file`: a local declaration, or an import followed to its export. */
  definition(file: string, name: string, depth = 0): { file: string; node: t.Node; name: string } | undefined {
    const key = `${file}\0${name}`;
    if (this.definitionMemo.has(key)) return this.definitionMemo.get(key);
    this.definitionMemo.set(key, undefined);
    const hit = this.definitionUncached(file, name, depth);
    this.definitionMemo.set(key, hit);
    return hit;
  }

  private readonly definitionMemo = new Map<string, { file: string; node: t.Node; name: string } | undefined>();

  private definitionUncached(file: string, name: string, depth: number): { file: string; node: t.Node; name: string } | undefined {
    if (depth > 12) return undefined;
    const info = this.info(file);
    if (!info.parsed) return undefined;
    const local = this.declarations(file).get(name);
    if (local) return { file, node: local, name };
    const b = info.bindings.get(name);
    if (!b) return undefined;
    const imp = info.imports.find((i) => i.source === b.source && i.target.kind === 'file');
    if (!imp || imp.target.kind !== 'file') return undefined;
    return this.exported(imp.target.file, b.imported, depth + 1);
  }

  /** The declaration a module exports under `exportName` (following re-exports and `export *`). */
  exported(file: string, exportName: string, depth = 0): { file: string; node: t.Node; name: string } | undefined {
    // Memoised, and cycle-safe: barrels of `export *` would otherwise be walked exponentially.
    const key = `${file}\0${exportName}`;
    if (this.exportedMemo.has(key)) return this.exportedMemo.get(key);
    this.exportedMemo.set(key, undefined);
    const hit = this.exportedUncached(file, exportName, depth);
    this.exportedMemo.set(key, hit);
    return hit;
  }

  private readonly exportedMemo = new Map<string, { file: string; node: t.Node; name: string } | undefined>();

  private exportedUncached(file: string, exportName: string, depth: number): { file: string; node: t.Node; name: string } | undefined {
    if (depth > 12) return undefined;
    const info = this.info(file);
    if (!info.parsed) return undefined;
    let ex = this.exportCache.get(file);
    if (!ex) this.exportCache.set(file, (ex = exportsOf(info.parsed.program)));
    const { names, stars } = ex;
    const target = names.get(exportName);
    if (target?.kind === 'local') return this.definition(file, target.local, depth + 1) ?? (target.node ? { file, node: target.node, name: target.local } : undefined);
    if (target?.kind === 'default-expression') return { file, node: target.node, name: exportName };
    if (target?.kind === 'reexport') {
      const r = this.resolver.resolve(file, target.source);
      return r.kind === 'file' ? this.exported(r.file, target.imported, depth + 1) : undefined;
    }
    for (const s of stars) {
      const r = this.resolver.resolve(file, s);
      if (r.kind !== 'file') continue;
      const hit = this.exported(r.file, exportName, depth + 1);
      if (hit) return hit;
    }
    return undefined;
  }
}
