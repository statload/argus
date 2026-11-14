// Outcome expectations (docs/adr/0039): the outcomes list, one expectation with the path that happened, what
// was compared and what was lost, the admin switch, and the outcome panel of an outcome issue. Fixtures in
// src/mock/outcomes.ts follow crates/storage-postgres/src/outcomes/read.rs field by field.

import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { describe, expect, it } from 'vitest';
import { Root } from '../App';
import { resetMock } from '../mock/handler';
import { outcomeState } from '../mock/outcomes';

function open(path: string) {
  return render(
    <MemoryRouter initialEntries={[path]}>
      <Root />
    </MemoryRouter>,
  );
}
const heading = (name: string | RegExp, level = 1) => screen.findByRole('heading', { level, name });

describe('outcomes list', () => {
  it('lists every expectation with plain-language health, rates, waiting, critical and its issues, failing first', async () => {
    open('/p/atlas/outcomes');
    await heading('Outcomes');
    const list = await screen.findByRole('region', { name: 'Outcome expectations' });
    const rows = [...list.querySelectorAll('.flow-list > li:not(.list-head)')] as HTMLElement[];
    expect(rows.map((r) => r.querySelector('.flow-name')?.textContent)).toEqual(['payment.captured', 'welcome.email.sent', 'invoice.generated', 'export.ready']);

    const pay = within(rows[0]!);
    expect(pay.getByText('Some did not happen')).toBeTruthy();
    expect(pay.getByText('critical')).toBeTruthy();
    expect(pay.getByText('Declared in the app')).toBeTruthy();
    expect(pay.getByRole('link', { name: '#430 Did not happen (production)' }).getAttribute('href')).toBe('/p/atlas/issues/430');
    expect(pay.getByRole('link', { name: '#431 Wrong result (production)' }).getAttribute('href')).toBe('/p/atlas/issues/431');
    expect(pay.getByText('1,245 expected · 1,180 in time · 22 late · 14 did not happen · 3 wrong · 6 unknown')).toBeTruthy();
    expect(pay.getByText(/97 % in time · 1\.8 % late · 1\.1 % did not happen · 0\.2 % wrong/)).toBeTruthy();
    expect(pay.getByText('15')).toBeTruthy();
    expect(pay.getByText('2 past the deadline')).toBeTruthy();

    // unknown only: never counted as broken
    expect(within(rows[1]!).getByText('Some could not be judged')).toBeTruthy();
    expect(within(rows[1]!).getByText('Rule over existing events')).toBeTruthy();
    expect(within(rows[2]!).getByText('Everything followed')).toBeTruthy();
    expect(within(rows[3]!).getByText('Turned off')).toBeTruthy();

    expect(screen.getByText(/9 expectation\(s\) in the window are `unknown`/)).toBeTruthy();
    expect(screen.getByText(/4 event\(s\) matched a rule but carried no usable key/)).toBeTruthy();
  });

  it('is in the navigation next to Flows and explains an empty project', async () => {
    open('/p/atlas-backoffice/outcomes');
    await screen.findByText('No outcome expectations yet');
    const nav = screen.getByRole('navigation', { name: 'Sections' });
    expect(within(nav).getByRole('link', { name: 'Outcomes' }).getAttribute('href')).toBe('/p/atlas-backoffice/outcomes');
  });
});

