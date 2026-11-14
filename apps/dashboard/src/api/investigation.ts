// Types of the query API answers behind the investigation, flow, release, intake and processing screens (G15),
// hand-written from the server sources and checked against recorded answers of a seeded server
// (src/mock/recorded/shop.json, scripts/dashboard-check/record.py):
//   crates/server/src/causal/api.rs        causal graph (ADR 0011)
//   crates/server/src/insight.rs           impact, regressions, fix verification (ADR 0007)
//   crates/server/src/commits/             suspect commits, owners, release commits (docs/protocol/commits-v1.md)
//   crates/server/src/handoff/             fix attempts (docs/protocol/handoff-v1.md)
//   crates/server/src/coverage/            how much of the truth was observed (ADR 0014)
//   crates/server/src/dependencies/api.rs  dependency calls of an issue (ADR 0016)
//   crates/server/src/flags/               flag variants (ADR 0015)
//   crates/server/src/flows/api.rs         business flows (ADR 0013)
//   crates/server/src/diagnose/            integration diagnosis (docs/protocol/diagnosis-v1.md)
//   crates/server/src/symbolication_report.rs, quota.rs, jobs.rs
// Only the fields the screens read are typed; the server may send more. Nullable where SQL can leave NULL.
import type { EvidenceLimits } from './types';

import type { Json } from './types';

export type Strength = 'proven' | 'inferred' | 'correlation_only';

// ---- causal graph -------------------------------------------------------------------------

export interface CausalNode {
  id: string;
  type: string;
  label: string;
  platform: string | null;
  release?: string | null;
  occurred_at?: string | null;
  event_id?: string | null;
  issue_id?: string | null;
  failed?: boolean;
  observed?: boolean;
  is_focus?: boolean;
  duration_ms?: number | null;
}

export interface CausalEdge {
  id: string;
  ref: string;
  kind: string;
  rule: string;
  strength: Strength;
  from: string;
  to: string;
  directed: boolean;
  basis?: Record<string, Json>;
}

export interface CausalGap {
  kind: string;
  message: string;
  node: string | null;
}

export interface CausalHop {
  cause: string;
  effect: string;
  edge: string;
  kind: string;
  rule: string;
  strength: Strength;
}

export interface CausalIssueRef {
  id: string;
  short_id: number;
  state: string;
  title: string;
}

export interface CausalUnit {
  node: string;
  label: string;
  type: string;
  platform: string | null;
  event_id: string | null;
  issue_id: string | null;
  issues: CausalIssueRef[];
  strength?: Strength | null;
  distance?: number | null;
  path?: string[];
  why_the_chain_ends_here?: string;
  relation?: string;
  order_known?: boolean;
}

export interface CausalAnalysis {
  focus: CausalUnit;
  hops: CausalHop[];
  root_candidates: CausalUnit[];
  consequences: CausalUnit[];
  same_cause: CausalUnit[];
  unlinked: CausalUnit[];
  is_failure: boolean;
}

export interface IssueLink {
  issue_id: string;
  short_id: number;
  title: string;
  state: string;
  platform: string | null;
  occurrences: number;
  of_examined: number;
  proven: number;
  inferred_only: number;
  rules: string[];
  usually: boolean;
  sample?: { cause_event_id: string; effect_event_id: string; rule: string; strength: Strength } | null;
}

export interface IssueLinks {
  cause_of: IssueLink[];
  consequence_of: IssueLink[];
  examined: number;
}

export interface CausalRule {
  id: string;
  kind: string;
  proof: string;
  strength: Strength;
}

export interface CausalGraph {
  analysis: CausalAnalysis[];
  graph: { nodes: CausalNode[]; edges: CausalEdge[]; gaps: CausalGap[] };
  issue_links?: IssueLinks | null;
  rules: CausalRule[];
}

// ---- impact -------------------------------------------------------------------------------

export interface ImpactOperation {
  name: string;
  occurrences?: number;
  operations?: number;
  outcomes?: Record<string, number>;
  [k: string]: Json | undefined;
}

export interface Impact {
  occurrences: number;
  sessions: number;
  subjects: number;
  releases: number;
  first_seen_at: string | null;
  last_seen_at: string | null;
  by_release: Array<{ release: string | null; occurrences: number; sessions: number; subjects: number; first_seen_at: string; last_seen_at: string }>;
  operations: { critical: ImpactOperation[]; other: ImpactOperation[]; distinct: number; occurrences_in_operations: number; unnamed: number };
  unattributed: { anonymous_sessions: number; occurrences_without_session: number; occurrences_without_subject: number };
}

// ---- suspect commits ----------------------------------------------------------------------

