// Types of the Argus query API, hand-written from the server sources:
//   crates/server/src/query.rs            (routes, envelope, coverage/warnings)
//   crates/server/src/session.rs          (auth)
//   crates/storage-postgres/src/query.rs  (row shapes built in SQL)
//   crates/domain/src/derived.rs          (symbolicated model)
//   docs/protocol/wire-v1.md              (raw event payload)
//
// Every string that originates in an application (messages, attributes, stacks, names) is
// untrusted. These types never promise more than the server does: fields that SQL can leave
// NULL are nullable here, and fields removed by `jsonb_strip_nulls` are optional.

export type Json = null | boolean | number | string | Json[] | { [key: string]: Json };

export interface Envelope<T, C = Record<string, Json>> {
  schema_version: number;
  data: T;
  evidence_refs: string[];
  coverage: C;
  truncated: boolean;
  next_cursor: string | null;
  warnings: string[];
}

export interface ApiErrorBody {
  error: { code: string; message: string; detail?: Json };
}

// ---- auth -------------------------------------------------------------------------------

export interface Project {
  id: string;
  slug: string;
  name: string;
}

export interface LoginResponse {
  email: string;
  csrf_token: string;
}

export type Me =
  | { kind: 'user'; email: string; csrf_token: string; can_write?: boolean; projects: Project[] }
  | { kind: 'key'; key_kind: string; can_write?: boolean; projects: Project[] };

// ---- shared enums -----------------------------------------------------------------------

export type IssueState = 'new' | 'acknowledged' | 'resolved' | 'regressed';
export type Platform = 'ios' | 'android' | 'web' | 'node';
export type Level = 'debug' | 'info' | 'warning' | 'error' | 'fatal';
export type EventKind = 'error' | 'crash' | 'domain' | 'network' | 'navigation' | 'lifecycle' | 'session' | 'span' | 'health';
export type Outcome = 'ok' | 'error' | 'cancelled' | 'timeout';

export type SymbolicationStatus =
  | 'pending'
  | 'not_applicable'
  | 'symbolicated'
  | 'partial'
  | 'missing_artifact'
  | 'invalid_artifact'
  | 'unsupported'
  | 'premapped'
  | 'failed';

export type FrameStatus = 'symbolicated' | 'missing_artifact' | 'invalid_artifact' | 'unmapped' | 'not_applicable';

// ---- issues -----------------------------------------------------------------------------

export interface Issue {
  id: string;
  short_id: number;
  title: string;
  culprit: string | null;
  error_type: string | null;
  level: string | null;
  platform: string | null;
  state: IssueState;
  provisional: boolean;
  occurrence_count: number;
  first_seen_at: string;
  last_seen_at: string;
  first_occurred_at: string | null;
  last_occurred_at: string | null;
  first_release: string | null;
  last_release: string | null;
  resolved_at: string | null;
  resolved_in_release: string | null;
  merged_into: string | null;
  sessions_affected: number;
  subjects_affected: number;
  /** Stored by the worker where its facts change (docs/adr/0037). Older servers omit it. */
  priority?: IssuePriority | null;
  /** Alerts paused (docs/adr/0041); `null` when not muted. Older servers omit it. */
  mute?: import('./noise').Mute | null;
  /** Only the first N events per hour kept whole (docs/adr/0041). Older servers omit it. */
  sampling?: { keep_per_hour: number } | null;
}

// ---- priority (docs/adr/0037) -------------------------------------------------------------

export type PriorityLevel = 'urgent' | 'high' | 'medium' | 'low';

/** One reason, as data: a stable `code`, a sentence for people, the numbers behind it. */
export interface PriorityReason {
  code: string;
  text: string;
  value: Json;
}

export interface PriorityFacts {
  kind?: string | null;
  users?: number | null;
  basis?: string | null;
  breaks_flow?: boolean;
  breaks_critical_flow?: boolean;
  /** The newest release it is new (introduced / escalated) in, or null. */
  new_in_release?: string | null;
  regressed?: boolean;
  has_suspect?: boolean;
  suspect_owner?: Json;
  evidence_limit?: string | null;
  has_triage?: boolean;
  fix_attempts?: number;
  growth?: string | null;
  uncertain?: boolean;
}

