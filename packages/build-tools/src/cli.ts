/**
 * `argus-build` — project setup (`init`), id generation, artifact discovery (`collect`) and the
 * upload step (`upload`: HTTP from Node for JS sets, the Rust `argus` binary for native symbols).
 */
import { readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, relative, resolve, sep } from 'node:path';
import { isDir, isFile } from './setup/fsx';
import { createInterface } from 'node:readline';
import {
  browserSourceMaps,
  formatCommand,
  manifestName,
  planExpoExport,
  planFiles,
  planNative,
  planNext,
  uploadArgs,
  type ExpoExportPlanOptions,
  type MobilePlatform,
  type UploadMeta,
  type UploadPlan,
} from './collect';
import { uploadCommits, type CommitIdentity, type UploadCommitsOptions } from './commits';
import { newArtifactSetId, writeArtifactSetModule, type BuildPlatform } from './ids';
import { runInit, type RunInitOptions } from './init';
import { discover } from './setup/discover';
import { VERIFY_MARKERS } from './setup/templates';
import { checkAppError, checkDsn, checkIngest, checkReadKey, checkSymbolication, checkTraceLink, markerLine, renderChecks, triggerBrowserCheck, triggerServerCheck, type CheckResult, type VerifyContext } from './setup/verify';
import { applySetup, planSetup, renderPlan, undoSetup, PRESETS, type Preset, type SetupOptions } from './setup/setup';
import { renderDiscovery } from './setup/report';
import { renderDoctor, runDoctor, type DoctorOptions } from './setup/doctor';
import { proofReport, proveRelease, renderProof, type ProofPlatform } from './setup/release-proof';
import { runUploads, type RunOptions } from './upload';
import { easBuildHook, easUpdate, gradleHook, retryFromRecord, uploadPolicy, xcodeHook, type HookIo, type UploadPolicy } from './mobile';

