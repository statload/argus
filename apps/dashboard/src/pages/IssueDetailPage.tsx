import { useState, type FormEvent } from 'react';
import { Link, useParams, useSearchParams } from 'react-router';
import { ApiError, api, type IssueDetail, type IssueOccurrence } from '../api';
import { EventView } from '../components/EventView';
import { NextSteps, PriorityPanel } from '../components/NextSteps';
import { IssueNoise } from '../components/NoiseControls';
import { OutcomePanel } from '../components/OutcomePanel';
import {
  ArtifactReport, CausalPanel, DependencyFindings, Findings, FixPanel, FlagsPanel, HandOver, ImpactOperations, MissingEvidence, SuspectCommitsPanel, useInvestigation,
} from '../components/Investigation';
import { useProject } from '../components/Shell';
import {
  Badge, Disclosure, Empty, ErrorPanel, LevelBadge, LoadMore, Loading, Mono, Notices, Panel, PlatformTag, ProvisionalBadge, RowBars, StateBadge,
  SymbolicationBadge, SymbolicationMix, Time, issueStateLabel,
} from '../components/ui';
import { absTime, fmtInt, shortTime } from '../lib/format';
import { paths } from '../lib/paths';
import { usePaged, useQuery } from '../lib/useQuery';

type Target = 'new' | 'acknowledged' | 'resolved';

function StateActions({ project, issue, onChanged }: { project: string; issue: IssueDetail; onChanged: () => void }) {
  const [busy, setBusy] = useState<Target | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [resolving, setResolving] = useState(false);
  const [release, setRelease] = useState('');
  const [done, setDone] = useState<string | null>(null);
  const releases = useQuery((signal) => api.listReleases(project, { signal }), [project], resolving);

  async function apply(state: Target, resolvedIn?: string) {
    setBusy(state);
    setError(null);
    setDone(null);
    try {
      const res = await api.patchIssue(project, issue.id, { state, ...(resolvedIn ? { resolved_in_release: resolvedIn } : {}) });
      setDone(`${issueStateLabel(res.data.state)}. Was ${issueStateLabel(res.data.previous_state).toLowerCase()}.`);
      setResolving(false);
      onChanged();
    } catch (e) {
      const err = e instanceof ApiError ? e : null;
      setError(err?.status === 403 ? `You cannot change this issue: ${err.message}.` : `The state was not changed: ${err?.message ?? 'unexpected error'}.`);
    } finally {
      setBusy(null);
    }
  }

  const open = issue.state === 'new' || issue.state === 'regressed';
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 8, alignItems: 'flex-end', minWidth: 0 }}>
      <div className="actions" role="group" aria-label="Change issue state">
        {open && <button type="button" className="btn" disabled={busy !== null} onClick={() => void apply('acknowledged')}>{busy === 'acknowledged' ? 'Acknowledging…' : 'Acknowledge'}</button>}
        {issue.state !== 'resolved' && <button type="button" className="btn btn-primary" aria-expanded={resolving} disabled={busy !== null} onClick={() => setResolving((v) => !v)}>Resolve…</button>}
        {!open && <button type="button" className="btn" disabled={busy !== null} onClick={() => void apply('new')}>{busy === 'new' ? 'Reopening…' : 'Reopen'}</button>}
      </div>
      {resolving && (
        <form
          className="panel inline-form"
          style={{ padding: 12 }}
          onSubmit={(e: FormEvent) => { e.preventDefault(); void apply('resolved', release.trim() || undefined); }}
        >
          <label className="field">
            <span>Fixed in release (optional)</span>
            <input className="input mono" list="release-options" value={release} onChange={(e) => setRelease(e.target.value)} placeholder="app@1.2.1" maxLength={200} />
            <datalist id="release-options">{releases.data?.data.map((r) => <option key={r.release} value={r.release} />)}</datalist>
          </label>
          <button type="submit" className="btn btn-primary" disabled={busy !== null}>{busy === 'resolved' ? 'Resolving…' : 'Resolve issue'}</button>
          <button type="button" className="btn" onClick={() => setResolving(false)}>Cancel</button>
          <p className="muted" style={{ flexBasis: '100%', fontSize: 12.5, maxWidth: '52ch' }}>If the issue is seen again after it is resolved, the system marks it as regressed.</p>
        </form>
      )}
      {error && <p className="form-error" role="alert">{error}</p>}
      {done && <p className="toast" role="status">{done}</p>}
    </div>
  );
}

