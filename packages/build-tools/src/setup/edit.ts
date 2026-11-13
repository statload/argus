/**
 * Source edits for `argus-build setup`. Each one parses the file, finds the exact node it changes
 * and splices text at that node's offsets, so the rest of the file (comments, formatting) stays
 * byte for byte. Any shape it does not recognise is refused with the reason and the manual step.
 */
import { lineOf, literalString, memberPath, objectProperty, parseSource, unwrapTs, walk, type t } from './ast';
import { analyzeConfig, expoObject, parseJsonAst, pluginName, wrappedBy } from './configs';

export interface Splice {
  start: number;
  end: number;
  text: string;
}

export function applySplices(source: string, splices: Splice[]): string {
  let out = source;
  for (const s of [...splices].sort((a, b) => b.start - a.start)) out = out.slice(0, s.start) + s.text + out.slice(s.end);
  return out;
}

export type EditResult = { kind: 'edit'; content: string } | { kind: 'unchanged'; why: string } | { kind: 'refused'; why: string; manual: string };

const indentAt = (source: string, offset: number): string => {
  const lineStart = source.lastIndexOf('\n', offset - 1) + 1;
  return /^[ \t]*/.exec(source.slice(lineStart))![0];
};

/** Where a new import goes: after the last top-level import / require declaration, else before the first statement. */
function importSplice(program: t.Program, source: string, line: string, module: 'esm' | 'cjs'): Splice {
  let last: t.Node | undefined;
  for (const s of program.body) {
    if (module === 'esm' && s.type === 'ImportDeclaration') last = s;
    if (module === 'cjs' && s.type === 'VariableDeclaration' && s.declarations.some((d) => d.init && unwrapTs(d.init).type === 'CallExpression' && memberPath((unwrapTs(d.init) as t.CallExpression).callee)?.join('.') === 'require')) last = s;
  }
  if (last) return { start: last.end!, end: last.end!, text: `\n${line}` };
  const first = program.body[0];
  if (!first) return { start: source.length, end: source.length, text: `${source.length && !source.endsWith('\n') ? '\n' : ''}${line}\n` };
  return { start: first.start!, end: first.start!, text: `${line}\n\n` };
}

const importLine = (module: 'esm' | 'cjs', names: string[], from: string): string =>
  module === 'esm' ? `import { ${names.join(', ')} } from '${from}';` : `const { ${names.join(', ')} } = require('${from}');`;

/** A top-level binding with this name already exists (an import would shadow or collide). */
function bound(program: t.Program, name: string): boolean {
  let hit = false;
  walk(program, (n) => {
    if (hit) return false;
    if ((n.type === 'ImportSpecifier' || n.type === 'ImportDefaultSpecifier' || n.type === 'ImportNamespaceSpecifier') && n.local.name === name) hit = true;
    if (n.type === 'VariableDeclarator' && n.id.type === 'Identifier' && n.id.name === name) hit = true;
    if (n.type === 'VariableDeclarator' && n.id.type === 'ObjectPattern' && n.id.properties.some((p) => p.type === 'ObjectProperty' && p.value.type === 'Identifier' && p.value.name === name)) hit = true;
    if ((n.type === 'FunctionDeclaration' || n.type === 'ClassDeclaration') && n.id?.name === name) hit = true;
    return undefined;
  });
  return hit;
}

/** Ensures `names` are imported from `from`; returns the splices (none when already imported). */
export function ensureImport(program: t.Program, source: string, names: string[], from: string, module: 'esm' | 'cjs'): { splices: Splice[]; conflict?: string } {
  const have = new Set<string>();
  for (const s of program.body) {
    if (s.type === 'ImportDeclaration' && s.source.value === from) for (const sp of s.specifiers) if (sp.type === 'ImportSpecifier') have.add(sp.local.name);
    if (s.type === 'VariableDeclaration')
      for (const d of s.declarations) {
        const init = d.init ? unwrapTs(d.init) : undefined;
        if (init?.type === 'CallExpression' && memberPath(init.callee)?.join('.') === 'require' && literalString(init.arguments[0]) === from && d.id.type === 'ObjectPattern') {
          for (const p of d.id.properties) if (p.type === 'ObjectProperty' && p.value.type === 'Identifier') have.add(p.value.name);
        }
      }
  }
  const missing = names.filter((n) => !have.has(n));
  if (missing.length === 0) return { splices: [] };
  const clash = missing.find((n) => bound(program, n));
  if (clash) return { splices: [], conflict: `the file already declares \`${clash}\`` };
  return { splices: [importSplice(program, source, importLine(module, missing, from), module)] };
}