export const USAGE = `argus-build <command>

  init [--dsn <dsn>] [--yes] [--dry-run] [--dir <project>]
                                            set a Next.js / Node / Expo project up for Argus: prints every file it
                                            would write; writes with --yes (or after asking, on a terminal); never
                                            overwrites a file, never installs anything
  discover [--dir <path>] [--app <name,…>] [--json]
                                            read-only: apps, versions against the support matrix, entry points and
                                            whether Argus reaches them, tRPC procedures, BullMQ workers, build config,
                                            artifact upload, DSN wiring, flow suggestions (guesses). No network.
  setup [--dir <app>] [--preset next-trpc|node-bullmq|expo-router] [--dry-run | --yes] [--no-install]
        [--packages-from <dir of .tgz>] [--browser-dsn runtime|build] [--with-verify-route]
        [--entry <file>]… [--flow <procedure>]… [--json] | --undo
                                            proposes the changes for every gap as a diff; --yes applies them inside the
                                            app only, journaled in .argus/setup/; a second run changes nothing; --undo
                                            restores the files of the last run. Configs it cannot parse are not edited.
  verify [--dir <app>] [--dsn <dsn>] [--url <api>] [--project <slug>] [--app-url <url>] [--browser <chrome>]
         [--expect "<title>@<file>[:<line>]"]… [--timeout <s>] [--json]
                                            sends a labelled test error and checks what arrived: release, source line,
                                            browser → backend trace; prints the issue links. Read key: $ARGUS_API_KEY
  doctor [--dir <app>] [--dsn <dsn>] [--url <api>] [--project <slug>] [--app-url <url>] [--browser <chrome>]
         [--diagnostics <getDiagnostics() JSON file>] [--event <id> | --issue <id>] [--release <r>] [--platform <p>]
         [--click <css selector>]… [--page-wait <s>] [--minutes <n>] [--json]
                                            why does Argus not show the error? One report from the app's code, the
                                            network path (DSN, key, CORS, CSP), the SDK inside the running app and the
                                            server (what arrived, what was refused, the worker): pass / warn / fail /
                                            unknown, each failure with a fix. Read key: $ARGUS_API_KEY. Nothing written.
  verify --release <r> [--dir <app>] [--dsn <dsn>] [--url <api>] [--project <slug>] [--environment <e>]
         [--platform web,node | ios | android] [--app-url <url>] [--check-path <path>] [--browser <chrome>]
         [--set-id <id>] [--sourcemap <map>] [--bundle <bundle>] [--strict] [--timeout <s>] [--json]
                                            prove that monitoring of this release works (after a deploy / a build):
                                            the deployed app throws a registered canary error (check route, check page
                                            in headless Chrome; a Node service without Next.js: handleVerifyRequest
                                            of @getargus/node, path --check-path, default /api/argus-verify) that
                                            must arrive, land in the canary issue and resolve to its source line;
                                            ios / android: the build's DSN, release and uploaded symbols (one known
                                            frame resolved by the server); then the server's monitoring state of the
                                            release. Exit 1 names what is missing.
                                            Key: $ARGUS_UPLOAD_KEY (the build's upload key; else the read key
                                            $ARGUS_API_KEY). Canary, monitoring and resolve-check go to the DSN host,
                                            the read API (--url / $ARGUS_URL) only for hints; two hostnames
                                            (private dashboard): the server needs ARGUS_INGEST_PIPELINE=on.
  verify --event <id> | --issue <id> [--url <api>] [--project <slug>] [--json]
                                            was this (mobile) event symbolicated? per identity looked up (JS map, dSYM
                                            UUID, ELF build id, R8 mapping): found, or why not and what fixes it
  xcode                                     (Xcode run-script phase) give this Release build its artifact set id in the
                                            built Info.plist and upload its dSYMs + Hermes map; installed by @getargus/expo
  gradle --app-dir <android/app> --variant <v> --id-file <f> [--version-name <n>] [--version-code <c>]
         [--application-id <id>] [--include-emulator-abis]
                                            (Gradle task) upload R8 mapping, Hermes map and unstripped .so of a variant
                                            (x86 / x86_64 libraries only with --include-emulator-abis)
  eas-build-hook                            (package.json "eas-build-on-success") confirm the native build's set is ready
                                            on the server; upload again if the build step was skipped or failed
  retry-upload --platform <ios|android>     upload again what the last native build recorded in .argus/builds/
  eas-update [--platform ios|android|all] [--dir dist] [--eas "<cmd>" | --no-publish] [--release <r>]
             [--ios-parent-set-id <id>] [--android-parent-set-id <id>] -- <eas update args>
                                            export with fresh artifact set ids, publish exactly those bytes with
                                            eas update, upload their maps under the update ids EAS returned
  new-id [--prefix <p>]                  print a new artifact set id (same format as \`argus artifacts new-id\`)
  prelude --set-id <id> --out <file>        write the generated module that defines globalThis.__ARGUS_ARTIFACT_SET_ID__
  collect <target> [options]                print what would be uploaded, per artifact set (no network)
  upload  <target> [options]                upload each artifact set (JS sets over HTTP, native symbols via the argus CLI)
  commits --release <r> [options]           upload the commits of this build for suspect commits and code owners: the
                                            commits since the previous build (ids, parents, author name, subject, changed
                                            paths and line ranges — never file contents) and the CODEOWNERS rules

Targets
  next          --set-id <web id> [--server-set-id <id>] [--dir <project>] [--dist-dir .next] [--url-prefix /_next/]
                browser chunks and server chunks go to two different sets (default server id: <web id>-node)
  expo-export   --ios-set-id <id> --android-set-id <id> [--dir dist] [--platform ios|android]
                [--update-id <id> | --ios-update-id <id> --android-update-id <id>]
                [--parent-set-id <id> | --ios-parent-set-id <id> --android-parent-set-id <id>] [--runtime-version <v>]
  ios           --set-id <id> --dir <xcarchive | dSYMs | build dir>... [--bundle <main.jsbundle>] [--sourcemap <map>]
  android       --set-id <id> --dir <android/app/build>... [--bundle <f>] [--sourcemap <map>] [--native-libs]
                [--include-emulator-abis]
  files         --set-id <id> --platform <ios|android|web|node> --dir <dir or file>... [--strip-prefix <p>] [--url-prefix <p>]

Commits options
  --release <r>         the release exactly as the SDK reports it (default $ARGUS_RELEASE)
  --since <sha>         the previous build's commit (default: asked from the server; first build: the last 20 commits)
  --identity <mode>     what is sent about authors: name (default), none, or name+email (default $ARGUS_COMMIT_IDENTITY)
  --include-body        also send commit message bodies (the first line is always sent)
  --path-prefix <dir>   directory of the app inside the repository, e.g. apps/web (default: where --dir is in the repo)
  --platform <p> --environment <e>          narrow "previous build" to builds that declared the same
  --max-commits <n> --max-files <n> --max-hunks <n> --lookback <n>   bounds (defaults 200 / 300 / 100 / 20)
  --dir <project>       a directory inside the repository (default: the current directory)
  --dry-run             print what would be sent and send nothing

Common options
  --release <r> --dist <d> --native-release <v> --native-build <b> --runtime-version <v> --git-sha <sha>
  --no-bundles          upload source maps only (next, files)
  --json                collect: machine readable output
  --dry-run             upload: print the manifests and upload nothing
  --print               upload: only print the commands
  --transport <t>       upload: http (from Node, JS artifacts only), cli (the argus binary) or auto (default:
                        http for JS-only sets, cli for native symbols)
  --delete-maps         upload next: delete browser .map files from the build output after a successful upload
  --argus-bin <path>    the argus binary (default $ARGUS_BIN, else "argus")
  --url <base url>      server (default: $ARGUS_URL as read by the argus CLI)

Environment: ARGUS_UPLOAD_KEY (upload key; never passed on the command line), ARGUS_URL, ARGUS_BIN, ARGUS_GIT_SHA,
ARGUS_RELEASE, ARGUS_COMMIT_IDENTITY. Mobile build steps: ARGUS_SYMBOL_UPLOAD = auto (default: warn and continue) |
required (fail the build when symbols cannot be uploaded) | off; ARGUS_ARTIFACT_SET_ID_IOS / _ANDROID to use a given id;
ARGUS_NATIVE_LIBS = debug (default) | all | none; ARGUS_EMULATOR_ABIS = skip (default) | include.
`;

