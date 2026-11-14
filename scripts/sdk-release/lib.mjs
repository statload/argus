// Shared helpers of the SDK release tooling (docs/releases/README.md).
//
// Everything here works on the six packages under packages/ and on the tarballs `pnpm pack` makes
// of them. No network unless a function says so.
import { execFileSync, spawn } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import zlib from 'node:zlib';

export const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
export const SCOPE = '@getargus/';

/** Short name (`core`, `react-native` …) of a scoped package name. */
export const short = (name) => name.slice(SCOPE.length);

/** The publishable packages, read from packages/*\/package.json. */
export function packages(root = ROOT) {
  const out = [];
  for (const dir of fs.readdirSync(path.join(root, 'packages')).sort()) {
    const file = path.join(root, 'packages', dir, 'package.json');
    if (!fs.existsSync(file)) continue;
    const manifest = JSON.parse(fs.readFileSync(file, 'utf8'));
    if (manifest.private) continue;
    out.push({ dir: path.join(root, 'packages', dir), rel: `packages/${dir}`, name: manifest.name, version: manifest.version, manifest });
  }
  return out;
}

/** Edges between our own packages: every dependency kind, so a consumer never sees a dependency that is not out yet. */
export function internalDeps(manifest) {
  const kinds = ['dependencies', 'peerDependencies', 'optionalDependencies', 'devDependencies'];
  const deps = new Set();
  for (const kind of kinds) for (const dep of Object.keys(manifest[kind] ?? {})) if (dep.startsWith(SCOPE) && dep !== manifest.name) deps.add(dep);
  return [...deps];
}

/** Packages in publish order: every package after the packages it names (stable, by name otherwise). */
export function publishOrder(list) {
  const byName = new Map(list.map((p) => [p.name, p]));
  const done = new Set();
  const visiting = new Set();
  const out = [];
  const visit = (p, trail) => {
    if (done.has(p.name)) return;
    if (visiting.has(p.name)) throw new Error(`dependency cycle between packages: ${[...trail, p.name].join(' -> ')}`);
    visiting.add(p.name);
    for (const dep of internalDeps(p.manifest).sort()) {
      const target = byName.get(dep);
      // Dev-only edges to a package that is not ours are ignored; a runtime edge must resolve.
      if (target) visit(target, [...trail, p.name]);
    }
    visiting.delete(p.name);
    done.add(p.name);
    out.push(p);
  };
  for (const p of [...list].sort((a, b) => (a.name < b.name ? -1 : 1))) visit(p, []);
  return out;
}

// ------------------------------------------------------------------ version stamps

/**
 * Every place, besides package.json, that carries a package's version. `stamp` rewrites them all,
 * `check-tarballs` asserts that the packed files agree with the manifest. A new version constant
 * in the code must be added here, or the check fails on it.
 */
