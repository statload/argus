/**
 * tRPC discovery: the root router an adapter serves, every procedure under it with its full
 * path and type, and whether Argus sees procedure errors (adapter `onError` /
 * `createTrpcMiddleware`). Routers are followed across files through imports; a property whose
 * value cannot be followed is listed as undetermined, never guessed.
 */
import { lineOf, memberPath, objectProperty, propertyName, unwrapTs, walk, type t } from './ast';
import type { ModuleGraph } from './graph';

export interface Procedure {
  path: string;
  type: 'query' | 'mutation' | 'subscription';
  file: string;
  line: number;
}

export interface TrpcAdapter {
  file: string;
  line: number;
  fn: string;
  router: string | undefined;
  /** What the adapter's `onError` is: Argus' `createTrpcOnError()`, something else, or none. */
  onError: 'argus' | 'other' | 'absent' | 'undetermined';
}

export interface TrpcReport {
  instances: { file: string; line: number }[];
  adapters: TrpcAdapter[];
  roots: { file: string; line: number; name: string; inferred: boolean }[];
  procedures: Procedure[];
  undetermined: { path: string; file: string; line: number; reason: string }[];
  argusMiddleware: { file: string; line: number }[];
}

const ADAPTERS = new Set(['fetchRequestHandler', 'createNextApiHandler', 'createHTTPServer', 'createHTTPHandler', 'createExpressMiddleware', 'nodeHTTPRequestHandler', 'createStandaloneServer', 'awsLambdaRequestHandler', 'fastifyRequestHandler']);
const PROCEDURE_KINDS = new Set(['query', 'mutation', 'subscription']);

type Loc = { file: string; node: t.Node };

