#!/usr/bin/env node
// How SDK versions move (docs/releases/README.md):
//
//   release.mjs check               CI: the rules below hold
//   release.mjs cut <version>       consume the change records into CHANGELOG.md, stamp <version>
//                                   everywhere, record the source fingerprints of the cut
//   release.mjs verify-tag <tag>    publish workflow: the tag names this checkout's cut
//   release.mjs notes <version>     print the changelog section (release notes)
//   release.mjs fingerprint         print the current fingerprints
//
// Rules (`check`):
//   1. All six packages and every version constant carry one version (lockstep: the packages
//      depend on each other at exactly that version).
//   2. Every change record in docs/releases/changes/ is well formed and names known packages.
//   3. A version recorded in docs/releases/releases.json is frozen: when a package's sources no
//      longer match the fingerprint recorded for its current version, a change record naming that
//      package must exist (the change is "unreleased", and will need a new version).
//   4. A version on `main` that is not recorded is a cut that has not happened: only allowed while
//      no package has ever been cut (the first cut creates releases.json).
// The publish workflow refuses a tag whose version is not recorded or whose fingerprints differ:
// one version number = one set of sources, and npm refuses to replace a version anyway.
import fs from 'node:fs';
import path from 'node:path';
import { ROOT, VERSION_SITES, fingerprint, packages, short, siteVersions, stamp } from './lib.mjs';

const CHANGES = path.join(ROOT, 'docs/releases/changes');
const RELEASES = path.join(ROOT, 'docs/releases/releases.json');
const CHANGELOG = path.join(ROOT, 'docs/releases/CHANGELOG.md');
const TYPES = ['breaking', 'feature', 'fix'];

function readReleases() {
  return fs.existsSync(RELEASES) ? JSON.parse(fs.readFileSync(RELEASES, 'utf8')) : { versions: {} };
}

export function readChanges(dir = CHANGES) {
  if (!fs.existsSync(dir)) return [];
  const known = new Set(packages().map((p) => short(p.name)));
  return fs
    .readdirSync(dir)
    .filter((f) => f.endsWith('.md') && f !== 'README.md')
    .sort()
    .map((file) => {
      const text = fs.readFileSync(path.join(dir, file), 'utf8');
      const m = /^---\n([\s\S]*?)\n---\n([\s\S]*)$/.exec(text);
      const problems = [];
      if (!m) return { file, problems: ['no front matter (--- … ---)'] };
      const meta = {};
      for (const line of m[1].split('\n')) {
        const kv = /^(\w+):\s*(.*)$/.exec(line);
        if (!kv) continue;
        const [, k, v] = kv;
        meta[k] = /^\[.*\]$/.test(v) ? v.slice(1, -1).split(',').map((s) => s.trim()).filter(Boolean) : v.trim();
      }
      const pkgs = Array.isArray(meta.packages) ? meta.packages : [];
      if (!pkgs.length) problems.push('packages: is missing');
      for (const p of pkgs) if (!known.has(p)) problems.push(`unknown package ${p}`);
      if (!TYPES.includes(meta.type)) problems.push(`type: must be one of ${TYPES.join(', ')}`);
      if (!['true', 'false'].includes(meta.wire)) problems.push('wire: must be true or false');
      const body = m[2].trim();
      const at = body.search(/^Upgrade:/m);
      const text_ = (at === -1 ? body : body.slice(0, at)).trim();
      const upgrade = at === -1 ? '' : body.slice(at + 'Upgrade:'.length).trim();
      if (!text_) problems.push('no description');
      if (meta.type === 'breaking' && !upgrade) problems.push('a breaking change needs an "Upgrade:" paragraph');
      return { file, packages: pkgs, type: meta.type, wire: meta.wire === 'true', commits: Array.isArray(meta.commits) ? meta.commits : [], text: text_, upgrade, problems };
    });
}

