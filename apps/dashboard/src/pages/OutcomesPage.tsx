import { useState } from 'react';
import { Link, useParams, useSearchParams } from 'react-router';
import { api, type OutcomeCounts, type OutcomeDetailExpectation, type OutcomeExpectation, type OutcomeReleaseVerdict, type OutcomeRule } from '../api';
import { useAuth } from '../auth';
import { InstanceKey, InstanceRow, VerdictBadge, againstDeadline, rate, verdictSegments } from '../components/OutcomePanel';
import { useProject } from '../components/Shell';
import { Badge, Empty, ErrorPanel, Loading, Mono, Notices, Panel, RowBars, SegmentBar, Time } from '../components/ui';
import { fmtDuration, fmtInt, fmtSeconds, hourLabel, shortTime } from '../lib/format';
import { paths } from '../lib/paths';
import {
  OUTCOME_HEALTH, OUTCOME_HEALTH_HELP, OUTCOME_MODE, OUTCOME_SOURCE, SIGNAL_VERDICT, outcomeHealthTone, pathKindLabel, signalVerdictTone,
} from '../lib/plain';
import { useQuery } from '../lib/useQuery';

// Outcome expectations (docs/adr/0039): "when X happened, Y must follow within T, with these values".

const WINDOWS: Array<[hours: number, label: string]> = [[24, 'Last 24 hours'], [24 * 7, 'Last 7 days'], [24 * 30, 'Last 30 days']];

function useWindow(): [number, (hours: number) => void] {
  const [params, setParams] = useSearchParams();
  const raw = Number(params.get('hours'));
  const hours = WINDOWS.some(([h]) => h === raw) ? raw : 24;
  return [hours, (h) => setParams(h === 24 ? {} : { hours: String(h) }, { replace: true })];
}

function WindowPicker({ hours, onChange }: { hours: number; onChange: (hours: number) => void }) {
  return (
    <label className="field" style={{ minWidth: 160 }}>
      <span>Window</span>
      <select value={hours} onChange={(e) => onChange(Number(e.target.value))}>
        {WINDOWS.map(([h, label]) => <option key={h} value={h}>{label}</option>)}
      </select>
    </label>
  );
}

const windowLabel = (hours: number) => (WINDOWS.find(([h]) => h === hours)?.[1] ?? `Last ${hours} hours`).toLowerCase();

function HealthBadge({ health }: { health: string }) {
  return <Badge tone={outcomeHealthTone(health)} title={OUTCOME_HEALTH_HELP[health]}>{OUTCOME_HEALTH[health] ?? health}</Badge>;
}

/** "1,180 in time · 22 late · 14 did not happen · 3 wrong · 6 unknown", only what is not zero. */
function countsLine(c: Pick<OutcomeCounts, 'met' | 'late' | 'unmet' | 'wrong' | 'unknown'>): string {
  const parts: Array<[number, string]> = [[c.met, 'in time'], [c.late, 'late'], [c.unmet, 'did not happen'], [c.wrong, 'wrong'], [c.unknown, 'unknown']];
  const shown = parts.filter(([n]) => n > 0).map(([n, what]) => `${fmtInt(n)} ${what}`);
  return shown.length > 0 ? shown.join(' · ') : 'none judged';
}

/** The rates of the window, in words: shares of the settled instances; unknown of everything judged. */
function RatesLine({ c }: { c: OutcomeCounts }) {
  const r = c.rates;
  if (r.judged === 0) return <span className="muted">Nothing judged yet</span>;
  return (
    <span>
      {rate(r.met)} in time · {rate(r.late)} late · {rate(r.unmet)} did not happen · {rate(r.wrong)} wrong
      {c.unknown > 0 && <span className="muted" title="A share of everything judged; unknown is in no other rate"> · {rate(r.unknown)} unknown</span>}
    </span>
  );
}

