import { useEffect, useState } from 'react';
import { Link, useSearchParams } from 'react-router';
import { api, type Issue, type IssueListParams, type IssueState } from '../api';
import { useAuth } from '../auth';
import { ErrorChart } from '../components/ErrorChart';
import { MonitoringTodayLine } from '../components/ReleaseMonitoring';
import { MuteBadge, MutedFilter, mutedChoice } from '../components/NoiseControls';
import { useProject } from '../components/Shell';
import { Badge, Empty, ErrorPanel, LevelBadge, LoadMore, Loading, Notices, Panel, PlatformTag, PriorityBadge, ProvisionalBadge, StateBadge, Time } from '../components/ui';
import { fmtCompact, fmtInt } from '../lib/format';
import { paths } from '../lib/paths';
import { HEALTH_LABEL, healthTone } from '../lib/plain';
import { PRIORITY_LABEL, PRIORITY_LEVELS, uncertaintyText } from '../lib/priority';
import { usePaged, useQuery } from '../lib/useQuery';

const TABS: Array<{ key: IssueState | 'all'; label: string }> = [
  { key: 'all', label: 'All' },
  { key: 'new', label: 'New' },
  { key: 'acknowledged', label: 'Acknowledged' },
  { key: 'resolved', label: 'Resolved' },
  { key: 'regressed', label: 'Regressed' },
];
const WINDOWS = [{ hours: 24, label: 'Last 24 hours' }, { hours: 72, label: 'Last 3 days' }, { hours: 168, label: 'Last 7 days' }];

/** On/off filters of the list: URL parameter → button label (docs/adr/0037). */
const TOGGLES: Array<{ key: string; label: string }> = [
  { key: 'important', label: 'Urgent and high' },
  { key: 'new_in_release', label: 'New in a release' },
  { key: 'regressed', label: 'Came back after a fix' },
  { key: 'breaks_flow', label: 'Breaks a flow' },
  { key: 'has_suspect', label: 'Has a suspect change' },
  { key: 'has_triage', label: 'Has a triage result' },
  { key: 'no_fix_attempt', label: 'No fix attempt yet' },
];
const PLATFORMS = [{ value: 'ios', label: 'iOS' }, { value: 'android', label: 'Android' }, { value: 'web', label: 'Web' }, { value: 'node', label: 'Node' }];

// ---- the viewer's last visit, per project (a convenience: an empty store means "last 24 hours") --

const VISIT_KEY = (project: string) => `argus.issues.lastVisit.${project}`;
function readVisit(project: string): string | null {
  try {
    const v = globalThis.localStorage?.getItem(VISIT_KEY(project));
    return v && !Number.isNaN(Date.parse(v)) ? v : null;
  } catch {
    return null;
  }
}
function writeVisit(project: string, at: string): void {
  try {
    globalThis.localStorage?.setItem(VISIT_KEY(project), at);
  } catch {
    // private window, blocked storage: the header falls back to the last 24 hours next time
  }
}

/** Since the previous visit (read once per project), and this visit recorded for the next one. */
function useLastVisit(project: string): string | null {
  const [since] = useState(() => readVisit(project));
  useEffect(() => writeVisit(project, new Date().toISOString()), [project]);
  return since;
}

function plural(n: number, one: string, many: string) {
  return `${fmtInt(n)} ${n === 1 ? one : many}`;
}

// ---- today -----------------------------------------------------------------------------------