function check() {
  const problems = [];
  const list = packages();
  const versions = new Set([...list.map((p) => p.version), ...siteVersions().map((s) => s.version)]);
  if (versions.size !== 1) {
    problems.push(`versions differ: ${list.map((p) => `${p.name} ${p.version}`).join(', ')}; ${siteVersions().map((s) => `${s.file} ${s.version}`).join(', ')}`);
  }
  for (const s of siteVersions()) if (s.version === undefined) problems.push(`${s.file}: version constant not found (update VERSION_SITES in scripts/sdk-release/lib.mjs)`);
  const changes = readChanges();
  for (const c of changes) for (const p of c.problems) problems.push(`docs/releases/changes/${c.file}: ${p}`);
  const releases = readReleases();
  const version = list[0].version;
  const cut = releases.versions[version];
  const pending = [];
  if (!cut) {
    if (Object.keys(releases.versions).length > 0) problems.push(`${version} is on main but was never cut: run scripts/sdk-release/release.mjs cut ${version}`);
  } else {
    for (const p of list) {
      const now = fingerprint(p);
      if (cut.packages[p.name]?.fingerprint === now) continue;
      const named = changes.filter((c) => c.packages?.includes(short(p.name)));
      if (named.length === 0)
        problems.push(`${p.name}: its sources changed since ${version} was cut, and no change record in docs/releases/changes/ names "${short(p.name)}". Add one (docs/releases/README.md); the change will ship in the next version, not as ${version}.`);
      else pending.push(`${p.name} (${named.length} record${named.length > 1 ? 's' : ''})`);
    }
  }
  if (problems.length) {
    console.error(`release check failed:\n  - ${problems.join('\n  - ')}`);
    process.exit(1);
  }
  console.log(`release check ok: all packages at ${version}${cut ? ` (cut ${cut.date})` : ' (not cut)'}; ${changes.length} change record(s) pending${pending.length ? `; unreleased changes in ${pending.join(', ')}` : ''}`);
}

const PKG_ORDER = ['core', 'browser', 'node', 'react-native', 'expo', 'build-tools'];
function section(version, date, changes, compat) {
  const lines = [`## ${version} (${date})`, ''];
  const breaking = changes.filter((c) => c.type === 'breaking');
  const upgrades = changes.filter((c) => c.upgrade);
  const pk = (c) => c.packages.sort((a, b) => PKG_ORDER.indexOf(a) - PKG_ORDER.indexOf(b)).map((p) => `\`${p}\``).join(', ');
  const entry = (c) => `- ${pk(c)}${c.wire ? ' · wire' : ''}: ${c.text.replace(/\n+/g, ' ')}${c.commits.length ? ` (${c.commits.join(', ')})` : ''}`;
  if (compat) lines.push(compat, '');
  if (upgrades.length) {
    lines.push('### Upgrade notes', '');
    // Each note names its change: the first sentence of the record, then what to do.
    const lead = (c) => {
      const t = c.text.replace(/\n+/g, ' ');
      let code = false;
      for (let i = 0; i < t.length; i++) {
        if (t[i] === '`') code = !code;
        else if (!code && (t[i] === '.' || t[i] === ':') && (i + 1 === t.length || t[i + 1] === ' ')) return t.slice(0, i);
      }
      return t;
    };
    const cap = (u) => u.replace(/\n+/g, ' ').replace(/^[a-z]/, (ch) => ch.toUpperCase());
    for (const c of [...breaking, ...upgrades.filter((c) => c.type !== 'breaking')]) lines.push(`- ${c.type === 'breaking' ? '**Breaking.** ' : ''}${pk(c)} — *${lead(c)}.* ${cap(c.upgrade)}`);
    lines.push('');
  }
  for (const [type, title] of [['breaking', 'Breaking changes'], ['feature', 'Features'], ['fix', 'Fixes']]) {
    const of = changes.filter((c) => c.type === type);
    if (!of.length) continue;
    lines.push(`### ${title}`, '', ...of.map(entry), '');
  }
  const wire = changes.filter((c) => c.wire);
  if (wire.length) lines.push('### Wire changes', '', `${wire.length} change(s) alter what the SDKs send (marked "wire" above). All stay within \`schema_version\` 1; see the protocol compatibility table in docs/VERIFICATION.md.`, '');
  return lines.join('\n');
}

