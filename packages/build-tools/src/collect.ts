/**
 * Artifact discovery and upload planning. A plan is one `argus artifacts upload` invocation:
 * one artifact set, one platform, an explicit file list. The Rust CLI (`crates/cli`) hashes the
 * files, builds the manifest and uploads; this module only decides WHAT goes into WHICH set and
 * with which naming flags, so that namespaces never mix (browser vs server chunks, iOS vs
 * Android, embedded build vs OTA update).
 */
import { closeSync, existsSync, openSync, readFileSync, readSync, readdirSync, statSync } from 'node:fs';
import { basename, dirname, join, relative, resolve, sep } from 'node:path';
import { assertArtifactSetId, type BuildPlatform } from './ids';

export type ArtifactFileKind = 'sourcemap' | 'js_bundle' | 'dsym' | 'proguard' | 'elf';

/** Mirrors `classify` in crates/cli/src/upload.rs (hermes maps are detected by the CLI from content). */
export function classifyArtifact(path: string): ArtifactFileKind | undefined {
  const lower = basename(path).toLowerCase();
  if (lower.endsWith('.map')) return 'sourcemap';
  if (lower === 'mapping.txt' || lower.endsWith('.mapping.txt')) return 'proguard';
  if (lower.endsWith('.so') || lower.endsWith('.so.dbg')) return 'elf';
  const parts = path.split(/[\\/]/);
  if (parts.includes('DWARF') && parts.some((p) => p.endsWith('.dSYM'))) return 'dsym';
  if (/\.(js|mjs|cjs|bundle|jsbundle|hbc)$/.test(lower)) return 'js_bundle';
  return undefined;
}

const SKIP_DIRS = new Set(['node_modules', '.git', 'cache', '.cache', 'Pods']);

/** Recursive file list, sorted, symlinks not followed. */
export function walkFiles(dir: string, opts: { skipDirs?: ReadonlySet<string> } = {}): string[] {
  const skip = opts.skipDirs ?? SKIP_DIRS;
  const out: string[] = [];
  const visit = (d: string): void => {
    let entries;
    try {
      entries = readdirSync(d, { withFileTypes: true });
    } catch {
      return;
    }
    for (const e of entries.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0))) {
      const p = join(d, e.name);
      if (e.isDirectory()) {
        if (!skip.has(e.name)) visit(p);
      } else if (e.isFile()) out.push(p);
    }
  };
  visit(dir);
  return out;
}

export interface UploadMeta {
  release?: string | undefined;
  dist?: string | undefined;
  nativeRelease?: string | undefined;
  nativeBuild?: string | undefined;
  runtimeVersion?: string | undefined;
  gitSha?: string | undefined;
}

export interface UploadPlan extends UploadMeta {
  /** e.g. `next:browser`, `expo-export:ios`, `native:android`. */
  label: string;
  artifactSetId: string;
  platform: BuildPlatform;
  /** Absolute paths handed to the CLI. A `.dSYM` bundle is passed as its directory. */
  paths: string[];
  /** Every file that will be part of the set, with its kind — what `collect` prints. */
  files: { path: string; kind: ArtifactFileKind; size: number }[];
  /** `--strip-prefix`: removed from JS paths to form the name frames are matched against. */
  stripPrefix?: string | undefined;
  /** `--url-prefix`: prepended to that name. */
  urlPrefix?: string | undefined;
  /**
   * Source map → generated file, for maps not named `<generated file>.map` (Turbopack chunks).
   * Only the HTTP transport honours it; the argus CLI names a map after its own file name.
   */
  generatedFor?: Record<string, string> | undefined;
  /** OTA update (not embedded in a native binary). */
  ota?: boolean | undefined;
  updateId?: string | undefined;
  /** Artifact set of the native build this OTA update runs on (native symbols are resolved there). */
  parentSetId?: string | undefined;
  warnings: string[];
}

function describe(paths: string[]): UploadPlan['files'] {
  const out: UploadPlan['files'] = [];
  for (const p of paths) {
    const files = statSync(p).isDirectory() ? walkFiles(p, { skipDirs: new Set() }) : [p];
    for (const f of files) {
      const kind = classifyArtifact(f);
      if (kind) out.push({ path: f, kind, size: statSync(f).size });
    }
  }
  return out;
}