export const VERSION_SITES = [
  { file: 'packages/sdk-core/src/client.ts', re: /(CORE_SDK_VERSION = ')([^']+)(')/g },
  { file: 'packages/sdk-browser/src/index.ts', re: /(SDK_VERSION = ')([^']+)(')/g },
  { file: 'packages/sdk-node/src/index.ts', re: /(SDK_VERSION = ')([^']+)(')/g },
  { file: 'packages/sdk-node/src/next-edge.ts', re: /(sdk: \{ name: '[^']+', version: ')([^']+)(')/g },
  { file: 'packages/sdk-react-native/src/index.ts', re: /(SDK_VERSION = ')([^']+)(')/g },
  { file: 'packages/build-tools/src/setup/verify.ts', re: /(sdk: \{ name: 'argus-build-verify', version: ')([^']+)(')/g },
  { file: 'packages/expo-observability/ios/KSCrashCollector.swift', re: /(static let sdkVersion = ")([^"]+)(")/g },
  { file: 'packages/expo-observability/android/src/main/java/dev/argus/observability/ArgusCapture.kt', re: /(private const val SDK_VERSION = ")([^"]+)(")/g },
  { file: 'packages/expo-observability/android/build.gradle', re: /(^version = ')([^']+)(')/gm },
  { file: 'packages/expo-observability/android/build.gradle', re: /(versionName ')([^']+)(')/g },
];

/** The versions written at every site (for the lockstep check). */
export function siteVersions(root = ROOT) {
  const out = [];
  for (const site of VERSION_SITES) {
    const text = fs.readFileSync(path.join(root, site.file), 'utf8');
    const found = [...text.matchAll(new RegExp(site.re.source, site.re.flags))].map((m) => m[2]);
    if (found.length === 0) out.push({ file: site.file, version: undefined });
    for (const v of found) out.push({ file: site.file, version: v });
  }
  return out;
}

/**
 * Sets every package (and every version site) to `version`, workspace ranges untouched (pnpm pack
 * turns `workspace:*` into the exact version). Returns a function that puts the files back.
 */
export function stamp(version, root = ROOT) {
  if (!/^\d+\.\d+\.\d+(-rc\.\d+)?$/.test(version)) throw new Error(`not a release version: ${version}`);
  const originals = new Map();
  const write = (file, text) => {
    if (!originals.has(file)) originals.set(file, fs.readFileSync(file, 'utf8'));
    fs.writeFileSync(file, text);
  };
  for (const p of packages(root)) {
    const file = path.join(p.dir, 'package.json');
    const text = fs.readFileSync(file, 'utf8');
    write(file, text.replace(/("version":\s*")[^"]+(")/, `$1${version}$2`));
  }
  for (const site of VERSION_SITES) {
    const file = path.join(root, site.file);
    const text = fs.readFileSync(file, 'utf8');
    write(file, text.replace(new RegExp(site.re.source, site.re.flags), `$1${version}$3`));
  }
  return () => {
    for (const [file, text] of originals) fs.writeFileSync(file, text);
  };
}

// ------------------------------------------------------------------ source fingerprints

/** Files of a package that decide what its tarball contains: tracked, and not tests or prose. */
export function sourceFiles(pkg, root = ROOT) {
  const listed = execFileSync('git', ['ls-files', '-z', '--', pkg.rel], { cwd: root, encoding: 'utf8' }).split('\0').filter(Boolean);
  const excluded = /(^|\/)(test|tests|Tests|__tests__|typetest)\/|\.test\.[cm]?[jt]sx?$|(^|\/)(README|CHANGELOG)\.md$|vitest\.config\.ts$/;
  return listed.filter((f) => !excluded.test(f.slice(pkg.rel.length + 1))).sort();
}

/**
 * sha256 over a package's sources with every version stamp replaced by a placeholder, so x.y.z-rc.1
 * and x.y.z of one commit have the same fingerprint and any code change gives another one. For
 * @getargus/expo the Rust core's own source hash is part of it (the binaries ship in the tarball).
 */
export function fingerprint(pkg, root = ROOT) {
  const h = crypto.createHash('sha256');
  const sites = VERSION_SITES.filter((s) => s.file.startsWith(`${pkg.rel}/`));
  for (const rel of sourceFiles(pkg, root)) {
    const abs = path.join(root, rel);
    if (!fs.existsSync(abs)) continue; // deleted in the working tree
    let text = fs.readFileSync(abs);
    if (rel === `${pkg.rel}/package.json`) {
      const m = JSON.parse(text.toString('utf8'));
      delete m.version;
      text = Buffer.from(JSON.stringify(m));
    } else {
      const own = sites.filter((s) => s.file === rel);
      if (own.length) {
        let s = text.toString('utf8');
        for (const site of own) s = s.replace(new RegExp(site.re.source, site.re.flags), '$1<version>$3');
        text = Buffer.from(s);
      }
    }
    h.update(rel.slice(pkg.rel.length + 1));
    h.update('\0');
    h.update(text);
    h.update('\0');
  }
  if (pkg.name === '@getargus/expo') {
    h.update(execFileSync('node', [path.join(pkg.dir, 'scripts/native-core.js'), 'source-hash'], { cwd: root, encoding: 'utf8' }).trim());
  }
  return h.digest('hex');
}

// ------------------------------------------------------------------ tarballs

/** Entries of a .tgz (npm tarballs are plain ustar): [{ path, size, data }]. */
export function readTarball(file) {
  const buf = zlib.gunzipSync(fs.readFileSync(file));
  const out = [];
  let off = 0;
  let longName;
  while (off + 512 <= buf.length) {
    const header = buf.subarray(off, off + 512);
    if (header.every((b) => b === 0)) break;
    const str = (a, b) => header.subarray(a, b).toString('utf8').replace(/\0.*$/s, '');
    let name = str(0, 100);
    const prefix = str(345, 500);
    if (prefix) name = `${prefix}/${name}`;
    const size = parseInt(str(124, 136).trim() || '0', 8);
    const type = String.fromCharCode(header[156] || 48);
    const data = buf.subarray(off + 512, off + 512 + size);
    off += 512 + Math.ceil(size / 512) * 512;
    if (type === 'L') {
      longName = data.toString('utf8').replace(/\0.*$/s, '');
      continue;
    }
    if (longName) {
      name = longName;
      longName = undefined;
    }
    if (type === '0' || type === '\0' || type === '7') out.push({ path: name.replace(/^package\//, ''), size, data: Buffer.from(data), mode: parseInt(str(100, 108).trim() || '0', 8) });
  }
  return out;
}

export const integrity = (file) => `sha512-${crypto.createHash('sha512').update(fs.readFileSync(file)).digest('base64')}`;

/**
 * Content of a tarball with the package's own version replaced by a placeholder: what must be
 * equal between a release candidate and the final version built from the same commit.
 */
export function normalizedContent(file, version) {
  // Bundler chunk names are content hashes (`chunk-ABCD1234.js`, `cli-BYCKlUuP.d.ts`): the version
  // string inside a chunk changes its name. Names and references are masked; the files are then
  // compared as a sorted multiset (path + content), so equal code under other hash names is equal.
  const chunk = /\b([A-Za-z]+)-[A-Za-z0-9_]{8}(?=\.(?:d\.[cm]?ts|[cm]?js)\b)/g;
  const items = readTarball(file).map((f) => {
    let data = f.data;
    if (f.path === 'native-core/manifest.json') {
      // Written by the Rust core build with the checkout's version, before any stamping.
      const m = JSON.parse(data.toString('utf8'));
      delete m.package_version;
      data = Buffer.from(JSON.stringify(m));
    } else if (/\.(json|[cm]?js|ts|cts|mts|swift|kt|gradle|podspec)$/.test(f.path)) {
      data = Buffer.from(data.toString('utf8').split(version).join('<version>').replace(chunk, '$1-<hash>').replace(/\b_chunk[A-Z0-9]{8}(c?js)\b/g, '_chunk<hash>$1'));
    }
    return `${f.path.replace(chunk, '$1-<hash>')}\0${crypto.createHash('sha256').update(data).digest('hex')}`;
  });
  return crypto.createHash('sha256').update(items.sort().join('\n')).digest('hex');
}

// ------------------------------------------------------------------ processes

/** Runs a command, returns { code, stdout, stderr } (never throws on a non-zero exit). */
export function run(cmd, args, opts = {}) {
  return new Promise((resolve) => {
    const child = spawn(cmd, args, { cwd: opts.cwd ?? ROOT, env: { ...process.env, ...opts.env }, stdio: ['ignore', 'pipe', 'pipe'] });
    let stdout = '';
    let stderr = '';
    child.stdout.on('data', (d) => {
      stdout += d;
      if (opts.echo) process.stdout.write(d);
    });
    child.stderr.on('data', (d) => {
      stderr += d;
      if (opts.echo) process.stderr.write(d);
    });
    const timer = opts.timeoutMs ? setTimeout(() => child.kill('SIGKILL'), opts.timeoutMs) : undefined;
    child.on('error', (e) => {
      clearTimeout(timer);
      resolve({ code: 127, stdout, stderr: `${stderr}${e.message}` });
    });
    child.on('close', (code) => {
      clearTimeout(timer);
      resolve({ code: code ?? 1, stdout, stderr });
    });
  });
}

/** Like `run`, but throws with the output when the command fails. */
export async function must(cmd, args, opts = {}) {
  const r = await run(cmd, args, opts);
  if (r.code !== 0) throw new Error(`${cmd} ${args.join(' ')} exited ${r.code}\n${r.stdout.slice(-4000)}\n${r.stderr.slice(-4000)}`);
  return r;
}

export function parseArgs(argv, spec = {}) {
  const out = { _: [] };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (!a.startsWith('--')) {
      out._.push(a);
      continue;
    }
    const [key, inline] = a.slice(2).split('=', 2);
    if (spec[key] === 'bool') out[key] = true;
    else out[key] = inline ?? argv[++i];
  }
  return out;
}

export const kib = (n) => `${(n / 1024).toFixed(1)} KiB`;
