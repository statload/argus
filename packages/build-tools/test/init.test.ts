import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { main } from '../src/cli';
import { detectProject, isGitIgnored, planInit, runInit, wrapNextConfig } from '../src/init';
import { cleanup, tree } from './util';

afterEach(cleanup);

const pkg = (extra: Record<string, unknown> = {}): string => JSON.stringify({ name: 'app', ...extra });
const NEXT = { dependencies: { next: '15.5.0', react: '19.0.0' } };
const DSN = 'https://argus_ingest_abc@ingest.example.com';

const nextApp = (files: Record<string, string> = {}): string =>
  tree({
    'package.json': pkg({ ...NEXT, devDependencies: { typescript: '5' } }),
    'tsconfig.json': '{}',
    'pnpm-lock.yaml': '',
    'src/app/page.tsx': 'export default function Page() { return null; }',
    'next.config.ts': "import type { NextConfig } from 'next';\n\nconst nextConfig: NextConfig = {\n  /* config options here */\n};\n\nexport default nextConfig;\n",
    '.gitignore': '/node_modules\n.env*\n!.env.example\n',
    ...files,
  });

const run = async (dir: string, ...argv: string[]): Promise<{ code: number; out: string }> => {
  const out: string[] = [];
  const code = await main(['init', ...argv], { cwd: dir, env: {}, out: (t) => out.push(t), err: (t) => out.push(t) });
  return { code, out: out.join('\n') };
};

/** Every file of the tree with its content, to compare before / after. */
const snapshot = (dir: string): Record<string, string> => {
  const out: Record<string, string> = {};
  const visit = (d: string, rel: string): void => {
    for (const e of readdirSync(d, { withFileTypes: true })) {
      if (e.isDirectory()) visit(join(d, e.name), `${rel}${e.name}/`);
      else out[`${rel}${e.name}`] = readFileSync(join(d, e.name), 'utf8');
    }
  };
  visit(dir, '');
  return out;
};

describe('init: detection', () => {
  it('Next: router, src/, language, config file and package manager', () => {
    expect(detectProject(nextApp())).toMatchObject({ kind: 'next', router: 'app', sourceDir: 'src', typescript: true, nextConfig: 'next.config.ts', packageManager: 'pnpm', nextVersion: [15, 5] });
    const js = tree({ 'package.json': pkg(NEXT), 'pages/index.js': '', 'next.config.js': 'module.exports = {}', 'yarn.lock': '' });
    expect(detectProject(js)).toMatchObject({ kind: 'next', router: 'pages', sourceDir: '', typescript: false, nextConfig: 'next.config.js', packageManager: 'yarn' });
    // A root `app` wins over `src/app`, as it does in Next.
    expect(detectProject(tree({ 'package.json': pkg(NEXT), 'app/page.js': '', 'src/app/page.js': '' })).sourceDir).toBe('');
  });

  it('Expo, bare React Native and Node (ESM / CommonJS); Next wins over the rest', () => {
    expect(detectProject(tree({ 'package.json': pkg({ dependencies: { expo: '57', 'react-native': '0.86' } }), 'bun.lock': '' }))).toMatchObject({ kind: 'expo', packageManager: 'bun' });
    expect(detectProject(tree({ 'package.json': pkg({ dependencies: { 'react-native': '0.86' } }) })).kind).toBe('react-native');
    expect(detectProject(tree({ 'package.json': pkg({ type: 'module' }), 'package-lock.json': '{}' }))).toMatchObject({ kind: 'node', esm: true, typescript: false, packageManager: 'npm' });
    expect(detectProject(tree({ 'package.json': pkg({ main: 'server.cjs' }), 'src/x.js': '' }))).toMatchObject({ kind: 'node', esm: false, sourceDir: 'src', main: 'server.cjs' });
    expect(detectProject(tree({ 'package.json': pkg({ dependencies: { next: '15', 'react-native': '0.86' } }) })).kind).toBe('next');
  });

  it('package manager: the packageManager field, else the nearest lockfile going up (workspace root)', () => {
    const root = tree({ 'yarn.lock': '', 'apps/web/package.json': pkg(NEXT), 'apps/api/package.json': pkg({ packageManager: 'pnpm@9.0.0' }) });
    expect(detectProject(join(root, 'apps/web')).packageManager).toBe('yarn');
    expect(detectProject(join(root, 'apps/api')).packageManager).toBe('pnpm');
  });

  it('needs a package.json in the directory itself', async () => {
    const res = await run(tree({ 'apps/web/package.json': pkg(NEXT) }));
    expect(res.code).toBe(2);
    expect(res.out).toMatch(/no package\.json in/);
  });
});

