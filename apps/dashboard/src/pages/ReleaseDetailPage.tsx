import { Link, useParams } from 'react-router';
import { api, type FixVerification, type Release, type ReleaseAdoption, type ReleaseHealth, type ReleaseScope, type ReleaseVerdictIssue } from '../api';
import { ReleaseMonitoringSection } from '../components/ReleaseMonitoring';
import { useProject } from '../components/Shell';
import { Badge, Disclosure, Empty, ErrorPanel, Loading, Mono, Notices, Panel, PlatformTag, Time } from '../components/ui';
import { fmtInt } from '../lib/format';
import { ADOPTION_STAGE, COMPARISON_STATUS, HEALTH_LABEL, HEALTH_REASON, REGRESSION_STATUS, SIGNAL_LABEL, VERDICT_LABEL, VERIFY_STATE, fixStageTone, healthTone } from '../lib/plain';
import { paths } from '../lib/paths';
import { useQuery } from '../lib/useQuery';

export function AdoptionCell({ a }: { a: ReleaseAdoption | null | undefined }) {
  if (!a || a.share === null) return <span className="muted">unknown</span>;
  const pct = Math.round(a.share * 100);
  return (
    <span className="nowrap" title={`${fmtInt(a.release)} of ${fmtInt(a.all_releases)} ${a.basis} in the last ${a.window_hours} hours`}>
      <span className="adopt" aria-hidden="true"><span style={{ width: `${pct}%` }} /></span> {pct} % <span className="muted">· {ADOPTION_STAGE[a.stage] ?? a.stage}</span>
    </span>
  );
}

/** Release health in one word (docs/adr/0030): a regression, or one of the four things that look like one. */
export function HealthBadge({ h }: { h: ReleaseHealth }) {
  return <Badge tone={healthTone(h.state)}>{HEALTH_LABEL[h.state] ?? h.state}</Badge>;
}

/** The badge with its sentence and the reasons, in plain words. */
function HealthLine({ h }: { h: ReleaseHealth }) {
  const reasons = h.reasons.map((r) => HEALTH_REASON[r] ?? r);
  return (
    <div role="status" aria-label="Release health">
      <HealthBadge h={h} />
      <div className="cell-sub">{h.summary}{reasons.length > 0 && <> Why: {reasons.join('; ')}.</>}</div>
    </div>
  );
}

/** A release's regression status in a few words, from the list row. */
export function RegressionSummary({ r }: { r: Release & { regressions?: Array<{ status: string; counts: Record<string, number> }> } }) {
  // The server's one word per scope wins when it has it: the worst of the scopes.
  const order = ['regressed', 'incident', 'telemetry_loss', 'low_traffic', 'no_baseline', 'healthy', 'pending'];
  const worst = (r.health ?? []).map((x) => x.health).sort((a, b) => order.indexOf(a.state) - order.indexOf(b.state))[0];
  if (worst) return <HealthBadge h={worst} />;
  const rows = r.regressions ?? [];
  if (rows.length === 0) return <span className="muted">not checked</span>;
  const n = (k: string) => rows.reduce((s, x) => s + (x.counts[k] ?? 0), 0);
  const bad = n('introduced') + n('escalated') + n('regressed');
  if (bad > 0) return <Badge tone="bad">{fmtInt(bad)} {bad === 1 ? 'issue' : 'issues'} new or worse</Badge>;
  const evaluated = rows.some((x) => x.status === 'evaluated');
  return evaluated ? <Badge tone="good">Nothing new or worse</Badge> : <span className="muted">{REGRESSION_STATUS[rows[0]!.status] ?? rows[0]!.status}</span>;
}

function VerdictRows({ project, rows }: { project: string; rows: ReleaseVerdictIssue[] }) {
  return (
    <ul className="stack-gap" style={{ gap: 8 }}>
      {rows.map((i) => (
        <li key={i.issue_id + i.verdict}>
          <div className="tags"><Badge tone="bad">{VERDICT_LABEL[i.verdict] ?? i.verdict}</Badge><Link to={paths.issue(project, i.short_id)} className="strong-link">#{i.short_id} {i.title}</Link></div>
          <div className="cell-sub">
            {fmtInt(i.occurrences)} occurrences · {fmtInt(i.sessions_affected)} sessions
            {i.evidence?.target && <> · {fmtInt(i.evidence.target.affected)} of {fmtInt(i.evidence.target.exposure)} here</>}
            {i.evidence?.baseline && <> against {fmtInt(i.evidence.baseline.affected)} of {fmtInt(i.evidence.baseline.exposure)} in <Mono>{i.evidence.baseline.release ?? 'the earlier release'}</Mono></>}
          </div>
        </li>
      ))}
    </ul>
  );
}

