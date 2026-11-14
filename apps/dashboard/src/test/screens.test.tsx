import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { describe, expect, it } from 'vitest';
import { Root } from '../App';
import { EVENT, OPERATION_ID, SESSION, TRACE_ID } from '../mock/fixtures';
import { mockState, resetMock } from '../mock/handler';

function open(path: string) {
  return render(
    <MemoryRouter initialEntries={[path]}>
      <Root />
    </MemoryRouter>,
  );
}
const heading = (name: string | RegExp, level = 1) => screen.findByRole('heading', { level, name });

describe('login', () => {
  it('shows the login screen when logged out and enters the app after login, keeping the deep link', async () => {
    resetMock({ loggedIn: false });
    open('/p/atlas/health');
    await heading('Log in', 2);
    fireEvent.change(screen.getByLabelText('E-mail'), { target: { value: 'deniz@atlas.example' } });
    fireEvent.change(screen.getByLabelText('Password'), { target: { value: 'wrong' } });
    fireEvent.click(screen.getByRole('button', { name: 'Log in' }));
    expect((await screen.findByRole('alert')).textContent).toBe('Wrong e-mail or password.');
    fireEvent.change(screen.getByLabelText('Password'), { target: { value: 'correct horse battery' } });
    fireEvent.click(screen.getByRole('button', { name: 'Log in' }));
    await heading('SDK health');
  });

  it('falls back to login when the session is lost mid-use', async () => {
    open('/p/atlas/issues');
    await heading('Issues');
    mockState.loggedIn = false;
    fireEvent.click(screen.getByRole('button', { name: 'Resolved' }));
    await heading('Log in', 2);
  });
});

describe('shell', () => {
  it('redirects / to the first project and renders navigation, project switcher and logout', async () => {
    open('/');
    await heading('Issues');
    const nav = screen.getByRole('navigation', { name: 'Sections' });
    expect(within(nav).getAllByRole('link').map((a) => a.textContent?.trim())).toEqual(['Issues', 'Flows', 'Outcomes', 'Sessions', 'Releases', 'Web Vitals', 'Dependencies', 'Monitors', 'Alert rules', 'SDK health', 'Data intake', 'Noise and budget', 'Processing']);
    expect(within(nav).getByRole('link', { name: 'Issues' }).getAttribute('aria-current')).toBe('page');
    expect((screen.getByLabelText('Project') as HTMLSelectElement).value).toBe('atlas');
    fireEvent.click(screen.getByRole('button', { name: 'Log out' }));
    await heading('Log in', 2);
  });

  it('switching project keeps the section and shows empty states', async () => {
    open('/p/atlas/sessions');
    await heading('Sessions');
    fireEvent.change(screen.getByLabelText('Project'), { target: { value: 'atlas-backoffice' } });
    await screen.findByText('No sessions yet');
  });

  it('reports an unknown project and an unknown page', async () => {
    open('/p/nope/issues');
    await heading('Project not found');
    open('/p/atlas/whatever');
    await heading('Page not found');
  });
});

describe('issues list', () => {
  it('renders rows with state, provisional badge, counts and the envelope notices', async () => {
    open('/p/atlas/issues');
    const title = await screen.findByRole('link', { name: 'TypeError: undefined is not a function' });
    const row = title.closest('li')!;
    expect(within(row).getByText('Provisional')).toBeTruthy();
    expect(within(row).getByText('New')).toBeTruthy();
    expect(within(row).getByText('318')).toBeTruthy();
    expect(within(row).getByText('141')).toBeTruthy();
    expect(within(row).getByText('iOS')).toBeTruthy();
    expect(screen.getAllByRole('listitem').filter((li) => li.querySelector('.issue-title'))).toHaveLength(11);
    await screen.findByText(/Some issues are provisional/);
    expect(screen.getByText(/untrusted data captured from applications/)).toBeTruthy();
    await screen.findByRole('img', { name: /Error occurrences per hour/ });
  });

  it('filters by state tab and search', async () => {
    open('/p/atlas/issues');
    await screen.findByRole('link', { name: /ChunkLoadError/ });
    fireEvent.click(screen.getByRole('button', { name: 'Regressed' }));
    await waitFor(() => expect(screen.queryByRole('link', { name: /ChunkLoadError/ })).toBeNull());
    expect(screen.getByRole('link', { name: /EXC_BAD_ACCESS/ })).toBeTruthy();
    fireEvent.change(screen.getByLabelText('Search title or culprit'), { target: { value: 'zzz-no-match' } });
    await screen.findByText('No issues match these filters');
  });
});

