import { useMemo } from 'react';
import { Link, useParams } from 'react-router';
import { api } from '../api';
import { useProject } from '../components/Shell';
import { EventDetailBlock, TimelineEventRow, describeEvent } from '../components/TimelineEventRow';
import { Badge, Empty, ErrorPanel, Loading, Mono, Notices, Panel, PlatformTag, platformLabel, useToggleSet } from '../components/ui';
import { absTime, fmtDuration, fmtInt } from '../lib/format';
import { paths } from '../lib/paths';
import { axisTicks, buildWaterfall, type WaterfallRow } from '../lib/trace';
import { useQuery } from '../lib/useQuery';

function spanTitle(row: WaterfallRow): string {
  const { name, summary } = describeEvent(row.span);
  return row.span.kind === 'network' && summary ? `${name} (${summary})` : name;
}

function SpanRow({ row, totalMs, ticks, open, onToggle, project }: { row: WaterfallRow; totalMs: number; ticks: number[]; open: boolean; onToggle: () => void; project: string }) {
  const left = (row.startMs / totalMs) * 100;
  const width = Math.max(0.4, (row.durationMs / totalMs) * 100);
  // The duration sits right of the bar when there is room; otherwise inside a wide bar's right
  // end, or left of a short bar that ends at the edge.
  const crowded = left + width > 80;
  const inside = crowded && width > 14;
  const id = `span-${row.span.event_id}`;
  const title = spanTitle(row);
  return (
    <li className={`wf-row${row.missingParent ? ' orphan-row' : ''}`}>
      <button type="button" className="wf-label" aria-expanded={open} aria-controls={id} onClick={onToggle}>
        {Array.from({ length: row.depth }, (_, i) => <span key={i} className="wf-indent" style={{ width: 12 }} aria-hidden="true" />)}
        <span className="caret" aria-hidden="true" />
        <span className="wf-name" title={title}>{title}</span>
        <span className="sr-only">
          , {platformLabel(row.span.platform)}, depth {row.depth}, starts at {fmtDuration(row.startMs)}, {row.hasDuration ? `takes ${fmtDuration(row.durationMs)}` : 'no duration reported'}
          {row.isError ? ', error' : ''}{row.missingParent ? ', parent span missing' : ''}
        </span>
      </button>
      <div className="wf-track" aria-hidden="true">
        {ticks.map((t) => <span key={t} className="wf-grid" style={{ left: `${(t / totalMs) * 100}%` }} />)}
        <span className={`wf-bar${row.isError ? ' error' : ''}${row.missingParent ? ' orphan' : ''}`} data-p={row.span.platform ?? ''} style={{ left: `${left}%`, width: `${width}%` }} />
        <span className={`wf-dur${inside ? ' inside' : ''}`} style={inside ? { right: `${Math.max(0, 100 - left - width)}%` } : crowded ? { right: `${100 - left}%` } : { left: `${left + width}%` }}>
          {row.hasDuration ? fmtDuration(row.durationMs) : 'no duration'}
        </span>
      </div>
      <div style={{ gridColumn: '1 / -1', padding: '0 14px 7px', marginTop: -2 }} className="tags">
        <PlatformTag platform={row.span.platform} />
        {row.span.span?.kind && <span className="muted" style={{ fontSize: 12.5 }}>{row.span.span.kind}</span>}
        {row.isError && <Badge tone="bad">Error{row.span.error_code ? `: ${row.span.error_code}` : ''}</Badge>}
        {row.missingParent && <Badge tone="hatched" title="This span names a parent that was never received. It is shown as a root so the break is visible.">Parent span missing</Badge>}
        {row.errorEvents.map((e) => (
          <Link key={e.event_id} to={paths.event(project, e.event_id)} style={{ fontSize: 12.5 }}>
            {e.exception?.type ?? 'Error'} event
          </Link>
        ))}
      </div>
      {open && (
        <div className="wf-detail" id={id}>
          {row.missingParent && <p className="dim" style={{ fontSize: 13 }}>Expected parent <Mono>{row.span.parent_span_id}</Mono> is not in this trace: the hop was unsampled, dropped, or not instrumented.</p>}
          <EventDetailBlock event={row.span} project={project} />
          {row.span.events.length > 0 && (
            <div>
              <div className="muted" style={{ fontSize: 12.5, marginBottom: 3 }}>Events recorded inside this span</div>
              <ul style={{ display: 'flex', flexDirection: 'column', gap: 3 }}>
                {row.span.events.map((e) => {
                  const d = describeEvent(e);
                  return <li key={e.event_id}><Link to={paths.event(project, e.event_id)}>{e.kind}: {d.name}</Link>{d.summary ? <span className="dim"> {d.summary}</span> : null}</li>;
                })}
              </ul>
            </div>
          )}
        </div>
      )}
    </li>
  );
}