export interface CommitRef {
  sha: string;
  short_sha?: string;
  subject: string | null;
  author?: { name: string | null; email: string | null } | null;
  committed_at?: string | null;
  ref?: string;
}

export interface SuspectEvidence {
  basis: string;
  detail?: string | null;
  distance_lines?: number | null;
  file?: string | null;
  frame?: { file: string | null; function: string | null; line: number | null; role: string | null } | null;
  path_match?: string | null;
}

export interface Suspect extends CommitRef {
  strength: string;
  /** For `function_overlap`: `function_extent` (inside the failing function) or `line_proximity`. */
  function_basis?: string | null;
  rank?: number;
  evidence: SuspectEvidence[];
}

export interface OwnerFile {
  file: string;
  role: string | null;
  owners: string[] | null;
  repo_path: string | null;
  rule: { line: number; pattern: string } | null;
  last_changed_in_range: { file: CommitRef | null; line: CommitRef | null } | null;
}

export interface SuspectCommits {
  status: 'suspects' | 'no_overlap' | 'no_commit_data' | 'unresolved_frames' | 'no_release' | string;
  summary: string;
  suspects: Suspect[];
  in_range_no_overlap: CommitRef[];
  in_range_not_compared: CommitRef[];
  cannot_conclude: string[];
  release: { target: string | null; baseline: string | null; basis: string | null; basis_is_verdict?: boolean; basis_note?: string | null } | null;
  range: { commits: number; complete: boolean; reasons: string[] };
  owners: { status: string; source: string | null; release: string | null; note?: string; files: OwnerFile[] };
}

// ---- fix attempts / verification ------------------------------------------------------------

export interface FixVerification {
  /** null: the issue is not resolved, so nothing is being verified. */
  state: string | null;
  reason: string | null;
  fix_release: string | null;
  fix_release_basis?: string | null;
  issue_id: string;
  short_id: number;
  title: string;
  issue_state: string;
  resolved_at: string | null;
  basis: string | null;
  exposure_since_fix: number | null;
  required_exposure: number | null;
  remaining_exposure: number | null;
  recurrence: { release?: string | null; at?: string | null; [k: string]: Json | undefined } | null;
  pre_fix?: { affected: number; exposure: number } | null;
  fix_attempt?: { id: string; pr_url: string | null; pr_number: number | null; commit_sha: string | null; release: string | null } | null;
}

export interface FixAttempt {
  id: string;
  issue_id: string;
  state: 'opened' | 'merged' | 'abandoned' | string;
  stage: string;
  status_line: string;
  pr_url: string | null;
  pr_number: number | null;
  commit_sha: string | null;
  merge_commit_sha: string | null;
  branch: string | null;
  agent: string | null;
  summary: string | null;
  release: string | null;
  created_at: string;
  updated_at: string;
  created_by: string | null;
  observed?: { state: string; statement: string } | null;
  verification?: { state: string; exposure_since_fix?: number | null; required_exposure?: number | null } | null;
}

export interface FixAttemptInput {
  pr_url?: string;
  commit_sha?: string;
  branch?: string;
  summary?: string;
}

// ---- coverage (missing evidence) ----------------------------------------------------------

export interface CoverageGap {
  code: string;
  dimension: string;
  message: string;
  caps_score_at: 'low' | 'medium' | 'high' | string;
}

export interface CoverageDimension {
  status: 'complete' | 'partial' | 'missing' | 'unknown' | 'not_applicable' | string;
  summary: string;
  means_for_conclusions: string;
  gaps: CoverageGap[];
}

export interface IssueCoverage {
  /** An ordinal from fixed rules, never a probability; `lowered_by` are the gaps that capped it. */
  score: { level: 'high' | 'medium' | 'low' | string; lowered_by: CoverageGap[] };
  dimensions: Record<string, CoverageDimension>;
  /** `argus.limits` (docs/adr/0029), shown unchanged; absent from servers before G12. */
  limits?: EvidenceLimits;
}

// ---- dependencies of an issue ---------------------------------------------------------------

export interface IssueDependency {
  ref: string;
  fingerprint: string;
  system: string;
  operation: string | null;
  target: string | null;
  shape: string | null;
  statement: string;
  relation: string;
  calls: number;
  failed: number;
  slow: number;
  occurrences: number;
  of_examined: number;
  error_class: string | null;
  strength?: { proven: number; inferred_only: number } | null;
  duration_ms?: { p50: number | null; max: number | null } | null;
}

export interface IssueDependencies {
  status: string;
  summary: string;
  on_causal_path: IssueDependency[];
  in_same_trace: IssueDependency[];
  cannot_conclude: string[];
}