function meta(m: UploadMeta): UploadMeta {
  const out: UploadMeta = {};
  for (const k of ['release', 'dist', 'nativeRelease', 'nativeBuild', 'runtimeVersion', 'gitSha'] as const) {
    if (m[k]) out[k] = m[k];
  }
  return out;
}

const RE_JS = /\.(js|mjs|cjs|bundle|jsbundle|hbc)$/;
const RE_JS_MAP = /\.(js|mjs|cjs|bundle|jsbundle|hbc)\.map$/;

/** The file named by the trailing `//# sourceMappingURL=` comment of a generated file, if any. */
function referencedMap(file: string): string | undefined {
  let tail = '';
  try {
    const size = statSync(file).size;
    const buf = Buffer.alloc(Math.min(size, 1024));
    const fd = openSync(file, 'r');
    try {
      readSync(fd, buf, 0, buf.length, size - buf.length);
    } finally {
      closeSync(fd);
    }
    tail = buf.toString('utf8');
  } catch {
    return undefined;
  }
  const ref = /\/\/[#@] sourceMappingURL=([^\s'"]+)\s*$/.exec(tail)?.[1];
  if (!ref || /^[a-z][a-z0-9+.-]*:/i.test(ref)) return undefined; // data: or absolute URL
  // A URL: Turbopack writes `%28app%29` for the `(app)` of a route group, `%5B` for `[`.
  const path = ref.split(/[?#]/)[0]!;
  let decoded = path;
  try {
    decoded = decodeURIComponent(path);
  } catch {
    /* not valid percent-encoding: take it literally */
  }
  return resolve(dirname(file), decoded);
}

/**
 * A source map that maps nothing (`"mappings": ""`, no sections): Turbopack writes one for chunks
 * that only re-export externals. It cannot resolve a frame and the server refuses it as invalid,
 * which would fail the whole set. Only small files are read: a map with content is never this small.
 */
function isEmptyMap(file: string): boolean {
  try {
    if (statSync(file).size > 4096) return false;
    const map = JSON.parse(readFileSync(file, 'utf8')) as { mappings?: unknown; sections?: unknown };
    return map.mappings === '' && !Array.isArray(map.sections);
  } catch {
    return false; // unreadable or not JSON: the server's check reports it
  }
}

interface JsPairs {
  /** Source maps and (with bundles) their generated files, sorted. */
  paths: string[];
  /** Map → generated file, for maps that are not named `<generated file>.map`. */
  generatedFor: Record<string, string>;
}

/**
 * Source maps with their generated JS file. The usual pairing is the sibling `<file>.map`;
 * Turbopack names a chunk's map after the map's own hash, so the chunk's `sourceMappingURL`
 * comment is the only link. Maps without a generated file are reported.
 */
function jsPairs(dir: string, includeBundles: boolean, warnings: string[], label: string): JsPairs {
  const files = walkFiles(dir);
  const set = new Set(files);
  const orphans = new Set(files.filter((f) => RE_JS_MAP.test(f.toLowerCase()) && !set.has(f.slice(0, -4))));
  const generatedFor: Record<string, string> = {};
  const referenced = new Set<string>();
  if (orphans.size > 0) {
    for (const f of files) {
      if (!RE_JS.test(f.toLowerCase()) || set.has(`${f}.map`)) continue;
      const map = referencedMap(f);
      if (map && orphans.has(map) && !generatedFor[map]) {
        generatedFor[map] = f;
        referenced.add(f);
      }
    }
  }
  const out: string[] = [];
  let unmapped = 0;
  let empty = 0;
  for (const f of files) {
    const lower = f.toLowerCase();
    if (RE_JS_MAP.test(lower)) {
      if (isEmptyMap(f)) {
        empty++;
        continue;
      }
      const generated = generatedFor[f] ?? (set.has(f.slice(0, -4)) ? f.slice(0, -4) : undefined);
      if (!generated) warnings.push(`${label}: ${f} has no generated file next to it`);
      out.push(f);
      if (includeBundles && generated) out.push(generated);
    } else if (RE_JS.test(lower) && !set.has(`${f}.map`) && !referenced.has(f)) unmapped++;
  }
  if (unmapped > 0) warnings.push(`${label}: ${unmapped} JS file(s) without a source map were skipped`);
  if (empty > 0) warnings.push(`${label}: ${empty} source map(s) without any mapping were skipped (nothing in them resolves a frame)`);
  return { paths: [...new Set(out)].sort(), generatedFor };
}

/* --------------------------------------------------------------------- Next */

export interface NextPlanOptions extends UploadMeta {
  /** Project directory containing the build output. Default `process.cwd()`. */
  projectDir?: string;
  /** Build output directory relative to the project. Default `.next`. */
  distDir?: string;
  /** Artifact set of the browser chunks. */
  artifactSetId: string;
  /** Artifact set of the server chunks. Default `<artifactSetId>-node`. */
  serverArtifactSetId?: string;
  /** Public path the browser loads chunks from. Default `/_next/` (add your basePath / assetPrefix path). */
  urlPrefix?: string;
  /** Upload the generated JS next to each map. Default true. */
  includeBundles?: boolean;
}

/**
 * Two plans, two artifact sets:
 *  - `next:browser` — `<dist>/static/**` as `/_next/static/...` (platform `web`);
 *  - `next:server`  — `<dist>/server/**` named relative to the project (`.next/server/...`, platform `node`).
 * A plan is omitted (with a warning on the other one) when it has no source maps.
 */
const NO_PAIRS: JsPairs = { paths: [], generatedFor: {} };
const renamed = (pairs: JsPairs): Pick<UploadPlan, 'generatedFor'> => (Object.keys(pairs.generatedFor).length > 0 ? { generatedFor: pairs.generatedFor } : {});

export function planNext(options: NextPlanOptions): UploadPlan[] {
  const projectDir = resolve(options.projectDir ?? process.cwd());
  const dist = resolve(projectDir, options.distDir ?? '.next');
  if (!existsSync(dist)) throw new Error(`Argus: Next build output not found at ${dist} (run \`next build\` first)`);
  const web = assertArtifactSetId(options.artifactSetId);
  const node = assertArtifactSetId(options.serverArtifactSetId ?? `${web}-node`, 'server artifact set id');
  if (web === node) throw new Error('Argus: browser and server chunks must use different artifact set ids');
  const include = options.includeBundles !== false;
  const plans: UploadPlan[] = [];
  const notes: string[] = [];

  const browserWarnings: string[] = [];
  const browser = existsSync(join(dist, 'static')) ? jsPairs(join(dist, 'static'), include, browserWarnings, 'next:browser') : NO_PAIRS;
  if (browser.paths.some((f) => f.endsWith('.map'))) {
    plans.push({
      label: 'next:browser',
      artifactSetId: web,
      platform: 'web',
      paths: browser.paths,
      files: describe(browser.paths),
      stripPrefix: dist,
      urlPrefix: options.urlPrefix ?? '/_next/',
      ...renamed(browser),
      ...meta(options),
      warnings: browserWarnings,
    });
  } else notes.push('next:browser: no source maps under static/ (is productionBrowserSourceMaps enabled?)');

  const serverWarnings: string[] = [];
  const server = existsSync(join(dist, 'server')) ? jsPairs(join(dist, 'server'), include, serverWarnings, 'next:server') : NO_PAIRS;
  if (server.paths.some((f) => f.endsWith('.map'))) {
    plans.push({
      label: 'next:server',
      artifactSetId: node,
      platform: 'node',
      paths: server.paths,
      files: describe(server.paths),
      // Server frames are filesystem paths ending in `.next/server/...`.
      stripPrefix: projectDir,
      urlPrefix: '',
      ...renamed(server),
      ...meta(options),
      warnings: serverWarnings,
    });
  } else notes.push('next:server: no source maps under server/ (server source maps are not emitted by default)');

  if (plans.length === 0) throw new Error(`Argus: no source maps found in ${dist}. ${notes.join('; ')}`);
  plans[0]!.warnings.push(...notes);
  return plans;
}

/** Deletes browser `.map` files from the build output so they are never deployed or served. Returns the removed paths. */
export function browserSourceMaps(projectDir: string, distDir = '.next'): string[] {
  const dir = resolve(projectDir, distDir, 'static');
  return existsSync(dir) ? walkFiles(dir).filter((f) => f.endsWith('.map')) : [];
}

/* -------------------------------------------------------------- Expo export */

export type MobilePlatform = 'ios' | 'android';

export interface ExpoExportPlanOptions extends UploadMeta {
  /** Output directory of `expo export`. Default `dist`. */
  exportDir?: string;
  /** One artifact set per platform (an artifact set has exactly one platform). */
  artifactSetIds: Partial<Record<MobilePlatform, string>>;
  /** Limit to these platforms. Default: every platform in `metadata.json` that has an id. */
  platforms?: MobilePlatform[];
  /** OTA update id per platform (or one string for a single platform). Falls back to `metadata.json` when it carries one. */
  updateId?: string | Partial<Record<MobilePlatform, string>>;
  /** Artifact set of the native build the update targets, per platform. */
  parentSetIds?: Partial<Record<MobilePlatform, string>>;
}

interface ExpoMetadata {
  id?: unknown;
  updateId?: unknown;
  fileMetadata?: Record<string, { bundle?: unknown; id?: unknown; updateId?: unknown } | undefined>;
}

function str(v: unknown): string | undefined {
  return typeof v === 'string' && v ? v : undefined;
}

/**
 * One plan per platform from `expo export` output: the bundle named by
 * `metadata.json → fileMetadata.<platform>.bundle` and its `.map` (export with
 * `--dump-sourcemap` / `--source-maps`). Marked `--ota` with update id, runtime version and the
 * parent (native build) set.
 */
export function planExpoExport(options: ExpoExportPlanOptions): UploadPlan[] {
  const dir = resolve(options.exportDir ?? 'dist');
  const metadataPath = join(dir, 'metadata.json');
  if (!existsSync(metadataPath)) throw new Error(`Argus: ${metadataPath} not found (run \`expo export\` first)`);
  const metadata = JSON.parse(readFileSync(metadataPath, 'utf8')) as ExpoMetadata;
  const available = Object.keys(metadata.fileMetadata ?? {}).filter((p): p is MobilePlatform => p === 'ios' || p === 'android');
  const wanted = options.platforms ?? available.filter((p) => options.artifactSetIds[p]);
  if (wanted.length === 0) throw new Error('Argus: no platform to upload — pass an artifact set id for ios and/or android');
  const ids = wanted.map((p) => options.artifactSetIds[p]);
  if (new Set(ids).size !== ids.length) throw new Error('Argus: iOS and Android updates need different artifact set ids');

  const plans: UploadPlan[] = [];
  for (const platform of wanted) {
    const label = `expo-export:${platform}`;
    const artifactSetId = assertArtifactSetId(options.artifactSetIds[platform], `artifact set id for ${platform}`);
    const entry = metadata.fileMetadata?.[platform];
    const bundleRel = str(entry?.bundle);
    if (!bundleRel) throw new Error(`Argus: metadata.json has no bundle for ${platform}`);
    const bundle = resolve(dir, bundleRel);
    if (!bundle.startsWith(dir + sep)) throw new Error(`Argus: metadata.json bundle path escapes the export directory: ${bundleRel}`);
    const map = `${bundle}.map`;
    if (!existsSync(bundle)) throw new Error(`Argus: ${bundle} is missing`);
    if (!existsSync(map)) throw new Error(`Argus: ${map} is missing — export with source maps (\`expo export --dump-sourcemap\`)`);
    const warnings: string[] = [];
    const given = typeof options.updateId === 'string' ? (wanted.length === 1 ? options.updateId : undefined) : options.updateId?.[platform];
    if (typeof options.updateId === 'string' && wanted.length > 1) warnings.push(`${label}: a single --update-id cannot apply to several platforms; pass one per platform`);
    const updateId = given ?? str(entry?.updateId) ?? str(entry?.id) ?? str(metadata.updateId) ?? str(metadata.id);
    if (!updateId) warnings.push(`${label}: no update id (not in metadata.json, none given) — the set is still matched by artifact_set_id`);
    const parentSetId = options.parentSetIds?.[platform];
    if (!parentSetId) warnings.push(`${label}: no parent set id — native frames of crashes during this update cannot be tied to the native build's symbols`);
    const paths = [bundle, map];
    plans.push({
      label,
      artifactSetId,
      platform,
      paths,
      files: describe(paths),
      // Named by file name: `entry-<hash>.hbc` ← `entry-<hash>.hbc.map`.
      stripPrefix: dirname(bundle),
      urlPrefix: '',
      ota: true,
      updateId,
      parentSetId: parentSetId ? assertArtifactSetId(parentSetId, `parent set id for ${platform}`) : undefined,
      ...meta(options),
      warnings,
    });
  }
  return plans;
}

/* ------------------------------------------------------------ native builds */

export interface NativePlanOptions extends UploadMeta {
  platform: MobilePlatform;
  artifactSetId: string;
  /**
   * Directories / files to search: an `.xcarchive`, a `dSYMs` folder, `ios/build`,
   * `android/app/build`, an EAS artifacts folder, or explicit files.
   */
  searchPaths: string[];
  /** Embedded JS bundle and its (Hermes-composed) source map, when not found by the search. */
  bundle?: string;
  sourcemap?: string;
  /** Android: also upload unstripped `.so` files found under the search paths. Default false. */
  includeNativeLibs?: boolean;
  /** Android: with `includeNativeLibs`, also the libraries of the emulator-only ABIs (x86, x86_64). Default false. */
  includeEmulatorAbis?: boolean;
}

function findDsyms(root: string): string[] {
  const out: string[] = [];
  const visit = (d: string, depth: number): void => {
    if (depth > 12) return;
    let entries;
    try {
      entries = readdirSync(d, { withFileTypes: true });
    } catch {
      return;
    }
    for (const e of entries) {
      if (!e.isDirectory() || e.name === 'node_modules' || e.name === '.git') continue;
      const p = join(d, e.name);
      if (e.name.endsWith('.dSYM')) out.push(p);
      else visit(p, depth + 1);
    }
  };
  if (root.endsWith('.dSYM')) out.push(root);
  else visit(root, 0);
  return out.sort();
}

/**
 * The embedded build of one platform — one artifact set holding
 *  - iOS: every `.dSYM` bundle + `main.jsbundle(.map)`;
 *  - Android: R8 `mapping.txt` + `index.android.bundle(.map)` (+ unstripped `.so` on request).
 * JS files keep their file name (`index.android.bundle`), which is what Hermes frames report.
 */
export function planNative(options: NativePlanOptions): UploadPlan {
  const label = `native:${options.platform}`;
  const artifactSetId = assertArtifactSetId(options.artifactSetId);
  const warnings: string[] = [];
  const paths = new Set<string>();
  const roots = options.searchPaths.map((p) => resolve(p));
  for (const root of roots) if (!existsSync(root)) throw new Error(`Argus: ${root} does not exist`);

  const jsMaps: string[] = [];
  const emulatorLibs: string[] = [];
  for (const root of roots) {
    const isDir = statSync(root).isDirectory();
    if (options.platform === 'ios') {
      if (isDir) for (const d of findDsyms(root)) paths.add(d);
    }
    const files = isDir ? (root.endsWith('.dSYM') ? [] : walkFiles(root, { skipDirs: new Set(['node_modules', '.git', 'Pods']) })) : [root];
    for (const f of files) {
      const name = basename(f).toLowerCase();
      if (f.split(sep).some((part) => part.endsWith('.dSYM'))) continue; // covered by the bundle directory
      if (options.platform === 'android') {
        if (name === 'mapping.txt') paths.add(f);
        else if (options.includeNativeLibs && name.endsWith('.so')) {
          // Emulator-only ABIs are left out unless asked for (docs/adr/0034 §3).
          const abi = basename(dirname(f));
          if (!options.includeEmulatorAbis && (abi === 'x86' || abi === 'x86_64')) emulatorLibs.push(f);
          else paths.add(f);
        }
      }
      if (/\.(jsbundle|bundle)\.map$/.test(name)) jsMaps.push(f);
    }
  }
  if (options.sourcemap) jsMaps.unshift(resolve(options.sourcemap));
  if (emulatorLibs.length) {
    const abis = [...new Set(emulatorLibs.map((f) => basename(dirname(f))))].sort().join(', ');
    warnings.push(`${label}: ${emulatorLibs.length} native librar${emulatorLibs.length === 1 ? 'y' : 'ies'} of emulator-only ABIs (${abis}) not uploaded; --include-emulator-abis uploads them`);
  }

  const uniqueMaps = [...new Set(jsMaps)];
  if (uniqueMaps.length > 1 && !options.sourcemap) {
    warnings.push(`${label}: several JS source maps found, using ${uniqueMaps[0]} (pass --sourcemap to choose): ${uniqueMaps.slice(1).join(', ')}`);
  }
  const map = uniqueMaps[0];
  if (map) {
    if (!existsSync(map)) throw new Error(`Argus: ${map} does not exist`);
    paths.add(map);
    const bundle = options.bundle ? resolve(options.bundle) : map.slice(0, -4);
    if (existsSync(bundle)) {
      if (basename(bundle) !== basename(map).slice(0, -4)) {
        warnings.push(`${label}: bundle ${basename(bundle)} and map ${basename(map)} have different names; frames are matched against "${basename(map).slice(0, -4)}"`);
      }
      paths.add(bundle);
    }
  } else warnings.push(`${label}: no JS source map found (*.bundle.map / *.jsbundle.map) — JS frames of this build will stay unsymbolicated`);

  const list = [...paths].sort();
  const files = describe(list);
  if (options.platform === 'ios' && !files.some((f) => f.kind === 'dsym')) warnings.push(`${label}: no .dSYM found — native iOS frames will stay unsymbolicated`);
  if (options.platform === 'android') {
    const mappings = files.filter((f) => f.kind === 'proguard');
    if (mappings.length === 0) warnings.push(`${label}: no mapping.txt found — fine only if R8/ProGuard is disabled for this build`);
    if (mappings.length > 1) throw new Error(`Argus: several mapping.txt files found (${mappings.map((m) => m.path).join(', ')}); point --dir at one build variant`);
  }
  if (list.length === 0) throw new Error(`Argus: nothing to upload for ${label} under ${roots.join(', ')}`);
  return { label, artifactSetId, platform: options.platform, paths: list, files, ...meta(options), warnings };
}

export interface NativeFilesPlanOptions extends UploadMeta {
  platform: MobilePlatform;
  artifactSetId: string;
  /** Exactly these files / `.dSYM` directories, nothing searched: what a build step knows it produced. */
  files: string[];
  label?: string;
}

/**
 * One artifact set from an explicit file list (Xcode phase, Gradle task): every file must exist,
 * the build step names them from its own outputs, so nothing is guessed from a directory walk.
 */
export function planNativeFiles(options: NativeFilesPlanOptions): UploadPlan {
  const label = options.label ?? `native:${options.platform}`;
  const artifactSetId = assertArtifactSetId(options.artifactSetId);
  const list = [...new Set(options.files.map((f) => resolve(f)))].sort();
  for (const f of list) if (!existsSync(f)) throw new Error(`Argus: ${f} does not exist`);
  const files = describe(list);
  if (files.length === 0) throw new Error(`Argus: nothing to upload for ${label}`);
  const mappings = files.filter((f) => f.kind === 'proguard');
  if (mappings.length > 1) throw new Error(`Argus: several mapping.txt files for one set: ${mappings.map((m) => m.path).join(', ')}`);
  return { label, artifactSetId, platform: options.platform, paths: list, files, ...meta(options), warnings: [] };
}

/* ------------------------------------------------------------------ generic */

export interface FilesPlanOptions extends UploadMeta {
  artifactSetId: string;
  platform: BuildPlatform;
  /** Files or directories; directories are searched for `*.map` with their generated file. */
  paths: string[];
  stripPrefix?: string;
  urlPrefix?: string;
  includeBundles?: boolean;
}

/** Any bundler output (esbuild, Vite, a worker build…): source maps plus their generated files. */
export function planFiles(options: FilesPlanOptions): UploadPlan {
  const label = `files:${options.platform}`;
  const warnings: string[] = [];
  const paths: string[] = [];
  const generatedFor: Record<string, string> = {};
  for (const p of options.paths.map((x) => resolve(x))) {
    if (!existsSync(p)) throw new Error(`Argus: ${p} does not exist`);
    if (statSync(p).isDirectory()) {
      const pairs = jsPairs(p, options.includeBundles !== false, warnings, label);
      paths.push(...pairs.paths);
      Object.assign(generatedFor, pairs.generatedFor);
    } else paths.push(p);
  }
  const unique = [...new Set(paths)].sort();
  if (unique.length === 0) throw new Error(`Argus: no artifacts found in ${options.paths.join(', ')}`);
  const plan: UploadPlan = {
    label,
    artifactSetId: assertArtifactSetId(options.artifactSetId),
    platform: options.platform,
    paths: unique,
    files: describe(unique),
    ...meta(options),
    warnings,
  };
  if (options.stripPrefix !== undefined) plan.stripPrefix = resolve(options.stripPrefix);
  if (options.urlPrefix !== undefined) plan.urlPrefix = options.urlPrefix;
  if (Object.keys(generatedFor).length > 0) plan.generatedFor = generatedFor;
  return plan;
}

/* ----------------------------------------------------------- CLI arguments */

/**
 * Arguments for the Rust CLI: `argus artifacts upload …` (flags as defined in
 * crates/cli/src/upload.rs). The upload key is never put on the command line; the CLI reads
 * `ARGUS_UPLOAD_KEY` (and `ARGUS_URL`) from the environment.
 */
export function uploadArgs(plan: UploadPlan, opts: { dryRun?: boolean; url?: string } = {}): string[] {
  const args = ['artifacts', 'upload', '--set-id', plan.artifactSetId, '--platform', plan.platform];
  const flag = (name: string, value: string | undefined): void => {
    if (value !== undefined && value !== '') args.push(name, value);
  };
  flag('--url', opts.url);
  flag('--release', plan.release);
  flag('--dist', plan.dist);
  flag('--native-release', plan.nativeRelease);
  flag('--native-build', plan.nativeBuild);
  flag('--runtime-version', plan.runtimeVersion);
  if (plan.ota) args.push('--ota');
  flag('--update-id', plan.updateId);
  flag('--parent-set-id', plan.parentSetId);
  flag('--git-sha', plan.gitSha);
  flag('--strip-prefix', plan.stripPrefix);
  flag('--url-prefix', plan.urlPrefix);
  if (opts.dryRun) args.push('--dry-run');
  args.push('--', ...plan.paths);
  return args;
}

/** The name a JS file gets in the manifest (`bundle_name`), mirroring the CLI's rule. For display and tests. */
export function manifestName(plan: Pick<UploadPlan, 'stripPrefix' | 'urlPrefix' | 'generatedFor'>, file: string): string {
  const generated = file.endsWith('.map') ? (plan.generatedFor?.[file] ?? file.slice(0, -4)) : file;
  const prefix = plan.stripPrefix;
  const rel = prefix && (generated === prefix || generated.startsWith(prefix.endsWith(sep) ? prefix : prefix + sep)) ? relative(prefix, generated) : basename(generated);
  return `${plan.urlPrefix ?? ''}${rel.split(sep).join('/').replace(/^\/+/, '')}`;
}

/** A copy-pasteable shell command for a plan (paths relative to `cwd` when inside it). */
export function formatCommand(bin: string, args: string[], cwd: string = process.cwd()): string {
  const quote = (s: string): string => (/^[A-Za-z0-9_./:@=+-]+$/.test(s) ? s : `'${s.replace(/'/g, `'\\''`)}'`);
  const short = (s: string): string => {
    if (!s.startsWith(cwd + sep)) return s;
    return relative(cwd, s);
  };
  return [bin, ...args.map((a) => quote(short(a)))].join(' ');
}