export interface IssuePriority {
  /** null: no priority (resolved, or not assessed yet). */
  level: PriorityLevel | null;
  summary: string | null;
  reasons: PriorityReason[];
  since: string | null;
  assessed_at: string | null;
  rule_version: number | null;
  /** Newer facts wait for the next assessment. */
  pending: boolean;
  facts: PriorityFacts;
}

/** `GET …/priorities`: the "today" header of the issue list. */
export interface PrioritySummary {
  counts: Record<PriorityLevel | 'not_assessed', number>;
  since: string;
  urgent_since: number;
  new_high_since: number;
  regressed: number;
  regressed_since: number;
  assessment: { last_assessed_at: string | null; ran_at: string | null; swept_at: string | null; queued_at: string | null; last_run: Json };
  rules: Json;
}

export interface IssueFingerprint {
  fingerprint: string;
  grouping_version: number;
  provisional: boolean;
  /** Human readable grouping inputs, e.g. `type:TypeError`, `frame:submitOffer@OfferForm.tsx`. */
  components: string[] | null;
}

/** An issue on the other side of a grouping-version split (docs/adr/0035). */
export interface GroupingLink {
  id: string;
  short_id: number;
  title: string;
  state: IssueState;
  grouping_version: number;
}

export interface IssueReleaseCount {
  release: string | null;
  count: number;
  first: string;
  last: string;
}

export interface IssueDetail extends Issue {
  fingerprints: IssueFingerprint[];
  releases: IssueReleaseCount[];
  environments: string[];
  sample_event_ids: string[];
  symbolication: Partial<Record<SymbolicationStatus, number>>;
  /** The grouping version the issue was created with (docs/adr/0035). */
  grouping_version?: number;
  /** The older-version issue this one was split from, if it was. */
  predecessor?: GroupingLink | null;
  /** Issues split from this one under a newer grouping version. */
  successors?: GroupingLink[];
  /** Server versions with G15 data on the detail; the investigation screen also loads them on their own. */
  fix_attempts?: Json[];
  fix_verification?: Json | null;
  /** The latest stored triage result in short, or null (docs/adr/0008). */
  triage?: TriageSummary | null;
}

export interface TriageSummary {
  run_id?: string;
  outcome?: string | null;
  status?: string | null;
  generated_at?: string | null;
  model?: string | null;
  hypotheses?: number;
  top_hypothesis?: { statement?: string; confidence?: string | number | null; supporting_evidence?: Json } | null;
  no_hypothesis_reason?: string | null;
}

export interface IssueOccurrence {
  event_id: string;
  occurred_at: string;
  received_at: string;
  release: string | null;
  environment: string | null;
  session_id: string | null;
  subject_id: string | null;
  symbolication_status: SymbolicationStatus | null;
  title: string;
}

export interface IssuePatchResult {
  id: string;
  state: IssueState;
  previous_state: IssueState;
}

export interface IssueListParams {
  state?: IssueState;
  release?: string;
  from?: string;
  to?: string;
  q?: string;
  cursor?: string;
  limit?: number;
  /** `priority` (default) or `last_seen`. */
  order?: 'priority' | 'last_seen';
  /** Comma-separated levels, e.g. `urgent,high`. */
  priority?: string;
  new_in_release?: boolean;
  regressed?: boolean;
  breaks_flow?: boolean;
  platform?: string;
  has_suspect?: boolean;
  has_triage?: boolean;
  no_fix_attempt?: boolean;
  /** Muted issues: listed with the others (`include`, the default), left out, or alone (docs/adr/0041). */
  muted?: 'include' | 'exclude' | 'only';
}

// ---- raw wire event (docs/protocol/wire-v1.md) --------------------------------------------

