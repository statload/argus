import { useEffect, useMemo, useState, type FormEvent, type ReactNode } from 'react';
import { Link, useParams, useSearchParams } from 'react-router';
import { api, type DependencyAlertIssue, type DependencyBucket, type DependencyIdentity, type DependencyWindow, type DependencyWindowName } from '../api';
import { useProject } from '../components/Shell';
import { Badge, Empty, ErrorPanel, Loading, Notices, Panel, StateBadge, Time } from '../components/ui';
import { fmtDuration, fmtInt, hourLabel, parseTime, plural } from '../lib/format';
import { paths } from '../lib/paths';
import { useQuery } from '../lib/useQuery';

// Captured text (`operation`, `target`, `shape`, issue titles) is untrusted application data. It is
// only ever rendered as React text nodes: no markup, no links built from it.

const WINDOWS: Array<{ name: DependencyWindowName; label: string }> = [
  { name: '1h', label: 'Last hour' },
  { name: '24h', label: 'Last 24 hours' },
  { name: '7d', label: 'Last 7 days' },
];
const SYSTEM_LABEL: Record<string, string> = { postgresql: 'PostgreSQL', redis: 'Redis', http: 'HTTP' };
export const systemLabel = (s: string): string => SYSTEM_LABEL[s] ?? s;

/** An error rate (fraction) as a percentage: `35%`, `1.5%`, `0.1%`. */
export function fmtRate(rate: number | null | undefined): string {
  if (typeof rate !== 'number' || !Number.isFinite(rate)) return '–';
  const v = rate * 100;
  if (v === 0) return '0%';
  if (v >= 10) return `${Math.round(v)}%`;
  return `${Number(v.toPrecision(2))}%`;
}

/** Latency with one decimal below 10 ms, where the API's 4.1 ms would otherwise read 4 ms. */
export function fmtMs(ms: number | null | undefined): string {
  if (typeof ms !== 'number' || !Number.isFinite(ms)) return '–';
  if (ms > 0 && ms < 10) return `${ms.toFixed(1)} ms`;
  return fmtDuration(ms);
}

/**
 * The API sends only buckets that have data. Fill the gaps with zero-call buckets on the
 * `bucket_secs` grid between `window.from` and `window.to`, so time reads left to right evenly.
 * A bucket the server sent off the grid is kept at its own (floored) slot.
 */
export function fillBuckets(series: DependencyBucket[], window: Pick<DependencyWindow, 'from' | 'to' | 'bucket_secs'>, cap = 2000): DependencyBucket[] {
  const step = window.bucket_secs * 1000;
  const from = parseTime(window.from);
  const to = parseTime(window.to);
  if (!(step > 0) || from === null || to === null || to <= from) return series;
  const slot = (t: number) => Math.floor(t / step) * step;
  const byKey = new Map<number, DependencyBucket>();
  for (const b of series) {
    const t = parseTime(b.at);
    if (t !== null) byKey.set(slot(t), b);
  }
  const keys = new Set<number>(byKey.keys());
  for (let t = slot(from); t < to && keys.size < cap; t += step) keys.add(t);
  return [...keys].sort((a, b) => a - b).map((t) => byKey.get(t) ?? { at: new Date(t).toISOString(), calls: 0, errors: 0, error_rate: null, p95_ms: null });
}

function useWindowParams(): { window: DependencyWindowName; environment: string; set: (next: { window?: string; environment?: string }) => void } {
  const [params, setParams] = useSearchParams();
  const raw = params.get('window');
  const window = (WINDOWS.some((w) => w.name === raw) ? raw : '24h') as DependencyWindowName;
  const environment = params.get('environment') ?? '';
  const set = (next: { window?: string; environment?: string }) => {
    const merged = new URLSearchParams(params);
    if (next.window !== undefined) { if (next.window && next.window !== '24h') merged.set('window', next.window); else merged.delete('window'); }
    if (next.environment !== undefined) { if (next.environment) merged.set('environment', next.environment); else merged.delete('environment'); }
    setParams(merged, { replace: true });
  };
  return { window, environment, set };
}

