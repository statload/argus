// Plain-language names for the server's codes. The screens are read by people who do not know Argus's internals:
// every code that reaches the screen goes through here, and an unknown code is shown as it is (never hidden).

import type { Tone } from './frames';

const pick = (table: Record<string, string>, code: string | null | undefined, fallback?: string): string =>
  code ? table[code] ?? code.replace(/_/g, ' ') : fallback ?? 'unknown';

// ---- how sure a link is (ADR 0011) ----------------------------------------------------------

export const STRENGTH_LABEL: Record<string, string> = {
  proven: 'Proven',
  inferred: 'Inferred',
  correlation_only: 'Only nearby',
};
export const STRENGTH_HELP: Record<string, string> = {
  proven: 'The apps recorded ids that join these two directly (a request id, a trace, the same error).',
  inferred: 'Ids join them, but one step in between was not observed (it ended without an error, or never arrived). Likely, not certain.',
  correlation_only: 'They happened next to each other on one device and nothing joins them. This is never evidence of a cause.',
};
export const strengthTone = (s: string | null | undefined): Tone => (s === 'proven' ? 'good' : s === 'inferred' ? 'warn' : 'neutral');
export const strengthLabel = (s: string | null | undefined) => pick(STRENGTH_LABEL, s, 'Not linked');

const EDGE_KIND: Record<string, string> = {
  caused_failure: 'caused',
  triggered: 'sent a request handled by',
  enqueued: 'queued the job',
  retried: 'was retried as',
  part_of: 'ran inside',
  observed_in: 'was seen in release',
  same_error_observed: 'is the same error as',
  preceded: 'happened just before',
};
export const edgeKindLabel = (k: string) => pick(EDGE_KIND, k);

const RULE: Record<string, string> = {
  trace_parent: 'the server request carries the browser request’s trace id',
  request_id_echo: 'both sides carry the same request id',
  job_trace_parent: 'the job carries the trace of the code that queued it',
  job_attempt_identity: 'same job, next attempt',
  span_id: 'the event was recorded inside that span',
  span_nesting: 'the span is nested in the other',
  request_id_local: 'the event carries the request id',
  operation_id: 'same operation id',
  session_id: 'same session',
  release: 'the app reported this release',
  span_parentage: 'the failed call is directly inside the request that failed',
  span_parentage_unverified_hop: 'linked by ids, but the step in between ended without an error or was not received',
  procedure_call: 'the failed call is the one the browser error names',
  procedure_call_ambiguous: 'the browser error names a procedure that was called more than once in the request',
  capture_cause_chain: 'one report’s cause chain contains the other (same capture id)',
  cause_chain_match: 'one report’s cause chain names the other’s error, no capture id',
  capture_id: 'two reports of one thrown error',
  capture_id_reference: 'the event names the error report',
  error_digest: 'the browser error carries the server error’s digest',
  error_digest_occurrence_unknown: 'the digest names the error, the occurrence is the closest in time',
  temporal_adjacency: 'recorded one after the other on one device',
};
export const ruleLabel = (r: string) => pick(RULE, r);

const NODE_TYPE: Record<string, string> = {
  error: 'Error',
  event: 'Event',
  request: 'Outgoing request',
  handling: 'Server request',
  job: 'Queue job',
  span: 'Span',
  operation: 'Operation',
  session: 'Session',
  release: 'Release',
};
export const nodeTypeLabel = (t: string) => pick(NODE_TYPE, t);

// ---- missing evidence (coverage, ADR 0014) ------------------------------------------------

export const DIMENSION_LABEL: Record<string, string> = {
  symbolication: 'Readable stack',
  build_identity: 'Exact build known',
  backend_linkage: 'Followed into the backend',
  telemetry_loss: 'Nothing lost on the way',
  delivery: 'Arrived on time',
  instrumentation: 'What the app can see',
  identity: 'Who was affected',
  timeline_window: 'What happened before',
};
export const dimensionLabel = (d: string) => pick(DIMENSION_LABEL, d);
export const COVERAGE_STATUS_LABEL: Record<string, string> = {
  complete: 'Complete',
  partial: 'Partly missing',
  missing: 'Missing',
  unknown: 'Unknown',
  not_applicable: 'Does not apply',
};
export const coverageTone = (s: string): Tone | 'hatched' => (s === 'complete' ? 'good' : s === 'partial' || s === 'missing' ? 'hatched' : s === 'unknown' ? 'warn' : 'neutral');
export const SCORE_LABEL: Record<string, string> = { high: 'Good evidence', medium: 'Some evidence missing', low: 'Much evidence missing' };

// ---- suspect commits ------------------------------------------------------------------------

