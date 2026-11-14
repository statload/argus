import { useState, type ReactElement } from 'react';
import { Link } from 'react-router';
import type { CausalAnalysis, CausalEdge, CausalGraph, CausalNode, CausalUnit, IssueLink } from '../api';
import { fmtInt, shortTime } from '../lib/format';
import { paths } from '../lib/paths';
import { STRENGTH_HELP, edgeKindLabel, nodeTypeLabel, ruleLabel, strengthLabel, strengthTone } from '../lib/plain';
import { Badge, Mono, PlatformTag } from './ui';

/** The three line styles, explained once per screen. Proven solid, inferred dashed, nearby dotted. */
export function StrengthLegend() {
  return (
    <ul className="strength-legend" aria-label="How sure a link is">
      {(['proven', 'inferred', 'correlation_only'] as const).map((s) => (
        <li key={s} title={STRENGTH_HELP[s]}>
          <i className="line" data-strength={s} aria-hidden="true" />
          <b>{strengthLabel(s)}</b>
          <span>{STRENGTH_HELP[s]}</span>
        </li>
      ))}
    </ul>
  );
}

function IssueChip({ project, issue }: { project: string; issue: { id: string; short_id: number; title: string } | null | undefined }) {
  if (!issue) return null;
  return <Link to={paths.issue(project, issue.short_id)} className="chain-issue">#{issue.short_id} {issue.title}</Link>;
}

function NodeBox({ project, node, unit, role }: { project: string; node: CausalNode | undefined; unit?: CausalUnit; role: 'root' | 'step' | 'focus' }) {
  const label = node?.label ?? unit?.label ?? 'A step that was not received';
  const unobserved = node?.observed === false;
  const issue = unit?.issues?.[0] ?? null;
  return (
    <li className={`chain-node${role === 'focus' ? ' focus' : ''}${unobserved ? ' unobserved' : ''}`}>
      <div className="tags">
        <span className="chain-type">{role === 'focus' ? 'This error' : role === 'root' ? 'Earliest linked failure' : nodeTypeLabel(node?.type ?? unit?.type ?? 'span')}</span>
        {node?.failed && role !== 'focus' && <Badge tone="bad" plain>failed</Badge>}
        {unobserved && <Badge tone="hatched">not received</Badge>}
      </div>
      <div className="chain-label break">{label}</div>
      <div className="chain-meta">
        <PlatformTag platform={node?.platform ?? unit?.platform} />
        {node?.release && <Mono>{node.release}</Mono>}
        {node?.occurred_at && <span title={node.occurred_at}>{shortTime(node.occurred_at)}</span>}
        <IssueChip project={project} issue={issue} />
        {!issue && node?.event_id && role !== 'focus' && <Link to={paths.event(project, node.event_id)}>Open event</Link>}
      </div>
      {role === 'root' && unit?.why_the_chain_ends_here && <p className="chain-why">{unit.why_the_chain_ends_here}</p>}
    </li>
  );
}

function LinkLine({ edge, kind, rule, strength }: { edge?: CausalEdge; kind: string; rule: string; strength: string }) {
  return (
    <li className="chain-link" data-strength={strength} aria-label={`${strengthLabel(strength)} link: ${edgeKindLabel(kind)}, ${ruleLabel(rule)}`}>
      <Badge tone={strengthTone(strength)} title={STRENGTH_HELP[strength]}>{strengthLabel(strength)}</Badge>
      <span><b>{edgeKindLabel(kind)}</b> <span className="dim">· {ruleLabel(rule)}</span></span>
      {edge?.basis && typeof edge.basis.clock_skew_ms === 'number' && <span className="muted">clocks differ by {fmtInt(edge.basis.clock_skew_ms)} ms; order taken from the link</span>}
    </li>
  );
}

/** One occurrence's chain, earliest linked failure first, the focus last. */
export function CausalChain({ project, graph, analysis }: { project: string; graph: CausalGraph['graph']; analysis: CausalAnalysis }) {
  const nodes = new Map(graph.nodes.map((n) => [n.id, n]));
  const edges = new Map(graph.edges.map((e) => [e.ref, e]));
  const hops = [...analysis.hops].reverse(); // hops[0] ends at the focus
  const root = analysis.root_candidates[0];
  if (hops.length === 0) {
    return (
      <div className="chain-empty">
        <ol className="chain"><NodeBox project={project} node={nodes.get(analysis.focus.node)} unit={analysis.focus} role="focus" /></ol>
        <p className="dim">No earlier failure is linked to this one by any id. Either it started here, or the step that caused it was not captured (see what is missing).</p>
      </div>
    );
  }
  const items: ReactElement[] = [];
  hops.forEach((h, i) => {
    const causeUnit = i === 0 ? root : undefined;
    items.push(<NodeBox key={`n${i}`} project={project} node={nodes.get(h.cause)} unit={causeUnit ?? unitFor(analysis, h.cause)} role={i === 0 ? 'root' : 'step'} />);
    items.push(<LinkLine key={`e${i}`} edge={edges.get(h.edge)} kind={h.kind} rule={h.rule} strength={h.strength} />);
  });
  items.push(<NodeBox key="focus" project={project} node={nodes.get(analysis.focus.node)} unit={analysis.focus} role="focus" />);
  const gaps = graph.gaps.filter((g) => g.node === null || hops.some((h) => h.cause === g.node || h.effect === g.node));
  return (
    <>
      <ol className="chain" aria-label="Causal chain, earliest linked failure first">{items}</ol>
      {gaps.length > 0 && (
        <ul className="chain-gaps" aria-label="What is missing in this chain">
          {gaps.map((g, i) => <li key={i}>{g.message}</li>)}
        </ul>
      )}
    </>
  );
}

