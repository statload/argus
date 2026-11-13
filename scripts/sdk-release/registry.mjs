#!/usr/bin/env node
// A local npm registry for the release tests: the part of the registry API the npm CLI uses to
// publish, read, tag and install packages, with npmjs' rules where they matter here (a version is
// immutable once published; `latest` is set on a package's first publish; dist-tags move only on
// request). No dependencies: verdaccio's dependency tree carries licences this repository does not
// take (PSF-2.0, WTFPL, Unlicense).
//
//   node scripts/sdk-release/registry.mjs --storage DIR [--port N] [--fail SPEC]
//
// Prints `registry listening on http://127.0.0.1:<port>/` when ready. Any bearer token is
// accepted. Packages outside the storage are answered 404 (a client configured with
// `@getargus:registry=<this>` gets everything else from its usual registry).
//
// --fail SPEC injects faults for the publish tests: a comma separated list of
//   publish:<name>[:<times>]   answer the next <times> (default 1) publishes of <name> with 503
//   tag:<name>[:<times>]       same for dist-tag changes of <name>
//   lag:<name>@<version>:<n>   hide a freshly published version from the next <n> reads (npmjs'
//                              CDN often answers stale for a while after a publish)
// Faults can also be set at run time: POST /-/argus-test/fail with the same SPEC as body.
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { parseArgs } from './lib.mjs';