/** What changed since the last visit: new urgent issues, regressions, releases with a verdict, alarms. */
function Today({ project, since }: { project: string; since: string | null }) {
  const { canWrite } = useAuth();
  const q = useQuery((signal) => api.priorities(project, { since: since ?? undefined }, { signal }), [project, since]);
  const releases = useQuery((signal) => api.listReleases(project, { signal }), [project]);
  // Alarms are an admin read: a viewer simply does not see the line.
  const alarms = useQuery((signal) => api.projectAlarms(project, 15, { signal }), [project], canWrite);
  const when = since ? <>since your last visit (<Time iso={since} />)</> : 'in the last 24 hours';

  if (q.error) return null; // the list below still works; the header is a summary of it
  if (!q.data) return <section className="panel today" aria-label="Today"><Loading rows={1} label="Loading today's summary" /></section>;
  const d = q.data.data;
  const total = d.counts.urgent + d.counts.high + d.counts.medium + d.counts.low;
  const fresh = !d.assessment.ran_at && total === 0;
  const verdicts = (releases.data?.data ?? []).flatMap((r) =>
    (r.health ?? []).filter((h) => ['regressed', 'incident', 'telemetry_loss'].includes(h.health.state)).map((h) => ({ release: r.release, platform: h.platform, state: h.health.state })),
  ).slice(0, 3);
  const alarm = alarms.data?.data && alarms.data.data.status !== 'ok' ? alarms.data.data.alarms.filter((a) => a.level !== 'ok').length : 0;

  return (
    <section className="panel today" aria-label="Today">
      <div className="panel-head"><h2>Today</h2><span className="hint">{fresh ? 'no priorities yet' : when}</span></div>
      <div className="panel-body">
        {fresh ? (
          <p className="dim">No priorities yet. Argus ranks issues as soon as errors arrive — there is nothing that needs your attention.</p>
        ) : (
          <ul className="today-lines">
            <li data-kind="urgent">
              {d.urgent_since > 0
                ? <><Badge tone="bad">{plural(d.urgent_since, 'issue became urgent', 'issues became urgent')}</Badge> <span className="dim">{when}</span></>
                : d.counts.urgent === 0 && d.counts.high === 0 ? <><Badge tone="good">Nothing urgent</Badge> <span className="dim">no issue needs attention today</span></>
                : <><b>Nothing new is urgent</b> <span className="dim">{when}</span></>}
            </li>
            <li data-kind="counts" aria-label="Open issues by priority">
              {PRIORITY_LEVELS.map((l) => (
                <Link key={l} to={`${paths.issues(project)}?priority=${l}`} className="today-count" data-level={l}>
                  <b>{fmtInt(d.counts[l])}</b> {PRIORITY_LABEL[l].toLowerCase()}
                </Link>
              ))}
            </li>
            {d.regressed > 0 && (
              <li data-kind="regressed">
                <Link to={`${paths.issues(project)}?regressed=true`}>{plural(d.regressed, 'issue came back after a fix', 'issues came back after a fix')}</Link>
                {d.regressed_since > 0 && <span className="dim"> · {fmtInt(d.regressed_since)} {when}</span>}
              </li>
            )}
            {verdicts.map((v) => (
              <li key={`${v.release}-${v.platform ?? ''}`} data-kind="release">
                <Link to={paths.release(project, v.release)} className="mono">{v.release}</Link> <Badge tone={healthTone(v.state)}>{HEALTH_LABEL[v.state] ?? v.state}</Badge>
              </li>
            ))}
            {alarm > 0 && (
              <li data-kind="alarms"><Link to={paths.processing(project)}>{plural(alarm, 'processing alarm', 'processing alarms')}</Link> <span className="dim">on the Processing page</span></li>
            )}
          </ul>
        )}
        {/* Admins: a release live with traffic whose monitoring is not proven (docs/adr/0038); nothing otherwise. */}
        <MonitoringTodayLine project={project} enabled={canWrite} />
      </div>
    </section>
  );
}

// ---- the list --------------------------------------------------------------------------------

function ErrorSeriesPanel({ project }: { project: string }) {
  const [hours, setHours] = useState(24);
  const q = useQuery((signal) => api.errorSeries(project, { hours }, { signal }), [project, hours]);
  const total = q.data ? q.data.data.reduce((sum, b) => sum + b.count, 0) : null;
  return (
    <Panel
      title="Error occurrences per hour"
      hint={total !== null ? `${fmtInt(total)} in this window` : undefined}
      actions={
        <select aria-label="Time window" value={hours} onChange={(e) => setHours(Number(e.target.value))}>
          {WINDOWS.map((w) => <option key={w.hours} value={w.hours}>{w.label}</option>)}
        </select>
      }
    >
      {q.error ? <p className="muted">The error series could not be loaded ({q.error.code}).</p>
        : !q.data ? <Loading rows={2} label="Loading error series" />
        : <ErrorChart buckets={q.data.data} basis={typeof q.data.coverage.time_basis === 'string' ? q.data.coverage.time_basis : undefined} />}
      {q.data && <div style={{ marginTop: 8 }}><Notices warnings={q.data.warnings} truncated={q.data.truncated} title="About this chart" /></div>}
    </Panel>
  );
}