function moduleOf(file: string, program: t.Program, pkgType: string | undefined): 'esm' | 'cjs' {
  if (/\.(mjs|mts)$/.test(file)) return 'esm';
  if (/\.(cjs|cts)$/.test(file)) return 'cjs';
  if (program.body.some((s) => s.type === 'ImportDeclaration' || s.type === 'ExportDefaultDeclaration' || s.type === 'ExportNamedDeclaration')) return 'esm';
  if (/\.tsx?$/.test(file)) return 'esm';
  return pkgType === 'module' ? 'esm' : 'cjs';
}

/* ----------------------------------------------------------------------------- config wrappers */

/**
 * `export default <E>` / `module.exports = <E>` → `withArgus(<E>)` plus the import. `<E>` may be
 * an object, an identifier, a function or a call chain such as `withA(withB(config))`: withArgus
 * accepts what Next / Metro accept and goes outermost so it sees the final config.
 */
export function wrapConfigExport(file: string, source: string, from: string, opts: { allowFunction: boolean; pkgType?: string | undefined }): EditResult {
  const a = analyzeConfig(file, source);
  const manual = `${from.endsWith('/next') ? "import { withArgus } from '@getargus/build-tools/next';" : "const { withArgus } = require('@getargus/build-tools/metro');"}\n…\nexport default withArgus(<the config you export now>);  // module.exports = withArgus(…) in CommonJS`;
  if (!a.exported || !a.parsed) return { kind: 'refused', why: a.refusal ?? 'its export could not be found', manual };
  if (wrappedBy(a, from, 'withArgus')) return { kind: 'unchanged', why: 'already wrapped with withArgus' };
  if (a.importsOf(from, 'withArgus').length > 0) return { kind: 'refused', why: 'it imports withArgus but does not wrap its export with it', manual };
  if (a.exported.shape === 'function-declaration') return { kind: 'refused', why: '`export default function …` is a declaration, not an expression that can be wrapped', manual };
  if (!opts.allowFunction && (a.exported.shape === 'function' || a.exported.shape === 'other')) return { kind: 'refused', why: `it exports a ${a.exported.shape === 'function' ? 'function' : 'value of a shape this tool does not edit'}; withArgus for Metro takes the config object`, manual };
  const module = a.exported.module;
  const imp = ensureImport(a.parsed.program, source, ['withArgus'], from, module);
  if (imp.conflict) return { kind: 'refused', why: imp.conflict, manual };
  const node = a.exported.node;
  const text = source.slice(node.start!, node.end!);
  return { kind: 'edit', content: applySplices(source, [...imp.splices, { start: node.start!, end: node.end!, text: `withArgus(${text})` }]) };
}

/* ----------------------------------------------------------------------------- entry imports */

/** Puts `import '<spec>';` (or `require('<spec>');`) before the first statement of an entry module. */
export function prependSideEffectImport(file: string, source: string, spec: string, pkgType: string | undefined): EditResult {
  const res = parseSource(file, source);
  if (!res.ok) return { kind: 'refused', why: `it does not parse (${res.error.split('\n')[0]})`, manual: `import '${spec}';  // as the first line` };
  const program = res.parsed.program;
  const module = moduleOf(file, program, pkgType);
  const same = (s: string): boolean => s === spec || s.replace(/\.(m|c)?[jt]sx?$/, '') === spec.replace(/\.(m|c)?[jt]sx?$/, '');
  const first = program.body[0];
  if (first?.type === 'ImportDeclaration' && same(first.source.value)) return { kind: 'unchanged', why: `already imports ${spec} first` };
  if (program.body.some((s) => s.type === 'ImportDeclaration' && same(s.source.value))) return { kind: 'refused', why: `it imports ${spec}, but not as its first import`, manual: `move import '${spec}' to the top` };
  const line = module === 'esm' ? `import '${spec}';` : `require('${spec}');`;
  const at = first ? first.start! : source.length;
  return { kind: 'edit', content: applySplices(source, [{ start: at, end: at, text: `${line}\n${first ? '\n' : ''}` }]) };
}