/** A rule over existing events, in a sentence. */
function RuleSentence({ rule }: { rule: OutcomeRule }) {
  const side = (m: OutcomeRule['trigger']) => <><Mono>{m.name}</Mono> <span className="muted">({m.kind === 'span' ? 'server span' : 'business step'}{m.status ? `, ${m.status}` : ''}, key <Mono>{m.key}</Mono>)</span></>;
  return (
    <p>
      When {side(rule.trigger)} happens, {side(rule.fulfil)} must follow within {fmtSeconds(Math.round(rule.within_seconds))}
      {rule.compare.length > 0 && <>, with the same {rule.compare.map((c, n) => <span key={c.field}>{n > 0 && ', '}<Mono>{c.field}</Mono></span>)}</>}
      {rule.state && <>, in state {rule.state.allowed.map((s, n) => <span key={s}>{n > 0 && ' or '}<Mono>{s}</Mono></span>)}</>}.
    </p>
  );
}

function IssueLinks({ project, e }: { project: string; e: OutcomeExpectation }) {
  if (e.issues.length === 0) return null;
  return (
    <>
      {e.issues.map((i) => (
        <Link key={i.issue_id} to={paths.issue(project, i.short_id)} style={{ fontSize: 12.5 }}>
          #{i.short_id} {OUTCOME_MODE[i.mode] ?? i.mode}{i.environment ? ` (${i.environment})` : ''}{i.state === 'resolved' ? ', resolved' : ''}
        </Link>
      ))}
    </>
  );
}

export function OutcomesPage() {
  const project = useProject();
  const [hours, setHours] = useWindow();
  const q = useQuery((signal) => api.listOutcomes(project, { hours }, { signal }), [project, hours]);
  const items = q.data?.data.expectations ?? [];
  return (
    <>
      <header className="page-head">
        <div>
          <h1>Outcomes</h1>
          <p className="sub">Things that must follow something else — a payment after an order, a welcome e-mail after a sign-up — and whether they did: in time, late, not at all, or with the wrong values.</p>
        </div>
        <WindowPicker hours={hours} onChange={setHours} />
      </header>
      {q.error ? <ErrorPanel error={q.error} what="outcome list" onRetry={q.reload} />
        : !q.data ? <div className="panel"><Loading rows={5} label="Loading outcomes" /></div>
        : items.length === 0 ? (
          <div className="panel">
            <Empty title="No outcome expectations yet">
              An expectation appears when the app declares one (defineOutcome, then expectOutcome and fulfilOutcome in the SDK) or an administrator adds a rule over events the project already sends. Until then Argus sees errors, but not a result that silently never arrived.
            </Empty>
          </div>
        ) : (
          <>
            <section className="panel" aria-label="Outcome expectations">
              <ul className="flow-list">
                <li className="list-head" aria-hidden="true"><span>Expectation</span><span>Results in the {windowLabel(hours)}</span><span className="num">In time</span><span className="num">Waiting</span></li>
                {items.map((e) => (
                  <li key={e.name}>
                    <div>
                      <Link className="flow-name" to={paths.outcome(project, e.name)}>{e.name}</Link>
                      <div className="tags" style={{ marginTop: 5 }}>
                        <HealthBadge health={e.health} />
                        {e.critical && <Badge tone="outline" plain>critical</Badge>}
                        <span className="muted" style={{ fontSize: 12.5 }}>{OUTCOME_SOURCE[e.source] ?? e.source}</span>
                        <IssueLinks project={project} e={e} />
                      </div>
                    </div>
                    <div>
                      <SegmentBar label={`Results of ${e.name}`} segments={verdictSegments(e.counts)} showLegend={false} />
                      <div className="cell-sub">{fmtInt(e.counts.expected)} expected · {countsLine(e.counts)}</div>
                      <div className="cell-sub"><RatesLine c={e.counts} /></div>
                    </div>
                    <div className="num"><b>{rate(e.counts.rates.met)}</b>{e.counts.rates.failure ? <div className="cell-sub">{rate(e.counts.rates.failure)} failed</div> : null}</div>
                    <div className="num">
                      {fmtInt(e.counts.pending)}
                      {e.counts.overdue_settling > 0 && <div className="cell-sub" title="Past the deadline, inside the settle time: a late result can still arrive">{fmtInt(e.counts.overdue_settling)} past the deadline</div>}
                    </div>
                  </li>
                ))}
              </ul>
            </section>
            <Notices warnings={q.data.warnings} title="About these outcomes" />
          </>
        )}
    </>
  );
}