describe('issue detail', () => {
  it('renders header, impact, grouping, symbolication mix, occurrences and the selected event', async () => {
    open('/p/atlas/issues/412');
    await heading(/Cannot read properties of undefined/);
    expect(screen.getByText('1,284')).toBeTruthy();
    expect(screen.getByText('903')).toBeTruthy();
    await screen.findByTestId('event-view');
    await screen.findByText('submitOffer');
    expect(screen.getByText('Grouping')).toBeTruthy();
    expect(screen.getByText('frame:submitOffer@src/features/offer/OfferForm.tsx')).toBeTruthy();
    expect(screen.getByRole('img', { name: /Symbolication status of error events: Symbolicated 1,251, Partial 19, Missing artifact 14/ })).toBeTruthy();
    await waitFor(() => expect(document.querySelectorAll('.occ-list a')).toHaveLength(25));
    fireEvent.click(screen.getAllByRole('button', { name: 'Load more' })[0]!);
    await waitFor(() => expect(document.querySelectorAll('.occ-list a')).toHaveLength(50));
  });

  it('acknowledges, resolves with a release and reopens through the API with CSRF', async () => {
    open('/p/atlas/issues/412');
    await heading(/Cannot read properties/);
    fireEvent.click(screen.getByRole('button', { name: 'Acknowledge' }));
    await screen.findByText('Acknowledged. Was new.');
    await waitFor(() => expect(mockState.issueState.size).toBe(1));
    fireEvent.click(await screen.findByRole('button', { name: 'Resolve…' }));
    fireEvent.change(screen.getByLabelText('Fixed in release (optional)'), { target: { value: 'web@2.14.1' } });
    fireEvent.click(screen.getByRole('button', { name: 'Resolve issue' }));
    await screen.findByText('Resolved. Was acknowledged.');
    expect([...mockState.issueState.values()][0]).toMatchObject({ state: 'resolved', resolved_in_release: 'web@2.14.1' });
    fireEvent.click(await screen.findByRole('button', { name: 'Reopen' }));
    await screen.findByText('New. Was resolved.');
  });

  it('shows a not-found state for an unknown issue', async () => {
    open('/p/atlas/issues/99999');
    await heading('This issue was not found', 2);
  });
});

