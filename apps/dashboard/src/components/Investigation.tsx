import { useState, type FormEvent, type ReactNode } from 'react';
import { Link } from 'react-router';
import {
  ApiError, api, type CausalGraph, type Envelope, type FixAttempt, type FixVerification, type Impact, type IssueCoverage, type IssueDependencies,
  type IssueDetail, type IssueFlags, type SuspectCommits, type SymbolicationReport,
} from '../api';
import { useAuth } from '../auth';
import { fmtInt, percent } from '../lib/format';
import { fmtMs, systemLabel } from '../pages/DependenciesPage';
import { paths } from '../lib/paths';
import {
  COVERAGE_STATUS_LABEL, FIX_STAGE, SCORE_LABEL, SUSPECT_STATUS, VERIFY_STATE, coverageTone, dimensionLabel, fixStageTone, strengthLabel, strengthTone, suspectLabel,
} from '../lib/plain';
import { useQuery, type QueryState } from '../lib/useQuery';
import { CausalPanelBody } from './CausalView';
import { EvidenceLimit } from './EvidenceLimit';
import { Reproduction } from './Reproduction';
import { Badge, Disclosure, Empty, ErrorPanel, Loading, Mono, Notices, Panel, Time } from './ui';

export interface Investigation {
  causal: QueryState<Envelope<CausalGraph>>;
  impact: QueryState<Envelope<Impact>>;
  coverage: QueryState<Envelope<IssueCoverage>>;
  deps: QueryState<Envelope<IssueDependencies>>;
  flags: QueryState<Envelope<IssueFlags>>;
  suspects: QueryState<Envelope<SuspectCommits>>;
  symbolication: QueryState<Envelope<SymbolicationReport>>;
  attempts: QueryState<Envelope<FixAttempt[]>>;
  verification: QueryState<Envelope<FixVerification>>;
}

/** Every read behind the investigation screen, started together; each panel shows its own loading / error state. */
export function useInvestigation(project: string, issueId: string): Investigation {
  const d = [project, issueId];
  return {
    causal: useQuery((s) => api.causalGraph(project, issueId, { signal: s }), d),
    impact: useQuery((s) => api.issueImpact(project, issueId, { signal: s }), d),
    coverage: useQuery((s) => api.issueCoverage(project, issueId, { signal: s }), d),
    deps: useQuery((s) => api.issueDependencies(project, issueId, { signal: s }), d),
    flags: useQuery((s) => api.issueFlags(project, issueId, { signal: s }), d),
    suspects: useQuery((s) => api.suspectCommits(project, issueId, { signal: s }), d),
    symbolication: useQuery((s) => api.issueSymbolication(project, issueId, { signal: s }), d),
    attempts: useQuery((s) => api.fixAttempts(project, issueId, { signal: s }), d),
    verification: useQuery((s) => api.fixVerification(project, issueId, { signal: s }), d),
  };
}

/** Loading, error and data of one read, in a panel body. */
function Slot<T>({ q, what, children }: { q: QueryState<Envelope<T>>; what: string; children: (env: Envelope<T>) => ReactNode }) {
  if (q.error) return <ErrorPanel error={q.error} what={what} onRetry={q.reload} />;
  if (!q.data) return <Loading rows={3} label={`Loading ${what}`} />;
  return <>{children(q.data)}</>;
}

// ---- what Argus found: one line per kind of lead ----------------------------------------------

interface Lead {
  key: string;
  kind: string;
  text: ReactNode;
  badge: ReactNode;
  href: string;
}

