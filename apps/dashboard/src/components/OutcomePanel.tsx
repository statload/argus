import { Link } from 'react-router';
import { api, isOutcomeIssue, type IssueDetail, type OutcomeBucketCounts, type OutcomeInstance } from '../api';
import { fmtDuration, fmtInt } from '../lib/format';
import { paths } from '../lib/paths';
import { OUTCOME_MODE, VERDICT_OF_OUTCOME, VERDICT_OF_OUTCOME_HELP, outcomeVerdictTone, pathKindLabel } from '../lib/plain';
import { useQuery } from '../lib/useQuery';
import { Badge, Mono, Panel, Time, type Segment } from './ui';

// Pieces of outcome expectations (docs/adr/0039) shared by the outcomes pages and the issue page.

/** In time / late / did not happen / wrong / unknown, as one bar. */
export function verdictSegments(c: Pick<OutcomeBucketCounts, 'met' | 'late' | 'unmet' | 'wrong' | 'unknown'>): Segment[] {
  return [
    { key: 'met', label: VERDICT_OF_OUTCOME.met!, count: c.met, tone: 'good', help: VERDICT_OF_OUTCOME_HELP.met },
    { key: 'late', label: VERDICT_OF_OUTCOME.late!, count: c.late, tone: 'warn', help: VERDICT_OF_OUTCOME_HELP.late },
    { key: 'unmet', label: VERDICT_OF_OUTCOME.unmet!, count: c.unmet, tone: 'bad', help: VERDICT_OF_OUTCOME_HELP.unmet },
    { key: 'wrong', label: VERDICT_OF_OUTCOME.wrong!, count: c.wrong, tone: 'bad', help: VERDICT_OF_OUTCOME_HELP.wrong },
    // Not a judgement: hatched like other missing evidence, never counted as broken.
    { key: 'unknown', label: VERDICT_OF_OUTCOME.unknown!, count: c.unknown, tone: 'hatched', help: VERDICT_OF_OUTCOME_HELP.unknown },
  ];
}

/** A rate of the server (a share, or null when nothing was settled) as a percentage. */
export function rate(share: number | null | undefined): string {
  if (typeof share !== 'number' || !Number.isFinite(share)) return '–';
  const v = share * 100;
  return `${v === 0 || v === 100 || v >= 10 ? v.toFixed(0) : v.toFixed(1)} %`;
}

export function VerdictBadge({ verdict }: { verdict: string }) {
  return <Badge tone={outcomeVerdictTone(verdict)} title={VERDICT_OF_OUTCOME_HELP[verdict]}>{VERDICT_OF_OUTCOME[verdict] ?? verdict}</Badge>;
}

/** The business key when the app opted in to showing it; otherwise the start of its keyed digest. */
export function InstanceKey({ i }: { i: Pick<OutcomeInstance, 'key' | 'key_digest'> }) {
  if (i.key) return <Mono>{i.key}</Mono>;
  return <Mono title="The key is stored as a keyed digest; the app did not opt in to showing it">digest {i.key_digest}…</Mono>;
}

/** How long the fulfilment took against its deadline: "2 min 51 s, 143 % of the deadline". */
export function againstDeadline(i: Pick<OutcomeInstance, 'fulfil_ms' | 'share_of_deadline'>): string {
  if (i.fulfil_ms === null) return 'not fulfilled';
  return i.share_of_deadline === null ? fmtDuration(i.fulfil_ms) : `${fmtDuration(i.fulfil_ms)}, ${Math.round(i.share_of_deadline * 100)} % of the deadline`;
}

/**
 * What happened to one instance, in plain language: the path the server found (its sentence verbatim),
 * what was compared (field names only — values are never stored) and, for an unknown, what was lost.
 */
export function InstanceStory({ i }: { i: OutcomeInstance }) {
  const c = i.check;
  const lateAfterAll = i.verdict === 'late' && i.first_verdict === 'unmet';
  return (
    <div className="stack-gap" style={{ gap: 4 }}>
      {lateAfterAll && <p className="dim">Counted as not happened at its deadline, then arrived after all (late, not lost).</p>}
      {i.path && <p><span className="muted">{pathKindLabel(i.path.kind)}: </span>{i.path.sentence}</p>}
      {i.verdict === 'unknown' && <p>{i.loss?.sentence ?? 'Unknown, not broken: telemetry that could have carried the fulfilment was lost.'}</p>}
      {c && c.mismatched.length > 0 && <p>Differed from what was expected: {c.mismatched.map((f, n) => <span key={f}>{n > 0 && ', '}<Mono>{f}</Mono></span>)} <span className="muted">(field names only; values are never stored)</span></p>}
      {c?.state_not_allowed && <p>Reported state <Mono>{c.state_not_allowed}</Mono>, which is not an allowed result.</p>}
      {c && c.not_compared.length > 0 && <p className="dim">Not compared, the result did not report: {c.not_compared.map((f, n) => <span key={f}>{n > 0 && ', '}<Mono>{f}</Mono></span>)}</p>}
      {c?.state_missing && <p className="dim">The result reported no state, so its state was not checked.</p>}
      {i.conflicting_fulfilments > 0 && <p className="dim">{fmtInt(i.conflicting_fulfilments)} later {i.conflicting_fulfilments === 1 ? 'result disagreed' : 'results disagreed'} with the first one; the first decides.</p>}
    </div>
  );
}

