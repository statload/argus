// "Noise and budget" (docs/adr/0041, docs/protocol/noise-view-v1.md): what the project's events, storage,
// triage and alerts cost and where the noise comes from, suggestions to turn it down (one click to apply, one
// to undo), and the controls themselves: the event budget and the triage model and cap.

import { useState } from 'react';
import { noiseApi } from '../api/noise';
import { EventBudgetPanel, TriageSettingsPanel } from '../components/NoiseControls';
import {
  AlertsSection, DroppedSection, EventsSection, NoisiestIssues, NoisiestRules, RecentChanges, StorageSection, SuggestionsSection, TriageCostSection,
} from '../components/NoiseView';
import { useProject } from '../components/Shell';
import { ErrorPanel, Loading, Notices } from '../components/ui';
import { useQuery } from '../lib/useQuery';

export function NoiseBudgetPage() {
  const project = useProject();
  const [days, setDays] = useState<7 | 30>(7);
  // A suggestion applied above changes a limit below: the limit panels read it again.
  const [limitsKey, setLimitsKey] = useState(0);
  const q = useQuery((signal) => noiseApi.getView(project, days, { signal }), [project, days]);
  const view = q.data?.data ?? null;
  const triageHistory = view?.history.filter((h) => h.control === 'triage');

  return (
    <>
      <header className="page-head">
        <div style={{ minWidth: 0, flex: '1 1 420px' }}>
          <h1>Noise and budget</h1>
          <p className="sub">How much this project stores and sends, where the noise comes from, and the limits that keep it down. Nothing is lost silently: everything left out is counted.</p>
        </div>
        <label className="field">
          <span>Window</span>
          <select value={days} onChange={(e) => setDays(Number(e.target.value) === 30 ? 30 : 7)}>
            <option value={7}>Last 7 days</option>
            <option value={30}>Last 30 days</option>
          </select>
        </label>
      </header>

      {q.error ? (
        q.error.status === 404
          ? <div className="panel state-panel" role="status"><h2>This server has no Noise and budget view yet</h2><p>The limits below still work. Update the server to see where events and alerts come from.</p></div>
          : <ErrorPanel error={q.error} what="Noise and budget view" onRetry={q.reload} />
      ) : !view ? (
        <div className="panel"><Loading rows={6} label="Loading the Noise and budget view" /></div>
      ) : (
        <>
          <SuggestionsSection project={project} view={view} onChanged={() => { q.reload(); setLimitsKey((k) => k + 1); }} />
          <EventsSection view={view} />
          <DroppedSection project={project} view={view} />
          <div className="grid-2">
            <StorageSection view={view} />
            <TriageCostSection view={view} />
          </div>
          <AlertsSection view={view} />
          <div className="grid-2">
            <NoisiestIssues project={project} view={view} />
            <NoisiestRules view={view} />
          </div>
        </>
      )}

      <h2 className="section-h" id="limits">Limits</h2>
      <div className="grid-2 noise-grid">
        <EventBudgetPanel key={`b${limitsKey}`} project={project} onChanged={q.reload} />
        <TriageSettingsPanel key={`t${limitsKey}`} project={project} history={triageHistory} onChanged={q.reload} />
      </div>
      {view && <RecentChanges view={view} />}
      {q.data && <Notices warnings={q.data.warnings} truncated={q.data.truncated} truncatedText="Only the newest alerts of the window were counted; the alert numbers may be low." title="About these numbers" />}
    </>
  );
}
