import { envelope, request, seg, setCsrfToken } from './client';
import type {
  AlertDelivery,
  AlertRule,
  AlertRuleCreated,
  AlertRuleInput,
  ArtifactSet,
  DependencyDetail,
  DependencyList,
  DependencyListCoverage,
  DependencyWindowName,
  Envelope,
  ErrorBucket,
  EventCoverage,
  EventDetail,
  Issue,
  IssueDetail,
  IssueListParams,
  IssueOccurrence,
  IssuePatchResult,
  Json,
  LoginResponse,
  Me,
  Monitor,
  MonitorInput,
  MonitorUpsert,
  OperationData,
  PrioritySummary,
  Release,
  ReleaseComparison,
  SdkHealth,
  SessionSummary,
  SessionTimeline,
  SubjectDeletion,
  TimelineCoverage,
  TraceCoverage,
  TraceData,
  WebVitalsCoverage,
  WebVitalsRoute,
} from './types';
import type {
  AlertTestResult, CausalGraph, DeadJob, Diagnosis, FixAttempt, FixAttemptInput, FixVerification, FlowDetail, FlowList, FlowTimeout, Impact, IngestDrops, IngestSettings, FloodStats,
  ReproRun, ReproRuns, ReproTests,
  IngestSettingsValue, IssueCoverage, IssueDependencies, IssueFlags, JobMetrics, ProjectAlarms, ReleaseCommits, ReleaseFlowImpact, ReleaseRegressions,
  SuspectCommits, SymbolicationReport, TriageState,
} from './investigation';
import type { IssueOutcome, OutcomeDetail, OutcomeList, OutcomeSettings } from './outcomes';
import type { Canary, ProjectMonitoring, ReleaseMonitoring } from './monitoring';

export * from './types';
export * from './investigation';
export * from './outcomes';
export * from './monitoring';
export * from './noise';
export { ApiError, onUnauthorized, setTransport, setCsrfToken } from './client';

const p = (project: string) => `/projects/${seg(project)}`;
type Opt = { signal?: AbortSignal };