function unitFor(a: CausalAnalysis, node: string): CausalUnit | undefined {
  return [...a.root_candidates, ...a.consequences, ...a.same_cause, ...a.unlinked].find((u) => u.node === node || (u as { nodes?: string[] }).nodes?.includes(node));
}

function linkSentence(l: IssueLink, direction: 'cause' | 'consequence'): string {
  const share = `${fmtInt(l.occurrences)} of ${fmtInt(l.of_examined)} examined occurrences`;
  const how = l.proven > 0 && l.inferred_only === 0 ? 'proven' : l.proven === 0 ? 'inferred, not proven' : `${fmtInt(l.proven)} proven, ${fmtInt(l.inferred_only)} inferred`;
  return `${direction === 'consequence' ? (l.usually ? 'Usually caused by' : 'Sometimes caused by') : l.usually ? 'Usually causes' : 'Sometimes causes'} this (${share}, ${how})`;
}

/** Links between this issue and other issues, counted over every examined occurrence. */
export function IssueLinksList({ project, links }: { project: string; links: { cause_of: IssueLink[]; consequence_of: IssueLink[]; examined: number } }) {
  const rows = [
    ...links.consequence_of.map((l) => ({ l, dir: 'consequence' as const })),
    ...links.cause_of.map((l) => ({ l, dir: 'cause' as const })),
  ];
  if (rows.length === 0) return <p className="muted">No other issue is linked to this one in the {fmtInt(links.examined)} occurrences examined.</p>;
  return (
    <ul className="lead-list">
      {rows.map(({ l, dir }) => {
        const strength = l.proven > 0 ? 'proven' : 'inferred';
        return (
          <li key={`${dir}${l.issue_id}`}>
            <i className="line" data-strength={strength} aria-hidden="true" />
            <div>
              <div><Link to={paths.issue(project, l.short_id)} className="strong-link">#{l.short_id} {l.title}</Link></div>
              <div className="cell-sub">{dir === 'consequence' ? linkSentence(l, 'consequence') : linkSentence(l, 'cause').replace('this', `#${l.short_id}`)} · {ruleLabel(l.rules[0] ?? '')}</div>
            </div>
            <Badge tone={strengthTone(strength)}>{strengthLabel(strength)}</Badge>
          </li>
        );
      })}
    </ul>
  );
}

/** Everything the causal graph says about one issue: links to other issues, one occurrence's chain, and what only happened nearby. */
export function CausalPanelBody({ project, data }: { project: string; data: CausalGraph }) {
  const analyses = data.analysis.filter((a) => a.is_failure);
  const [index, setIndex] = useState(0);
  const a = analyses[Math.min(index, analyses.length - 1)];
  // Other issues only: other occurrences of this issue, and issues already linked above, are not news.
  const known = new Set<string>([a?.focus.issue_id ?? '', ...(data.issue_links?.cause_of ?? []).map((l) => l.issue_id), ...(data.issue_links?.consequence_of ?? []).map((l) => l.issue_id)]);
  const seen = new Set<string>();
  const others = (a?.unlinked ?? []).filter((u) => {
    const id = u.issues[0]?.id;
    if (!id || known.has(id) || seen.has(id)) return false;
    seen.add(id);
    return true;
  });
  const nearby = others.filter((u) => u.relation === 'correlation_only');
  const unproven = others.filter((u) => u.relation !== 'correlation_only');
  return (
    <div className="stack-gap" style={{ gap: 14 }}>
      <StrengthLegend />
      {data.issue_links && (
        <section aria-label="Links to other issues">
          <h3 className="sub-h">Across all examined occurrences</h3>
          <IssueLinksList project={project} links={data.issue_links} />
        </section>
      )}
      {a ? (
        <section aria-label="One occurrence step by step">
          <div className="sub-h-row">
            <h3 className="sub-h">One occurrence, step by step</h3>
            {analyses.length > 1 && (
              <div className="actions" role="group" aria-label="Choose an occurrence">
                {analyses.map((x, i) => (
                  <button key={x.focus.node} type="button" className="btn btn-quiet" aria-pressed={i === index} onClick={() => setIndex(i)}>
                    {i === 0 ? 'Newest' : `Occurrence ${i + 1}`}
                  </button>
                ))}
              </div>
            )}
          </div>
          <CausalChain project={project} graph={data.graph} analysis={a} />
        </section>
      ) : <p className="muted">No occurrence of this issue is retained with its context, so there is no chain to show.</p>}
      {(nearby.length > 0 || unproven.length > 0) && (
        <section aria-label="Happened nearby, not linked">
          <h3 className="sub-h">Happened around the same time, not linked</h3>
          <p className="dim" style={{ fontSize: 13 }}>Other failures seen with this occurrence that no id links to it. They may be unrelated.</p>
          <ul className="lead-list">
            {[...nearby, ...unproven].slice(0, 8).map((u) => (
              <li key={u.node}>
                <i className="line" data-strength="correlation_only" aria-hidden="true" />
                <div>
                  <div className="break">{u.issues[0] ? <Link to={paths.issue(project, u.issues[0].short_id)}>#{u.issues[0].short_id} {u.issues[0].title}</Link> : u.label}</div>
                  <div className="cell-sub">{u.relation === 'correlation_only' ? 'recorded right next to it on the same device' : 'in the same evidence, nothing joins them'}</div>
                </div>
                <Badge tone="neutral">{u.relation === 'correlation_only' ? strengthLabel('correlation_only') : 'Not linked'}</Badge>
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}