describe('event view', () => {
  it('symbolicated JS error: source frames, folded library frames, source context, raw toggle, artifacts', async () => {
    open(`/p/atlas/events/${EVENT.webError}`);
    await heading('TypeError');
    const banner = screen.getByRole('note', { name: 'Symbolication state of this stack' });
    expect(banner.textContent).toMatch(/^Symbolicated/);
    expect(banner.getAttribute('data-trust')).toBe('source');
    // source context of the first in-app frame is open by default
    expect(screen.getByText('unitPrice: draft.pricing[item.sku].price,', { exact: false })).toBeTruthy();
    expect(screen.getByText('inlined')).toBeTruthy();
    // library frames are folded
    expect(screen.queryByText('callCallback')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: /5 library or system frames \(react-dom\)/ }));
    expect(screen.getByText('callCallback')).toBeTruthy();
    // cause chain
    expect(screen.getByText('Caused by')).toBeTruthy();
    // raw frames show the minified names, labelled raw
    fireEvent.click(screen.getByRole('button', { name: 'Raw frames' }));
    expect(screen.queryByText('submitOffer')).toBeNull();
    expect(screen.getAllByText('raw frame').length).toBeGreaterThan(0);
    expect(screen.getAllByText(/app-4f1c9a\.js:1:53211/).length).toBeGreaterThan(0);
    // artifacts with resolution
    expect(screen.getAllByText('Resolved').length).toBe(3);
    expect(screen.getByRole('link', { name: SESSION.web })).toBeTruthy();
  });

  it('renders untrusted strings as text and never as links or markup', async () => {
    const { container } = open(`/p/atlas/events/${EVENT.webError}`);
    await heading('TypeError');
    expect(screen.getByText('<img src=x onerror=alert(1)>')).toBeTruthy();
    expect(container.querySelector('img')).toBeNull();
    expect(screen.getByText('see https://app.atlas.example/offers/:id')).toBeTruthy();
    expect([...container.querySelectorAll('a')].every((a) => (a.getAttribute('href') ?? '').startsWith('/') || a.getAttribute('href') === '#main')).toBe(true);
  });

  it('missing artifact: the stack is labelled not symbolicated and frames are marked raw', async () => {
    open(`/p/atlas/events/${EVENT.hermesError}`);
    await heading('TypeError');
    const banner = screen.getByRole('note', { name: 'Symbolication state of this stack' });
    expect(banner.getAttribute('data-trust')).toBe('raw');
    expect(banner.textContent).toMatch(/Not symbolicated/);
    expect(banner.textContent).toMatch(/not source lines/);
    expect(banner.textContent).toMatch(/Waiting on: ios-3\.8\.0-212-ota-7f3a91c2/);
    expect(screen.getAllByText('raw, artifact missing')).toHaveLength(6);
    expect(document.querySelectorAll('.frame.rawloc')).toHaveLength(6);
    expect(screen.getByText(/Stack is NOT symbolicated/)).toBeTruthy();
    expect(screen.getByText('Missing')).toBeTruthy();
    expect(screen.getAllByText('Provisional').length).toBeGreaterThan(0);
    fireEvent.click(screen.getByRole('button', { name: /Check upload status of this set/ }));
    await screen.findByText('Not uploaded');
    expect(screen.getByText(/never uploaded: main\.jsbundle\.map/)).toBeTruthy();
  });

  it('iOS native crash: crash info, uncertain context, raw system frames', async () => {
    open(`/p/atlas/events/${EVENT.iosCrash}`);
    await heading('EXC_BAD_ACCESS');
    expect(screen.getByText('SIGSEGV')).toBeTruthy();
    expect(screen.getByText('KERN_INVALID_ADDRESS')).toBeTruthy();
    expect(screen.getByText('Uncertain')).toBeTruthy();
    expect(screen.getByText(/Crash context is uncertain/)).toBeTruthy();
    expect(screen.getByText('ImageDecoder.decodeTile(_:)')).toBeTruthy();
    expect(screen.getByRole('note', { name: 'Symbolication state of this stack' }).textContent).toMatch(/4 library or system frames are still raw/);
    fireEvent.click(screen.getByRole('button', { name: /4 library or system frames/ }));
    expect(screen.getAllByText('raw, artifact missing')).toHaveLength(4);
  });

  it('Android R8 crash: deobfuscated frames with the proguard artifact', async () => {
    open(`/p/atlas/events/${EVENT.androidCrash}`);
    await heading('java.lang.IllegalStateException');
    expect(screen.getByText('com.atlas.checkout.PaymentSheetFragment.showResult')).toBeTruthy();
    expect(screen.getByText(`proguard:android-3.8.0-212`)).toBeTruthy();
    expect(screen.getByText('Persisted before the crash')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Raw frames' }));
    expect(screen.getAllByText('a.b.c.d').length).toBeGreaterThan(0);
  });

  it('premapped node error is labelled as mapped by the runtime', async () => {
    open(`/p/atlas/events/${EVENT.nodeError}`);
    await heading('OfferLimitError');
    expect(screen.getByRole('note', { name: 'Symbolication state of this stack' }).getAttribute('data-trust')).toBe('premapped');
    expect(screen.getByRole('link', { name: TRACE_ID })).toBeTruthy();
  });
});

describe('sessions', () => {
  it('lists sessions, filters by errors and looks up a subject with the unverified-claim warning', async () => {
    open('/p/atlas/sessions');
    await heading('Sessions');
    await waitFor(() => expect(screen.getAllByRole('row')).toHaveLength(8));
    expect(screen.getAllByText('7 missing').length).toBe(1);
    fireEvent.click(screen.getByLabelText('With errors only'));
    await waitFor(() => expect(screen.getAllByRole('row')).toHaveLength(6));
    fireEvent.change(screen.getByLabelText(/Look up by subject id/), { target: { value: 'usr_8f41c2' } });
    fireEvent.click(screen.getByRole('button', { name: 'Look up' }));
    await screen.findByText('subject_id is an unverified client claim; it does not prove who the user was.');
    expect(screen.getAllByRole('row')).toHaveLength(3);
    expect(screen.getByRole('button', { name: 'Delete subject data…' })).toBeTruthy();
  });

  it('session timeline: prominent incomplete coverage, gap markers in place, expandable events', async () => {
    open(`/p/atlas/sessions/${SESSION.iosDrops}`);
    await heading('Session timeline');
    const coverage = screen.getByRole('region', { name: 'Timeline coverage' });
    expect(coverage.getAttribute('data-level')).toBe('incomplete');
    expect(within(coverage).getByRole('heading', { name: 'Incomplete: at least 7 events are missing' })).toBeTruthy();
    expect(within(coverage).getByText(/The SDK reported dropping 7 events in this session/)).toBeTruthy();
    expect(within(coverage).getByRole('img', { name: 'Shown: 14, Never arrived: 7' })).toBeTruthy();
    expect(screen.getByText('4 events missing here.')).toBeTruthy();
    expect(screen.getByText('3 events missing here.')).toBeTruthy();
    expect(document.querySelectorAll('.tl-row:not(.tl-gap)')).toHaveLength(14);
    const failed = screen.getByRole('button', { name: /offer\.submit\.failed/ });
    fireEvent.click(failed);
    expect(screen.getByText('[redacted]')).toBeTruthy();
    expect(screen.getByRole('link', { name: TRACE_ID })).toBeTruthy();
    expect(screen.getByText('(unverified client claim)')).toBeTruthy();
  });

  it('a complete session says so without overclaiming', async () => {
    open(`/p/atlas/sessions/${SESSION.web}`);
    await heading('Session timeline');
    const coverage = screen.getByRole('region', { name: 'Timeline coverage' });
    expect(coverage.getAttribute('data-level')).toBe('complete');
    expect(within(coverage).getByText(/cannot be seen from here/)).toBeTruthy();
    expect(document.querySelectorAll('.tl-gap')).toHaveLength(0);
  });
});

