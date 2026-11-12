import { Link, useSearchParams } from 'react-router';
import { api, type CompareClass, type CompareIssue, type CompareSide } from '../api';
import { useProject } from '../components/Shell';
import { Badge, Empty, ErrorPanel, Loading, Notices, Panel, ProvisionalBadge, StateBadge, Time } from '../components/ui';
import { fmtInt, percent, shortTime } from '../lib/format';
import { paths } from '../lib/paths';
import { useQuery } from '../lib/useQuery';
import { ComparePicker } from './ReleasesPage';

const GROUPS: Array<{ key: CompareClass; title: string; hint: string }> = [
  { key: 'new_in_target', title: 'New in target', hint: 'first ever seen in the target release' },
  { key: 'only_in_target', title: 'Only in target', hint: 'seen in the target but not the base in this window; known from an earlier release' },
  { key: 'regressed', title: 'Regressed', hint: 'in both releases, and came back after being resolved' },
  { key: 'in_both', title: 'In both', hint: 'seen in the base and the target' },
  { key: 'only_in_base', title: 'Only in base', hint: 'seen in the base, not in the target in this window' },
];

function SidePanel({ side, role }: { side: CompareSide; role: 'Base' | 'Target' }) {
  return (
    <Panel title={<>{role} <span className="mono" style={{ fontWeight: 500 }}>{side.release}</span></>} hint={side.first_seen_at ? <>first seen <Time iso={side.first_seen_at} /></> : 'never seen by this project'}>
      <dl className="kv">
        <dt>Sessions</dt><dd className="num" style={{ textAlign: 'left' }}><b>{fmtInt(side.sessions)}</b></dd>
        <dt>Crashed sessions</dt>
        <dd><b>{fmtInt(side.crashed_sessions)}</b>{side.sessions > 0 ? <span className="muted"> ({percent(side.crashed_sessions, side.sessions)} of sessions)</span> : <span className="muted"> (no sessions, so no rate)</span>}</dd>
      </dl>
    </Panel>
  );
}

function Delta({ issue, max }: { issue: CompareIssue; max: number }) {
  return (
    <span className="delta" aria-hidden="true" title={`base ${issue.base_count}, target ${issue.target_count}`}>
      <span className="b" style={{ width: `${(issue.base_count / max) * 100}%` }} />
      <span className="t" style={{ width: `${(issue.target_count / max) * 100}%` }} />
    </span>
  );
}

export function ReleaseComparePage() {
  const project = useProject();
  const [params] = useSearchParams();
  const base = params.get('base') ?? '';
  const target = params.get('target') ?? '';
  const releases = useQuery((signal) => api.listReleases(project, { signal }), [project]);
  const q = useQuery((signal) => api.compareReleases(project, { base, target }, { signal }), [project, base, target], base !== '' && target !== '');

  const data = q.data?.data;
  const max = Math.max(1, ...(data?.issues ?? []).flatMap((i) => [i.base_count, i.target_count]));
  const cov = q.data?.coverage;

  return (
    <>
      <header className="page-head">
        <div>
          <nav className="crumbs" aria-label="Breadcrumb"><Link to={paths.releases(project)}>Releases</Link><span aria-hidden="true">/</span><span>Compare</span></nav>
          <h1>Compare releases</h1>
        </div>
      </header>
      <Panel title="Releases to compare">
        {releases.data ? <ComparePicker key={`${base}|${target}`} project={project} releases={releases.data.data} base={base || undefined} target={target || undefined} /> : releases.error ? <p className="muted">The release list could not be loaded ({releases.error.code}).</p> : <Loading rows={1} />}
      </Panel>

      {base === '' || target === '' ? <div className="panel"><Empty title="Pick a base and a target">The comparison lists which issues are new in the target, which exist in both, and which disappeared.</Empty></div>
        : q.error ? <ErrorPanel error={q.error} what="comparison" onRetry={q.reload} />
        : !q.data || !data ? <div className="panel"><Loading rows={6} label="Comparing releases" /></div>
        : (
          <>
            <Notices
              warnings={q.data.warnings}
              truncated={q.data.truncated}
              truncatedText={`Showing ${fmtInt(data.issues.length)} of ${fmtInt(data.issue_groups_total)} issues seen in either release, ordered by occurrences in the target.`}
              title="Read before comparing"
            />
            <div className="grid-2">
              <SidePanel side={data.base} role="Base" />
              <SidePanel side={data.target} role="Target" />
            </div>
            {typeof cov?.from === 'string' && typeof cov?.to === 'string' && (
              <p className="muted" style={{ fontSize: 12.5 }}>Window: {shortTime(cov.from)} to {shortTime(cov.to)}. {typeof cov.session_counts === 'string' ? `Session counts are ${cov.session_counts}.` : ''}</p>
            )}
            {data.issues.length === 0 && <div className="panel"><Empty title="No issues in either release">No error occurrence was recorded for these two releases in the window.</Empty></div>}
            {GROUPS.map((g) => {
              const issues = data.issues.filter((i) => i.classification === g.key);
              if (issues.length === 0) return null;
              return (
                <section key={g.key} className="panel compare-group" aria-label={g.title}>
                  <div className="panel-head"><h3>{g.title} <Badge plain>{issues.length}</Badge> <span className="hint">{g.hint}</span></h3></div>
                  <div className="table-wrap panel-flush">
                    <table className="data">
                      <thead><tr><th>Issue</th><th className="num">Base occurrences</th><th className="num">Target occurrences</th><th className="bars">Raw counts</th><th className="num">Base sessions</th><th className="num">Target sessions</th></tr></thead>
                      <tbody>
                        {issues.map((i) => (
                          <tr key={i.issue_id}>
                            <td>
                              <Link to={paths.issue(project, i.short_id)} className="issue-title">{i.title}</Link>
                              <div className="issue-culprit mono">{i.culprit ?? 'culprit unknown'}</div>
                              <div className="tags" style={{ marginTop: 4 }}><span className="mono muted" style={{ fontSize: 12 }}>#{i.short_id}</span><StateBadge state={i.state} />{i.provisional && <ProvisionalBadge />}</div>
                            </td>
                            <td className="num">{fmtInt(i.base_count)}</td>
                            <td className="num"><b>{fmtInt(i.target_count)}</b></td>
                            <td><Delta issue={i} max={max} /></td>
                            <td className="num">{fmtInt(i.base_sessions)}</td>
                            <td className="num">{fmtInt(i.target_sessions)}</td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                </section>
              );
            })}
            {data.issues.some((i) => !GROUPS.some((g) => g.key === i.classification)) && <p className="muted">Some issues carry a classification this dashboard does not know and are not listed.</p>}
          </>
        )}
    </>
  );
}
