/**
 * BullMQ discovery: queues, workers (also those built through a project's own factory function,
 * one level deep), job schedulers / repeatable jobs, and whether each worker reports to Argus
 * (`instrumentWorker` / `wrapProcessor` from `@getargus/node/bullmq`).
 */
import { lineOf, literalString, memberPath, objectProperty, unwrapTs, walk, type t } from './ast';
import type { ModuleGraph } from './graph';

export interface QueueRef {
  /** The queue name when the source states it; undefined = could not determine. */
  name: string | undefined;
  nameExpression: string | undefined;
  file: string;
  line: number;
}

export interface WorkerRef extends QueueRef {
  /** Built by a factory (`createWorker(...)`) rather than `new Worker` at this place. */
  via: string | undefined;
  instrumentWorker: boolean;
  wrapProcessor: boolean;
}

export interface BullmqReport {
  queues: QueueRef[];
  workers: WorkerRef[];
  schedulers: { kind: 'upsertJobScheduler' | 'repeat'; id: string | undefined; file: string; line: number }[];
  producersWithTrace: number;
  /** `instrumentBullmq(bullmq)`: every worker of the process reports, whatever builds it. */
  processWide?: { file: string; line: number } | undefined;
  factories: { file: string; name: string; line: number; instrumented: boolean }[];
}

const ARGUS_BULLMQ = '@getargus/node/bullmq';