// ---- flags --------------------------------------------------------------------------------

export interface FlagFinding {
  flag: string;
  variant: string;
  verdict: string;
  summary: string;
  affected_sessions: number;
  exposed_sessions: number;
  rate: number | null;
  other_rate: number | null;
}

export interface IssueFlags {
  status: string;
  summary: string;
  findings: FlagFinding[];
  cannot_conclude: string[];
}

// ---- symbolication report -----------------------------------------------------------------

export interface SymbolicationLookup {
  kind: string;
  fix: string | null;
  identity: { artifact_set_id: string | null; debug_id: string | null; file: string | null; type: string | null };
  now: { reason: string | null; explanation: string | null; found: Json };
}

export interface SymbolicationReport {
  event_id: string | null;
  platform: string | null;
  artifact_set_id: string | null;
  symbolication_status: string | null;
  summary: string;
  frames: Record<string, number>;
  lookups: SymbolicationLookup[];
  reprocess?: { queued: boolean; waiting_on: string[] } | null;
}

// ---- triage -------------------------------------------------------------------------------

export interface TriageState {
  enabled: boolean;
  available: boolean;
  result: { summary?: string; [k: string]: Json | undefined } | null;
}

// ---- flows --------------------------------------------------------------------------------

export interface FlowCounts {
  started: number;
  completed: number;
  failed: number;
  cancelled: number;
  abandoned: number;
  settled: number;
  open?: number;
  implied_starts?: number;
  late_results?: number;
}

export interface FlowRates {
  completion: number | null;
  failure: number | null;
  abandonment: number | null;
  cancellation: number | null;
}

export interface FlowDuration {
  p50: number | null;
  p75: number | null;
  p95: number | null;
  samples: number;
}

export interface FlowSignal {
  signal: string;
  state: string;
  release: string | null;
  environment: string | null;
  platform: string | null;
  issue_id: string | null;
  short_id: number | null;
  title: string | null;
  opened_at: string | null;
}

export interface FlowSummary {
  flow: string;
  critical: boolean;
  health: 'healthy' | 'regressed' | 'no_data' | string;
  runs: FlowCounts;
  sessions: FlowCounts;
  rates: FlowRates;
  duration_ms: FlowDuration | null;
  failed_codes: Record<string, number>;
  open_signals: FlowSignal[];
  first_seen_at: string | null;
  last_seen_at: string | null;
  timeout: FlowTimeout | null;
}

/** Why a run of the flow counts as abandoned when it does (docs/adr/0030). */
export interface FlowTimeout {
  seconds: number;
  source: string;
  setting_seconds: number | null;
  derived_seconds: number | null;
  /** One sentence for a person: the value, where it comes from and why (absent from older servers). */
  explanation?: string;
}

/** One release scope in one word (docs/adr/0030). */
export interface ReleaseHealth {
  state: 'regressed' | 'incident' | 'telemetry_loss' | 'low_traffic' | 'no_baseline' | 'healthy' | 'pending' | string;
  reasons: string[];
  summary: string;
  counts?: Record<string, number>;
  telemetry?: { sdk_dropped: number; ingest_refused: number; lost_share: number | null };
}

export interface FlowList {
  flows: FlowSummary[];
  open_signals: FlowSignal[];
  window: { from: string; to: string };
  untracked?: { events: number; flow_limit: number };
}

export interface FlowRun {
  operation_id: string;
  outcome: string;
  error_code: string | null;
  release: string | null;
  platform: string | null;
  environment: string | null;
  session_id: string | null;
  started_at: string | null;
  finished_at: string | null;
  deadline_at: string | null;
  duration_ms: number | null;
  steps: number;
  stopped_at: { at: string | null; step: string | null } | null;
  linked_errors: Array<{ event_id?: string; issue_id?: string; short_id?: number; title?: string; [k: string]: Json | undefined }>;
  session_errors_not_attributed: number;
  start_event_seen: boolean;
  late_result: boolean;
}

export interface FlowReleaseRow {
  release: string | null;
  runs: FlowCounts;
  rates: FlowRates;
  duration_ms: FlowDuration | null;
  failed_codes?: Record<string, number>;
}

export interface FlowDetail {
  flow: string;
  critical: boolean;
  totals: { runs: FlowCounts; rates: FlowRates; duration_ms: FlowDuration | null; failed_codes: Record<string, number> };
  by_release: FlowReleaseRow[];
  series: { bucket_hours: number; points: Array<{ at: string; runs: FlowCounts; rates: FlowRates }> };
  stuck: { outcomes: string[]; runs_examined: number; sample: FlowRun[] };
  open_signals: FlowSignal[];
  timeout: FlowSummary['timeout'];
  window: { from: string; to: string };
}

