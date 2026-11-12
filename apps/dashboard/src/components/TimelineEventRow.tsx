import { Link } from 'react-router';
import type { Json, TimelineEvent } from '../api/types';
import { absTime, clockTime, fmtDuration, fmtOffset, shortId } from '../lib/format';
import { paths } from '../lib/paths';
import { KindIcon } from './icons';
import { Badge, JsonTree, KV, Mono, PlatformTag } from './ui';

const KIND_LABEL: Record<string, string> = {
  navigation: 'Navigation', network: 'Network', domain: 'Domain event', lifecycle: 'Lifecycle', session: 'Session',
  error: 'Error', crash: 'Crash', span: 'Span', health: 'SDK health',
};
export const kindLabel = (kind: string): string => KIND_LABEL[kind] ?? kind;

const text = (v: Json | undefined): string | null => (typeof v === 'string' || typeof v === 'number' ? String(v) : null);

export function eventTone(e: TimelineEvent): 'bad' | 'warn' | 'neutral' {
  if (e.kind === 'error' || e.kind === 'crash' || e.outcome === 'error' || e.outcome === 'timeout' || e.level === 'error' || e.level === 'fatal' || e.span?.status === 'error') return 'bad';
  if (e.level === 'warning' || e.outcome === 'cancelled') return 'warn';
  return 'neutral';
}

/** Headline + one-line summary of an event. All parts are untrusted strings rendered as text. */
export function describeEvent(e: TimelineEvent): { name: string; summary: string | null } {
  const a = e.attributes ?? {};
  switch (e.kind) {
    case 'navigation': {
      const from = text(a.from);
      const to = text(a.to);
      return { name: to ?? e.name ?? 'navigation', summary: from ? `from ${from}` : to ? 'first screen' : null };
    }
    case 'network': {
      const method = text(a.method);
      const route = text(a.route);
      const host = text(a.host);
      return { name: [method, route].filter(Boolean).join(' ') || e.name || 'request', summary: host };
    }
    case 'error':
    case 'crash':
      return { name: e.exception?.type ?? e.name ?? (e.kind === 'crash' ? 'Crash' : 'Error'), summary: e.exception?.message ?? null };
    case 'health': {
      const depth = text(a.queue_depth);
      const dropped = typeof a.dropped === 'object' && a.dropped !== null && !Array.isArray(a.dropped)
        ? Object.values(a.dropped).reduce<number>((sum, v) => sum + (typeof v === 'number' ? v : 0), 0)
        : 0;
      return { name: e.name ?? 'sdk.health', summary: [depth !== null ? `queue depth ${depth}` : null, dropped > 0 ? `${dropped} dropped` : null].filter(Boolean).join(', ') || null };
    }
    default:
      return { name: e.name ?? e.kind, summary: null };
  }
}

function OutcomeBadge({ event }: { event: TimelineEvent }) {
  const status = text(event.attributes?.status_code);
  const outcome = event.outcome ?? (event.span?.status && event.span.status !== 'unset' ? event.span.status : null);
  if (!outcome && !status) return null;
  const tone = outcome === 'ok' ? 'good' : outcome === 'error' || outcome === 'timeout' ? 'bad' : outcome === 'cancelled' ? 'warn' : 'neutral';
  return <Badge tone={tone}>{[outcome, status && status !== '0' ? `HTTP ${status}` : null].filter(Boolean).join(', ')}</Badge>;
}

export function EventDetailBlock({ event, project }: { event: TimelineEvent; project: string }) {
  const lag = event.received_at ? Date.parse(event.received_at) - Date.parse(event.occurred_at) : NaN;
  return (
    <>
      <KV
        rows={[
          ['Occurred', <>{absTime(event.occurred_at)} <span className="muted">(client clock)</span></>],
          event.received_at ? ['Received', <>{absTime(event.received_at)}{Number.isFinite(lag) && lag > 60_000 ? <span className="muted"> ({fmtDuration(lag)} after it occurred)</span> : null}</>] : null,
          ['Event', <Link to={paths.event(project, event.event_id)} className="mono">{event.event_id}</Link>],
          typeof event.sequence === 'number' ? ['Sequence', <>{event.sequence}{event.runtime_id ? <span className="muted"> in runtime <Mono>{shortId(event.runtime_id)}</Mono></span> : null}</>] : null,
          event.session_id ? ['Session', <Link to={paths.session(project, event.session_id)} className="mono">{event.session_id}</Link>] : null,
          event.trace_id ? ['Trace', <Link to={paths.trace(project, event.trace_id)} className="mono">{event.trace_id}</Link>] : null,
          event.span_id ? ['Span', <Mono>{event.span_id}{event.parent_span_id ? ` (parent ${event.parent_span_id})` : ''}</Mono>] : null,
          event.operation_id ? ['Operation', <Link to={paths.operation(project, event.operation_id)} className="mono">{event.operation_id}</Link>] : null,
          event.request_id ? ['Request id', <Mono>{event.request_id}</Mono>] : null,
          event.error_code ? ['Error code', <Mono>{event.error_code}</Mono>] : null,
          event.span?.kind ? ['Span kind', event.span.kind] : null,
          event.exception ? ['Exception', <>{event.exception.handled === false ? 'unhandled' : event.exception.handled === true ? 'handled' : 'handled state unknown'}{event.exception.mechanism ? <>, via <Mono>{event.exception.mechanism}</Mono></> : null}</>] : null,
          event.release ? ['Release', <Mono>{event.release}</Mono>] : null,
        ]}
      />
      {event.attributes && (
        <div>
          <div className="muted" style={{ fontSize: 12.5, marginBottom: 3 }}>Attributes</div>
          <JsonTree value={event.attributes} />
        </div>
      )}
    </>
  );
}

export function TimelineEventRow({ event, project, offsetMs, open, onToggle, showPlatform }: { event: TimelineEvent; project: string; offsetMs: number | null; open: boolean; onToggle: () => void; showPlatform?: boolean }) {
  const { name, summary } = describeEvent(event);
  const tone = eventTone(event);
  const id = `ev-${event.event_id}`;
  return (
    <li className="tl-row" data-tone={tone} data-kind={event.kind}>
      <div className="tl-time" title={absTime(event.occurred_at)}>{offsetMs === null ? clockTime(event.occurred_at) : fmtOffset(offsetMs)}</div>
      <div className="tl-mark" aria-hidden="true"><span className="tl-icon"><KindIcon kind={event.kind} /></span></div>
      <div className="tl-body">
        <button type="button" className="tl-head" aria-expanded={open} aria-controls={id} onClick={onToggle}>
          <span className="tl-kind">{kindLabel(event.kind)}</span>
          <span className="tl-name">{name}</span>
          {summary && <span className="tl-summary">{summary}</span>}
          <span className="tl-right">
            {showPlatform && <PlatformTag platform={event.platform} />}
            {typeof event.duration_ms === 'number' && <span className="nowrap">{fmtDuration(event.duration_ms)}</span>}
            {event.error_code && <Mono>{event.error_code}</Mono>}
            <OutcomeBadge event={event} />
            {event.level && (event.level === 'warning' || event.level === 'fatal') && <Badge tone={event.level === 'fatal' ? 'bad' : 'warn'} plain>{event.level}</Badge>}
          </span>
        </button>
        {open && (
          <div className="tl-detail" id={id}>
            <EventDetailBlock event={event} project={project} />
          </div>
        )}
      </div>
    </li>
  );
}
