import { useState, type FormEvent } from 'react';
import { Link, useNavigate } from 'react-router';
import { api, type Release } from '../api';
import { useProject } from '../components/Shell';
import { Empty, ErrorPanel, Loading, Notices, Panel, Time } from '../components/ui';
import { fmtInt, percent } from '../lib/format';
import { paths } from '../lib/paths';
import { useQuery } from '../lib/useQuery';

export function ComparePicker({ project, releases, base, target }: { project: string; releases: Release[]; base?: string; target?: string }) {
  const navigate = useNavigate();
  // Default: the newest release against the one before it.
  const [b, setB] = useState(base ?? releases[1]?.release ?? '');
  const [t, setT] = useState(target ?? releases[0]?.release ?? '');
  const names = [...new Set([...releases.map((r) => r.release), b, t].filter(Boolean))];
  return (
    <form className="inline-form" onSubmit={(e: FormEvent) => { e.preventDefault(); if (b && t) navigate(paths.compare(project, b, t)); }}>
      <label className="field">
        <span>Base (the release you trust)</span>
        <select className="mono" value={b} onChange={(e) => setB(e.target.value)}>{names.map((n) => <option key={n} value={n}>{n}</option>)}</select>
      </label>
      <label className="field">
        <span>Target (the release you are checking)</span>
        <select className="mono" value={t} onChange={(e) => setT(e.target.value)}>{names.map((n) => <option key={n} value={n}>{n}</option>)}</select>
      </label>
      <button type="submit" className="btn btn-primary" disabled={!b || !t || b === t}>Compare releases</button>
      {b !== '' && b === t && <span className="muted" style={{ fontSize: 12.5 }}>Pick two different releases.</span>}
    </form>
  );
}

export function ReleasesPage() {
  const project = useProject();
  const q = useQuery((signal) => api.listReleases(project, { signal }), [project]);
  const releases = q.data?.data ?? [];
  return (
    <>
      <header className="page-head"><h1>Releases</h1></header>
      {q.error ? <ErrorPanel error={q.error} what="release list" onRetry={q.reload} />
        : !q.data ? <div className="panel"><Loading rows={5} label="Loading releases" /></div>
        : releases.length === 0 ? <div className="panel"><Empty title="No releases yet">A release appears when an SDK reports events with a release name.</Empty></div>
        : (
          <>
            {releases.length >= 2 && <Panel title="Compare two releases"><ComparePicker project={project} releases={releases} /></Panel>}
            <Panel title="All releases" hint="newest first, by first event seen" flush>
              <div className="table-wrap">
                <table className="data">
                  <thead><tr><th>Release</th><th>First seen</th><th>Last seen</th><th className="num">Sessions</th><th className="num">Crashed sessions</th><th className="num">Error occurrences</th></tr></thead>
                  <tbody>
                    {releases.map((r) => (
                      <tr key={r.release}>
                        <td><Link to={`${paths.issues(project)}?release=${encodeURIComponent(r.release)}`} className="mono">{r.release}</Link></td>
                        <td><Time iso={r.first_seen_at} /></td>
                        <td><Time iso={r.last_seen_at} /></td>
                        <td className="num">{fmtInt(r.sessions)}</td>
                        <td className="num">{fmtInt(r.crashed_sessions)}{r.sessions > 0 ? <span className="muted"> ({percent(r.crashed_sessions, r.sessions)})</span> : null}</td>
                        <td className="num">{fmtInt(r.error_occurrences)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </Panel>
            <Notices warnings={q.data.warnings} truncated={q.data.truncated || releases.length >= 100} truncatedText="Only the 100 newest releases are listed." title="About this list" />
          </>
        )}
    </>
  );
}