const BOOLEAN_FLAGS = new Set(['no-publish', 'yes', 'json', 'dry-run', 'print', 'no-bundles', 'delete-maps', 'native-libs', 'include-emulator-abis', 'include-body', 'help', 'no-install', 'with-verify-route', 'undo', 'no-browser', 'strict']);
const MULTI_FLAGS = new Set(['dir', 'entry', 'flow', 'click', 'expect']);

export interface ParsedArgs {
  positionals: string[];
  /** Everything after a bare `--`, passed through untouched. */
  rest: string[];
  flags: Record<string, string | boolean | undefined>;
  multi: Record<string, string[]>;
}

export function parseArgs(argv: string[]): ParsedArgs {
  const out: ParsedArgs = { positionals: [], rest: [], flags: {}, multi: {} };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]!;
    if (a === '--') {
      out.rest = argv.slice(i + 1);
      break;
    }
    if (!a.startsWith('--')) {
      out.positionals.push(a);
      continue;
    }
    const eq = a.indexOf('=');
    const name = a.slice(2, eq === -1 ? undefined : eq);
    if (BOOLEAN_FLAGS.has(name)) {
      out.flags[name] = true;
      continue;
    }
    const value = eq === -1 ? argv[++i] : a.slice(eq + 1);
    if (value === undefined) throw new Error(`missing value for --${name}`);
    if (MULTI_FLAGS.has(name)) (out.multi[name] ??= []).push(value);
    else out.flags[name] = value;
  }
  return out;
}

const s = (v: string | boolean | undefined): string | undefined => (typeof v === 'string' ? v : undefined);
/** `--check-path`: a path of the app, without query (the probe appends `?nonce=`). */
const checkPath = (v: string | undefined): string | undefined => {
  if (v !== undefined && !/^\/[A-Za-z0-9._~/-]*$/.test(v)) throw new Error(`--check-path must be a path such as /api/argus-verify, got ${v}`);
  return v;
};

function need(args: ParsedArgs, name: string): string {
  const v = s(args.flags[name]);
  if (!v) throw new Error(`--${name} is required`);
  return v;
}

function metaOf(args: ParsedArgs, env: Record<string, string | undefined>): UploadMeta {
  return {
    release: s(args.flags.release),
    dist: s(args.flags.dist),
    nativeRelease: s(args.flags['native-release']),
    nativeBuild: s(args.flags['native-build']),
    runtimeVersion: s(args.flags['runtime-version']),
    gitSha: s(args.flags['git-sha']) ?? env.ARGUS_GIT_SHA,
  };
}

/** Builds the upload plans for a target from CLI arguments. Exported for tests. */
export function plansFor(target: string, args: ParsedArgs, env: Record<string, string | undefined> = process.env, cwd: string = process.cwd()): UploadPlan[] {
  const meta = metaOf(args, env);
  const dirs = (args.multi.dir ?? []).map((d) => resolve(cwd, d));
  const setId = (): string => s(args.flags['set-id']) ?? env.ARGUS_ARTIFACT_SET_ID ?? need(args, 'set-id');
  switch (target) {
    case 'next': {
      const opts: Parameters<typeof planNext>[0] = { ...meta, projectDir: dirs[0] ?? cwd, artifactSetId: setId(), includeBundles: !args.flags['no-bundles'] };
      const serverId = s(args.flags['server-set-id']) ?? env.ARGUS_ARTIFACT_SET_ID_NODE;
      if (serverId) opts.serverArtifactSetId = serverId;
      const distDir = s(args.flags['dist-dir']);
      if (distDir) opts.distDir = distDir;
      const urlPrefix = s(args.flags['url-prefix']);
      if (urlPrefix !== undefined) opts.urlPrefix = urlPrefix;
      return planNext(opts);
    }
    case 'expo-export': {
      const per = (flag: string, envName?: string): Partial<Record<MobilePlatform, string>> => {
        const out: Partial<Record<MobilePlatform, string>> = {};
        for (const p of ['ios', 'android'] as const) {
          const v = s(args.flags[`${p}-${flag}`]) ?? (envName ? env[`${envName}_${p.toUpperCase()}`] : undefined);
          if (v) out[p] = v;
        }
        return out;
      };
      const opts: ExpoExportPlanOptions = { ...meta, exportDir: dirs[0] ?? resolve(cwd, 'dist'), artifactSetIds: per('set-id', 'ARGUS_ARTIFACT_SET_ID') };
      const platform = s(args.flags.platform);
      if (platform) {
        if (platform !== 'ios' && platform !== 'android') throw new Error('--platform must be ios or android for expo-export');
        opts.platforms = [platform];
        // A single platform may use the generic flags.
        const generic = s(args.flags['set-id']) ?? env.ARGUS_ARTIFACT_SET_ID;
        if (!opts.artifactSetIds[platform] && generic) opts.artifactSetIds[platform] = generic;
      }
      const updateIds = per('update-id');
      const oneUpdate = s(args.flags['update-id']);
      if (Object.keys(updateIds).length > 0) opts.updateId = updateIds;
      else if (oneUpdate) opts.updateId = oneUpdate;
      const parents = per('parent-set-id');
      const oneParent = s(args.flags['parent-set-id']);
      if (oneParent && platform) parents[platform as MobilePlatform] ??= oneParent;
      else if (oneParent) throw new Error('--parent-set-id needs --platform; a native build set belongs to one platform (use --ios-parent-set-id / --android-parent-set-id)');
      if (Object.keys(parents).length > 0) opts.parentSetIds = parents;
      return planExpoExport(opts);
    }
    case 'ios':
    case 'android': {
      if (dirs.length === 0) throw new Error('--dir is required (where the build left its dSYMs / mapping.txt / bundle map)');
      const opts: Parameters<typeof planNative>[0] = { ...meta, platform: target, artifactSetId: setId(), searchPaths: dirs };
      const bundle = s(args.flags.bundle);
      const sourcemap = s(args.flags.sourcemap);
      if (bundle) opts.bundle = resolve(cwd, bundle);
      if (sourcemap) opts.sourcemap = resolve(cwd, sourcemap);
      if (args.flags['native-libs']) opts.includeNativeLibs = true;
      if (args.flags['include-emulator-abis']) opts.includeEmulatorAbis = true;
      return [planNative(opts)];
    }
    case 'files': {
      const platform = need(args, 'platform');
      if (!['ios', 'android', 'web', 'node'].includes(platform)) throw new Error('--platform must be ios, android, web or node');
      if (dirs.length === 0) throw new Error('--dir is required');
      const opts: Parameters<typeof planFiles>[0] = { ...meta, artifactSetId: setId(), platform: platform as BuildPlatform, paths: dirs, includeBundles: !args.flags['no-bundles'] };
      const strip = s(args.flags['strip-prefix']);
      if (strip) opts.stripPrefix = resolve(cwd, strip);
      const urlPrefix = s(args.flags['url-prefix']);
      if (urlPrefix !== undefined) opts.urlPrefix = urlPrefix;
      return [planFiles(opts)];
    }
    default:
      throw new Error(`unknown target "${target}" (next, expo-export, ios, android, files)`);
  }
}