function Fingerprints({ project, issue }: { project: string; issue: IssueDetail }) {
  const successors = issue.successors ?? [];
  return (
    <Disclosure title="Grouping" hint={`${issue.fingerprints.length} ${issue.fingerprints.length === 1 ? 'fingerprint' : 'fingerprints'}`}>
      <p className="dim" style={{ fontSize: 13, marginBottom: 10 }}>Events are grouped into this issue when their fingerprint matches one of these. The components are the inputs that were hashed.</p>
      {issue.predecessor && (
        <p style={{ fontSize: 13, marginBottom: 10 }}>
          Split from <Link to={paths.issue(project, issue.predecessor.short_id)}>#{issue.predecessor.short_id}</Link> ({issue.predecessor.title}), which grouping v{issue.predecessor.grouping_version} kept together with other failures. Its history stays there.
        </p>
      )}
      {successors.length > 0 && (
        <p style={{ fontSize: 13, marginBottom: 10 }}>
          Grouping v{successors[0]!.grouping_version} tells failures of this issue apart; split into{' '}
          {successors.map((s, i) => <span key={s.id}>{i > 0 && ', '}<Link to={paths.issue(project, s.short_id)}>#{s.short_id}</Link></span>)}.
        </p>
      )}
      {issue.fingerprints.length === 0 && <p className="muted">No fingerprints recorded.</p>}
      <ul className="stack-gap" style={{ gap: 12 }}>
        {issue.fingerprints.map((f) => (
          <li key={f.fingerprint}>
            <div className="tags">
              <Mono>{f.fingerprint}</Mono>
              <span className="muted" style={{ fontSize: 12.5 }}>grouping v{f.grouping_version}</span>
              {f.provisional && <ProvisionalBadge />}
            </div>
            {f.components && f.components.length > 0 ? (
              <ol className="mono" style={{ fontSize: 12, marginTop: 5, paddingLeft: 10, borderLeft: '2px solid var(--line-strong)', display: 'flex', flexDirection: 'column', gap: 1 }}>
                {f.components.map((c, i) => <li key={i} className="break">{c}</li>)}
              </ol>
            ) : <p className="muted" style={{ fontSize: 12.5 }}>Components were not stored for this fingerprint.</p>}
          </li>
        ))}
      </ul>
    </Disclosure>
  );
}

function Occurrences({ project, issue, selected }: { project: string; issue: IssueDetail; selected: string | null }) {
  const list = usePaged(
    (cursor, signal) => api.issueEvents(project, issue.id, { cursor, limit: 25 }, { signal }),
    (data: IssueOccurrence[]) => data,
    [project, issue.id],
  );
  return (
    <Panel title="Occurrences" hint={`${fmtInt(issue.occurrence_count)} in total, newest first`} flush>
      {list.error && !list.items.length ? <p className="muted" style={{ padding: '0 14px 12px' }}>Occurrences could not be loaded ({list.error.code}).</p>
        : list.loading ? <Loading rows={4} label="Loading occurrences" />
        : list.items.length === 0 ? <Empty title="No occurrences retained">The individual events of this issue have expired under retention. Counts are kept.</Empty>
        : (
          <>
            <ul className="occ-list">
              {list.items.map((o) => (
                <li key={o.event_id}>
                  <Link to={paths.issue(project, issue.short_id, o.event_id)} aria-current={o.event_id === selected ? 'true' : undefined} replace preventScrollReset>
                    <span title={absTime(o.occurred_at)}>{shortTime(o.occurred_at)}</span>
                    <SymbolicationBadge status={o.symbolication_status} />
                    <span className="sub">
                      <span className="mono">{o.release ?? 'no release'}</span>
                      {o.environment && <span>{o.environment}</span>}
                      <span>{o.session_id ? 'has session' : 'no session'}</span>
                    </span>
                  </Link>
                </li>
              ))}
            </ul>
            <LoadMore hasMore={list.hasMore} loading={list.loadingMore} onClick={list.loadMore} shown={list.items.length} noun="occurrences" />
          </>
        )}
    </Panel>
  );
}

function BundleButton({ project, issue }: { project: string; issue: IssueDetail }) {
  const [state, setState] = useState<'idle' | 'busy' | 'failed'>('idle');
  async function download() {
    setState('busy');
    try {
      const env = await api.issueBundle(project, issue.id);
      const url = URL.createObjectURL(new Blob([JSON.stringify(env, null, 2)], { type: 'application/json' }));
      const a = document.createElement('a');
      a.href = url;
      a.download = `argus-issue-${issue.short_id}-bundle.json`;
      a.click();
      URL.revokeObjectURL(url);
      setState('idle');
    } catch {
      setState('failed');
    }
  }
  return (
    <div>
      <button type="button" className="btn" onClick={() => void download()} disabled={state === 'busy'}>{state === 'busy' ? 'Preparing…' : 'Download investigation bundle'}</button>
      <p className="muted" style={{ fontSize: 12.5, marginTop: 6 }}>
        {state === 'failed' ? 'The bundle could not be prepared. Try again.' : 'The bounded evidence package an agent receives for this issue, as JSON.'}
      </p>
    </div>
  );
}

export function IssueDetailPage() {
  const project = useProject();
  const { issue: issueRef = '' } = useParams();
  const [params] = useSearchParams();
  const q = useQuery((signal) => api.getIssue(project, issueRef, { signal }), [project, issueRef]);

  if (q.error) return <ErrorPanel error={q.error} what="issue" onRetry={q.reload} />;
  if (!q.data) return <div className="panel"><Loading rows={6} label="Loading issue" /></div>;

  const env = q.data;
  const issue = env.data;
  const selected = params.get('event') ?? issue.sample_event_ids[0] ?? null;
  const maxRelease = issue.releases.reduce((sum, r) => sum + r.count, 0);

  return (
    <>
      <header className="page-head">
        <div style={{ minWidth: 0, flex: '1 1 420px' }}>
          <nav className="crumbs" aria-label="Breadcrumb"><Link to={paths.issues(project)}>Issues</Link><span aria-hidden="true">/</span><span>#{issue.short_id}</span></nav>
          <h1>{issue.title}</h1>
          <p className="sub mono" style={{ fontSize: 13 }}>{issue.culprit ?? 'culprit unknown'}</p>
          <div className="tags" style={{ marginTop: 9 }}>
            <StateBadge state={issue.state} />
            {issue.provisional && <ProvisionalBadge />}
            <LevelBadge level={issue.level} />
            <PlatformTag platform={issue.platform} />
            {issue.environments.map((e) => <Badge key={e} tone="outline" plain>{e}</Badge>)}
            {issue.state === 'resolved' && (
              <span className="muted" style={{ fontSize: 12.5 }}>
                resolved <Time iso={issue.resolved_at} />{issue.resolved_in_release ? <> in <Mono>{issue.resolved_in_release}</Mono></> : null}
              </span>
            )}
          </div>
        </div>
        <StateActions project={project} issue={issue} onChanged={q.reload} />
      </header>

      <section className="panel" aria-label="Impact">
        <dl className="figures" style={{ marginTop: 0, borderTop: 0, borderRadius: 'var(--r-m)', overflow: 'hidden' }}>
          <div><dt>Occurrences</dt><dd>{fmtInt(issue.occurrence_count)}</dd></div>
          <div><dt>Sessions affected</dt><dd>{fmtInt(issue.sessions_affected)}</dd></div>
          <div><dt>Subjects affected</dt><dd>{fmtInt(issue.subjects_affected)}<small title="Subject ids are unverified client claims">claimed ids</small></dd></div>
          <div><dt>First seen</dt><dd style={{ fontSize: 15 }}><Time iso={issue.first_seen_at} /><small>{issue.first_release ?? 'no release'}</small></dd></div>
          <div><dt>Last seen</dt><dd style={{ fontSize: 15 }}><Time iso={issue.last_seen_at} /><small>{issue.last_release ?? 'no release'}</small></dd></div>
        </dl>
      </section>

      <PriorityPanel issue={issue} />
      <OutcomePanel project={project} issue={issue} />
      <IssueNoise project={project} issueId={issue.id} />

      <Notices warnings={env.warnings} truncated={env.truncated} title="About this issue" />

      <Investigate project={project} issue={issue} selected={selected} maxRelease={maxRelease} />
    </>
  );
}

/** The investigation screen below the header: what was found first, then the evidence, all on one page. */
function Investigate({ project, issue, selected, maxRelease }: { project: string; issue: IssueDetail; selected: string | null; maxRelease: number }) {
  const inv = useInvestigation(project, issue.id);
  return (
    <>
      <ImpactOperations inv={inv} />
      <Findings project={project} inv={inv} />
      <NextSteps project={project} issue={issue} inv={inv} />
      <nav className="jump" aria-label="On this page">
        <a href="#causal">How it happened</a>
        <a href="#stack">Stack and context</a>
        <a href="#coverage">What is missing</a>
        <a href="#dependencies">Dependencies</a>
        <a href="#commits">Changes and owners</a>
        <a href="#fix">Fix</a>
      </nav>
      <div className="cols">
        <div>
          <CausalPanel project={project} inv={inv} />
          <section id="stack" tabIndex={-1} className="anchor stack-gap">
            {selected
              ? <EventView key={selected} project={project} eventId={selected} />
              : <div className="panel"><Empty title="No sample event">Every occurrence of this issue has expired under retention, so there is no stack or context to show. Counts, grouping and links found earlier are kept.</Empty></div>}
          </section>
          <DependencyFindings project={project} inv={inv} />
        </div>
        <div>
          <MissingEvidence inv={inv} />
          <SuspectCommitsPanel inv={inv} />
          <FixPanel project={project} issue={issue} inv={inv} />
          <Occurrences project={project} issue={issue} selected={selected} />
          <Panel title="Releases" hint="occurrences per release, top 10">
            <RowBars rows={issue.releases.map((r) => ({
              key: r.release ?? '(none)',
              label: r.release ? <Mono>{r.release}</Mono> : <span className="muted">no release reported</span>,
              value: r.count,
              note: maxRelease > 0 ? `${Math.round((r.count / maxRelease) * 100)}%` : undefined,
            }))} />
          </Panel>
          <FlagsPanel inv={inv} />
          <Panel title="Symbolication" hint="of this issue's error events">
            <SymbolicationMix counts={issue.symbolication} />
          </Panel>
          <ArtifactReport inv={inv} />
          <Fingerprints project={project} issue={issue} />
          <HandOver project={project} issue={issue} bundle={<BundleButton project={project} issue={issue} />} />
        </div>
      </div>
    </>
  );
}