describe('trace', () => {
  it('renders the waterfall with platforms, error markers, the missing parent flag and unattached events', async () => {
    open(`/p/atlas/traces/${TRACE_ID}`);
    await heading('Trace');
    expect(screen.getByText('Incomplete trace')).toBeTruthy();
    expect(document.querySelectorAll('.wf ol > .wf-row')).toHaveLength(8);
    expect(document.querySelectorAll('.wf-bar.orphan')).toHaveLength(1);
    expect(document.querySelectorAll('.wf-bar.error').length).toBe(3);
    expect(screen.getAllByText('Parent span missing')).toHaveLength(1);
    expect(screen.getByText(/1 span\(s\) reference a parent that was not received/)).toBeTruthy();
    expect(document.querySelector('.wf-bar[data-p="ios"]')).toBeTruthy();
    expect(document.querySelectorAll('.wf-bar[data-p="node"]')).toHaveLength(7);
    expect(screen.getByRole('link', { name: 'OfferLimitError event' })).toBeTruthy();
    expect(screen.getByRole('button', { name: /offer\.submit\.failed/ })).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: /queue\.process offer-audit/ }));
    expect(screen.getByText(/Expected parent/).textContent).toMatch(/9f9f9f9f9f9f9f9f/);
  });

  it('operation view lists client and server events of one operation', async () => {
    open(`/p/atlas/operations/${OPERATION_ID}`);
    await heading('Operation');
    expect(document.querySelectorAll('.tl-row')).toHaveLength(7);
  });
});

describe('releases', () => {
  it('lists releases and compares two of them with the raw-count warning', async () => {
    open('/p/atlas/releases');
    await heading('Releases');
    await waitFor(() => expect(within(screen.getByRole('region', { name: 'All releases' })).getAllByRole('row')).toHaveLength(6));
    expect(screen.getByText('6,204')).toBeTruthy();
    fireEvent.change(screen.getByLabelText(/^Base/), { target: { value: 'atlas@3.7.2+205' } });
    fireEvent.change(screen.getByLabelText(/^Target/), { target: { value: 'atlas@3.8.0+212' } });
    fireEvent.click(screen.getByRole('button', { name: 'Compare releases' }));
    await heading('Compare releases');
    await screen.findByText(/Counts are raw occurrence counts, not normalized rates/);
    for (const name of ['New in target', 'Only in target', 'In both', 'Only in base']) expect(screen.getByRole('region', { name })).toBeTruthy();
    expect(within(screen.getByRole('region', { name: 'New in target' })).getAllByRole('row')).toHaveLength(3);
    expect(screen.getByText(/1\.0% of sessions/)).toBeTruthy();
  });

  it('warns when a side has no sessions', async () => {
    open('/p/atlas/releases/compare?base=api%402026.11.3&target=web%402.14.0');
    await screen.findByText('No sessions recorded for the base release in the window; rates cannot be computed for it.');
  });
});

describe('sdk health', () => {
  it('renders runtimes, drops, symbolication mix, queue state and recent reports', async () => {
    open('/p/atlas/health');
    await heading('SDK health');
    await screen.findByText(/a silent client is not a healthy client/);
    expect(screen.getByText('capped at 200')).toBeTruthy();
    expect(screen.getByText('24,624')).toBeTruthy();
    expect(screen.getByText('queue_overflow')).toBeTruthy();
    expect(screen.getByText('12,408')).toBeTruthy();
    expect(screen.getByText('Dead jobs present')).toBeTruthy();
    expect(screen.getByRole('img', { name: /Symbolication status of error events/ })).toBeTruthy();
    expect(within(screen.getByRole('region', { name: /Recent reports/ })).getAllByRole('row')).toHaveLength(6);
  });
});