export const api = {
  // ---- auth ----
  async login(email: string, password: string): Promise<LoginResponse> {
    const res = await request<LoginResponse>('POST', '/auth/login', { body: { email, password }, quiet401: true });
    setCsrfToken(res.csrf_token);
    return res;
  },
  async logout(): Promise<void> {
    try {
      await request<{ ok: boolean }>('POST', '/auth/logout', { quiet401: true });
    } finally {
      setCsrfToken(null);
    }
  },
  async me(): Promise<Me> {
    const me = await request<Me>('GET', '/auth/me', { quiet401: true });
    setCsrfToken(me.kind === 'user' ? me.csrf_token : null);
    return me;
  },

  // ---- issues ----
  listIssues: (project: string, params: IssueListParams = {}, o: Opt = {}) =>
    envelope<Issue[]>('GET', `${p(project)}/issues`, { query: { ...params }, ...o }),
  getIssue: (project: string, issue: string, o: Opt = {}) => envelope<IssueDetail>('GET', `${p(project)}/issues/${seg(issue)}`, o),
  patchIssue: (project: string, issue: string, body: { state: 'new' | 'acknowledged' | 'resolved'; resolved_in_release?: string }) =>
    envelope<IssuePatchResult>('PATCH', `${p(project)}/issues/${seg(issue)}`, { body }),
  issueEvents: (project: string, issue: string, params: { cursor?: string; limit?: number } = {}, o: Opt = {}) =>
    envelope<IssueOccurrence[]>('GET', `${p(project)}/issues/${seg(issue)}/events`, { query: params, ...o }),
  /** Counts per priority and what changed since `since` (docs/adr/0037). */
  priorities: (project: string, params: { since?: string } = {}, o: Opt = {}) =>
    envelope<PrioritySummary>('GET', `${p(project)}/priorities`, { query: params, ...o }),
  issueBundle: (project: string, issue: string, o: Opt = {}) =>
    envelope<Record<string, Json>>('GET', `${p(project)}/issues/${seg(issue)}/bundle`, o),

  // ---- events ----
  getEvent: (project: string, eventId: string, o: Opt = {}) =>
    envelope<EventDetail, EventCoverage>('GET', `${p(project)}/events/${seg(eventId)}`, o),

  // ---- sessions / traces / operations ----
  listSessions: (project: string, params: { subject_id?: string; errors?: boolean; limit?: number } = {}, o: Opt = {}) =>
    envelope<SessionSummary[]>('GET', `${p(project)}/sessions`, { query: { ...params, errors: params.errors ? true : undefined }, ...o }),
  sessionTimeline: (project: string, sessionId: string, params: { from?: string; to?: string; cursor?: string; limit?: number } = {}, o: Opt = {}) =>
    envelope<SessionTimeline, TimelineCoverage>('GET', `${p(project)}/sessions/${seg(sessionId)}/timeline`, { query: params, ...o }),
  getTrace: (project: string, traceId: string, o: Opt = {}) =>
    envelope<TraceData, TraceCoverage>('GET', `${p(project)}/traces/${seg(traceId)}`, o),
  getOperation: (project: string, operationId: string, o: Opt = {}) =>
    envelope<OperationData>('GET', `${p(project)}/operations/${seg(operationId)}`, o),

  // ---- releases / artifacts ----
  listReleases: (project: string, o: Opt = {}) => envelope<Release[]>('GET', `${p(project)}/releases`, o),
  compareReleases: (project: string, params: { base: string; target: string; from?: string; to?: string }, o: Opt = {}) =>
    envelope<ReleaseComparison>('GET', `${p(project)}/releases/compare`, { query: params, ...o }),
  getArtifactSet: (project: string, setId: string, o: Opt = {}) =>
    envelope<ArtifactSet>('GET', `${p(project)}/artifact-sets/${seg(setId)}`, o),

  // ---- health / stats ----
  sdkHealth: (project: string, hours = 24, o: Opt = {}) => envelope<SdkHealth>('GET', `${p(project)}/health/sdk`, { query: { hours }, ...o }),
  errorSeries: (project: string, params: { hours?: number; from?: string; to?: string } = {}, o: Opt = {}) =>
    envelope<ErrorBucket[]>('GET', `${p(project)}/stats/errors`, { query: params, ...o }),
  webVitals: (project: string, params: { hours?: number; from?: string; to?: string; limit?: number } = {}, o: Opt = {}) =>
    envelope<WebVitalsRoute[], WebVitalsCoverage>('GET', `${p(project)}/stats/web-vitals`, { query: params, ...o }),

  // ---- dependencies (outgoing calls) ----
  listDependencies: (project: string, params: { window?: DependencyWindowName; environment?: string } = {}, o: Opt = {}) =>
    envelope<DependencyList, DependencyListCoverage>('GET', `${p(project)}/dependencies`, { query: { ...params }, ...o }),
  getDependency: (project: string, fingerprint: string, params: { window?: DependencyWindowName; environment?: string } = {}, o: Opt = {}) =>
    envelope<DependencyDetail>('GET', `${p(project)}/dependencies/${seg(fingerprint)}`, { query: { ...params }, ...o }),

  // ---- monitors (scheduled jobs) ----
  listMonitors: (project: string, o: Opt = {}) => envelope<Monitor[]>('GET', `${p(project)}/monitors`, o),
  /** Creates the monitor or updates its settings; idempotent by slug. */
  upsertMonitor: (project: string, body: MonitorInput) => envelope<MonitorUpsert>('POST', `${p(project)}/monitors`, { body }),
  deleteMonitor: (project: string, slug: string) => envelope<{ deleted: string }>('DELETE', `${p(project)}/monitors/${seg(slug)}`),

  // ---- alert rules ----
  listAlertRules: (project: string, o: Opt = {}) => envelope<AlertRule[]>('GET', `${p(project)}/alert-rules`, o),
  createAlertRule: (project: string, body: AlertRuleInput) => envelope<AlertRuleCreated>('POST', `${p(project)}/alert-rules`, { body }),
  deleteAlertRule: (project: string, ruleId: string) => envelope<{ deleted: string }>('DELETE', `${p(project)}/alert-rules/${seg(ruleId)}`),
  alertDeliveries: (project: string, ruleId: string, o: Opt = {}) =>
    envelope<AlertDelivery[]>('GET', `${p(project)}/alert-rules/${seg(ruleId)}/deliveries`, o),
  /** Changes a rule in place; only the fields given change. A webhook rule may get a new signing secret (shown once). */
  patchAlertRule: (project: string, ruleId: string, body: Record<string, Json>) =>
    envelope<{ rule: AlertRule; signing_secret?: string }>('PATCH', `${p(project)}/alert-rules/${seg(ruleId)}`, { body }),
  /** Queues one test message through the rule's channel; its outcome appears in the deliveries. */
  testAlertRule: (project: string, ruleId: string) => envelope<AlertTestResult>('POST', `${p(project)}/alert-rules/${seg(ruleId)}/test`),

  // ---- investigation of one issue ----
  causalGraph: (project: string, issue: string, o: Opt = {}) => envelope<CausalGraph>('GET', `${p(project)}/issues/${seg(issue)}/causal-graph`, o),
  issueImpact: (project: string, issue: string, o: Opt = {}) => envelope<Impact>('GET', `${p(project)}/issues/${seg(issue)}/impact`, o),
  issueCoverage: (project: string, issue: string, o: Opt = {}) => envelope<IssueCoverage>('GET', `${p(project)}/issues/${seg(issue)}/coverage`, o),
  issueDependencies: (project: string, issue: string, o: Opt = {}) => envelope<IssueDependencies>('GET', `${p(project)}/issues/${seg(issue)}/dependencies`, o),
  issueFlags: (project: string, issue: string, o: Opt = {}) => envelope<IssueFlags>('GET', `${p(project)}/issues/${seg(issue)}/flags`, o),
  suspectCommits: (project: string, issue: string, o: Opt = {}) => envelope<SuspectCommits>('GET', `${p(project)}/issues/${seg(issue)}/suspect-commits`, o),
  issueSymbolication: (project: string, issue: string, o: Opt = {}) => envelope<SymbolicationReport>('GET', `${p(project)}/issues/${seg(issue)}/symbolication`, o),
  issueTriage: (project: string, issue: string, o: Opt = {}) => envelope<TriageState>('GET', `${p(project)}/issues/${seg(issue)}/triage`, o),
  fixAttempts: (project: string, issue: string, o: Opt = {}) => envelope<FixAttempt[]>('GET', `${p(project)}/issues/${seg(issue)}/fix-attempts`, o),
  registerFixAttempt: (project: string, issue: string, body: FixAttemptInput) =>
    envelope<FixAttempt & { already_registered?: boolean }>('POST', `${p(project)}/issues/${seg(issue)}/fix-attempts`, { body }),
  updateFixAttempt: (project: string, issue: string, attempt: string, body: { state: 'merged' | 'abandoned'; release?: string }) =>
    envelope<FixAttempt>('PATCH', `${p(project)}/issues/${seg(issue)}/fix-attempts/${seg(attempt)}`, { body }),
  fixVerification: (project: string, issue: string, o: Opt = {}) => envelope<FixVerification>('GET', `${p(project)}/issues/${seg(issue)}/fix-verification`, o),
  /** Same-origin download links: the session cookie authorizes them. */
  handoffUrl: (project: string, issue: string, format: 'markdown' | 'json') => `/api/v1${p(project)}/issues/${seg(issue)}/handoff?format=${format}`,
  reproUrl: (project: string, issue: string) => `/api/v1${p(project)}/issues/${seg(issue)}/repro?format=markdown`,
  reproRuns: (project: string, issue: string, o: Opt = {}) => envelope<ReproRuns>('GET', `${p(project)}/issues/${seg(issue)}/repro/runs`, o),
  reproTests: (project: string, issue: string, o: Opt = {}) => envelope<ReproTests>('GET', `${p(project)}/issues/${seg(issue)}/repro/tests`, o),
  requestReproRun: (project: string, issue: string, baseUrl: string) =>
    envelope<ReproRun>('POST', `${p(project)}/issues/${seg(issue)}/repro/run-requests`, { body: { base_url: baseUrl } }),

  // ---- flows ----
  listFlows: (project: string, o: Opt = {}) => envelope<FlowList>('GET', `${p(project)}/flows`, o),
  getFlow: (project: string, name: string, o: Opt = {}) => envelope<FlowDetail>('GET', `${p(project)}/flows/${seg(name)}`, o),
  /** Admin: the flow's abandonment timeout in seconds, or `null` to go back to the derived value. */
  putFlowTimeout: (project: string, name: string, seconds: number | null) =>
    envelope<{ flow: string; timeout: FlowTimeout }>('PUT', `${p(project)}/flows/${seg(name)}/settings`, { body: { timeout_seconds: seconds } }),

  // ---- outcome expectations (docs/adr/0039) ----
  listOutcomes: (project: string, params: { hours?: number; environment?: string } = {}, o: Opt = {}) =>
    envelope<OutcomeList>('GET', `${p(project)}/outcomes`, { query: params, ...o }),
  getOutcome: (project: string, name: string, params: { hours?: number; environment?: string; limit?: number } = {}, o: Opt = {}) =>
    envelope<OutcomeDetail>('GET', `${p(project)}/outcomes/${seg(name)}`, { query: params, ...o }),
  /** Admin: only the fields given change; answers with the expectation as the detail does. */
  putOutcome: (project: string, name: string, body: OutcomeSettings) => envelope<OutcomeDetail>('PUT', `${p(project)}/outcomes/${seg(name)}`, { body }),
  issueOutcome: (project: string, issue: string, o: Opt = {}) => envelope<IssueOutcome>('GET', `${p(project)}/issues/${seg(issue)}/outcome`, o),

  // ---- releases: verdicts, commits, fixes ----
  releaseRegressions: (project: string, release: string, o: Opt = {}) => envelope<ReleaseRegressions>('GET', `${p(project)}/releases/${seg(release)}/regressions`, o),
  releaseFlowImpact: (project: string, release: string, o: Opt = {}) => envelope<ReleaseFlowImpact>('GET', `${p(project)}/releases/${seg(release)}/flow-impact`, o),
  releaseCommits: (project: string, release: string, o: Opt = {}) => envelope<ReleaseCommits>('GET', `${p(project)}/releases/${seg(release)}/commits`, o),
  fixVerifications: (project: string, o: Opt = {}) => envelope<FixVerification[]>('GET', `${p(project)}/fix-verifications`, o),

  // ---- intake: quotas, drops, integration diagnosis ----
  ingestSettings: (project: string, o: Opt = {}) => envelope<IngestSettings>('GET', `${p(project)}/settings/ingest`, o),
  putIngestSettings: (project: string, body: IngestSettingsValue) => envelope<IngestSettings>('PUT', `${p(project)}/settings/ingest`, { body }),
  ingestDrops: (project: string, hours = 24, o: Opt = {}) => envelope<IngestDrops>('GET', `${p(project)}/stats/ingest-drops`, { query: { hours }, ...o }),
  floodStats: (project: string, hours = 24, o: Opt = {}) => envelope<FloodStats>('GET', `${p(project)}/stats/flood`, { query: { hours }, ...o }),
  diagnose: (project: string, o: Opt = {}) => envelope<Diagnosis>('GET', `${p(project)}/diagnose`, o),

  // ---- release monitoring check (docs/adr/0038) ----
  /** Per app of one release: is it proven that its errors reach Argus, and what is missing. */
  releaseMonitoring: (project: string, release: string, params: { platform?: string } = {}, o: Opt = {}) =>
    envelope<ReleaseMonitoring>('GET', `${p(project)}/releases/${seg(release)}/monitoring`, { query: params, ...o }),
  /** The same check for every release live in the window, newest first. */
  projectMonitoring: (project: string, o: Opt = {}) => envelope<ProjectMonitoring>('GET', `${p(project)}/monitoring`, o),
  getCanary: (project: string, id: string, o: Opt = {}) => envelope<Canary>('GET', `${p(project)}/canaries/${seg(id)}`, o),

  // ---- processing: the project's own jobs (admin key or dashboard writer) ----
  projectAlarms: (project: string, minutes = 15, o: Opt = {}) => envelope<ProjectAlarms>('GET', `${p(project)}/alarms`, { query: { minutes }, csrf: true, ...o }),
  jobMetrics: (project: string, minutes = 60, o: Opt = {}) => envelope<JobMetrics>('GET', `${p(project)}/jobs/metrics`, { query: { minutes }, csrf: true, ...o }),
  deadJobs: (project: string, o: Opt = {}) => envelope<{ jobs: DeadJob[] }>('GET', `${p(project)}/jobs/dead`, { csrf: true, ...o }),
  rerunJob: (project: string, id: number) => envelope<{ id: number; result: string }>('POST', `${p(project)}/jobs/${seg(id)}/rerun`),

  // ---- privacy ----
  deleteSubject: (project: string, subjectId: string) =>
    envelope<SubjectDeletion>('POST', `${p(project)}/subjects/delete`, { body: { subject_id: subjectId } }),
};

export type Api = typeof api;
export type AnyEnvelope = Envelope<unknown, unknown>;