describe('init: Next.js', () => {
  it('--yes writes instrumentation files next to the app, wraps the config and lists the env names', async () => {
    const dir = nextApp();
    const { code, out } = await run(dir, '--yes');
    expect(code).toBe(0);
    expect(out).toMatch(/Argus init — Next\.js \(app router, src\/, TypeScript, pnpm\)/);

    const server = readFileSync(join(dir, 'src/instrumentation.ts'), 'utf8');
    expect(server).toContain("const { register } = await import('@argus-sdk/node/next');");
    expect(server).toContain('register({ artifactSetId: process.env.ARGUS_SERVER_ARTIFACT_SET_ID });');
    expect(server).toContain('export const onRequestError = async (...args: unknown[]) =>');
    const client = readFileSync(join(dir, 'src/instrumentation-client.ts'), 'utf8');
    expect(client).toContain("import { initClient } from '@argus-sdk/browser/next';");
    expect(client).toContain('initClient({ artifactSetId: process.env.NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID });');
    expect(client).toContain("export { onRouterTransitionStart } from '@argus-sdk/browser/next';");

    expect(readFileSync(join(dir, 'next.config.ts'), 'utf8')).toBe(
      "import { withArgus } from '@argus-sdk/build-tools/next';\nimport type { NextConfig } from 'next';\n\nconst nextConfig: NextConfig = {\n  /* config options here */\n};\n\nexport default withArgus(nextConfig);\n",
    );
    const example = readFileSync(join(dir, '.env.example'), 'utf8');
    for (const key of ['ARGUS_DSN=', 'NEXT_PUBLIC_ARGUS_DSN=', 'ARGUS_URL=', 'ARGUS_UPLOAD_KEY=']) expect(example).toMatch(new RegExp(`^${key}$`, 'm'));
    // No DSN given: no local env file, and the user is told what to set.
    expect(existsSync(join(dir, '.env.local'))).toBe(false);
    expect(out).toContain('pnpm add @argus-sdk/node @argus-sdk/browser @argus-sdk/build-tools');
    expect(out).toMatch(/Set ARGUS_DSN and NEXT_PUBLIC_ARGUS_DSN \(https:\/\/<ingest key>@<host>\)/);
    // What was printed is what was written.
    expect(out).toContain('created   src/instrumentation.ts');
    expect(out).toContain("- export default nextConfig;\n      + import { withArgus } from '@argus-sdk/build-tools/next';\n      + export default withArgus(nextConfig);");
  });

  it('JavaScript project without src/ or a config: .js files at the root and a new next.config.mjs', async () => {
    const dir = tree({ 'package.json': pkg(NEXT), 'app/page.js': '' });
    await run(dir, '--yes');
    expect(readFileSync(join(dir, 'instrumentation.js'), 'utf8')).toContain('export const onRequestError = async (...args) =>');
    expect(readFileSync(join(dir, 'instrumentation.js'), 'utf8')).not.toContain('unknown');
    expect(existsSync(join(dir, 'instrumentation-client.js'))).toBe(true);
    expect(readFileSync(join(dir, 'next.config.mjs'), 'utf8')).toBe("import { withArgus } from '@argus-sdk/build-tools/next';\n\nexport default withArgus({});\n");
  });

  it('without --yes (and without a terminal) and with --dry-run nothing is written, and the output shows every file in full', async () => {
    const dir = nextApp();
    const before = snapshot(dir);
    const preview = await run(dir);
    expect(snapshot(dir)).toEqual(before);
    expect(preview.out).toMatch(/Nothing was changed: 4 file\(s\) would be written\. Run again with --yes/);
    expect(preview.out).toContain('create    src/instrumentation.ts');
    expect(preview.out).toContain("initClient({ artifactSetId: process.env.NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID });");

    const dry = await run(dir, '--dry-run', '--yes', '--dsn', DSN);
    expect(snapshot(dir)).toEqual(before);
    expect(dry.out).toMatch(/Dry run: 5 file\(s\) would be written, nothing was changed\./);
    expect(dry.out).toContain(`ARGUS_DSN=${DSN}`);
  });

  it('never overwrites: existing instrumentation files and an unusual config are printed as snippets instead', async () => {
    const mine = 'export function register() { /* mine */ }\n';
    const config = "export default { reactStrictMode: true };\n";
    const dir = nextApp({ 'src/instrumentation.ts': mine, 'next.config.ts': config, '.env.example': 'DATABASE_URL=\nARGUS_DSN=\n' });
    const { out } = await run(dir, '--yes');
    expect(readFileSync(join(dir, 'src/instrumentation.ts'), 'utf8')).toBe(mine);
    expect(readFileSync(join(dir, 'next.config.ts'), 'utf8')).toBe(config);
    expect(out).toMatch(/manual {4}src\/instrumentation\.ts — exists and is not overwritten — merge this into it/);
    expect(out).toContain("const { register } = await import('@argus-sdk/node/next');");
    expect(out).toMatch(/manual {4}next\.config\.ts — its export is not a plain identifier/);
    expect(out).toContain('+ export default withArgus(<your config>);');
    // The other file is still created, and .env.example only gains what it lacks.
    expect(existsSync(join(dir, 'src/instrumentation-client.ts'))).toBe(true);
    expect(readFileSync(join(dir, '.env.example'), 'utf8').startsWith('DATABASE_URL=\nARGUS_DSN=\n\nNEXT_PUBLIC_ARGUS_DSN=\n# Build / CI only')).toBe(true);
    expect(readFileSync(join(dir, '.env.example'), 'utf8').match(/^ARGUS_DSN=/gm)).toHaveLength(1);
  });

  it('a second run changes nothing', async () => {
    const dir = nextApp();
    await run(dir, '--yes', '--dsn', DSN);
    const after = snapshot(dir);
    const again = await run(dir, '--yes', '--dsn', DSN);
    expect(snapshot(dir)).toEqual(after);
    expect(again.out).toContain('Nothing to write.');
    expect(again.out).toMatch(/ok {8}src\/instrumentation\.ts — already uses Argus/);
    expect(again.out).toMatch(/ok {8}next\.config\.ts — already wrapped with withArgus/);
    expect(again.out).not.toMatch(/created|appended|modified/);
  });

  it('--dsn goes to .env.local only when git ignores it; otherwise it is printed and no tracked file gets it', async () => {
    const ignored = nextApp();
    await run(ignored, '--yes', '--dsn', DSN);
    expect(readFileSync(join(ignored, '.env.local'), 'utf8')).toBe(`ARGUS_DSN=${DSN}\nNEXT_PUBLIC_ARGUS_DSN=${DSN}\n`);
    expect(readFileSync(join(ignored, '.env.example'), 'utf8')).not.toContain('argus_ingest_abc');

    const tracked = nextApp({ '.gitignore': 'node_modules\n' });
    const { out } = await run(tracked, '--yes', '--dsn', DSN);
    expect(existsSync(join(tracked, '.env.local'))).toBe(false);
    expect(out).toMatch(/manual {4}\.env\.local — not git-ignored, so the DSN was not written/);
    expect(out).toContain(`ARGUS_DSN=${DSN}`);
    for (const [file, content] of Object.entries(snapshot(tracked))) expect(content, file).not.toContain('argus_ingest_abc');

    expect((await run(ignored, '--dsn', 'not-a-dsn')).code).toBe(2);
  });

  it('asks once on a terminal and writes only on yes', async () => {
    const dir = nextApp();
    const asked: string[] = [];
    const out: string[] = [];
    const no = await runInit({ dir, out: (t) => out.push(t), confirm: async (q) => (asked.push(q), false) });
    expect(no.written).toEqual([]);
    expect(asked).toHaveLength(1);
    expect(existsSync(join(dir, 'src/instrumentation.ts'))).toBe(false);
    const yes = await runInit({ dir, out: () => {}, confirm: async () => true });
    expect(yes.written).toEqual(['src/instrumentation.ts', 'src/instrumentation-client.ts', 'next.config.ts', '.env.example']);
    // Nothing left to write: no question.
    await runInit({ dir, out: () => {}, confirm: async () => (asked.push('again'), true) });
    expect(asked).toHaveLength(1);
  });

  it('notes what an older Next cannot do', () => {
    const dir = tree({ 'package.json': pkg({ dependencies: { next: '^14.2.0' } }), 'app/page.js': '' });
    const steps = planInit({ dir }).nextSteps.join('\n');
    expect(steps).toMatch(/Next 14\.2 does not load instrumentation-client/);
    expect(steps).toMatch(/argus-build upload next --delete-maps/);
    expect(planInit({ dir: nextApp() }).nextSteps.join('\n')).not.toMatch(/does not load|no post-compile hook/);
  });
});

