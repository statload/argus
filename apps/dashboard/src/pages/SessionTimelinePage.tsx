import { useMemo } from 'react';
import { Link, useParams } from 'react-router';
import { api, type SessionTimeline, type TimelineCoverage, type TimelineEvent } from '../api';
import { CoveragePanel } from '../components/CoveragePanel';
import { useProject } from '../components/Shell';
import { TimelineEventRow } from '../components/TimelineEventRow';
import { Badge, Empty, ErrorPanel, KV, LoadMore, Loading, Mono, Notices, Panel, PlatformTag, useToggleSet } from '../components/ui';
import { buildTimelineRows, countGapEvents, timelineCoverage } from '../lib/coverage';
import { absTime, fmtDuration, parseTime, shortId } from '../lib/format';
import { paths } from '../lib/paths';
import { usePaged } from '../lib/useQuery';

const COVERAGE_WARNING = /dropp|sequence numbers|no session summary|client clock/i;

export function SessionTimelinePage() {
  const project = useProject();
  const { sessionId = '' } = useParams();
  const list = usePaged<TimelineEvent, TimelineCoverage, SessionTimeline>(
    (cursor, signal) => api.sessionTimeline(project, sessionId, { cursor }, { signal }),
    (data) => data.events,
    [project, sessionId],
  );
  const [open, toggle] = useToggleSet();
  const session = list.first?.data.session ?? null;
  const rows = useMemo(() => buildTimelineRows(list.items, parseTime(session?.started_at)), [list.items, session?.started_at]);
  const model = useMemo(() => timelineCoverage(list.first?.coverage, session, list.items.length, list.hasMore), [list.first, session, list.items.length, list.hasMore]);

  if (list.error && !list.first) return <ErrorPanel error={list.error} what="session" onRetry={list.reload} />;
  if (list.loading || !list.first) return <div className="panel"><Loading rows={8} label="Loading session timeline" /></div>;

  // Coverage sentences go into the coverage panel; everything else stays in the general notices.
  const coverageWarnings = list.warnings.filter((w) => COVERAGE_WARNING.test(w));
  const otherWarnings = list.warnings.filter((w) => !COVERAGE_WARNING.test(w));
  const duration = session ? Date.parse(session.last_seen_at) - Date.parse(session.started_at) : null;

  return (
    <>
      <header className="page-head">
        <div style={{ minWidth: 0 }}>
          <nav className="crumbs" aria-label="Breadcrumb"><Link to={paths.sessions(project)}>Sessions</Link><span aria-hidden="true">/</span><span className="mono">{shortId(sessionId)}</span></nav>
          <h1>Session timeline</h1>
          <div className="tags" style={{ marginTop: 8 }}>
            {session ? <PlatformTag platform={session.platform} /> : null}
            {session?.crashed && <Badge tone="bad">Crashed</Badge>}
            {session && session.error_count > 0 && <Badge tone="bad" plain>{session.error_count} {session.error_count === 1 ? 'error' : 'errors'}</Badge>}
            {!session && <Badge tone="warn">No session summary yet</Badge>}
          </div>
        </div>
      </header>

      <CoveragePanel model={model} warnings={coverageWarnings} gapsInView={countGapEvents(rows)} />

      <Panel title="Session">
        <KV
          rows={[
            ['Session id', <Mono>{sessionId}</Mono>],
            session ? ['Started', <>{absTime(session.started_at)} <span className="muted">(client clock)</span></>] : null,
            session && duration !== null ? ['Last seen', <>{absTime(session.last_seen_at)} <span className="muted">({fmtDuration(duration)} after start)</span></>] : null,
            session?.release ? ['Release', <Mono>{session.release}</Mono>] : null,
            session?.environment ? ['Environment', session.environment] : null,
            session?.subject_id ? ['Subject', <><Mono>{session.subject_id}</Mono> <span className="muted">(unverified client claim)</span></>] : null,
          ]}
        />
      </Panel>

      <Panel title="Events" hint="oldest first; offsets are from the session start, by the client clock">
        {rows.length === 0 ? <Empty title="No events stored">The session summary exists but its events are no longer retained, or have not been processed yet.</Empty> : (
          <ol className="timeline">
            {rows.map((row) => row.kind === 'gap' ? (
              <li key={row.key} className="tl-row tl-gap">
                <div className="tl-time" />
                <div className="tl-mark" aria-hidden="true" />
                <div className="tl-body">
                  <div className="tl-gap-box" role="note">
                    <span>
                      <b>{row.missing} {row.missing === 1 ? 'event' : 'events'} missing here.</b>{' '}
                      Sequence jumps from {row.fromSequence} to {row.toSequence} in runtime <Mono>{shortId(row.runtimeId)}</Mono>: dropped, sampled out, or not delivered yet.
                    </span>
                  </div>
                </div>
              </li>
            ) : (
              <TimelineEventRow key={row.event.event_id} event={row.event} project={project} offsetMs={row.offsetMs} open={open.has(row.event.event_id)} onToggle={() => toggle(row.event.event_id)} />
            ))}
          </ol>
        )}
        {list.error && <p className="form-error" role="alert" style={{ marginTop: 10 }}>The next page could not be loaded: {list.error.message}</p>}
        <div style={{ margin: '0 -14px -14px' }}>
          <LoadMore hasMore={list.hasMore} loading={list.loadingMore} onClick={list.loadMore} shown={list.items.length} noun="events" />
        </div>
      </Panel>

      <Notices warnings={otherWarnings} truncated={list.hasMore} truncatedText="Only part of this session is loaded. Load more to see later events." title="About this timeline" />
    </>
  );
}