export interface RawFrame {
  function?: string;
  module?: string;
  file?: string;
  line?: number;
  column?: number;
  debug_id?: string;
  in_app?: boolean;
  instruction_addr?: string;
  image_addr?: string;
  image_uuid?: string;
  symbol_addr?: string;
  package?: string;
}

export interface RawExceptionValue {
  type?: string;
  message?: string;
  stack?: { format?: string; premapped?: boolean; frames?: RawFrame[]; raw?: string };
}

export interface RawException {
  handled?: boolean;
  fatal?: boolean;
  mechanism?: string;
  capture_id?: string;
  values?: RawExceptionValue[];
  component_stack?: string;
  debug_images?: Array<{ type?: string; uuid?: string; build_id?: string; arch?: string; image_addr?: string; image_size?: number; name?: string }>;
}

export interface CrashContext {
  context_revision?: number;
  context_persisted_at?: string;
  identity_epoch?: number;
  collector_report_id?: string;
  installation_id?: string;
  uncertain?: boolean;
}

export interface DeviceInfo {
  os?: string;
  os_version?: string;
  model?: string;
  arch?: string;
  api_level?: number;
}

export interface AppInfo {
  version?: string;
  build?: string;
  runtime_version?: string;
  update_id?: string;
  is_embedded?: boolean;
}

export interface SpanInfo {
  kind?: 'server' | 'client' | 'internal' | 'producer' | 'consumer' | string;
  start?: string;
  status?: 'ok' | 'error' | 'unset' | string;
  links?: Array<{ trace_id: string; span_id: string }>;
}

/** The stored payload. Unknown fields are possible (forward compatibility), all fields optional. */
export interface RawEvent {
  event_id?: string;
  kind?: string;
  name?: string;
  occurred_at?: string;
  sequence?: number;
  session_id?: string;
  runtime_id?: string;
  process_run_id?: string;
  operation_id?: string;
  subject_id?: string;
  trace_id?: string;
  span_id?: string;
  parent_span_id?: string;
  request_id?: string;
  release?: string;
  dist?: string;
  environment?: string;
  platform?: string;
  artifact_set_id?: string;
  level?: string;
  duration_ms?: number;
  outcome?: string;
  error_code?: string;
  device?: DeviceInfo;
  app?: AppInfo;
  attributes?: Record<string, Json>;
  exception?: RawException;
  report?: { format?: string; version?: string; payload?: Json; payload_b64?: string };
  crash_context?: CrashContext;
  span?: SpanInfo;
}

// ---- derived (crates/domain/src/derived.rs) ------------------------------------------------

export interface SourceContext {
  pre: string[];
  line: string;
  post: string[];
}

export interface DerivedFrame {
  function?: string;
  module?: string;
  file?: string;
  line?: number;
  column?: number;
  in_app: boolean;
  status: FrameStatus;
  /** Synthesized from inlining information; shares `raw` with its parent frame. */
  inlined?: boolean;
  /** SHA-256 of the artifact that produced this frame. */
  artifact?: string;
  context?: SourceContext;
  raw: RawFrame;
}

export interface DerivedException {
  type?: string;
  message?: string;
  frames: DerivedFrame[];
}

export interface ArtifactRef {
  kind: string;
  /** `set:<artifact_set_id>:<file>` / `debug_id:<id>` / `proguard:<set>` */
  request: string;
  resolution: 'resolved' | 'missing' | 'not_ready' | 'invalid' | string;
  sha256?: string;
  detail?: string;
}

export interface CrashInfo {
  signal?: string;
  code?: string;
  address?: string;
  thread?: string;
  /** `crash` when proven; `observation` for exit records that are not provably crashes. */
  classification: 'crash' | 'observation' | string;
  exit_reason?: string;
}

export interface Derived {
  derived_version: number;
  processor_version: number;
  status: SymbolicationStatus;
  detail?: string;
  exceptions: DerivedException[];
  artifacts: ArtifactRef[];
  crash?: CrashInfo;
  waiting_on: string[];
}

