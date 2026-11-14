import { Navigate, Route, Routes, useLocation } from 'react-router';
import { AuthProvider, useAuth } from './auth';
import { Shell } from './components/Shell';
import { ErrorPanel, Loading } from './components/ui';
import { paths } from './lib/paths';
import { AlertRulesPage } from './pages/AlertRulesPage';
import { DependenciesPage, DependencyPage } from './pages/DependenciesPage';
import { EventPage } from './pages/EventPage';
import { FlowPage, FlowsPage } from './pages/FlowsPage';
import { IntakePage } from './pages/IntakePage';
import { ProcessingPage } from './pages/ProcessingPage';
import { ReleaseDetailPage } from './pages/ReleaseDetailPage';
import { IssueDetailPage } from './pages/IssueDetailPage';
import { IssuesPage } from './pages/IssuesPage';
import { LoginPage } from './pages/LoginPage';
import { MonitorsPage } from './pages/MonitorsPage';
import { NoiseBudgetPage } from './pages/NoiseBudgetPage';
import { OutcomePage, OutcomesPage } from './pages/OutcomesPage';
import { OperationPage } from './pages/OperationPage';
import { ReleaseComparePage } from './pages/ReleaseComparePage';
import { ReleasesPage } from './pages/ReleasesPage';
import { SdkHealthPage } from './pages/SdkHealthPage';
import { SessionTimelinePage } from './pages/SessionTimelinePage';
import { SessionsPage } from './pages/SessionsPage';
import { TracePage } from './pages/TracePage';
import { WebVitalsPage } from './pages/WebVitalsPage';

function Home() {
  const { projects, logout } = useAuth();
  const first = projects[0];
  if (first) return <Navigate to={paths.issues(first.slug)} replace />;
  return (
    <main className="main">
      <div className="panel state-panel">
        <h1 style={{ fontSize: 18 }}>No projects yet</h1>
        <p>Your account is not a member of any project. Ask an administrator to add you, or create a project with the Argus CLI.</p>
        <button type="button" className="btn" onClick={() => void logout()}>Log out</button>
      </div>
    </main>
  );
}

export function NotFound() {
  return (
    <div className="panel state-panel">
      <h1 style={{ fontSize: 18 }}>Page not found</h1>
      <p>There is no screen at this address. Use the navigation to continue.</p>
    </div>
  );
}

/** The whole application below the router: what `main.tsx` mounts and what the tests render. */
export function Root() {
  return (
    <AuthProvider>
      <App />
    </AuthProvider>
  );
}

function App() {
  const { state, retry } = useAuth();
  const location = useLocation();

  if (state.status === 'loading') return <main className="main"><Loading rows={3} label="Checking your session" /></main>;
  if (state.status === 'error') return <main className="main"><ErrorPanel error={state.error} what="session" onRetry={retry} /></main>;
  // Logged out: show the login screen in place, so the deep link survives the login.
  if (state.status === 'out') return <LoginPage />;
  if (location.pathname === '/login') return <Navigate to="/" replace />;

  return (
    <Routes>
      <Route path="/" element={<Home />} />
      <Route path="/p/:project" element={<Shell />}>
        <Route index element={<Navigate to="issues" replace />} />
        <Route path="issues" element={<IssuesPage />} />
        <Route path="issues/:issue" element={<IssueDetailPage />} />
        <Route path="events/:eventId" element={<EventPage />} />
        <Route path="sessions" element={<SessionsPage />} />
        <Route path="sessions/:sessionId" element={<SessionTimelinePage />} />
        <Route path="traces/:traceId" element={<TracePage />} />
        <Route path="operations/:operationId" element={<OperationPage />} />
        <Route path="releases" element={<ReleasesPage />} />
        <Route path="releases/compare" element={<ReleaseComparePage />} />
        <Route path="releases/r/:release" element={<ReleaseDetailPage />} />
        <Route path="flows" element={<FlowsPage />} />
        <Route path="flows/:name" element={<FlowPage />} />
        <Route path="outcomes" element={<OutcomesPage />} />
        <Route path="outcomes/:name" element={<OutcomePage />} />
        <Route path="intake" element={<IntakePage />} />
        <Route path="noise" element={<NoiseBudgetPage />} />
        <Route path="processing" element={<ProcessingPage />} />
        <Route path="vitals" element={<WebVitalsPage />} />
        <Route path="dependencies" element={<DependenciesPage />} />
        <Route path="dependencies/:fingerprint" element={<DependencyPage />} />
        <Route path="monitors" element={<MonitorsPage />} />
        <Route path="alerts" element={<AlertRulesPage />} />
        <Route path="health" element={<SdkHealthPage />} />
        <Route path="*" element={<NotFound />} />
      </Route>
      <Route path="*" element={<main className="main"><NotFound /></main>} />
    </Routes>
  );
}
