// The limit of conclusions on the issue page (docs/adr/0029): the dashboard shows the server's
// `limits` block unchanged. The fixture is the server's own output for a failed request without
// backend handling — `crates/e2e/tests/evidence_limits.rs` asserts the server still answers it,
// through the API, MCP, the dashboard's request, the bundle and the handoff.

import { render, screen, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { describe, expect, it } from 'vitest';
import { Root } from '../App';
import { setTransport } from '../api/client';
import { mockFetch } from '../mock/handler';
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

  it('is in "What is missing" on the issue page, from the coverage answer, and decides the evidence lead', async () => {
    // The recorded answers predate the block: add the server's own block to the coverage answer.
    setTransport(async (input, init) => {
      const res = await mockFetch(input, init);
      if (!/\/issues\/[^/]+\/coverage$/.test(new URL(input, 'http://x').pathname)) return res;
      const body = (await res.json()) as { data: Record<string, unknown> };
      body.data.limits = medium;
      return new Response(JSON.stringify(body), { status: res.status, headers: res.headers });
    });
    render(
      <MemoryRouter initialEntries={['/p/atlas/issues/412']}>
        <Root />
      </MemoryRouter>,
    );
    // The investigation screen loads ten answers: give a loaded machine time.
    const panel = await screen.findByRole('region', { name: 'Limit of conclusions' }, { timeout: 5000 });
    expect(panel.closest('#coverage')).toBeTruthy();
    expect(panel.textContent).toContain(medium.statement);
    expect(screen.queryByText('complete enough')).toBeNull();
    setTransport(mockFetch);
  });
});
