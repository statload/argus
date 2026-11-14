import { Link, useParams } from 'react-router';
import { useState } from 'react';
import { api, type FlowCounts, type FlowRun, type FlowSignal, type FlowTimeout } from '../api';
import { useAuth } from '../auth';
import { useProject } from '../components/Shell';
import { Badge, Empty, ErrorPanel, Loading, Mono, Notices, Panel, SegmentBar, Time, type Segment } from '../components/ui';
import { fmtDuration, fmtInt, fmtSeconds, percent } from '../lib/format';
import { FLOW_HEALTH, OUTCOME_LABEL, SIGNAL_LABEL, flowHealthTone } from '../lib/plain';
import { paths } from '../lib/paths';
import { useQuery } from '../lib/useQuery';

/** Completed / failed / abandoned / cancelled / still running, as one bar. */
function runSegments(r: FlowCounts): Segment[] {
  return [
    { key: 'completed', label: OUTCOME_LABEL.completed!, count: r.completed, tone: 'good' },
    { key: 'failed', label: OUTCOME_LABEL.failed!, count: r.failed, tone: 'bad' },
    { key: 'abandoned', label: OUTCOME_LABEL.abandoned!, count: r.abandoned, tone: 'warn', help: 'Started, and no result arrived within the timeout' },
    { key: 'cancelled', label: OUTCOME_LABEL.cancelled!, count: r.cancelled, tone: 'neutral' },
    { key: 'open', label: OUTCOME_LABEL.open!, count: r.open ?? 0, tone: 'soft', help: 'Started recently; the timeout has not passed yet' },
  ];
}

