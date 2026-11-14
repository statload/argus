// Outcome expectations (docs/adr/0039): "when X happened, Y must follow within T, with these values".
// Shapes of crates/server/src/outcomes.rs and crates/storage-postgres/src/outcomes/read.rs.

import type { Json } from './types';

/** The verdict of one instance. `pending` / `orphan` are not judged yet. */
export type OutcomeVerdict = 'met' | 'late' | 'unmet' | 'wrong' | 'unknown' | 'pending' | 'orphan';
export type OutcomeHealth = 'failing' | 'unknown' | 'ok' | 'no_data' | 'disabled';

/** Shares of the settled instances (met + late + unmet + wrong); `unknown` is a share of everything judged. */
export interface OutcomeRates {
  settled: number;
  judged: number;
  met: number | null;
  late: number | null;
  unmet: number | null;
  wrong: number | null;
  failure: number | null;
  unknown: number | null;
}

export interface OutcomeBucketCounts {
  expected: number;
  met: number;
  late: number;
  unmet: number;
  wrong: number;
  unknown: number;
  duplicates: number;
  fulfil_ms: { mean: number | null; max: number | null };
  rates: OutcomeRates;
}

export interface OutcomeCounts extends OutcomeBucketCounts {
  pending: number;
  overdue_settling: number;
  fulfilments_waiting_for_expectation: number;
}

export interface OutcomeIssueRef {
  issue_id: string;
  short_id: number;
  /** `unmet` or `wrong`: one issue per failure mode and environment. */
  mode: string;
  environment: string | null;
  state: string;
  priority: string | null;
}

export interface OutcomeMatcher {
  kind: string;
  name: string;
  key: string;
  status: string | null;
  where: Record<string, Json>;
}

/** A rule over events the project already sends (`source: 'rule'`). */
export interface OutcomeRule {
  trigger: OutcomeMatcher;
  fulfil: OutcomeMatcher;
  within_seconds: number;
  critical: boolean;
  compare: Array<{ field: string; trigger: string; fulfil: string }>;
  state: { attribute: string; allowed: string[] } | null;
}

export interface OutcomeExpectation {
  name: string;
  source: 'sdk' | 'rule' | string;
  rule: OutcomeRule | null;
  enabled: boolean;
  critical: boolean;
  store_keys: boolean;
  /** Where fulfilments came from, learned from met instances: `{ platforms: {…}, routes: {…} }`. */
  fulfilled_by: Json;
  untracked_events: number;
  first_seen_at: string | null;
  last_seen_at: string | null;
  health: OutcomeHealth | string;
  counts: OutcomeCounts;
  issues: OutcomeIssueRef[];
}

export interface OutcomeList {
  window: { from: string; to: string };
  expectations: OutcomeExpectation[];
}

/** Where the chain stopped, for an unmet instance. `sentence` is the server's plain language. */
export interface OutcomePath {
  kind: string;
  sentence: string;
  jobs_ok: number;
  jobs_failed: number;
  job_routes: string[];
  errors: number;
  traced?: boolean;
  fulfilling_route: string | null;
  fulfilling_route_ran: boolean | null;
}

/** What telemetry could have carried the fulfilment away, for an unknown instance. */
export interface OutcomeLoss {
  sdk_dropped: Record<string, number>;
  quota_refused: number;
  server_sampled: number;
  sdk_sampled_out: number;
  not_assessed: boolean;
  possible: boolean;
  sentence: string | null;
}

/** What was compared: field names only, never values (values are not stored). */
export interface OutcomeCheck {
  mismatched: string[];
  not_compared: string[];
  state_not_allowed: string | null;
  state_missing: boolean;
}

export interface OutcomeInstance {
  verdict: OutcomeVerdict | string;
  first_verdict: string | null;
  revised_at: string | null;
  /** The business key only when the app opted in; otherwise `key_digest` (a short prefix) identifies it. */
  key: string | null;
  key_digest: string;
  environment: string | null;
  release: string | null;
  platform: string | null;
  critical: boolean;
  expected_at: string | null;
  deadline_at: string | null;
  within_ms: number | null;
  fulfilled_at: string | null;
  fulfil_ms: number | null;
  share_of_deadline: number | null;
  fulfil_release: string | null;
  fulfil_route: string | null;
  check: OutcomeCheck | null;
  duplicates: number;
  conflicting_fulfilments: number;
  judged_at: string | null;
  path: OutcomePath | null;
  loss: OutcomeLoss | null;
  subject_id: string | null;
  session_id: string | null;
  trace_id: string | null;
  operation_id: string | null;
  expect_event_id: string | null;
  issue_id: string | null;
}

export interface OutcomeSeriesPoint extends OutcomeBucketCounts {
  at: string;
}

export interface OutcomeReleaseRow extends OutcomeBucketCounts {
  release: string | null;
  environment: string | null;
  platform: string | null;
}

export interface OutcomeReleaseVerdict {
  release: string;
  environment: string | null;
  platform: string | null;
  /** `regressed` | `recovered` | `superseded` (release_signals). */
  verdict: string;
}

export interface OutcomeDetailExpectation extends OutcomeExpectation {
  series: OutcomeSeriesPoint[];
  series_unit: 'hour' | 'day' | string;
  releases: OutcomeReleaseRow[];
  release_health: OutcomeReleaseVerdict[];
  slowest: OutcomeInstance[];
  recent_failures: OutcomeInstance[];
  unmet_paths: Array<{ kind: string | null; count: number }>;
}

export interface OutcomeDetail {
  window: { from: string; to: string };
  expectation: OutcomeDetailExpectation;
  /** Only in the answer of a PUT. */
  result?: 'created' | 'updated';
}

export interface IssueOutcomeData {
  name: string;
  mode: string;
  environment: string | null;
  source: string | null;
  rule: OutcomeRule | null;
  critical: boolean;
  fulfilled_by: Json | null;
  summary: string;
  totals: { instances: number; late_after_all: number; still_unmet: number; wrong: number; subjects: number; releases: number };
  paths: Array<{ kind: string | null; example: string | null; count: number }>;
  examples: OutcomeInstance[];
  privacy: string;
}

/** `GET …/issues/{issue}/outcome`: the outcome of an outcome issue, or a status for any other issue. */
export type IssueOutcome = IssueOutcomeData | { status: 'not_an_outcome_issue' };

export const isOutcomeIssue = (d: IssueOutcome | null | undefined): d is IssueOutcomeData => !!d && typeof (d as { name?: unknown }).name === 'string';

export interface OutcomeSettings {
  enabled?: boolean;
  critical?: boolean;
  store_keys?: boolean;
  rule?: Json;
}
