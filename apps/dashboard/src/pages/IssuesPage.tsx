import { useEffect, useState } from 'react';
import { Link, useSearchParams } from 'react-router';
import { api, type Issue, type IssueState } from '../api';
import { ErrorChart } from '../components/ErrorChart';
import { useProject } from '../components/Shell';
import { Empty, ErrorPanel, LevelBadge, LoadMore, Loading, Notices, Panel, PlatformTag, ProvisionalBadge, StateBadge, Time } from '../components/ui';
import { fmtCompact, fmtInt } from '../lib/format';
import { paths } from '../lib/paths';
import { usePaged, useQuery } from '../lib/useQuery';

const TABS: Array<{ key: IssueState | 'all'; label: string }> = [
  { key: 'all', label: 'All' },
  { key: 'new', label: 'New' },
  { key: 'acknowledged', label: 'Acknowledged' },
  { key: 'resolved', label: 'Resolved' },
  { key: 'regressed', label: 'Regressed' },
];
const WINDOWS = [{ hours: 24, label: 'Last 24 hours' }, { hours: 72, label: 'Last 3 days' }, { hours: 168, label: 'Last 7 days' }];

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
  return (
    <li>
      <div style={{ minWidth: 0 }}>
        <Link to={paths.issue(project, issue.short_id)} className="issue-title">{issue.title}</Link>
        <div className="issue-culprit mono">{issue.culprit ?? 'culprit unknown'}</div>
        <div className="tags issue-meta">
          <span className="muted mono" style={{ fontSize: 12 }}>#{issue.short_id}</span>
          <StateBadge state={issue.state} />
          {issue.provisional && <ProvisionalBadge />}
          <LevelBadge level={issue.level} />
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
  const [params, setParams] = useSearchParams();
  const stateParam = params.get('state');
  const state = TABS.some((t) => t.key === stateParam) ? (stateParam as IssueState | 'all') : 'all';
  const q = params.get('q') ?? '';
  const release = params.get('release') ?? '';
  const [draft, setDraft] = useState(q);

  const update = (next: Record<string, string>) => {
    const merged = new URLSearchParams(params);
    for (const [k, v] of Object.entries(next)) {
      if (v === '' || (k === 'state' && v === 'all')) merged.delete(k);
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

  const releases = useQuery((signal) => api.listReleases(project, { signal }), [project]);
  const list = usePaged(
    (cursor, signal) => api.listIssues(project, { state: state === 'all' ? undefined : state, q: q || undefined, release: release || undefined, cursor, limit: 25 }, { signal }),
    (data: Issue[]) => data,
    [project, state, q, release],
  );
  const filtered = state !== 'all' || q !== '' || release !== '';

  return (
    <>
      <header className="page-head"><h1>Issues</h1></header>
      <ErrorSeriesPanel project={project} />

      <section className="panel" aria-label="Issue list">
        <div style={{ padding: '4px 6px 0' }}>
          <nav className="tabs" aria-label="Issue state">
            {TABS.map((t) => (
              <button key={t.key} type="button" aria-current={state === t.key ? 'true' : undefined} onClick={() => update({ state: t.key })}>{t.label}</button>
            ))}
          </nav>
        </div>
        <div className="toolbar" style={{ padding: '12px 14px' }}>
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
        </div>

        {list.error && !list.items.length ? <div style={{ padding: 14 }}><ErrorPanel error={list.error} what="issue list" onRetry={list.reload} /></div>
          : list.loading ? <Loading rows={6} label="Loading issues" />
          : list.items.length === 0 ? (
            <Empty title={filtered ? 'No issues match these filters' : 'No issues yet'}>
              {filtered ? 'Change the state tab, search text or release to widen the list.' : 'Issues appear here when an SDK delivers its first error or crash for this project.'}
            </Empty>
          ) : (
            <>
              <ul className="issue-list" style={{ borderTop: '1px solid var(--line)' }}>
                <li className="list-head" aria-hidden="true">
                  <span>Issue</span><span className="num">Occurrences</span><span className="num">Sessions</span><span className="num">Seen</span>
                </li>
                {list.items.map((issue) => <IssueRow key={issue.id} issue={issue} project={project} />)}
              </ul>
              {list.error && <p className="form-error" role="alert" style={{ margin: '10px 14px 0' }}>The next page could not be loaded: {list.error.message}</p>}
              <LoadMore hasMore={list.hasMore} loading={list.loadingMore} onClick={list.loadMore} shown={list.items.length} noun="issues" />
            </>
          )}
      </section>
      <Notices warnings={list.warnings} truncated={list.hasMore} truncatedText={`Showing the ${fmtInt(list.items.length)} most recently seen issues. Load more to continue.`} title="About this list" />
    </>
  );
}
