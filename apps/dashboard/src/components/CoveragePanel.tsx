import type { TimelineCoverageModel } from '../lib/coverage';
import { fmtInt } from '../lib/format';
import { Badge } from './ui';

const SEG_CLASS = { shown: 'accent', not_loaded: 'soft', missing: 'hatched' } as const;

/**
 * How much of the session is actually on screen. Built from the envelope's `coverage`; the
 * server's own sentences are listed underneath, verbatim. Missing data is drawn hatched, in
 * proportion, so an incomplete timeline looks incomplete before anything is read.
 */
export function CoveragePanel({ model, warnings, gapsInView }: { model: TimelineCoverageModel; warnings: string[]; gapsInView: number }) {
  const total = model.segments.reduce((sum, s) => sum + s.count, 0);
  const levelLabel = model.level === 'complete' ? 'Complete as far as reported' : model.level === 'incomplete' ? 'Incomplete' : 'Unknown';
  return (
    <section className="coverage" data-level={model.level} aria-label="Timeline coverage">
      <div className="strip" aria-hidden="true" />
      <div className="coverage-body">
        <div className="tags">
          <h2>{model.headline}</h2>
          <Badge tone={model.level === 'complete' ? 'good' : model.level === 'incomplete' ? 'hatched' : 'warn'}>Coverage: {levelLabel}</Badge>
        </div>
        {total > 0 && (
          <>
            <div className="segbar" role="img" aria-label={model.segments.map((s) => `${s.label}: ${s.count}`).join(', ')}>
              {model.segments.map((s) => <span key={s.key} className={SEG_CLASS[s.key]} style={{ flexGrow: s.count, flexBasis: 0 }} title={`${s.label}: ${fmtInt(s.count)}`} />)}
            </div>
            <div className="coverage-legend">
              {model.segments.map((s) => (
                <span key={s.key}><i className={`legend-swatch ${SEG_CLASS[s.key]}`} aria-hidden="true" />{s.label} <b>{fmtInt(s.count)}</b></span>
              ))}
            </div>
          </>
        )}
        <dl className="coverage-facts">
          <div><dt>Events received</dt><dd>{model.received === null ? 'unknown' : fmtInt(model.received)}</dd></div>
          <div><dt>Dropped by the SDK</dt><dd>{fmtInt(model.sdkDropped)}</dd></div>
          <div><dt>Highest sequence</dt><dd>{model.maxSequence === null ? 'unknown' : fmtInt(model.maxSequence)}</dd></div>
          <div><dt>Gaps located below</dt><dd>{fmtInt(gapsInView)}</dd></div>
          {model.retentionDays !== null && <div><dt>Timeline retention</dt><dd>{model.retentionDays} days</dd></div>}
        </dl>
        {warnings.length > 0 && (
          <ul className="notices" style={{ display: 'block', border: 0, background: 'none', fontSize: 13 }}>
            {warnings.map((w) => <li key={w}>{w}</li>)}
          </ul>
        )}
        {model.level === 'complete' && (
          <p className="muted" style={{ fontSize: 12.5 }}>This means no drop was reported and no sequence number is missing. Events an SDK never created, or a device that never came back online, cannot be seen from here.</p>
        )}
      </div>
    </section>
  );
}