export interface EventDetail {
  event_id: string;
  kind: EventKind | string | null;
  name: string | null;
  received_at: string | null;
  occurred_at: string | null;
  session_id: string | null;
  trace_id: string | null;
  release: string | null;
  environment: string | null;
  platform: string | null;
  artifact_set_id: string | null;
  raw: RawEvent | null;
  raw_state: 'stored' | 'timeline_expired';
  derived: Derived | null;
  derived_version: number | null;
  symbolication_status: SymbolicationStatus;
  issue_id: string | null;
  fingerprint: string | null;
  provisional: boolean | null;
  processed: boolean;
}

/**
 * `limits` of a coverage answer (schema `argus.limits` v1, docs/adr/0029): the limit of any
 * conclusion drawn from the evidence. The server words it; the dashboard shows it unchanged, so
 * the panel, the API, MCP and the handoff never disagree.
 */
export interface EvidenceLimits {
  schema: 'argus.limits';
  schema_version: number;
  level: 'high' | 'medium' | 'low';
  /** True only when no gap caps the level and every dimension was assessed. */
  known_complete: boolean;
  statement: string;
  lowered_by: { dimension: string; code: string; caps_score_at: string; message: string }[];
  not_assessed: { dimension: string; summary: string }[];
  /** Notes that say evidence existed and is not stored (retention, eviction, deletion). */
  evidence_gone: { dimension: string; code: string; caps_score_at: string; message: string }[];
  rule: string;
}

export interface EventCoverage {
  processed?: boolean;
  symbolication_status?: SymbolicationStatus;
  [key: string]: Json | undefined;
}

// ---- sessions & timeline ------------------------------------------------------------------

export interface SessionSummary {
  session_id: string;
  started_at: string;
  last_seen_at: string;
  platform: string | null;
  release: string | null;
  environment: string | null;
  /** Unverified client claim. */
  subject_id: string | null;
  event_count: number;
  error_count: number;
  crashed: boolean;
  sdk_dropped: number;
  max_sequence: number | null;
}

/** `TIMELINE_EVENT_JSON`: nulls are stripped, so everything but the id/kind/time is optional. */
export interface TimelineEvent {
  event_id: string;
  kind: EventKind | string;
  name?: string;
  level?: string;
  occurred_at: string;
  received_at?: string;
  sequence?: number;
  runtime_id?: string;
  operation_id?: string;
  trace_id?: string;
  span_id?: string;
  parent_span_id?: string;
  request_id?: string;
  duration_ms?: number;
  outcome?: Outcome | string;
  error_code?: string;
  release?: string;
  platform?: string;
  attributes?: Record<string, Json>;
  span?: SpanInfo;
  exception?: { type?: string; message?: string; handled?: boolean; mechanism?: string };
  /** Present (possibly null) on trace and operation events only. */
  session_id?: string | null;
}

export interface SessionTimeline {
  session: SessionSummary | null;
  events: TimelineEvent[];
}

export interface TimelineCoverage {
  returned?: number;
  events_received?: number;
  sdk_reported_dropped?: number;
  max_sequence?: number | null;
  timeline_retention_days?: number;
  /** `"missing"` when no summary row exists yet. */
  session_summary?: string;
  [key: string]: Json | undefined;
}

// ---- traces & operations ------------------------------------------------------------------

export interface TraceSpan extends TimelineEvent {
  missing_parent?: boolean;
  events: TimelineEvent[];
  children: TraceSpan[];
}

export interface TraceData {
  spans: TraceSpan[];
  unattached_events: TimelineEvent[];
}

export interface TraceCoverage {
  events?: number;
  spans?: number;
  missing_parents?: number;
  platforms?: string[];
  [key: string]: Json | undefined;
}

export interface OperationData {
  operation_id: string;
  events: TimelineEvent[];
}

// ---- releases -----------------------------------------------------------------------------

