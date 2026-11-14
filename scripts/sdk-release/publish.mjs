#!/usr/bin/env node
// Publishes the packed SDKs (pack.mjs) so that a run can fail anywhere and be run again:
//
//   publish.mjs publish --dir PACKS --registry URL --tag next [--require-candidate] [--report FILE]
//   publish.mjs promote --version V --registry URL [--report FILE]
//   publish.mjs status  --version V --registry URL
//
// publish   in dependency order; for each package the registry is asked first. A version that is
//           already there with the same content is verified and skipped (a re-run resumes where
//           the last one stopped); the same version with other content stops the run (it can never
//           be replaced). After each publish the package is read back until the registry serves
//           the exact tarball under the tag. The first failure stops the run with a state report:
//           what this run published, what was already there, what failed and why, what was not
//           attempted, and how to resume. `--require-candidate` (for a final version): every
//           package must have a release candidate of this version on the registry whose content,
//           version strings aside, is byte for byte the tarball about to be published.
// promote   moves `latest` to V for every package, only after checking that all of them have V;
//           already-promoted packages are skipped, so it resumes too.
// status    prints, per package, whether V is on the registry and which tags point at it.
//
// The registry is the state: nothing is remembered between runs except what it serves.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { integrity, normalizedContent, packages, parseArgs, publishOrder, run } from './lib.mjs';

const args = parseArgs(process.argv.slice(2), { 'require-candidate': 'bool', provenance: 'bool' });
const command = args._[0];
const registry = args.registry;
if (!['publish', 'promote', 'status'].includes(command) || !registry) {
  console.error('usage: publish.mjs publish --dir PACKS --registry URL --tag TAG [--require-candidate] [--report FILE]\n       publish.mjs promote --version V --registry URL [--report FILE]\n       publish.mjs status --version V --registry URL');
  process.exit(2);
}
const verifyTimeoutMs = Number(args['verify-timeout'] ?? 300) * 1000;
const pollMs = Number(args['poll-ms'] ?? 3000);
const npm = (argv, opts) => run('npm', [...argv, '--registry', registry], { timeoutMs: 180_000, ...opts });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** What the registry says about name@version: undefined when the version is not there. */
async function lookup(name, version) {
  const r = await npm(['view', `${name}@${version}`, 'dist', 'dist-tags', 'version', '--json']);
  if (r.code !== 0) {
    if (/E404|404 Not Found|is not in this registry/.test(r.stderr + r.stdout)) return undefined;
    throw new Error(`npm view ${name}@${version} failed: ${(r.stderr || r.stdout).trim().split('\n').slice(-3).join(' ')}`);
  }
  if (!r.stdout.trim()) return undefined; // the package exists, this version does not
  const v = JSON.parse(r.stdout);
  const one = Array.isArray(v) ? v[v.length - 1] : v;
  if (one.version !== version) return undefined;
  return { integrity: one.dist?.integrity, tarball: one.dist?.tarball, tags: one['dist-tags'] ?? {} };
}

async function versions(name) {
  const r = await npm(['view', name, 'versions', '--json']);
  if (r.code !== 0 || !r.stdout.trim()) return [];
  const v = JSON.parse(r.stdout);
  return Array.isArray(v) ? v : [v];
}

async function download(url, dest) {
  const res = await fetch(url);
  if (!res.ok) throw new Error(`GET ${url}: ${res.status}`);
  fs.writeFileSync(dest, Buffer.from(await res.arrayBuffer()));
  return dest;
}

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'argus-publish-'));
process.on('exit', () => fs.rmSync(tmp, { recursive: true, force: true }));

/** Same package content, version strings aside? (Used when integrity differs and for candidates.) */
async function sameContent(localFile, localVersion, remote, remoteVersion) {
  const file = await download(remote.tarball, path.join(tmp, `${Date.now()}-${path.basename(new URL(remote.tarball).pathname)}`));
  return normalizedContent(localFile, localVersion) === normalizedContent(file, remoteVersion);
}

/** Polls until the registry serves exactly this tarball for name@version under `tag`. */
async function verifyLanded(name, version, want, tag) {
  const deadline = Date.now() + verifyTimeoutMs;
  let last = 'not visible yet';
  for (;;) {
    const got = await lookup(name, version).catch((e) => ({ error: e.message }));
    if (got?.error) last = got.error;
    else if (!got) last = 'version not visible yet';
    else if (got.integrity !== want) return { ok: false, why: `registry serves integrity ${got.integrity}, the tarball is ${want}` };
    else if (tag && got.tags[tag] !== version) last = `dist-tag ${tag} is ${got.tags[tag] ?? 'unset'}`;
    else {
      // The bytes the registry hands out, not only the metadata.
      // The metadata can be visible before the CDN serves the file (a 404 for some seconds
      // right after the publish): that is "not yet", not a failure.
      let file = null;
      try {
        file = await download(got.tarball, path.join(tmp, `verify-${Date.now()}.tgz`));
      } catch (e) {
        last = `tarball not served yet: ${e.message}`;
      }
      if (file) {
        if (integrity(file) !== want) return { ok: false, why: `downloaded tarball has integrity ${integrity(file)}, expected ${want}` };
        return { ok: true };
      }
    }
    if (Date.now() > deadline) return { ok: false, why: `not verified within ${verifyTimeoutMs / 1000}s: ${last}` };
    await sleep(pollMs);
  }
}

