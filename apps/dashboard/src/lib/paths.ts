const e = encodeURIComponent;

function qs(query?: Record<string, string | undefined>): string {
  const params = new URLSearchParams();
  for (const [k, v] of Object.entries(query ?? {})) if (v) params.set(k, v);
  const s = params.toString();
  return s ? `?${s}` : '';
}

/** Client-side routes. Every screen is deep-linkable. */
export const paths = {
  login: () => '/login',
  project: (project: string) => `/p/${e(project)}`,
  issues: (project: string) => `/p/${e(project)}/issues`,
  issue: (project: string, issue: string | number, eventId?: string) => `/p/${e(project)}/issues/${e(String(issue))}${eventId ? `?event=${e(eventId)}` : ''}`,
  event: (project: string, eventId: string) => `/p/${e(project)}/events/${e(eventId)}`,
  sessions: (project: string) => `/p/${e(project)}/sessions`,
  session: (project: string, sessionId: string) => `/p/${e(project)}/sessions/${e(sessionId)}`,
  trace: (project: string, traceId: string) => `/p/${e(project)}/traces/${e(traceId)}`,
  operation: (project: string, operationId: string) => `/p/${e(project)}/operations/${e(operationId)}`,
  releases: (project: string) => `/p/${e(project)}/releases`,
  release: (project: string, release: string) => `/p/${e(project)}/releases/r/${e(release)}`,
  flows: (project: string) => `/p/${e(project)}/flows`,
  flow: (project: string, name: string) => `/p/${e(project)}/flows/${e(name)}`,
  outcomes: (project: string) => `/p/${e(project)}/outcomes`,
  outcome: (project: string, name: string) => `/p/${e(project)}/outcomes/${e(name)}`,
  intake: (project: string) => `/p/${e(project)}/intake`,
  noise: (project: string) => `/p/${e(project)}/noise`,
  processing: (project: string) => `/p/${e(project)}/processing`,
  compare: (project: string, base?: string, target?: string) =>
    `/p/${e(project)}/releases/compare${base && target ? `?base=${e(base)}&target=${e(target)}` : ''}`,
  vitals: (project: string) => `/p/${e(project)}/vitals`,
  dependencies: (project: string, query?: { window?: string; environment?: string }) => `/p/${e(project)}/dependencies${qs(query)}`,
  dependency: (project: string, fingerprint: string, query?: { window?: string; environment?: string }) =>
    `/p/${e(project)}/dependencies/${e(fingerprint)}${qs(query)}`,
  monitors: (project: string) => `/p/${e(project)}/monitors`,
  alerts: (project: string) => `/p/${e(project)}/alerts`,
  health: (project: string) => `/p/${e(project)}/health`,
};
