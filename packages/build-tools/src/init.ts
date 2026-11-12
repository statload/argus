/**
 * `argus-build init` — sets a project up for Argus: detects Next.js / Expo-React Native / Node
 * from `package.json` in the working directory and writes the few files the SDK needs.
 *
 * Rules it never breaks: an existing file is not overwritten (the snippet to add is printed
 * instead), secrets never go into a tracked file, nothing is installed (the command is printed),
 * and a second run changes nothing.
 */
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { dirname, extname, join, resolve } from 'node:path';

export type ProjectKind = 'next' | 'expo' | 'react-native' | 'node';
export type PackageManager = 'pnpm' | 'yarn' | 'npm' | 'bun';

export interface ProjectInfo {
  kind: ProjectKind;
  dir: string;
  /** Package name from `package.json`, for messages only. */
  name: string | undefined;
  typescript: boolean;
  /** `"type": "module"` in package.json. */
  esm: boolean;
  packageManager: PackageManager;
  /** All dependency names (dependencies + devDependencies). */
  deps: Set<string>;
  /** Next: `src` when the app lives in `src/`, else ``. Node: `src` when that directory exists. */
  sourceDir: string;
  /** Next only. */
  router?: 'app' | 'pages' | undefined;
  nextConfig?: string | undefined;
  /** Next only: `[major, minor]` of the installed (else declared) version. */
  nextVersion?: [number, number] | undefined;
  /** Node only: `main` of package.json when it names a file. */
  main?: string | undefined;
}

interface PackageJson {
  name?: unknown;
  type?: unknown;
  main?: unknown;
  packageManager?: unknown;
  dependencies?: Record<string, string>;
  devDependencies?: Record<string, string>;
}

const isDir = (p: string): boolean => existsSync(p) && statSync(p).isDirectory();

const LOCKFILES: [string, PackageManager][] = [
  ['pnpm-lock.yaml', 'pnpm'],
  ['yarn.lock', 'yarn'],
  ['bun.lockb', 'bun'],
  ['bun.lock', 'bun'],
  ['package-lock.json', 'npm'],
];

/** Lockfile next to package.json, else in a parent (a workspace keeps one lockfile at its root). */
export function detectPackageManager(dir: string, pkg: PackageJson = {}): PackageManager {
  const declared = typeof pkg.packageManager === 'string' ? /^(pnpm|yarn|npm|bun)@/.exec(pkg.packageManager)?.[1] : undefined;
  if (declared) return declared as PackageManager;
  for (let d = resolve(dir); ; d = dirname(d)) {
    for (const [file, pm] of LOCKFILES) if (existsSync(join(d, file))) return pm;
    if (dirname(d) === d) return 'npm';
  }
}

function versionOf(dir: string, declared: string | undefined): [number, number] | undefined {
  let version: string | undefined;
  try {
    version = (JSON.parse(readFileSync(join(dir, 'node_modules/next/package.json'), 'utf8')) as { version?: string }).version;
  } catch {
    version = declared;
  }
  const m = /(\d+)(?:\.(\d+))?/.exec(version ?? '');
  return m ? [Number(m[1]), Number(m[2] ?? 0)] : undefined;
}

