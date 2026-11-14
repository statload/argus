// "Noise and budget" (docs/adr/0041): what the project's events, storage, triage and alerts cost and where
// the noise comes from, with the controls that turn it down: the event budget and the triage model and cap.

import { useProject } from '../components/Shell';
import { EventBudgetPanel, TriageSettingsPanel } from '../components/NoiseControls';

export function NoiseBudgetPage() {
  const project = useProject();
  return (
    <>
      <header className="page-head">
        <div>
          <h1>Noise and budget</h1>
          <p className="sub">How much this project stores and sends, where the noise comes from, and the limits that keep it down. Nothing is lost silently: everything left out is counted.</p>
        </div>
      </header>
      <div className="grid-2 noise-grid">
        <EventBudgetPanel project={project} />
        <TriageSettingsPanel project={project} />
      </div>
    </>
  );
}