function SignalLine({ project, s }: { project: string; s: FlowSignal }) {
  return (
    <li>
      <Badge tone="bad">{SIGNAL_LABEL[s.signal] ?? s.signal}</Badge>{' '}
      {s.release && <Mono>{s.release}</Mono>}{' '}
      {s.short_id ? <Link to={paths.issue(project, s.short_id)}>#{s.short_id} {s.title}</Link> : s.title}
      {s.opened_at && <span className="muted"> · since <Time iso={s.opened_at} /></span>}
    </li>
  );
}

export function FlowsPage() {
  const project = useProject();
  const q = useQuery((signal) => api.listFlows(project, { signal }), [project]);
  const flows = q.data?.data.flows ?? [];
  return (
    <>
      <header className="page-head">
        <div>
          <h1>Flows</h1>
          <p className="sub">The things users try to do — checkout, sign-up, submitting an offer — and how often they finish.</p>
        </div>
      </header>
      {q.error ? <ErrorPanel error={q.error} what="flow list" onRetry={q.reload} />
        : !q.data ? <div className="panel"><Loading rows={5} label="Loading flows" /></div>
        : flows.length === 0 ? (
          <div className="panel">
            <Empty title="No flows yet">
              A flow appears when the app marks the start and the end of something a user does (startOperation in the SDK). Until then Argus can show errors, but not how many users got stuck.
            </Empty>
          </div>
        ) : (
          <>
            {q.data.data.open_signals.length > 0 && (
              <Panel title="Getting worse now" hint="open incidents of a flow">
                <ul className="stack-gap" style={{ gap: 6, fontSize: 13.5 }}>{q.data.data.open_signals.map((s, i) => <SignalLine key={i} project={project} s={s} />)}</ul>
              </Panel>
            )}
            <section className="panel" aria-label="Flows">
              <ul className="flow-list">
                <li className="list-head" aria-hidden="true"><span>Flow</span><span>Runs in the last 24 hours</span><span className="num">Finished</span><span className="num">Typical time</span></li>
                {flows.map((f) => (
                  <li key={f.flow}>
                    <div>
                      <Link className="flow-name" to={paths.flow(project, f.flow)}>{f.flow}</Link>
                      <div className="tags" style={{ marginTop: 5 }}>
                        <Badge tone={flowHealthTone(f.health)}>{FLOW_HEALTH[f.health] ?? f.health}</Badge>
                        {f.critical && <Badge tone="outline" plain>critical</Badge>}
                        {Object.entries(f.failed_codes).slice(0, 2).map(([code, n]) => <span key={code} className="muted" style={{ fontSize: 12.5 }}><Mono>{code}</Mono> ×{fmtInt(n)}</span>)}
                      </div>
                    </div>
                    <div><SegmentBar label={`Runs of ${f.flow}`} segments={runSegments(f.runs)} showLegend={false} /><div className="cell-sub">{fmtInt(f.runs.started)} started · {fmtInt(f.runs.failed)} failed · {fmtInt(f.runs.abandoned)} abandoned</div></div>
                    <div className="num"><b>{f.rates.completion === null ? '–' : `${Math.round(f.rates.completion * 100)} %`}</b></div>
                    <div className="num">{fmtDuration(f.duration_ms?.p50 ?? null)}</div>
                  </li>
                ))}
              </ul>
            </section>
            <Notices warnings={q.data.warnings} title="About these flows" />
          </>
        )}
    </>
  );
}

function RunRow({ project, r }: { project: string; r: FlowRun }) {
  return (
    <tr>
      <td><Badge tone={r.outcome === 'failed' ? 'bad' : r.outcome === 'abandoned' ? 'warn' : 'neutral'}>{OUTCOME_LABEL[r.outcome] ?? r.outcome}</Badge>{r.error_code && <div className="cell-sub mono">{r.error_code}</div>}</td>
      <td>{r.stopped_at?.step ? <span className="step">{r.stopped_at.step}</span> : <span className="muted">{r.start_event_seen ? 'no step after the start' : 'start not received'}</span>}<div className="cell-sub">{fmtInt(r.steps)} {r.steps === 1 ? 'step' : 'steps'} seen</div></td>
      <td>{r.started_at ? <Time iso={r.started_at} /> : <span className="muted">unknown</span>}<div className="cell-sub">{r.duration_ms !== null ? `after ${fmtDuration(r.duration_ms)}` : ''}</div></td>
      <td>{r.release ? <Mono>{r.release}</Mono> : <span className="muted">none</span>}</td>
      <td>
        {r.session_id ? <Link to={paths.session(project, r.session_id)}>Session</Link> : <span className="muted">no session</span>}
        {' · '}<Link to={paths.operation(project, r.operation_id)}>Run</Link>
        {r.linked_errors.length > 0 && <div className="cell-sub">{fmtInt(r.linked_errors.length)} linked {r.linked_errors.length === 1 ? 'error' : 'errors'}</div>}
      </td>
    </tr>
  );
}

export function FlowPage() {
  const project = useProject();
  const { name = '' } = useParams();
  const q = useQuery((signal) => api.getFlow(project, name, { signal }), [project, name]);
  if (q.error) return <ErrorPanel error={q.error} what="flow" onRetry={q.reload} />;
  if (!q.data) return <div className="panel"><Loading rows={6} label="Loading flow" /></div>;
  const f = q.data.data;
  const t = f.totals;
  return (
    <>
      <header className="page-head">
        <div style={{ minWidth: 0 }}>
          <nav className="crumbs" aria-label="Breadcrumb"><Link to={paths.flows(project)}>Flows</Link><span aria-hidden="true">/</span><span>{f.flow}</span></nav>
          <h1>{f.flow}</h1>
          <div className="tags" style={{ marginTop: 6 }}>{f.critical && <Badge tone="outline" plain>critical</Badge>}<span className="muted" style={{ fontSize: 12.5 }}>from <Time iso={f.window.from} /> to <Time iso={f.window.to} /></span></div>
        </div>
      </header>
      <section className="panel" aria-label="Totals">
        <dl className="figures" style={{ marginTop: 0, borderTop: 0, borderRadius: 'var(--r-m)' }}>
          <div><dt>Started</dt><dd>{fmtInt(t.runs.started)}</dd></div>
          <div><dt>Finished</dt><dd>{fmtInt(t.runs.completed)}<small>{percent(t.runs.completed, t.runs.settled)}</small></dd></div>
          <div><dt>Failed</dt><dd>{fmtInt(t.runs.failed)}</dd></div>
          <div><dt>Abandoned</dt><dd>{fmtInt(t.runs.abandoned)}</dd></div>
          <div><dt>Still running</dt><dd>{fmtInt(t.runs.open ?? 0)}</dd></div>
          <div><dt>Typical time</dt><dd style={{ fontSize: 16 }}>{fmtDuration(t.duration_ms?.p50 ?? null)}<small>p95 {fmtDuration(t.duration_ms?.p95 ?? null)}</small></dd></div>
        </dl>
      </section>
      {f.open_signals.length > 0 && (
        <Panel title="Getting worse now"><ul className="stack-gap" style={{ gap: 6, fontSize: 13.5 }}>{f.open_signals.map((s, i) => <SignalLine key={i} project={project} s={s} />)}</ul></Panel>
      )}
      <Panel title="Runs that did not finish" hint={`where they stopped · ${fmtInt(f.stuck.runs_examined)} examined, newest first`} flush>
        {f.stuck.sample.length === 0 ? <Empty title="Every run finished">No run failed or was abandoned in this window.</Empty> : (
          <div className="table-wrap">
            <table className="data">
              <thead><tr><th>Outcome</th><th>Last step seen</th><th>Started</th><th>Release</th><th>Look at</th></tr></thead>
              <tbody>{f.stuck.sample.map((r) => <RunRow key={r.operation_id} project={project} r={r} />)}</tbody>
            </table>
          </div>
        )}
        {f.timeout && <p className="footnote">A run counts as abandoned when no result arrives within {fmtSeconds(f.timeout.seconds)} ({f.timeout.source === 'setting' ? 'set for this flow' : f.timeout.source === 'derived_from_p99' ? 'three times the slowest normal runs' : 'the default'}).</p>}
      </Panel>
      {f.timeout && <TimeoutPanel project={project} flow={f.flow} timeout={f.timeout} onSaved={q.reload} />}
      <Panel title="By release" flush>
        <div className="table-wrap">
          <table className="data">
            <thead><tr><th>Release</th><th style={{ minWidth: 180 }}>Runs</th><th className="num">Finished</th><th className="num">Failed</th><th className="num">Abandoned</th><th className="num">Typical time</th></tr></thead>
            <tbody>
              {f.by_release.map((r) => (
                <tr key={r.release ?? '(none)'}>
                  <td>{r.release ? <Link className="mono" to={paths.release(project, r.release)}>{r.release}</Link> : <span className="muted">no release</span>}</td>
                  <td><SegmentBar label={`Runs in ${r.release ?? 'no release'}`} segments={runSegments(r.runs)} showLegend={false} /></td>
                  <td className="num">{r.rates.completion === null ? '–' : `${Math.round(r.rates.completion * 100)} %`}</td>
                  <td className="num">{fmtInt(r.runs.failed)}</td>
                  <td className="num">{fmtInt(r.runs.abandoned)}</td>
                  <td className="num">{fmtDuration(r.duration_ms?.p50 ?? null)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </Panel>
      <Panel title="Outcomes"><SegmentBar label={`Runs of ${f.flow}`} segments={runSegments(t.runs)} /></Panel>
      <Notices warnings={q.data.warnings} truncated={q.data.truncated} title="About this flow" />
    </>
  );
}

/**
 * The flow's abandonment timeout: what it is, why (the server's sentence), and — for an admin —
 * a form to set it or to go back to the value derived from the flow's own runs (docs/adr/0030).
 */
function TimeoutPanel({ project, flow, timeout, onSaved }: { project: string; flow: string; timeout: FlowTimeout; onSaved: () => void }) {
  const { canWrite } = useAuth();
  const [value, setValue] = useState(timeout.setting_seconds === null ? '' : String(timeout.setting_seconds));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const save = async (seconds: number | null) => {
    setBusy(true);
    setError(null);
    try {
      await api.putFlowTimeout(project, flow, seconds);
      onSaved();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const seconds = Number(value);
  const valid = value.trim() !== '' && Number.isInteger(seconds) && seconds >= 1 && seconds <= 86_400;
  return (
    <Panel title="When a run counts as abandoned" hint={`${fmtSeconds(timeout.seconds)} now`}>
      <div className="stack-gap" style={{ gap: 10 }}>
        <p>{timeout.explanation ?? `${fmtSeconds(timeout.seconds)} (${timeout.source}).`}</p>
        {!canWrite ? <p className="dim">Your role can see this setting but not change it.</p> : (
          <form
            className="stack-gap"
            style={{ gap: 10 }}
            onSubmit={(e) => {
              e.preventDefault();
              if (valid) void save(seconds);
            }}
          >
            <label className="field"><span>Timeout in seconds</span><input className="input" type="number" min={1} max={86400} value={value} onChange={(e) => setValue(e.target.value)} placeholder="derived from the flow's runs" disabled={busy} /></label>
            <div className="actions">
              <button className="btn btn-primary" type="submit" disabled={busy || !valid}>{busy ? 'Saving…' : 'Set for this flow'}</button>
              {timeout.setting_seconds !== null && <button className="btn" type="button" disabled={busy} onClick={() => void save(null)}>Use the derived value</button>}
            </div>
          </form>
        )}
        {canWrite && <p className="cell-sub">Applies to runs that start after the change. Between 1 second and 24 hours.</p>}
        {error && <p className="form-error" role="alert">Not saved: {error}</p>}
      </div>
    </Panel>
  );
}
