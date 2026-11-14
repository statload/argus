/**
 * Mobile build steps: the native build uploads its own symbols, keyed by the identity the app
 * reports at runtime. Installed by the `@getargus/expo` config plugin (`uploadSymbols`, on by
 * default) and `argus-build setup --preset expo-router`:
 *
 *   iOS      an Xcode run-script phase at the end of the app target → `argus-build xcode`
 *            (every Release build: `expo run:ios --configuration Release`, `xcodebuild`, EAS Build)
 *   Android  `@getargus/expo/android/argus.gradle` → `argus-build gradle` before `assemble<Variant>`
 *            / `bundle<Variant>` of every non-debuggable variant (local, CI, EAS Build)
 *   EAS      `eas-build-on-success` → `argus-build eas-build-hook`: checks the server has the set
 *            the native build step recorded, retries the upload if that step could not finish
 *   OTA      `argus-build eas-update -- <eas update args>`: export with fresh ids, publish exactly
 *            those bytes, upload their maps under the update ids EAS assigned
 *
 * Identity: the artifact set id is generated per build inside the native build (unless
 * ARGUS_ARTIFACT_SET_ID_<PLATFORM> / ARGUS_ARTIFACT_SET_ID is set) and written into the built
 * Info.plist / the merged AndroidManifest, which is what native capture and the JS SDK report
 * (`@getargus/react-native` falls back to the native id for the embedded bundle, never for an OTA
 * bundle). dSYMs, ELF libraries and mapping are additionally matched by the ids inside them.
 *
 * Credentials come from the build environment only (ARGUS_URL, ARGUS_UPLOAD_KEY); nothing is
 * written into the app. ARGUS_SYMBOL_UPLOAD = auto (default: warn once and continue when not
 * configured or when the upload fails) | required (fail the build) | off.
 */
import { execFileSync, spawn } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { basename, dirname, join, resolve } from 'node:path';
import { planExpoExport, planNativeFiles, walkFiles, type MobilePlatform, type UploadPlan } from './collect';
import { newArtifactSetId, isValidArtifactSetId } from './ids';
import { elfInfo, machoUuids } from './native-ids';
import { runUploads, type RunOptions, type RunResult } from './upload';

export type UploadPolicy = 'off' | 'auto' | 'required';

export function uploadPolicy(env: Record<string, string | undefined>, fallback: UploadPolicy = 'auto'): UploadPolicy {
  const v = (env.ARGUS_SYMBOL_UPLOAD ?? '').trim().toLowerCase();
  if (v === 'off' || v === '0' || v === 'false') return 'off';
  if (v === 'required' || v === 'strict') return 'required';
  if (v === 'auto' || v === '1' || v === 'true') return 'auto';
  return fallback;
}

export interface BuildRecord {
  schema_version: 1;
  platform: MobilePlatform;
  source: 'xcode' | 'gradle' | 'eas-update';
  artifact_set_id: string;
  release?: string | undefined;
  native_release?: string | undefined;
  native_build?: string | undefined;
  variant?: string | undefined;
  update_id?: string | undefined;
  created_at: string;
  status: 'uploaded' | 'skipped' | 'failed';
  reason?: string | undefined;
  server?: string | undefined;
  files: { path: string; kind: string; size: number }[];
  /** Ids the server verified inside the uploaded files (or, before upload, read locally). */
  debug_ids: { name: string; kind: string; debug_id: string; arch?: string | undefined }[];
  eas_build_id?: string | undefined;
}

export const recordPath = (projectRoot: string, platform: MobilePlatform): string => join(projectRoot, '.argus', 'builds', `${platform}.json`);

export function readRecord(projectRoot: string, platform: MobilePlatform): BuildRecord | undefined {
  try {
    return JSON.parse(readFileSync(recordPath(projectRoot, platform), 'utf8')) as BuildRecord;
  } catch {
    return undefined;
  }
}

export function writeRecord(projectRoot: string, record: BuildRecord): string {
  const file = recordPath(projectRoot, record.platform);
  mkdirSync(dirname(file), { recursive: true });
  // .argus/ is generated build state: make sure it is never committed by accident.
  const ignore = join(projectRoot, '.argus', '.gitignore');
  if (!existsSync(ignore)) writeFileSync(ignore, '*\n');
  writeFileSync(file, `${JSON.stringify(record, null, 2)}\n`);
  return file;
}

export interface HookIo {
  env: Record<string, string | undefined>;
  log: (line: string) => void;
  /** Upload runner, replaceable in tests. */
  upload?: (plans: UploadPlan[], opts: RunOptions) => Promise<RunResult[]>;
  /** Reads / writes Info.plist string keys (default: plutil). */
  plist?: PlistIo;
  now?: () => Date;
}

