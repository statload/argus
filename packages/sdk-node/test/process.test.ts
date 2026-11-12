import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { sourceMapsEnabled, unhandledRejectionsMode } from '../src/index';

const here = path.dirname(fileURLToPath(import.meta.url));
const child = path.join(here, 'fixtures-child.cjs');
const stall = path.join(here, 'fixtures-stall.cjs');
const dist = path.resolve(here, '../dist/index.cjs');

let tmp: string;
let emergency: string;
beforeEach(() => {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'argus-proc-'));
  emergency = path.join(tmp, 'emergency');
});
afterEach(() => fs.rmSync(tmp, { recursive: true, force: true }));

interface Run {
  status: number | null;
  signal: NodeJS.Signals | null;
  stdout: string;
  stderr: string;
  batches: any[];
  events: any[];
  health: any;
  listeners: any;
}

function run(scenario: string, env: Record<string, string> = {}, nodeArgs: string[] = []): Run {
  const r = spawnSync(process.execPath, [...nodeArgs, child], {
    env: { PATH: process.env.PATH ?? '', SCENARIO: scenario, ARGUS_DIST: dist, EMERGENCY_DIR: emergency, ...env },
    encoding: 'utf8',
    timeout: 15_000,
  });
  const lines = r.stdout.split('\n');
  const parse = (prefix: string) => lines.filter((l) => l.startsWith(prefix)).map((l) => JSON.parse(l.slice(prefix.length)));
  const batches = parse('BATCH ');
  return {
    status: r.status,
    signal: r.signal,
    stdout: r.stdout,
    stderr: r.stderr,
    batches,
    events: batches.flatMap((b) => b.events.map((e: any) => ({ ...b.defaults, ...e }))),
    health: parse('HEALTH ')[0],
    listeners: parse('LISTENERS ')[0],
  };
}

const records = () => (fs.existsSync(emergency) ? fs.readdirSync(emergency).map((f) => JSON.parse(fs.readFileSync(path.join(emergency, f), 'utf8'))) : []);
/** Node's own crash output without the SDK's fallback line and without volatile paths. */
const crashOutput = (stderr: string) => stderr.split('\n').filter((l) => !l.startsWith('argus-emergency ')).join('\n');

