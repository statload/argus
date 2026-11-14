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

/* ------------------------------------------------------------------ release proof (ADR 0038) */

export interface FakeArrival {
  event_id: string;
  issue_id: string;
  canary_issue: boolean;
  platform: string;
  release: string | null;
  artifact_set_id: string | null;
  received_at: string;
  symbolication_status: string;
  top_frame: { file: string; line: number; column?: number; function?: string; in_app?: boolean } | null;
  grouping: string;
}

export interface ReleaseScenario {
  readKey?: string;
  project?: string;
  /** Polls of GET …/canaries/{id} that still answer `waiting` after the error was delivered. */
  lagPolls?: number;
  /** The arrival of this platform stays ungrouped (`pending`, no issue) for `polls` more looks while the canary is `arrived`. */
  pending?: { platform: string; polls: number };
  /** What the server makes of an error carrying the token (per platform); default: a perfect arrival. */
  arrival?: (platform: string, canary: { release: string }) => Partial<FakeArrival>;
  /** `GET …/releases/{r}/monitoring` answers, one per read (the last repeats); undefined = 404. */
  monitoring?: unknown[];
  /** Token the server issues (default, as crates/domain/src/canary.rs: argus-canary-<32 hex>). */
  token?: () => string;
  /** No canary routes (an older server). */
  noCanaries?: boolean;
  /** `POST …/artifact-sets/{id}/resolve-check`: sets on the server and their answer per frame. */
  sets?: Record<string, (frame: { file: string; line: number; column: number }) => { resolved: { file: string; line: number; column?: number; function?: string } | null; reason?: string | null }>;
  traceId?: string;
  tracePlatforms?: string[];
  /** The app reports this release: the server does not take its error as the canary (an ordinary issue instead). */
  appRelease?: string;
  /** The project's upload key, taken on the build pipeline's routes only (ADR 0038); unset: an older server that refuses it. */
  uploadKey?: string;
}

/** The build pipeline's routes (deploy/routes.tsv class `pipeline`) of the release proof. */
export const PIPELINE_ROUTE = /^\/api\/v1\/projects\/[^/]+\/(canaries(\/[^/?]+)?|releases\/[^/?]+\/monitoring(\?.*)?|artifact-sets\/[^/]+\/resolve-check)$/;