/** Reads `package.json` in `dir` (only there: in a monorepo, run it inside the app's package). */
export function detectProject(dir: string): ProjectInfo {
  const root = resolve(dir);
  const pkgPath = join(root, 'package.json');
  if (!existsSync(pkgPath)) throw new Error(`no package.json in ${root} — run this in the directory of the app (in a monorepo: the app's own package)`);
  let pkg: PackageJson;
  try {
    pkg = JSON.parse(readFileSync(pkgPath, 'utf8')) as PackageJson;
  } catch (e) {
    throw new Error(`cannot read ${pkgPath}: ${e instanceof Error ? e.message : String(e)}`);
  }
  const deps = new Set([...Object.keys(pkg.dependencies ?? {}), ...Object.keys(pkg.devDependencies ?? {})]);
  const info: ProjectInfo = {
    kind: deps.has('next') ? 'next' : deps.has('expo') ? 'expo' : deps.has('react-native') ? 'react-native' : 'node',
    dir: root,
    name: typeof pkg.name === 'string' ? pkg.name : undefined,
    typescript: existsSync(join(root, 'tsconfig.json')) || deps.has('typescript'),
    esm: pkg.type === 'module',
    packageManager: detectPackageManager(root, pkg),
    deps,
    sourceDir: '',
  };
  if (info.kind === 'next') {
    // Next ignores `src/app` when a root `app` (or `pages`) exists.
    const rootRouter = isDir(join(root, 'app')) || isDir(join(root, 'pages'));
    const src = !rootRouter && (isDir(join(root, 'src/app')) || isDir(join(root, 'src/pages')));
    info.sourceDir = src ? 'src' : '';
    info.router = isDir(join(root, info.sourceDir, 'app')) ? 'app' : isDir(join(root, info.sourceDir, 'pages')) ? 'pages' : 'app';
    info.nextConfig = ['next.config.ts', 'next.config.mjs', 'next.config.js', 'next.config.cjs'].find((f) => existsSync(join(root, f)));
    info.nextVersion = versionOf(root, pkg.dependencies?.next ?? pkg.devDependencies?.next);
  } else if (info.kind === 'node') {
    info.sourceDir = isDir(join(root, 'src')) ? 'src' : '';
    info.main = typeof pkg.main === 'string' ? pkg.main : undefined;
  }
  return info;
}

/* ------------------------------------------------------------------ templates */

export function nextInstrumentation(typescript: boolean): string {
  const args = typescript ? '...args: unknown[]' : '...args';
  const call = typescript ? '(onRequestError as (...a: unknown[]) => Promise<void>)(...args)' : 'onRequestError(...args)';
  return `// Argus server-side capture. Next calls register() once per server process.
export async function register() {
  if (process.env.NEXT_RUNTIME === 'nodejs') {
    const { register } = await import('@argus-sdk/node/next');
    // DSN, environment and release are read from ARGUS_DSN / ARGUS_ENVIRONMENT / ARGUS_RELEASE.
    register({ artifactSetId: process.env.ARGUS_SERVER_ARTIFACT_SET_ID });
  }
}

// Errors of server components, route handlers and server actions.
export const onRequestError = async (${args}) => {
  if (process.env.NEXT_RUNTIME === 'nodejs') {
    const { onRequestError } = await import('@argus-sdk/node/next');
    return ${call};
  }
};
`;
}

export function nextInstrumentationClient(): string {
  return `// Argus browser capture; Next loads this file before the app hydrates.
import { initClient } from '@argus-sdk/browser/next';

// The DSN is read from NEXT_PUBLIC_ARGUS_DSN (inlined at build time).
initClient({ artifactSetId: process.env.NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID });

export { onRouterTransitionStart } from '@argus-sdk/browser/next';
`;
}

export function nodeSetup(style: 'esm' | 'cjs'): string {
  const load = style === 'esm' ? "import { init } from '@argus-sdk/node';" : "const { init } = require('@argus-sdk/node');";
  return `// Argus: load this file first in the entry file, so capture is installed before anything else runs.
${load}

init(); // reads ARGUS_DSN, ARGUS_ENVIRONMENT (else NODE_ENV) and ARGUS_RELEASE
`;
}

const WITH_ARGUS_IMPORT = "import { withArgus } from '@argus-sdk/build-tools/next';";
const WITH_ARGUS_REQUIRE = "const { withArgus } = require('@argus-sdk/build-tools/next');";

/**
 * Wraps the exported config with `withArgus` when the file ends in the one shape that can be
 * rewritten without parsing JavaScript: a single `export default <identifier>` or
 * `module.exports = <identifier>`. Anything else returns undefined and is left to the user.
 */