/** Human readable listing of the plans: what `collect` prints. */
export function renderPlans(plans: UploadPlan[], bin: string, cwd: string): string {
  const lines: string[] = [];
  const rel = (p: string): string => (p.startsWith(cwd + sep) ? relative(cwd, p) : p);
  for (const plan of plans) {
    lines.push(`${plan.label}  set=${plan.artifactSetId}  platform=${plan.platform}${plan.ota ? '  ota' : ''}${plan.updateId ? `  update=${plan.updateId}` : ''}${plan.parentSetId ? `  parent=${plan.parentSetId}` : ''}`);
    for (const f of plan.files) {
      const name = f.kind === 'sourcemap' || f.kind === 'js_bundle' ? `  → ${manifestName(plan, f.path)}` : '';
      lines.push(`  ${f.kind.padEnd(9)} ${String(f.size).padStart(9)}  ${rel(f.path)}${name}`);
    }
    for (const w of plan.warnings) lines.push(`  warning: ${w}`);
    lines.push(`  $ ${formatCommand(bin, uploadArgs(plan), cwd)}`);
    lines.push('');
  }
  return lines.join('\n');
}

export interface CliIo {
  out?: (text: string) => void;
  err?: (text: string) => void;
  env?: Record<string, string | undefined>;
  cwd?: string;
  exec?: RunOptions['exec'];
  /** `setup`: runs the package manager (tests pass a fake). */
  setupExec?: (argv: string[], cwd: string) => number;
  /** `init`: asks before writing. Default: a y/N prompt when stdin and stdout are terminals, else no prompt. */
  confirm?: RunInitOptions['confirm'];
  /** Mobile build steps: upload runner / plist access / command runner, replaceable in tests. */
  hook?: Partial<Pick<HookIo, 'upload' | 'plist' | 'now'>>;
  easExec?: NonNullable<Parameters<typeof easUpdate>[0]['exec']>;
}

function hookIo(io: CliIo, env: Record<string, string | undefined>, out: (t: string) => void): HookIo {
  const h: HookIo = { env, log: out };
  if (io.hook?.upload) h.upload = io.hook.upload;
  if (io.hook?.plist) h.plist = io.hook.plist;
  if (io.hook?.now) h.now = io.hook.now;
  return h;
}

function ttyConfirm(question: string): Promise<boolean> {
  const rl = createInterface({ input: process.stdin, output: process.stdout });
  return new Promise((done) => {
    rl.question(question, (answer) => {
      rl.close();
      done(/^y(es)?$/i.test(answer.trim()));
    });
  });
}

