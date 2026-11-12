import { Link, useParams } from 'react-router';
import { api } from '../api';
import { useProject } from '../components/Shell';
import { TimelineEventRow } from '../components/TimelineEventRow';
import { ErrorPanel, Loading, Mono, Notices, Panel, PlatformTag, useToggleSet } from '../components/ui';
import { paths } from '../lib/paths';
import { useQuery } from '../lib/useQuery';

/** Events that share one business operation id across client and server. */
export function OperationPage() {
  const project = useProject();
  const { operationId = '' } = useParams();
  const q = useQuery((signal) => api.getOperation(project, operationId, { signal }), [project, operationId]);
  const [open, toggle] = useToggleSet();
  if (q.error) return <ErrorPanel error={q.error} what="operation" onRetry={q.reload} />;
  if (!q.data) return <div className="panel"><Loading rows={5} label="Loading operation" /></div>;
  const { events } = q.data.data;
  const origin = events.length > 0 ? Date.parse(events[0]!.occurred_at) : 0;
  const platforms = Array.isArray(q.data.coverage.platforms) ? q.data.coverage.platforms.filter((p): p is string => typeof p === 'string') : [];
  return (
    <>
      <header className="page-head">
        <div style={{ minWidth: 0 }}>
          <nav className="crumbs" aria-label="Breadcrumb"><Link to={paths.sessions(project)}>Sessions</Link><span aria-hidden="true">/</span><span>Operation</span></nav>
          <h1>Operation</h1>
          <p className="sub"><Mono>{operationId}</Mono></p>
          <div className="tags" style={{ marginTop: 8 }}>{platforms.map((p) => <PlatformTag key={p} platform={p} />)}</div>
        </div>
      </header>
      <Notices warnings={q.data.warnings} truncated={q.data.truncated || events.length >= 200} truncatedText="An operation shows at most 200 events." title="About this operation" />
      <Panel title="Events" hint="oldest first; clocks of different machines are not synchronised">
        <ol className="timeline">
          {events.map((e) => <TimelineEventRow key={e.event_id} event={e} project={project} offsetMs={Date.parse(e.occurred_at) - origin} open={open.has(e.event_id)} onToggle={() => toggle(e.event_id)} showPlatform />)}
        </ol>
      </Panel>
    </>
  );
}
