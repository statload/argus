import { createHash } from 'node:crypto';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';

interface CommitUpload {
  head_sha: string;
  base_sha: string | null;
  platform?: string;
  range: { complete: boolean; reason?: string };
  commits: unknown[];
  owners: { rules: unknown[] } | null;
}

/**
 * A minimal artifacts-v1 server: remembers blobs per set, verifies hashes, finalizes when complete.
 * Also the commit upload of commits-v1: one record per release, in upload order.
 */
export function fakeServer(opts: { key?: string; down?: boolean; rejectCommits?: boolean; noCommits?: boolean; evictOnPut?: Record<string, unknown>[] } = {}) {
  const key = opts.key ?? 'argus_up_test';
  const sets = new Map<string, { manifest: { platform?: string; release?: string; update_id?: string; files: { sha256: string; name: string; kind?: string; bundle_name?: string; debug_ids?: { debug_id: string; arch?: string }[] }[] }; blobs: Set<string>; ready?: boolean }>();
  const commits = new Map<string, CommitUpload>();
  const requests: string[] = [];
  const server: Server = createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => {
      const body = Buffer.concat(chunks);
      const send = (status: number, json: unknown): void => {
        res.writeHead(status, { 'content-type': 'application/json' });
        res.end(JSON.stringify(json));
      };
      requests.push(`${req.method} ${req.url}`);
      if (opts.down) return send(503, { error: 'unavailable' });
      if (req.headers.authorization !== `Bearer ${key}`) return send(401, { error: 'unauthorized' });
      const files = (id: string) => {
        const set = sets.get(id)!;
        return set.manifest.files.map((f) => ({ sha256: f.sha256, name: f.name, kind: f.kind, state: set.blobs.has(f.sha256) ? 'uploaded' : 'missing', debug_ids: f.debug_ids ?? [] }));
      };
      if (req.method === 'POST' && req.url === '/v1/artifact-sets') {
        const manifest = JSON.parse(body.toString()) as { artifact_set_id: string; files: { sha256: string; name: string }[] };
        const existing = sets.get(manifest.artifact_set_id);
        if (existing && JSON.stringify(existing.manifest) !== JSON.stringify(manifest)) return send(409, { error: 'manifest_conflict' });
        if (!existing) sets.set(manifest.artifact_set_id, { manifest, blobs: new Set() });
        return send(existing ? 200 : 201, { artifact_set_id: manifest.artifact_set_id, status: 'pending', files: files(manifest.artifact_set_id) });
      }
      const put = /^\/v1\/artifact-sets\/([^/]+)\/files\/([0-9a-f]{64})$/.exec(req.url ?? '');
      if (req.method === 'PUT' && put) {
        if (createHash('sha256').update(body).digest('hex') !== put[2]) return send(422, { error: 'hash_mismatch' });
        sets.get(decodeURIComponent(put[1]!))!.blobs.add(put[2]!);
        // The artifact storage quota's answer (docs/adr/0034 §3): the builds evicted to make room.
        if (opts.evictOnPut) return send(200, { state: 'uploaded', evicted: opts.evictOnPut.splice(0), storage: { used_bytes: 1_500_000, quota_bytes: 2_000_000 } });
        return send(200, { state: 'uploaded' });
      }
      const get = /^\/v1\/artifact-sets\/([^/]+)$/.exec(req.url ?? '');
      if (req.method === 'GET' && get) {
        const id = decodeURIComponent(get[1]!);
        const set = sets.get(id);
        if (!set) return send(404, { error: 'not_found' });
        return send(200, { artifact_set_id: id, status: set.ready ? 'ready' : 'pending', files: files(id) });
      }
      const fin = /^\/v1\/artifact-sets\/([^/]+)\/finalize$/.exec(req.url ?? '');
      if (req.method === 'POST' && fin) {
        const id = decodeURIComponent(fin[1]!);
        const all = files(id).every((f) => f.state === 'uploaded');
        if (all) sets.get(id)!.ready = true;
        return send(all ? 200 : 409, { artifact_set_id: id, status: all ? 'ready' : 'pending', files: files(id), reprocess_queued: 0 });
      }
      const rel = /^\/v1\/releases\/([^/?]+)\/commits(?:\?.*)?$/.exec(req.url ?? '');
      if (rel && !opts.noCommits) {
        if (opts.rejectCommits) return send(503, { error: { code: 'storage_unavailable', message: 'temporarily unavailable' } });
        const release = decodeURIComponent(rel[1]!);
        const view = (c: CommitUpload) => ({ head_sha: c.head_sha, base_sha: c.base_sha, commits: c.commits.length, range: c.range, owners: { rules: c.owners?.rules.length ?? 0 } });
        const existing = commits.get(release);
        if (req.method === 'GET') {
          const previous = [...commits.entries()].filter(([r]) => r !== release).reverse().map(([r, c]) => ({ release: r, head_sha: c.head_sha }));
          return send(200, { release, recorded: existing ? view(existing) : null, previous });
        }
        if (req.method === 'POST') {
          const upload = JSON.parse(body.toString()) as CommitUpload;
          if (existing && existing.head_sha !== upload.head_sha) return send(409, { error: { code: 'release_commits_conflict', message: 'one release name identifies one commit' } });
          if (existing && (existing.range.complete || !upload.range.complete)) return send(200, { ...view(existing), status: 'already_recorded' });
          commits.set(release, upload);
          return send(existing ? 200 : 201, { ...view(upload), status: existing ? 'replaced_incomplete_range' : 'recorded' });
        }
      }
      send(404, { error: 'not_found' });
    });
  });
  return {
    sets,
    commits,
    requests,
    start: () => new Promise<string>((r) => server.listen(0, '127.0.0.1', () => r(`http://127.0.0.1:${(server.address() as AddressInfo).port}`))),
    stop: () => new Promise<void>((r) => server.close(() => r())),
  };
}