/** A stand-in Argus for the release proof: health, projects, the ingest probe, canaries, monitoring, resolve-check. */
export function fakeReleaseArgus(sc: ReleaseScenario = {}) {
  const readKey = sc.readKey ?? 'argus_rk_read';
  const project = sc.project ?? 'shop';
  const canaries = new Map<string, { id: string; token: string; release: string; platform: string | null; environment: string | null; expires_at: string; delivered: string[]; polls: number }>();
  const requests: { method: string; url: string; body: string; probe: boolean; key: 'read' | 'upload' | 'other' | 'none' }[] = [];
  let monitoringReads = 0;
  let n = 0;
  const ordinary: { id: string; title: string; platform: string; message: string }[] = [];
  const server: Server = createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => {
      const body = Buffer.concat(chunks).toString();
      const url = req.url ?? '';
      const auth = req.headers.authorization;
      const kind = !auth ? 'none' : auth === `Bearer ${readKey}` ? 'read' : sc.uploadKey && auth === `Bearer ${sc.uploadKey}` ? 'upload' : 'other';
      requests.push({ method: req.method ?? '', url, body, probe: req.headers['x-argus-probe'] === '1', key: kind });
      const send = (status: number, json: unknown): void => {
        res.writeHead(status, { 'content-type': 'application/json' });
        res.end(JSON.stringify(json));
      };
      if (url === '/health') return send(200, { status: 'ok' });
      if (url === '/v1/events' && req.method === 'POST') return send(req.headers.authorization?.startsWith('Bearer argus_pk_') ? 400 : 401, { error: { code: 'invalid_batch', message: 'missing field' } });
      // The upload key reaches the pipeline routes only; an older server (no uploadKey) refuses every upload key.
      if (kind === 'upload' && !PIPELINE_ROUTE.test(url)) return send(403, { error: { code: 'forbidden', message: 'this endpoint does not accept upload keys' } });
      if (kind === 'other' && auth?.startsWith('Bearer argus_up_')) return send(403, { error: { code: 'forbidden', message: 'this endpoint does not accept upload keys' } });
      if (kind !== 'read' && kind !== 'upload') return send(401, { error: { code: 'unauthorized', message: 'missing or invalid credential' } });
      if (url === '/api/v1/projects') return send(200, { data: [{ slug: project }] });
      const base = `/api/v1/projects/${project}`;
      if (url === `${base}/canaries` && req.method === 'POST' && !sc.noCanaries) {
        const b = JSON.parse(body) as { release: string; platform: string | null; environment: string | null };
        const id = `00000000-0000-4000-8000-${String(++n).padStart(12, '0')}`;
        const token = sc.token ? sc.token() : `argus-canary-${createHash('sha256').update(id).digest('hex').slice(0, 32)}`;
        const c = { id, token, release: b.release, platform: b.platform, environment: b.environment, expires_at: '2026-11-14T12:15:00Z', delivered: [] as string[], polls: 0 };
        canaries.set(id, c);
        return send(201, { schema_version: 1, data: { id, token, release: c.release, platform: c.platform, environment: c.environment, expires_at: c.expires_at } });
      }
      const cm = new RegExp(`^${base}/canaries/([^/?]+)$`).exec(url);
      if (cm && req.method === 'GET' && !sc.noCanaries) {
        const c = canaries.get(decodeURIComponent(cm[1]!));
        if (!c) return send(404, { error: { code: 'not_found', message: 'no such canary' } });
        const ready = c.delivered.length > 0 && c.polls++ >= (sc.lagPolls ?? 0);
        const arrivals = ready
          ? c.delivered.map((platform, i) => ({
              event_id: `ev-${c.id.slice(-4)}-${i}`,
              issue_id: `is-canary-${platform}`,
              canary_issue: true,
              platform,
              release: c.release,
              artifact_set_id: 'set-1',
              received_at: '2026-11-14T12:00:01Z',
              symbolication_status: 'resolved',
              top_frame: null,
              grouping: 'canary',
              ...(sc.arrival?.(platform, c) ?? {}),
              ...(sc.pending?.platform === platform && c.polls <= (sc.lagPolls ?? 0) + sc.pending.polls ? { issue_id: null, grouping: 'pending', top_frame: null } : {}),
            }))
          : [];
        return send(200, { data: { id: c.id, release: c.release, platform: c.platform, environment: c.environment, expires_at: c.expires_at, state: ready ? 'arrived' : 'waiting', arrivals } });
      }
      const mon = new RegExp(`^${base}/releases/([^/?]+)/monitoring(\\?.*)?$`).exec(url);
      if (mon) {
        const list = sc.monitoring;
        if (!list) return send(404, { error: { code: 'not_found', message: 'no such route' } });
        const answer = list[Math.min(monitoringReads++, list.length - 1)];
        return send(200, { schema_version: 1, data: answer });
      }
      const rc = new RegExp(`^${base}/artifact-sets/([^/]+)/resolve-check$`).exec(url);
      if (rc && req.method === 'POST') {
        const set = sc.sets?.[decodeURIComponent(rc[1]!)];
        if (!set) return send(404, { error: { code: 'not_found', message: 'no such artifact set' } });
        const frames = (JSON.parse(body) as { frames: { file: string; line: number; column: number }[] }).frames;
        return send(200, { data: { frames: frames.map((f) => ({ input: f, ...set(f) })) } });
      }
      if (url.startsWith(`${base}/issues?`)) {
        const q = new URL(url, 'http://x').searchParams.get('q') ?? '';
        return send(200, { data: ordinary.filter((i) => i.title.includes(q)).map(({ id, title, platform }) => ({ id, title, platform })) });
      }
      const is = new RegExp(`^${base}/issues/([^/?]+)$`).exec(url);
      if (is) return send(200, { data: { id: is[1], sample_event_ids: [`ev-of-${is[1]}`] } });
      const ev = new RegExp(`^${base}/events/([^/?]+)$`).exec(url);
      if (ev && ev[1]!.startsWith('ev-of-')) {
        const issue = ordinary.find((i) => `ev-of-${i.id}` === ev[1]);
        return send(200, { data: { raw: { release: sc.appRelease ?? null, environment: 'production', exception: { values: [{ message: issue?.message }] } } } });
      }
      if (ev) return send(200, { data: { raw: sc.traceId ? { trace_id: sc.traceId } : {} } });
      if (url.startsWith(`${base}/traces/`)) return send(200, { data: {}, coverage: { platforms: sc.tracePlatforms ?? ['web', 'node'] } });
      send(404, { error: { code: 'not_found', message: 'no such route' } });
    });
  });
  return {
    requests,
    canaries,
    /** What the app's SDK does when it captures the canary error: the server stores and groups it. */
    deliver(message: string, platform: string): void {
      for (const c of canaries.values()) {
        if (!message.includes(c.token)) continue;
        if (sc.appRelease && sc.appRelease !== c.release) ordinary.push({ id: `is-${ordinary.length + 1}`, title: `Error: ${message.replace(c.token, 'argus-canary-00000000000000000000000000000000')}`, platform, message });
        else c.delivered.push(platform);
      }
    },
    monitoringReads: () => monitoringReads,
    start: () => new Promise<string>((r) => server.listen(0, '127.0.0.1', () => r(`http://127.0.0.1:${(server.address() as AddressInfo).port}`))),
    stop: () => new Promise<void>((r) => server.close(() => r())),
  };
}

