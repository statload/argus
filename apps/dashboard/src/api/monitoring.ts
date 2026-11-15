// Types of the release monitoring check (docs/adr/0038, feature A "every release proves that monitoring
// works"): per release × app (platform) whether Argus has proof that the app's errors reach it, the parts
// of that proof, and the canary (a registered test error) a build sends to prove it end to end.
//
// Contract: the "Feature A API contract" of the feature brief, mirrored by crates/server (routes
// `GET …/releases/{r}/monitoring`, `GET …/monitoring`, `GET …/canaries/{id}`). The server may add fields,
// never rename these; every code the screen shows goes through lib/monitoring.ts, an unknown code is shown
// as it is.

import type { Json } from './types';

/** One word per app. There is no "ok by default": an app nobody proved is `not_proven` or `no_traffic`. */
export type MonitoringState = 'proven' | 'partly' | 'not_proven' | 'no_traffic';
export type MonitoringPartId = 'events' | 'sdk_health' | 'symbols' | 'trace_link' | 'expected_kinds' | 'not_silenced' | 'canary';
/** `unknown` is not proof: the screen lists it with the missing parts. */
export type MonitoringPartStatus = 'proven' | 'missing' | 'not_applicable' | 'unknown';

export interface MonitoringPart {
  id: MonitoringPartId | (string & {});
  status: MonitoringPartStatus | (string & {});
  /** When the part entered this status (stored by the worker, so "since" is real). */
  since: string | null;
  /** Why it is not proven, one plain sentence. `null` when proven. */
  reason: string | null;
  /** What to do about it, one plain sentence. */
  fix: string | null;
  evidence?: Record<string, Json>;
}

export interface MonitoringApp {
  platform: string | null;
  environment: string | null;
  state: MonitoringState | (string & {});
  /** When the app entered `state`. */
  since: string | null;
  /** First event of this release from this app: `null` while it has no traffic. */
  live_since: string | null;
  summary: string;
  parts: MonitoringPart[];
  /** Present on the list form when the server sends the apps flat. */
  release?: string;
}

/** `data` of `GET …/releases/{release}/monitoring`. */
export interface ReleaseMonitoring {
  schema: 'argus.release_monitoring' | (string & {});
  schema_version: number;
  release: string;
  apps: MonitoringApp[];
}

/**
 * `data` of `GET …/monitoring`: the same check for the releases live in the window, newest first. Grouped
 * by release (`releases`); a server that sends the apps flat (`apps`, each with its `release`) is read the same.
 */
export interface ProjectMonitoring {
  schema?: string;
  schema_version?: number;
  window?: { from: string | null; to: string | null } | null;
  releases?: ReleaseMonitoring[];
  apps?: MonitoringApp[];
}

/** One app of one release, as the list screens use it. */
export interface MonitoringRow extends MonitoringApp {
  release: string;
}

/** The list answer as rows, newest release first (the server's order is kept). */
export function monitoringRows(data: ProjectMonitoring | ReleaseMonitoring[] | null | undefined): MonitoringRow[] {
  if (!data) return [];
  const releases = Array.isArray(data) ? data : data.releases;
  if (Array.isArray(releases)) {
    return releases.flatMap((r) => (Array.isArray(r.apps) ? r.apps : []).map((a) => ({ ...a, release: a.release ?? r.release })));
  }
  const flat = (data as ProjectMonitoring).apps;
  return Array.isArray(flat) ? flat.filter((a): a is MonitoringRow => typeof a.release === 'string') : [];
}

// ---- canaries -------------------------------------------------------------------------------

export interface CanaryFrame {
  file: string | null;
  line: number | null;
  column: number | null;
  function: string | null;
  in_app: boolean | null;
}

export interface CanaryArrival {
  event_id: string;
  issue_id: string;
  canary_issue: boolean;
  platform: string | null;
  release: string | null;
  /** The environment the test error came from (added 2026-11-15; absent from older servers). */
  environment?: string | null;
  artifact_set_id: string | null;
  received_at: string;
  symbolication_status: string | null;
  top_frame: CanaryFrame | null;
  grouping: 'canary' | (string & {});
}

/** `data` of `GET …/canaries/{id}`. `arrived` once an event with the token was stored and grouped. */
export interface Canary {
  id: string;
  release: string;
  platform: string | null;
  environment: string | null;
  expires_at: string;
  state: 'waiting' | 'arrived' | 'expired' | (string & {});
  arrivals: CanaryArrival[];
}