/** The specifier for `target` as `fromFile` would write it: with `.js` if its relative imports carry extensions. */
export function relativeSpecifier(fromFile: string, target: string, source: string): string {
  const fromDir = fromFile.slice(0, fromFile.lastIndexOf('/'));
  let rel = target.startsWith(`${fromDir}/`) ? `./${target.slice(fromDir.length + 1)}` : relPath(fromDir, target);
  const res = parseSource(fromFile, source);
  const relImports = res.ok ? res.parsed.program.body.flatMap((s) => (s.type === 'ImportDeclaration' && s.source.value.startsWith('.') ? [s.source.value] : [])) : [];
  const targetExt = /\.([cm]?[jt]sx?)$/.exec(target)?.[1] ?? 'js';
  // Follow the file's own convention: `./x.js` (TS ESM emit names), `./x.ts` (Node type stripping) or no extension.
  const withJs = relImports.length > 0 && relImports.every((s) => /\.(m|c)?js$/.test(s));
  const withTs = relImports.length > 0 && relImports.every((s) => /\.(m|c)?tsx?$/.test(s));
  rel = rel.replace(/\.(m|c)?[jt]sx?$/, '');
  return withTs ? `${rel}.${targetExt}` : withJs ? `${rel}.${targetExt.replace('ts', 'js')}` : rel;
}

function relPath(fromDir: string, to: string): string {
  const a = fromDir.split('/');
  const b = to.split('/');
  let i = 0;
  while (i < a.length && a[i] === b[i]) i++;
  const up = a.length - i;
  return `${up === 0 ? './' : '../'.repeat(up)}${b.slice(i).join('/')}`;
}

/* ----------------------------------------------------------------------------- object properties */

/** Adds `text` (a `key: value` source fragment) as the last property of an object literal. */
export function addPropertySplice(source: string, obj: t.ObjectExpression, text: string): Splice {
  const last = obj.properties[obj.properties.length - 1];
  if (!last) {
    const inner = source.slice(obj.start! + 1, obj.end! - 1);
    if (inner.includes('\n')) {
      const indent = `${indentAt(source, obj.start!)}  `;
      return { start: obj.start! + 1, end: obj.end! - 1, text: `\n${indent}${text}\n${indentAt(source, obj.start!)}` };
    }
    return { start: obj.start! + 1, end: obj.end! - 1, text: ` ${text} ` };
  }
  // After the last property, keeping a trailing comma style if the object uses one.
  const after = source.slice(last.end!, obj.end! - 1);
  const trailingComma = /^\s*,/.test(after);
  const multiline = source.slice(obj.start!, obj.end!).includes('\n');
  const indent = indentAt(source, last.start!);
  if (multiline) {
    const insertAt = trailingComma ? last.end! + after.indexOf(',') + 1 : last.end!;
    return { start: insertAt, end: insertAt, text: `${trailingComma ? '' : ','}\n${indent}${text}${trailingComma ? ',' : ''}` };
  }
  return { start: last.end!, end: last.end!, text: `, ${text}` };
}

/* ----------------------------------------------------------------------------- tRPC */