describe('init: wrapping next.config', () => {
  it('rewrites only a single `export default <identifier>` / `module.exports = <identifier>`', () => {
    expect(wrapNextConfig("/** @type {import('next').NextConfig} */\nconst nextConfig = {};\n\nmodule.exports = nextConfig\n")!.content).toBe(
      "const { withArgus } = require('@argus-sdk/build-tools/next');\n/** @type {import('next').NextConfig} */\nconst nextConfig = {};\n\nmodule.exports = withArgus(nextConfig);\n",
    );
    expect(wrapNextConfig('const c = {};\nexport default c;\n')!.content).toBe("import { withArgus } from '@argus-sdk/build-tools/next';\nconst c = {};\nexport default withArgus(c);\n");
    for (const source of [
      'export default { reactStrictMode: true };\n',
      'export default withBundleAnalyzer(nextConfig);\n',
      'export default async function config() { return {}; }\n',
      'module.exports = { a: 1 };\n',
      'module.exports = (phase) => ({});\n',
      'const c = {};\nexport const x = 1;\nmodule.exports = c;\n',
      '',
    ]) {
      expect(wrapNextConfig(source), source).toBeUndefined();
    }
  });
});

describe('init: Node', () => {
  it('ESM JavaScript: argus.js with an import, and the line for the entry file', async () => {
    const dir = tree({ 'package.json': pkg({ type: 'module', main: 'server.js' }), 'server.js': '' });
    const { out } = await run(dir, '--yes');
    expect(readFileSync(join(dir, 'argus.js'), 'utf8')).toMatch(/^\/\/ Argus[^\n]*\nimport \{ init \} from '@argus-sdk\/node';\n\ninit\(\);/);
    expect(out).toContain("import './argus.js';");
    expect(out).toContain('npm install @argus-sdk/node');
    expect(out).toMatch(/Argus init — Node\.js \(ESM, JavaScript, npm\)/);
    expect(readFileSync(join(dir, '.env.example'), 'utf8')).toMatch(/^ARGUS_DSN=$/m);
  });

  it('CommonJS, .mjs / .cjs entries and TypeScript pick the matching file and syntax', async () => {
    const cjs = tree({ 'package.json': pkg() });
    expect((await run(cjs, '--yes')).out).toContain("require('./argus.js');");
    expect(readFileSync(join(cjs, 'argus.js'), 'utf8')).toContain("const { init } = require('@argus-sdk/node');");

    const mjs = tree({ 'package.json': pkg({ main: 'index.mjs' }) });
    expect((await run(mjs, '--yes')).out).toContain("import './argus.mjs';");
    expect(readFileSync(join(mjs, 'argus.mjs'), 'utf8')).toContain("import { init } from '@argus-sdk/node';");

    const explicitCjs = tree({ 'package.json': pkg({ type: 'module', main: 'index.cjs' }) });
    expect((await run(explicitCjs, '--yes')).out).toContain("require('./argus.cjs');");
    expect(readFileSync(join(explicitCjs, 'argus.cjs'), 'utf8')).toContain('require(');

    const ts = tree({ 'package.json': pkg({ dependencies: { '@argus-sdk/node': '0.3.0' } }), 'tsconfig.json': '{ "compilerOptions": { "module": "NodeNext" } }', 'src/index.ts': '' });
    const res = await run(ts, '--yes');
    expect(readFileSync(join(ts, 'src/argus.ts'), 'utf8')).toContain("import { init } from '@argus-sdk/node';");
    expect(res.out).toContain("import './argus.js';"); // NodeNext wants the emitted name
    expect(res.out).not.toContain('Install the packages'); // already a dependency
  });

  it('does not overwrite an existing argus file, is idempotent, and keeps the DSN out of tracked files', async () => {
    const dir = tree({ 'package.json': pkg({ type: 'module' }), 'argus.js': '// mine\n', '.gitignore': '.env\n' });
    const first = await run(dir, '--yes', '--dsn', DSN);
    expect(readFileSync(join(dir, 'argus.js'), 'utf8')).toBe('// mine\n');
    expect(first.out).toMatch(/manual {4}argus\.js — exists and is not overwritten/);
    expect(readFileSync(join(dir, '.env'), 'utf8')).toBe(`ARGUS_DSN=${DSN}\n`);
    expect(first.out).toContain('node --env-file=.env');
    const after = snapshot(dir);
    await run(dir, '--yes', '--dsn', DSN);
    expect(snapshot(dir)).toEqual(after);
  });
});