function cut(version) {
  if (!/^\d+\.\d+\.\d+$/.test(version)) throw new Error('cut a final version (x.y.z); release candidates are stamped at publish time from the tag');
  const releases = readReleases();
  if (releases.versions[version]) throw new Error(`${version} was already cut on ${releases.versions[version].date}`);
  const changes = readChanges();
  const bad = changes.filter((c) => c.problems.length);
  if (bad.length) throw new Error(`fix the change records first: ${bad.map((c) => `${c.file}: ${c.problems.join('; ')}`).join(' / ')}`);
  stamp(version); // permanent: the cut commit carries the version
  const date = new Date().toISOString().slice(0, 10);
  const list = packages();
  const entry = { date, packages: {} };
  for (const p of list) entry.packages[p.name] = { fingerprint: fingerprint(p) };
  releases.versions = { [version]: entry, ...releases.versions };
  fs.mkdirSync(path.dirname(RELEASES), { recursive: true });
  fs.writeFileSync(RELEASES, `${JSON.stringify(releases, null, 2)}\n`);
  const head = '# SDK changelog\n\nGenerated by `scripts/sdk-release/release.mjs cut` from the change records in `docs/releases/changes/`. All six packages share one version.\n';
  const old = fs.existsSync(CHANGELOG) ? fs.readFileSync(CHANGELOG, 'utf8').replace(/^# SDK changelog\n[\s\S]*?\n(?=## )/, '') : '';
  const compat = process.env.ARGUS_CUT_PREAMBLE ? fs.readFileSync(process.env.ARGUS_CUT_PREAMBLE, 'utf8').trim() : '';
  fs.writeFileSync(CHANGELOG, `${head}\n${section(version, date, changes, compat)}\n${old}`);
  for (const c of changes) fs.rmSync(path.join(CHANGES, c.file));
  console.log(`cut ${version}: ${changes.length} change record(s) into docs/releases/CHANGELOG.md, fingerprints in docs/releases/releases.json; commit the result`);
}

function verifyTag(tag) {
  const m = /^sdk-v(\d+\.\d+\.\d+)(-rc\.(\d+))?$/.exec(tag);
  if (!m) throw new Error(`${tag}: expected sdk-v<x.y.z> or sdk-v<x.y.z>-rc.<n>`);
  const [, base, rc] = m;
  const list = packages();
  for (const p of list) if (p.version !== base) throw new Error(`${p.name} is ${p.version} in this checkout, the tag says ${base}`);
  const cutEntry = readReleases().versions[base];
  if (!cutEntry) throw new Error(`${base} was never cut (scripts/sdk-release/release.mjs cut ${base})`);
  for (const p of list) {
    if (cutEntry.packages[p.name]?.fingerprint !== fingerprint(p)) throw new Error(`${p.name}: sources differ from the ${base} cut — this commit is not ${base}. Tag the cut commit, or cut a new version.`);
  }
  console.log(`${tag}: publishes ${base}${rc ? rc : ''} from the ${base} cut of ${cutEntry.date}`);
  if (process.env.GITHUB_OUTPUT) fs.appendFileSync(process.env.GITHUB_OUTPUT, `version=${base}${rc ?? ''}\nbase=${base}\ncandidate=${rc ? 'true' : 'false'}\n`);
}

function notes(version) {
  const text = fs.readFileSync(CHANGELOG, 'utf8');
  const at = text.indexOf(`## ${version} (`);
  if (at === -1) throw new Error(`${version} is not in docs/releases/CHANGELOG.md`);
  const next = text.indexOf('\n## ', at + 1);
  console.log(text.slice(at, next === -1 ? undefined : next).trim());
}

try {
  const [cmd, arg] = process.argv.slice(2);
  if (cmd === 'check') check();
  else if (cmd === 'cut' && arg) cut(arg);
  else if (cmd === 'verify-tag' && arg) verifyTag(arg);
  else if (cmd === 'notes' && arg) notes(arg);
  else if (cmd === 'fingerprint') for (const p of packages()) console.log(`${fingerprint(p)}  ${p.name}`);
  else {
    console.error('usage: release.mjs check | cut <x.y.z> | verify-tag <sdk-v…> | notes <x.y.z> | fingerprint');
    process.exit(2);
  }
} catch (e) {
  console.error(`release.mjs: ${e.message}`);
  process.exit(1);
}
void VERSION_SITES;