function ScopePanel({ project, s }: { project: string; s: ReleaseScope }) {
  const bad = [...s.introduced, ...s.escalated, ...s.regressed];
  return (
    <Panel title={<span className="tags"><PlatformTag platform={s.platform} />{s.environment && <Badge tone="outline" plain>{s.environment}</Badge>}</span>} hint={s.baseline_release ? `compared with ${s.baseline_release}` : 'no earlier release to compare with'}>
      <div className="stack-gap" style={{ gap: 10 }}>
        {s.health && <HealthLine h={s.health} />}
        <div><span className="muted" style={{ fontSize: 12.5 }}>Users on this release: </span><AdoptionCell a={s.adoption} /></div>
        {bad.length > 0 ? <VerdictRows project={project} rows={bad} /> : <p className="dim">{s.baseline_release ? 'No issue is new or worse than in the earlier release, at the stated thresholds.' : 'There is no earlier release of this platform and environment to compare with yet.'}</p>}
        {s.first_seen_unconfirmed.length > 0 && (
          <Disclosure title="First seen here, not confirmed" hint={`${s.first_seen_unconfirmed.length} issues with too little traffic to judge`}>
            <VerdictRows project={project} rows={s.first_seen_unconfirmed} />
          </Disclosure>
        )}
        {(s.observation_open || s.evaluation_pending) && <p className="cell-sub">Still being watched: verdicts can change while the release gains users.</p>}
      </div>
    </Panel>
  );
}