// ---- releases -----------------------------------------------------------------------------

export interface ReleaseAdoption {
  share: number | null;
  stage: string;
  basis: string;
  release: number;
  all_releases: number;
  window_hours: number;
}

export interface ReleaseRegressionCounts {
  introduced: number;
  escalated: number;
  regressed: number;
  first_seen_unconfirmed: number;
  present_before: number;
  not_evaluated: number;
}

export interface ReleaseVerdictIssue {
  issue_id: string;
  short_id: number;
  title: string;
  state: string;
  level: string | null;
  verdict: string;
  occurrences: number;
  sessions_affected: number;
  culprit?: string | null;
  evidence?: { target?: { affected: number; exposure: number }; baseline?: { affected: number; exposure: number; release: string | null } | null; p_value?: number | null } | null;
}

export interface ReleaseScope {
  environment: string | null;
  platform: string | null;
  baseline_release: string | null;
  adoption: ReleaseAdoption | null;
  basis: string;
  observation_open?: boolean;
  evaluation_pending?: boolean;
  introduced: ReleaseVerdictIssue[];
  escalated: ReleaseVerdictIssue[];
  regressed: ReleaseVerdictIssue[];
  first_seen_unconfirmed: ReleaseVerdictIssue[];
  status?: string;
  health?: ReleaseHealth;
}

export interface ReleaseRegressions {
  release: string;
  first_seen_at: string | null;
  scopes: ReleaseScope[];
  impact?: Impact | null;
}

export interface ReleaseCommits {
  release: string;
  recorded: boolean;
  head_sha: string | null;
  base_sha: string | null;
  range: { complete: boolean; reason: string | null } | null;
  commits: number;
  commit_list: CommitRef[];
  owner_rules: Array<{ pattern: string; owners: string[]; line: number }>;
  owners: { source: string | null; rules: number; truncated: boolean } | null;
  path_prefix: string | null;
  uploaded_at?: string | null;
}

export interface FlowComparison {
  key: string;
  signal: string;
  status: string;
  regressed: boolean;
  kind?: string;
  /** With `status: judged`: the result (`worse`, `not_worse`, …). */
  finding?: string;
}

export interface ReleaseFlowImpactScope {
  environment: string | null;
  platform: string | null;
  adoption: ReleaseAdoption | null;
  flows: Array<{ after: { runs: FlowCounts; rates: FlowRates } | null; before: { runs: FlowCounts; rates: FlowRates; release?: string | null } | null; comparisons: Record<string, FlowComparison | null> }>;
}

export interface ReleaseFlowImpact {
  release: string;
  scopes: ReleaseFlowImpactScope[];
}

// ---- intake: quotas, drops, diagnosis ------------------------------------------------------

/** Flood caps per UTC hour (docs/adr/0034 §1); absent fields take the defaults. */
export interface FloodCaps {
  new_issues_per_hour: number;
  alerts_per_hour: number;
  subject_new_issues_per_hour: number;
  subject_alerts_per_hour: number;
}

export interface IngestSettingsValue {
  max_events_per_minute?: number | null;
  max_errors_per_minute?: number | null;
  max_per_kind_per_minute?: Record<string, number>;
  sample_rates?: Record<string, number>;
  flood?: Partial<FloodCaps>;
  /** Artifact storage quota (docs/adr/0034 §3). */
  artifact_storage?: { quota_bytes?: number; protect_active_days?: number };
  /** The project event budget (docs/adr/0041), set on the Noise and budget page; kept when the limits here are saved. */
  event_budget?: { period: string; max_events: number } | null;
}

export interface ArtifactStorageUsage {
  used_bytes: number;
  files: number;
  builds: number;
  evicted_builds: number;
  last_eviction_at: string | null;
  undeduplicated_bytes: number;
}

export interface ArtifactEviction {
  artifact_set_id: string;
  platform: string;
  release: string | null;
  created_at: string;
  evicted_at: string;
  reason: string;
  freed_bytes: number | null;
}

export interface IngestSettings {
  settings: IngestSettingsValue;
  unlimited: boolean;
  limitable_kinds: string[];
  samplable_kinds: string[];
  never_dropped: string[];
  applies_within_seconds: number;
  server: { burst: number; events_per_second: number };
  flood_caps?: FloodCaps;
  flood_defaults?: FloodCaps;
  artifact_quota?: { quota_bytes: number; protect_active_days: number };
  artifact_storage?: { usage: ArtifactStorageUsage; quota_bytes: number; used_share: number; recent_evictions: ArtifactEviction[] };
}

