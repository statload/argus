/**
 * `argus-build discover`: what the project is and how far Argus is wired into it. Read-only, no
 * network, deterministic. Every claim comes from parsed code or config; what cannot be read for
 * certain is listed under `undetermined` instead of being guessed. The JSON form is documented
 * in the package README ("Discovery JSON").
 */
import { statSync } from 'node:fs';
import { join, relative, resolve } from 'node:path';
import packageJson from '../../package.json';
import { parse as parseYaml } from 'yaml';
import { discoverBullmq, type BullmqReport } from './bullmq';
import { dockerCommands, finalStageCommand, processCommands, shellWords, type ProcessCommand } from './commands';
import { expoConfigFacts, metroConfigFacts, nextConfigFacts, type ExpoConfigFacts, type MetroConfigFacts, type NextConfigFacts } from './configs';
import { suggestFlows, type FlowSuggestion } from './flows';
import { allDeps, isDir, isFile, listDir, readJson, readText, rel, sourceFiles, type PackageJson } from './fsx';
import { lineOf, literalString, objectProperty, placementOf, unwrapTs, walk, type Placement } from './ast';
import { ModuleGraph, type InitSite, type ValueSource } from './graph';
import { Resolver } from './resolve';
import { discoverTrpc, type TrpcReport } from './trpc';
import { classify, installedVersion, type SupportVerdict } from './versions';
import { readWorkspace, type Workspace, type WorkspacePackage } from './workspace';

export const DISCOVERY_SCHEMA_VERSION = 1;

export type Tri = 'yes' | 'no' | 'undetermined';
export type AppKind = 'next' | 'expo' | 'react-native' | 'node-service';

export interface VersionFact {
  package: string;
  declared: string | null;
  installed: string | null;
  source: string;
  support: SupportVerdict | null;
}

export interface EntryPoint {
  /** `process:src/index.ts`, `next:server`, `next:browser`, `next:edge`, `expo:js`, `expo:native`. */
  id: string;
  kind: 'process' | 'next-server' | 'next-browser' | 'next-edge' | 'expo-js' | 'native';
  /** service: started by start/dev/Docker/main; script: any other package script (one-off tools). */
  role: 'service' | 'script' | 'runtime';
  file: string | null;
  via: string[];
  runner: string | null;
  connected: Tri;
  /** The init call that connects it. */
  init: { file: string; line: number } | null;
  /** process entries: does the init module load before the entry's other imports? */
  order: 'first' | 'later' | 'undetermined' | null;
  reason: string;
}

export interface InitSiteReport {
  file: string;
  line: number;
  module: string;
  fn: string;
  runtime: InitSite['runtime'];
  placement: string;
  runsAtStartup: Tri;
  dsn: string;
  release: string;
  environment: string;
}

export interface Gap {
  id: string;
  severity: 'high' | 'medium' | 'low';
  message: string;
  /** What fixes it: a setup preset step, or a manual step. */
  fix: string;
}

export interface AppReport {
  name: string;
  path: string;
  kind: AppKind;
  roles: string[];
  language: 'typescript' | 'javascript';
  moduleSystem: 'esm' | 'cjs';
  versions: VersionFact[];
  build: {
    next?: NextConfigFacts & { bundler: string; router: string; nextVersion: string | null; dataClients?: NextDataClients };
    metro?: MetroConfigFacts;
    expo?: ExpoConfigFacts & { router: boolean };
    node?: { runners: string[]; sourceMaps: Tri; compiled: boolean };
  };
  entryPoints: EntryPoint[];
  argus: {
    packages: { name: string; declared: string; installed: string | null }[];
    initSites: InitSiteReport[];
    initCount: number;
    artifactUpload: { state: 'present' | 'missing' | 'not-needed' | 'undetermined'; detail: string; evidence: string[] };
    buildIdentity: { state: 'present' | 'missing' | 'partial' | 'undetermined'; detail: string };
    dsn: { mode: 'runtime' | 'build-time' | 'mixed' | 'none' | 'undetermined'; detail: string };
    secretsInClient: { name: string; where: string }[];
  };
  trpc: (Omit<TrpcReport, 'procedures'> & { procedureCount: { query: number; mutation: number; subscription: number }; procedures: TrpcReport['procedures'] }) | null;
  bullmq: BullmqReport | null;
  otherSdks: string[];
  gaps: Gap[];
  flowSuggestions: FlowSuggestion[];
  undetermined: { what: string; why: string }[];
}

export interface DiscoveryReport {
  schemaVersion: typeof DISCOVERY_SCHEMA_VERSION;
  tool: { name: string; version: string };
  root: string;
  workspace: { kind: Workspace['kind']; packageManager: Workspace['packageManager'] | null; globs: string[]; problems: string[] };
  apps: AppReport[];
  libraries: string[];
  summary: string[];
}

const OTHER_SDKS = /^(@sentry\/|@bugsnag\/|@datadog\/|dd-trace$|newrelic$|@newrelic\/|@honeybadger-io\/|rollbar$|@highlight-run\/|@rollbar\/)/;
const VERSION_PACKAGES: Record<AppKind, string[]> = {
  next: ['next', 'react', '@trpc/server', 'bullmq', 'pg', 'ioredis'],
  expo: ['expo', 'react-native', 'expo-router', 'react'],
  'react-native': ['react-native', 'react'],
  'node-service': ['bullmq', '@trpc/server', 'pg', 'ioredis'],
};
const SERVICE_SCRIPTS = new Set(['start', 'dev', 'serve', 'start:prod', 'worker', 'start:worker']);

/* ------------------------------------------------------------------------------------- helpers */

const describeSource = (v: ValueSource, secret: boolean): string => {
  switch (v.kind) {
    case 'absent':
      return 'not set in code';
    case 'literal':
      return secret ? 'a literal in the source' : `"${v.value}"`;
    case 'env':
      return `env ${v.names.join(' / ')}`;
    case 'expression':
      return v.envNames.length > 0 ? `computed from env ${v.envNames.join(', ')}` : v.text ? `computed: ${v.text}` : 'computed (could not determine)';
  }
};

/** An app runs its framework: a `next` / `expo` / `react-native` command in its scripts (a library that only depends on `next` is not one). */
function kindOf(pkg: PackageJson): AppKind | undefined {
  const deps = allDeps(pkg);
  const runs = (runner: string): boolean => Object.values(pkg.scripts ?? {}).some((s) => shellWords(s).some((ws) => ws.some((w) => w === runner)));
  if (deps.next && runs('next')) return 'next';
  if (deps.expo && (runs('expo') || pkg.main === 'expo-router/entry')) return 'expo';
  if (deps['react-native'] && runs('react-native')) return 'react-native';
  return undefined;
}

/** Test code is not part of what runs: its init calls and routers are not the app's. */
export const isTestFile = (p: string): boolean => /(^|\/)(test|tests|__tests__|e2e|__mocks__|fixtures?)\//.test(p) || /\.(test|spec|stories)\.[cm]?[jt]sx?$/.test(p);

/** Scripts that run tooling, not the app. */
const TOOLING_SCRIPT = /^(pre|post)?(typecheck|lint|test|format|prettier|build|gen|generate|codegen|clean|prepare|postinstall|storybook|check)([:-].*)?$/;

/**
 * Does an instrumentation file hand Edge request errors to the Edge SDK? True when it has no
 * `onRequestError` at all (nothing to check) or when `onRequestError` is taken from
 * `@getargus/node/next-edge` somewhere (`{ onRequestError } = await import(…next-edge)`, an import
 * or a re-export).
 */