function WindowControls({ window, environment, set }: ReturnType<typeof useWindowParams>) {
  const [draft, setDraft] = useState(environment);
  useEffect(() => setDraft(environment), [environment]);
  const apply = (e: FormEvent) => { e.preventDefault(); set({ environment: draft.trim() }); };
  return (
    <div className="toolbar">
      <label className="field">
        <span>Time window</span>
        <select aria-label="Time window" value={window} onChange={(e) => set({ window: e.target.value })}>
          {WINDOWS.map((w) => <option key={w.name} value={w.name}>{w.label}</option>)}
        </select>
      </label>
      <form className="inline-form" onSubmit={apply}>
        <label className="field">
          <span>Environment</span>
          <input className="input mono" value={draft} onChange={(e) => setDraft(e.target.value)} placeholder="every environment" maxLength={64} autoComplete="off" />
        </label>
        <button type="submit" className="btn">Apply</button>
        {environment && <button type="button" className="btn btn-quiet" onClick={() => { setDraft(''); set({ environment: '' }); }}>Clear</button>}
      </form>
    </div>
  );
}

/** Operation and target as the readable name; the fingerprint stands in when both are missing. */
function depName(d: DependencyIdentity): string {
  const parts = [d.operation, d.target].filter((p): p is string => typeof p === 'string' && p !== '');
  return parts.length > 0 ? parts.join(' ') : d.fingerprint;
}

function Shape({ shape }: { shape: string | null }) {
  if (shape === null || shape === '') return <span className="muted">shape withheld or unknown</span>;
  return <code className="mono break dep-shape" data-testid="dep-shape">{shape}</code>;
}

function FiringBadge({ firing }: { firing: boolean }) {
  return firing ? <Badge tone="bad">Firing</Badge> : <Badge tone="good">Not firing</Badge>;
}

function AlertIssueLink({ project, issue }: { project: string; issue: DependencyAlertIssue | null }) {
  if (!issue) return null;
  return <Link to={paths.issue(project, issue.id)}>Alert issue #{issue.short_id}</Link>;
}

function windowSentence(w: DependencyWindow): string {
  return w.source === 'daily_rollups' ? 'counted from daily rollups' : w.source === 'five_minute_windows' ? 'counted from 5-minute windows' : `counted from ${w.source}`;
}

// ---- list -------------------------------------------------------------------------------------

