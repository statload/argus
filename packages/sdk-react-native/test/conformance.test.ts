/**
 * This package's part of the conformance corpus shared with the Rust mobile core (ADR 0009):
 * drained native report → wire-v1 crash event (`toCrashEvent`). See
 * `packages/sdk-core/test/conformance-lib.ts`.
 */
import { describe, expect, it } from 'vitest';
import { toCrashEvent } from '../src/native';
import type { NativeDrainedReport } from '../src/native';
import { checkCorpus, jsonClone, type Json } from '../../sdk-core/test/conformance-lib';

const ID = '7b0c1c1e-6f0a-5c1e-9a55-0d5a3c1f2a10';
const PRIMARY = '7b0c1c1e-6f0a-5c1e-9a55-0d5a3c1f2a11';

const full: { [k: string]: Json } = {
  event_id: ID,
  occurred_at: '2026-11-12T09:59:59.000Z',
  process_run_id: 'run-crashed',
  session_id: 'session-crashed',
  operation_id: 'op-crashed',
  subject_id: 'user-crashed',
  artifact_set_id: 'ios-1.0.0-1-embedded',
  release: 'app@1.0.0+1',
  platform: 'ios',
  device: { os: 'iOS', os_version: '19.1', model: 'iPhone17,1', arch: 'arm64' },
  app: { version: '1.0.0', build: '1' },
  report: { format: 'kscrash_json', version: '2.0.0', payload: { crash: { error: { type: 'signal' } } } },
  crash_context: { context_revision: 3, identity_epoch: 1, collector_report_id: 'r-1', installation_id: 'inst', uncertain: false },
  disposition: 'crash',
  uncertain_reasons: [],
  report_trimmed: false,
};

const exitInfo = (payload: Json): Json => ({ format: 'android_exit_info', version: '1', payload });

const REPORTS: [string, Json, string?][] = [
  ['full report: wire fields only, in wire order', full, 'production'],
  ['no environment given', full],
  ['empty environment is not set', full, ''],
  ['the report carries its own environment', { ...full, environment: 'staging' }, 'production'],
  ['null and unknown fields are dropped', { ...full, session_id: null, subject_id: null, name: null, dist: '34', extra: { a: 1 }, kind: 'error' }, 'production'],
  ['exception instead of report', { event_id: ID, occurred_at: 't', exception: { values: [{ type: 'E', message: 'm' }] } }],
  ['duplicate: matched_event_id added', { ...full, disposition: 'duplicate', duplicate_of_event_id: PRIMARY, report: exitInfo({ reason: 'CRASH_NATIVE', pid: 1 }) }],
  ['duplicate: matched_uncaught_event_id null still gets the marker', { ...full, disposition: 'duplicate', duplicate_of_event_id: PRIMARY, report: exitInfo({ matched_uncaught_event_id: null, reason: 'CRASH' }) }],
  ['duplicate: already matched by the uncaught handler', { ...full, disposition: 'duplicate', duplicate_of_event_id: PRIMARY, report: exitInfo({ matched_uncaught_event_id: PRIMARY }) }],
  ['duplicate without a primary id', { ...full, disposition: 'duplicate', duplicate_of_event_id: '', report: exitInfo({ reason: 'CRASH' }) }],
  ['duplicate with a non-string primary id', { ...full, disposition: 'duplicate', duplicate_of_event_id: 5, report: exitInfo({ reason: 'CRASH' }) }],
  ['duplicate of a binary report: no payload to mark', { ...full, disposition: 'duplicate', duplicate_of_event_id: PRIMARY, report: { format: 'android_tombstone_pb', version: '1', payload_b64: 'AAEC' } }],
  ['duplicate with an empty payload', { ...full, disposition: 'duplicate', duplicate_of_event_id: PRIMARY, report: exitInfo({}) }],
  ['duplicate with a list payload', { ...full, disposition: 'duplicate', duplicate_of_event_id: PRIMARY, report: exitInfo(['a', 'b']) }],
  ['duplicate with a null payload', { ...full, disposition: 'duplicate', duplicate_of_event_id: PRIMARY, report: exitInfo(null) }],
  ['duplicate with a text report', { ...full, disposition: 'duplicate', duplicate_of_event_id: PRIMARY, report: 'text' }],
  ['observation keeps its payload', { ...full, disposition: 'observation', duplicate_of_event_id: PRIMARY, report: exitInfo({ reason: 'ANR' }) }],
  ['flags and recorder are wire fields', { ...full, flags: { checkout_v2: 'on', new_nav: true }, recorder: { window_ms: 1200, scope: 'process', recovered: true, classes: { breadcrumb: { count: 2, bytes: 700, evicted: 0 } } } }],
  ['null flags and recorder are dropped', { ...full, flags: null, recorder: null }],
  ['no event id', { ...full, event_id: '' }],
  ['event id of the wrong type', { ...full, event_id: 5 }],
  ['no time', { event_id: ID, report: {} }],
  ['time of the wrong type', { ...full, occurred_at: 1794477600000 }],
  ['neither report nor exception', { event_id: ID, occurred_at: 't', report: null, exception: null }],
  ['not an object: list', [full]],
  ['not an object: text', 'report'],
  ['not an object: null', null],
];

// Bulk replay of thousands of cases: pure CPU, a few hundred ms alone but several seconds on a
// loaded CI machine. The default 5 s is for single-behaviour tests.
describe('conformance corpus (fixtures/conformance)', { timeout: 120_000 }, () => {
  it('crash-events', () => {
    const cases = REPORTS.map(([name, report, environment]) => {
      const input = jsonClone(report);
      const event = toCrashEvent(jsonClone(input) as unknown as NativeDrainedReport, environment);
      const c: { [k: string]: Json } = { name, report: input };
      if (environment !== undefined) c.environment = environment;
      return { ...c, out: event ? JSON.stringify(event) : null };
    });
    expect(checkCorpus('crash-events', cases)).toBeUndefined();
  });
});