/** Adds `onError: createTrpcOnError()` to the tRPC adapter call at `line` (only when it has no onError). */
export function addTrpcOnError(file: string, source: string, line: number, pkgType: string | undefined): EditResult {
  const manual = "import { createTrpcOnError } from '@getargus/node/trpc';\n…  onError: createTrpcOnError(),   // inside the adapter options; call it from your own onError if you have one";
  const res = parseSource(file, source);
  if (!res.ok) return { kind: 'refused', why: 'it does not parse', manual };
  let call: t.CallExpression | undefined;
  walk(res.parsed.program, (n) => {
    if (!call && n.type === 'CallExpression' && lineOf(n) === line) call = n;
  });
  const opts = call?.arguments[0] ? unwrapTs(call.arguments[0]) : undefined;
  if (!call || opts?.type !== 'ObjectExpression') return { kind: 'refused', why: 'the adapter options are not an object literal', manual };
  if (objectProperty(opts, 'onError')) return { kind: 'refused', why: 'the adapter already has its own onError; Argus does not replace it', manual };
  if (opts.properties.some((p) => p.type === 'SpreadElement')) return { kind: 'refused', why: 'the adapter options spread another object, which may carry an onError', manual };
  const module = moduleOf(file, res.parsed.program, pkgType);
  const imp = ensureImport(res.parsed.program, source, ['createTrpcOnError'], '@getargus/node/trpc', module);
  if (imp.conflict) return { kind: 'refused', why: imp.conflict, manual };
  // tRPC's onError type is generic over the router; the SDK's is structural.
  const ts = /\.tsx?$/.test(file);
  return { kind: 'edit', content: applySplices(source, [...imp.splices, addPropertySplice(source, opts, `onError: createTrpcOnError()${ts ? ' as never' : ''}`)]) };
}

/* ----------------------------------------------------------------------------- Next root layout */

/**
 * Runtime browser DSN: the root layout renders `argusMetaTags()` into `<head>`, so one build runs
 * against whatever ARGUS_BROWSER_DSN the server has. Only the JSX the layout returns is edited.
 */
export function addArgusMetaToLayout(file: string, source: string): EditResult {
  const snippet = "import { argusMetaTags } from '@getargus/node/next';\n…\n<head>\n  {argusMetaTags().map((m) => <meta key={m.name} name={m.name} content={m.content} />)}\n</head>";
  const res = parseSource(file, source);
  if (!res.ok) return { kind: 'refused', why: 'it does not parse', manual: snippet };
  const program = res.parsed.program;
  if (program.body.some((s) => s.type === 'ImportDeclaration' && s.source.value === '@getargus/node/next' && s.specifiers.some((sp) => sp.local.name === 'argusMetaTags'))) return { kind: 'unchanged', why: 'already renders argusMetaTags()' };
  let html: t.JSXElement | undefined;
  let count = 0;
  walk(program, (n) => {
    if (n.type === 'JSXElement' && n.openingElement.name.type === 'JSXIdentifier' && n.openingElement.name.name === 'html') {
      html ??= n;
      count++;
    }
  });
  if (!html || count !== 1) return { kind: 'refused', why: count > 1 ? 'it renders <html> in more than one place' : 'it renders no <html> element', manual: snippet };
  const head = html.children.find((c): c is t.JSXElement => c.type === 'JSXElement' && c.openingElement.name.type === 'JSXIdentifier' && c.openingElement.name.name === 'head');
  const imp = ensureImport(program, source, ['argusMetaTags'], '@getargus/node/next', 'esm');
  if (imp.conflict) return { kind: 'refused', why: imp.conflict, manual: snippet };
  const render = (indent: string): string => `{argusMetaTags().map((m) => (\n${indent}  <meta key={m.name} name={m.name} content={m.content} />\n${indent}))}`;
  let splice: Splice;
  if (head) {
    if (head.openingElement.selfClosing || !head.closingElement) return { kind: 'refused', why: '<head /> is self-closing', manual: snippet };
    const indent = `${indentAt(source, head.start!)}  `;
    splice = { start: head.openingElement.end!, end: head.openingElement.end!, text: `\n${indent}${render(indent)}` };
  } else {
    const indent = `${indentAt(source, html.start!)}  `;
    splice = { start: html.openingElement.end!, end: html.openingElement.end!, text: `\n${indent}<head>\n${indent}  ${render(`${indent}  `)}\n${indent}</head>` };
  }
  return { kind: 'edit', content: applySplices(source, [...imp.splices, splice]) };
}

/* ----------------------------------------------------------------------------- BullMQ */

/**
 * `const w = new Worker(name, processor, opts)` → processor wrapped with wrapProcessor() and
 * `instrumentWorker(w);` after the declaration. A factory `return new Worker(…)` becomes
 * `const worker = new Worker(…); instrumentWorker(worker); return worker;`. Both leave BullMQ's
 * retry semantics unchanged (the SDK re-throws). Anything else is a manual step.
 */