function leads(project: string, inv: Investigation): { leads: Lead[]; pending: number } {
  const out: Lead[] = [];
  let pending = 0;
  const c = inv.causal.data?.data;
  if (!inv.causal.data && !inv.causal.error) pending++;
  const cause = c?.issue_links?.consequence_of?.[0];
  if (cause) {
    const strength = cause.proven > 0 ? 'proven' : 'inferred';
    out.push({
      key: 'cause', kind: 'Caused by', href: '#causal',
      text: <><Link to={paths.issue(project, cause.short_id)}>#{cause.short_id} {cause.title}</Link> <span className="dim">in {fmtInt(cause.occurrences)} of {fmtInt(cause.of_examined)} examined occurrences</span></>,
      badge: <Badge tone={strengthTone(strength)}>{strengthLabel(strength)}</Badge>,
    });
  } else {
    const root = c?.analysis.find((a) => a.is_failure)?.root_candidates[0];
    if (root) {
      out.push({ key: 'root', kind: 'Earliest linked failure', href: '#causal', text: <span className="break">{root.label}</span>, badge: <Badge tone={strengthTone(root.strength)}>{strengthLabel(root.strength)}</Badge> });
    }
  }
  for (const effect of c?.issue_links?.cause_of?.slice(0, 2) ?? []) {
    out.push({
      key: `effect${effect.issue_id}`, kind: 'Leads to', href: '#causal',
      text: <><Link to={paths.issue(project, effect.short_id)}>#{effect.short_id} {effect.title}</Link> <span className="dim">in {fmtInt(effect.occurrences)} of {fmtInt(effect.of_examined)}</span></>,
      badge: <Badge tone={strengthTone(effect.proven > 0 ? 'proven' : 'inferred')}>{strengthLabel(effect.proven > 0 ? 'proven' : 'inferred')}</Badge>,
    });
  }
  const dep = inv.deps.data?.data.on_causal_path?.[0];
  if (!inv.deps.data && !inv.deps.error) pending++;
  if (dep) {
    out.push({
      key: 'dep', kind: 'Failing dependency', href: '#dependencies',
      text: <><b>{systemLabel(dep.system)}</b> <Mono>{dep.shape ?? dep.target ?? dep.fingerprint}</Mono> <span className="dim">{dep.error_class ?? ''}</span></>,
      badge: <Badge tone={dep.strength && dep.strength.proven > 0 ? 'good' : 'warn'}>{dep.strength && dep.strength.proven > 0 ? 'Proven' : 'Inferred'}</Badge>,
    });
  }
  const s = inv.suspects.data?.data;
  if (!inv.suspects.data && !inv.suspects.error) pending++;
  const top = s?.suspects[0];
  if (top) {
    out.push({
      key: 'commit', kind: 'Suspect change', href: '#commits',
      text: <><Mono>{top.short_sha ?? top.sha.slice(0, 10)}</Mono> {top.subject ?? ''} <span className="dim">{top.author?.name ? `by ${top.author.name}` : ''}</span></>,
      badge: <Badge tone="info" title="Ordered by how close the change is to the failing line; not a probability">{suspectLabel(top.strength, top.function_basis)}</Badge>,
    });
  }
  const owner = s?.owners?.files?.find((f) => f.owners && f.owners.length > 0);
  if (owner) {
    out.push({ key: 'owner', kind: 'Owner of the failing code', href: '#commits', text: <><Mono>{owner.owners!.join(', ')}</Mono> <span className="dim">for {owner.file}</span></>, badge: <Badge tone="outline" plain>CODEOWNERS</Badge> });
  }
  const flag = inv.flags.data?.data.findings?.[0];
  if (flag) {
    out.push({ key: 'flag', kind: 'Feature flag', href: '#flags', text: <span className="break">{flag.summary}</span>, badge: <Badge tone="info" title="A statistical association across sessions, not a proof">Association</Badge> });
  }
  const cov = inv.coverage.data?.data;
  if (cov) {
    const gaps = Object.values(cov.dimensions).reduce((n, d) => n + d.gaps.length, 0);
    out.push({
      key: 'coverage', kind: 'Evidence', href: '#coverage',
      text: <>{SCORE_LABEL[cov.score.level] ?? cov.score.level}{gaps > 0 ? <span className="dim"> · {fmtInt(gaps)} {gaps === 1 ? 'thing' : 'things'} missing or uncertain</span> : null}</>,
      // Complete only when the server says so (`limits.known_complete`): a high score with a runtime that never reported is not.
      badge: cov.limits?.known_complete
        ? <Badge tone="good">complete enough</Badge>
        : cov.score.level === 'high' ? <Badge tone="outline" plain>not known to be complete</Badge> : <Badge tone="hatched">gaps</Badge>,
    });
  }
  return { leads: out, pending };
}