describe('init: Expo / React Native', () => {
  it('prints the steps and edits nothing', async () => {
    const dir = tree({ 'package.json': pkg({ dependencies: { expo: '57', 'react-native': '0.86' } }), 'app.json': '{"expo":{}}', 'yarn.lock': '' });
    const before = snapshot(dir);
    const { code, out } = await run(dir, '--yes');
    expect(code).toBe(0);
    expect(snapshot(dir)).toEqual(before);
    expect(out).toContain('yarn add @argus-sdk/react-native @argus-sdk/expo @argus-sdk/build-tools expo-sqlite');
    expect(out).toContain('"plugins": [["@argus-sdk/expo", { "release": "app@1.0.0" }]]');
    expect(out).toContain("module.exports = withArgus(getDefaultConfig(__dirname));");
    expect(out).toContain('argus-build upload expo-export');
    expect(out).toContain('nothing is edited automatically');
  });
});

describe('init: git-ignore check outside a repository', () => {
  it('reads .gitignore patterns, including negation', () => {
    const dir = tree({ '.gitignore': '# local\n.env*\n!.env.example\n*.log\n' });
    expect(isGitIgnored(dir, '.env.local')).toBe(true);
    expect(isGitIgnored(dir, '.env.example')).toBe(false);
    expect(isGitIgnored(dir, 'debug.log')).toBe(true);
    expect(isGitIgnored(tree({}), '.env.local')).toBe(false);
  });
});