export function instrumentWorkers(file: string, source: string, lines: number[], pkgType: string | undefined): EditResult & { done?: number[]; manualLines?: number[] } {
  const manual = "import { instrumentWorker, wrapProcessor } from '@getargus/node/bullmq';\nconst worker = new Worker(name, wrapProcessor(processor), opts);\ninstrumentWorker(worker);";
  const res = parseSource(file, source);
  if (!res.ok) return { kind: 'refused', why: 'it does not parse', manual };
  const program = res.parsed.program;
  const splices: Splice[] = [];
  const done: number[] = [];
  const left: number[] = [];
  walk(program, (n, ancestors) => {
    if (n.type !== 'NewExpression' || !lines.includes(lineOf(n))) return;
    const parent = ancestors[ancestors.length - 1];
    const stmt = [...ancestors].reverse().find((a) => a.type === 'VariableDeclaration' || a.type === 'ReturnStatement' || a.type === 'ExpressionStatement');
    const proc = n.arguments[1];
    const wrapProc = (): void => {
      if (proc && proc.type !== 'SpreadElement' && proc.type !== 'ArgumentPlaceholder') splices.push({ start: proc.start!, end: proc.end!, text: `wrapProcessor(${source.slice(proc.start!, proc.end!)})` });
    };
    if (parent?.type === 'VariableDeclarator' && parent.id.type === 'Identifier' && stmt?.type === 'VariableDeclaration' && stmt.declarations.length === 1) {
      wrapProc();
      splices.push({ start: stmt.end!, end: stmt.end!, text: `\n${indentAt(source, stmt.start!)}instrumentWorker(${parent.id.name});` });
      done.push(lineOf(n));
    } else if (parent?.type === 'ReturnStatement' && !bound(program, 'worker')) {
      wrapProc();
      const indent = indentAt(source, parent.start!);
      const ctor = applySplices(source.slice(0, n.end!), splices.filter((s) => s.start >= n.start! && s.end <= n.end!)).slice(n.start!);
      for (let i = splices.length - 1; i >= 0; i--) if (splices[i]!.start >= n.start! && splices[i]!.end <= n.end!) splices.splice(i, 1);
      splices.push({ start: parent.start!, end: parent.end!, text: `const worker = ${ctor};\n${indent}instrumentWorker(worker);\n${indent}return worker;` });
      done.push(lineOf(n));
    } else left.push(lineOf(n));
    return undefined;
  });
  if (done.length === 0) return { kind: 'refused', why: 'the workers are not assigned to a variable or returned', manual, manualLines: left };
  const module = moduleOf(file, program, pkgType);
  const imp = ensureImport(program, source, ['instrumentWorker', 'wrapProcessor'], '@getargus/node/bullmq', module);
  if (imp.conflict) return { kind: 'refused', why: imp.conflict, manual };
  return { kind: 'edit', content: applySplices(source, [...imp.splices, ...splices]), done, manualLines: left };
}

/* ----------------------------------------------------------------------------- JSON files */

/** Adds `"@getargus/expo"` to `expo.plugins` of app.json, keeping the file's formatting. */
export function addExpoPlugin(source: string, plugin: string): EditResult {
  const manual = `"plugins": [ …, "${plugin}" ]   // in app.json → expo`;
  const j = parseJsonAst(source);
  if (!j) return { kind: 'refused', why: 'app.json is not valid JSON', manual };
  const expo = expoObject(j.ast);
  const plugins = objectProperty(expo, 'plugins');
  if (plugins && (plugins.type !== 'ObjectProperty' || plugins.value.type !== 'ArrayExpression')) return { kind: 'refused', why: '"plugins" is not an array', manual };
  if (plugins?.type === 'ObjectProperty' && plugins.value.type === 'ArrayExpression') {
    const arr = plugins.value;
    if (arr.elements.some((e) => pluginName(e) === plugin)) return { kind: 'unchanged', why: `${plugin} is already listed` };
    const last = arr.elements[arr.elements.length - 1];
    if (!last) return { kind: 'edit', content: applySplices(source, [{ start: arr.start! + 1, end: arr.end! - 1, text: `"${plugin}"` }]) };
    const multiline = source.slice(arr.start!, arr.end!).includes('\n');
    const indent = indentAt(source, last.start!);
    return { kind: 'edit', content: applySplices(source, [{ start: last.end!, end: last.end!, text: multiline ? `,\n${indent}"${plugin}"` : `, "${plugin}"` }]) };
  }
  return { kind: 'edit', content: applySplices(source, [addPropertySplice(source, expo, `"plugins": ["${plugin}"]`)]) };
}