export function Findings({ project, inv }: { project: string; inv: Investigation }) {
  const { leads: rows, pending } = leads(project, inv);
  return (
    <Panel title="What Argus found" hint="each line links to its evidence below">
      {rows.length === 0 && pending === 0 ? (
        <p className="dim">Nothing links this issue to a cause yet: no other failure, dependency, change or flag is tied to it. Check what is missing below — the evidence may not have been captured.</p>
      ) : (
        <ul className="findings">
          {rows.map((l) => (
            <li key={l.key}>
              <a className="finding-kind" href={l.href}>{l.kind}</a>
              <div className="finding-text">{l.text}</div>
              <div>{l.badge}</div>
            </li>
          ))}
          {pending > 0 && <li className="muted" role="status">Still looking at {pending} more {pending === 1 ? 'source' : 'sources'}…</li>}
        </ul>
      )}
    </Panel>
  );
}

// ---- impact: operations ---------------------------------------------------------------------

export function ImpactOperations({ inv }: { inv: Investigation }) {
  const d = inv.impact.data?.data;
  if (!d) return null;
  const ops = [...d.operations.critical.map((o) => ({ ...o, critical: true })), ...d.operations.other.map((o) => ({ ...o, critical: false }))];
  if (ops.length === 0 && d.unattributed.occurrences_without_session === 0) return null;
  return (
    <div className="impact-ops">
      {ops.length > 0 && (
        <p>
          <b>Interrupted operations:</b>{' '}
          {ops.slice(0, 6).map((o, i) => (
            <span key={String(o.name)}>{i > 0 && ', '}<Mono>{String(o.name)}</Mono>{o.critical && <> <Badge tone="bad" plain>critical</Badge></>}</span>
          ))}
          {d.operations.unnamed > 0 && <span className="muted"> and {fmtInt(d.operations.unnamed)} whose name was not kept</span>}
        </p>
      )}
      {d.unattributed.occurrences_without_session > 0 && (
        <p className="muted">{fmtInt(d.unattributed.occurrences_without_session)} of {fmtInt(d.occurrences)} occurrences have no user session (server side or early crashes), so the session count is a lower bound.</p>
      )}
    </div>
  );
}

// ---- causal ---------------------------------------------------------------------------------

export function CausalPanel({ project, inv }: { project: string; inv: Investigation }) {
  return (
    <section id="causal" tabIndex={-1} className="anchor">
      <Panel title="How it happened" hint="what the apps' ids prove, and what is only inferred">
        <Slot q={inv.causal} what="causal graph">
          {(env) => (
            <>
              <CausalPanelBody project={project} data={env.data} />
              <div style={{ marginTop: 12 }}><Notices warnings={env.warnings} truncated={env.truncated} title="About these links" omitStanding /></div>
            </>
          )}
        </Slot>
      </Panel>
    </section>
  );
}

// ---- missing evidence -----------------------------------------------------------------------

