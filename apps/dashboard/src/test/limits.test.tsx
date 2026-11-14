// The limit of conclusions on the issue page (docs/adr/0029): the dashboard shows the server's
// `limits` block unchanged. The fixture is the server's own output for a failed request without
// backend handling — `crates/e2e/tests/evidence_limits.rs` asserts the server still answers it,
// through the API, MCP, the dashboard's request, the bundle and the handoff.

import { render, screen, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { describe, expect, it } from 'vitest';
import { Root } from '../App';
import type { EvidenceLimits } from '../api/types';
import { EvidenceLimit } from '../components/EvidenceLimit';
import serverOutput from '../../../../fixtures/limits/medium-failed-request.json?raw';

const medium = JSON.parse(serverOutput) as EvidenceLimits;

describe('EvidenceLimit', () => {
  it('shows the statement and every capping gap verbatim, and never calls the evidence complete', () => {
    render(<EvidenceLimit limits={medium} />);
    const panel = screen.getByRole('region', { name: 'Limit of conclusions' });
    expect(panel.dataset.knownComplete).toBe('false');
    expect(within(panel).getByText(medium.statement)).toBeTruthy();
    expect(within(panel).getByText('not known to be complete')).toBeTruthy();
    expect(panel.textContent).toContain(`${medium.lowered_by[0]!.dimension} (caps at medium): ${medium.lowered_by[0]!.message}`);
  });

  it('names what could not be assessed even when nothing caps the level', () => {
    const silent: EvidenceLimits = {
      ...medium, level: 'high', known_complete: false, lowered_by: [],
      statement: 'No known gap limits conclusions, but telemetry_loss could not be assessed: this evidence is not known to be complete.',
      not_assessed: [{ dimension: 'telemetry_loss', summary: 'No loss is reported, and the runtime did not report about itself.' }],
    };
    render(<EvidenceLimit limits={silent} />);
    const panel = screen.getByRole('region', { name: 'Limit of conclusions' });
    expect(panel.textContent).toContain('telemetry_loss (not assessed): No loss is reported');
    expect(within(panel).getByText('not known to be complete')).toBeTruthy();
  });

  it('is on the issue page, from the coverage answer', async () => {
    render(
      <MemoryRouter initialEntries={['/p/atlas/issues/412']}>
        <Root />
      </MemoryRouter>,
    );
    const panel = await screen.findByRole('region', { name: 'Limit of conclusions' });
    expect(panel.textContent).toContain('Limited: part of what happened is known to be unobserved.');
  });
});