export function wrapNextConfig(source: string): { content: string; removed: string; added: string[] } | undefined {
  const esm = [...source.matchAll(/^export default ([A-Za-z_$][\w$]*);?[ \t]*$/gm)];
  const cjs = [...source.matchAll(/^module\.exports = ([A-Za-z_$][\w$]*);?[ \t]*$/gm)];
  if (esm.length + cjs.length !== 1) return undefined;
  const isEsm = esm.length === 1;
  // A second export form anywhere means the file is not as simple as it looks.
  if (isEsm ? /\bmodule\.exports\b/.test(source) : /^export /m.test(source)) return undefined;
  const m = (isEsm ? esm : cjs)[0]!;
  const wrapped = isEsm ? `export default withArgus(${m[1]});` : `module.exports = withArgus(${m[1]});`;
  const header = isEsm ? WITH_ARGUS_IMPORT : WITH_ARGUS_REQUIRE;
  const body = source.slice(0, m.index) + wrapped + source.slice(m.index! + m[0].length);
  return { content: `${header}\n${body}`, removed: m[0], added: [header, wrapped] };
}

/* -------------------------------------------------------------------- planning */

export interface InitAction {
  /** `create`/`append`/`modify` write; `ok` is already in place; `manual` is printed for the user to do. */
  type: 'create' | 'append' | 'modify' | 'ok' | 'manual';
  /** Path relative to the project directory. */
  file: string;
  /** One line: what and why. */
  summary: string;
  /** create: the whole file. append: the text added at the end. modify: the whole new file. */
  content?: string;
  /** What is shown for the action: the new file, the appended lines, a diff or a snippet. */
  preview?: string;
}

export interface InitPlan {
  project: ProjectInfo;
  actions: InitAction[];
  /** Missing packages, as the command for the project's package manager. */
  install: string | undefined;
  /** What is left for the user, in order. */
  nextSteps: string[];
}

const DSN_FORM = 'https://<ingest key>@<host>';
const RE_DSN = /^https?:\/\/[^@\s/]+@[^@\s/]+/;

function read(dir: string, file: string): string | undefined {
  try {
    return readFileSync(join(dir, file), 'utf8');
  } catch {
    return undefined;
  }
}

function installCommand(pm: PackageManager, packages: string[]): string {
  return `${pm === 'npm' ? 'npm install' : `${pm} add`} ${packages.join(' ')}`;
}

/** Keys of an env file that are missing from `existing`, as the block to append. */
function envBlock(existing: string | undefined, entries: [key: string, value: string, comment?: string][]): { text: string; keys: string[] } {
  const has = (key: string): boolean => new RegExp(`^\\s*(?:export\\s+)?${key}\\s*=`, 'm').test(existing ?? '');
  const lines: string[] = [];
  const keys: string[] = [];
  for (const [key, value, comment] of entries) {
    if (has(key)) continue;
    if (comment) lines.push(`# ${comment}`);
    lines.push(`${key}=${value}`);
    keys.push(key);
  }
  if (keys.length === 0) return { text: '', keys };
  const lead = existing === undefined || existing === '' ? '' : existing.endsWith('\n') ? '\n' : '\n\n';
  return { text: `${lead}${lines.join('\n')}\n`, keys };
}

function envAction(dir: string, file: string, entries: [string, string, string?][], why: string): InitAction {
  const existing = read(dir, file);
  const block = envBlock(existing, entries);
  if (block.keys.length === 0) return { type: 'ok', file, summary: 'already lists the Argus variables' };
  return {
    type: existing === undefined ? 'create' : 'append',
    file,
    summary: `${block.keys.join(', ')} — ${why}`,
    content: block.text,
    preview: block.text.trim(),
  };
}