export function MissingEvidence({ inv }: { inv: Investigation }) {
  return (
    <section id="coverage" tabIndex={-1} className="anchor">
      <Panel title="What is missing" hint="how much of what happened Argus actually saw">
        <Slot q={inv.coverage} what="evidence report">
          {(env) => {
            const dims = Object.entries(env.data.dimensions);
            const order = (s: string) => ({ missing: 0, partial: 1, unknown: 2, complete: 3, not_applicable: 4 } as Record<string, number>)[s] ?? 5;
            dims.sort((a, b) => order(a[1].status) - order(b[1].status));
            const open = dims.filter(([, d]) => d.status !== 'complete' && d.status !== 'not_applicable');
            const fine = dims.filter(([, d]) => d.status === 'complete');
            return (
              <>
                <p className="coverage-score" data-score={env.data.score.level}>{SCORE_LABEL[env.data.score.level] ?? env.data.score.level}</p>
                {/* The limit of any conclusion, as the server states it on every surface (docs/adr/0029). */}
                {env.data.limits && <EvidenceLimit limits={env.data.limits} />}
                {fine.length > 0 && <p className="cell-sub" style={{ marginBottom: 8 }}>Complete: {fine.map(([n]) => dimensionLabel(n)).join(', ')}.</p>}
                {open.length === 0 && !env.data.limits && <p className="dim">No known gap limits what can be concluded. Loss nobody reported cannot be seen from here.</p>}
                <ul className="evidence-list">
                  {open.map(([name, d]) => (
                    <li key={name} data-status={d.status}>
                      <div className="tags">
                        <b>{dimensionLabel(name)}</b>
                        <Badge tone={coverageTone(d.status)}>{COVERAGE_STATUS_LABEL[d.status] ?? d.status}</Badge>
                      </div>
                      <p className="dim">{d.summary}</p>
                      {d.gaps.length > 0 && <ul className="gap-list">{d.gaps.map((g) => <li key={g.code}>{g.message}</li>)}</ul>}
                    </li>
                  ))}
                </ul>
              </>
            );
          }}
        </Slot>
      </Panel>
    </section>
  );
}

// ---- dependencies ---------------------------------------------------------------------------