/** Admin: turn the expectation off (nothing is judged) or on again. */
function SettingsPanel({ project, e, onSaved }: { project: string; e: OutcomeExpectation; onSaved: () => void }) {
  const { canWrite } = useAuth();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const save = async (enabled: boolean) => {
    setBusy(true);
    setError(null);
    try {
      await api.putOutcome(project, e.name, { enabled });
      onSaved();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Panel title="Settings" hint={e.enabled ? 'judged' : 'turned off'}>
      <div className="stack-gap" style={{ gap: 10 }}>
        <p>{e.enabled ? 'Every expectation is judged when its deadline passes.' : 'Turned off: new expectations are not judged and open no issue.'}{e.store_keys ? ' Business keys are stored as they are.' : ' Business keys are stored as keyed digests.'}</p>
        {!canWrite ? <p className="dim">Your role can see this setting but not change it.</p> : (
          <div className="actions">
            <button className="btn" type="button" disabled={busy} onClick={() => void save(!e.enabled)}>{busy ? 'Saving…' : e.enabled ? 'Turn off' : 'Turn on'}</button>
          </div>
        )}
        {error && <p className="form-error" role="alert">Not saved: {error}</p>}
      </div>
    </Panel>
  );
}

const verdictOf = (rows: OutcomeReleaseVerdict[], r: { release: string | null; environment: string | null; platform: string | null }) =>
  rows.find((v) => v.release === r.release && (v.environment ?? null) === (r.environment ?? null) && (v.platform ?? null) === (r.platform ?? null));

function SeriesPanel({ e }: { e: OutcomeDetailExpectation }) {
  const unit = e.series_unit === 'day' ? 'day' : 'hour';
  return (
    <Panel title="Over time" hint={`per ${unit}, by when the expectation arrived`} flush>
      {e.series.length === 0 ? <Empty title="Nothing in this window">No expectation of this kind arrived in the window.</Empty> : (
        <div className="table-wrap">
          <table className="data">
            <thead><tr><th>{unit === 'day' ? 'Day' : 'Hour'}</th><th style={{ minWidth: 180 }}>Results</th><th className="num">In time</th><th className="num">Failed</th><th className="num">Unknown</th></tr></thead>
            <tbody>
              {e.series.map((s) => (
                <tr key={s.at}>
                  <td className="nowrap">{unit === 'day' ? shortTime(s.at).replace(/,? \d\d:\d\d$/, '') : hourLabel(s.at)}</td>
                  <td><SegmentBar label={`Results from ${hourLabel(s.at)}`} segments={verdictSegments(s)} showLegend={false} /><div className="cell-sub">{fmtInt(s.expected)} expected · {countsLine(s)}</div></td>
                  <td className="num">{rate(s.rates.met)}</td>
                  <td className="num">{rate(s.rates.failure)}</td>
                  <td className="num">{s.unknown > 0 ? fmtInt(s.unknown) : '–'}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </Panel>
  );
}

function ReleasesPanel({ project, e }: { project: string; e: OutcomeDetailExpectation }) {
  return (
    <Panel title="By release" hint="newest first, with the release-health verdict of the did-not-happen rate" flush>
      {e.releases.length === 0 ? <Empty title="No release in this window" /> : (
        <div className="table-wrap">
          <table className="data">
            <thead><tr><th>Release</th><th style={{ minWidth: 160 }}>Results</th><th className="num">In time</th><th className="num">Did not happen</th><th className="num">Wrong</th><th className="num">Unknown</th><th>Release health</th></tr></thead>
            <tbody>
              {e.releases.map((r) => {
                const v = verdictOf(e.release_health, r);
                return (
                  <tr key={`${r.release ?? ''}|${r.environment ?? ''}|${r.platform ?? ''}`}>
                    <td>{r.release ? <Link className="mono" to={paths.release(project, r.release)}>{r.release}</Link> : <span className="muted">no release</span>}<div className="cell-sub">{[r.environment, r.platform].filter(Boolean).join(' · ')}</div></td>
                    <td><SegmentBar label={`Results in ${r.release ?? 'no release'}`} segments={verdictSegments(r)} showLegend={false} /><div className="cell-sub">{fmtInt(r.expected)} expected</div></td>
                    <td className="num">{rate(r.rates.met)}</td>
                    <td className="num">{fmtInt(r.unmet)}</td>
                    <td className="num">{fmtInt(r.wrong)}</td>
                    <td className="num">{fmtInt(r.unknown)}</td>
                    <td>{v ? <Badge tone={signalVerdictTone(v.verdict)}>{SIGNAL_VERDICT[v.verdict] ?? v.verdict}</Badge> : <span className="muted">not worse</span>}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </Panel>
  );
}

function SlowestPanel({ project, e }: { project: string; e: OutcomeDetailExpectation }) {
  return (
    <Panel title="Slowest results" hint="against their deadline, slowest share first" flush>
      {e.slowest.length === 0 ? <Empty title="No result arrived in this window" /> : (
        <div className="table-wrap">
          <table className="data">
            <thead><tr><th>Verdict</th><th>Key</th><th>Took</th><th>Deadline</th><th>Release</th><th>From</th></tr></thead>
            <tbody>
              {e.slowest.map((i, n) => (
                <tr key={`${i.key_digest}-${n}`}>
                  <td><VerdictBadge verdict={i.verdict} /></td>
                  <td><InstanceKey i={i} /><div className="cell-sub"><Time iso={i.expected_at} /></div></td>
                  <td>{againstDeadline(i)}{i.share_of_deadline !== null && <div aria-hidden="true" style={{ height: 4, marginTop: 4, background: 'var(--sunken)', borderRadius: 2 }}><span style={{ display: 'block', height: 4, borderRadius: 2, width: `${Math.min(100, i.share_of_deadline * 100)}%`, background: i.share_of_deadline > 1 ? 'var(--warn-mark)' : 'var(--good-mark)' }} /></div>}</td>
                  <td>{fmtDuration(i.within_ms)}</td>
                  <td>{i.release ? <Link className="mono" to={paths.release(project, i.release)}>{i.release}</Link> : <span className="muted">no release</span>}</td>
                  <td>{i.fulfil_route ? <Mono>{i.fulfil_route}</Mono> : <span className="muted">unknown</span>}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </Panel>
  );
}

export function OutcomePage() {
  const project = useProject();
  const { name = '' } = useParams();
  const [hours, setHours] = useWindow();
  const q = useQuery((signal) => api.getOutcome(project, name, { hours }, { signal }), [project, name, hours]);
  if (q.error) return <ErrorPanel error={q.error} what="outcome" onRetry={q.reload} />;
  if (!q.data) return <div className="panel"><Loading rows={6} label="Loading outcome" /></div>;
  const { expectation: e, window } = q.data.data;
  const c = e.counts;
  return (
    <>
      <header className="page-head">
        <div style={{ minWidth: 0 }}>
          <nav className="crumbs" aria-label="Breadcrumb"><Link to={paths.outcomes(project)}>Outcomes</Link><span aria-hidden="true">/</span><span>{e.name}</span></nav>
          <h1>{e.name}</h1>
          <div className="tags" style={{ marginTop: 6 }}>
            <HealthBadge health={e.health} />
            {e.critical && <Badge tone="outline" plain>critical</Badge>}
            <span className="muted" style={{ fontSize: 12.5 }}>{OUTCOME_SOURCE[e.source] ?? e.source} · from <Time iso={window.from} /> to <Time iso={window.to} /></span>
            <IssueLinks project={project} e={e} />
          </div>
        </div>
        <WindowPicker hours={hours} onChange={setHours} />
      </header>
      {e.rule && <Panel title="The rule"><RuleSentence rule={e.rule} /></Panel>}
      <section className="panel" aria-label="Totals">
        <dl className="figures" style={{ marginTop: 0, borderTop: 0, borderRadius: 'var(--r-m)' }}>
          <div><dt>Expected</dt><dd>{fmtInt(c.expected)}</dd></div>
          <div><dt>In time</dt><dd>{fmtInt(c.met)}<small>{rate(c.rates.met)}</small></dd></div>
          <div><dt>Late</dt><dd>{fmtInt(c.late)}<small>{rate(c.rates.late)}</small></dd></div>
          <div><dt>Did not happen</dt><dd>{fmtInt(c.unmet)}<small>{rate(c.rates.unmet)}</small></dd></div>
          <div><dt>Wrong result</dt><dd>{fmtInt(c.wrong)}<small>{rate(c.rates.wrong)}</small></dd></div>
          <div><dt title="Telemetry that could have carried the result was lost; not counted as broken">Unknown</dt><dd>{fmtInt(c.unknown)}<small>{rate(c.rates.unknown)} of judged</small></dd></div>
          <div><dt>Waiting</dt><dd>{fmtInt(c.pending)}{c.overdue_settling > 0 && <small>{fmtInt(c.overdue_settling)} past the deadline</small>}</dd></div>
          <div><dt>Typical time</dt><dd style={{ fontSize: 16 }}>{fmtDuration(c.fulfil_ms.mean)}<small>slowest {fmtDuration(c.fulfil_ms.max)}</small></dd></div>
        </dl>
      </section>
      <Panel title="Results"><SegmentBar label={`Results of ${e.name}`} segments={verdictSegments(c)} /></Panel>
      <Panel title="Did not happen, wrong or unknown" hint="newest first, with what happened instead" flush>
        {e.recent_failures.length === 0 ? <Empty title="Nothing failed">Every expectation in this window was followed in time with the expected values, or is still waiting.</Empty> : (
          <div className="table-wrap">
            <table className="data">
              <thead><tr><th>Verdict</th><th>Key</th><th>Release</th><th>What happened</th></tr></thead>
              <tbody>{e.recent_failures.map((i, n) => <InstanceRow key={`${i.key_digest}-${n}`} project={project} i={i} />)}</tbody>
            </table>
          </div>
        )}
        <p className="footnote">Compared values are never stored, only whether they matched: a wrong result names the fields that differed, not their values.</p>
      </Panel>
      {e.unmet_paths.length > 0 && (
        <Panel title="Where the chain stopped" hint="of those that did not happen at their deadline">
          <RowBars rows={e.unmet_paths.map((p) => ({ key: p.kind ?? '(none)', label: pathKindLabel(p.kind), value: p.count }))} />
        </Panel>
      )}
      <SeriesPanel e={e} />
      <ReleasesPanel project={project} e={e} />
      <SlowestPanel project={project} e={e} />
      {(c.fulfilments_waiting_for_expectation > 0 || e.untracked_events > 0 || c.duplicates > 0) && (
        <Panel title="Also seen">
          <ul className="stack-gap" style={{ gap: 4, fontSize: 13.5 }}>
            {c.fulfilments_waiting_for_expectation > 0 && <li>{fmtInt(c.fulfilments_waiting_for_expectation)} {c.fulfilments_waiting_for_expectation === 1 ? 'result arrived' : 'results arrived'} before {c.fulfilments_waiting_for_expectation === 1 ? 'its' : 'their'} expectation and {c.fulfilments_waiting_for_expectation === 1 ? 'waits' : 'wait'} for it.</li>}
            {c.duplicates > 0 && <li>{fmtInt(c.duplicates)} repeated {c.duplicates === 1 ? 'result was' : 'results were'} counted once; the first decides.</li>}
            {e.untracked_events > 0 && <li>{fmtInt(e.untracked_events)} {e.untracked_events === 1 ? 'event' : 'events'} matched the rule without a usable key and {e.untracked_events === 1 ? 'is' : 'are'} not tracked.</li>}
          </ul>
        </Panel>
      )}
      <SettingsPanel project={project} e={e} onSaved={q.reload} />
      <Notices warnings={q.data.warnings} truncated={q.data.truncated} title="About this outcome" />
    </>
  );
}
