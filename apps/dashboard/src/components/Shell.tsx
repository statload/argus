import { Link, NavLink, Outlet, useLocation, useNavigate, useParams } from 'react-router';
import { useAuth } from '../auth';
import { IS_MOCK } from '../env';
import { paths } from '../lib/paths';
import { ArgusMark, NAV_ICONS } from './icons';

const SECTIONS = ['issues', 'sessions', 'releases', 'vitals', 'dependencies', 'monitors', 'alerts', 'health'] as const;

export function useProject(): string {
  return useParams().project ?? '';
}

export function Shell() {
  const { projects, email, logout } = useAuth();
  const project = useProject();
  const navigate = useNavigate();
  const location = useLocation();
  const current = projects.find((p) => p.slug === project || p.id === project);

  // Keep the section when switching project: /p/a/sessions/123 -> /p/b/sessions
  const section = SECTIONS.find((s) => location.pathname.startsWith(`/p/${encodeURIComponent(project)}/${s}`)) ?? 'issues';

  return (
    <div className="shell">
      <a className="skip" href="#main">Skip to content</a>
      <aside className="rail">
        <Link to={current ? paths.issues(current.slug) : '/'} className="brand"><ArgusMark /> Argus</Link>
        <div className="rail-project">
          <label className="rail-label" htmlFor="project-switch">Project</label>
          <select
            id="project-switch"
            aria-label="Project"
            value={current?.slug ?? ''}
            onChange={(e) => navigate(`/p/${encodeURIComponent(e.target.value)}/${section}`)}
          >
            {!current && <option value="">Unknown project</option>}
            {projects.map((p) => <option key={p.id} value={p.slug}>{p.name}</option>)}
          </select>
        </div>
        <nav className="nav" aria-label="Sections">
          <NavLink to={paths.issues(project)}>{NAV_ICONS.issues} Issues</NavLink>
          <NavLink to={paths.sessions(project)}>{NAV_ICONS.sessions} Sessions</NavLink>
          <NavLink to={paths.releases(project)}>{NAV_ICONS.releases} Releases</NavLink>
          <NavLink to={paths.vitals(project)}>{NAV_ICONS.vitals} Web Vitals</NavLink>
          <NavLink to={paths.dependencies(project)}>{NAV_ICONS.dependencies} Dependencies</NavLink>
          <NavLink to={paths.monitors(project)}>{NAV_ICONS.monitors} Monitors</NavLink>
          <NavLink to={paths.alerts(project)}>{NAV_ICONS.alerts} Alert rules</NavLink>
          <NavLink to={paths.health(project)}>{NAV_ICONS.health} SDK health</NavLink>
        </nav>
        <div className="rail-foot">
          {IS_MOCK && <span className="mock-flag" title="VITE_ARGUS_MOCK=1: no server is being called">Fixture data</span>}
          {email && <span className="who" title={email}>{email}</span>}
          <button type="button" className="btn btn-quiet" style={{ alignSelf: 'flex-start', marginLeft: -6 }} onClick={() => void logout()}>Log out</button>
        </div>
      </aside>
      <main className="main" id="main" tabIndex={-1}>
        <div className="page">
          {current ? (
            <Outlet />
          ) : (
            <div className="panel state-panel" role="alert">
              <h1 style={{ fontSize: 18 }}>Project not found</h1>
              <p>There is no project called <span className="mono">{project}</span> that your account can see. Pick one from the project menu.</p>
            </div>
          )}
        </div>
      </main>
    </div>
  );
}
