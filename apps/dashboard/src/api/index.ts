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

export * from './types';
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

  // ---- privacy ----
  deleteSubject: (project: string, subjectId: string) =>
    envelope<SubjectDeletion>('POST', `${p(project)}/subjects/delete`, { body: { subject_id: subjectId } }),
};

export type Api = typeof api;
export type AnyEnvelope = Envelope<unknown, unknown>;
