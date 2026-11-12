import { createHash } from 'node:crypto';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';

/** A minimal artifacts-v1 server: remembers blobs per set, verifies hashes, finalizes when complete. */
export function fakeServer(opts: { key?: string; down?: boolean } = {}) {
  const key = opts.key ?? 'argus_up_test';
  const sets = new Map<string, { manifest: { platform?: string; release?: string; files: { sha256: string; name: string; kind?: string; bundle_name?: string }[] }; blobs: Set<string> }>();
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
        return set.manifest.files.map((f) => ({ sha256: f.sha256, name: f.name, state: set.blobs.has(f.sha256) ? 'uploaded' : 'missing' }));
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
        return send(200, { state: 'uploaded' });
      }
      const fin = /^\/v1\/artifact-sets\/([^/]+)\/finalize$/.exec(req.url ?? '');
      if (req.method === 'POST' && fin) {
        const id = decodeURIComponent(fin[1]!);
        const all = files(id).every((f) => f.state === 'uploaded');
        return send(all ? 200 : 409, { artifact_set_id: id, status: all ? 'ready' : 'pending', files: files(id), reprocess_queued: 0 });
      }
      send(404, { error: 'not_found' });
    });
  });
  return {
    sets,
    requests,
    start: () => new Promise<string>((r) => server.listen(0, '127.0.0.1', () => r(`http://127.0.0.1:${(server.address() as AddressInfo).port}`))),
    stop: () => new Promise<void>((r) => server.close(() => r())),
  };
}