/** Sets `scripts[name]` of a package.json when absent (never overwrites a script). */
export function addPackageScript(source: string, name: string, command: string): EditResult {
  const manual = `"scripts": { "${name}": ${JSON.stringify(command)} }`;
  const j = parseJsonAst(source);
  if (!j) return { kind: 'refused', why: 'package.json is not valid JSON', manual };
  const scripts = objectProperty(j.ast, 'scripts');
  if (scripts && (scripts.type !== 'ObjectProperty' || scripts.value.type !== 'ObjectExpression')) return { kind: 'refused', why: '"scripts" is not an object', manual };
  const entry = `${JSON.stringify(name)}: ${JSON.stringify(command)}`;
  if (scripts?.type === 'ObjectProperty' && scripts.value.type === 'ObjectExpression') {
    const existing = objectProperty(scripts.value, name);
    if (existing) {
      const v = existing.type === 'ObjectProperty' ? literalString(existing.value) : undefined;
      return v === command ? { kind: 'unchanged', why: `scripts.${name} is already set` } : { kind: 'refused', why: `scripts.${name} exists with another command`, manual };
    }
    return { kind: 'edit', content: applySplices(source, [addPropertySplice(source, scripts.value, entry)]) };
  }
  return { kind: 'edit', content: applySplices(source, [addPropertySplice(source, j.ast, `"scripts": { ${entry} }`)]) };
}

/** Inserts a flag after the runner word of one script (`node dist/x.js` → `node --enable-source-maps dist/x.js`). */
export function addFlagToScript(source: string, name: string, runner: string, flag: string): EditResult {
  const j = parseJsonAst(source);
  const scripts = j ? objectProperty(j.ast, 'scripts') : undefined;
  const p = scripts?.type === 'ObjectProperty' && scripts.value.type === 'ObjectExpression' ? objectProperty(scripts.value, name) : undefined;
  const manual = `"${name}": "${runner} ${flag} …"`;
  if (!p || p.type !== 'ObjectProperty' || p.value.type !== 'StringLiteral') return { kind: 'refused', why: `scripts.${name} not found`, manual };
  const cmd = p.value.value;
  if (cmd.split(/\s+/).includes(flag)) return { kind: 'unchanged', why: `scripts.${name} already passes ${flag}` };
  const words = cmd.split(' ');
  const i = words.findIndex((w) => w === runner || w.endsWith(`/${runner}`));
  if (i === -1 || words.filter((w) => w === runner).length > 1) return { kind: 'refused', why: `scripts.${name} does not start ${runner} exactly once`, manual };
  words.splice(i + 1, 0, flag);
  return { kind: 'edit', content: applySplices(source, [{ start: p.value.start!, end: p.value.end!, text: JSON.stringify(words.join(' ')) }]) };
}

/** Appends lines that are missing (exact line match) to a line-based file such as .gitignore / .env.example. */
export function appendLines(existing: string | undefined, lines: string[], header?: string): EditResult {
  const have = new Set((existing ?? '').split('\n').map((l) => l.trim()));
  const missing = lines.filter((l) => !have.has(l.trim()) && !(l.includes('=') && [...have].some((h) => h.startsWith(l.split('=')[0]! + '='))));
  if (missing.length === 0) return { kind: 'unchanged', why: 'already listed' };
  const base = existing ?? '';
  const lead = base === '' ? '' : base.endsWith('\n') ? '\n' : '\n\n';
  return { kind: 'edit', content: `${base}${lead}${header ? `${header}\n` : ''}${missing.join('\n')}\n` };
}