export const SUSPECT_STRENGTH: Record<string, string> = {
  line_overlap: 'Changed the failing line',
  function_overlap: 'Changed lines near it',
  file_overlap: 'Changed the failing file',
  in_range_only: 'In the release, elsewhere',
};
/** A `function_overlap` whose function extent was read from the original source changed the
 *  failing function itself; otherwise it only changed lines near the failing line. */
export const suspectLabel = (s: string, functionBasis?: string | null) =>
  s === 'function_overlap' && functionBasis === 'function_extent' ? 'Changed the failing function' : pick(SUSPECT_STRENGTH, s);
export const SUSPECT_STATUS: Record<string, string> = {
  suspects: 'Commits touch the failing code',
  no_overlap: 'No commit touched the failing code',
  no_commit_data: 'The build sent no commit list',
  unresolved_frames: 'The stack is not readable yet',
  no_release: 'No release is known',
};

// ---- fix attempts and verification ----------------------------------------------------------

export const FIX_STAGE: Record<string, string> = {
  opened: 'Change proposed',
  abandoned: 'Given up',
  merged_awaiting_release: 'Merged, release not named',
  awaiting_traffic: 'Waiting for enough traffic',
  verified: 'Fix holds',
  recurred: 'Came back after the fix',
  not_tracked: 'Not tracked',
  superseded: 'Replaced by a later change',
};
export const fixStageTone = (s: string): Tone => (s === 'verified' ? 'good' : s === 'recurred' ? 'bad' : s === 'abandoned' || s === 'superseded' ? 'neutral' : 'info');
export const VERIFY_STATE: Record<string, string> = { ...FIX_STAGE, pending: 'Waiting', no_fix: 'No fix recorded', regressed: 'Came back after the fix' };

// ---- flows ----------------------------------------------------------------------------------

export const FLOW_HEALTH: Record<string, string> = { healthy: 'Healthy', regressed: 'Worse than before', no_data: 'No runs in the window', quiet: 'Quiet' };
export const flowHealthTone = (h: string): Tone => (h === 'healthy' ? 'good' : h === 'regressed' ? 'bad' : 'neutral');
export const OUTCOME_LABEL: Record<string, string> = { completed: 'Completed', failed: 'Failed', abandoned: 'Abandoned', cancelled: 'Cancelled', open: 'Still running', unknown: 'Unknown' };
export const SIGNAL_LABEL: Record<string, string> = {
  flow_failure: 'More runs fail',
  flow_abandonment: 'More runs are abandoned',
  flow_duration: 'Runs take longer',
  flow_error_code: 'A new or more frequent error code',
};
export const COMPARISON_STATUS: Record<string, string> = {
  worse: 'Worse',
  not_worse: 'Not worse',
  better: 'Better',
  no_baseline: 'Nothing to compare with',
  insufficient_data: 'Too little traffic',
  awaiting_adoption: 'Too few users on it yet',
  not_judged: 'Not judged',
};

// ---- outcome expectations (ADR 0039) --------------------------------------------------------

export const OUTCOME_HEALTH: Record<string, string> = {
  failing: 'Some did not happen',
  unknown: 'Some could not be judged',
  ok: 'Everything followed',
  no_data: 'Nothing to judge in the window',
  disabled: 'Turned off',
};
export const OUTCOME_HEALTH_HELP: Record<string, string> = {
  failing: 'At least one expected result did not follow in time, or followed with the wrong values.',
  unknown: 'Nothing failed, but telemetry that could have carried a result was lost, so some were not judged.',
  ok: 'Every expected result followed, with the expected values.',
  no_data: 'No expectation reached its deadline in this window.',
  disabled: 'An administrator turned this expectation off; nothing is judged.',
};
export const outcomeHealthTone = (h: string): Tone => (h === 'failing' ? 'bad' : h === 'unknown' ? 'warn' : h === 'ok' ? 'good' : 'neutral');
export const VERDICT_OF_OUTCOME: Record<string, string> = {
  met: 'In time',
  late: 'Late',
  unmet: 'Did not happen',
  wrong: 'Wrong result',
  unknown: 'Unknown',
  pending: 'Waiting',
  orphan: 'Result without expectation',
};
export const VERDICT_OF_OUTCOME_HELP: Record<string, string> = {
  met: 'Followed by the deadline with every declared value and state as expected.',
  late: 'Followed with the right result, but after the deadline.',
  unmet: 'Nothing followed by the deadline, and no telemetry that could have carried it was lost.',
  wrong: 'Followed, with a value or state the expectation does not allow.',
  unknown: 'Nothing arrived, but telemetry that could have carried it was lost. Not counted as broken.',
};
export const outcomeVerdictTone = (v: string): Tone => (v === 'met' ? 'good' : v === 'late' ? 'warn' : v === 'unmet' || v === 'wrong' ? 'bad' : 'neutral');
export const PATH_KIND: Record<string, string> = {
  completed_without_fulfilment: 'Job completed, wrote nothing',
  worker_failed: 'Job failed',
  worker_silent: 'Worker did not run',
  never_enqueued_likely: 'Job most likely never queued',
  no_follow_up: 'Nothing followed',
  not_traced: 'Path not known (no trace)',
  failed_in_request: 'Errors in the same request',
};
export const pathKindLabel = (k: string | null | undefined) => pick(PATH_KIND, k, 'Path not recorded');
export const OUTCOME_SOURCE: Record<string, string> = { sdk: 'Declared in the app', rule: 'Rule over existing events' };
export const OUTCOME_MODE: Record<string, string> = { unmet: 'Did not happen', wrong: 'Wrong result' };
export const SIGNAL_VERDICT: Record<string, string> = { regressed: 'Worse in this release', recovered: 'Back to normal', superseded: 'Fine again in a later release' };
export const signalVerdictTone = (v: string): Tone => (v === 'regressed' ? 'bad' : v === 'recovered' || v === 'superseded' ? 'good' : 'neutral');