function IssueRow({ issue, project }: { issue: Issue; project: string }) {
  const p = issue.priority;
  const unsure = uncertaintyText(p);
  return (
    <li data-priority={p?.level ?? 'none'}>
      <div style={{ minWidth: 0 }}>
        <div className="issue-head">
          <PriorityBadge priority={p} resolved={issue.state === 'resolved'} />
          <Link to={paths.issue(project, issue.short_id)} className="issue-title">{issue.title}</Link>
        </div>
        {p?.summary && <p className="issue-why">{p.summary}</p>}
        {unsure && <p className="issue-unsure">{unsure}</p>}
        <div className="issue-culprit mono">{issue.culprit ?? 'culprit unknown'}</div>
        <div className="tags issue-meta">
          <span className="muted mono" style={{ fontSize: 12 }}>#{issue.short_id}</span>
          <StateBadge state={issue.state} />
          {issue.provisional && <ProvisionalBadge />}
          <LevelBadge level={issue.level} />
          <MuteBadge mute={issue.mute} />
          <PlatformTag platform={issue.platform} />
          {issue.last_release && <span className="mono muted" style={{ fontSize: 12 }} title="Last release this issue was seen in">{issue.last_release}</span>}
        </div>
      </div>
      <div className="stat"><b title={fmtInt(issue.occurrence_count)}>{fmtCompact(issue.occurrence_count)}</b><small>occurrences</small></div>
      <div className="stat"><b title={fmtInt(issue.sessions_affected)}>{fmtCompact(issue.sessions_affected)}</b><small>sessions</small></div>
      <div className="seen">
        <div>last <Time iso={issue.last_seen_at} /></div>
        <div className="muted">first <Time iso={issue.first_seen_at} /></div>
      </div>
    </li>
  );
}