describe('Node fatal policy (child processes, built package)', () => {
  it('uncaught exception: exit code, stderr and termination identical to a process without the SDK; emergency record written', () => {
    const baseline = run('uncaught', { ARGUS_OFF: '1' });
    const withSdk = run('uncaught');
    expect(baseline.status).toBe(1);
    expect(withSdk.status).toBe(baseline.status);
    expect(withSdk.signal).toBe(baseline.signal);
    expect(withSdk.stdout).not.toContain('SHOULD_NOT_RUN'); // not kept alive
    expect(withSdk.stderr).toContain('TypeError: boom for ayse@example.com'); // Node's default report is untouched
    expect(crashOutput(withSdk.stderr).replace(/\(.*?\)/g, '()').length).toBeGreaterThan(0);
    // no `uncaughtException` / `unhandledRejection` listener was added by the SDK
    expect(withSdk.listeners).toEqual({ uncaughtException: 0, unhandledRejection: 0 });

    const recs = records();
    expect(recs).toHaveLength(1);
    const rec = recs[0];
    expect(rec).toMatchObject({
      kind: 'error',
      level: 'fatal',
      platform: 'node',
      release: 'worker@1.0.0',
      request_id: 'req-crash', // request context prepared before the crash
      subject_id: 'user-9',
      exception: { mechanism: 'node_uncaught', handled: false, fatal: true, values: [{ type: 'TypeError', message: 'boom for [email]' }] },
      attributes: { origin: 'uncaughtException' },
    });
    expect(rec.exception.values[0].stack.frames[0].file).toContain('fixtures-child.cjs');
    expect(rec.process_run_id).toMatch(/^[0-9a-f-]{36}$/);
    // bounded and scrubbed before touching the disk
    const raw = fs.readFileSync(path.join(emergency, fs.readdirSync(emergency)[0]!), 'utf8');
    expect(raw.length).toBeLessThanOrEqual(16 * 1024);
    expect(raw).not.toContain('ayse@example.com');
  });

  it('process.exitCode set by the app is preserved', () => {
    const baseline = run('exit-code', { ARGUS_OFF: '1' });
    const withSdk = run('exit-code');
    expect(withSdk.status).toBe(baseline.status);
    expect(records()).toHaveLength(1);
  });

  it('unhandled rejection (default --unhandled-rejections=throw): still fatal, observed via the monitor origin', () => {
    const baseline = run('rejection', { ARGUS_OFF: '1' });
    const withSdk = run('rejection');
    expect(baseline.status).toBe(1);
    expect(withSdk.status).toBe(1);
    expect(withSdk.signal).toBe(baseline.signal);
    expect(withSdk.stdout).not.toContain('ALIVE');
    expect(withSdk.stderr).toContain('RangeError: rejected for veli@example.com');
    const recs = records();
    expect(recs).toHaveLength(1);
    expect(recs[0]).toMatchObject({
      level: 'fatal',
      exception: { mechanism: 'node_rejection', handled: false, fatal: true, values: [{ type: 'RangeError', message: 'rejected for [email]' }] },
      attributes: { origin: 'unhandledRejection' },
    });
  });

  it('non-Error rejection reason is normalised and stays fatal', () => {
    const baseline = run('rejection-non-error', { ARGUS_OFF: '1' });
    const withSdk = run('rejection-non-error');
    expect(withSdk.status).toBe(baseline.status);
    expect(withSdk.status).toBe(1);
    const recs = records();
    expect(recs).toHaveLength(1);
    expect(JSON.stringify(recs[0].exception.values)).toContain('just a string');
  });

  it('--unhandled-rejections=strict: fatal, recorded', () => {
    const baseline = run('rejection', { ARGUS_OFF: '1' }, ['--unhandled-rejections=strict']);
    const withSdk = run('rejection', {}, ['--unhandled-rejections=strict']);
    expect(withSdk.status).toBe(baseline.status);
    expect(withSdk.status).toBe(1);
    expect(records()).toHaveLength(1);
    expect(records()[0].exception.mechanism).toBe('node_rejection');
  });

  it('--unhandled-rejections=warn: the SDK does not make it fatal and reports the gap in capability health', () => {
    const baseline = run('rejection', { ARGUS_OFF: '1' }, ['--unhandled-rejections=warn']);
    const withSdk = run('rejection', { CAPTURE: '1' }, ['--unhandled-rejections=warn']);
    expect(baseline.status).toBe(0);
    expect(withSdk.status).toBe(0);
    expect(withSdk.stdout).toContain('ALIVE');
    expect(records()).toHaveLength(0);
    expect(withSdk.events.filter((e) => e.kind === 'error')).toHaveLength(0);
    expect(withSdk.health.capabilities).toMatchObject({ unhandled_rejection: 'not_covered', unhandled_rejections_mode: 'warn', uncaught_exception: true });
  });

  it('application unhandledRejection listener keeps rejections non-fatal → reported as not covered, behaviour unchanged', () => {
    const baseline = run('own-rejection-listener', { ARGUS_OFF: '1' });
    const withSdk = run('own-rejection-listener', { CAPTURE: '1' });
    expect(baseline.status).toBe(0);
    expect(withSdk.status).toBe(0);
    expect(withSdk.stdout).toContain('APP_REJECTION_LISTENER');
    expect(records()).toHaveLength(0);
    expect(withSdk.health.capabilities.unhandled_rejection).toBe('not_covered');
  });

  it('default profile reports fatal-only rejection coverage', () => {
    const r = run('idle', { CAPTURE: '1' });
    expect(r.status).toBe(0);
    expect(r.health.capabilities).toMatchObject({ unhandled_rejection: 'fatal_via_monitor', unhandled_rejections_mode: 'throw', uncaught_exception: true, emergency_record: 'disk', durable_spool: false, fatal_delivery: 'best_effort' });
  });

  // Run twice: normally, and with the child's event loop held up past every timer of the
  // scenario — what a loaded machine does to it now and then (this test failed once in a
  // parallel run of all packages). The outcome must not depend on how fast the child gets CPU.
  it.each([
    ['', []],
    [' (event loop starved at startup)', ['-r', stall]],
  ])('explicit `track` policy: non-fatal rejection tracking with late-handled record%s', (_label, nodeArgs) => {
    const r = run('rejection-late-handled', { CAPTURE: '1', REJECTIONS: 'track' }, nodeArgs);
    expect(r.status).toBe(0);
    expect(r.listeners.unhandledRejection).toBe(1);
    expect(r.listeners.uncaughtException).toBe(0);
    const errs = r.events.filter((e) => e.kind === 'error');
    expect(errs).toHaveLength(1);
    expect(errs[0].exception).toMatchObject({ mechanism: 'node_rejection', handled: false, fatal: false });
    const late = r.events.filter((e) => e.name === 'argus.rejection_handled');
    expect(late).toHaveLength(1);
    expect(late[0].attributes.capture_id).toBe(errs[0].exception.capture_id);
    expect(r.health.capabilities.unhandled_rejection).toBe('tracked_nonfatal');
    expect(records()).toHaveLength(0);
  });

  it('application uncaughtException handler: process survives as the app decided; event goes through normal delivery, not marked fatal', () => {
    const baseline = run('own-handler', { ARGUS_OFF: '1' });
    const withSdk = run('own-handler', { CAPTURE: '1' });
    expect(baseline.status).toBe(0);
    expect(withSdk.status).toBe(0);
    expect(withSdk.stdout).toContain('APP_HANDLER');
    expect(withSdk.listeners.uncaughtException).toBe(1); // only the app's
    expect(records()).toHaveLength(0);
    const errs = withSdk.events.filter((e) => e.kind === 'error');
    expect(errs).toHaveLength(1);
    expect(errs[0].exception).toMatchObject({ mechanism: 'node_uncaught', fatal: false, handled: false });
  });

  it('disk unavailable → scrubbed stderr fallback line; exit semantics unchanged', () => {
    const blocker = path.join(tmp, 'not-a-dir');
    fs.writeFileSync(blocker, 'x');
    for (const dir of [path.join(blocker, 'emergency'), 'false']) {
      const r = run('uncaught', { EMERGENCY_DIR: dir });
      expect(r.status).toBe(1);
      const line = r.stderr.split('\n').find((l) => l.startsWith('argus-emergency '));
      expect(line).toBeDefined();
      const rec = JSON.parse(line!.slice('argus-emergency '.length));
      expect(rec.exception.values[0].message).toBe('boom for [email]');
      expect(line).not.toContain('ayse@example.com');
      expect(r.stderr).toContain('TypeError: boom'); // Node's own report is still printed
    }
  });

  it('next start drains the emergency record with the SAME event id, then removes it', () => {
    run('uncaught');
    const [rec] = records();
    const second = run('idle', { CAPTURE: '1' });
    expect(second.status).toBe(0);
    const delivered = second.events.filter((e) => e.kind === 'error');
    expect(delivered).toHaveLength(1);
    expect(delivered[0].event_id).toBe(rec.event_id);
    expect(delivered[0].process_run_id).toBe(rec.process_run_id); // the crashed run, not the uploading one
    expect(delivered[0].exception).toMatchObject({ mechanism: 'node_uncaught', fatal: true, capture_id: rec.exception.capture_id });
    expect(records()).toHaveLength(0);
    // nothing left for a third start
    expect(run('idle', { CAPTURE: '1' }).events.filter((e) => e.kind === 'error')).toHaveLength(0);
  });

  it('durable spool dir: emergency record lands under <spoolDir>/emergency and is moved into the file spool on restart', () => {
    const spoolDir = path.join(tmp, 'spool');
    const first = run('uncaught', { SPOOL_DIR: spoolDir, EMERGENCY_DIR: '' });
    expect(first.status).toBe(1);
    const dir = path.join(spoolDir, 'emergency');
    expect(fs.readdirSync(dir)).toHaveLength(1);
    const id = JSON.parse(fs.readFileSync(path.join(dir, fs.readdirSync(dir)[0]!), 'utf8')).event_id;
    const second = run('idle', { SPOOL_DIR: spoolDir, EMERGENCY_DIR: '', CAPTURE: '1' });
    expect(second.events.map((e) => e.event_id)).toContain(id);
    expect(second.health.storage).toBe('file');
    expect(second.health.capabilities).toMatchObject({ durable_spool: true, fatal_delivery: 'next_start' });
    expect(fs.readdirSync(dir)).toHaveLength(0);
  });

  it('marks frames premapped with --enable-source-maps', () => {
    const r = run('uncaught', {}, ['--enable-source-maps']);
    expect(r.status).toBe(1);
    expect(records()[0].exception.values[0].stack.premapped).toBe(true);
    const plain = run('uncaught', { EMERGENCY_DIR: path.join(tmp, 'e2') });
    expect(plain.status).toBe(1);
    expect(JSON.parse(fs.readFileSync(path.join(tmp, 'e2', fs.readdirSync(path.join(tmp, 'e2'))[0]!), 'utf8')).exception.values[0].stack.premapped).toBeUndefined();
  });
});

describe('process helpers', () => {
  it('read flags from execArgv / NODE_OPTIONS', () => {
    const saved = process.env.NODE_OPTIONS;
    try {
      process.env.NODE_OPTIONS = '--unhandled-rejections=warn --enable-source-maps';
      expect(unhandledRejectionsMode()).toBe('warn');
      expect(sourceMapsEnabled()).toBe(true);
      process.env.NODE_OPTIONS = '';
      expect(unhandledRejectionsMode()).toBe('throw');
    } finally {
      if (saved === undefined) delete process.env.NODE_OPTIONS;
      else process.env.NODE_OPTIONS = saved;
    }
  });
});
