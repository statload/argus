import { Link, useParams } from 'react-router';
import { EventView } from '../components/EventView';
import { useProject } from '../components/Shell';
import { paths } from '../lib/paths';

export function EventPage() {
  const project = useProject();
  const { eventId = '' } = useParams();
  return (
    <>
      <nav className="crumbs" aria-label="Breadcrumb" style={{ marginBottom: -8 }}>
        <Link to={paths.issues(project)}>Issues</Link><span aria-hidden="true">/</span><span>Event <span className="mono">{eventId}</span></span>
      </nav>
      <EventView key={eventId} project={project} eventId={eventId} headingLevel={1} />
    </>
  );
}