export interface Release {
  release: string;
  first_seen_at: string;
  last_seen_at: string;
  sessions: number;
  crashed_sessions: number;
  error_occurrences: number;
  /** Per platform + environment: the regression check's status and counts (ADR 0007). */
  regressions?: Array<{ platform: string | null; environment: string | null; status: string; baseline_release: string | null; counts: Record<string, number> }>;
  /** Per platform + environment: adoption and performance signals (ADR 0013). */
  signals?: Array<{ platform: string | null; environment: string | null; regressed: number; adoption: import('./investigation').ReleaseAdoption | null }>;
  /** Per platform + environment: release health in one word (docs/adr/0030). */
  health?: Array<{ platform: string | null; environment: string | null; health: import('./investigation').ReleaseHealth }>;
}

export type CompareClass = 'new_in_target' | 'only_in_target' | 'only_in_base' | 'regressed' | 'in_both';

export interface CompareSide {
  release: string;
  sessions: number;
  crashed_sessions: number;
  first_seen_at: string | null;
}

export interface CompareIssue {
  issue_id: string;
  short_id: number;
  title: string;
  culprit: string | null;
  state: IssueState;
  provisional: boolean;
  base_count: number;
  target_count: number;
  base_sessions: number;
  target_sessions: number;
  classification: CompareClass;
}

export interface ReleaseComparison {
  base: CompareSide;
  target: CompareSide;
  issues: CompareIssue[];
  issue_groups_total: number;
}

// ---- artifacts ----------------------------------------------------------------------------

export interface ArtifactFile {
  name: string;
  kind: string;
  bundle_name?: string | null;
  sha256?: string;
  size?: number;
  debug_id?: string | null;
  state: 'missing' | 'uploaded' | 'invalid' | string;
  detail?: string | null;
  debug_ids?: Array<{ debug_id: string; arch: string | null }>;
}

/** A registered set, or `{artifact_set_id, status: "missing", files: []}` when never registered. */
export interface ArtifactSet {
  artifact_set_id: string;
  status: 'pending' | 'ready' | 'invalid' | 'missing' | string;
  platform?: string;
  release?: string | null;
  dist?: string | null;
  runtime_version?: string | null;
  update_id?: string | null;
  is_embedded?: boolean | null;
  git_sha?: string | null;
  parent_artifact_set_id?: string | null;
  created_at?: string;
  ready_at?: string | null;
  files: ArtifactFile[];
}

// ---- health & stats -----------------------------------------------------------------------

export interface SdkHealthReport {
  platform: string | null;
  release: string | null;
  occurred_at: string;
  runtime_id: string | null;
  attributes: Record<string, Json> | null;
}

export interface SdkHealth {
  sdk: {
    since: string;
    runtimes_reporting: number;
    by_platform: Array<{ platform: string | null; runtimes: number; queue_depth_max: number | null; last_report_at: string }>;
    drops_by_reason: Record<string, number>;
    sessions: { total: number; with_drops: number; crashed: number; sdk_dropped: number };
    symbolication: Partial<Record<SymbolicationStatus, number>>;
    recent_reports: SdkHealthReport[];
  };
  server: {
    jobs_queued: number;
    jobs_running: number;
    jobs_dead: number;
    oldest_queued_age_seconds: number | null;
    ingest_backpressure: boolean;
  };
}

export interface ErrorBucket {
  hour: string;
  count: number;
}

export interface SubjectDeletion {
  request_id: string;
  state: string;
}

// ---- web vitals (GET stats/web-vitals) --------------------------------------------------

export type VitalName = 'lcp' | 'cls' | 'inp' | 'ttfb' | 'fcp';
export type VitalRating = 'good' | 'needs-improvement' | 'poor';

export interface VitalStat {
  /** 75th percentile: milliseconds, except `cls` which is a unitless score. */
  p75: number;
  samples: number;
  /** Rated by the server against the standard thresholds; absent if it could not be rated. */
  rating?: VitalRating;
}

export interface WebVitalsRoute {
  /** `(unknown)` when the SDK sent no route label. */
  route: string;
  page_views: number;
  /** A metric no page view on the route carried is absent. */
  metrics: Partial<Record<VitalName, VitalStat>>;
}

export interface WebVitalsCoverage {
  from?: string;
  to?: string;
  percentile?: number;
  time_basis?: string;
  units?: Record<string, string>;
  source?: string;
}

