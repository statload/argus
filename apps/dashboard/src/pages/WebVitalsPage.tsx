import { useState } from 'react';
import { api, type VitalName, type VitalRating, type VitalStat } from '../api';
import { useProject } from '../components/Shell';
import { Badge, Empty, ErrorPanel, Loading, Mono, Notices, Panel, Time } from '../components/ui';
import { fmtInt } from '../lib/format';
import type { Tone } from '../lib/frames';
import { useQuery } from '../lib/useQuery';

// The server keeps these events for 14 days and clamps longer windows to that.
const WINDOWS = [{ hours: 1, label: 'Last hour' }, { hours: 24, label: 'Last 24 hours' }, { hours: 168, label: 'Last 7 days' }, { hours: 336, label: 'Last 14 days' }];

const METRICS: Array<{ key: VitalName; label: string; name: string }> = [
  { key: 'lcp', label: 'LCP', name: 'Largest Contentful Paint' },
  { key: 'inp', label: 'INP', name: 'Interaction to Next Paint' },
  { key: 'cls', label: 'CLS', name: 'Cumulative Layout Shift' },
  { key: 'ttfb', label: 'TTFB', name: 'Time to First Byte' },
  { key: 'fcp', label: 'FCP', name: 'First Contentful Paint' },
];

const RATING_TONE: Record<VitalRating, Tone> = { good: 'good', 'needs-improvement': 'warn', poor: 'bad' };
const RATING_LABEL: Record<VitalRating, string> = { good: 'Good', 'needs-improvement': 'Needs improvement', poor: 'Poor' };

/** Milliseconds for the timing metrics; CLS is a unitless score shown with 2–3 decimals. */
export function fmtVital(metric: VitalName, p75: number): string {
  if (!Number.isFinite(p75)) return '–';
  if (metric === 'cls') return p75.toFixed(p75 > 0 && p75 < 0.1 ? 3 : 2);
  return `${fmtInt(Math.round(p75))} ms`;
}

/** The rating is the server's; it is shown, never recomputed here. */
function VitalCell({ metric, stat }: { metric: VitalName; stat: VitalStat | undefined }) {
  if (!stat || typeof stat.p75 !== 'number') {
    return <span className="muted" title="No page view on this route carried this metric in the window">not reported</span>;
  }
  const rating = stat.rating && stat.rating in RATING_TONE ? stat.rating : null;
  return (
    <div className="vital">
      <Badge tone={rating ? RATING_TONE[rating] : 'neutral'}>{fmtVital(metric, stat.p75)}</Badge>
      <small>{rating ? RATING_LABEL[rating] : 'Not rated'}</small>
      <small>{fmtInt(stat.samples)} {stat.samples === 1 ? 'sample' : 'samples'}</small>
    </div>
  );
}

export function WebVitalsPage() {
  const project = useProject();
  const [hours, setHours] = useState(24);
  const q = useQuery((signal) => api.webVitals(project, { hours, limit: 100 }, { signal }), [project, hours]);

  const picker = (
    <select aria-label="Time window" value={hours} onChange={(e) => setHours(Number(e.target.value))}>
      {WINDOWS.map((w) => <option key={w.hours} value={w.hours}>{w.label}</option>)}
    </select>
  );
  if (q.error) return <><header className="page-head"><h1>Web Vitals</h1>{picker}</header><ErrorPanel error={q.error} what="Web Vitals" onRetry={q.reload} /></>;
  if (!q.data) return <><header className="page-head"><h1>Web Vitals</h1>{picker}</header><div className="panel"><Loading rows={6} label="Loading Web Vitals" /></div></>;

  // The server already sorts busiest first; sorting again keeps that promise if it ever does not.
  const routes = [...q.data.data].sort((a, b) => b.page_views - a.page_views);
  const { from, to } = q.data.coverage;

  return (
    <>
      <header className="page-head">
        <div>
          <h1>Web Vitals</h1>
          <p className="sub">
            75th percentile per route, from page views the browser SDK reported
            {from && to ? <> between <Time iso={from} mode="abs" /> and <Time iso={to} mode="abs" /></> : null}.
          </p>
        </div>
        {picker}
      </header>

      <Panel title="Routes" hint="busiest first" flush>
        {routes.length === 0 ? (
          <Empty title="No Web Vitals in this window">
            These numbers come from the browser SDK (<span className="mono">@argus-sdk/browser</span>), which sends one report per sampled page view when the page is
            hidden. No report arrived for this project in this window: check that the browser SDK is installed in the web application and that
            its <span className="mono">webVitals</span> option is not switched off, or pick a longer window. Mobile and server SDKs do not report Web Vitals.
          </Empty>
        ) : (
          <>
            <div className="table-wrap">
              <table className="data">
                <thead>
                  <tr>
                    <th scope="col">Route</th>
                    <th scope="col" className="num">Page views</th>
                    {METRICS.map((m) => <th key={m.key} scope="col" className="num"><abbr title={`${m.name}, p75${m.key === 'cls' ? ' (unitless score)' : ' in milliseconds'}`}>{m.label}</abbr></th>)}
                  </tr>
                </thead>
                <tbody>
                  {routes.map((r) => (
                    <tr key={r.route}>
                      <td style={{ minWidth: 190 }}>
                        {r.route === '(unknown)' ? <span className="muted" title="The SDK sent no route label for these page views">(unknown route)</span> : <Mono>{r.route}</Mono>}
                      </td>
                      <td className="num">{fmtInt(r.page_views)}</td>
                      {METRICS.map((m) => <td key={m.key} className="num"><VitalCell metric={m.key} stat={r.metrics?.[m.key]} /></td>)}
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            <p className="footnote">
              Each value is the p75 over the page views that were sampled by the SDK and delivered to the server in this window. Page views that
              were sampled out, or lost before delivery, are not counted, so page views here are not traffic. A p75 over few samples is not
              reliable: read the sample count next to it. Ratings are the server's, against the standard Web Vitals thresholds. LCP, TTFB and
              FCP exist only for full page loads; CLS and INP only where the browser supports them.
            </p>
          </>
        )}
      </Panel>
      <Notices warnings={q.data.warnings} truncated={q.data.truncated} truncatedText="More routes reported vitals than are listed; only the busiest are shown." title="About these numbers" />
    </>
  );
}