/** Runs the CLI. Returns the process exit code; never throws. */
export async function main(argv: string[], io: CliIo = {}): Promise<number> {
  const out = io.out ?? ((t: string) => void process.stdout.write(`${t}\n`));
  const err = io.err ?? ((t: string) => void process.stderr.write(`${t}\n`));
  const env = io.env ?? process.env;
  const cwd = io.cwd ?? process.cwd();
  try {
    const args = parseArgs(argv);
    const [command, target] = args.positionals;
    if (!command || args.flags.help || command === 'help') {
      out(USAGE);
      return command || args.flags.help ? 0 : 2;
    }
    const bin = s(args.flags['argus-bin']) ?? env.ARGUS_BIN ?? 'argus';
    switch (command) {
      case 'init': {
        const opts: RunInitOptions = { dir: resolve(cwd, (args.multi.dir ?? [])[0] ?? '.'), out };
        const dsn = s(args.flags.dsn);
        if (dsn) opts.dsn = dsn;
        if (args.flags.yes) opts.yes = true;
        if (args.flags['dry-run']) opts.dryRun = true;
        const confirm = io.confirm ?? (process.stdin.isTTY && process.stdout.isTTY && !io.out ? ttyConfirm : undefined);
        if (confirm) opts.confirm = confirm;
        await runInit(opts);
        return 0;
      }
      case 'discover': {
        const dir = resolve(cwd, (args.multi.dir ?? [])[0] ?? '.');
        const apps = s(args.flags.app)?.split(',').map((a) => a.trim()).filter(Boolean);
        const report = discover(apps ? { dir, apps } : { dir });
        out(args.flags.json ? JSON.stringify(report, null, 2) : renderDiscovery(report));
        return 0;
      }
      case 'setup': {
        const dir = resolve(cwd, (args.multi.dir ?? [])[0] ?? '.');
        if (args.flags.undo) {
          const u = undoSetup(dir);
          if (!u.runId) {
            out('Nothing to undo: no setup run is recorded in .argus/setup/journal.json.');
            return 0;
          }
          for (const f of u.restored) out(`restored  ${relative(dir, f)}`);
          for (const f of u.deleted) out(`deleted   ${relative(dir, f)}`);
          for (const f of u.skipped) err(`skipped   ${relative(dir, f.path)} — ${f.why}`);
          if (u.restored.some((f) => /package\.json$|lock/.test(f))) out('package.json / lockfile restored: run your package manager\'s install to sync node_modules.');
          return u.skipped.length ? 1 : 0;
        }
        const preset = s(args.flags.preset);
        if (preset && !(preset in PRESETS)) throw new Error(`--preset must be one of ${Object.keys(PRESETS).join(', ')}`);
        const browserDsn = s(args.flags['browser-dsn']);
        if (browserDsn && browserDsn !== 'runtime' && browserDsn !== 'build') throw new Error('--browser-dsn must be runtime or build');
        const opts: SetupOptions = { dir };
        if (preset) opts.preset = preset as Preset;
        if (browserDsn) opts.browserDsn = browserDsn as 'runtime' | 'build';
        if (args.flags['with-verify-route']) opts.withVerifyRoute = true;
        if (args.multi.entry) opts.entries = args.multi.entry;
        if (args.multi.flow) opts.flows = args.multi.flow;
        const from = s(args.flags['packages-from']);
        if (from) opts.packagesFrom = resolve(cwd, from);
        const plan = planSetup(opts);
        if (args.flags.json && (args.flags['dry-run'] || !args.flags.yes)) {
          out(JSON.stringify(plan, null, 2));
          return 0;
        }
        const install = !args.flags['no-install'];
        if (args.flags['dry-run']) {
          out(renderPlan(plan, 'dry-run'));
          return 0;
        }
        let apply = !!args.flags.yes;
        const confirm = io.confirm ?? (process.stdin.isTTY && process.stdout.isTTY && !io.out ? ttyConfirm : undefined);
        if (!apply && confirm && (plan.changes.length > 0 || plan.install)) {
          out(renderPlan(plan, 'preview'));
          apply = await confirm('\nApply these changes? [y/N] ');
          if (!apply) return 0;
        } else if (!apply) {
          out(renderPlan(plan, 'preview'));
          return 0;
        }
        applySetup(plan, io.setupExec ? { install, exec: io.setupExec } : { install });
        out(renderPlan(plan, 'applied', false));
        if (!install && plan.install) out(`\nNot installed (--no-install): ${plan.install.commands.map((c) => c.join(' ')).join(' && ')}`);
        return 0;
      }
      case 'verify': {
        const dir = resolve(cwd, (args.multi.dir ?? [])[0] ?? '.');
        const event = s(args.flags.event);
        const issue = s(args.flags.issue);
        if (event || issue) {
          // Was this (mobile) event symbolicated, and if not, why? No DSN needed: a read of the report.
          const url = (s(args.flags.url) ?? env.ARGUS_URL ?? '').replace(/\/+$/, '');
          if (!url) throw new Error('--url or ARGUS_URL is needed (the server base URL)');
          const results = await checkSymbolication({ url, readKey: env[s(args.flags['read-key-env']) ?? 'ARGUS_API_KEY'], project: s(args.flags.project) ?? env.ARGUS_PROJECT, fetch: globalThis.fetch }, event ? { event } : { issue: issue! });
          out(args.flags.json ? JSON.stringify({ results }, null, 2) : renderChecks(results));
          return results.some((r) => r.status === 'fail') ? 1 : 0;
        }
        const release = s(args.flags.release);
        const platformFlag = s(args.flags.platform);
        const platforms = platformFlag?.split(',').map((x) => x.trim()).filter(Boolean);
        for (const x of platforms ?? []) if (!['web', 'node', 'ios', 'android'].includes(x)) throw new Error('--platform must be web, node, ios or android (comma-separated for several)');
        if (platforms && !release) throw new Error('--platform belongs to --release (prove a release): add --release <r>');
        const mobileOnly = !!platforms?.length && platforms.every((x) => x === 'ios' || x === 'android');
        const dsn = s(args.flags.dsn) ?? env.ARGUS_DSN ?? (mobileOnly ? env.EXPO_PUBLIC_ARGUS_DSN : undefined);
        if (!dsn) throw new Error(`a DSN is needed: --dsn or ARGUS_DSN${mobileOnly ? ' (or EXPO_PUBLIC_ARGUS_DSN)' : ''}`);
        let origin: string;
        try {
          const u = new URL(dsn);
          origin = `${u.protocol}//${u.host}`;
        } catch {
          origin = '';
        }
        const ctx: VerifyContext = {
          dsn,
          url: (s(args.flags.url) ?? env.ARGUS_URL ?? origin).replace(/\/+$/, ''),
          readKey: env[s(args.flags['read-key-env']) ?? 'ARGUS_API_KEY'],
          project: s(args.flags.project) ?? env.ARGUS_PROJECT,
          fetch: globalThis.fetch,
          timeoutMs: Number(s(args.flags.timeout) ?? 60) * 1000,
        };
        if (release) {
          // Prove this release: canaries through the app's real build, the mobile build's own
          // symbols, then the server's monitoring state (src/setup/release-proof.ts, ADR 0038).
          const environment = s(args.flags.environment);
          const mobile = { artifactSetId: s(args.flags['set-id']), sourcemap: s(args.flags.sourcemap), bundle: s(args.flags.bundle) };
          const report = await proveRelease({
            // The upload key the build already holds is the pipeline calls' key (ADR 0038); never printed.
            ctx: { ...ctx, release, ...(environment ? { environment } : {}), ...(env.ARGUS_UPLOAD_KEY ? { uploadKey: env.ARGUS_UPLOAD_KEY } : {}) },
            dir,
            platforms: platforms as ProofPlatform[] | undefined,
            appUrl: s(args.flags['app-url'])?.replace(/\/+$/, ''),
            checkPath: checkPath(s(args.flags['check-path'])),
            browser: args.flags['no-browser'] ? undefined : s(args.flags.browser),
            workDir: s(args.flags['work-dir']) ?? tmpdir(),
            mobile,
            strict: !!args.flags.strict,
          });
          ctx.project = report.project;
          for (const e of report.project ? (args.multi.expect ?? []) : []) {
            const m = /^(.*)@([^@:]+)(?::(\d+))?$/.exec(e);
            if (!m) throw new Error(`--expect must be "<title text>@<file>[:<line>]", got ${e}`);
            report.results.push(...(await checkAppError(ctx, `expect:${m[1]}`, { title: m[1]!, file: m[2]!, ...(m[3] ? { line: Number(m[3]) } : {}) })));
          }
          const final = proofReport(report, report.platforms, report.canaries, report.results, report.monitoring);
          out(args.flags.json ? JSON.stringify(final, null, 2) : renderProof(final));
          return final.verdict.status === 'proven' ? 0 : 1;
        }
        const results: CheckResult[] = [];
        const step = (r: CheckResult | CheckResult[]): boolean => {
          for (const x of ([] as CheckResult[]).concat(r)) results.push(x);
          return !([] as CheckResult[]).concat(r).some((x) => x.status === 'fail');
        };
        const nonce = `v${Date.now().toString(36)}`;
        if (step(await checkDsn(ctx)) && step(await checkReadKey(ctx))) {
          step(await checkIngest(ctx, nonce, env.ARGUS_RELEASE));
          const appUrl = s(args.flags['app-url'])?.replace(/\/+$/, '');
          const base = ['src/app', 'app'].map((d) => join(dir, d)).find((d) => isDir(join(d, 'api/argus-verify')));
          if (appUrl && base && ctx.project) {
            const route = ['ts', 'js'].map((e) => join(base, `api/argus-verify/route.${e}`)).find(isFile)!;
            if (step(await triggerServerCheck(ctx, appUrl, nonce))) {
              step(await checkAppError(ctx, 'server', { title: `Argus verification error (server) ${nonce}`, platform: 'node', file: relative(dir, route), line: markerLine(route, VERIFY_MARKERS.server)! }));
            }
            const chrome = s(args.flags.browser);
            if (chrome && !args.flags['no-browser']) {
              const client = ['tsx', 'jsx'].map((e) => join(base, `argus-verify/verify-client.${e}`)).find(isFile)!;
              if (step(await triggerBrowserCheck(chrome, appUrl, nonce, s(args.flags['work-dir']) ?? tmpdir()))) {
                const title = `Argus verification error (browser) ${nonce}`;
                if (step(await checkAppError(ctx, 'browser', { title, platform: 'web', file: relative(dir, client), line: markerLine(client, VERIFY_MARKERS.browser)! }))) step(await checkTraceLink(ctx, title));
              }
            } else results.push({ id: 'browser', title: 'browser check', status: 'skip', detail: 'no --browser <chrome binary>' });
          } else if (appUrl) results.push({ id: 'route', title: 'app check route', status: 'skip', detail: 'no app/api/argus-verify in the app: run setup with --with-verify-route' });
          for (const e of args.multi.expect ?? []) {
            const m = /^(.*)@([^@:]+)(?::(\d+))?$/.exec(e);
            if (!m) throw new Error(`--expect must be "<title text>@<file>[:<line>]", got ${e}`);
            step(await checkAppError(ctx, `expect:${m[1]}`, { title: m[1]!, file: m[2]!, ...(m[3] ? { line: Number(m[3]) } : {}) }));
          }
        }
        if (args.flags.json) out(JSON.stringify({ nonce, results }, null, 2));
        else out(renderChecks(results));
        return results.some((r) => r.status === 'fail') ? 1 : 0;
      }
      case 'xcode':
        return await xcodeHook(hookIo(io, env, out), (s(args.flags.policy) as UploadPolicy | undefined) ?? 'auto');
      case 'gradle': {
        const policy = s(args.flags.policy);
        if (policy && !['off', 'auto', 'required'].includes(policy)) throw new Error('--policy must be off, auto or required');
        return await gradleHook(
          {
            appDir: resolve(cwd, need(args, 'app-dir')),
            variant: need(args, 'variant'),
            idFile: resolve(cwd, need(args, 'id-file')),
            versionName: s(args.flags['version-name']),
            versionCode: s(args.flags['version-code']),
            applicationId: s(args.flags['application-id']),
            policy: policy as UploadPolicy | undefined,
            includeEmulatorAbis: args.flags['include-emulator-abis'] ? true : undefined,
          },
          hookIo(io, env, out),
        );
      }
      case 'eas-build-hook':
        return await easBuildHook(hookIo(io, env, out), resolve(cwd, (args.multi.dir ?? [])[0] ?? '.'));
      case 'retry-upload': {
        const platform = need(args, 'platform');
        if (platform !== 'ios' && platform !== 'android') throw new Error('--platform must be ios or android');
        return await retryFromRecord(resolve(cwd, (args.multi.dir ?? [])[0] ?? '.'), platform, hookIo(io, env, out), uploadPolicy(env, 'required'));
      }
      case 'eas-update': {
        const p = s(args.flags.platform) ?? 'all';
        if (!['ios', 'android', 'all'].includes(p)) throw new Error('--platform must be ios, android or all');
        const easCmd = s(args.flags.eas);
        return await easUpdate(
          {
            projectRoot: resolve(cwd, s(args.flags['project-dir']) ?? '.'),
            platforms: p === 'all' ? ['ios', 'android'] : [p as 'ios' | 'android'],
            outDir: (args.multi.dir ?? [])[0] ?? 'dist',
            easArgs: args.rest,
            eas: args.flags['no-publish'] ? 'none' : easCmd ? easCmd.split(/\s+/).filter(Boolean) : ['npx', 'eas-cli'],
            release: s(args.flags.release),
            runtimeVersion: s(args.flags['runtime-version']),
            parentSetIds: {
              ...(s(args.flags['ios-parent-set-id']) ?? env.ARGUS_PARENT_SET_ID_IOS ? { ios: (s(args.flags['ios-parent-set-id']) ?? env.ARGUS_PARENT_SET_ID_IOS)! } : {}),
              ...(s(args.flags['android-parent-set-id']) ?? env.ARGUS_PARENT_SET_ID_ANDROID ? { android: (s(args.flags['android-parent-set-id']) ?? env.ARGUS_PARENT_SET_ID_ANDROID)! } : {}),
            },
            ...(io.easExec ? { exec: io.easExec } : {}),
          },
          hookIo(io, env, out),
        );
      }
      case 'doctor': {
        const dirFlag = (args.multi.dir ?? [])[0];
        const opts: DoctorOptions = { minutes: Number(s(args.flags.minutes) ?? 60) };
        const dir = resolve(cwd, dirFlag ?? '.');
        if (dirFlag || isFile(join(dir, 'package.json'))) opts.dir = dir;
        const dsn = s(args.flags.dsn) ?? env.ARGUS_DSN ?? env.ARGUS_BROWSER_DSN;
        if (dsn) opts.dsn = dsn;
        const url = s(args.flags.url) ?? env.ARGUS_URL;
        if (url) opts.url = url;
        const readKey = env[s(args.flags['read-key-env']) ?? 'ARGUS_API_KEY'];
        if (readKey) opts.readKey = readKey;
        const project = s(args.flags.project) ?? env.ARGUS_PROJECT;
        if (project) opts.project = project;
        const appUrl = s(args.flags['app-url'])?.replace(/\/+$/, '');
        if (appUrl) opts.appUrl = appUrl;
        const browser = s(args.flags.browser);
        if (browser && !args.flags['no-browser']) opts.browser = browser;
        opts.workDir = s(args.flags['work-dir']) ?? tmpdir();
        for (const k of ['event', 'issue', 'release', 'platform'] as const) {
          const v = s(args.flags[k]);
          if (v) opts[k] = v;
        }
        if (args.multi.click) opts.click = args.multi.click;
        const wait = s(args.flags['page-wait']);
        if (wait) opts.pageWaitMs = Number(wait) * 1000;
        const file = s(args.flags.diagnostics);
        if (file) {
          const text = readFileSync(resolve(cwd, file), 'utf8');
          opts.diagnostics = JSON.parse(text) as DoctorOptions['diagnostics'] & object;
          opts.diagnosticsSource = file;
        }
        const report = await runDoctor(opts);
        out(args.flags.json ? JSON.stringify(report, null, 2) : renderDoctor(report));
        return report.verdict.status === 'problems' ? 1 : 0;
      }
      case 'new-id':
        out(newArtifactSetId(s(args.flags.prefix) ?? 'build'));
        return 0;
      case 'prelude': {
        const res = writeArtifactSetModule({ file: resolve(cwd, need(args, 'out')), artifactSetId: s(args.flags['set-id']) ?? env.ARGUS_ARTIFACT_SET_ID ?? need(args, 'set-id') });
        out(res.file);
        return 0;
      }
      case 'collect': {
        if (!target) throw new Error('collect needs a target (next, expo-export, ios, android, files)');
        const plans = plansFor(target, args, env, cwd);
        if (args.flags.json) out(JSON.stringify(plans.map((p) => ({ ...p, args: uploadArgs(p) })), null, 2));
        else out(renderPlans(plans, bin, cwd));
        return 0;
      }
      case 'upload': {
        if (!target) throw new Error('upload needs a target (next, expo-export, ios, android, files)');
        const plans = plansFor(target, args, env, cwd);
        if (args.flags.print) {
          for (const p of plans) out(formatCommand(bin, uploadArgs(p, args.flags['dry-run'] ? { dryRun: true } : {}), cwd));
          return 0;
        }
        const runOpts: RunOptions = { bin, env, cwd, log: err };
        if (args.flags['dry-run']) runOpts.dryRun = true;
        const url = s(args.flags.url);
        if (url) runOpts.url = url;
        if (io.exec) runOpts.exec = io.exec;
        const transport = s(args.flags.transport);
        if (transport) runOpts.transport = transport as NonNullable<RunOptions['transport']>;
        // An explicit --bin means "use this binary".
        else if (s(args.flags['argus-bin'])) runOpts.transport = 'cli';
        const results = await runUploads(plans, runOpts);
        const failed = results.find((r) => r.code !== 0);
        if (failed) {
          err(`[argus] upload failed for ${failed.plan.label} (exit ${failed.code}): ${failed.command}`);
          return failed.code || 1;
        }
        if (target === 'next' && args.flags['delete-maps'] && !args.flags['dry-run']) {
          const maps = browserSourceMaps((args.multi.dir ?? [])[0] ? resolve(cwd, args.multi.dir![0]!) : cwd, s(args.flags['dist-dir']) ?? '.next');
          for (const m of maps) rmSync(m, { force: true });
          err(`[argus] deleted ${maps.length} browser source map(s) from the build output`);
        }
        return 0;
      }
      case 'commits': {
        const release = s(args.flags.release) ?? env.ARGUS_RELEASE;
        if (!release) throw new Error('--release is required (the release exactly as the SDK reports it; or set ARGUS_RELEASE)');
        const dryRun = !!args.flags['dry-run'];
        const url = s(args.flags.url) ?? env.ARGUS_URL;
        if (!dryRun && !url) throw new Error('ARGUS_URL is not set (the server base URL, e.g. https://argus.example.com)');
        if (!dryRun && !env.ARGUS_UPLOAD_KEY) throw new Error('ARGUS_UPLOAD_KEY is not set (an upload key, never the public ingest key)');
        const opts: UploadCommitsOptions = { url: url ?? 'http://dry-run.invalid', uploadKey: env.ARGUS_UPLOAD_KEY ?? '', release, cwd: resolve(cwd, (args.multi.dir ?? [])[0] ?? '.'), log: dryRun ? out : err };
        if (dryRun) opts.dryRun = true;
        const identity = s(args.flags.identity) ?? env.ARGUS_COMMIT_IDENTITY;
        if (identity) {
          if (identity !== 'none' && identity !== 'name' && identity !== 'name+email') throw new Error('--identity must be none, name or name+email');
          opts.identity = identity as CommitIdentity;
        }
        if (args.flags['include-body']) opts.includeBody = true;
        const text = (flag: string, set: (v: string) => void): void => {
          const v = s(args.flags[flag]);
          if (v !== undefined) set(v);
        };
        const count = (flag: string, set: (n: number) => void): void => {
          const v = s(args.flags[flag]);
          if (v === undefined) return;
          if (!/^[1-9]\d*$/.test(v)) throw new Error(`--${flag} must be a positive number`);
          set(Number(v));
        };
        text('since', (v) => (opts.since = v));
        text('path-prefix', (v) => (opts.pathPrefix = v));
        text('platform', (v) => (opts.platform = v));
        text('environment', (v) => (opts.environment = v));
        count('max-commits', (n) => (opts.maxCommits = n));
        count('max-files', (n) => (opts.maxFilesPerCommit = n));
        count('max-hunks', (n) => (opts.maxHunksPerFile = n));
        count('lookback', (n) => (opts.lookback = n));
        try {
          await uploadCommits(opts);
        } catch (e) {
          err(`[argus] ${e instanceof Error ? e.message : String(e)}`);
          return 1;
        }
        return 0;
      }
      default:
        throw new Error(`unknown command "${command}"`);
    }
  } catch (e) {
    err(`argus-build: ${e instanceof Error ? e.message : String(e)}`);
    return 2;
  }
}