export function FixVerificationList({ project, rows }: { project: string; rows: FixVerification[] }) {
  if (rows.length === 0) return <Empty title="No fix to verify">When an issue is resolved in a release, Argus watches that release and says whether the error stays away.</Empty>;
  return (
    <div className="table-wrap">
      <table className="data">
        <thead><tr><th>Issue</th><th>Fixed in</th><th>Status</th><th className="num">Seen since the fix</th></tr></thead>
        <tbody>
          {rows.map((v) => (
            <tr key={v.issue_id}>
              <td><Link to={paths.issue(project, v.short_id)}>#{v.short_id} {v.title}</Link>{v.fix_attempt?.pr_url && <div className="cell-sub mono break">{v.fix_attempt.pr_url}</div>}</td>
              <td>{v.fix_release ? <Link className="mono" to={paths.release(project, v.fix_release)}>{v.fix_release}</Link> : <span className="muted">not named</span>}</td>
              <td><Badge tone={fixStageTone(v.state ?? '')}>{VERIFY_STATE[v.state ?? ''] ?? v.state ?? 'unknown'}</Badge>{v.reason && <div className="cell-sub">{v.reason}</div>}</td>
              <td className="num">{typeof v.required_exposure === 'number' ? `${fmtInt(v.exposure_since_fix ?? 0)} of ${fmtInt(v.required_exposure)}` : '–'}<div className="cell-sub">{v.basis ?? ''}</div></td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

export function ReleaseDetailPage() {
  const project = useProject();
  const { release = '' } = useParams();
  const reg = useQuery((s) => api.releaseRegressions(project, release, { signal: s }), [project, release]);
  const flows = useQuery((s) => api.releaseFlowImpact(project, release, { signal: s }), [project, release]);
  const commits = useQuery((s) => api.releaseCommits(project, release, { signal: s }), [project, release]);
  const fixes = useQuery((s) => api.fixVerifications(project, { signal: s }), [project]);
  const fixedHere = (fixes.data?.data ?? []).filter((v) => v.fix_release === release);

  return (
    <>
      <header className="page-head">
        <div style={{ minWidth: 0 }}>
          <nav className="crumbs" aria-label="Breadcrumb"><Link to={paths.releases(project)}>Releases</Link><span aria-hidden="true">/</span><span className="mono">{release}</span></nav>
          <h1 className="mono">{release}</h1>
          {reg.data?.data.first_seen_at && <p className="sub">First seen <Time iso={reg.data.data.first_seen_at} /></p>}
        </div>
        <div className="actions">
          <Link className="btn" to={`${paths.issues(project)}?release=${encodeURIComponent(release)}`}>Issues in this release</Link>
        </div>
      </header>

      <ReleaseMonitoringSection project={project} release={release} />

      <h2 className="section-h">What this release broke</h2>
      {reg.error ? <ErrorPanel error={reg.error} what="release" onRetry={reg.reload} />
        : !reg.data ? <div className="panel"><Loading rows={4} label="Loading release verdicts" /></div>
        : reg.data.data.scopes.length === 0 ? <div className="panel"><Empty title="Not checked yet">No events of this release have been evaluated. Verdicts appear once the release has traffic.</Empty></div>
        : <div className="grid-2">{reg.data.data.scopes.map((s, i) => <ScopePanel key={i} project={project} s={s} />)}</div>}

      <Panel title="Flows in this release" hint="did users finish what they started, compared with the release before">
        {flows.error ? <ErrorPanel error={flows.error} what="flow impact" onRetry={flows.reload} />
          : !flows.data ? <Loading rows={3} label="Loading flows" />
          : (() => {
            const rows = flows.data.data.scopes.flatMap((s) => s.flows.map((f) => ({ s, f })));
            if (rows.length === 0) return <p className="dim">No flow ran in this release.</p>;
            return (
              <div className="table-wrap">
                <table className="data">
                  <thead><tr><th>Flow</th><th>Fails</th><th>Abandoned</th><th>Time</th></tr></thead>
                  <tbody>
                    {rows.map(({ f }, i) => {
                      const key = Object.values(f.comparisons).find((c) => c)?.key ?? `flow ${i + 1}`;
                      const cell = (name: string) => {
                        const c = f.comparisons[name];
                        const st = c?.status === 'judged' ? c.finding ?? 'not_worse' : c?.status;
                        if (!c) return <span className="muted">–</span>;
                        return <Badge tone={c.regressed ? 'bad' : st === 'not_worse' || st === 'better' ? 'good' : 'neutral'} title={SIGNAL_LABEL[c.signal] ?? c.signal}>{c.regressed ? 'Worse' : COMPARISON_STATUS[st ?? ''] ?? st}</Badge>;
                      };
                      return (
                        <tr key={i}>
                          <td><Link to={paths.flow(project, key)}>{key}</Link>{f.after && <div className="cell-sub">{fmtInt(f.after.runs.started)} runs, {fmtInt(f.after.runs.failed)} failed</div>}</td>
                          <td>{cell('failure')}</td><td>{cell('abandonment')}</td><td>{cell('duration')}</td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            );
          })()}
      </Panel>

      <div className="grid-2">
        <Panel title="Fixes shipped in this release" hint="does the error stay away">
          {fixes.error ? <ErrorPanel error={fixes.error} what="fix verification" onRetry={fixes.reload} />
            : !fixes.data ? <Loading rows={2} label="Loading fixes" />
            : <FixVerificationList project={project} rows={fixedHere} />}
        </Panel>
        <Panel title="Changes in this release" hint="as the build uploaded them">
          {commits.error ? (commits.error.status === 404 ? <p className="dim">The build of this release sent no commit list, so changes and code owners are unknown for it. The build step `argus-build commits` sends it.</p> : <ErrorPanel error={commits.error} what="commit list" onRetry={commits.reload} />)
            : !commits.data ? <Loading rows={3} label="Loading commits" />
            : !commits.data.data.recorded ? <p className="dim">The build of this release sent no commit list, so changes and code owners are unknown for it.</p>
            : (
              <div className="stack-gap" style={{ gap: 8 }}>
                <p className="cell-sub">{fmtInt(commits.data.data.commits)} commits{commits.data.data.range && !commits.data.data.range.complete ? ` (list incomplete: ${commits.data.data.range.reason ?? 'reason not given'})` : ''}</p>
                <ul className="suspects">
                  {commits.data.data.commit_list.slice(0, 20).map((c) => (
                    <li key={c.sha}><Mono>{c.sha.slice(0, 10)}</Mono> <span className="break">{c.subject ?? ''}</span><div className="cell-sub">{c.author?.name ?? 'author not sent'}{c.committed_at ? <> · <Time iso={c.committed_at} /></> : null}</div></li>
                  ))}
                </ul>
              </div>
            )}
        </Panel>
      </div>
      {reg.data && <Notices warnings={reg.data.warnings} title="About these verdicts" />}
    </>
  );
}