export interface PlistIo {
  get(file: string, key: string): string | undefined;
  set(file: string, key: string, value: string): void;
}

export const plutil: PlistIo = {
  get(file, key) {
    try {
      return execFileSync('/usr/bin/plutil', ['-extract', key, 'raw', '-o', '-', file], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim() || undefined;
    } catch {
      return undefined;
    }
  },
  set(file, key, value) {
    execFileSync('/usr/bin/plutil', ['-replace', key, '-string', value, file], { stdio: 'ignore' });
  },
};

const warnPrefix = (env: Record<string, string | undefined>): string => (env.XCODE_VERSION_ACTUAL || env.TARGET_BUILD_DIR ? 'warning: ' : '');
const errorPrefix = (env: Record<string, string | undefined>): string => (env.XCODE_VERSION_ACTUAL || env.TARGET_BUILD_DIR ? 'error: ' : '');

/** Why the upload cannot run, or undefined when it can. */
export function missingCredentials(env: Record<string, string | undefined>): string | undefined {
  const missing = ['ARGUS_URL', 'ARGUS_UPLOAD_KEY'].filter((k) => !env[k]);
  return missing.length ? `${missing.join(' and ')} ${missing.length > 1 ? 'are' : 'is'} not set in the build environment` : undefined;
}

const CREDENTIALS_HELP =
  'Set ARGUS_URL and ARGUS_UPLOAD_KEY (an upload key, never the ingest key) for the build: in the shell for local builds, ' +
  'as EAS environment variables (ARGUS_UPLOAD_KEY with secret visibility) for EAS Build. ' +
  'ARGUS_SYMBOL_UPLOAD=off silences this; ARGUS_SYMBOL_UPLOAD=required fails the build instead.';

interface Outcome {
  code: number;
  record: BuildRecord;
}

/** Runs the upload for one plan under the policy; writes the record. Never throws. */
async function uploadUnderPolicy(plan: UploadPlan, base: Omit<BuildRecord, 'status' | 'files' | 'debug_ids' | 'created_at'>, projectRoot: string, policy: UploadPolicy, io: HookIo, localIds: BuildRecord['debug_ids']): Promise<Outcome> {
  const { env, log } = io;
  const record: BuildRecord = {
    ...base,
    created_at: (io.now?.() ?? new Date()).toISOString(),
    status: 'skipped',
    files: plan.files.map((f) => ({ path: f.path, kind: f.kind, size: f.size })),
    debug_ids: localIds,
  };
  for (const w of plan.warnings) log(`${warnPrefix(env)}[argus] ${w}`);
  const missing = missingCredentials(env);
  if (missing) {
    record.reason = missing;
    writeRecord(projectRoot, record);
    const msg = `[argus] symbols of this ${plan.platform} build were NOT uploaded: ${missing}. Crashes of build ${plan.artifactSetId} will arrive unsymbolicated until they are uploaded. ${CREDENTIALS_HELP}`;
    log(`${policy === 'required' ? errorPrefix(env) : warnPrefix(env)}${msg}`);
    return { code: policy === 'required' ? 1 : 0, record };
  }
  const run = io.upload ?? runUploads;
  let results: RunResult[];
  try {
    results = await run([plan], { env, log, ...(env.ARGUS_BIN ? {} : { transport: 'http' as const }) });
  } catch (e) {
    results = [{ plan, command: 'upload', code: 1, error: e instanceof Error ? e.message : String(e) }];
  }
  const r = results[0];
  record.server = env.ARGUS_URL;
  if (r && r.code === 0) {
    record.status = 'uploaded';
    if (r.http) record.debug_ids = r.http.setFiles.flatMap((f) => f.debugIds.map((d) => ({ name: f.name, kind: f.kind, debug_id: d.debugId, ...(d.arch ? { arch: d.arch } : {}) })));
    writeRecord(projectRoot, record);
    log(`[argus] ${plan.platform} symbols uploaded: artifact set ${plan.artifactSetId} (${plan.files.length} file(s))`);
    return { code: 0, record };
  }
  record.status = 'failed';
  record.reason = r?.error ?? `upload exited with ${r?.code ?? 'no result'}`;
  writeRecord(projectRoot, record);
  const msg = `[argus] symbol upload FAILED for artifact set ${plan.artifactSetId}: ${record.reason}. Crashes of this build stay unsymbolicated until the upload succeeds (EAS: the eas-build-on-success hook retries; locally: argus-build retry-upload --platform ${plan.platform}).`;
  log(`${policy === 'required' ? errorPrefix(env) : warnPrefix(env)}${msg}`);
  return { code: policy === 'required' ? 1 : 0, record };
}

function localNativeIds(plan: UploadPlan): BuildRecord['debug_ids'] {
  const out: BuildRecord['debug_ids'] = [];
  for (const f of plan.files) {
    if (f.kind === 'dsym') for (const id of machoUuids(f.path)) out.push({ name: basename(f.path), kind: 'dsym', debug_id: id.debugId, arch: id.arch });
    if (f.kind === 'elf') {
      const info = elfInfo(f.path);
      if (info?.buildId) out.push({ name: `${basename(dirname(f.path))}/${basename(f.path)}`, kind: 'elf', debug_id: info.buildId, arch: info.arch });
    }
  }
  return out;
}

/* ---------------------------------------------------------------------------------- Xcode */

/**
 * `argus-build xcode`: run by the Xcode phase the config plugin adds after
 * "Bundle React Native code and images". Reads Xcode's build settings from the environment.
 */
export async function xcodeHook(io: HookIo, fallback: UploadPolicy = 'auto'): Promise<number> {
  const { env, log } = io;
  const policy = uploadPolicy(env, fallback);
  if (policy === 'off') {
    log('[argus] ARGUS_SYMBOL_UPLOAD=off: no artifact set id, no symbol upload');
    return 0;
  }
  const config = env.CONFIGURATION ?? '';
  if (/debug/i.test(config) && env.ARGUS_UPLOAD_DEBUG !== '1') {
    log(`[argus] ${config} build: symbols are uploaded for Release builds only (ARGUS_UPLOAD_DEBUG=1 to include ${config})`);
    return 0;
  }
  const need = ['TARGET_BUILD_DIR', 'INFOPLIST_PATH', 'PROJECT_DIR'].filter((k) => !env[k]);
  if (need.length) {
    log(`${errorPrefix(env)}[argus] argus-build xcode must run inside an Xcode build phase (missing ${need.join(', ')})`);
    return policy === 'required' ? 1 : 0;
  }
  const plist = io.plist ?? plutil;
  const projectRoot = resolve(env.PROJECT_ROOT ?? join(env.PROJECT_DIR!, '..'));
  const infoPlist = join(env.TARGET_BUILD_DIR!, env.INFOPLIST_PATH!);
  if (!existsSync(infoPlist)) {
    log(`${errorPrefix(env)}[argus] ${infoPlist} does not exist: the Argus phase must run after the Info.plist is processed`);
    return policy === 'required' ? 1 : 0;
  }
  const version = plist.get(infoPlist, 'CFBundleShortVersionString') ?? env.MARKETING_VERSION ?? '0';
  const build = plist.get(infoPlist, 'CFBundleVersion') ?? env.CURRENT_PROJECT_VERSION ?? '0';
  const bundleId = plist.get(infoPlist, 'CFBundleIdentifier') ?? env.PRODUCT_BUNDLE_IDENTIFIER ?? 'app';
  // The id the app config baked in comes from the SOURCE Info.plist: the built one may still
  // carry the id this phase wrote in an earlier build (Xcode does not reprocess an unchanged plist).
  const sourcePlist = env.INFOPLIST_FILE ? resolve(env.PROJECT_DIR!, env.INFOPLIST_FILE) : undefined;
  const baked = sourcePlist && existsSync(sourcePlist) ? plist.get(sourcePlist, 'ArgusArtifactSetId') : undefined;
  const fromEnv = env.ARGUS_ARTIFACT_SET_ID_IOS || env.ARGUS_ARTIFACT_SET_ID;
  const artifactSetId = fromEnv || baked || newArtifactSetId(`ios-${version}-${build}`);
  if (!isValidArtifactSetId(artifactSetId)) {
    log(`${errorPrefix(env)}[argus] invalid artifact set id ${JSON.stringify(artifactSetId)}`);
    return 1;
  }
  // The identity the app reports: written into the BUILT Info.plist (before code signing).
  if (plist.get(infoPlist, 'ArgusArtifactSetId') !== artifactSetId) plist.set(infoPlist, 'ArgusArtifactSetId', artifactSetId);
  const release = plist.get(infoPlist, 'ArgusRelease') || env.ARGUS_RELEASE || `${bundleId}@${version}+${build}`;
  log(`[argus] iOS build identity: artifact set ${artifactSetId} (${fromEnv ? 'from the environment' : baked ? 'from the app config' : 'generated for this build'}), release ${release}`);

  const files: string[] = [];
  const dsymDir = env.DWARF_DSYM_FOLDER_PATH;
  const own = dsymDir && env.DWARF_DSYM_FILE_NAME ? join(dsymDir, env.DWARF_DSYM_FILE_NAME) : undefined;
  if (own && existsSync(own)) files.push(own);
  const problems: string[] = [];
  if (!own || !existsSync(own)) problems.push(`no dSYM at ${own ?? '$DWARF_DSYM_FOLDER_PATH/$DWARF_DSYM_FILE_NAME'} (DEBUG_INFORMATION_FORMAT must be dwarf-with-dsym): native frames will stay unsymbolicated`);
  // dSYMs of frameworks built in the same build (use_frameworks!) land next to the app's.
  if (dsymDir && existsSync(dsymDir)) {
    for (const name of readdirSync(dsymDir).sort()) if (name.endsWith('.dSYM') && join(dsymDir, name) !== own) files.push(join(dsymDir, name));
  }
  const resources = join(env.TARGET_BUILD_DIR!, env.UNLOCALIZED_RESOURCES_FOLDER_PATH ?? basename(env.WRAPPER_NAME ?? ''));
  const bundle = join(resources, 'main.jsbundle');
  const map = env.SOURCEMAP_FILE || (env.DERIVED_FILE_DIR ? join(env.DERIVED_FILE_DIR, 'main.jsbundle.map') : '');
  if (map && existsSync(map)) {
    files.push(map);
    if (existsSync(bundle)) files.push(bundle);
  } else problems.push(`no JS source map at ${map || '$SOURCEMAP_FILE'}: the "Bundle React Native code and images" phase did not write one (the @getargus/expo plugin sets SOURCEMAP_FILE there; re-run expo prebuild)`);
  for (const p of problems) log(`${policy === 'required' ? errorPrefix(env) : warnPrefix(env)}[argus] ${p}`);
  if (files.length === 0) {
    return policy === 'required' ? 1 : 0;
  }
  // A JS map without a bundle name: frames name `main.jsbundle` whatever the map is called.
  const plan = planNativeFiles({ platform: 'ios', artifactSetId, files, release, nativeRelease: version, nativeBuild: build, gitSha: env.ARGUS_GIT_SHA ?? env.EAS_BUILD_GIT_COMMIT_HASH, label: 'xcode:ios' });
  if (map && existsSync(map) && basename(map) !== 'main.jsbundle.map') plan.warnings.push(`source map ${basename(map)} is not named main.jsbundle.map; it is still the only map of the set, so it describes the embedded bundle`);
  const out = await uploadUnderPolicy(plan, { schema_version: 1, platform: 'ios', source: 'xcode', artifact_set_id: artifactSetId, release, native_release: version, native_build: build, eas_build_id: env.EAS_BUILD_ID }, projectRoot, policy, io, localNativeIds(plan));
  if (problems.length && policy === 'required') return 1;
  return out.code;
}

/* --------------------------------------------------------------------------------- Gradle */

export interface GradleHookOptions {
  /** `android/app`. */
  appDir: string;
  variant: string;
  /** File the Gradle id task wrote (the id merged into the manifest). */
  idFile: string;
  versionName?: string | undefined;
  versionCode?: string | undefined;
  applicationId?: string | undefined;
  policy?: UploadPolicy | undefined;
  /** Native libraries: `debug` (default: only those with DWARF or a symbol table), `all`, `none`. */
  nativeLibs?: 'debug' | 'all' | 'none' | undefined;
  /** Also upload the libraries of the emulator-only ABIs (x86, x86_64). Default: left out. */
  includeEmulatorAbis?: boolean | undefined;
}

/**
 * ABIs that only emulators run. Their native libraries were 47 % of a measured React Native
 * Android build (314 of 671 MB, docs/adr/0034 §3); a phone never reports a frame from them.
 */
export const EMULATOR_ABIS: readonly string[] = ['x86', 'x86_64'];

/** The ABI directory a merged native library sits in (`…/lib/<abi>/libfoo.so`). */
export function abiOf(file: string): string | undefined {
  const parts = file.split(/[\\/]/);
  return parts.length >= 2 ? parts[parts.length - 2] : undefined;
}

function firstExisting(paths: string[]): string | undefined {
  return paths.find((p) => existsSync(p));
}

/** What a Gradle build of `variant` left for Argus, by the output paths of AGP and the React Native Gradle plugin. */
export function androidVariantOutputs(
  appDir: string,
  variant: string,
  nativeLibs: 'debug' | 'all' | 'none' = 'debug',
  includeEmulatorAbis = false,
): { mapping?: string; sourcemap?: string; bundle?: string; libs: string[]; skippedLibs: string[]; emulatorLibs: string[] } {
  const b = join(appDir, 'build');
  const mapping = firstExisting([join(b, 'outputs', 'mapping', variant, 'mapping.txt')]);
  const cap = variant.charAt(0).toUpperCase() + variant.slice(1);
  const sourcemap = firstExisting([
    join(b, 'generated', 'sourcemaps', 'react', variant, 'index.android.bundle.map'),
    join(b, 'generated', 'sourcemaps', `createBundle${cap}JsAndAssets`, 'index.android.bundle.map'),
  ]);
  const bundle = firstExisting([
    join(b, 'generated', 'assets', 'react', variant, 'index.android.bundle'),
    join(b, 'generated', 'assets', `createBundle${cap}JsAndAssets`, 'index.android.bundle'),
  ]);
  const libs: string[] = [];
  const skippedLibs: string[] = [];
  const emulatorLibs: string[] = [];
  const libRoot = join(b, 'intermediates', 'merged_native_libs', variant);
  if (nativeLibs !== 'none' && existsSync(libRoot)) {
    for (const f of walkFiles(libRoot, { skipDirs: new Set() })) {
      if (!f.endsWith('.so')) continue;
      if (!includeEmulatorAbis && EMULATOR_ABIS.includes(abiOf(f) ?? '')) {
        emulatorLibs.push(f);
        continue;
      }
      const info = elfInfo(f);
      if (!info?.buildId) {
        skippedLibs.push(f);
        continue;
      }
      if (nativeLibs === 'all' || info.hasDebugInfo || info.hasSymtab) libs.push(f);
      else skippedLibs.push(f);
    }
  }
  return { ...(mapping ? { mapping } : {}), ...(sourcemap ? { sourcemap } : {}), ...(bundle ? { bundle } : {}), libs, skippedLibs, emulatorLibs };
}

/** The build output's line about the emulator-only libraries it left out. */
export function emulatorAbiNote(files: string[]): string {
  let bytes = 0;
  for (const f of files) {
    try {
      bytes += statSync(f).size;
    } catch {
      /* counted as 0 */
    }
  }
  const abis = [...new Set(files.map((f) => abiOf(f) ?? '?'))].sort().join(', ');
  return `${files.length} native librar${files.length === 1 ? 'y' : 'ies'} of emulator-only ABIs (${abis}, ${(bytes / 1e6).toFixed(1)} MB) not uploaded: crashes on an emulator stay unsymbolicated in native frames; ARGUS_EMULATOR_ABIS=include (or --include-emulator-abis) uploads them`;
}

/** `argus-build gradle`: run by the `argusUpload<Variant>` task of `@getargus/expo/android/argus.gradle`. */
export async function gradleHook(options: GradleHookOptions, io: HookIo): Promise<number> {
  const { env, log } = io;
  const policy = uploadPolicy(env, options.policy ?? 'auto');
  if (policy === 'off') {
    log('[argus] ARGUS_SYMBOL_UPLOAD=off: no symbol upload');
    return 0;
  }
  const appDir = resolve(options.appDir);
  const projectRoot = resolve(appDir, '..', '..');
  let artifactSetId = '';
  try {
    artifactSetId = readFileSync(options.idFile, 'utf8').trim();
  } catch {
    /* reported below */
  }
  if (!isValidArtifactSetId(artifactSetId)) {
    log(`[argus] ${options.idFile} holds no artifact set id: the id task did not run for ${options.variant}`);
    return policy === 'required' ? 1 : 0;
  }
  const version = options.versionName ?? '0';
  const build = options.versionCode ?? '0';
  const release = env.ARGUS_RELEASE || `${options.applicationId ?? 'app'}@${version}+${build}`;
  log(`[argus] Android build identity (${options.variant}): artifact set ${artifactSetId}, release ${release}`);
  const includeEmulatorAbis = options.includeEmulatorAbis ?? env.ARGUS_EMULATOR_ABIS === 'include';
  const out = androidVariantOutputs(appDir, options.variant, options.nativeLibs ?? ((env.ARGUS_NATIVE_LIBS as GradleHookOptions['nativeLibs']) || 'debug'), includeEmulatorAbis);
  const problems: string[] = [];
  if (!out.sourcemap) problems.push(`no Hermes source map under ${join(appDir, 'build', 'generated', 'sourcemaps')} for ${options.variant}: JS frames of this build will stay minified`);
  if (!out.mapping) log(`[argus] no R8 mapping for ${options.variant} (minify disabled): Java/Kotlin frames are already readable`);
  if (out.skippedLibs.length) log(`[argus] ${out.skippedLibs.length} stripped native librar${out.skippedLibs.length === 1 ? 'y' : 'ies'} not uploaded (no DWARF / symbol table; ARGUS_NATIVE_LIBS=all uploads them too)`);
  if (out.emulatorLibs.length) log(`[argus] ${emulatorAbiNote(out.emulatorLibs)}`);
  for (const p of problems) log(`[argus] ${policy === 'required' ? 'error' : 'warning'}: ${p}`);
  const files = [out.mapping, out.sourcemap, out.sourcemap ? out.bundle : undefined, ...out.libs].filter((f): f is string => !!f);
  if (files.length === 0) return policy === 'required' ? 1 : 0;
  const plan = planNativeFiles({ platform: 'android', artifactSetId, files, release, nativeRelease: version, nativeBuild: build, gitSha: env.ARGUS_GIT_SHA ?? env.EAS_BUILD_GIT_COMMIT_HASH, label: `gradle:${options.variant}` });
  const res = await uploadUnderPolicy(
    plan,
    { schema_version: 1, platform: 'android', source: 'gradle', artifact_set_id: artifactSetId, release, native_release: version, native_build: build, variant: options.variant, eas_build_id: env.EAS_BUILD_ID },
    projectRoot,
    policy,
    io,
    localNativeIds(plan),
  );
  if (problems.length && policy === 'required') return 1;
  return res.code;
}

/* ------------------------------------------------------------------------------- re-upload */

interface SetStatus {
  status?: string;
  files?: { name?: string; state?: string; detail?: string }[];
}

async function fetchSetStatus(url: string, key: string, id: string, doFetch: typeof fetch = fetch): Promise<SetStatus | 'missing' | string> {
  try {
    const res = await doFetch(`${url.replace(/\/+$/, '')}/v1/artifact-sets/${encodeURIComponent(id)}`, { headers: { authorization: `Bearer ${key}` } });
    if (res.status === 404) return 'missing';
    if (!res.ok) return `HTTP ${res.status}`;
    return (await res.json()) as SetStatus;
  } catch (e) {
    return `cannot reach ${url} (${e instanceof Error ? e.message : String(e)})`;
  }
}

/** Uploads again what a record lists (idempotent: identical manifest, blobs the server has are skipped). */
export async function retryFromRecord(projectRoot: string, platform: MobilePlatform, io: HookIo, policy: UploadPolicy): Promise<number> {
  const { log } = io;
  const rec = readRecord(projectRoot, platform);
  if (!rec) {
    log(`[argus] no record at ${recordPath(projectRoot, platform)}: the native build step did not run (is the @getargus/expo plugin listed with uploadSymbols, and was this a Release build?)`);
    return policy === 'required' ? 1 : 0;
  }
  const gone = rec.files.filter((f) => !existsSync(f.path));
  if (gone.length) {
    log(`[argus] ${gone.length} file(s) of set ${rec.artifact_set_id} are gone (${gone.map((f) => f.path).join(', ')}); upload them from the build output again`);
    return policy === 'required' ? 1 : 0;
  }
  const plan = planNativeFiles({
    platform,
    artifactSetId: rec.artifact_set_id,
    files: rec.files.map((f) => f.path),
    release: rec.release,
    nativeRelease: rec.native_release,
    nativeBuild: rec.native_build,
    label: `retry:${platform}`,
  });
  const base = { schema_version: 1 as const, platform, source: rec.source, artifact_set_id: rec.artifact_set_id, release: rec.release, native_release: rec.native_release, native_build: rec.native_build, variant: rec.variant, eas_build_id: io.env.EAS_BUILD_ID ?? rec.eas_build_id };
  return (await uploadUnderPolicy(plan, base, projectRoot, policy, io, rec.debug_ids)).code;
}

/**
 * `argus-build eas-build-hook` (package.json `eas-build-on-success`). EAS runs it in the project
 * directory after a successful build, with the build's environment (EAS_BUILD_PLATFORM, …).
 * The native build step already uploaded; this confirms the server has the set ready and
 * retries when that step was skipped or failed, so a flaky network inside Xcode/Gradle does not
 * leave a store build without symbols.
 */
export async function easBuildHook(io: HookIo, projectRoot: string, doFetch?: typeof fetch): Promise<number> {
  const { env, log } = io;
  const policy = uploadPolicy(env);
  if (policy === 'off') return 0;
  const platform = env.EAS_BUILD_PLATFORM;
  if (platform !== 'ios' && platform !== 'android') {
    log('[argus] eas-build-hook: EAS_BUILD_PLATFORM is not ios or android (run by EAS as eas-build-on-success)');
    return policy === 'required' ? 1 : 0;
  }
  const rec = readRecord(projectRoot, platform);
  if (!rec) return retryFromRecord(projectRoot, platform, io, policy);
  const missing = missingCredentials(env);
  if (missing && rec.status === 'uploaded') {
    log(`[argus] warning: the native build step uploaded set ${rec.artifact_set_id} to ${rec.server ?? 'the server'}, but this hook cannot confirm it: ${missing} here`);
    return 0;
  }
  if (missing) {
    log(`[argus] ${policy === 'required' ? 'error' : 'warning'}: EAS build ${env.EAS_BUILD_ID ?? ''} symbols NOT uploaded (set ${rec.artifact_set_id}): ${missing}. ${CREDENTIALS_HELP}`);
    return policy === 'required' ? 1 : 0;
  }
  const status = await fetchSetStatus(env.ARGUS_URL!, env.ARGUS_UPLOAD_KEY!, rec.artifact_set_id, doFetch);
  if (typeof status === 'object' && status.status === 'ready') {
    log(`[argus] EAS build ${env.EAS_BUILD_ID ?? ''}: artifact set ${rec.artifact_set_id} is ready on ${env.ARGUS_URL} (${status.files?.length ?? 0} file(s))`);
    for (const d of rec.debug_ids) log(`[argus]   ${d.kind} ${d.name}: ${d.debug_id}${d.arch ? ` (${d.arch})` : ''}`);
    if (env.EAS_BUILD_ID && rec.eas_build_id !== env.EAS_BUILD_ID) writeRecord(projectRoot, { ...rec, eas_build_id: env.EAS_BUILD_ID });
    return 0;
  }
  log(`[argus] set ${rec.artifact_set_id} is not ready on the server (${typeof status === 'object' ? status.status : status}); uploading from the build output again`);
  return retryFromRecord(projectRoot, platform, io, policy);
}

/* ------------------------------------------------------------------------------------- OTA */

export interface EasUpdateOptions {
  projectRoot: string;
  platforms: MobilePlatform[];
  /** Export directory (default `dist`). */
  outDir: string;
  /** Arguments passed to `eas update` (branch, channel, environment, message …). */
  easArgs: string[];
  /** `eas` command (default `npx eas-cli`); `none` exports and uploads without publishing (self-hosted updates). */
  eas: string[] | 'none';
  release?: string | undefined;
  runtimeVersion?: string | undefined;
  parentSetIds: Partial<Record<MobilePlatform, string>>;
  /** Runs a command; resolves with exit code and stdout. Replaceable in tests. */
  exec?: (argv: string[], opts: { cwd: string; env: Record<string, string | undefined>; capture: boolean }) => Promise<{ code: number; stdout: string }>;
}

function defaultExec(argv: string[], opts: { cwd: string; env: Record<string, string | undefined>; capture: boolean }): Promise<{ code: number; stdout: string }> {
  return new Promise((done, fail) => {
    const child = spawn(argv[0]!, argv.slice(1), { cwd: opts.cwd, env: opts.env as NodeJS.ProcessEnv, stdio: ['inherit', opts.capture ? 'pipe' : 'inherit', 'inherit'] });
    let stdout = '';
    child.stdout?.on('data', (c: Buffer) => (stdout += c.toString()));
    child.on('error', fail);
    child.on('close', (code) => done({ code: code ?? 1, stdout }));
  });
}

/** The update entries `eas update --json` prints (and writes to eas-update-metadata.json). */
export function parseEasUpdateJson(stdout: string): { id: string; platform: string; group?: string; runtimeVersion?: string }[] {
  const start = stdout.indexOf('[');
  const end = stdout.lastIndexOf(']');
  if (start === -1 || end < start) return [];
  try {
    const data = JSON.parse(stdout.slice(start, end + 1)) as unknown[];
    return data.filter((u): u is { id: string; platform: string } => !!u && typeof (u as { id?: unknown }).id === 'string' && typeof (u as { platform?: unknown }).platform === 'string');
  } catch {
    return [];
  }
}

/**
 * `argus-build eas-update [--platform ios|android|all] [--dir dist] -- <eas update args>`:
 *   1. a fresh artifact set id per platform (unless ARGUS_ARTIFACT_SET_ID_<P> is set);
 *   2. `expo export --dump-sourcemap` with those ids in the environment (withArgus compiles them in);
 *   3. `eas update --skip-bundler --input-dir <dir> --json` publishes exactly those bytes;
 *   4. the maps are uploaded per platform under the update ids EAS returned.
 * Missing credentials: one warning and the update is still published (policy auto), or nothing is
 * published (required). A failed upload after publishing exits 1 and prints the retry command;
 * events that arrive meanwhile are re-resolved when the set is finalized.
 */
export async function easUpdate(options: EasUpdateOptions, io: HookIo): Promise<number> {
  const { env, log } = io;
  const policy = uploadPolicy(env);
  const exec = options.exec ?? defaultExec;
  const ids: Partial<Record<MobilePlatform, string>> = {};
  for (const p of options.platforms) ids[p] = env[`ARGUS_ARTIFACT_SET_ID_${p.toUpperCase()}`] || newArtifactSetId(`${p}-ota`);
  const missing = missingCredentials(env);
  if (missing && policy === 'required') {
    log(`[argus] error: ${missing}; nothing exported or published (ARGUS_SYMBOL_UPLOAD=required). ${CREDENTIALS_HELP}`);
    return 1;
  }
  const childEnv: Record<string, string | undefined> = { ...env };
  for (const p of options.platforms) childEnv[`ARGUS_ARTIFACT_SET_ID_${p.toUpperCase()}`] = ids[p];
  const outDir = resolve(options.projectRoot, options.outDir);
  const platformArgs = options.platforms.flatMap((p) => ['--platform', p]);
  log(`[argus] exporting ${options.platforms.join(' + ')} with artifact set ${options.platforms.map((p) => `${p}=${ids[p]}`).join(', ')}`);
  const exp = await exec(['npx', 'expo', 'export', ...platformArgs, '--dump-sourcemap', '--output-dir', outDir], { cwd: options.projectRoot, env: childEnv, capture: false });
  if (exp.code !== 0) {
    log('[argus] error: expo export failed; nothing published');
    return exp.code || 1;
  }
  const updateIds: Partial<Record<MobilePlatform, string>> = {};
  let runtimeVersion = options.runtimeVersion;
  if (options.eas !== 'none') {
    const pub = await exec([...options.eas, 'update', '--skip-bundler', '--input-dir', outDir, '--json', '--non-interactive', ...platformArgsForEas(options.platforms), ...options.easArgs], { cwd: options.projectRoot, env: childEnv, capture: true });
    if (pub.code !== 0) {
      log('[argus] error: eas update failed; the maps were not uploaded (nothing was published)');
      return pub.code || 1;
    }
    for (const u of parseEasUpdateJson(pub.stdout)) {
      if (u.platform === 'ios' || u.platform === 'android') {
        updateIds[u.platform] = u.id;
        runtimeVersion ??= u.runtimeVersion;
      }
    }
    log(`[argus] published: ${options.platforms.map((p) => `${p} update ${updateIds[p] ?? '(id not in eas output)'}`).join(', ')}`);
  }
  if (missing) {
    log(`[argus] warning: the update is ${options.eas === 'none' ? 'exported' : 'published'} but its source maps were NOT uploaded: ${missing}. JS errors of this update will stay minified. ${CREDENTIALS_HELP}`);
    return 0;
  }
  let plans: UploadPlan[];
  try {
    plans = planExpoExport({ exportDir: outDir, artifactSetIds: ids, platforms: options.platforms, updateId: updateIds, parentSetIds: options.parentSetIds, release: options.release ?? env.ARGUS_RELEASE, runtimeVersion });
  } catch (e) {
    log(`[argus] error: ${e instanceof Error ? e.message : String(e)}`);
    return 1;
  }
  const run = io.upload ?? runUploads;
  let failed = false;
  for (const plan of plans) {
    const results = await run([plan], { env, log, ...(env.ARGUS_BIN ? {} : { transport: 'http' as const }) }).catch((e: unknown) => [{ plan, command: 'upload', code: 1, error: e instanceof Error ? e.message : String(e) }] as RunResult[]);
    const p = plan.platform as MobilePlatform;
    const ok = results[0]?.code === 0;
    writeRecord(options.projectRoot, {
      schema_version: 1,
      platform: p,
      source: 'eas-update',
      artifact_set_id: plan.artifactSetId,
      release: plan.release,
      update_id: plan.updateId,
      created_at: (io.now?.() ?? new Date()).toISOString(),
      status: ok ? 'uploaded' : 'failed',
      reason: ok ? undefined : results[0]?.error,
      server: env.ARGUS_URL,
      files: plan.files.map((f) => ({ path: f.path, kind: f.kind, size: f.size })),
      debug_ids: [],
    });
    if (!ok) {
      failed = true;
      log(
        `[argus] error: ${p} update ${plan.updateId ?? ''} is live but its maps were not uploaded (${results[0]?.error ?? 'upload failed'}). Retry: argus-build upload expo-export --dir ${outDir} --platform ${p} --${p}-set-id ${plan.artifactSetId}${plan.updateId ? ` --${p}-update-id ${plan.updateId}` : ''}`,
      );
    }
  }
  return failed ? 1 : 0;
}

function platformArgsForEas(platforms: MobilePlatform[]): string[] {
  return platforms.length === 2 ? ['--platform', 'all'] : ['--platform', platforms[0]!];
}

/** For `discover`: does an `.argus/builds` record exist and what did the last build do? */
export function lastBuilds(projectRoot: string): BuildRecord[] {
  return (['ios', 'android'] as const).map((p) => readRecord(projectRoot, p)).filter((r): r is BuildRecord => !!r);
}