export function discoverTrpc(graph: ModuleGraph, files: Iterable<string>): TrpcReport | undefined {
  const report: TrpcReport = { instances: [], adapters: [], roots: [], procedures: [], undetermined: [], argusMiddleware: [] };
  const routerCalls: Loc[] = [];
  const referenced = new Set<t.Node>();
  const fileList = [...files];

  const isTrpcCreate = (file: string, node: t.Node): boolean => {
    const n = unwrapTs(node);
    if (n.type !== 'CallExpression') return false;
    let c: t.Node = n.callee;
    for (let i = 0; i < 8; i++) {
      c = unwrapTs(c);
      if (c.type === 'Identifier') return graph.info(file).bindings.get(c.name)?.source === '@trpc/server' && graph.info(file).bindings.get(c.name)?.imported === 'initTRPC';
      if (c.type === 'MemberExpression') c = c.object;
      else if (c.type === 'CallExpression') c = c.callee;
      else return false;
    }
    return false;
  };
  const isInstance = (file: string, name: string): boolean => {
    const def = graph.definition(file, name);
    return !!def && isTrpcCreate(def.file, def.node);
  };
  /** `t.router` / `t.mergeRouters`, directly or through a re-exported alias. */
  const factoryKind = (file: string, callee: t.Node): 'router' | 'merge' | undefined => {
    const p = memberPath(callee);
    if (!p) return undefined;
    if (p.length === 2 && (p[1] === 'router' || p[1] === 'mergeRouters') && isInstance(file, p[0]!)) return p[1] === 'router' ? 'router' : 'merge';
    if (p.length === 1) {
      const b = graph.info(file).bindings.get(p[0]!);
      if (b?.source === '@trpc/server' && b.imported === 'mergeRouters') return 'merge';
      const def = graph.definition(file, p[0]!);
      if (def) {
        const dp = memberPath(def.node);
        if (dp?.length === 2 && (dp[1] === 'router' || dp[1] === 'mergeRouters') && isInstance(def.file, dp[0]!)) return dp[1] === 'router' ? 'router' : 'merge';
      }
    }
    return undefined;
  };

  for (const file of fileList) {
    const info = graph.info(file);
    if (!info.parsed) continue;
    walk(info.parsed.program, (node) => {
      if (node.type !== 'CallExpression') return;
      if (isTrpcCreate(file, node) && memberPath(node.callee)?.at(-1) === 'create') report.instances.push({ file, line: lineOf(node) });
      const callee = memberPath(node.callee);
      if (callee?.length === 1) {
        const b = info.bindings.get(callee[0]!);
        if (b?.source === '@getargus/node/trpc' && b.imported === 'createTrpcMiddleware') report.argusMiddleware.push({ file, line: lineOf(node) });
        if (b && b.source.startsWith('@trpc/server/adapters') && ADAPTERS.has(b.imported)) report.adapters.push(adapterOf(file, node, b.imported));
      }
      if (factoryKind(file, node.callee)) routerCalls.push({ file, node });
      return undefined;
    });
  }
  if (report.instances.length === 0 && report.adapters.length === 0) return undefined;

  function adapterOf(file: string, call: t.CallExpression, fn: string): TrpcAdapter {
    const arg = call.arguments[0] ? unwrapTs(call.arguments[0]) : undefined;
    const out: TrpcAdapter = { file, line: lineOf(call), fn, router: undefined, onError: 'undetermined' };
    if (arg?.type !== 'ObjectExpression') return out;
    const r = objectProperty(arg, 'router');
    if (r?.type === 'ObjectProperty') {
      const v = unwrapTs(r.value);
      if (v.type === 'Identifier') out.router = v.name;
    }
    const e = objectProperty(arg, 'onError');
    if (!e) out.onError = arg.properties.some((p) => p.type === 'SpreadElement') ? 'undetermined' : 'absent';
    else if (e.type === 'ObjectMethod') out.onError = callsArgusOnError(file, e) ? 'argus' : 'other';
    else {
      let v = unwrapTs(e.value);
      let vFile = file;
      if (v.type === 'Identifier') {
        const d = graph.definition(file, v.name);
        if (d) {
          v = unwrapTs(d.node);
          vFile = d.file;
        }
      }
      out.onError = isArgusOnError(vFile, v) || ((v.type === 'ArrowFunctionExpression' || v.type === 'FunctionExpression' || v.type === 'FunctionDeclaration') && callsArgusOnError(vFile, v)) ? 'argus' : 'other';
    }
    return out;
  }

  /** `createTrpcOnError(…)` of @getargus/node/trpc. */
  function isArgusOnError(file: string, node: t.Node): boolean {
    const v = unwrapTs(node);
    const callee = v.type === 'CallExpression' ? memberPath(v.callee) : undefined;
    const b = callee?.length === 1 ? graph.info(file).bindings.get(callee[0]!) : undefined;
    return b?.source === '@getargus/node/trpc' && b.imported === 'createTrpcOnError';
  }

  /**
   * An onError callback of its own that passes its argument on to Argus' handler:
   * `(opts) => { argusOnError(opts); log(opts) }` with `const argusOnError = createTrpcOnError(…)`,
   * or `createTrpcOnError(…)(opts)` inline. A callback that never makes that call is not Argus'.
   */
  function callsArgusOnError(file: string, fn: t.ArrowFunctionExpression | t.FunctionExpression | t.FunctionDeclaration | t.ObjectMethod): boolean {
    const param = fn.params[0];
    if (param?.type !== 'Identifier') return false;
    let found = false;
    walk(fn.body, (n) => {
      if (found) return false;
      if (n.type !== 'CallExpression' || !n.arguments.some((a) => a.type === 'Identifier' && a.name === param.name)) return undefined;
      const callee = unwrapTs(n.callee);
      if (isArgusOnError(file, callee)) found = true;
      else if (callee.type === 'Identifier') {
        const d = graph.definition(file, callee.name);
        if (d && isArgusOnError(d.file, d.node)) found = true;
      }
      return undefined;
    });
    return found;
  }

  const visited = new Set<t.Node>();
  function walkRouter(loc: Loc, prefix: string): void {
    const call = unwrapTs(loc.node) as t.CallExpression;
    if (visited.has(call)) return;
    visited.add(call);
    const kind = factoryKind(loc.file, call.callee);
    if (kind === 'merge') {
      for (const a of call.arguments) visitValue({ file: loc.file, node: a }, prefix, lineOf(a));
      return;
    }
    const obj = call.arguments[0] ? unwrapTs(call.arguments[0]) : undefined;
    if (obj?.type !== 'ObjectExpression') {
      report.undetermined.push({ path: prefix || '(root)', file: loc.file, line: lineOf(call), reason: 'router argument is not an object literal' });
      return;
    }
    walkProperties(loc.file, obj, prefix, 0);
  }

  /** The properties of a router object; `...procedures` spreads an object literal defined elsewhere. */
  function walkProperties(file: string, obj: t.ObjectExpression, prefix: string, depth: number): void {
    const loc = { file };
    for (const p of obj.properties) {
      if (p.type === 'SpreadElement') {
        const arg = unwrapTs(p.argument);
        const def = arg.type === 'Identifier' && depth < 5 ? graph.definition(file, arg.name) : undefined;
        if (def && unwrapTs(def.node).type === 'ObjectExpression') {
          walkProperties(def.file, unwrapTs(def.node) as t.ObjectExpression, prefix, depth + 1);
          continue;
        }
        report.undetermined.push({ path: `${prefix}…`, file, line: lineOf(p), reason: 'spread of something that is not an object literal' });
        continue;
      }
      const key = propertyName(p);
      if (key === undefined) {
        report.undetermined.push({ path: `${prefix}[computed]`, file: loc.file, line: lineOf(p), reason: 'computed router key' });
        continue;
      }
      const path = prefix ? `${prefix}.${key}` : key;
      if (p.type === 'ObjectMethod') {
        report.undetermined.push({ path, file: loc.file, line: lineOf(p), reason: 'method in a router object' });
        continue;
      }
      visitValue({ file: loc.file, node: p.value }, path, lineOf(p));
    }
  }

  function visitValue(loc: Loc, path: string, line: number, depth = 0): void {
    const v = unwrapTs(loc.node);
    if (depth > 10) return;
    if (v.type === 'CallExpression') {
      if (factoryKind(loc.file, v.callee)) {
        referenced.add(v);
        walkRouter({ file: loc.file, node: v }, path);
        return;
      }
      const callee = unwrapTs(v.callee);
      if (callee.type === 'MemberExpression' && !callee.computed && callee.property.type === 'Identifier' && PROCEDURE_KINDS.has(callee.property.name)) {
        report.procedures.push({ path, type: callee.property.name as Procedure['type'], file: loc.file, line: lineOf(v) });
        return;
      }
    }
    if (v.type === 'Identifier') {
      const def = graph.definition(loc.file, v.name);
      if (def) {
        referenced.add(unwrapTs(def.node));
        visitValue({ file: def.file, node: def.node }, path, lineOf(def.node), depth + 1);
        return;
      }
      report.undetermined.push({ path, file: loc.file, line, reason: `${v.name} could not be followed to its definition` });
      return;
    }
    report.undetermined.push({ path, file: loc.file, line, reason: `value is a ${v.type}, not a router or a procedure` });
  }

  // Roots: what the adapters serve; without an adapter, routers nobody else references.
  for (const a of report.adapters) {
    if (!a.router) continue;
    const def = graph.definition(a.file, a.router);
    if (def && unwrapTs(def.node).type === 'CallExpression' && factoryKind(def.file, (unwrapTs(def.node) as t.CallExpression).callee)) {
      if (!report.roots.some((r) => r.file === def.file && r.name === def.name)) {
        report.roots.push({ file: def.file, line: lineOf(def.node), name: def.name, inferred: false });
        walkRouter({ file: def.file, node: def.node }, '');
      }
    }
  }
  if (report.roots.length === 0) {
    // Mark what other routers reference, then take the rest as roots.
    for (const r of routerCalls) walkRouterRefsOnly(r);
    for (const r of routerCalls) {
      if (referenced.has(unwrapTs(r.node))) continue;
      report.roots.push({ file: r.file, line: lineOf(r.node), name: nameOf(r), inferred: true });
      walkRouter(r, '');
    }
  }
  report.procedures.sort((a, b) => a.path.localeCompare(b.path));
  return report;

  function walkRouterRefsOnly(r: Loc): void {
    const call = unwrapTs(r.node) as t.CallExpression;
    const obj = call.arguments[0] ? unwrapTs(call.arguments[0]) : undefined;
    const values: t.Node[] = obj?.type === 'ObjectExpression' ? obj.properties.flatMap((p) => (p.type === 'ObjectProperty' ? [p.value] : [])) : call.arguments;
    for (const v of values) {
      const u = unwrapTs(v);
      if (u.type === 'Identifier') {
        const def = graph.definition(r.file, u.name);
        if (def) referenced.add(unwrapTs(def.node));
      } else if (u.type === 'CallExpression') referenced.add(u);
    }
  }
  function nameOf(r: Loc): string {
    const info = graph.info(r.file);
    let name = '(anonymous router)';
    if (!info.parsed) return name;
    walk(info.parsed.program, (n) => {
      if (n.type === 'VariableDeclarator' && n.init && unwrapTs(n.init) === unwrapTs(r.node) && n.id.type === 'Identifier') name = n.id.name;
    });
    return name;
  }
}