export function IssuesPage() {
  const project = useProject();
  const since = useLastVisit(project);
  const [params, setParams] = useSearchParams();
  const stateParam = params.get('state');
  const state = TABS.some((t) => t.key === stateParam) ? (stateParam as IssueState | 'all') : 'all';
  const q = params.get('q') ?? '';
  const release = params.get('release') ?? '';
  const order = params.get('order') === 'last_seen' ? 'last_seen' : 'priority';
  const platform = params.get('platform') ?? '';
  const level = params.get('priority') ?? '';
  const on = (k: string) => params.get(k) === 'true';
  const [draft, setDraft] = useState(q);

  const update = (next: Record<string, string>) => {
    const merged = new URLSearchParams(params);
    for (const [k, v] of Object.entries(next)) {
      if (v === '' || (k === 'state' && v === 'all') || (k === 'order' && v === 'priority')) merged.delete(k);
      else merged.set(k, v);
    }
    setParams(merged, { replace: true });
  };

  useEffect(() => setDraft(q), [q]);
  useEffect(() => {
    if (draft === q) return;
    const t = setTimeout(() => update({ q: draft.trim() }), 300);
    return () => clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [draft]);

  const filters: IssueListParams = {
    state: state === 'all' ? undefined : state, q: q || undefined, release: release || undefined, limit: 25,
    order: order === 'last_seen' ? 'last_seen' : undefined,
    priority: on('important') ? 'urgent,high' : level || undefined,
    platform: platform || undefined,
    muted: mutedChoice(params.get('muted')),
    ...Object.fromEntries(TOGGLES.filter((t) => t.key !== 'important' && on(t.key)).map((t) => [t.key, true])),
  };
  const key = JSON.stringify(filters);
  const releases = useQuery((signal) => api.listReleases(project, { signal }), [project]);
  const list = usePaged(
    (cursor, signal) => api.listIssues(project, { ...filters, cursor }, { signal }),
    (data: Issue[]) => data,
    [project, key],
  );
  const filtered = mutedChoice(params.get('muted')) === 'only' || state !== 'all' || q !== '' || release !== '' || platform !== '' || level !== '' || TOGGLES.some((t) => on(t.key));
  const unassessed = list.items.length > 0 && list.items.every((i) => !i.priority?.level);

  return (
    <>
      <header className="page-head"><h1>Issues</h1></header>
      <Today project={project} since={since} />
      <ErrorSeriesPanel project={project} />

      <section className="panel" aria-label="Issue list">
        <div style={{ padding: '4px 6px 0' }}>
          <nav className="tabs" aria-label="Issue state">
            {TABS.map((t) => (
              <button key={t.key} type="button" aria-current={state === t.key ? 'true' : undefined} onClick={() => update({ state: t.key })}>{t.label}</button>
            ))}
          </nav>
        </div>
        <div className="toolbar" style={{ padding: '12px 14px 6px' }}>
          <label className="field grow">
            <span>Search title or culprit</span>
            <input className="input" type="search" value={draft} onChange={(e) => setDraft(e.target.value)} placeholder="TypeError, OfferForm.tsx…" maxLength={100} />
          </label>
          <label className="field">
            <span>Seen in release</span>
            <select value={release} onChange={(e) => update({ release: e.target.value })}>
              <option value="">Any release</option>
              {release && !releases.data?.data.some((r) => r.release === release) && <option value={release}>{release}</option>}
              {releases.data?.data.map((r) => <option key={r.release} value={r.release}>{r.release}</option>)}
            </select>
          </label>
          <label className="field">
            <span>Platform</span>
            <select value={platform} onChange={(e) => update({ platform: e.target.value })}>
              <option value="">Every platform</option>
              {PLATFORMS.map((p) => <option key={p.value} value={p.value}>{p.label}</option>)}
            </select>
          </label>
          <MutedFilter project={project} value={mutedChoice(params.get('muted'))} onChange={(v) => update({ muted: v === 'exclude' ? '' : v })} />
          <label className="field">
            <span>Order</span>
            <select value={order} onChange={(e) => update({ order: e.target.value })}>
              <option value="priority">Priority</option>
              <option value="last_seen">Last seen</option>
            </select>
          </label>
        </div>
        <div className="chips" role="group" aria-label="Show only" style={{ padding: '0 14px 12px' }}>
          {level && !on('important') && (
            <button type="button" className="btn btn-quiet" aria-pressed="true" onClick={() => update({ priority: '' })}>{PRIORITY_LABEL[level as keyof typeof PRIORITY_LABEL] ?? level} only ×</button>
          )}
          {TOGGLES.map((t) => (
            <button key={t.key} type="button" className="btn btn-quiet" aria-pressed={on(t.key)}
              onClick={() => update({ [t.key]: on(t.key) ? '' : 'true', ...(t.key === 'important' ? { priority: '' } : {}) })}>{t.label}</button>
          ))}
        </div>

        {list.error && !list.items.length ? <div style={{ padding: 14 }}><ErrorPanel error={list.error} what="issue list" onRetry={list.reload} /></div>
          : list.loading ? <Loading rows={6} label="Loading issues" />
          : list.items.length === 0 ? (
            <Empty title={filtered ? 'No issues match these filters' : 'No issues yet'}>
              {filtered ? 'Change the state tab, search text, release or the filters above to widen the list.' : 'Issues appear here when an SDK delivers its first error or crash for this project.'}
            </Empty>
          ) : (
            <>
              {unassessed && order === 'priority' && <p className="muted" role="status" style={{ padding: '0 14px 10px', fontSize: 13 }}>These issues have no priority yet: Argus ranks them moments after their events arrive. Until then they are listed by last activity.</p>}
              <ul className="issue-list" style={{ borderTop: '1px solid var(--line)' }}>
                <li className="list-head" aria-hidden="true">
                  <span>Issue and why it is here</span><span className="num">Occurrences</span><span className="num">Sessions</span><span className="num">Seen</span>
                </li>
                {list.items.map((issue) => <IssueRow key={issue.id} issue={issue} project={project} />)}
              </ul>
              {list.error && <p className="form-error" role="alert" style={{ margin: '10px 14px 0' }}>The next page could not be loaded: {list.error.message}</p>}
              <LoadMore hasMore={list.hasMore} loading={list.loadingMore} onClick={list.loadMore} shown={list.items.length} noun="issues" />
            </>
          )}
      </section>
      <Notices warnings={list.warnings} truncated={list.hasMore}
        truncatedText={`Showing the first ${fmtInt(list.items.length)} issues, ${order === 'priority' ? 'most important first' : 'most recently seen first'}. Load more to continue.`} title="About this list" />
    </>
  );
}