export function discoverBullmq(graph: ModuleGraph, files: Iterable<string>): BullmqReport | undefined {
  const report: BullmqReport = { queues: [], workers: [], schedulers: [], producersWithTrace: 0, factories: [] };
  const list = [...files];
  const binding = (file: string, local: string): { source: string; imported: string } | undefined => graph.info(file).bindings.get(local);
  const isBull = (file: string, callee: t.Node, cls: string): boolean => {
    const p = memberPath(callee);
    if (p?.length === 1) {
      const b = binding(file, p[0]!);
      return b?.source === 'bullmq' && b.imported === cls;
    }
    if (p?.length === 2) {
      const b = binding(file, p[0]!);
      return b?.source === 'bullmq' && (b.imported === '*' || b.imported === 'default') && p[1] === cls;
    }
    return false;
  };
  const isArgus = (file: string, node: t.Node | undefined, fn: string): boolean => {
    if (!node) return false;
    const n = unwrapTs(node);
    if (n.type !== 'CallExpression') return false;
    const p = memberPath(n.callee);
    const b = p?.length === 1 ? binding(file, p[0]!) : undefined;
    return b?.source === ARGUS_BULLMQ && b.imported === fn;
  };
  const nameOf = (file: string, node: t.Node | undefined): { name: string | undefined; expr: string | undefined } => {
    if (!node) return { name: undefined, expr: undefined };
    const n = unwrapTs(node);
    const lit = literalString(n);
    if (lit !== undefined) return { name: lit, expr: undefined };
    if (n.type === 'Identifier' || n.type === 'MemberExpression') {
      const p = memberPath(n);
      if (p?.length === 1) {
        const def = graph.definition(file, p[0]!);
        const v = def ? literalString(def.node) : undefined;
        if (v !== undefined) return { name: v, expr: undefined };
      } else if (p && p.length === 2) {
        const def = graph.definition(file, p[0]!);
        const obj = def ? unwrapTs(def.node) : undefined;
        if (obj?.type === 'ObjectExpression') {
          const prop = objectProperty(obj, p[1]!);
          const v = prop?.type === 'ObjectProperty' ? literalString(prop.value) : undefined;
          if (v !== undefined) return { name: v, expr: undefined };
        }
      }
    }
    const info = graph.info(file);
    const expr = info.parsed && n.start != null && n.end != null ? info.parsed.source.slice(n.start, n.end) : undefined;
    return { name: undefined, expr: expr && expr.length > 80 ? `${expr.slice(0, 77)}…` : expr };
  };
  /** instrumentWorker(<id>) anywhere in the file, for a worker bound to `id`. */
  const instrumentedIds = (file: string): Set<string> => {
    const out = new Set<string>();
    const info = graph.info(file);
    if (!info.parsed) return out;
    walk(info.parsed.program, (n) => {
      if (n.type === 'CallExpression' && isArgus(file, n, 'instrumentWorker')) {
        const a = n.arguments[0] ? unwrapTs(n.arguments[0]) : undefined;
        const p = a ? memberPath(a) : undefined;
        if (p) out.add(p.join('.'));
      }
    });
    return out;
  };

  // Pass 1: direct `new Worker`, queues, schedulers; and factory functions (`new Worker(param, …)`).
  const factories = new Map<string, { file: string; name: string; line: number; nameIndex: number; procIndex: number; instrumented: boolean; wrapped: boolean }>();
  for (const file of list) {
    const info = graph.info(file);
    if (!info.parsed) continue;
    if (![...info.bindings.values()].some((b) => b.source === 'bullmq')) {
      // Scheduler / producer calls need no bullmq import in this file (the queue comes from elsewhere).
      walk(info.parsed.program, (n) => {
        if (n.type === 'CallExpression') schedulerOf(file, n, false);
      });
      continue;
    }
    const ids = instrumentedIds(file);
    walk(info.parsed.program, (n, ancestors) => {
      if (n.type === 'CallExpression') schedulerOf(file, n, true);
      if (n.type !== 'NewExpression') return;
      if (isBull(file, n.callee, 'Queue')) {
        const q = nameOf(file, n.arguments[0]);
        report.queues.push({ name: q.name, nameExpression: q.expr, file, line: lineOf(n) });
      }
      if (!isBull(file, n.callee, 'Worker')) return;
      const fn = [...ancestors].reverse().find((a): a is t.FunctionDeclaration | t.ArrowFunctionExpression | t.FunctionExpression => a.type === 'FunctionDeclaration' || a.type === 'ArrowFunctionExpression' || a.type === 'FunctionExpression');
      const first = n.arguments[0] ? unwrapTs(n.arguments[0]) : undefined;
      const paramIndex = fn && first?.type === 'Identifier' ? fn.params.findIndex((p) => p.type === 'Identifier' && p.name === first.name) : -1;
      const parent = ancestors[ancestors.length - 1];
      const boundTo = parent?.type === 'VariableDeclarator' && parent.id.type === 'Identifier' ? parent.id.name : parent?.type === 'AssignmentExpression' ? memberPath(parent.left)?.join('.') : undefined;
      const instrumented = (boundTo !== undefined && ids.has(boundTo)) || (parent?.type === 'CallExpression' && isArgus(file, parent, 'instrumentWorker'));
      const wrapped = isArgus(file, n.arguments[1], 'wrapProcessor');
      if (fn && paramIndex !== -1) {
        const fname = fn.type === 'FunctionDeclaration' && fn.id ? fn.id.name : nameOfFunction(ancestors, fn);
        if (fname) {
          const procParam = n.arguments[1] ? unwrapTs(n.arguments[1]) : undefined;
          const procIndex = procParam?.type === 'Identifier' ? fn.params.findIndex((p) => p.type === 'Identifier' && p.name === procParam.name) : -1;
          factories.set(`${file}#${fname}`, { file, name: fname, line: lineOf(n), nameIndex: paramIndex, procIndex, instrumented: instrumented || returnsInstrumented(fn, file), wrapped });
          return;
        }
      }
      const q = nameOf(file, n.arguments[0]);
      report.workers.push({ name: q.name, nameExpression: q.expr, file, line: lineOf(n), via: undefined, instrumentWorker: instrumented, wrapProcessor: wrapped });
    });
  }

  // Pass 2: calls of the factories, resolved through imports.
  if (factories.size > 0) {
    for (const file of list) {
      const info = graph.info(file);
      if (!info.parsed) continue;
      const ids = instrumentedIds(file);
      walk(info.parsed.program, (n, ancestors) => {
        if (n.type !== 'CallExpression') return;
        const p = memberPath(n.callee);
        if (p?.length !== 1) return;
        const def = graph.definition(file, p[0]!);
        const f = def ? factories.get(`${def.file}#${def.name}`) : undefined;
        if (!f) return;
        const parent = ancestors[ancestors.length - 1];
        const boundTo = parent?.type === 'VariableDeclarator' && parent.id.type === 'Identifier' ? parent.id.name : undefined;
        const q = nameOf(file, n.arguments[f.nameIndex]);
        report.workers.push({
          name: q.name,
          nameExpression: q.expr,
          file,
          line: lineOf(n),
          via: f.name,
          instrumentWorker: f.instrumented || (boundTo !== undefined && ids.has(boundTo)) || (parent?.type === 'CallExpression' && isArgus(file, parent, 'instrumentWorker')),
          wrapProcessor: f.wrapped || (f.procIndex !== -1 && isArgus(file, n.arguments[f.procIndex], 'wrapProcessor')),
        });
      });
    }
  }
  // `instrumentBullmq(bullmq)` patches the Worker class: processor boundary and events of every
  // worker, those of factories included.
  for (const file of list) {
    const info = graph.info(file);
    if (!info.parsed || report.processWide) continue;
    walk(info.parsed.program, (n) => {
      if (!report.processWide && n.type === 'CallExpression' && isArgus(file, n, 'instrumentBullmq')) report.processWide = { file, line: lineOf(n) };
    });
  }
  if (report.processWide) {
    for (const w of report.workers) w.instrumentWorker = w.wrapProcessor = true;
    for (const f of factories.values()) f.instrumented = f.wrapped = true;
  }
  report.factories = [...factories.values()].map((f) => ({ file: f.file, name: f.name, line: f.line, instrumented: f.instrumented }));
  if (report.queues.length + report.workers.length + report.schedulers.length + report.factories.length === 0) return undefined;
  return report;

  /** `repeat` options are only taken as BullMQ's in a file that imports bullmq; upsertJobScheduler is BullMQ's own name. */
  function schedulerOf(file: string, n: t.CallExpression, importsBullmq: boolean): void {
    const callee = unwrapTs(n.callee);
    if (callee.type !== 'MemberExpression' || callee.computed || callee.property.type !== 'Identifier') return;
    const method = callee.property.name;
    if (method === 'upsertJobScheduler') {
      report.schedulers.push({ kind: 'upsertJobScheduler', id: nameOf(file, n.arguments[0]).name, file, line: lineOf(n) });
    } else if (method === 'add' && n.arguments.length >= 3) {
      const opts = unwrapTs(n.arguments[2]!);
      const optsObj = opts.type === 'ObjectExpression' ? opts : opts.type === 'CallExpression' && isArgus(file, opts, 'withJobTrace') && opts.arguments[0]?.type === 'ObjectExpression' ? opts.arguments[0] : undefined;
      if (opts.type === 'CallExpression' && isArgus(file, opts, 'withJobTrace')) report.producersWithTrace++;
      if (importsBullmq && optsObj && objectProperty(optsObj, 'repeat')) report.schedulers.push({ kind: 'repeat', id: nameOf(file, n.arguments[0]).name, file, line: lineOf(n) });
    }
  }

  function returnsInstrumented(fn: t.Function, file: string): boolean {
    let found = false;
    walk(fn.body, (n) => {
      if (n.type === 'CallExpression' && isArgus(file, n, 'instrumentWorker')) found = true;
    });
    return found;
  }
}

function nameOfFunction(ancestors: t.Node[], fn: t.Node): string | undefined {
  const i = ancestors.indexOf(fn);
  const parent = i > 0 ? ancestors[i - 1] : undefined;
  return parent?.type === 'VariableDeclarator' && parent.id.type === 'Identifier' ? parent.id.name : undefined;
}