describe('one expectation', () => {
  it('shows the path that happened, the mismatched field names (never values) and an unknown with its loss sentence', async () => {
    open('/p/atlas/outcomes/payment.captured');
    await heading('payment.captured');
    const failures = screen.getByRole('region', { name: 'Did not happen, wrong or unknown' });
    const rows = within(failures).getAllByRole('row').slice(1);
    expect(rows).toHaveLength(5);

    // unmet: the server's sentence, verbatim
    expect(within(rows[0]!).getByText('Did not happen')).toBeTruthy();
    expect(within(rows[0]!).getByText(/^The worker ran and completed \(payments\/capture\), but wrote nothing: no fulfilment of payment\.captured followed\./)).toBeTruthy();
    expect(within(rows[0]!).getByText('Job completed, wrote nothing:')).toBeTruthy();
    expect(within(rows[0]!).getByText('digest 4be0a17c93d2…')).toBeTruthy();
    expect(within(rows[0]!).getByRole('link', { name: 'Trace' }).getAttribute('href')).toBe('/p/atlas/traces/4bf92f3577b34da6a3ce929d0e0e4736');

    // wrong: field names only
    const wrong = rows[1]!;
    expect(within(wrong).getByText('Wrong result')).toBeTruthy();
    expect(within(wrong).getByText('ord_10442')).toBeTruthy();
    expect(wrong.textContent).toMatch(/Differed from what was expected: amount, currency/);
    expect(wrong.textContent).toMatch(/Not compared, the result did not report: tax/);

    // unknown: what was lost, not a judgement
    const unknown = rows[2]!;
    expect(within(unknown).getByText('Unknown')).toBeTruthy();
    expect(within(unknown).getByText("Unknown, not broken: the fulfilling side's SDK dropped 40 event(s) in this window (queue_overflow); the fulfilment may have been one of them.")).toBeTruthy();

    // late after all
    expect(rows[3]!.textContent).toMatch(/then arrived after all \(late, not lost\)/);
    expect(rows[3]!.textContent).toMatch(/No job of payments\/capture ran anywhere since the expectation: the worker is down or its queue is stuck\./);
  });

  it('shows rates over time, per release with the release-health verdict, and the slowest results against their deadline', async () => {
    open('/p/atlas/outcomes/payment.captured');
    await heading('payment.captured');
    const totals = screen.getByRole('region', { name: 'Totals' });
    expect(within(totals).getByText('1,245')).toBeTruthy();
    expect(within(totals).getByText('97 %')).toBeTruthy();

    const series = screen.getByRole('region', { name: 'Over time' });
    expect(within(series).getAllByRole('row')).toHaveLength(7);

    const releases = screen.getByRole('region', { name: 'By release' });
    const r241 = within(releases).getByRole('link', { name: 'api@2.4.1' }).closest('tr')!;
    expect(within(r241).getByText('Worse in this release')).toBeTruthy();
    const r240 = within(releases).getByRole('link', { name: 'api@2.4.0' }).closest('tr')!;
    expect(within(r240).getByText('not worse')).toBeTruthy();

    const slowest = screen.getByRole('region', { name: 'Slowest results' });
    expect(within(slowest).getByText('2 min 52 s, 143 % of the deadline')).toBeTruthy();
    expect(within(slowest).getByText('1 min 53 s, 94 % of the deadline')).toBeTruthy();

    const stopped = screen.getByRole('region', { name: 'Where the chain stopped' });
    expect(within(stopped).getByText('Worker did not run')).toBeTruthy();
    expect(screen.getByText(/A path that says `likely` is read from what did NOT happen elsewhere/)).toBeTruthy();
  });

  it('describes a rule in a sentence and an unknown caused by sampling', async () => {
    open('/p/atlas/outcomes/welcome.email.sent');
    await heading('welcome.email.sent');
    const rule = screen.getByRole('region', { name: 'The rule' });
    expect(rule.textContent).toMatch(/When signup\.completed .* happens, mail\/send-welcome .* must follow within 10 min\./);
    await screen.findByText('Unknown, not broken: server-side sampling dropped 3 event(s) of the fulfilling kind; the fulfilment may have been one of them.');
  });

  it('lets an admin turn an expectation off and on; a viewer only sees the setting', async () => {
    open('/p/atlas/outcomes/invoice.generated');
    await heading('invoice.generated');
    const settings = screen.getByRole('region', { name: 'Settings' });
    fireEvent.click(within(settings).getByRole('button', { name: 'Turn off' }));
    await within(settings).findByRole('button', { name: 'Turn on' });
    expect(outcomeState.enabled.get('invoice.generated')).toBe(false);
    expect(screen.getAllByText('Turned off').length).toBeGreaterThan(0);
    fireEvent.click(within(settings).getByRole('button', { name: 'Turn on' }));
    await within(settings).findByRole('button', { name: 'Turn off' });
    expect(outcomeState.enabled.get('invoice.generated')).toBe(true);
  });

  it('a viewer cannot change it', async () => {
    resetMock({ canWrite: false });
    open('/p/atlas/outcomes/invoice.generated');
    await heading('invoice.generated');
    const settings = screen.getByRole('region', { name: 'Settings' });
    expect(within(settings).getByText('Your role can see this setting but not change it.')).toBeTruthy();
    expect(within(settings).queryByRole('button')).toBeNull();
  });

  it('an expectation that does not exist is a not-found screen', async () => {
    open('/p/atlas/outcomes/nope');
    await heading('This outcome was not found', 2);
  });
});

describe('outcome issue', () => {
  it('shows the summary, totals, the paths by count with their sentence, examples and a link to the outcome', async () => {
    open('/p/atlas/issues/430');
    await heading('Outcome payment.captured not met: no fulfilment within 2m');
    const panel = await screen.findByRole('region', { name: 'Outcome' });
    await within(panel).findByText('14 expectation(s) of payment.captured had no fulfilment by their deadline. 2 of them arrived after the deadline (late, not lost).');
    const figures = panel.querySelector('dl.figures')!;
    expect(figures.textContent).toMatch(/Instances14/);
    expect(figures.textContent).toMatch(/People12/);
    expect(figures.textContent).toMatch(/Late after all2/);

    const paths = within(panel).getByRole('list', { name: 'What happened instead, most frequent first' });
    const items = within(paths).getAllByRole('listitem');
    expect(items[0]!.textContent).toMatch(/^Worker did not run ×9No job of payments\/capture ran anywhere/);
    expect(items[1]!.textContent).toMatch(/^Job completed, wrote nothing ×5The worker ran and completed/);

    const examples = within(panel).getByRole('table', { name: 'Examples, newest first' });
    const rows = within(examples).getAllByRole('row').slice(1);
    expect(rows).toHaveLength(3);
    expect(within(rows[0]!).getByText('digest 4be0a17c93d2…')).toBeTruthy();
    expect(within(rows[0]!).getByRole('link', { name: 'api@2.4.1' })).toBeTruthy();
    expect(rows[0]!.textContent).toMatch(/expected .* · deadline .* · not fulfilled/);
    expect(rows[1]!.textContent).toMatch(/fulfilled .*\(2 min 52 s, 143 % of the deadline\)/);

    expect(within(panel).getByRole('link', { name: 'Open payment.captured' }).getAttribute('href')).toBe('/p/atlas/outcomes/payment.captured');
    expect(within(panel).getByText(/compared values are never stored/)).toBeTruthy();
  });

  it('is not shown for an issue that is not an outcome issue', async () => {
    open('/p/atlas/issues/409');
    await heading(/undefined is not a function/);
    await screen.findByRole('region', { name: 'Fix and verification' });
    await waitFor(() => expect(screen.queryByRole('region', { name: 'Outcome' })).toBeNull());
  });
});