/** One UTC hour as the flood caps counted it (`GET …/stats/flood`). */
export interface FloodWindow {
  window_start: string;
  window_end: string;
  new_issues: number;
  alerts: number;
  alerts_held: number;
  issues_tripped_at: string | null;
  issue_cap: number | null;
  alerts_tripped_at: string | null;
  alert_cap: number | null;
  flood_alert_at: string | null;
  flood_alert: { cap: string; limit: number; what: string; subject: string | null; top_subject: string | null } | null;
  events_held: number;
  held_fingerprints: Array<{ fingerprint: string; events: number; sample_event_id: string }>;
  subjects: Array<{ subject_id: string; new_issues: number; alerts: number; alerts_held: number; events_held: number; issues_tripped_at: string | null; alerts_tripped_at: string | null }>;
}

export interface FloodStats {
  caps: FloodCaps;
  windows: FloodWindow[];
}

export interface IngestDrops {
  total: number;
  by_reason: Record<string, number>;
  by_kind: Array<{ kind: string; reason: string; count: number }>;
  series: Array<{ bucket: string; count: number }>;
  last_drop_at: string | null;
}

export interface DiagnosisCheck {
  id: string;
  title: string;
  status: 'pass' | 'warn' | 'fail' | 'unknown' | string;
  summary: string;
  cause?: string | null;
  fix?: string | null;
  evidence?: Json;
}

export interface Diagnosis {
  checks: DiagnosisCheck[];
  verdict: { status: string; summary: string; failed: string[]; warnings: string[]; unknown: string[] };
  scope: { from: string; to: string };
}

// ---- processing (the project's jobs) ---------------------------------------------------------

export interface ProjectAlarm {
  check: string;
  level: 'ok' | 'warn' | 'alarm';
  summary: string;
  fix?: string;
  value: number | null;
  threshold: number | null;
}

export interface ProjectAlarms {
  at: string;
  status: 'ok' | 'warn' | 'alarm';
  window_minutes: number;
  alarms: ProjectAlarm[];
}

export interface JobTiming {
  count: number;
  p50_ms: number | null;
  p95_ms: number | null;
  max_ms: number | null;
}

export interface JobMetricRow {
  lane: string;
  kind: string;
  started: number;
  completed: number;
  failed: number;
  dead: number;
  timed_out: number;
  panicked: number;
  lease_expired: number;
  lease_lost: number;
  wait: JobTiming;
  run: JobTiming;
}

export interface JobMetrics {
  from: string;
  to: string;
  lanes: JobMetricRow[];
  kinds: JobMetricRow[];
}

export interface DeadJob {
  id: number;
  kind: string;
  lane?: string;
  attempts: number;
  last_error: string | null;
  dead_at: string | null;
  created_at?: string | null;
}

export interface AlertTestResult {
  delivery_id: string;
  state: string;
}

// ---- reproduction (docs/adr/0040) ---------------------------------------------------------------

export type ReproStatus = 'reproduced' | 'failed_differently' | 'passed' | 'blocked' | 'not_run';

export interface ReproRun {
  id: string;
  issue_id: string;
  state: 'queued' | 'done';
  purpose: 'reproduce' | 'verify_fix';
  status: Exclude<ReproStatus, 'not_run'> | null;
  base_url: string | null;
  build: { release?: string | null; artifact_set_id?: string | null; commit?: string | null };
  test_sha256: string | null;
  fix_attempt_id: string | null;
  evidence: { verdict?: { why?: string; reason?: string }; path?: { followed?: boolean } } | null;
  outcome: { blocked?: { reason?: string | null; step?: number | null; detail?: string | null } | null } | null;
  requested_by: string | null;
  reported_by: string | null;
  created_at: string;
  finished_at: string | null;
}

export interface ReproRuns {
  reproduction: { status: ReproStatus; statement: string; why?: string | null; base_url?: string | null; last_reproduced?: { at: string | null } };
  fix_check: { status: 'passes_on_fixed_build' | 'still_reproduces' | 'inconclusive' } | null;
  runs: ReproRun[];
  runner?: { allowed_base_urls: string[] };
}

export interface ReproTests {
  manifest: {
    status: 'generated' | 'not_generated';
    reason?: string;
    interactions_recorded?: number;
    fixtures_needed?: { what: string; supply: string }[];
    values_withheld?: { step: number; kind?: string | null; length?: string | null; supply: string }[];
    faults_staged?: { step: number; request: string }[];
  };
  files: { path: string; role: string; text: string }[];
  test_sha256: string | null;
}