export function startRegistry({ storage, port = 0, fail = '', log = () => {} }) {
  fs.mkdirSync(storage, { recursive: true });
  const faults = { publish: new Map(), tag: new Map(), lag: new Map() };
  const setFaults = (spec) => {
    for (const item of String(spec || '').split(',').map((s) => s.trim()).filter(Boolean)) {
      const [kind, ...rest] = item.split(':');
      if (kind === 'lag') faults.lag.set(rest[0], Number(rest[1] ?? 1));
      else if (kind in faults) faults[kind].set(rest[0], Number(rest[1] ?? 1));
      else throw new Error(`unknown fault ${item}`);
    }
  };
  setFaults(fail);
  const take = (map, key) => {
    const n = map.get(key) ?? 0;
    if (n <= 0) return false;
    map.set(key, n - 1);
    return true;
  };

  const docFile = (name) => path.join(storage, `${encodeURIComponent(name)}.json`);
  const tarDir = (name) => path.join(storage, encodeURIComponent(name));
  const load = (name) => (fs.existsSync(docFile(name)) ? JSON.parse(fs.readFileSync(docFile(name), 'utf8')) : undefined);
  const save = (name, doc) => {
    const tmp = `${docFile(name)}.tmp`;
    fs.writeFileSync(tmp, JSON.stringify(doc, null, 2));
    fs.renameSync(tmp, docFile(name));
  };

  let base = '';
  const json = (res, status, body) => {
    const data = Buffer.from(JSON.stringify(body));
    res.writeHead(status, { 'content-type': 'application/json', 'content-length': data.length });
    res.end(data);
  };
  const body = (req) =>
    new Promise((resolve, reject) => {
      const chunks = [];
      req.on('data', (c) => chunks.push(c));
      req.on('end', () => resolve(Buffer.concat(chunks)));
      req.on('error', reject);
    });

  /** The packument as the registry serves it: versions hidden by a `lag` fault are left out. */
  function view(doc) {
    const out = structuredClone(doc);
    for (const v of Object.keys(out.versions)) {
      if (take(faults.lag, `${doc.name}@${v}`)) {
        delete out.versions[v];
        for (const [t, tv] of Object.entries(out['dist-tags'])) if (tv === v) delete out['dist-tags'][t];
      }
    }
    return out;
  }

  async function publish(req, res, name) {
    const doc = JSON.parse((await body(req)).toString('utf8'));
    if (take(faults.publish, name)) return json(res, 503, { error: `injected fault: publish of ${name} refused` });
    if (doc.name !== name) return json(res, 400, { error: 'name in the body differs from the URL' });
    const current = load(name) ?? { name, versions: {}, 'dist-tags': {}, time: { created: new Date().toISOString() } };
    const versions = Object.keys(doc.versions ?? {});
    if (versions.length !== 1) return json(res, 400, { error: 'exactly one version per publish' });
    const version = versions[0];
    if (current.versions[version] || current.time[version]) {
      return json(res, 403, { error: `You cannot publish over the previously published versions: ${version}.` });
    }
    const [attName, att] = Object.entries(doc._attachments ?? {})[0] ?? [];
    if (!att) return json(res, 400, { error: 'no tarball attached' });
    const data = Buffer.from(att.data, 'base64');
    const manifest = doc.versions[version];
    const sri = `sha512-${crypto.createHash('sha512').update(data).digest('base64')}`;
    if (manifest.dist?.integrity && manifest.dist.integrity !== sri) return json(res, 400, { error: 'integrity of the attachment differs from dist.integrity' });
    fs.mkdirSync(tarDir(name), { recursive: true });
    const file = path.basename(attName);
    fs.writeFileSync(path.join(tarDir(name), file), data);
    manifest.dist = { ...manifest.dist, integrity: sri, shasum: crypto.createHash('sha1').update(data).digest('hex'), tarball: `${base}${encodeURIComponent(name).replace('%40', '@')}/-/${file}` };
    current.versions[version] = manifest;
    const now = new Date().toISOString();
    current.time[version] = now;
    current.time.modified = now;
    for (const [tag, v] of Object.entries(doc['dist-tags'] ?? {})) current['dist-tags'][tag] = v;
    if (!current['dist-tags'].latest) current['dist-tags'].latest = version; // npmjs: a package always has a latest
    save(name, current);
    log(`publish ${name}@${version} tags=${JSON.stringify(doc['dist-tags'])}`);
    return json(res, 201, { ok: true, id: name, rev: `${Object.keys(current.versions).length}-x` });
  }

  const server = http.createServer(async (req, res) => {
    try {
      const url = new URL(req.url, 'http://x');
      const parts = url.pathname.split('/').filter(Boolean).map(decodeURIComponent);
      if (req.method === 'POST' && url.pathname === '/-/argus-test/fail') {
        setFaults((await body(req)).toString('utf8'));
        return json(res, 200, { ok: true });
      }
      if (parts[0] === '-' && parts[1] === 'ping') return json(res, 200, {});
      if (parts[0] === '-' && parts[1] === 'whoami') return json(res, 200, { username: 'argus-test' });
      // dist-tags: /-/package/<name>/dist-tags[/<tag>]
      if (parts[0] === '-' && parts[1] === 'package') {
        const rest = parts.slice(2);
        const at = rest.indexOf('dist-tags');
        const name = rest.slice(0, at).join('/');
        const tag = rest[at + 1];
        const doc = load(name);
        if (!doc) return json(res, 404, { error: 'not found' });
        if (req.method === 'GET') return json(res, 200, doc['dist-tags']);
        if (take(faults.tag, name)) return json(res, 503, { error: `injected fault: dist-tag of ${name} refused` });
        if (req.method === 'PUT' || req.method === 'POST') {
          const version = JSON.parse((await body(req)).toString('utf8'));
          if (!doc.versions[version]) return json(res, 404, { error: `${name}@${version} does not exist` });
          doc['dist-tags'][tag] = version;
        } else if (req.method === 'DELETE') {
          if (tag === 'latest') return json(res, 400, { error: 'latest cannot be removed' });
          delete doc['dist-tags'][tag];
        }
        doc.time.modified = new Date().toISOString();
        save(name, doc);
        log(`dist-tag ${name} ${tag} -> ${doc['dist-tags'][tag]}`);
        return json(res, 200, { ok: true });
      }
      // /<name>[/<rest>], where <name> is `@scope%2fpkg`, `@scope/pkg` or `pkg`
      if (parts.length === 0) return json(res, 404, { error: 'not found' });
      const scopedSplit = parts[0].startsWith('@') && !parts[0].includes('/');
      const name = scopedSplit ? `${parts[0]}/${parts[1]}` : parts[0];
      const rest = parts.slice(scopedSplit ? 2 : 1);
      // tarball: /<name>/-/<file>.tgz
      if (req.method === 'GET' && rest[0] === '-' && rest[1]?.endsWith('.tgz')) {
        const file = path.join(tarDir(name), path.basename(rest[1]));
        if (!fs.existsSync(file)) return json(res, 404, { error: 'not found' });
        const data = fs.readFileSync(file);
        res.writeHead(200, { 'content-type': 'application/octet-stream', 'content-length': data.length });
        return res.end(data);
      }
      if (req.method === 'PUT' && rest.length === 0) return await publish(req, res, name);
      if (req.method === 'GET') {
        const doc = load(name);
        if (!doc) return json(res, 404, { error: 'not found' });
        const shown = view(doc);
        if (rest.length === 1) {
          // GET /<name>/<version-or-tag>
          const v = shown['dist-tags'][rest[0]] ?? rest[0];
          return shown.versions[v] ? json(res, 200, shown.versions[v]) : json(res, 404, { error: 'not found' });
        }
        return json(res, 200, shown);
      }
      return json(res, 405, { error: `${req.method} ${url.pathname} is not supported` });
    } catch (e) {
      json(res, 500, { error: String(e?.stack ?? e) });
    }
  });
  return new Promise((resolve) => {
    server.listen(port, '127.0.0.1', () => {
      base = `http://127.0.0.1:${server.address().port}/`;
      resolve({ url: base, port: server.address().port, close: () => new Promise((r) => server.close(r)), setFaults });
    });
  });
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const args = parseArgs(process.argv.slice(2), { verbose: 'bool' });
  if (!args.storage) {
    console.error('usage: registry.mjs --storage DIR [--port N] [--fail SPEC] [--verbose]');
    process.exit(2);
  }
  const reg = await startRegistry({ storage: path.resolve(args.storage), port: Number(args.port ?? 0), fail: args.fail, log: args.verbose ? (m) => console.log(m) : () => {} });
  console.log(`registry listening on ${reg.url}`);
  for (const s of ['SIGINT', 'SIGTERM']) process.on(s, () => reg.close().then(() => process.exit(0)));
}
