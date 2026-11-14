// The issue's priority and "What to do next" on the investigation screen (docs/adr/0037): the
// available next actions in order, each with its state, from data the page already reads.

import type { ReactNode } from 'react';
import { api, type IssueDetail, type Json } from '../api';
import { useAuth } from '../auth';
import { fmtInt } from '../lib/format';
import { PRIORITY_MEANS, supportingReasons, uncertaintyText } from '../lib/priority';
import { SCORE_LABEL } from '../lib/plain';
import { useQuery } from '../lib/useQuery';
import type { Investigation } from './Investigation';
import { Badge, Mono, Panel, PriorityBadge, Time } from './ui';

/** Why the issue is where it is in the list: the server's sentence, then its supporting reasons. */
export function PriorityPanel({ issue }: { issue: IssueDetail }) {
  const p = issue.priority;
  const unsure = uncertaintyText(p);
  return (
    <section className="panel" aria-label="Priority">
      <div className="panel-body">
        <div className="tags">
          <PriorityBadge priority={p} resolved={issue.state === 'resolved'} />
          {p?.level ? <span className="dim" style={{ fontSize: 13 }}>{PRIORITY_MEANS[p.level]}</span>
            : issue.state === 'resolved' ? <span className="dim" style={{ fontSize: 13 }}>Resolved issues have no priority.</span>
            : <span className="dim" style={{ fontSize: 13 }}>Argus ranks an issue moments after its events arrive.</span>}
          {p?.assessed_at && <span className="muted" style={{ fontSize: 12.5 }}>assessed <Time iso={p.assessed_at} /></span>}
        </div>
        {p?.summary && <p className="issue-why" style={{ fontSize: 15, marginTop: 8 }}>{p.summary}</p>}
        {unsure && <p className="issue-unsure">{unsure}</p>}
        {supportingReasons(p).filter((r) => r.code !== 'impact_may_be_larger').length > 0 && (
          <ul className="priority-reasons" aria-label="Why this priority">
            {supportingReasons(p).filter((r) => r.code !== 'impact_may_be_larger').map((r) => <li key={r.code + r.text} data-code={r.code}>{r.text}</li>)}
          </ul>
        )}
      </div>
    </section>
  );
}

interface Step {
  key: string;
  title: string;
  state: ReactNode;
  body: ReactNode;
}

const str = (v: Json | undefined): string | null => (typeof v === 'string' && v !== '' ? v : null);

function useTriageStep(project: string, issue: IssueDetail): Step {
  const q = useQuery((s) => api.issueTriage(project, issue.id, { signal: s }), [project, issue.id]);
  const d = q.data?.data;
  const result = d?.result as Record<string, Json> | null | undefined;
  const hypotheses = Array.isArray(result?.hypotheses) ? (result!.hypotheses as Array<Record<string, Json>>) : [];
  const top = hypotheses[0];
  let state: ReactNode = <Badge tone="outline">Checking…</Badge>;
  let body: ReactNode = 'Looking whether a triage result is stored.';
  if (q.error) {
    state = <Badge tone="outline">Unknown</Badge>;
    body = 'Whether triage ran could not be read.';
  } else if (d && top) {
    state = <Badge tone="info">Result stored</Badge>;
    body = (
      <>
        <span className="break">{str(top.statement) ?? 'A hypothesis was stored.'}</span>{' '}
        <span className="muted">Confidence: {str(top.confidence) ?? 'not stated'}. A model's hypothesis, not an established cause: check it against the evidence above.</span>
        {Array.isArray(top.coverage_limits) && top.coverage_limits.length > 0 && <span className="muted"> Evidence limit: {(top.coverage_limits as Json[]).filter((x) => typeof x === 'string').join('; ')}.</span>}
      </>
    );
  } else if (d && result) {
    state = <Badge tone="neutral">No hypothesis</Badge>;
    body = str(result.no_hypothesis_reason) ?? 'The model found the evidence insufficient for a hypothesis.';
  } else if (d && !d.available) {
    state = <Badge tone="outline">Not set up</Badge>;
    body = 'No model provider is configured on this server, so triage cannot run. The server operator adds a provider key; a project admin then turns triage on.';
  } else if (d && !d.enabled) {
    state = <Badge tone="outline">Off</Badge>;
    body = 'A provider is configured, but triage is off for this project. A project admin can turn it on in the triage settings.';
  } else if (d) {
    state = <Badge tone="outline">Not run yet</Badge>;
    body = 'Triage is on; no run has finished for this issue yet. It runs automatically for new and returning issues.';
  }
  return { key: 'triage', title: 'Ask triage for a hypothesis', state, body };
}