// ------------------------------------------------------------------ report

function report(title, rows, extra = []) {
  const icon = { published: 'published by this run', skipped: 'already on the registry (verified, skipped)', promoted: 'promoted by this run', 'already-latest': 'already latest (skipped)', failed: '**FAILED**', 'not-attempted': 'not attempted', ok: 'ok', missing: 'missing' };
  const lines = [`### ${title}`, '', '| Package | Version | State | Detail |', '|---|---|---|---|'];
  for (const r of rows) lines.push(`| \`${r.name}\` | ${r.version} | ${icon[r.state] ?? r.state} | ${(r.detail ?? '').replace(/\|/g, '\\|').replace(/\n/g, ' ')} |`);
  lines.push('', ...extra);
  const text = `${lines.join('\n')}\n`;
  console.log(text);
  if (process.env.GITHUB_STEP_SUMMARY) fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, `${text}\n`);
  if (args.report) fs.writeFileSync(args.report, JSON.stringify({ title, registry, rows, at: new Date().toISOString() }, null, 2));
}

// ------------------------------------------------------------------ publish

async function publish() {
  const dir = path.resolve(args.dir ?? '');
  const tag = args.tag;
  if (!tag) throw new Error('--tag is required (next for candidates and for a final version before promotion)');
  const packs = JSON.parse(fs.readFileSync(path.join(dir, 'packs.json'), 'utf8'));
  const versionSet = new Set(packs.map((p) => p.version));
  if (versionSet.size !== 1) throw new Error(`refusing to publish mixed versions: ${[...versionSet]}`);
  const version = [...versionSet][0];
  const isCandidate = /-rc\.\d+$/.test(version);
  if (tag === 'latest' && isCandidate) throw new Error('a release candidate never goes to latest');
  if (packs.some((p) => p.nativeCore === false)) throw new Error('@getargus/expo was packed without the Rust core (--no-native-core): such a tarball is for tests only');

  const rows = packs.map((p) => ({ name: p.name, version: p.version, state: 'not-attempted', detail: '' }));
  const stop = (i, detail) => {
    rows[i].state = 'failed';
    rows[i].detail = detail;
    const published = rows.filter((r) => r.state === 'published').map((r) => r.name);
    report(`Publish of ${version} (tag ${tag}) STOPPED`, rows, [
      `Stopped at \`${rows[i].name}\`. ${published.length ? `This run published ${published.map((n) => `\`${n}\``).join(', ')}; they stay published (npm versions are immutable).` : 'This run published nothing.'}`,
      '',
      'To resume: fix the cause above and run the same publish again (in CI: "Re-run failed jobs" on the same workflow run). Packages already on the registry are verified and skipped; nothing is published twice. Do not change the version or the commit for a resume.',
    ]);
    process.exit(1);
  };

  // A final version is the candidate that was tested, version strings aside.
  if (args['require-candidate']) {
    if (isCandidate) throw new Error('--require-candidate is for a final version');
    for (const [i, p] of packs.entries()) {
      const rcs = (await versions(p.name)).filter((v) => v.startsWith(`${version}-rc.`)).sort((a, b) => Number(a.split('.').pop()) - Number(b.split('.').pop()));
      const rc = rcs[rcs.length - 1];
      if (!rc) stop(i, `no release candidate ${version}-rc.N of ${p.name} on the registry: publish and test a candidate first`);
      const remote = await lookup(p.name, rc);
      if (!(await sameContent(path.join(dir, p.file), version, remote, rc))) stop(i, `content differs from ${p.name}@${rc}, the candidate that was tested: build the final version from the candidate's commit`);
      rows[i].detail = `same content as ${rc}`;
    }
  }

  /** The version is on the registry: same content → set the tag if needed, verify, report skipped; other content → stop. */
  const finishExisting = async (i, p, file, existing, note) => {
    if (existing.integrity !== p.integrity && !(await sameContent(file, version, existing, version))) {
      stop(i, `${p.name}@${version} is already on the registry with other content (integrity ${existing.integrity}). A published version cannot be replaced: this is a different build of the same version number. Cut a new version.`);
    }
    // Same content: finish what an earlier run started (its tag may not have been set).
    if (existing.tags[tag] !== version) {
      const t = await npm(['dist-tag', 'add', `${p.name}@${version}`, tag]);
      if (t.code !== 0) stop(i, `already published, but setting dist-tag ${tag} failed: ${(t.stderr || t.stdout).trim().split('\n').slice(-2).join(' ')}`);
    }
    const v = await verifyLanded(p.name, version, existing.integrity, tag);
    if (!v.ok) stop(i, v.why);
    rows[i].state = 'skipped';
    rows[i].detail = [rows[i].detail, note].filter(Boolean).join('; ');
  };

  for (const [i, p] of packs.entries()) {
    const file = path.join(dir, p.file);
    if (integrity(file) !== p.integrity) stop(i, `${p.file} changed since it was packed`);
    let existing;
    try {
      existing = await lookup(p.name, version);
    } catch (e) {
      stop(i, e.message);
    }
    if (existing) {
      await finishExisting(i, p, file, existing, existing.integrity === p.integrity ? 'identical tarball' : 'same content, other tarball bytes');
      continue;
    }
    const argv = ['publish', file, '--tag', tag, '--access', 'public'];
    if (args.provenance) argv.push('--provenance');
    const r = await npm(argv);
    if (r.code !== 0) {
      const why = (r.stderr || r.stdout).trim().split('\n').filter((l) => !/complete log of this run/.test(l)).slice(-3).join(' ');
      // Either the publish went through and only the answer got lost, or the version was there all
      // along and the registry answered the lookup above from a stale cache ("cannot publish over").
      // Wait for the registry to show it before calling this a failure.
      const deadline = Date.now() + verifyTimeoutMs;
      let after;
      while (!after && Date.now() < deadline) {
        after = await lookup(p.name, version).catch(() => undefined);
        if (!after) await sleep(pollMs);
      }
      if (!after) stop(i, `npm publish failed: ${why}`);
      if (/cannot publish over|previously published/i.test(why)) {
        await finishExisting(i, p, file, after, 'was already there (the first lookup was answered stale)');
        continue;
      }
      if (after.integrity !== p.integrity) {
        await finishExisting(i, p, file, after, 'same content, other tarball bytes');
        continue;
      }
    }
    const v = await verifyLanded(p.name, version, p.integrity, tag);
    if (!v.ok) stop(i, `published, but verification failed: ${v.why}`);
    rows[i].state = 'published';
    rows[i].detail = [rows[i].detail, `verified: ${p.integrity.slice(0, 22)}…`].filter(Boolean).join('; ');
  }
  report(`Publish of ${version} (tag ${tag}) complete`, rows, [`All ${rows.length} packages are on ${registry} under \`${tag}\`.`]);
}