// ---- releases -------------------------------------------------------------------------------

/** Release health (docs/adr/0030): a regression and its four look-alikes, each named for what it is. */
export const HEALTH_LABEL: Record<string, string> = {
  regressed: 'This release made it worse',
  incident: 'Incident, not this release',
  telemetry_loss: 'Telemetry was lost',
  low_traffic: 'Too little traffic yet',
  no_baseline: 'Nothing to compare with',
  healthy: 'Nothing worse',
  pending: 'Not checked yet',
};
export const healthTone = (s: string): Tone => (s === 'regressed' ? 'bad' : s === 'healthy' ? 'good' : s === 'incident' || s === 'telemetry_loss' ? 'warn' : 'neutral');
export const HEALTH_REASON: Record<string, string> = {
  signal_regressions: 'a flow, route or vital is worse than the release before',
  fixed_issue_recurred: 'an issue marked fixed came back',
  error_escalations: 'an issue got clearly more frequent',
  new_issues: 'a new issue with enough evidence',
  not_release_specific: 'worse in the same hours for other releases too, or after this release had been fine: an outage or a dependency, not this release',
  verdicts_withheld_for_lost_telemetry: 'some verdicts were not made because events were dropped or refused',
  telemetry_lost: 'more than 1 % of the events were dropped by the SDK or refused by the server',
  too_little_traffic: 'not enough sessions to judge',
};

export const ADOPTION_STAGE: Record<string, string> = { full: 'Everyone', majority: 'Most users', staged: 'Some users', none: 'No users', unknown: 'Unknown' };
export const VERDICT_LABEL: Record<string, string> = {
  introduced: 'New in this release',
  escalated: 'Got worse in this release',
  regressed: 'Came back in this release',
  first_seen_unconfirmed: 'First seen here, not confirmed',
};
export const REGRESSION_STATUS: Record<string, string> = {
  evaluated: 'Checked',
  insufficient_data: 'Too little traffic to judge',
  no_baseline: 'No earlier release to compare with',
  pending: 'Check pending',
};

// ---- intake / processing --------------------------------------------------------------------

export const CHECK_TONE: Record<string, Tone> = { pass: 'good', warn: 'warn', fail: 'bad', unknown: 'neutral' };
export const CHECK_LABEL: Record<string, string> = { pass: 'OK', warn: 'Attention', fail: 'Problem', unknown: 'Unknown' };
export const ALARM_TONE: Record<string, Tone> = { ok: 'good', warn: 'warn', alarm: 'bad' };
export const ALARM_LABEL: Record<string, string> = { ok: 'OK', warn: 'Attention', alarm: 'Alarm' };
export const LANE_LABEL: Record<string, string> = {
  event: 'Incoming events',
  symbolication: 'Making stacks readable',
  alert: 'Sending alerts',
  triage: 'Automatic triage',
  background: 'Background work',
};
export const laneLabel = (l: string) => pick(LANE_LABEL, l);
export const DROP_REASON: Record<string, string> = { quota_exceeded: 'Over the limit', sampled: 'Left out by sampling' };
export const KIND_LABEL: Record<string, string> = {
  error: 'Errors', crash: 'Crashes', domain: 'Business steps', network: 'Network requests', navigation: 'Page and screen changes',
  lifecycle: 'App lifecycle', session: 'Sessions', span: 'Server spans', health: 'SDK health',
};
export const kindLabel = (k: string) => pick(KIND_LABEL, k);

export { pick as plainOf };