export function NextSteps({ project, issue, inv }: { project: string; issue: IssueDetail; inv: Investigation }) {
  const { canWrite } = useAuth();
  const facts = issue.priority?.facts ?? {};
  const limits = inv.coverage.data?.data.limits;
  const score = inv.coverage.data?.data.score.level;
  const suspects = inv.suspects.data?.data;
  const attempts = inv.attempts.data?.data ?? [];
  const v = inv.verification.data?.data;
  const owners = (suspects?.owners?.files ?? []).flatMap((f) => f.owners ?? []);
  const firstOwner = owners[0] ?? (Array.isArray(facts.suspect_owner) ? (facts.suspect_owner as Json[]).find((o) => typeof o === 'string') as string | undefined : undefined);
  const triage = useTriageStep(project, issue);
  const nSuspects = suspects?.suspects?.length ?? 0;
  const flow = issue.priority?.reasons.find((r) => r.code.includes('flow'))?.value as Record<string, Json> | null | undefined;

  const steps: Step[] = [
    {
      key: 'cause', title: 'Read what Argus found and how far the evidence goes',
      state: limits ? <Badge tone={limits.level === 'high' ? 'good' : limits.level === 'medium' ? 'warn' : 'bad'}>Evidence limit {limits.level}</Badge>
        : score ? <Badge tone="neutral">{SCORE_LABEL[score] ?? score}</Badge> : <Badge tone="outline">Checking…</Badge>,
      body: <><a href="#causal">How it happened</a> and <a href="#coverage">what is missing</a>{limits ? <>: {limits.statement}</> : '.'}</>,
    },
    {
      key: 'suspect', title: 'See the suspect change and who owns the code',
      state: suspects ? <Badge tone={suspects.status === 'suspects' ? 'info' : 'neutral'}>{suspects.status === 'suspects' ? `${fmtInt(nSuspects)} suspect ${nSuspects === 1 ? 'change' : 'changes'}` : 'No suspect change'}</Badge>
        : facts.has_suspect ? <Badge tone="info">Suspect change</Badge> : <Badge tone="outline">Checking…</Badge>,
      body: <>{suspects?.summary ?? 'Commits between the last good release and the failing one that touched the failing code.'}{firstOwner && <> Owner: <Mono>{firstOwner}</Mono>.</>} <a href="#commits">Changes and owners</a></>,
    },
    {
      key: 'handoff', title: 'Hand it to a developer or a coding agent',
      state: <Badge tone="neutral">Ready</Badge>,
      body: <><a href={api.handoffUrl(project, issue.id, 'markdown')} download={`argus-issue-${issue.short_id}-handoff.md`}>Download the handoff</a>: what is known, what is missing, where to look and how the fix will be judged.</>,
    },
    triage,
    {
      key: 'fix', title: 'Record the fix attempt',
      state: attempts.length > 0 ? <Badge tone="info">{fmtInt(attempts.length)} recorded</Badge> : <Badge tone="outline">None yet</Badge>,
      body: attempts.length > 0 ? <>{attempts[0]!.status_line}. <a href="#fix">Fix and verification</a></>
        : canWrite ? <>Paste the pull request in <a href="#fix">Fix and verification</a> once a change is proposed.</>
        : <>A project admin, or a coding agent with a fix key, records the pull request (<a href="#fix">Fix and verification</a>).</>,
    },
    {
      key: 'verify', title: 'What Argus checks after the fix ships',
      state: v?.state ? <Badge tone={v.state === 'verified' ? 'good' : v.state === 'recurred' ? 'bad' : 'neutral'}>{v.state === 'verified' ? 'Fix held' : v.state === 'recurred' ? 'Came back' : 'Waiting'}</Badge> : <Badge tone="outline">After the fix</Badge>,
      body: (
        <>
          When the issue is resolved in the release that carries the fix, Argus watches that release:
          {typeof v?.required_exposure === 'number' ? <> {fmtInt(v.required_exposure)} {v.basis ?? 'units'} without the error coming back ({fmtInt(v.exposure_since_fix ?? 0)} so far)</> : ' enough sessions or events without the error coming back'}
          {flow && typeof flow.flow === 'string' ? <>, including enough finished runs of <Mono>{flow.flow}</Mono></> : null}
          . If it returns, the issue is marked regressed and its priority rises.
        </>
      ),
    },
  ];
  return (
    <Panel title="What to do next" hint="in this order">
      <ol className="next-steps">
        {steps.map((s) => (
          <li key={s.key} data-step={s.key}>
            <b>{s.title} {s.state}</b>
            <div>{s.body}</div>
          </li>
        ))}
      </ol>
    </Panel>
  );
}