// ---- monitors (scheduled jobs) ----------------------------------------------------------

/** `disabled` replaces the stored status while the monitor is switched off. */
export type MonitorState = 'pending' | 'ok' | 'missed' | 'timed_out' | 'failed' | 'disabled';

export interface MonitorSchedule {
  cron?: string;
  timezone?: string;
  every_seconds?: number;
  grace_seconds: number;
  max_runtime_seconds: number;
}

export interface MonitorCheckIn {
  /** Client clock. */
  at: string;
  status: 'in_progress' | 'ok' | 'error' | string;
  duration_ms: number | null;
  environment: string | null;
}

export interface Monitor {
  id: string;
  slug: string;
  schedule: MonitorSchedule;
  enabled: boolean;
  state: MonitorState;
  state_changed_at: string | null;
  next_expected_at: string | null;
  in_progress_since: string | null;
  last_check_in: MonitorCheckIn | null;
  issue_id: string | null;
  created_by: string | null;
  created_at: string;
}

/** Body of `POST monitors`: the schedule object is the one SDKs send with a check-in. */
export interface MonitorInput {
  slug: string;
  schedule: { cron?: string; timezone?: string; every_seconds?: number; grace_seconds?: number; max_runtime_seconds?: number };
  enabled?: boolean;
}

export interface MonitorUpsert {
  created: boolean;
  monitor: Monitor | null;
}

// ---- alert rules ------------------------------------------------------------------------

export type AlertChannel = 'webhook' | 'slack' | 'email';
/** `monitoring_unproven`: a release live with traffic whose monitoring is not proven (docs/adr/0038). */
export type AlertTrigger = 'new_issue' | 'regression' | 'monitor' | 'dependency' | 'priority' | 'monitoring_unproven';
export type DependencySystem = 'postgresql' | 'redis' | 'http';
export type AlertDeliveryState = 'pending' | 'sent' | 'retry' | 'dead';

export interface AlertRule {
  id: string;
  name: string;
  trigger: AlertTrigger;
  environment: string | null;
  min_level: string;
  cooldown_secs: number;
  enabled: boolean;
  created_by: string | null;
  created_at: string;
  channel: AlertChannel;
  /** Host of the webhook / Slack URL. The URL itself is never returned. */
  webhook_host: string | null;
  /** Masked recipients (`d***@example.com`). */
  email_to: string[] | null;
  /** Delivery count per state. */
  deliveries: Partial<Record<AlertDeliveryState, number>>;
  /** Also send a message when a monitor incident or a dependency breach ends. Older servers omit it. */
  notify_recovery?: boolean;
  /** Only issues at or above this priority (docs/adr/0037); null: any. Older servers omit it. */
  min_priority?: PriorityLevel | null;
  /** Dependency thresholds. `null` on rules of every other trigger; older servers omit them. */
  dep_error_rate?: number | null;
  dep_p95_ms?: number | null;
  dep_min_calls?: number | null;
  dep_window_secs?: number | null;
  dep_system?: DependencySystem | null;
  /** Digest / quiet hours (docs/adr/0041). Older servers omit it. */
  delivery?: import('./noise').Delivery | null;
}

export interface AlertRuleInput {
  name: string;
  trigger: AlertTrigger;
  channel: AlertChannel;
  webhook_url?: string;
  email_to?: string[];
  environment?: string;
  min_level?: string;
  /** Only issues at or above this priority. */
  min_priority?: PriorityLevel;
  cooldown_secs?: number;
  /** Only for `monitor` and `dependency` rules. */
  notify_recovery?: boolean;
  /** Only for `dependency` rules; at least one of `dep_error_rate` / `dep_p95_ms`. A fraction, 0 < x <= 1. */
  dep_error_rate?: number;
  /** 0 < x <= 600000. */
  dep_p95_ms?: number;
  /** 1..1000000, server default 20. */
  dep_min_calls?: number;
  /** 300..3600, a multiple of 300, server default 600. */
  dep_window_secs?: number;
  /** `null` / absent: every system. */
  dep_system?: DependencySystem | null;
}