// ------------------------------------------------------------------ promote / status

/** --packages a,b, else the names in --dir/packs.json, else the checkout's packages in publish order. */
function packageNames() {
  if (args.packages) return args.packages.split(',');
  const file = path.resolve(args.dir ?? '.', 'packs.json');
  if (args.dir && fs.existsSync(file)) return JSON.parse(fs.readFileSync(file, 'utf8')).map((p) => p.name);
  return publishOrder(packages()).map((p) => p.name);
}

async function promote() {
  const version = args.version;
  const tag = args.tag ?? 'latest';
  if (/-rc\.\d+$/.test(version) && tag === 'latest') throw new Error('a release candidate never goes to latest');
  const names = packageNames();
  const rows = names.map((name) => ({ name, version, state: 'not-attempted', detail: '' }));
  const info = [];
  for (const [i, name] of names.entries()) {
    const got = await lookup(name, version).catch((e) => ({ error: e.message }));
    if (!got || got.error) {
      rows[i].state = 'failed';
      rows[i].detail = got?.error ?? `${version} is not on the registry`;
      report(`Promotion of ${version} to ${tag} NOT STARTED`, rows, ['Nothing was changed: every package must have the version before any tag moves.']);
      process.exit(1);
    }
    info.push(got);
  }
  for (const [i, name] of names.entries()) {
    if (info[i].tags[tag] === version) {
      rows[i].state = 'already-latest';
      continue;
    }
    const r = await npm(['dist-tag', 'add', `${name}@${version}`, tag]);
    const after = await lookup(name, version).catch(() => undefined);
    if (after?.tags[tag] !== version) {
      rows[i].state = 'failed';
      rows[i].detail = r.code !== 0 ? (r.stderr || r.stdout).trim().split('\n').filter((l) => !/complete log/.test(l)).slice(-2).join(' ') : `dist-tag ${tag} is ${after?.tags[tag]}`;
      report(`Promotion of ${version} to ${tag} STOPPED`, rows, ['To resume: run the same promotion again; packages already on the tag are skipped.']);
      process.exit(1);
    }
    rows[i].state = 'promoted';
    rows[i].detail = `was ${info[i].tags[tag] ?? 'unset'}`;
  }
  report(`Promotion of ${version} to ${tag} complete`, rows);
}

async function status() {
  const version = args.version;
  const names = packageNames();
  const rows = [];
  for (const name of names) {
    const got = await lookup(name, version).catch((e) => ({ error: e.message }));
    const tags = got && !got.error ? Object.entries(got.tags).filter(([, v]) => v === version).map(([t]) => t) : [];
    rows.push({ name, version, state: got && !got.error ? 'ok' : 'missing', detail: got?.error ?? (got ? `tags: ${tags.join(', ') || 'none'}` : '') });
  }
  report(`Registry state of ${version}`, rows);
  if (rows.some((r) => r.state !== 'ok')) process.exitCode = 3;
}

try {
  await { publish, promote, status }[command]();
} catch (e) {
  console.error(`publish.mjs: ${e.message}`);
  process.exit(1);
}
