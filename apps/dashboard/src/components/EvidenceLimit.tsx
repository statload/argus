import type { EvidenceLimits } from '../api/types';
import { Badge } from './ui';

/**
 * The limit of any conclusion drawn from an issue's evidence, exactly as the server states it
 * (`data.limits` of the coverage answer, docs/adr/0029). Nothing is re-judged here: the API, MCP,
 * the handoff and this panel carry the same block, so they cannot disagree.
 */
export function EvidenceLimit({ limits }: { limits: EvidenceLimits }) {
  const tone = limits.level === 'low' ? 'bad' : limits.level === 'medium' ? 'warn' : limits.known_complete ? 'good' : 'hatched';
  return (
    <section className="evidence-limit" aria-label="Limit of conclusions" data-level={limits.level} data-known-complete={limits.known_complete}>
      <div className="tags">
        <Badge tone={tone}>Coverage: {limits.level}</Badge>
        {!limits.known_complete && <Badge tone="outline" plain>not known to be complete</Badge>}
      </div>
      <p style={{ marginTop: 6 }}>{limits.statement}</p>
      {(limits.lowered_by.length > 0 || limits.not_assessed.length > 0 || (limits.evidence_gone ?? []).length > 0) && (
        <ul className="notices" style={{ display: 'block', border: 0, background: 'none', fontSize: 13 }}>
          {limits.lowered_by.map((g) => <li key={`${g.code}:${g.message}`}><b>{g.dimension}</b> (caps at {g.caps_score_at}): {g.message}</li>)}
          {limits.not_assessed.map((d) => <li key={`na:${d.dimension}`}><b>{d.dimension}</b> (not assessed): {d.summary}</li>)}
          {(limits.evidence_gone ?? []).map((g) => <li key={`gone:${g.code}:${g.message}`}><b>{g.dimension}</b> (evidence gone): {g.message}</li>)}
        </ul>
      )}
    </section>
  );
}