/** Expected, deadline and fulfilled times of one instance. */
export function InstanceTimes({ i }: { i: OutcomeInstance }) {
  return (
    <div className="cell-sub">
      expected <Time iso={i.expected_at} /> · deadline <Time iso={i.deadline_at} />{' · '}
      {i.fulfilled_at ? <>fulfilled <Time iso={i.fulfilled_at} /> ({againstDeadline(i)})</> : 'not fulfilled'}
    </div>
  );
}

/** Links to the evidence of one instance. */
export function InstanceLinks({ project, i, issue = true }: { project: string; i: OutcomeInstance; issue?: boolean }) {
  const links = [
    i.trace_id && <Link key="t" to={paths.trace(project, i.trace_id)}>Trace</Link>,
    i.session_id && <Link key="s" to={paths.session(project, i.session_id)}>Session</Link>,
    i.expect_event_id && <Link key="e" to={paths.event(project, i.expect_event_id)}>Expectation event</Link>,
    issue && i.issue_id && <Link key="i" to={paths.issue(project, i.issue_id)}>Issue</Link>,
  ].filter(Boolean);
  if (links.length === 0) return null;
  return <div className="cell-sub">{links.map((l, n) => <span key={n}>{n > 0 && ' · '}{l}</span>)}</div>;
}

/** One instance as a table row: verdict, key, release, times, what happened, links. */
export function InstanceRow({ project, i, issueLinks = true }: { project: string; i: OutcomeInstance; issueLinks?: boolean }) {
  return (
    <tr>
      <td><VerdictBadge verdict={i.verdict} /></td>
      <td><InstanceKey i={i} />{i.subject_id && <div className="cell-sub" title="Subject ids are unverified client claims">user <Mono>{i.subject_id}</Mono></div>}</td>
      <td>{i.release ? <Link className="mono" to={paths.release(project, i.release)}>{i.release}</Link> : <span className="muted">no release</span>}{i.environment && <div className="cell-sub">{i.environment}</div>}</td>
      <td><InstanceStory i={i} /><InstanceTimes i={i} /><InstanceLinks project={project} i={i} issue={issueLinks} /></td>
    </tr>
  );
}

const OUTCOME_ERROR_TYPES = new Set(['OutcomeUnmet', 'OutcomeWrong']);

/**
 * The outcome of an outcome issue (docs/adr/0039) on the issue page: which expectation, what happened instead
 * (paths by count, each with an example sentence), and examples. Renders nothing for any other issue.
 */
export function OutcomePanel({ project, issue }: { project: string; issue: Pick<IssueDetail, 'id' | 'error_type'> }) {
  const expected = OUTCOME_ERROR_TYPES.has(issue.error_type ?? '');
  const q = useQuery((signal) => api.issueOutcome(project, issue.id, { signal }), [project, issue.id]);
  if (q.error) {
    // Another issue on a server without outcomes: nothing to say. An outcome issue: say what failed.
    if (!expected) return null;
    return <Panel title="Outcome"><p className="form-error" role="alert">The outcome of this issue could not be loaded: {q.error.message}</p></Panel>;
  }
  const d = q.data?.data;
  if (!d) return expected ? <Panel title="Outcome"><p className="muted">Loading the outcome…</p></Panel> : null;
  if (!isOutcomeIssue(d)) return null;
  const t = d.totals;
  return (
    <Panel
      title="Outcome"
      hint={<>{OUTCOME_MODE[d.mode] ?? d.mode}{d.environment ? ` · ${d.environment}` : ''}</>}
      actions={<Link className="btn" to={paths.outcome(project, d.name)}>Open {d.name}</Link>}
      flush
    >
      <div className="panel-body stack-gap" style={{ gap: 10 }}>
        <p>{d.summary}</p>
        <div className="tags">
          <Mono>{d.name}</Mono>
          {d.critical && <Badge tone="outline" plain>critical</Badge>}
        </div>
      </div>
      <dl className="figures" style={{ marginTop: 0 }}>
        <div><dt>Instances</dt><dd>{fmtInt(t.instances)}</dd></div>
        <div><dt>People</dt><dd>{fmtInt(t.subjects)}<small title="Subject ids are unverified client claims">claimed ids</small></dd></div>
        <div><dt>Late after all</dt><dd>{fmtInt(t.late_after_all)}</dd></div>
        {d.mode === 'wrong' ? <div><dt>Wrong result</dt><dd>{fmtInt(t.wrong)}</dd></div> : <div><dt>Still not happened</dt><dd>{fmtInt(t.still_unmet)}</dd></div>}
        <div><dt>Releases</dt><dd>{fmtInt(t.releases)}</dd></div>
      </dl>
      {d.paths.length > 0 && (
        <div className="panel-body">
          <h3 style={{ fontSize: 13.5, marginBottom: 6 }}>What happened instead</h3>
          <ul className="stack-gap" style={{ gap: 8, fontSize: 13.5 }} aria-label="What happened instead, most frequent first">
            {d.paths.map((p) => (
              <li key={p.kind ?? '(none)'}>
                <b>{pathKindLabel(p.kind)}</b> <span className="muted">×{fmtInt(p.count)}</span>
                {p.example && <div className="dim">{p.example}</div>}
              </li>
            ))}
          </ul>
        </div>
      )}
      {d.examples.length > 0 && (
        <div className="table-wrap">
          <table className="data" aria-label="Examples, newest first">
            <thead><tr><th>Verdict</th><th>Key</th><th>Release</th><th>What happened</th></tr></thead>
            <tbody>{d.examples.map((i, n) => <InstanceRow key={`${i.key_digest}-${n}`} project={project} i={i} issueLinks={false} />)}</tbody>
          </table>
        </div>
      )}
      <p className="footnote">{d.privacy}</p>
    </Panel>
  );
}