export function TracePage() {
  const project = useProject();
  const { traceId = '' } = useParams();
  const q = useQuery((signal) => api.getTrace(project, traceId, { signal }), [project, traceId]);
  const wf = useMemo(() => buildWaterfall(q.data?.data.spans ?? []), [q.data]);
  const ticks = useMemo(() => axisTicks(wf.totalMs), [wf.totalMs]);
  const [open, toggle] = useToggleSet();
  const [openLoose, toggleLoose] = useToggleSet();

  if (q.error) return <ErrorPanel error={q.error} what="trace" onRetry={q.reload} />;
  if (!q.data) return <div className="panel"><Loading rows={6} label="Loading trace" /></div>;
  const env = q.data;
  const cov = env.coverage;
  const platforms = (cov.platforms ?? []).filter((p): p is string => typeof p === 'string').sort();
  const loose = env.data.unattached_events;
  const incomplete = wf.missingParents > 0 || env.truncated;

  return (
    <>
      <header className="page-head">
        <div style={{ minWidth: 0 }}>
          <nav className="crumbs" aria-label="Breadcrumb"><Link to={paths.sessions(project)}>Sessions</Link><span aria-hidden="true">/</span><span>Trace</span></nav>
          <h1>Trace</h1>
          <p className="sub"><Mono>{traceId}</Mono></p>
          <div className="tags" style={{ marginTop: 8 }}>
            <Badge tone={incomplete ? 'hatched' : 'good'}>{incomplete ? 'Incomplete trace' : 'No missing parents'}</Badge>
            {platforms.map((p) => <PlatformTag key={p} platform={p} />)}
            {wf.startAt !== null && <span className="muted" style={{ fontSize: 12.5 }}>started {absTime(new Date(wf.startAt).toISOString())}</span>}
          </div>
        </div>
      </header>

      <section className="panel" aria-label="Trace summary">
        <dl className="figures" style={{ marginTop: 0, borderTop: 0, borderRadius: 'var(--r-m)', overflow: 'hidden' }}>
          <div><dt>Spans</dt><dd>{fmtInt(cov.spans ?? wf.rows.length)}</dd></div>
          <div><dt>Extent</dt><dd>{fmtDuration(wf.totalMs)}</dd></div>
          <div><dt>Spans with errors</dt><dd>{fmtInt(wf.errorSpans)}</dd></div>
          <div><dt>Missing parents</dt><dd>{fmtInt(cov.missing_parents ?? wf.missingParents)}</dd></div>
          <div><dt>Events in trace</dt><dd>{fmtInt(cov.events ?? null)}</dd></div>
        </dl>
      </section>

      <Notices warnings={env.warnings} truncated={env.truncated} truncatedText="This trace has more than 500 events; only the first 500 are shown." title="About this trace" />

      <Panel title="Spans" hint="bars are positioned by each machine's own clock; skew between client and server is not corrected" flush>
        {wf.rows.length === 0 ? <Empty title="No spans in this trace">Events carry this trace id, but none of them is a span or a network call.</Empty> : (
          <>
            <div className="tags" style={{ padding: '2px 14px 10px', fontSize: 12.5 }} aria-label="Legend">
              {platforms.map((p) => <PlatformTag key={p} platform={p} />)}
              <span className="platform"><i style={{ background: 'none', boxShadow: '0 0 0 1.5px var(--bad-mark)', borderRadius: 2 }} aria-hidden="true" />error</span>
              <span className="platform"><i className="hatch" style={{ background: 'var(--sunken)', backgroundImage: 'repeating-linear-gradient(135deg, transparent 0 2px, var(--ink-3) 2px 3.5px)', outline: '1px dashed var(--ink-3)' }} aria-hidden="true" />parent span missing</span>
            </div>
            <div className="wf">
              <div className="wf-row wf-axis" aria-hidden="true">
                <div style={{ padding: '5px 14px' }}>Span</div>
                <div className="wf-track" style={{ minHeight: 26 }}>{ticks.map((t) => <span key={t} style={{ left: `${(t / wf.totalMs) * 100}%` }}>{t === 0 ? '0' : fmtDuration(t)}</span>)}</div>
              </div>
              <ol>
                {wf.rows.map((row) => <SpanRow key={row.span.event_id} row={row} totalMs={wf.totalMs} ticks={ticks} project={project} open={open.has(row.span.event_id)} onToggle={() => toggle(row.span.event_id)} />)}
              </ol>
            </div>
          </>
        )}
      </Panel>

      <Panel title="Unattached events" hint="carry this trace id but belong to no received span">
        {loose.length === 0 ? <p className="muted">None. Every event in the trace is attached to a span.</p> : (
          <ol className="timeline">
            {loose.map((e) => <TimelineEventRow key={e.event_id} event={e} project={project} offsetMs={wf.startAt === null ? null : Date.parse(e.occurred_at) - wf.startAt} open={openLoose.has(e.event_id)} onToggle={() => toggleLoose(e.event_id)} showPlatform />)}
          </ol>
        )}
      </Panel>
    </>
  );
}