export function DependencyFindings({ project, inv }: { project: string; inv: Investigation }) {
  return (
    <section id="dependencies" tabIndex={-1} className="anchor">
      <Panel title="Databases, caches and services" hint="calls the failing requests made">
        <Slot q={inv.deps} what="dependency calls">
          {(env) => {
            const rows = [...(env.data.on_causal_path ?? []), ...(env.data.in_same_trace ?? [])];
            if (rows.length === 0) return <p className="dim">{env.data.summary || 'No dependency call is linked to this issue.'}</p>;
            return (
              <>
                <p className="dim" style={{ marginBottom: 8 }}>{env.data.summary}</p>
                <div className="table-wrap">
                  <table className="data">
                    <thead><tr><th>Call</th><th>How it is linked</th><th className="num">Failed</th><th className="num">Typical time</th></tr></thead>
                    <tbody>
                      {rows.map((d) => (
                        <tr key={d.ref}>
                          <td><b>{systemLabel(d.system)}</b> <Link to={paths.dependency(project, d.fingerprint)}>details</Link><span className="dep-shape mono">{d.shape ?? d.target ?? d.fingerprint}</span>{d.error_class && <div className="cell-sub">{d.error_class}</div>}</td>
                          <td>{d.relation === 'causal_path' ? <Badge tone={d.strength && d.strength.proven > 0 ? 'good' : 'warn'}>{d.strength && d.strength.proven > 0 ? 'On the failing path, proven' : 'On the failing path, inferred'}</Badge> : <Badge>Same request</Badge>}<div className="cell-sub">{fmtInt(d.occurrences)} of {fmtInt(d.of_examined)} occurrences</div></td>
                          <td className="num">{fmtInt(d.failed)} of {fmtInt(d.calls)}</td>
                          <td className="num">{fmtMs(d.duration_ms?.p50 ?? null)}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              </>
            );
          }}
        </Slot>
      </Panel>
    </section>
  );
}

// ---- suspect commits and owners -------------------------------------------------------------

export function SuspectCommitsPanel({ inv }: { inv: Investigation }) {
  return (
    <section id="commits" tabIndex={-1} className="anchor">
      <Panel title="Recent changes and owners" hint="from the commit list the build uploaded">
        <Slot q={inv.suspects} what="suspect commits">
          {(env) => {
            const s = env.data;
            return (
              <div className="stack-gap" style={{ gap: 10 }}>
                <div className="tags"><Badge tone={s.status === 'suspects' ? 'info' : 'neutral'}>{SUSPECT_STATUS[s.status] ?? s.status}</Badge>{s.release?.target && <span className="muted" style={{ fontSize: 12.5 }}>between <Mono>{s.release.baseline ?? "—"}</Mono> and <Mono>{s.release.target}</Mono></span>}</div>
                <p className="dim" style={{ fontSize: 13 }}>{s.summary}</p>
                {s.suspects?.length > 0 && (
                  <ol className="suspects">
                    {s.suspects.slice(0, 5).map((c) => (
                      <li key={c.sha}>
                        <div className="tags"><Mono>{c.short_sha ?? c.sha.slice(0, 10)}</Mono><Badge tone="info">{suspectLabel(c.strength, c.function_basis)}</Badge></div>
                        <div className="break">{c.subject ?? <span className="muted">no subject</span>}</div>
                        <div className="cell-sub">{c.author?.name ?? 'author not sent'}{c.committed_at ? <> · <Time iso={c.committed_at} /></> : null}{c.evidence[0]?.frame ? <> · {c.evidence[0].frame.file}:{c.evidence[0].frame.line}</> : null}</div>
                      </li>
                    ))}
                  </ol>
                )}
                {s.owners?.files?.length > 0 && (
                  <div>
                    <h3 className="sub-h">Who owns the failing code</h3>
                    <ul className="owner-list">
                      {s.owners.files.slice(0, 6).map((f) => (
                        <li key={f.file + (f.role ?? '')}>
                          <Mono>{f.file}</Mono>{f.role === 'failure_site' && <> <Badge tone="bad" plain>fails here</Badge></>}
                          <div className="cell-sub">{f.owners && f.owners.length > 0 ? f.owners.join(', ') : 'no owner rule matches'}{f.last_changed_in_range?.line ? <> · line last changed in <Mono>{f.last_changed_in_range.line.short_sha ?? f.last_changed_in_range.line.sha.slice(0, 10)}</Mono></> : null}</div>
                        </li>
                      ))}
                    </ul>
                  </div>
                )}
                {s.cannot_conclude?.length > 0 && (
                  <Disclosure title="What this cannot tell" hint={`${s.cannot_conclude.length} limits`}>
                    <ul className="dep-notes">{s.cannot_conclude.map((t) => <li key={t}>{t}</li>)}</ul>
                  </Disclosure>
                )}
              </div>
            );
          }}
        </Slot>
      </Panel>
    </section>
  );
}

// ---- fix attempts and verification ----------------------------------------------------------

function RegisterFix({ project, issueId, onDone }: { project: string; issueId: string; onDone: () => void }) {
  const [pr, setPr] = useState('');
  const [sha, setSha] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function submit(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await api.registerFixAttempt(project, issueId, { ...(pr.trim() ? { pr_url: pr.trim() } : {}), ...(sha.trim() ? { commit_sha: sha.trim() } : {}) });
      setPr('');
      setSha('');
      onDone();
    } catch (err) {
      const a = err instanceof ApiError ? err : null;
      setError(a?.status === 403 ? `You cannot record a fix: ${a.message}.` : `The fix was not recorded: ${a?.message ?? 'unexpected error'}.`);
    } finally {
      setBusy(false);
    }
  }
  return (
    <form className="inline-form" onSubmit={(e) => void submit(e)} aria-label="Record a fix">
      <label className="field" style={{ flex: '1 1 220px' }}><span>Pull request link</span><input className="input" value={pr} onChange={(e) => setPr(e.target.value)} placeholder="https://…/pull/12" maxLength={500} /></label>
      <label className="field" style={{ flex: '0 1 150px' }}><span>or commit</span><input className="input mono" value={sha} onChange={(e) => setSha(e.target.value)} placeholder="9f2c41a" maxLength={64} /></label>
      <button type="submit" className="btn" disabled={busy || (!pr.trim() && !sha.trim())}>{busy ? 'Recording…' : 'Record fix'}</button>
      {error && <p className="form-error" role="alert" style={{ flexBasis: '100%' }}>{error}</p>}
    </form>
  );
}

function AttemptActions({ project, attempt, onDone }: { project: string; attempt: FixAttempt; onDone: () => void }) {
  const [release, setRelease] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  if (attempt.state !== 'opened' && !(attempt.state === 'merged' && !attempt.release)) return null;
  async function apply(body: { state: 'merged' | 'abandoned'; release?: string }) {
    setBusy(true);
    setError(null);
    try {
      await api.updateFixAttempt(project, attempt.issue_id, attempt.id, body);
      onDone();
    } catch (err) {
      setError(`Not changed: ${err instanceof ApiError ? err.message : 'unexpected error'}.`);
    } finally {
      setBusy(false);
    }
  }
  return (
    <form className="inline-form" style={{ marginTop: 6 }} onSubmit={(e) => { e.preventDefault(); void apply({ state: 'merged', release: release.trim() || undefined }); }}>
      <label className="field"><span>Released in (marks the issue resolved there)</span><input className="input mono" value={release} onChange={(e) => setRelease(e.target.value)} placeholder="api@2.4.2" maxLength={200} /></label>
      <button type="submit" className="btn" disabled={busy}>{release.trim() ? 'Mark released' : 'Mark merged'}</button>
      {attempt.state === 'opened' && <button type="button" className="btn btn-quiet" disabled={busy} onClick={() => void apply({ state: 'abandoned' })}>Give up</button>}
      {error && <p className="form-error" role="alert" style={{ flexBasis: '100%' }}>{error}</p>}
    </form>
  );
}

export function FixPanel({ project, issue, inv }: { project: string; issue: IssueDetail; inv: Investigation }) {
  const { canWrite } = useAuth();
  const reload = () => { inv.attempts.reload(); inv.verification.reload(); };
  const v = inv.verification.data?.data;
  return (
    <section id="fix" tabIndex={-1} className="anchor">
      <Panel title="Fix and verification" hint="changes made for this issue, and whether the fix holds">
        {v?.state && (
          <div className="verify" data-state={v.state}>
            <div className="tags"><b>{VERIFY_STATE[v.state] ?? v.state}</b>{v.fix_release && <span className="muted">in <Mono>{v.fix_release}</Mono></span>}</div>
            {v.reason && <p className="dim">{v.reason}</p>}
            {typeof v.required_exposure === 'number' && v.required_exposure > 0 && (
              <div className="progress" role="img" aria-label={`${fmtInt(v.exposure_since_fix ?? 0)} of ${fmtInt(v.required_exposure)} ${v.basis ?? 'units'} seen since the fix`}>
                <span style={{ width: percent(Math.min(v.exposure_since_fix ?? 0, v.required_exposure), v.required_exposure) }} />
              </div>
            )}
            {typeof v.required_exposure === 'number' && <p className="cell-sub">{fmtInt(v.exposure_since_fix ?? 0)} of {fmtInt(v.required_exposure)} {v.basis ?? ''} needed without the error coming back</p>}
          </div>
        )}
        <Slot q={inv.attempts} what="fix attempts">
          {(env) => (
            <div className="stack-gap" style={{ gap: 10 }}>
              {env.data.length === 0 ? <p className="dim">No fix has been recorded for this issue. When a change is made — by a person or a coding agent — record its pull request here, then name the release that carries it.</p> : (
                <ul className="attempts">
                  {env.data.map((a) => (
                    <li key={a.id}>
                      <div className="tags"><Badge tone={fixStageTone(a.stage)}>{FIX_STAGE[a.stage] ?? a.stage}</Badge>{a.agent && <span className="muted" style={{ fontSize: 12.5 }}>by {a.agent}</span>}</div>
                      <div className="break">{a.status_line}</div>
                      {a.summary && <p className="dim break" style={{ fontSize: 13 }}>{a.summary}</p>}
                      <div className="cell-sub">{a.pr_url ? <span className="mono break">{a.pr_url}</span> : a.commit_sha ? <Mono>{a.commit_sha.slice(0, 12)}</Mono> : null} · recorded <Time iso={a.created_at} />{a.observed?.state === 'observed' ? ' · seen in a release build' : ''}</div>
                      {canWrite && <AttemptActions project={project} attempt={a} onDone={reload} />}
                    </li>
                  ))}
                </ul>
              )}
              {canWrite && <RegisterFix project={project} issueId={issue.id} onDone={reload} />}
              <Notices warnings={env.warnings} title="About fix attempts" omitStanding />
            </div>
          )}
        </Slot>
      </Panel>
    </section>
  );
}

// ---- flags ----------------------------------------------------------------------------------

export function FlagsPanel({ inv }: { inv: Investigation }) {
  const d = inv.flags.data?.data;
  return (
    <section id="flags" tabIndex={-1} className="anchor">
      <Panel title="Feature flags" hint="variants this issue is over-represented in">
        <Slot q={inv.flags} what="flag analysis">
          {() => (
            !d || !d.findings || d.findings.length === 0 ? <p className="dim">{d?.summary || 'No flag variant stands out for this issue.'}</p> : (
              <ul className="stack-gap" style={{ gap: 8 }}>
                {d.findings.map((f) => (
                  <li key={f.flag + f.variant}>
                    <div className="tags"><Mono>{f.flag}={f.variant}</Mono><Badge tone="info">{f.verdict === 'only' ? 'only with this variant' : 'more with this variant'}</Badge></div>
                    <p className="dim break" style={{ fontSize: 13 }}>{f.summary}</p>
                  </li>
                ))}
              </ul>
            )
          )}
        </Slot>
      </Panel>
    </section>
  );
}

// ---- artifacts ------------------------------------------------------------------------------

export function ArtifactReport({ inv }: { inv: Investigation }) {
  return (
    <Panel title="Readable stack" hint="build files looked up for the newest occurrence">
      <Slot q={inv.symbolication} what="artifact report">
        {(env) => {
          const r = env.data;
          const unresolved = r.lookups.filter((l) => l.now.reason && l.now.reason !== 'found');
          return (
            <div className="stack-gap" style={{ gap: 8 }}>
              <p className="dim" style={{ fontSize: 13 }}>{r.summary}</p>
              {unresolved.slice(0, 3).map((l, i) => (
                <div key={i} className="gap-box">
                  <div className="mono break" style={{ fontSize: 12 }}>{l.identity.file ?? l.identity.debug_id ?? l.identity.artifact_set_id}</div>
                  {l.now.explanation && <p>{l.now.explanation}</p>}
                  {l.fix && <p className="dim">What to do: {l.fix}</p>}
                </div>
              ))}
              {r.reprocess?.waiting_on && r.reprocess.waiting_on.length > 0 && <p className="cell-sub">The events wait for {r.reprocess.waiting_on.join(', ')}; they are processed again as soon as it is uploaded.</p>}
            </div>
          );
        }}
      </Slot>
    </Panel>
  );
}

// ---- hand over ------------------------------------------------------------------------------

export function HandOver({ project, issue, bundle }: { project: string; issue: IssueDetail; bundle: ReactNode }) {
  return (
    <Panel title="Hand over" hint="give the evidence to a developer or a coding agent">
      <div className="stack-gap" style={{ gap: 10 }}>
        <div className="actions">
          <a className="btn" href={api.handoffUrl(project, issue.id, 'markdown')} download={`argus-issue-${issue.short_id}-handoff.md`}>Download handoff (Markdown)</a>
          <a className="btn btn-quiet" href={api.reproUrl(project, issue.id)} download={`argus-issue-${issue.short_id}-repro.md`}>Reproduction steps</a>
        </div>
        <p className="muted" style={{ fontSize: 12.5 }}>The handoff lists what is known, what is missing and where to look, with every claim tied to its evidence. Paste it into a ticket or give it to a coding agent.</p>
        <Reproduction project={project} issueId={issue.id} />
        {bundle}
      </div>
    </Panel>
  );
}

export function EmptyEvidence({ title, children }: { title: string; children: ReactNode }) {
  return <Empty title={title}>{children}</Empty>;
}