export interface AlertRuleCreated {
  id: string;
  channel: AlertChannel;
  /** Only for `webhook` rules, and only in this one response. */
  signing_secret?: string;
}

export interface AlertDelivery {
  id: string;
  issue_id: string | null;
  trigger: string;
  state: AlertDeliveryState;
  attempts: number;
  response_status: number | null;
  last_error: string | null;
  created_at: string;
  sent_at: string | null;
}

// ---- dependencies (outgoing calls: databases, caches, HTTP) -----------------------------

export type DependencyWindowName = '1h' | '24h' | '7d';

export interface DependencyWindow {
  name: DependencyWindowName | string;
  from: string;
  to: string;
  /** `five_minute_windows` for 1h / 24h, `daily_rollups` for 7d. */
  source: 'five_minute_windows' | 'daily_rollups' | string;
  bucket_secs: number;
}

export interface DependencyFiringRule {
  rule_id: string;
  name: string;
  since: string | null;
}

export interface DependencyAlertIssue {
  id: string;
  short_id: number;
  /** Only on the detail response. Untrusted text. */
  title?: string;
  state: string;
}

/**
 * One outgoing call shape. `operation`, `target` and `shape` are captured application text:
 * untrusted, rendered as text only.
 */
export interface DependencyIdentity {
  ref: string;
  fingerprint: string;
  system: DependencySystem | string;
  operation: string | null;
  target: string | null;
  /** `null` when the SDK withheld it or it is unknown. */
  shape: string | null;
}

export interface DependencyRow extends DependencyIdentity {
  calls: number;
  errors: number;
  /** `null` when `calls` is 0. */
  error_rate: number | null;
  p50_ms: number | null;
  p95_ms: number | null;
  firing: boolean;
  firing_rules: DependencyFiringRule[];
  alert_issue: DependencyAlertIssue | null;
  /** Issues whose occurrences had this call on the causal path. */
  issues: number;
}

export interface DependencyList {
  window: DependencyWindow;
  environment: string | null;
  environment_applied: boolean;
  /** Firing first, then errors desc, then calls desc. */
  dependencies: DependencyRow[];
  note?: string;
}

export interface DependencyListCoverage {
  fingerprints?: number;
  capped?: boolean;
}

export interface DependencyTotals {
  calls: number;
  errors: number;
  error_rate: number | null;
  p50_ms: number | null;
  p95_ms: number | null;
}

/** Only buckets that have data are sent (sparse), oldest first. */
export interface DependencyBucket {
  at: string;
  calls: number;
  errors: number;
  error_rate: number | null;
  p95_ms: number | null;
}

export interface DependencyReleaseBaseline {
  release: string | null;
  calls: number;
  errors: number;
  error_rate: number | null;
  p50_ms: number | null;
  p95_ms: number | null;
  last_day: string | null;
}

export interface DependencyBaseline {
  calls: number;
  errors: number;
  error_rate: number | null;
  p50_ms: number | null;
  p95_ms: number | null;
  window_days: number;
  source: string;
  by_release: DependencyReleaseBaseline[];
}

export interface DependencyAlertState {
  rule_id: string;
  rule_name: string;
  state: 'firing' | 'ok' | string;
  since: string | null;
  evaluated_at: string | null;
  calls: number | null;
  errors: number | null;
  error_rate: number | null;
  p95_ms: number | null;
}

export interface DependencyIssue {
  id: string;
  short_id: number;
  title: string;
  state: string;
  occurrences: number;
}

export interface DependencyDetail extends DependencyIdentity {
  window: DependencyWindow;
  environment: string | null;
  environment_applied: boolean;
  totals: DependencyTotals;
  series: DependencyBucket[];
  baseline: DependencyBaseline | null;
  alerts: DependencyAlertState[];
  alert_issue: DependencyAlertIssue | null;
  issues: DependencyIssue[];
  cannot_conclude: string[];
}