/** True when git (or, outside a repository, `.gitignore` in the project) ignores the file. */
export function isGitIgnored(dir: string, file: string): boolean {
  const git = spawnSync('git', ['check-ignore', '-q', file], { cwd: dir, stdio: 'ignore' });
  if (git.status === 0) return true;
  if (git.status === 1) return false;
  // Not a repository (yet) or no git: read the project's own .gitignore, basename patterns only.
  let ignored = false;
  for (const raw of (read(dir, '.gitignore') ?? '').split('\n')) {
    const line = raw.trim();
    if (!line || line.startsWith('#')) continue;
    const negated = line.startsWith('!');
    const pattern = line.replace(/^!/, '').replace(/^\//, '');
    if (pattern.includes('/')) continue;
    const escaped = pattern.replace(/[.+^$(){}|[\]\\]/g, '\\$&');
    const re = new RegExp(`^${escaped.replace(/\*/g, '.*').replace(/\?/g, '.')}$`);
    if (re.test(file)) ignored = !negated;
  }
  return ignored;
}

/** The DSN goes into a git-ignored local env file; if that cannot be guaranteed it is only printed. */
function dsnAction(dir: string, file: string, entries: [string, string][]): InitAction {
  const existing = read(dir, file);
  const block = envBlock(existing, entries);
  if (block.keys.length === 0) return { type: 'ok', file, summary: `already sets ${entries.map(([k]) => k).join(', ')}` };
  if (!isGitIgnored(dir, file)) {
    return {
      type: 'manual',
      file,
      summary: `not git-ignored, so the DSN was not written — add "${file}" to .gitignore, then put this in it`,
      preview: block.text.trim(),
    };
  }
  return { type: existing === undefined ? 'create' : 'append', file, summary: `${block.keys.join(', ')} (git-ignored)`, content: block.text, preview: block.text.trim() };
}

const USES_ARGUS = /@argus-sdk\//;

function sourceFile(dir: string, candidates: string[], create: string, content: string, summary: string): InitAction {
  const existing = candidates.find((f) => existsSync(join(dir, f)));
  if (!existing) return { type: 'create', file: create, summary, content, preview: content.trimEnd() };
  if (USES_ARGUS.test(read(dir, existing) ?? '')) return { type: 'ok', file: existing, summary: 'already uses Argus' };
  return { type: 'manual', file: existing, summary: 'exists and is not overwritten — merge this into it', preview: content.trimEnd() };
}

function planNextProject(p: ProjectInfo, dsn: string | undefined): InitPlan {
  const ext = p.typescript ? 'ts' : 'js';
  const at = (name: string): string => (p.sourceDir ? `${p.sourceDir}/${name}` : name);
  const variants = (base: string): string[] => ['ts', 'tsx', 'js', 'jsx', 'mjs'].flatMap((e) => [`${base}.${e}`, `src/${base}.${e}`]);
  const actions: InitAction[] = [
    sourceFile(p.dir, variants('instrumentation'), at(`instrumentation.${ext}`), nextInstrumentation(p.typescript), 'server capture: register() + onRequestError'),
    sourceFile(p.dir, variants('instrumentation-client'), at(`instrumentation-client.${ext}`), nextInstrumentationClient(), 'browser capture: initClient()'),
  ];

  if (!p.nextConfig) {
    const content = `${WITH_ARGUS_IMPORT}\n\nexport default withArgus({});\n`;
    actions.push({ type: 'create', file: 'next.config.mjs', summary: 'build id + source map upload: withArgus()', content, preview: content.trimEnd() });
  } else {
    const source = read(p.dir, p.nextConfig) ?? '';
    const wrapped = /\bwithArgus\b/.test(source) ? undefined : wrapNextConfig(source);
    if (/\bwithArgus\b/.test(source)) actions.push({ type: 'ok', file: p.nextConfig, summary: 'already wrapped with withArgus' });
    else if (wrapped) {
      actions.push({
        type: 'modify',
        file: p.nextConfig,
        summary: 'wrap the exported config with withArgus()',
        content: wrapped.content,
        preview: [`- ${wrapped.removed}`, ...wrapped.added.map((l) => `+ ${l}`)].join('\n'),
      });
    } else {
      const cjs = /\bmodule\.exports\b/.test(source);
      actions.push({
        type: 'manual',
        file: p.nextConfig,
        summary: 'its export is not a plain identifier, so it was left alone — wrap it yourself',
        preview: cjs
          ? `+ ${WITH_ARGUS_REQUIRE}\n- module.exports = <your config>;\n+ module.exports = withArgus(<your config>);`
          : `+ ${WITH_ARGUS_IMPORT}\n- export default <your config>;\n+ export default withArgus(<your config>);`,
      });
    }
  }

  actions.push(
    envAction(
      p.dir,
      '.env.example',
      [
        ['ARGUS_DSN', '', `Argus (${DSN_FORM}). The browser needs the same value under the NEXT_PUBLIC_ name.`],
        ['NEXT_PUBLIC_ARGUS_DSN', ''],
        ['ARGUS_URL', '', 'Build / CI only: with both set, `next build` uploads source maps. An upload key, never the ingest key.'],
        ['ARGUS_UPLOAD_KEY', ''],
      ],
      'names only, no values',
    ),
  );
  if (dsn) actions.push(dsnAction(p.dir, '.env.local', [['ARGUS_DSN', dsn], ['NEXT_PUBLIC_ARGUS_DSN', dsn]]));

  const missing = ['@argus-sdk/node', '@argus-sdk/browser', '@argus-sdk/build-tools'].filter((d) => !p.deps.has(d));
  const nextSteps: string[] = [];
  if (!dsn) nextSteps.push(`Set ARGUS_DSN and NEXT_PUBLIC_ARGUS_DSN (${DSN_FORM}) in .env.local and in your deployment.`);
  else nextSteps.push('Set ARGUS_DSN and NEXT_PUBLIC_ARGUS_DSN in your deployment too (.env.local is for this machine).');
  nextSteps.push('Set ARGUS_URL and ARGUS_UPLOAD_KEY where `next build` runs (CI): source maps are then uploaded at the end of the build.');
  const v = p.nextVersion;
  if (v && (v[0] < 15 || (v[0] === 15 && v[1] < 3))) nextSteps.push(`Next ${v.join('.')} does not load instrumentation-client (15.3+): import that file from your earliest client entry instead.`);
  if (v && (v[0] < 15 || (v[0] === 15 && v[1] < 4))) nextSteps.push(`Next ${v.join('.')} has no post-compile hook (15.4+): run \`argus-build upload next --delete-maps\` after \`next build\`.`);
  if (p.router === 'app') nextSteps.push("Optional: report render errors from app/error.tsx and app/global-error.tsx with captureNextError (see '@argus-sdk/browser/next').");
  return { project: p, actions, install: missing.length > 0 ? installCommand(p.packageManager, missing) : undefined, nextSteps };
}

function planNodeProject(p: ProjectInfo, dsn: string | undefined): InitPlan {
  // Follow the entry file when it says which module system is in use; `.js` follows package.json.
  const mainExt = extname(p.main ?? '');
  const ext = p.typescript ? '.ts' : mainExt === '.mjs' || mainExt === '.cjs' ? mainExt : '.js';
  const style: 'esm' | 'cjs' = ext === '.mjs' ? 'esm' : ext === '.cjs' ? 'cjs' : p.typescript || p.esm ? 'esm' : 'cjs';
  const at = (name: string): string => (p.sourceDir ? `${p.sourceDir}/${name}` : name);
  const variants = ['.ts', '.js', '.mjs', '.cjs'].flatMap((e) => [`argus${e}`, `src/argus${e}`]);
  const setup = sourceFile(p.dir, variants, at(`argus${ext}`), nodeSetup(style), 'init() from the environment');
  const actions: InitAction[] = [
    setup,
    envAction(p.dir, '.env.example', [['ARGUS_DSN', '', `Argus (${DSN_FORM})`], ['ARGUS_RELEASE', '', 'Optional: what the dashboard shows as the version, e.g. api@1.2.0']], 'names only, no values'),
  ];
  if (dsn) actions.push(dsnAction(p.dir, '.env', [['ARGUS_DSN', dsn]]));

  // TypeScript resolves './argus' except under node16/nodenext, where the emitted name is required.
  const nodeNext = /"module(?:Resolution)?"\s*:\s*"node(?:16|next)"/i.test(read(p.dir, 'tsconfig.json') ?? '');
  const base = setup.file.replace(/^src\//, '');
  const specifier = p.typescript ? (nodeNext ? './argus.js' : './argus') : `./${base}`;
  const line = style === 'esm' ? `import '${specifier}';` : `require('${specifier}');`;
  const entry = p.main ?? (p.sourceDir ? `${p.sourceDir}/index${ext}` : `index${ext}`);
  const nextSteps = [
    `Make this the first line of your entry file (${entry}; adjust the path if the entry is in another directory):\n\n      ${line}\n`,
    dsn
      ? 'Node does not read .env by itself: start with `node --env-file=.env …` or export ARGUS_DSN in the process environment.'
      : `Set ARGUS_DSN (${DSN_FORM}) in the process environment. Without it the SDK is disabled and every call is a no-op.`,
  ];
  const missing = ['@argus-sdk/node'].filter((d) => !p.deps.has(d));
  return { project: p, actions, install: missing.length > 0 ? installCommand(p.packageManager, missing) : undefined, nextSteps };
}

function planMobileProject(p: ProjectInfo): InitPlan {
  const expo = p.kind === 'expo';
  const wanted = expo ? ['@argus-sdk/react-native', '@argus-sdk/expo', '@argus-sdk/build-tools', 'expo-sqlite'] : ['@argus-sdk/react-native', '@argus-sdk/build-tools'];
  const missing = wanted.filter((d) => !p.deps.has(d));
  const metro = expo
    ? "const { getDefaultConfig } = require('expo/metro-config');\n      const { withArgus } = require('@argus-sdk/build-tools/metro');\n      module.exports = withArgus(getDefaultConfig(__dirname));"
    : "const { withArgus } = require('@argus-sdk/build-tools/metro');\n      module.exports = withArgus(<your metro config>);";
  const nextSteps = [
    ...(expo
      ? [`app.json — add the config plugin (native crash capture; needs a development or release build, not Expo Go):\n\n      "plugins": [["@argus-sdk/expo", { "release": "${p.name ?? 'app'}@1.0.0" }]]\n`]
      : ['Native crash capture needs @argus-sdk/expo, an Expo module: add it once the project has expo-modules-core; JS errors work without it.']),
    `metro.config.js — compile the build's artifact set id into the bundle:\n\n      ${metro}\n`,
    `Entry file (before anything else of the app is imported):\n\n      import { init } from '@argus-sdk/react-native';\n      init({ dsn: '${DSN_FORM}', release: '${p.name ?? 'app'}@1.0.0' });\n`,
    'Add `.argus/` to .gitignore (generated by the Metro helper).',
    'After `expo export` / an EAS build, upload the source maps (ARGUS_URL and ARGUS_UPLOAD_KEY in the environment):\n\n      npx argus-build upload expo-export --ios-set-id "$ARGUS_ARTIFACT_SET_ID_IOS" --android-set-id "$ARGUS_ARTIFACT_SET_ID_ANDROID"\n',
  ];
  return { project: p, actions: [], install: missing.length > 0 ? installCommand(p.packageManager, missing) : undefined, nextSteps };
}

export interface InitOptions {
  /** Project directory. Default `process.cwd()`. */
  dir?: string;
  /** Written to a git-ignored local env file (`.env.local` for Next, `.env` for Node); never to a tracked file. */
  dsn?: string;
}

/** Decides what to do. Reads the project, writes nothing. */
export function planInit(options: InitOptions = {}): InitPlan {
  if (options.dsn !== undefined && !RE_DSN.test(options.dsn)) throw new Error(`--dsn must look like ${DSN_FORM}`);
  const project = detectProject(options.dir ?? process.cwd());
  if (project.kind === 'next') return planNextProject(project, options.dsn);
  if (project.kind === 'node') return planNodeProject(project, options.dsn);
  // Native config is never edited: an app.json / metro.config change deserves a human eye.
  return planMobileProject(project);
}

/** Applies the writing actions of a plan. Refuses to replace a file that appeared since planning. */
export function applyInit(plan: InitPlan): string[] {
  const written: string[] = [];
  for (const a of plan.actions) {
    if (a.content === undefined || a.type === 'ok' || a.type === 'manual') continue;
    const path = join(plan.project.dir, a.file);
    if (a.type === 'create') {
      mkdirSync(dirname(path), { recursive: true });
      // `wx`: fails instead of overwriting.
      writeFileSync(path, a.content, { flag: 'wx' });
    } else if (a.type === 'append') writeFileSync(path, a.content, { flag: 'a' });
    else writeFileSync(path, a.content);
    written.push(a.file);
  }
  return written;
}

/* ------------------------------------------------------------------- rendering */

const KIND_LABEL: Record<ProjectKind, string> = { next: 'Next.js', expo: 'Expo', 'react-native': 'React Native', node: 'Node.js' };

export function describeProject(p: ProjectInfo): string {
  const parts: string[] = [];
  if (p.kind === 'next') parts.push(`${p.router} router`, p.sourceDir ? 'src/' : 'no src/');
  if (p.kind === 'node') parts.push(p.typescript || p.esm ? 'ESM' : 'CommonJS');
  if (p.kind === 'next' || p.kind === 'node') parts.push(p.typescript ? 'TypeScript' : 'JavaScript');
  parts.push(p.packageManager);
  return `${KIND_LABEL[p.kind]} (${parts.join(', ')})`;
}

const indent = (text: string): string =>
  text
    .split('\n')
    .map((l) => (l ? `      ${l}` : ''))
    .join('\n');

type RenderMode = 'applied' | 'dry-run' | 'preview';
const isWrite = (a: InitAction): boolean => a.type === 'create' || a.type === 'append' || a.type === 'modify';

/** What was found and every file with exactly what goes into it. */
function renderActions(plan: InitPlan, mode: RenderMode): string {
  const out: string[] = [`Argus init — ${describeProject(plan.project)} in ${plan.project.dir}`, ''];
  const done = mode === 'applied';
  const verb: Record<InitAction['type'], string> = {
    create: done ? 'created ' : 'create  ',
    append: done ? 'appended' : 'append  ',
    modify: done ? 'modified' : 'modify  ',
    ok: 'ok      ',
    manual: 'manual  ',
  };
  for (const a of plan.actions) {
    out.push(`  ${verb[a.type]}  ${a.file} — ${a.summary}`);
    if (a.preview) out.push('', indent(a.preview), '');
  }
  return out.join('\n').replace(/\n{3,}/g, '\n\n').trimEnd();
}

/** What happened to the files, the install command and the steps left to the user. */
function renderOutcome(plan: InitPlan, mode: RenderMode): string {
  const out: string[] = [];
  const writes = plan.actions.filter(isWrite).length;
  if (plan.actions.length > 0) {
    if (writes === 0) out.push('Nothing to write.');
    else if (mode === 'applied') out.push(`${writes} file(s) written.`);
    else if (mode === 'dry-run') out.push(`Dry run: ${writes} file(s) would be written, nothing was changed.`);
    else out.push(`Nothing was changed: ${writes} file(s) would be written. Run again with --yes to write them.`);
    out.push('');
  }
  if (plan.install) out.push('Install the packages:', '', `      ${plan.install}`, '');
  if (plan.nextSteps.length > 0) {
    out.push(plan.actions.length > 0 ? 'Then:' : 'Steps (nothing is edited automatically for a native app):', '');
    plan.nextSteps.forEach((s, n) => out.push(`  ${n + 1}. ${s}`));
  }
  return out.join('\n').replace(/\n{3,}/g, '\n\n').trimEnd();
}

/** The full report of a plan. */
export function renderInit(plan: InitPlan, mode: RenderMode): string {
  return `${renderActions(plan, mode)}\n\n${renderOutcome(plan, mode)}`;
}

export interface RunInitOptions extends InitOptions {
  /** Write without asking. */
  yes?: boolean;
  /** Never write. Wins over `yes`. */
  dryRun?: boolean;
  /** Asked once when neither flag is given and there is something to write. Absent: do not ask, do not write. */
  confirm?: (question: string) => Promise<boolean>;
  out?: (text: string) => void;
}

/** Plan, show, and write when allowed. Returns the plan and the files written. */
export async function runInit(options: RunInitOptions = {}): Promise<{ plan: InitPlan; written: string[] }> {
  const out = options.out ?? ((t: string) => void process.stdout.write(`${t}\n`));
  const plan = planInit(options);
  let apply = !!options.yes && !options.dryRun;
  if (!apply && !options.dryRun && options.confirm && plan.actions.some(isWrite)) {
    // Shown before the question, so the answer is about exactly these files.
    out(renderActions(plan, 'preview'));
    apply = await options.confirm('\nWrite these files? [y/N] ');
    const written = apply ? applyInit(plan) : [];
    out(`\n${renderOutcome(plan, apply ? 'applied' : 'preview')}`);
    return { plan, written };
  }
  const written = apply ? applyInit(plan) : [];
  out(renderInit(plan, apply ? 'applied' : options.dryRun ? 'dry-run' : 'preview'));
  return { plan, written };
}