export function forwardsEdgeRequestErrors(source: string | undefined): boolean {
  if (!source || !/\bonRequestError\b/.test(source)) return true;
  return /onRequestError[^;]*?['"]@getargus\/node\/next-edge['"]/.test(source);
}

function compiledToSource(appDir: string, file: string): string | undefined {
  const ts = readJson(join(appDir, 'tsconfig.json')) as { compilerOptions?: { outDir?: string; rootDir?: string } } | undefined;
  const outDir = ts?.compilerOptions?.outDir;
  if (!outDir) return undefined;
  const out = resolve(appDir, outDir);
  if (!file.startsWith(`${out}/`)) return undefined;
  const root = resolve(appDir, ts?.compilerOptions?.rootDir ?? '.');
  const base = join(root, relative(out, file)).replace(/\.(m|c)?js$/, '');
  for (const e of ['.ts', '.tsx', '.mts', '.cts', '.js']) if (isFile(base + e)) return base + e;
  return undefined;
}

interface CommandRef {
  command: string;
  where: string;
}

/** Every command the project runs as written down: package scripts, Dockerfiles, CI workflows, EAS hooks. */
function projectCommands(app: WorkspacePackage, root: string): CommandRef[] {
  const out: CommandRef[] = [];
  for (const [name, cmd] of Object.entries(app.pkg.scripts ?? {})) out.push({ command: cmd, where: `${app.path}/package.json scripts.${name}` });
  if (app.dir !== root) {
    const rootPkg = readJson(join(root, 'package.json')) as PackageJson | undefined;
    for (const [name, cmd] of Object.entries(rootPkg?.scripts ?? {})) out.push({ command: cmd, where: `package.json scripts.${name}` });
  }
  for (const f of listDir(app.dir)) {
    if (!/^Dockerfile/.test(f)) continue;
    const text = readText(join(app.dir, f)) ?? '';
    text.split('\n').forEach((line, i) => {
      const m = /^\s*RUN\s+(.*)$/i.exec(line);
      if (m) out.push({ command: m[1]!, where: `${app.path}/${f}:${i + 1}` });
    });
  }
  const wf = join(root, '.github/workflows');
  for (const f of listDir(wf)) {
    if (!/\.ya?ml$/.test(f)) continue;
    let doc: unknown;
    try {
      doc = parseYaml(readText(join(wf, f)) ?? '');
    } catch {
      continue;
    }
    const jobs = (doc as { jobs?: Record<string, { steps?: { run?: unknown; name?: string }[] }> } | null)?.jobs ?? {};
    for (const [job, j] of Object.entries(jobs)) for (const s of j?.steps ?? []) if (typeof s?.run === 'string') out.push({ command: s.run, where: `.github/workflows/${f} ${job}${s.name ? ` "${s.name}"` : ''}` });
  }
  return out;
}

function hasCommand(commands: CommandRef[], words: string[]): CommandRef[] {
  return commands.filter((c) => shellWords(c.command).some((ws) => ws.some((_, i) => words.every((w, k) => ws[i + k]?.replace(/^.*\//, '') === w))));
}

const EDGE_RUNTIMES = new Set(['edge', 'experimental-edge']);

/**
 * The runtime a Next module declares in its own source, as Next reads it: `export const runtime`
 * (route segment config) or `export const config = { runtime }` (middleware). `undefined`: not
 * declared; `null`: declared, but not as a literal.
 */
function declaredRuntime(graph: ModuleGraph, file: string, from: 'segment' | 'config'): string | null | undefined {
  const name = from === 'segment' ? 'runtime' : 'config';
  const program = graph.info(file).parsed?.program;
  // Next reads it from the module itself: `export const x = …` or `const x = …; export { x }`.
  const exportsIt = program?.body.some((s) => s.type === 'ExportNamedDeclaration' && !s.source && ((s.declaration?.type === 'VariableDeclaration' && s.declaration.declarations.some((d) => d.id.type === 'Identifier' && d.id.name === name)) || s.specifiers.some((x) => x.type === 'ExportSpecifier' && x.exported.type === 'Identifier' && x.exported.name === name && x.local.name === name)));
  const init = exportsIt ? graph.declarations(file).get(name) : undefined;
  if (!init) return exportsIt ? null : undefined;
  let node = unwrapTs(init);
  if (from === 'config') {
    if (node.type !== 'ObjectExpression') return null;
    const p = objectProperty(node, 'runtime');
    if (!p) return node.properties.some((x) => x.type === 'SpreadElement') ? null : undefined;
    if (p.type !== 'ObjectProperty') return null;
    node = p.value;
  }
  return literalString(node) ?? null;
}

const mtimeOf = (p: string): number => {
  try {
    return statSync(p).mtimeMs;
  } catch {
    return 0;
  }
};

/**
 * Where a Next app runs code on the Edge runtime: the middleware unless it declares
 * `config.runtime: 'nodejs'` (Next 15.5+), files exporting `runtime = 'edge'`, and the Edge
 * entries of the last build (`<distDir>/server/middleware-manifest.json`, which lists Edge code
 * only). A declaration in the source wins over a build (which can be stale); a middleware that
 * declares nothing runs on Edge (Next's default) unless a build no older than it has no Edge
 * middleware.
 */
function nextEdgeCode(graph: ModuleGraph, appDir: string, middleware: string | undefined, files: string[], distDir: string | undefined, r: (p: string) => string): string[] {
  const out: string[] = [];
  const manifestFile = join(appDir, distDir ?? '.next', 'server', 'middleware-manifest.json');
  const m = readJson(manifestFile) as { middleware?: unknown; functions?: unknown } | undefined;
  const keys = (v: unknown): string[] => (v && typeof v === 'object' ? Object.keys(v) : []);
  const built = m && typeof m === 'object' ? { middleware: keys(m.middleware), functions: keys(m.functions) } : undefined;
  const mw = middleware ? declaredRuntime(graph, middleware, 'config') : undefined;
  if (middleware && mw !== 'nodejs') {
    if (typeof mw === 'string' && EDGE_RUNTIMES.has(mw)) out.push(`${r(middleware)} (middleware, runtime: '${mw}')`);
    else if (!(built && built.middleware.length === 0 && mtimeOf(manifestFile) >= mtimeOf(middleware))) out.push(`${r(middleware)} (middleware runs on Edge${mw === null ? '; its config.runtime is not a literal' : ''})`);
  }
  for (const f of files) {
    const rt = declaredRuntime(graph, f, 'segment');
    if (typeof rt === 'string' && EDGE_RUNTIMES.has(rt)) out.push(`${r(f)} (runtime = '${rt}')`);
  }
  if (out.length === 0 && built) {
    const entries = [...(mw === 'nodejs' ? [] : built.middleware.map((k) => `middleware ${k}`)), ...built.functions];
    if (entries.length > 0) out.push(`${r(manifestFile)} (the last build has Edge code: ${entries.join(', ')})`);
  }
  return out;
}

/**
 * How production starts a Node service, from the image it ships as: the CMD / ENTRYPOINT of the
 * final stage of the app's Dockerfile(s) (`npm|pnpm|yarn [run] <script>` there is followed into
 * package.json). Dockerfiles named `*.dev` / `*.test` / `*.local` are not production. Package
 * scripts alone are no evidence of what production runs, so without such a Dockerfile (or when
 * two disagree) the answer is `undefined` and the caller falls back to the scripts.
 */
function productionStart(appDir: string, pkg: PackageJson): { kind: 'source' | 'mapped' | 'compiled'; where: string; what: string } | undefined {
  const found: { kind: 'source' | 'mapped' | 'compiled'; where: string; what: string }[] = [];
  for (const f of listDir(appDir)) {
    if (!/^Dockerfile/.test(f) || /[.-](dev|development|test|local)$/i.test(f)) continue;
    const image = finalStageCommand(readText(join(appDir, f)) ?? '');
    if (!image) continue;
    let where = `${f}:${image.line} ${image.instruction} (final stage)`;
    let cmd = processCommands(image.command).find((c) => c.file && c.runner !== 'next' && c.runner !== 'expo');
    const words = shellWords(image.command)[0] ?? [];
    if (!cmd && ['npm', 'pnpm', 'yarn'].includes(words[0] ?? '')) {
      const script = words[1] === 'run' || words[1] === 'run-script' ? words[2] : words[1];
      const body = script ? pkg.scripts?.[script] : undefined;
      cmd = body ? processCommands(body).find((c) => c.file && c.runner !== 'next' && c.runner !== 'expo') : undefined;
      if (cmd) where += ` → scripts.${script}`;
    }
    if (!cmd?.file || cmd.runner === 'nodemon') continue;
    const what = `${cmd.runner} ${cmd.file}`;
    if (cmd.runner !== 'node') found.push({ kind: 'source', where, what });
    else if (cmd.flags.includes('--enable-source-maps') || /--enable-source-maps/.test(cmd.env.NODE_OPTIONS ?? image.env.NODE_OPTIONS ?? '')) found.push({ kind: 'mapped', where, what });
    else {
      const abs = resolve(appDir, cmd.file);
      // Node runs TypeScript itself (type stripping); a .js file checked in next to the sources is a source too.
      const compiled = !/\.[cm]?tsx?$/.test(cmd.file) && (!isFile(abs) || !!compiledToSource(appDir, abs) || /(^|\/)(dist|build|out)\//.test(cmd.file));
      found.push({ kind: compiled ? 'compiled' : 'source', where, what });
    }
  }
  return found.length > 0 && found.every((x) => x.kind === found[0]!.kind) ? found[0] : undefined;
}

export interface NextDataClients {
  /** Client modules the app's code loads: `ioredis`, `postgres`, `pg`, `bullmq`. */
  modules: string[];
  /** Class- / module-level patches reached from Next's instrumentation file (`instrumentRedis(Redis)`, `instrumentBullmq(bullmq)`, `instrumentPg(pg)`). */
  patchedInInstrumentation: { file: string; line: number; call: string }[];
}

const DATA_CLIENTS = ['bullmq', 'ioredis', 'pg', 'postgres'];
/** The instance-level form, where the client is created (setup's note and doctor's fix). */
export const INSTANCE_FIX: Record<string, string> = {
  instrumentRedis: 'instrumentRedis(new Redis(url))',
  instrumentPostgres: 'instrumentPostgres(postgres(url))',
  instrumentPg: 'instrumentPg(new Pool(…))',
  instrumentBullmq: 'instrumentWorker(new Worker(…))',
};
const MODULE_PATCHES: Record<string, string | undefined> = { instrumentRedis: 'ioredis', instrumentPg: 'pg', instrumentBullmq: undefined };

/**
 * The data clients a Next app loads, and the patches its instrumentation file applies to a client
 * class or module. Next bundles instrumentation.ts apart from the route handlers (webpack layers,
 * `serverExternalPackages`), so a class patched there can be another copy of the module than the
 * one the routes use; an instance instrumented where it is created is the one they use.
 */
function nextDataClients(graph: ModuleGraph, all: Set<string>, server: string | null, root: string): NextDataClients {
  const modules = new Set<string>();
  for (const f of all) for (const b of graph.info(f).bindings.values()) if (DATA_CLIENTS.includes(b.source)) modules.add(b.source);
  const patched: NextDataClients['patchedInInstrumentation'] = [];
  for (const f of server ? graph.reach(resolve(root, server)).keys() : []) {
    const info = graph.info(f);
    if (!info.parsed) continue;
    walk(info.parsed.program, (n) => {
      if (n.type !== 'CallExpression' || n.callee.type !== 'Identifier') return;
      const b = info.bindings.get(n.callee.name);
      if (!b?.source.startsWith('@getargus/node') || !(b.imported in MODULE_PATCHES)) return;
      const arg = n.arguments[0] ? unwrapTs(n.arguments[0]) : undefined;
      const want = MODULE_PATCHES[b.imported];
      // `instrumentRedis(new Redis(…))` is an instance; `instrumentRedis(Redis)` with Redis imported from ioredis is the class.
      if (want && !(arg?.type === 'Identifier' && info.bindings.get(arg.name)?.source === want)) return;
      patched.push({ file: rel(root, f), line: lineOf(n), call: `${b.imported}(${arg?.type === 'Identifier' ? arg.name : '…'})` });
    });
  }
  return { modules: [...modules].sort(), patchedInInstrumentation: patched };
}

/* ------------------------------------------------------------------------------------- per app */

function analyzeApp(ws: Workspace, app: WorkspacePackage, kind: AppKind, graph: ModuleGraph): AppReport {
  const root = ws.root;
  const r = (p: string): string => rel(root, p);
  const pkg = app.pkg;
  const deps = allDeps(pkg);
  const undetermined: AppReport['undetermined'] = [];
  const typescript = isFile(join(app.dir, 'tsconfig.json')) || !!deps.typescript;
  const report: AppReport = {
    name: pkg.name ?? app.path,
    path: app.path,
    kind,
    roles: [],
    language: typescript ? 'typescript' : 'javascript',
    moduleSystem: pkg.type === 'module' ? 'esm' : 'cjs',
    versions: [],
    build: {},
    entryPoints: [],
    argus: {
      packages: [],
      initSites: [],
      initCount: 0,
      artifactUpload: { state: 'undetermined', detail: '', evidence: [] },
      buildIdentity: { state: 'undetermined', detail: '' },
      dsn: { mode: 'undetermined', detail: '' },
      secretsInClient: [],
    },
    trpc: null,
    bullmq: null,
    otherSdks: Object.keys(deps).filter((d) => OTHER_SDKS.test(d)).sort(),
    gaps: [],
    flowSuggestions: [],
    undetermined,
  };
  const commands = projectCommands(app, root);

  for (const name of Object.keys(deps).filter((d) => d.startsWith('@getargus/')).sort()) {
    report.argus.packages.push({ name, declared: deps[name]!, installed: installedVersion(app.dir, root, name, deps[name]).version ?? null });
  }

  // Every source file of the app, and what they load from the workspace.
  const own = sourceFiles(app.dir).filter((f) => !isTestFile(rel(app.dir, f)));
  const all = graph.closure(own);
  for (const f of all) {
    const info = graph.info(f);
    if (info.parseError && own.includes(f)) undetermined.push({ what: r(f), why: `does not parse: ${info.parseError.split('\n')[0]}` });
  }

  /* ---- init sites anywhere in the app (and the workspace code it loads) */
  const sites = [...all].flatMap((f) => graph.info(f).initSites);
  // Calls by callee name, with where each call sits: lets "init inside initArgus()" be followed to
  // the module-level call that starts it (through up to four functions).
  let callIndex: { file: string; callee: string; placement: Placement; line: number }[] | undefined;
  const calls = (): NonNullable<typeof callIndex> => {
    if (callIndex) return callIndex;
    callIndex = [];
    for (const f of all) {
      const parsed = graph.info(f).parsed;
      if (!parsed) continue;
      walk(parsed.program, (n, ancestors) => {
        if (n.type === 'CallExpression' && n.callee.type === 'Identifier') callIndex!.push({ file: f, callee: n.callee.name, placement: placementOf(ancestors), line: lineOf(n) });
      });
    }
    return callIndex;
  };
  const startsFrom = (file: string, fname: string, depth: number, seen: Set<string>): { state: Tri; via?: string } => {
    if (depth > 4 || seen.has(`${file}#${fname}`)) return { state: 'undetermined' };
    seen.add(`${file}#${fname}`);
    // Next calls register() of instrumentation.* itself.
    if (fname === 'register' && /\/instrumentation\.[cm]?[jt]sx?$/.test(file)) return { state: 'yes', via: 'Next calls register()' };
    for (const c of calls()) {
      if (c.callee !== fname && !graph.info(c.file).bindings.has(c.callee)) continue;
      const def = graph.definition(c.file, c.callee);
      if (!def || def.file !== file || def.name !== fname) continue;
      if (c.placement.kind !== 'in-function') return { state: 'yes', via: `${c.callee}() at ${r(c.file)}:${c.line}${c.placement.kind === 'conditional' ? ' (conditional)' : ''}` };
      if (c.placement.name) {
        const up = startsFrom(c.file, c.placement.name, depth + 1, seen);
        if (up.state === 'yes') return { state: 'yes', via: `${c.callee}()${c.placement.conditional ? ' (under a condition)' : ''} in ${c.placement.name}() ← ${up.via}` };
      }
    }
    return { state: 'undetermined' };
  };
  const startupCalls = (site: InitSite): { state: Tri; via?: string } => {
    if (site.placement.kind !== 'in-function') return { state: 'yes' };
    if (!site.placement.name) return { state: 'undetermined' };
    return startsFrom(site.file, site.placement.name, 0, new Set());
  };
  for (const s of sites) {
    const start = startupCalls(s);
    report.argus.initSites.push({
      file: r(s.file),
      line: s.line,
      module: s.module,
      fn: s.fn,
      runtime: s.runtime,
      placement: s.placement.kind === 'in-function' ? `inside ${s.placement.name ?? 'an anonymous function'}()${start.via ? ` — ${start.via}` : ''}` : s.placement.kind,
      runsAtStartup: start.state,
      dsn: describeSource(s.options?.dsn ?? { kind: 'absent' }, true),
      release: describeSource(s.options?.release ?? { kind: 'absent' }, false),
      environment: describeSource(s.options?.environment ?? { kind: 'absent' }, false),
    });
  }
  report.argus.initCount = sites.length;

  const reachSites = (entry: string, runtimes: InitSite['runtime'][]): { site: InitSite; chain: string[] } | undefined => {
    const reach = graph.reach(entry);
    for (const [f, chain] of reach) {
      const s = graph.info(f).initSites.find((x) => runtimes.includes(x.runtime));
      if (s) return { site: s, chain };
    }
    return undefined;
  };
  const orderOf = (entry: string, initFile: string): EntryPoint['order'] => {
    const info = graph.info(entry);
    if (!info.parsed) return 'undetermined';
    if (initFile === entry) {
      const others = info.imports.filter((i) => !i.typeOnly && i.kind !== 'dynamic' && i.target.kind === 'file');
      return others.length === 0 ? 'first' : 'later';
    }
    const first = info.imports.filter((i) => !i.typeOnly && i.kind !== 'dynamic').sort((a, b) => a.index - b.index || a.line - b.line)[0];
    if (!first) return 'undetermined';
    if (first.target.kind !== 'file') return first.source.startsWith('@getargus/') ? 'first' : 'later';
    return graph.reach(first.target.file, { dynamic: false }).has(initFile) ? 'first' : 'later';
  };
  const connectEntry = (e: EntryPoint, entryFile: string, runtimes: InitSite['runtime'][]): void => {
    const hit = reachSites(entryFile, runtimes);
    if (!hit) {
      e.connected = 'no';
      e.reason = graph.info(entryFile).parseError ? `could not be parsed: ${graph.info(entryFile).parseError}` : `no Argus init (${runtimes.join('/')}) in the ${graph.reach(entryFile).size} module(s) it loads`;
      if (graph.info(entryFile).parseError) e.connected = 'undetermined';
      return;
    }
    const start = startupCalls(hit.site);
    e.init = { file: r(hit.site.file), line: hit.site.line };
    e.connected = start.state === 'no' ? 'no' : start.state;
    const chain = hit.chain.map((c) => r(c)).join(' → ');
    e.reason =
      hit.site.placement.kind === 'conditional'
        ? `${chain}: init runs only under a condition (line ${hit.site.line})`
        : start.state === 'undetermined'
          ? `${chain}: init is inside ${hit.site.placement.kind === 'in-function' ? `${hit.site.placement.name ?? 'a function'}()` : 'a function'}; could not determine that it runs at start`
          : `${chain}`;
  };

  /* ---- entry points by kind */
  if (kind === 'node-service' || kind === 'next') {
    const seen = new Map<string, EntryPoint>();
    const add = (cmd: ProcessCommand, where: string, role: EntryPoint['role']): void => {
      if (!cmd.file) return;
      let file = resolve(app.dir, cmd.file);
      let label = cmd.file;
      // A shared tool of the repository (`node ../../tooling/x.mjs`) is not an entry point of this app.
      if (!file.startsWith(`${app.dir}/`)) return;
      if (!isFile(file)) {
        if (/^(node_modules|\.next|\$)/.test(cmd.file) || cmd.runner === 'next') return;
        undetermined.push({ what: `entry ${cmd.file} (${where})`, why: 'the file does not exist in the repository (built output that is not checked in?)' });
        const src = compiledToSource(app.dir, file);
        if (!src) return;
        label = `${cmd.file} (built from ${rel(app.dir, src)})`;
        file = src;
      } else {
        const src = compiledToSource(app.dir, file);
        if (src) {
          label = `${cmd.file} (built from ${rel(app.dir, src)})`;
          file = src;
        }
      }
      const id = `process:${r(file)}`;
      const existing = seen.get(id);
      if (existing) {
        existing.via.push(where);
        if (role === 'service') existing.role = 'service';
        if (!existing.runner?.split(', ').includes(cmd.runner)) existing.runner = `${existing.runner}, ${cmd.runner}`;
        return;
      }
      const e: EntryPoint = { id, kind: 'process', role, file: r(file), via: [where], runner: cmd.runner, connected: 'undetermined', init: null, order: null, reason: label };
      seen.set(id, e);
    };
    for (const [name, script] of Object.entries(pkg.scripts ?? {})) {
      if (TOOLING_SCRIPT.test(name)) continue;
      for (const c of processCommands(script)) if (c.runner !== 'next' && c.runner !== 'expo') add(c, `scripts.${name}`, SERVICE_SCRIPTS.has(name) ? 'service' : 'script');
    }
    for (const f of listDir(app.dir)) {
      if (!/^Dockerfile/.test(f)) continue;
      const cmds = dockerCommands(readText(join(app.dir, f)) ?? '');
      for (const d of cmds) for (const c of processCommands(d.command)) if (c.runner !== 'next') add(c, `${f}:${d.line} ${d.instruction}`, 'service');
    }
    if (kind === 'node-service' && seen.size === 0 && pkg.main && isFile(resolve(app.dir, pkg.main))) add({ runner: 'node', file: pkg.main, subcommand: undefined, preload: [], flags: [], env: {} }, 'package.json main', 'service');
    for (const e of seen.values()) {
      const file = resolve(root, e.file!);
      const label = e.reason;
      connectEntry(e, file, ['node']);
      if (e.connected !== 'no') e.order = e.init ? orderOf(file, resolve(root, e.init.file)) : null;
      if (label !== e.file) e.reason = `${label}; ${e.reason}`;
      report.entryPoints.push(e);
    }
  }

  if (kind === 'next') {
    const deps2 = allDeps(pkg);
    const v = installedVersion(app.dir, root, 'next', deps2.next);
    const srcDir = isDir(join(app.dir, 'src/app')) || isDir(join(app.dir, 'src/pages')) ? !(isDir(join(app.dir, 'app')) || isDir(join(app.dir, 'pages'))) : false;
    const base = srcDir ? join(app.dir, 'src') : app.dir;
    const router = isDir(join(base, 'app')) ? 'app' : isDir(join(base, 'pages')) ? 'pages' : 'undetermined';
    const find = (name: string): string | undefined => ['ts', 'tsx', 'js', 'jsx', 'mjs'].map((e) => join(base, `${name}.${e}`)).find(isFile);
    const buildCmd = Object.values(pkg.scripts ?? {}).flatMap((s) => processCommands(s)).find((c) => c.runner === 'next' && c.subcommand === 'build');
    const bundler = buildCmd ? (buildCmd.flags.includes('--turbopack') || buildCmd.flags.includes('--turbo') ? 'turbopack' : (parseInt(v.version ?? '0', 10) >= 16 ? (buildCmd.flags.includes('--webpack') ? 'webpack' : 'turbopack') : 'webpack')) : 'undetermined';
    const cfg = nextConfigFacts(app.dir);
    report.build.next = { ...cfg, bundler, router, nextVersion: v.version ?? null };
    if (cfg.refusal) undetermined.push({ what: `${app.path}/${cfg.file}`, why: cfg.refusal });

    const server = find('instrumentation');
    const client = find('instrumentation-client');
    const se: EntryPoint = { id: 'next:server', kind: 'next-server', role: 'runtime', file: server ? r(server) : null, via: ['Next.js instrumentation hook'], runner: 'next', connected: 'no', init: null, order: null, reason: '' };
    if (!server) se.reason = `no instrumentation.(ts|js) in ${rel(app.dir, base) === '.' ? 'the app root' : `${rel(app.dir, base)}/`}: server errors are not captured`;
    else connectEntry(se, server, ['node']);
    report.entryPoints.push(se);

    const be: EntryPoint = { id: 'next:browser', kind: 'next-browser', role: 'runtime', file: client ? r(client) : null, via: ['Next.js instrumentation-client (15.3+)'], runner: 'next', connected: 'no', init: null, order: null, reason: '' };
    if (client) connectEntry(be, client, ['browser']);
    const browserSite = sites.find((s) => s.runtime === 'browser');
    if (be.connected === 'no' && browserSite) {
      be.connected = 'yes';
      be.init = { file: r(browserSite.file), line: browserSite.line };
      be.reason = `initialised in ${r(browserSite.file)}:${browserSite.line} (not from instrumentation-client): errors before that module loads are missed`;
    } else if (!client && !browserSite) be.reason = 'no instrumentation-client and no browser init anywhere: browser errors are not captured';
    report.entryPoints.push(be);

    const edgeCode = nextEdgeCode(graph, app.dir, find('middleware'), own, cfg.distDir, r);
    if (edgeCode.length > 0) {
      const ee: EntryPoint = { id: 'next:edge', kind: 'next-edge', role: 'runtime', file: server ? r(server) : null, via: edgeCode, runner: 'next', connected: 'no', init: null, order: null, reason: '' };
      if (server) connectEntry(ee, server, ['edge']);
      if (ee.connected === 'no') ee.reason = `${ee.reason || 'no instrumentation'}: Edge code (${ee.via.length} place(s)) is not captured`;
      report.entryPoints.push(ee);
      // register() on Edge is not enough: Next hands an Edge page's render error to the Edge
      // runtime's onRequestError, and one that only forwards on Node drops it without a trace.
      if (ee.connected === 'yes' && server && !forwardsEdgeRequestErrors(readText(server))) {
        report.entryPoints.push({
          ...ee,
          id: 'next:edge-errors',
          connected: 'no',
          init: null,
          reason: `${r(server)}: onRequestError does not forward to @getargus/node/next-edge, so render errors of Edge pages are not captured`,
        });
      }
    }
  }

  if (kind === 'expo' || kind === 'react-native') {
    const main = pkg.main;
    let jsEntry: string | undefined;
    let via = '';
    if (main === 'expo-router/entry' || (!main && deps['expo-router'])) {
      jsEntry = ['app', 'src/app'].flatMap((d) => ['tsx', 'ts', 'jsx', 'js'].map((e) => join(app.dir, d, `_layout.${e}`))).find(isFile);
      via = 'expo-router/entry → root _layout';
      report.roles.push('expo-router');
    } else if (main && !main.includes('node_modules')) {
      jsEntry = [resolve(app.dir, main), ...['.ts', '.tsx', '.js'].map((e) => resolve(app.dir, main + e))].find(isFile);
      via = 'package.json main';
    } else {
      jsEntry = ['App.tsx', 'App.ts', 'App.js', 'App.jsx'].map((f) => join(app.dir, f)).find(isFile);
      via = 'expo AppEntry → App';
    }
    const je: EntryPoint = { id: 'expo:js', kind: 'expo-js', role: 'runtime', file: jsEntry ? r(jsEntry) : null, via: [via], runner: 'metro', connected: 'no', init: null, order: null, reason: '' };
    if (!jsEntry) {
      je.connected = 'undetermined';
      je.reason = `could not find the JS entry (${via})`;
    } else connectEntry(je, jsEntry, ['react-native']);
    report.entryPoints.push(je);

    const expo = expoConfigFacts(app.dir);
    report.build.expo = { ...expo, router: !!deps['expo-router'] };
    if (expo.refusal) undetermined.push({ what: 'Expo app config', why: expo.refusal });
    report.build.metro = metroConfigFacts(app.dir);
    if (report.build.metro.refusal) undetermined.push({ what: `${app.path}/${report.build.metro.file}`, why: report.build.metro.refusal });
    const ne: EntryPoint = { id: 'expo:native', kind: 'native', role: 'runtime', file: null, via: ['@getargus/expo (autolinked native module)'], runner: null, connected: 'no', init: null, order: null, reason: '' };
    const listed = expo.plugins?.includes('@getargus/expo') || expo.dynamicAddsArgusPlugin;
    if (!deps['@getargus/expo']) ne.reason = '@getargus/expo is not a dependency: native crashes (and crashes before JS starts) are not captured';
    else if (listed) {
      ne.connected = 'yes';
      ne.reason = `@getargus/expo installed and its config plugin listed (${expo.plugins?.includes('@getargus/expo') ? 'app.json' : expo.dynamicFile})`;
    } else {
      ne.connected = 'yes';
      ne.reason = '@getargus/expo is installed (autolinked) but its config plugin is not listed: native code has no build identity before JS runs';
    }
    report.entryPoints.push(ne);
  }

  /* ---- versions against the matrix */
  const facts: Record<string, string | undefined> = {
    router: report.build.next?.router,
    bundler: report.build.next?.bundler,
    output: report.build.next?.output,
  };
  for (const name of VERSION_PACKAGES[kind]) {
    if (!deps[name]) continue;
    const iv = installedVersion(app.dir, root, name, deps[name]);
    report.versions.push({ package: name, declared: deps[name] ?? null, installed: iv.source.startsWith('declared') ? null : (iv.version ?? null), source: iv.source, support: classify(name, iv.version, { appKind: kind, facts }) ?? null });
    if (!iv.version) undetermined.push({ what: `${name} version`, why: `declared ${deps[name]}; ${iv.source}` });
  }
  const nodeVersion = readText(join(root, '.nvmrc'))?.trim() || readText(join(app.dir, '.nvmrc'))?.trim() || pkg.engines?.node || (readJson(join(root, 'package.json')) as PackageJson | undefined)?.engines?.node;
  if (kind !== 'expo' && kind !== 'react-native' && nodeVersion) {
    const exact = /^\D*(\d+(?:\.\d+){0,2})/.exec(nodeVersion)?.[1];
    report.versions.push({ package: 'node', declared: nodeVersion, installed: null, source: '.nvmrc / engines (the version that runs in production is not visible here)', support: classify('node', exact, { appKind: kind, facts }) ?? null });
  }

  /* ---- tRPC, BullMQ */
  const trpc = discoverTrpc(graph, all);
  if (trpc) {
    const count = { query: 0, mutation: 0, subscription: 0 };
    for (const p of trpc.procedures) count[p.type]++;
    report.trpc = {
      ...trpc,
      instances: trpc.instances.map((i) => ({ ...i, file: r(i.file) })),
      adapters: trpc.adapters.map((a) => ({ ...a, file: r(a.file) })),
      roots: trpc.roots.map((x) => ({ ...x, file: r(x.file) })),
      procedures: trpc.procedures.map((p) => ({ ...p, file: r(p.file) })),
      undetermined: trpc.undetermined.map((u) => ({ ...u, file: r(u.file) })),
      argusMiddleware: trpc.argusMiddleware.map((m) => ({ ...m, file: r(m.file) })),
      procedureCount: count,
    };
    if (trpc.adapters.length > 0) report.roles.push('trpc-server');
    report.flowSuggestions = suggestFlows(report.trpc.procedures);
  }
  const bull = discoverBullmq(graph, all);
  if (bull) {
    report.bullmq = {
      ...bull,
      queues: bull.queues.map((q) => ({ ...q, file: r(q.file) })),
      workers: bull.workers.map((w) => ({ ...w, file: r(w.file) })),
      schedulers: bull.schedulers.map((s) => ({ ...s, file: r(s.file) })),
      factories: bull.factories.map((f) => ({ ...f, file: r(f.file) })),
    };
    if (bull.workers.length > 0) report.roles.push('worker');
  }
  if (report.build.next) report.build.next.dataClients = nextDataClients(graph, all, report.entryPoints.find((e) => e.id === 'next:server')?.file ?? null, root);

  /* ---- artifacts, identity, DSN, secrets */
  const uploads = hasCommand(commands, ['argus-build', 'upload']).concat(hasCommand(commands, ['argus', 'artifacts', 'upload']));
  const ev = uploads.map((u) => u.where);
  const au = report.argus.artifactUpload;
  au.evidence = ev;
  if (kind === 'next') {
    const n = report.build.next!;
    const below154 = n.nextVersion ? classify('next', n.nextVersion, { appKind: 'next', facts: {} })?.row === 'Next.js below 15.4' : false;
    if (n.argusWrapped && !below154) {
      au.state = 'present';
      au.detail = `withArgus in ${n.file}: \`next build\` uploads browser and server maps when ARGUS_URL and ARGUS_UPLOAD_KEY are set in the build environment`;
    } else if (uploads.length > 0) {
      au.state = 'present';
      au.detail = 'an upload command runs after the build';
    } else {
      au.state = 'missing';
      au.detail = n.argusWrapped ? `Next ${n.nextVersion} has no post-build hook (15.4+) and no \`argus-build upload next\` runs` : 'next.config is not wrapped with withArgus and no upload command runs: minified stacks will not resolve to source';
    }
    report.argus.buildIdentity = n.argusWrapped ? { state: 'present', detail: 'withArgus compiles the build\'s artifact set ids into the browser and server bundles' } : { state: 'missing', detail: 'no withArgus: events carry no build identity to match source maps' };
  } else if (kind === 'expo' || kind === 'react-native') {
    const metro = report.build.metro!;
    const native = uploads.filter((u) => /upload\s+(expo-export|ios|android)/.test(u.command));
    const steps = mobileSymbolSteps(app.dir, report.build.expo, pkg, !!deps['@getargus/expo'], !!(deps['@getargus/build-tools'] || pkg.devDependencies?.['@getargus/build-tools']));
    au.evidence.push(...steps.evidence);
    if (steps.native === 'present') {
      au.state = 'present';
      au.detail = `${steps.detail}; EAS hook: ${steps.easHook ? 'eas-build-on-success runs argus-build eas-build-hook' : 'none (EAS builds still upload from the native build step, nothing confirms it afterwards)'}; OTA: ${steps.ota ? 'argus-build eas-update' : native.some((u) => /expo-export/.test(u.command)) ? 'argus-build upload expo-export' : 'no OTA upload step (an `eas update` publishes bundles whose maps never reach Argus)'}`;
    } else if (native.length > 0) {
      au.state = 'present';
      au.detail = `an \`argus-build upload expo-export|ios|android\` step runs (manual); ${steps.detail}`;
    } else {
      au.state = 'missing';
      au.detail = `${steps.detail}, and no \`argus-build upload expo-export|ios|android\` in package scripts, EAS hooks or CI workflows: JS stacks stay minified and native frames unsymbolicated`;
    }
    report.argus.buildIdentity = metro.argusWrapped
      ? { state: deps['@getargus/expo'] ? 'present' : 'partial', detail: `metro.config wraps withArgus (artifact set id from ARGUS_ARTIFACT_SET_ID_IOS / _ANDROID at bundle time)${deps['@getargus/expo'] ? '' : '; no native module for pre-JS identity'}` }
      : { state: 'missing', detail: metro.file ? `${metro.file} is not wrapped with withArgus: bundles carry no artifact set id` : 'no metro.config: bundles carry no artifact set id' };
  } else {
    const runners = [...new Set(report.entryPoints.map((e) => e.runner).filter((x): x is string => !!x).flatMap((x) => x.split(', ')))];
    const sourceRunners: string[] = runners.filter((x) => x === 'tsx' || x === 'ts-node' || x === 'bun');
    const allCmds = Object.values(pkg.scripts ?? {}).flatMap((s) => processCommands(s));
    const enableMaps = allCmds.some((c) => c.flags.includes('--enable-source-maps') || /--enable-source-maps/.test(c.env.NODE_OPTIONS ?? ''));
    const compiled = report.entryPoints.some((e) => /\(built from /.test(e.reason));
    report.build.node = { runners, sourceMaps: enableMaps ? 'yes' : 'no', compiled };
    const services = report.entryPoints.filter((e) => e.role === 'service');
    const serviceRunners = new Set(services.flatMap((e) => (e.runner ?? '').split(', ')));
    const prod = uploads.length > 0 ? undefined : productionStart(app.dir, pkg);
    if (uploads.length > 0) {
      au.state = 'present';
      au.detail = 'an upload command runs';
    } else if (prod) {
      au.state = prod.kind === 'compiled' ? 'missing' : 'not-needed';
      au.detail =
        prod.kind === 'source'
          ? `no build step: source is run directly (${prod.where}: ${prod.what}), no artifact needed`
          : prod.kind === 'mapped'
            ? `${prod.where}: ${prod.what} — node --enable-source-maps maps frames in the process`
            : `${prod.where} runs compiled output (${prod.what}) without --enable-source-maps and no source maps are uploaded`;
    } else if (services.length > 0 && [...serviceRunners].every((x) => sourceRunners.includes(x) || x === 'nodemon')) {
      au.state = 'not-needed';
      au.detail = `services run their TypeScript sources through ${[...serviceRunners].join(', ')}: frames point at source files`;
    } else if (enableMaps) {
      au.state = 'not-needed';
      au.detail = 'node runs with --enable-source-maps: frames are mapped in the process';
    } else if (compiled) {
      au.state = 'missing';
      au.detail = 'services run compiled output without --enable-source-maps and no source maps are uploaded';
    } else {
      au.state = 'undetermined';
      au.detail = `the service is started in more than one way — ${services.map((e) => `${e.file} by ${e.runner} (${e.via.join(', ')})`).join('; ')}; compiled output run by node without --enable-source-maps would need its maps uploaded, sources run by tsx would not. Which one production uses could not be determined (no Dockerfile whose final stage starts it; scripts.dev is never taken as production)`;
    }
    const rel0 = report.argus.initSites.filter((s) => s.runtime === 'node');
    report.argus.buildIdentity = rel0.length === 0 ? { state: 'missing', detail: 'no init' } : rel0.every((s) => s.release !== 'not set in code') ? { state: 'present', detail: `release: ${rel0.map((s) => s.release).join('; ')}` } : { state: 'partial', detail: 'release is not set in code: only ARGUS_RELEASE at runtime would set it' };
  }

  // DSN wiring
  const ds = report.argus.dsn;
  const runtimeSites = report.argus.initSites;
  if (runtimeSites.length === 0) {
    ds.mode = 'none';
    ds.detail = 'no init call';
  } else {
    const modes = new Set<string>();
    const parts: string[] = [];
    for (const s of runtimeSites) {
      if (s.runtime === 'browser') {
        const meta = [...all].some((f) => [...graph.info(f).bindings.values()].some((b) => b.source === '@getargus/node/next' && (b.imported === 'argusMetaTags' || b.imported === 'argusMetaHtml' || b.imported === 'argusBrowserConfig')));
        if (s.dsn !== 'not set in code') modes.add(/env (NEXT_PUBLIC|EXPO_PUBLIC)_/.test(s.dsn) ? 'build-time' : 'runtime');
        else modes.add(meta ? 'runtime' : 'build-time');
        parts.push(`browser: ${s.dsn !== 'not set in code' ? s.dsn : meta ? 'runtime <meta> from ARGUS_BROWSER_DSN, else NEXT_PUBLIC_ARGUS_DSN (build time)' : 'NEXT_PUBLIC_ARGUS_DSN (inlined at build time)'}`);
      } else if (s.runtime === 'react-native') {
        modes.add(/EXPO_PUBLIC_|literal/.test(s.dsn) ? 'build-time' : 'undetermined');
        parts.push(`app: ${s.dsn}${/EXPO_PUBLIC_/.test(s.dsn) ? ' (inlined into the bundle at build time)' : ''}`);
      } else {
        modes.add('runtime');
        parts.push(`${s.runtime}: ${s.dsn === 'not set in code' ? 'ARGUS_DSN read by the SDK at start' : s.dsn}`);
      }
    }
    ds.mode = modes.size === 1 ? ([...modes][0] as typeof ds.mode) : modes.has('undetermined') ? 'undetermined' : 'mixed';
    ds.detail = [...new Set(parts)].join('; ');
  }

  // Secret keys that would be inlined into what clients download.
  const PUBLIC = /^(NEXT_PUBLIC|EXPO_PUBLIC|VITE|REACT_APP|PUBLIC)_/;
  const SECRETISH = /ARGUS.*(UPLOAD|ADMIN|API|READ|SECRET|TOKEN)|ARGUS_.*KEY/;
  for (const f of all) for (const e of graph.info(f).envRefs) if (PUBLIC.test(e.name) && SECRETISH.test(e.name)) report.argus.secretsInClient.push({ name: e.name, where: `${r(f)}:${e.line}` });
  for (const envFile of listDir(app.dir).filter((f) => /^\.env/.test(f))) {
    (readText(join(app.dir, envFile)) ?? '').split('\n').forEach((line, i) => {
      const m = /^\s*(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=/.exec(line);
      if (m && PUBLIC.test(m[1]!) && SECRETISH.test(m[1]!)) report.argus.secretsInClient.push({ name: m[1]!, where: `${app.path}/${envFile}:${i + 1}` });
    });
  }
  for (const k of report.build.next?.envKeys ?? []) if (/ARGUS/.test(k) && SECRETISH.test(k)) report.argus.secretsInClient.push({ name: k, where: `${app.path}/${report.build.next!.file} env (inlined into every bundle)` });

  report.gaps = gapsOf(report);
  return report;
}

/* ------------------------------------------------------------------------------------- gaps */

function gapsOf(a: AppReport): Gap[] {
  const gaps: Gap[] = [];
  const has = (name: string): boolean => a.argus.packages.some((p) => p.name === name);
  const need = (pkgs: string[]): string[] => pkgs.filter((p) => !has(p));
  if (a.kind === 'next') {
    const missing = need(['@getargus/node', '@getargus/browser', '@getargus/build-tools']);
    if (missing.length) gaps.push({ id: 'deps', severity: 'high', message: `missing ${missing.join(', ')}`, fix: 'setup --preset next-trpc (installs them with the detected package manager)' });
  } else if (a.kind === 'expo' || a.kind === 'react-native') {
    const missing = need(a.kind === 'expo' ? ['@getargus/react-native', '@getargus/expo', '@getargus/build-tools'] : ['@getargus/react-native', '@getargus/build-tools']);
    if (missing.length) gaps.push({ id: 'deps', severity: 'high', message: `missing ${missing.join(', ')}`, fix: 'setup --preset expo-router' });
  } else {
    const missing = need(['@getargus/node']);
    if (missing.length) gaps.push({ id: 'deps', severity: 'high', message: `missing ${missing.join(', ')}`, fix: 'setup --preset node-bullmq' });
  }
  const absent = a.argus.packages.filter((p) => p.installed === null);
  if (absent.length) gaps.push({ id: 'not-installed', severity: 'medium', message: `declared but not installed (no node_modules entry, no lockfile entry): ${absent.map((p) => p.name).join(', ')}`, fix: 'run the package manager\'s install' });
  for (const e of a.entryPoints) {
    if (e.connected === 'yes') {
      if (e.order === 'later') gaps.push({ id: `order:${e.id}`, severity: 'medium', message: `${e.file}: Argus is initialised after other modules load; errors while they load are missed`, fix: 'import the init module first' });
      continue;
    }
    const sev: Gap['severity'] = e.role === 'script' ? 'low' : 'high';
    gaps.push({ id: `entry:${e.id}`, severity: sev, message: `${e.id.replace(/^process:/, '')} not connected — ${e.reason}`, fix: e.role === 'script' ? 'optional: a one-off script; add `--entry <file>` to connect it' : 'setup (adds the init / instrumentation)' });
  }
  if (a.argus.initCount > 1) {
    const byRuntime = new Map<string, number>();
    for (const s of a.argus.initSites) byRuntime.set(s.runtime, (byRuntime.get(s.runtime) ?? 0) + 1);
    for (const [rt, n] of byRuntime) if (n > 1) gaps.push({ id: `init-count:${rt}`, severity: 'medium', message: `${n} ${rt} init calls (${a.argus.initSites.filter((s) => s.runtime === rt).map((s) => `${s.file}:${s.line}`).join(', ')}): a second init replaces the first client`, fix: 'keep one init per process' });
  }
  if (a.argus.artifactUpload.state === 'missing') gaps.push({ id: 'artifacts', severity: 'high', message: `artifact upload missing: ${a.argus.artifactUpload.detail}`, fix: a.kind === 'next' ? 'setup wraps next.config with withArgus' : a.kind === 'node-service' ? 'start node with --enable-source-maps, or upload the maps' : 'setup --preset expo-router: the @getargus/expo plugin uploads symbols from every Release build, eas-build-on-success confirms it, argus:update publishes OTA updates with their maps' });
  if (a.argus.buildIdentity.state === 'missing' && a.argus.initCount > 0 && a.kind !== 'node-service') gaps.push({ id: 'identity', severity: 'high', message: a.argus.buildIdentity.detail, fix: a.kind === 'next' ? 'setup wraps next.config with withArgus' : 'setup wraps metro.config with withArgus' });
  if (a.kind === 'expo' && a.argus.packages.some((p) => p.name === '@getargus/expo') && !(a.build.expo?.plugins?.includes('@getargus/expo') || a.build.expo?.dynamicAddsArgusPlugin)) {
    gaps.push({ id: 'expo-plugin', severity: 'medium', message: '@getargus/expo config plugin not listed', fix: 'setup adds it to app.json plugins' });
  }
  for (const s of a.argus.secretsInClient) gaps.push({ id: `secret:${s.name}`, severity: 'high', message: `${s.name} (${s.where}) would be inlined into code clients download; upload / read / admin keys must stay on the server or in CI`, fix: 'rename it without the public prefix and read it only where builds run' });
  if (a.trpc && a.trpc.adapters.length > 0 && !a.trpc.adapters.some((x) => x.onError === 'argus') && a.trpc.argusMiddleware.length === 0) {
    gaps.push({ id: 'trpc', severity: 'high', message: `tRPC errors are not reported: ${a.trpc.adapters.map((x) => `${x.fn} in ${x.file}:${x.line} (onError: ${x.onError})`).join('; ')}; Next's onRequestError does not see them`, fix: 'setup adds onError: createTrpcOnError() (manual when the adapter has its own onError)' });
  }
  if (a.bullmq) {
    const plain = a.bullmq.workers.filter((w) => !w.instrumentWorker && !w.wrapProcessor);
    if (plain.length > 0) gaps.push({ id: 'bullmq', severity: 'high', message: `${plain.length} of ${a.bullmq.workers.length} BullMQ workers do not report job failures (no instrumentWorker / wrapProcessor)`, fix: a.bullmq.factories.length > 0 ? `setup instruments the factory ${a.bullmq.factories.map((f) => f.name).join(', ')}` : 'setup adds instrumentWorker()' });
  }
  for (const p of a.build.next?.dataClients?.patchedInInstrumentation ?? []) {
    const fn = p.call.slice(0, p.call.indexOf('('));
    gaps.push({
      id: `instrument-at-creation:${p.file}:${p.line}`,
      severity: 'medium',
      message: `${p.file}:${p.line} ${p.call} patches a ${fn === 'instrumentBullmq' ? 'module' : 'class'} from Next's instrumentation; Next bundles instrumentation.ts apart from the route handlers (webpack layers, serverExternalPackages), so the routes may use another copy of it that is not patched`,
      fix: `instrument the instance where it is created, in the module that creates it (one line covers every route that imports it): ${INSTANCE_FIX[fn] ?? 'instrument the client instance'}`,
    });
  }
  if (a.otherSdks.length > 0 && a.argus.initCount > 0) gaps.push({ id: 'other-sdk', severity: 'low', message: `also depends on ${a.otherSdks.join(', ')}: make sure only one global error handler is active per process`, fix: 'manual' });
  return gaps;
}

/* ------------------------------------------------------------------------------------- entry */

export interface DiscoverOptions {
  /** A directory inside the project (the workspace root or one app). */
  dir: string;
  /** Only these apps (name or path). */
  apps?: string[];
}

export function discover(options: DiscoverOptions): DiscoveryReport {
  const ws = readWorkspace(options.dir);
  const resolver = new Resolver(ws);
  const graph = new ModuleGraph(resolver);
  const apps: AppReport[] = [];
  const libraries: string[] = [];
  const start = resolve(options.dir);
  for (const p of ws.packages) {
    if (ws.kind !== 'single' && p.dir === ws.root) continue;
    if (options.apps && !options.apps.some((a) => a === p.pkg.name || a === p.path)) continue;
    // Pointed at one app inside a workspace: only that app.
    if (!options.apps && start !== ws.root && !(start === p.dir || start.startsWith(`${p.dir}/`))) continue;
    let kind = kindOf(p.pkg);
    if (!kind) {
      const services = Object.entries(p.pkg.scripts ?? {}).filter(([n, s]) => SERVICE_SCRIPTS.has(n) && processCommands(s).some((c) => c.runner !== 'next' && c.runner !== 'expo' && !!c.file));
      const docker = listDir(p.dir).some((f) => /^Dockerfile/.test(f) && dockerCommands(readText(join(p.dir, f)) ?? '').some((d) => processCommands(d.command).length > 0));
      if (services.length > 0 || docker) kind = 'node-service';
    }
    if (!kind) {
      libraries.push(p.path);
      continue;
    }
    apps.push(analyzeApp(ws, p, kind, graph));
  }
  const report: DiscoveryReport = {
    schemaVersion: DISCOVERY_SCHEMA_VERSION,
    tool: { name: '@getargus/build-tools', version: TOOL_VERSION },
    root: ws.root,
    workspace: { kind: ws.kind, packageManager: ws.packageManager ?? null, globs: ws.globs, problems: ws.problems },
    apps,
    libraries,
    summary: [],
  };
  report.summary = summarize(report);
  return report;
}

export const TOOL_VERSION: string = packageJson.version;

function summarize(r: DiscoveryReport): string[] {
  const out: string[] = [];
  const stack = new Set<string>();
  for (const a of r.apps) {
    stack.add(a.kind === 'next' ? 'Next.js' : a.kind === 'expo' ? (a.build.expo?.router ? 'Expo Router' : 'Expo') : a.kind === 'react-native' ? 'React Native' : 'Node');
    if (a.trpc) stack.add('tRPC');
    if (a.bullmq) stack.add('BullMQ');
  }
  out.push(`Found ${[...stack].join(' + ') || 'no app'} in ${r.apps.length} app(s)${r.workspace.packageManager ? ` (${r.workspace.packageManager.name}${r.workspace.kind !== 'single' ? ' workspace' : ''})` : ''}.`);
  for (const a of r.apps) {
    const eps = a.entryPoints;
    const services = eps.filter((e) => e.role !== 'script');
    const scripts = eps.filter((e) => e.role === 'script');
    const conn = (list: EntryPoint[]): string => `${list.filter((e) => e.connected === 'yes').length} of ${list.length}`;
    let line = `${a.path}: ${conn(services)} ${a.kind === 'node-service' ? 'service entry point(s)' : 'runtime entry point(s)'} connected`;
    if (scripts.length) line += `, ${conn(scripts)} script entry point(s)`;
    const und = eps.filter((e) => e.connected === 'undetermined').length;
    if (und) line += ` (${und} undetermined)`;
    if (a.bullmq?.workers.length) line += `; BullMQ workers reporting: ${a.bullmq.workers.filter((w) => w.instrumentWorker || w.wrapProcessor).length} of ${a.bullmq.workers.length}`;
    if (a.kind === 'expo' || a.kind === 'react-native') {
      const native = eps.find((e) => e.kind === 'native');
      line += `; native crash module ${native?.connected === 'yes' ? 'present' : 'missing'}, artifact upload ${a.argus.artifactUpload.state}`;
    } else if (a.argus.artifactUpload.state === 'missing') line += '; artifact upload missing';
    out.push(`${line}.`);
  }
  const flows = r.apps.flatMap((a) => a.flowSuggestions.slice(0, 1).map((f) => `${f.procedure} (${a.path})`));
  if (flows.length) out.push(`Guess: ${flows.join(', ')} look like core business actions worth tracking as critical flows (names only; you choose).`);
  return out;
}

/**
 * Whether a Release build of this Expo app uploads its own symbols: the @getargus/expo plugin
 * with `uploadSymbols` (default on) and @getargus/build-tools installed; for committed native
 * directories, whether the Xcode phase / Gradle apply is actually in them.
 */
export function mobileSymbolSteps(
  appDir: string,
  expo: { plugins?: string[] | undefined; argusPluginProps?: string[]; dynamicAddsArgusPlugin?: boolean } | undefined,
  pkg: { scripts?: Record<string, string> },
  hasExpoModule: boolean,
  hasBuildTools: boolean,
): { native: 'present' | 'missing'; detail: string; easHook: boolean; ota: boolean; evidence: string[] } {
  const evidence: string[] = [];
  const listed = !!(expo?.plugins?.includes('@getargus/expo') || expo?.dynamicAddsArgusPlugin);
  const appJson = readText(join(appDir, 'app.json')) ?? '';
  const disabled = /"uploadSymbols"\s*:\s*false/.test(appJson);
  const easHook = /argus-build\s+eas-build-hook/.test(pkg.scripts?.['eas-build-on-success'] ?? '');
  const ota = Object.values(pkg.scripts ?? {}).some((c) => /argus-build\s+eas-update/.test(c));
  if (easHook) evidence.push('package.json scripts.eas-build-on-success');
  // Committed native projects (no CNG): the plugin only reaches them through prebuild.
  const pbx = isDir(join(appDir, 'ios')) ? listDir(join(appDir, 'ios')).find((f) => f.endsWith('.xcodeproj')) : undefined;
  const iosPhase = pbx ? (readText(join(appDir, 'ios', pbx, 'project.pbxproj')) ?? '').includes('Argus: build identity and symbols') : undefined;
  const gradle = readText(join(appDir, 'android', 'app', 'build.gradle'));
  const androidApply = gradle === undefined ? undefined : gradle.includes('@getargus/expo/android/argus.gradle');
  if (iosPhase) evidence.push(`ios/${pbx}: Argus build phase`);
  if (androidApply) evidence.push('android/app/build.gradle: argus.gradle');
  const missing: string[] = [];
  if (!hasExpoModule) missing.push('@getargus/expo is not a dependency');
  else if (!listed) missing.push('the @getargus/expo config plugin is not listed');
  else if (disabled) missing.push('the @getargus/expo plugin has uploadSymbols: false');
  if (!hasBuildTools) missing.push('@getargus/build-tools is not installed (the build steps run argus-build)');
  if (iosPhase === false) missing.push('ios/ exists without the Argus build phase (run expo prebuild again)');
  if (androidApply === false) missing.push('android/app/build.gradle does not apply argus.gradle (run expo prebuild again)');
  if (missing.length) return { native: 'missing', detail: `Release builds do not upload their symbols: ${missing.join('; ')}`, easHook, ota, evidence };
  return { native: 'present', detail: 'every Release build gets its own artifact set id and uploads dSYMs / R8 mapping / .so / Hermes map from the Xcode phase and Gradle task of @getargus/expo when ARGUS_URL and ARGUS_UPLOAD_KEY are in the build environment', easHook, ota, evidence };
}