/** The deployed app's check route: 404 unless "ARGUS_VERIFY=1"; else the error, which its SDK sends (unless off). */
export function fakeVerifyApp(argus: { deliver(message: string, platform: string): void }, opts: { verify?: boolean; sdk?: boolean; nonceLimit?: number; path?: string } = {}) {
  const nonces: string[] = [];
  const server: Server = createServer((req, res) => {
    const u = new URL(req.url ?? '/', 'http://app');
    if (u.pathname !== (opts.path ?? '/api/argus-verify') || opts.verify === false) {
      res.writeHead(404);
      return res.end('Not found');
    }
    // The same sanitising as the route template.
    const nonce = (u.searchParams.get('nonce') ?? 'none').replace(/[^A-Za-z0-9-]/g, '').slice(0, opts.nonceLimit ?? 64);
    nonces.push(nonce);
    if (opts.sdk !== false) argus.deliver(`Argus verification error (server) ${nonce}`, 'node');
    res.writeHead(500);
    res.end('Internal Server Error');
  });
  return {
    nonces,
    start: () => new Promise<string>((r) => server.listen(0, '127.0.0.1', () => r(`http://127.0.0.1:${(server.address() as AddressInfo).port}`))),
    stop: () => new Promise<void>((r) => server.close(() => r())),
  };
}

/**
 * The split deployment in front of a fake Argus (deploy/Caddyfile.split): the public ingest hostname
 * serves ingest and health, and the build pipeline's routes only with the switch on (otherwise
 * Caddy's empty 404); the private hostname answers everything with the Cloudflare Access login.
 */
export function fakeSplit(upstream: () => string, opts: { pipeline: boolean }) {
  const seen = { ingest: [] as string[], private: [] as string[] };
  const forward = (req: import('node:http').IncomingMessage, res: import('node:http').ServerResponse): void => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => {
      const headers: Record<string, string> = {};
      for (const h of ['authorization', 'content-type', 'x-argus-probe']) if (typeof req.headers[h] === 'string') headers[h] = req.headers[h] as string;
      const body = chunks.length ? Buffer.concat(chunks) : undefined;
      void fetch(`${upstream()}${req.url}`, { method: req.method ?? 'GET', headers, ...(body && req.method !== 'GET' ? { body } : {}) }).then(async (r) => {
        res.writeHead(r.status, { 'content-type': r.headers.get('content-type') ?? 'application/json' });
        res.end(Buffer.from(await r.arrayBuffer()));
      });
    });
  };
  const ingest: Server = createServer((req, res) => {
    const url = req.url ?? '';
    seen.ingest.push(`${req.method} ${url}`);
    const served = url === '/health' || (url === '/v1/events' && req.method === 'POST') || (opts.pipeline && PIPELINE_ROUTE.test(url));
    if (served) return forward(req, res);
    res.writeHead(404);
    res.end();
  });
  const priv: Server = createServer((req, res) => {
    seen.private.push(`${req.method} ${req.url}`);
    res.writeHead(302, { location: 'https://argusteam.cloudflareaccess.com/cdn-cgi/access/login/argus.example.com' });
    res.end();
  });
  const listen = (s: Server): Promise<string> => new Promise((r) => s.listen(0, '127.0.0.1', () => r(`http://127.0.0.1:${(s.address() as AddressInfo).port}`)));
  return {
    seen,
    start: async () => ({ ingest: await listen(ingest), private: await listen(priv) }),
    stop: () => Promise.all([ingest, priv].map((s) => new Promise<void>((r) => s.close(() => r())))).then(() => undefined),
  };
}
