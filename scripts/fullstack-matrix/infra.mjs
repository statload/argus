// Infrastructure of the full-stack matrix driver: the processes it owns (two redis-servers, the
// backend, two job workers), its own network pieces (a recording ingest proxy in front of Argus, a
// partner API stub, a fault server for "requests that never arrive", a LAN gate for the phone's
// real network path) and the phone over adb. Every wait is a condition with a deadline.
import { spawn, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import path from 'node:path';
import zlib from 'node:zlib';

export const log = (m) => console.log(`${new Date().toISOString().slice(11, 19)} ${m}`);
export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

export async function until(cond, ms, what) {
  const deadline = Date.now() + ms;
  for (;;) {
    const v = await cond();
    if (v) return v;
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
    await sleep(100);
  }
}

export async function portOpen(port, host = '127.0.0.1') {
  return new Promise((resolve) => {
    const s = net.connect(port, host, () => (s.destroy(), resolve(true)));
    s.on('error', () => resolve(false));
  });
}

/* ------------------------------------------------------------------ owned processes */

export class Proc {
  constructor(name, cmd, args, opts = {}) {
    this.name = name;
    this.cmd = cmd;
    this.args = args;
    this.opts = opts;
    this.lines = [];
    this.child = undefined;
  }
  start(extraEnv = {}) {
    const logFile = this.opts.logFile ? fs.openSync(this.opts.logFile, 'a') : 'ignore';
    this.child = spawn(this.cmd, this.args, { env: { ...process.env, ...this.opts.env, ...extraEnv }, stdio: ['ignore', 'pipe', logFile] });
    this.exited = new Promise((r) => this.child.once('exit', (code, signal) => r({ code, signal })));
    let buf = '';
    this.child.stdout.on('data', (d) => {
      buf += d;
      let i;
      while ((i = buf.indexOf('\n')) >= 0) {
        const line = buf.slice(0, i);
        buf = buf.slice(i + 1);
        this.lines.push({ t: Date.now(), line });
        if (this.opts.logFile) fs.appendFileSync(this.opts.logFile, `${line}\n`);
      }
    });
    return this;
  }
  facts(since = 0) {
    return this.lines.filter((l) => l.t >= since && l.line.startsWith('APP ')).map((l) => ({ t: l.t, ...JSON.parse(l.line.slice(4)) }));
  }
  async waitLine(re, ms, since = 0) {
    return until(() => this.lines.find((l) => l.t >= since && re.test(l.line)), ms, `${this.name}: ${re}`);
  }
  async stop(signal = 'SIGTERM', ms = 10_000) {
    if (!this.child || this.child.exitCode !== null || this.child.signalCode !== null) return;
    this.child.kill(signal);
    const t = setTimeout(() => this.child.kill('SIGKILL'), ms);
    await this.exited;
    clearTimeout(t);
  }
  get pid() {
    return this.child?.pid;
  }
}

export function redisServer(port, logDir) {
  return new Proc(`redis:${port}`, 'redis-server', ['--port', String(port), '--bind', '127.0.0.1', '--save', '', '--appendonly', 'no'], {
    logFile: path.join(logDir, `redis-${port}.log`),
  });
}

export async function startRedis(p, port) {
  if (await portOpen(port)) throw new Error(`port ${port} is in use: not starting anyone else's Redis`);
  p.start();
  await until(() => portOpen(port), 5000, `redis on ${port}`);
}

export async function stopRedis(p, port) {
  await p.stop('SIGKILL');
  await until(async () => !(await portOpen(port)), 5000, `redis on ${port} to stop`);
}

/* ------------------------------------------------------------------ recording ingest proxy */

/**
 * In front of Argus. Records every batch (who sent it: the SDK name; event ids and kinds; the
 * per-event statuses Argus answered). Modes: `online`; `down` (the listening socket refuses: the
 * proxy closes it — "Argus is not there"); `unavailable` (503 for every ingest request).
 */
export class IngestProxy {
  constructor(listen, upstream) {
    this.listen = listen;
    this.upstream = upstream;
    this.mode = 'online';
    this.entries = [];
    this.server = undefined;
  }
  async start() {
    this.server = http.createServer((req, res) => this.handle(req, res));
    this.server.keepAliveTimeout = 1000;
    await new Promise((r) => this.server.listen(this.listen, '127.0.0.1', r));
  }
  async close() {
    if (!this.server) return;
    const s = this.server;
    this.server = undefined;
    s.closeAllConnections?.();
    await new Promise((r) => s.close(r));
  }
  async setMode(mode) {
    log(`  ingest → ${mode}`);
    this.mode = mode;
    if (mode === 'down') await this.close();
    else if (!this.server) await this.start();
  }
  decode(body, enc) {
    try {
      const raw = enc && enc.includes('gzip') ? zlib.gunzipSync(body) : body;
      const batch = JSON.parse(raw);
      const events = (batch.events ?? []).filter((e) => e && typeof e === 'object');
      return { sdk: batch.sdk?.name ?? batch.defaults?.sdk?.name, platform: batch.defaults?.platform ?? events[0]?.platform, ids: events.map((e) => e.event_id), kinds: events.map((e) => e.kind ?? batch.defaults?.kind), names: events.map((e) => e.name), raw: raw.toString('utf8') };
    } catch {
      return { ids: [], kinds: [] };
    }
  }
  async handle(req, res) {
    const chunks = [];
    for await (const c of req) chunks.push(c);
    const body = Buffer.concat(chunks);
    const ingest = req.method === 'POST' && req.url.startsWith('/v1/events');
    const entry = { t: Date.now(), mode: this.mode, path: req.url.split('?')[0], ua: req.headers['user-agent'] ?? '' };
    if (ingest) Object.assign(entry, this.decode(body, req.headers['content-encoding']));
    if (ingest && this.mode === 'unavailable') {
      entry.outcome = 'refused_503';
      this.entries.push(entry);
      res.writeHead(503, { 'retry-after': '5' });
      res.end();
      return;
    }
    const up = http.request({ host: '127.0.0.1', port: this.upstream, method: req.method, path: req.url, headers: { ...req.headers, host: `127.0.0.1:${this.upstream}` } }, (r) => {
      const out = [];
      r.on('data', (d) => out.push(d));
      r.on('end', () => {
        const data = Buffer.concat(out);
        if (ingest) {
          entry.http = r.statusCode;
          try {
            entry.statuses = Object.fromEntries((JSON.parse(data).results ?? []).map((x) => [x.event_id, x.status]));
          } catch {
            entry.statuses = {};
          }
          entry.outcome = 'delivered';
          this.entries.push(entry);
        }
        const h = { ...r.headers };
        delete h['transfer-encoding'];
        delete h.connection;
        h['content-length'] = String(data.length);
        res.writeHead(r.statusCode, h);
        res.end(data);
      });
    });
    up.on('error', (e) => {
      entry.outcome = `upstream_error ${e.code}`;
      if (ingest) this.entries.push(entry);
      res.writeHead(502);
      res.end();
    });
    up.end(body);
  }
  between(t0, t1) {
    return this.entries.filter((e) => e.t >= t0 && e.t < t1 && e.ids);
  }
}

/* ------------------------------------------------------------------ partner API + fault server */

export async function partnerStub(port) {
  const server = http.createServer((req, res) => {
    const mode = req.url.split('?')[0].split('/')[2];
    if (mode === 'ok') return res.end(JSON.stringify({ price: 42 }));
    if (mode === '503') {
      res.writeHead(503, { 'content-type': 'application/json' });
      return res.end('{"error":"maintenance"}');
    }
    if (mode === 'reset') return req.socket.destroy();
    // hang: never answers (the caller's timeout ends it)
  });
  await new Promise((r) => server.listen(port, '127.0.0.1', r));
  return server;
}

/**
 * Where a phone request "never arrives": the tRPC origin points here with a path prefix.
 *   /reset/…    reads the request, sends headers and half a body, then resets the connection
 *   /html502/…  a reverse proxy's 502 error page (text/html)
 *   /hang/…     accepts and never answers
 */
export async function faultServer(port) {
  const server = net.createServer((sock) => {
    let buf = '';
    sock.on('error', () => {});
    sock.on('data', (d) => {
      buf += d.toString('latin1');
      if (!buf.includes('\r\n\r\n')) return;
      const line = buf.split('\r\n')[0];
      const mode = line.split(' ')[1]?.split('/')[1];
      if (mode === 'reset') {
        sock.write('HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 400\r\n\r\n[{"result":{"data":{"id":1,"ti');
        setTimeout(() => sock.resetAndDestroy?.() ?? sock.destroy(), 150);
      } else if (mode === 'html502') {
        const body = '<html>\r\n<head><title>502 Bad Gateway</title></head>\r\n<body>\r\n<center><h1>502 Bad Gateway</h1></center>\r\n<hr><center>nginx/1.25.3</center>\r\n</body>\r\n</html>\r\n';
        sock.end(`HTTP/1.1 502 Bad Gateway\r\nserver: nginx/1.25.3\r\ncontent-type: text/html\r\ncontent-length: ${Buffer.byteLength(body)}\r\nconnection: close\r\n\r\n${body}`);
      }
      // hang: nothing
    });
  });
  await new Promise((r) => server.listen(port, '127.0.0.1', r));
  return server;
}

/** TCP forwarder on the Mac's LAN address: the phone's REAL network path (airplane mode cuts it). */
export async function lanGate(host, port, targetPort) {
  const server = net.createServer((client) => {
    const up = net.connect(targetPort, '127.0.0.1');
    client.pipe(up).pipe(client);
    const end = () => (client.destroy(), up.destroy());
    client.on('error', end);
    up.on('error', end);
  });
  await new Promise((r, j) => server.once('error', j).listen(port, host, r));
  return server;
}

/* ------------------------------------------------------------------ the phone */

export const PKG = 'dev.argus.example.rn';

export class Phone {
  constructor(serial) {
    this.serial = serial;
    this.adbPath = path.join(process.env.ANDROID_HOME ?? `${process.env.HOME}/Library/Android/sdk`, 'platform-tools', 'adb');
  }
  adb(args, opts = {}) {
    return execFileSync(this.adbPath, ['-s', this.serial, ...args], { encoding: 'utf8', timeout: opts.timeout ?? 60_000, stdio: ['ignore', 'pipe', 'pipe'] });
  }
  shell(cmd, opts) {
    return this.adb(['shell', cmd], opts);
  }
  reverse(port) {
    this.adb(['reverse', `tcp:${port}`, `tcp:${port}`]);
  }
  install(apk) {
    try {
      this.adb(['uninstall', PKG]);
    } catch {
      /* not installed */
    }
    return this.adb(['install', '-r', apk], { timeout: 300_000 });
  }
  launch(scenario, config) {
    const q = (s) => `'${String(s).replace(/'/g, `'\\''`)}'`;
    this.shell(`am start -n ${PKG}/.MainActivity --es ARGUS_SCENARIO ${q(scenario)} --es ARGUS_CONFIG ${q(config)}`);
  }
  stop() {
    this.shell(`am force-stop ${PKG}`);
  }
  pid() {
    try {
      return this.shell(`pidof ${PKG}`).trim();
    } catch {
      return '';
    }
  }
  clearLog() {
    this.adb(['logcat', '-c']);
  }
  /** The app's FSAPP lines since the last clearLog (device log, our tag only). */
  facts() {
    const out = this.adb(['logcat', '-d', '-v', 'epoch', '-s', 'ReactNativeJS:V'], { timeout: 60_000 });
    const facts = [];
    for (const line of out.split('\n')) {
      const i = line.indexOf('FSAPP ');
      if (i < 0) continue;
      try {
        facts.push(JSON.parse(line.slice(i + 6)));
      } catch {
        /* a truncated line */
      }
    }
    return facts;
  }
  airplane(on) {
    this.shell(`cmd connectivity airplane-mode ${on ? 'enable' : 'disable'}`);
    log(`  phone airplane mode ${on ? 'ON' : 'off'}`);
  }
  airplaneState() {
    return this.shell('settings get global airplane_mode_on').trim() === '1';
  }
  wifi(on) {
    this.shell(`svc wifi ${on ? 'enable' : 'disable'}`);
  }
  async waitWifi(ms = 60_000) {
    await until(() => /inet \d/.test(this.shell('ip -4 addr show wlan0 2>/dev/null || true')), ms, 'phone Wi-Fi back');
    await sleep(3000); // DHCP done is not routing done
  }
  memInfo() {
    try {
      const m = this.shell(`dumpsys meminfo ${PKG} | grep -E "TOTAL PSS|TOTAL:"`);
      const n = m.match(/TOTAL(?: PSS)?:\s+(\d+)/);
      return n ? Number(n[1]) : null;
    } catch {
      return null;
    }
  }
  appDataSize() {
    try {
      return this.shell(`du -sk /data/data/${PKG} 2>/dev/null`).trim();
    } catch {
      return null;
    }
  }
}