export function DependenciesPage() {
  const project = useProject();
  const controls = useWindowParams();
  const { window, environment } = controls;
  const q = useQuery((signal) => api.listDependencies(project, { window, environment: environment || undefined }, { signal }), [project, window, environment]);
  const data = q.data?.data;
  const rows = data?.dependencies ?? [];
  const query = { window: window === '24h' ? undefined : window, environment: environment || undefined };

  return (
    <>
      <header className="page-head">
        <div>
          <h1>Dependencies</h1>
          <p className="sub">Outgoing calls the SDKs measured: databases, caches and HTTP services, grouped by call shape.</p>
        </div>
      </header>
      <section className="panel" aria-label="Dependency list">
        <div style={{ padding: '12px 14px' }}><WindowControls {...controls} /></div>
        {q.error ? <div style={{ padding: 14 }}><ErrorPanel error={q.error} what="dependency list" onRetry={q.reload} /></div>
          : !data ? <Loading rows={5} label="Loading dependencies" />
          : rows.length === 0 ? (
            <Empty title="No dependency calls in this window">
              {environment ? `No call was recorded in environment ${environment}. Check the exact name, or clear the filter.` : 'Calls appear here when a server SDK with dependency instrumentation reports them.'}
            </Empty>
          ) : (
            <div className="table-wrap" style={{ borderTop: '1px solid var(--line)' }}>
              <table className="data">
                <thead>
                  <tr><th>Dependency</th><th className="num">Calls</th><th className="num">Error rate</th><th className="num">p95</th><th>Alert</th><th className="num">Issues</th></tr>
                </thead>
                <tbody>
                  {rows.map((d) => (
                    <tr key={d.fingerprint}>
                      <td style={{ minWidth: 260 }}>
                        <div><Badge tone="outline" plain>{systemLabel(d.system)}</Badge> <Link to={paths.dependency(project, d.fingerprint, query)} className="break">{depName(d)}</Link></div>
                        <div className="cell-sub"><Shape shape={d.shape} /></div>
                      </td>
                      <td className="num">{fmtInt(d.calls)}<div className="cell-sub">{plural(d.errors, 'error')}</div></td>
                      <td className="num">{d.error_rate !== null && d.error_rate > 0 ? <b>{fmtRate(d.error_rate)}</b> : fmtRate(d.error_rate)}</td>
                      <td className="num">{fmtMs(d.p95_ms)}<div className="cell-sub">p50 {fmtMs(d.p50_ms)}</div></td>
                      <td>
                        <FiringBadge firing={d.firing} />
                        {d.firing_rules.length > 0 && <div className="cell-sub break">{d.firing_rules.map((r) => r.name).join(', ')}</div>}
                        {d.alert_issue && <div className="cell-sub"><AlertIssueLink project={project} issue={d.alert_issue} /></div>}
                      </td>
                      <td className="num">{d.issues > 0 ? <b>{fmtInt(d.issues)}</b> : '0'}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        {data && (
          <p className="muted" style={{ padding: '10px 14px', fontSize: 12.5 }}>
            <Time iso={data.window.from} mode="abs" /> to <Time iso={data.window.to} mode="abs" />, {windowSentence(data.window)}
            {data.environment ? <>; environment <span className="mono">{data.environment}</span>{data.environment_applied ? '' : ' (not applied)'}</> : '; every environment'}.
            {data.note ? ` ${data.note}` : ''}
          </p>
        )}
      </section>
      {q.data && (
        <Notices
          warnings={q.data.warnings}
          truncated={q.data.truncated || q.data.coverage.capped === true}
          truncatedText={`Only the ${fmtInt(q.data.coverage.fingerprints ?? rows.length)} busiest call shapes are listed.`}
          title="About this list"
        />
      )}
    </>
  );
}

// ---- detail -----------------------------------------------------------------------------------

const CH = 84;
const CTOP = 18;
const CBASE = CH - 1;

/** Calls per bucket as columns, errors as the red part of each column. Gaps are zero-call buckets. */
function DependencyChart({ buckets, bucketSecs }: { buckets: DependencyBucket[]; bucketSecs: number }) {
  const { max, calls, errors, peak } = useMemo(() => {
    let max = 0, calls = 0, errors = 0, peak = 0;
    buckets.forEach((b, i) => {
      calls += b.calls;
      errors += b.errors;
      if (b.calls > max) { max = b.calls; peak = i; }
    });
    return { max, calls, errors, peak };
  }, [buckets]);
  if (buckets.length === 0 || max === 0) return <p className="muted">No calls in this window.</p>;
  const step = 100 / buckets.length;
  const barW = step * (buckets.length > 80 ? 0.7 : 0.82);
  const scale = (n: number) => (n <= 0 ? 0 : Math.max(2, (n / max) * (CBASE - CTOP)));
  const unit = bucketSecs >= 86_400 ? 'day' : bucketSecs >= 3600 ? `${bucketSecs / 3600} h` : `${Math.round(bucketSecs / 60)} min`;
  return (
    <figure className="chart">
      <svg height={CH} role="img" aria-label={`Calls per ${unit}: ${fmtInt(calls)} calls and ${fmtInt(errors)} errors in ${buckets.length} buckets, peak ${fmtInt(max)} calls at ${hourLabel(buckets[peak]!.at)}.`}>
        {buckets.map((b, i) => {
          const x = `${i * step + (step - barW) / 2}%`;
          if (b.calls === 0) return <rect key={b.at} className="bar zero" data-testid="dep-bucket" x={x} y={CBASE - 1} width={`${barW}%`} height={1} />;
          const h = scale(b.calls);
          const eh = Math.min(h, scale(b.errors));
          return (
            <g key={b.at} data-testid="dep-bucket">
              <rect className="bar" x={x} y={CBASE - h} width={`${barW}%`} height={h + 4} rx={2} />
              {eh > 0 && <rect className="bar err" x={x} y={CBASE - eh} width={`${barW}%`} height={eh + 1} />}
            </g>
          );
        })}
        <line className="axis" x1="0" x2="100%" y1={CBASE + 0.5} y2={CBASE + 0.5} />
      </svg>
      <figcaption className="chart-read">
        <span>{hourLabel(buckets[0]!.at)} to {hourLabel(buckets[buckets.length - 1]!.at)}</span>
        <span className="muted">one column per {unit}; red: calls that failed</span>
      </figcaption>
    </figure>
  );
}

function AlertStateBadge({ state }: { state: string }) {
  return state === 'firing' ? <Badge tone="bad">Firing</Badge> : state === 'ok' ? <Badge tone="good">OK</Badge> : <Badge>{state}</Badge>;
}

export function DependencyPage() {
  const project = useProject();
  const fingerprint = useParams().fingerprint ?? '';
  const controls = useWindowParams();
  const { window, environment } = controls;
  const q = useQuery((signal) => api.getDependency(project, fingerprint, { window, environment: environment || undefined }, { signal }), [project, fingerprint, window, environment]);
  const listLink = paths.dependencies(project, { window: window === '24h' ? undefined : window, environment: environment || undefined });

  const head = (sub?: ReactNode) => (
    <header className="page-head">
      <div>
        <p className="sub"><Link to={listLink}>Dependencies</Link></p>
        <h1>Dependency</h1>
        {sub}
      </div>
    </header>
  );

  if (q.error) return <>{head()}<WindowControls {...controls} /><ErrorPanel error={q.error} what="dependency" onRetry={q.reload} /></>;
  if (!q.data) return <>{head()}<div className="panel"><Loading rows={6} label="Loading dependency" /></div></>;

  const d = q.data.data;
  const buckets = fillBuckets(d.series, d.window);
  const t = d.totals;
  const baseline = d.baseline;

  return (
    <>
      {head(<p className="sub"><Badge tone="outline" plain>{systemLabel(d.system)}</Badge> <span className="break">{depName(d)}</span></p>)}
      <section className="panel" aria-label="Call shape">
        <div className="panel-body">
          <Shape shape={d.shape} />
          <div className="cell-sub mono break">{d.fingerprint}</div>
        </div>
      </section>
      <WindowControls {...controls} />
      <Notices warnings={q.data.warnings} truncated={q.data.truncated} title="About this dependency" />

      <section className="panel" aria-label="Totals">
        <dl className="figures" style={{ marginTop: 0, borderTop: 0, borderRadius: 'var(--r-m)', overflow: 'hidden' }}>
          <div><dt>Calls</dt><dd>{fmtInt(t.calls)}</dd></div>
          <div><dt>Errors</dt><dd>{fmtInt(t.errors)}</dd></div>
          <div><dt>Error rate</dt><dd>{fmtRate(t.error_rate)}</dd></div>
          <div><dt>p50</dt><dd>{fmtMs(t.p50_ms)}</dd></div>
          <div><dt>p95</dt><dd>{fmtMs(t.p95_ms)}</dd></div>
        </dl>
      </section>

      <Panel title="Calls over time" hint={<><Time iso={d.window.from} mode="abs" /> to <Time iso={d.window.to} mode="abs" />, {windowSentence(d.window)}{d.environment ? `; environment ${d.environment}${d.environment_applied ? '' : ' (not applied)'}` : ''}</>}>
        <DependencyChart buckets={buckets} bucketSecs={d.window.bucket_secs} />
      </Panel>

      <div className="grid-2">
        <Panel title="Alert rules" hint="dependency rules that evaluated this call" flush>
          {d.alerts.length === 0 ? <p className="muted" style={{ padding: '0 14px 14px' }}>No dependency alert rule has evaluated this call. <Link to={paths.alerts(project)}>Create one</Link>.</p> : (
            <div className="table-wrap">
              <table className="data">
                <thead><tr><th>Rule</th><th>State</th><th className="num">Last window</th><th>Evaluated</th></tr></thead>
                <tbody>
                  {d.alerts.map((a) => (
                    <tr key={a.rule_id}>
                      <td><span className="break">{a.rule_name}</span>{a.since && <div className="cell-sub">since <Time iso={a.since} /></div>}</td>
                      <td><AlertStateBadge state={a.state} /></td>
                      <td className="num">{fmtInt(a.calls)} calls<div className="cell-sub">{fmtRate(a.error_rate)} errors · p95 {fmtMs(a.p95_ms)}</div></td>
                      <td><Time iso={a.evaluated_at} /></td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
          {d.alert_issue && (
            <p style={{ padding: '10px 14px' }}>
              <Link to={paths.issue(project, d.alert_issue.id)}>#{d.alert_issue.short_id} {d.alert_issue.title ?? 'Alert issue'}</Link> <StateBadge state={d.alert_issue.state} />
            </p>
          )}
        </Panel>

        <Panel title="Linked issues" hint="issues whose occurrences had this call on the causal path" flush>
          {d.issues.length === 0 ? <p className="muted" style={{ padding: '0 14px 14px' }}>No issue is linked to this call.</p> : (
            <div className="table-wrap">
              <table className="data">
                <thead><tr><th>Issue</th><th>State</th><th className="num">Occurrences</th></tr></thead>
                <tbody>
                  {d.issues.map((i) => (
                    <tr key={i.id}>
                      <td><Link to={paths.issue(project, i.id)} className="break">#{i.short_id} {i.title}</Link></td>
                      <td><StateBadge state={i.state} /></td>
                      <td className="num">{fmtInt(i.occurrences)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </Panel>
      </div>

      <Panel title="Baseline" hint={baseline ? `SDK call statistics over ${baseline.window_days} days` : undefined} flush>
        {!baseline ? <p className="muted" style={{ padding: '0 14px 14px' }}>No SDK call statistics for this call in the baseline period, so there is nothing to compare with.</p> : (
          <div className="table-wrap">
            <table className="data" aria-label="Baseline by release">
              <thead><tr><th>Release</th><th className="num">Calls</th><th className="num">Errors</th><th className="num">Error rate</th><th className="num">p50</th><th className="num">p95</th><th>Last day</th></tr></thead>
              <tbody>
                <tr>
                  <td><b>All releases</b></td>
                  <td className="num">{fmtInt(baseline.calls)}</td>
                  <td className="num">{fmtInt(baseline.errors)}</td>
                  <td className="num">{fmtRate(baseline.error_rate)}</td>
                  <td className="num">{fmtMs(baseline.p50_ms)}</td>
                  <td className="num">{fmtMs(baseline.p95_ms)}</td>
                  <td />
                </tr>
                {baseline.by_release.map((r, i) => (
                  <tr key={`${r.release ?? 'none'}-${i}`}>
                    <td className="mono break">{r.release ?? <span className="muted">no release</span>}</td>
                    <td className="num">{fmtInt(r.calls)}</td>
                    <td className="num">{fmtInt(r.errors)}</td>
                    <td className="num">{fmtRate(r.error_rate)}</td>
                    <td className="num">{fmtMs(r.p50_ms)}</td>
                    <td className="num">{fmtMs(r.p95_ms)}</td>
                    <td className="mono">{r.last_day ?? <span className="muted">–</span>}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Panel>

      {d.cannot_conclude.length > 0 && (
        <Panel title="What this cannot tell you">
          <ul className="dep-notes">{d.cannot_conclude.map((c) => <li key={c}>{c}</li>)}</ul>
        </Panel>
      )}
    </>
  );
}
