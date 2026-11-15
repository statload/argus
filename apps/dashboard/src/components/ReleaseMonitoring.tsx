// The release monitoring check on the dashboard (docs/adr/0038): does Argus have proof that each app of a
// release sends it its errors, readable, and what is missing. Mounted on the release page, the "Data
// intake" page and (one line, admins only) in the Today header of the issue list.
//
// The browser computes nothing the server did not state: it orders the parts and words them. A part that is
// not known yet is listed with the missing ones (it is not proof), and an app is never shown as fine by
// default.

import { Link } from 'react-router';
import { api, monitoringRows, type MonitoringApp, type MonitoringPart, type MonitoringRow } from '../api';
import { fmtInt } from '../lib/format';
import {
  MONITORING_STATE_HELP, isUnprovenLive, liveFor, monitoringStateLabel, monitoringTone, partFix, partLabel, partReason, partTone, PART_STATUS_LABEL, splitParts,
} from '../lib/monitoring';
import { paths } from '../lib/paths';
import { useQuery } from '../lib/useQuery';
import { Badge, Disclosure, Empty, ErrorPanel, JsonTree, Loading, Notices, Panel, PlatformTag, Time } from './ui';

/** "The Argus SDK…" → "the Argus SDK…": only the first letter, names keep their capitals. */
const lowerFirst = (s: string) => s.charAt(0).toLowerCase() + s.slice(1);

export function MonitoringBadge({ state }: { state: string | null | undefined }) {
  return <Badge tone={monitoringTone(state ?? '')} title={state ? MONITORING_STATE_HELP[state] : undefined}>{monitoringStateLabel(state)}</Badge>;
}

function AppName({ a }: { a: MonitoringApp }) {
  return (
    <span className="tags">
      <PlatformTag platform={a.platform} />
      {a.environment && <Badge tone="outline" plain>{a.environment}</Badge>}
    </span>
  );
}

/** One part that is not proven: which, since when, why and what to do. */
function OpenPart({ p }: { p: MonitoringPart }) {
  const fix = partFix(p);
  return (
    <li data-part={p.id} data-status={p.status}>
      <Badge tone={partTone(p.status)}>{PART_STATUS_LABEL[p.status] ?? p.status}</Badge>
      <div className="stack-gap" style={{ gap: 3 }}>
        <h3>{partLabel(p.id)}</h3>
        <p>{partReason(p)}{p.since && <span className="muted"> Since <Time iso={p.since} />.</span>}</p>
        {fix && <p className="fix">What to do: {fix}</p>}
        {p.evidence && Object.keys(p.evidence).length > 0 && (
          <Disclosure title="Details" hint="what Argus counted"><JsonTree value={p.evidence} /></Disclosure>
        )}
      </div>
    </li>
  );
}

/** The check of one app: its state, the one-sentence summary, the open parts, the proven ones collapsed. */
export function AppMonitoring({ a, title }: { a: MonitoringApp; title?: boolean }) {
  const { open, proven, notNeeded } = splitParts(a.parts ?? []);
  const live = liveFor(a.live_since);
  return (
    <section className="monitoring-app" aria-label={`Monitoring of ${a.platform ?? 'unknown platform'}${a.environment ? ` ${a.environment}` : ''}`} data-state={a.state}>
      <div className="status-line" style={{ padding: '10px 14px 6px' }}>
        {title !== false && <AppName a={a} />}
        <MonitoringBadge state={a.state} />
        <span className="muted" style={{ fontSize: 12.5 }}>
          {live ? <>live for {live}</> : 'no event yet'}
          {a.since && a.state !== 'proven' && <> · in this state since <Time iso={a.since} /></>}
        </span>
      </div>
      <p className="dim break" style={{ padding: '0 14px 10px', fontSize: 13.5 }}>{a.summary}</p>
      {open.length > 0 && <ul className="check-list" aria-label="Not proven" style={{ borderTop: '1px solid var(--line)' }}>{open.map((p) => <OpenPart key={p.id} p={p} />)}</ul>}
      {(proven.length > 0 || notNeeded.length > 0) && (
        <div style={{ padding: '8px 14px 12px', borderTop: open.length ? 0 : '1px solid var(--line)' }}>
          {proven.length > 0 && (
            <details className="monitoring-proven">
              <summary><Badge tone="good">{fmtInt(proven.length)} proven</Badge> <span className="dim">{proven.map((p) => partLabel(p.id)).join(' · ')}</span></summary>
              <ul className="stack-gap" style={{ gap: 4, fontSize: 13, marginTop: 6 }}>
                {proven.map((p) => (
                  <li key={p.id} data-proven={p.id}>
                    {partLabel(p.id)}{p.since && <span className="muted"> · since <Time iso={p.since} /></span>}
                    {/* A proven part may say how it was proven, e.g. the build a later release runs again. */}
                    {p.reason && <span className="cell-sub" style={{ display: 'block' }}>{p.reason}</span>}
                  </li>
                ))}
              </ul>
            </details>
          )}
          {notNeeded.length > 0 && <p className="cell-sub">Not needed for this app: {notNeeded.map((p) => lowerFirst(partLabel(p.id))).join('; ')}.</p>}
        </div>
      )}
    </section>
  );
}

/** Release page: the check per app of this release. */
export function ReleaseMonitoringSection({ project, release }: { project: string; release: string }) {
  const q = useQuery((s) => api.releaseMonitoring(project, release, {}, { signal: s }), [project, release]);
  const apps = q.data?.data.apps ?? [];
  return (
    <>
      <h2 className="section-h" id="monitoring">Does Argus receive this release’s errors?</h2>
      {q.error ? (
        q.error.status === 404
          ? <div className="panel"><Empty title="Not checked yet">This server has no monitoring check for this release. Nothing about it is proven.</Empty></div>
          : <ErrorPanel error={q.error} what="monitoring check" onRetry={q.reload} />
      ) : !q.data ? <div className="panel"><Loading rows={3} label="Loading the monitoring check" /></div>
        : apps.length === 0 ? (
          <div className="panel"><Empty title="Not checked yet">Argus checks a release as soon as one of its apps sends an event. Until then nothing about this release is proven.</Empty></div>
        ) : (
          <div className={apps.length > 1 ? 'grid-2' : undefined} style={{ alignItems: 'start' }}>
            {apps.map((a, i) => (
              <Panel key={`${a.platform ?? ''}-${a.environment ?? ''}-${i}`} title={<AppName a={a} />} flush className="monitoring-panel">
                <AppMonitoring a={a} title={false} />
              </Panel>
            ))}
          </div>
        )}
      {q.data && <Notices warnings={q.data.warnings} title="About this check" omitStanding />}
    </>
  );
}

function missingNames(a: MonitoringApp): string {
  return splitParts(a.parts ?? []).open.map((p) => lowerFirst(partLabel(p.id))).join('; ');
}

/** "Data intake": the check for every live release, one row per app, each linking to its release page. */
export function LiveMonitoringPanel({ project }: { project: string }) {
  const q = useQuery((s) => api.projectMonitoring(project, { signal: s }), [project]);
  const rows = monitoringRows(q.data?.data);
  const unproven = rows.filter((r) => r.state !== 'proven').length;
  return (
    <Panel title="Monitoring of live releases" hint={q.data ? (rows.length === 0 ? 'no live release' : unproven === 0 ? 'every app proven' : `${fmtInt(unproven)} of ${fmtInt(rows.length)} apps not proven`) : undefined} flush>
      {q.error ? <div style={{ padding: 14 }}><ErrorPanel error={q.error} what="monitoring check" onRetry={q.reload} /></div>
        : !q.data ? <Loading rows={3} label="Loading the monitoring check" />
        : rows.length === 0 ? <p className="dim" style={{ padding: '0 14px 14px' }}>No release is live right now. Argus checks each release once its apps send events; until then nothing is proven.</p>
        : (
          <ul className="monitoring-rows" style={{ borderTop: '1px solid var(--line)' }}>
            {rows.map((r, i) => <LiveRow key={`${r.release}-${r.platform ?? ''}-${r.environment ?? ''}-${i}`} project={project} r={r} />)}
          </ul>
        )}
      {q.data && <div style={{ padding: '0 14px 12px' }}><Notices warnings={q.data.warnings} title="About this check" omitStanding /></div>}
    </Panel>
  );
}

function LiveRow({ project, r }: { project: string; r: MonitoringRow }) {
  const missing = missingNames(r);
  const live = liveFor(r.live_since);
  return (
    <li data-state={r.state}>
      <div className="tags">
        <Link className="mono strong-link" to={`${paths.release(project, r.release)}#monitoring`}>{r.release}</Link>
        <AppName a={r} />
        <MonitoringBadge state={r.state} />
      </div>
      <p className="dim break" style={{ fontSize: 13 }}>{r.summary}</p>
      <p className="cell-sub">
        {live ? <>live for {live}</> : 'no event yet'}
        {missing && <> · not proven: {missing}</>}
      </p>
    </li>
  );
}

/**
 * Today header, admins only: one line when a release has been live with traffic and its monitoring is not
 * proven. Nothing at all when everything is proven, there is no live release, or the check cannot be read.
 */
export function MonitoringTodayLine({ project, enabled }: { project: string; enabled: boolean }) {
  const q = useQuery((s) => api.projectMonitoring(project, { signal: s }), [project], enabled);
  if (!enabled || !q.data) return null;
  // Not proven before partly proven; within each the server's order (newest first).
  const rows = monitoringRows(q.data.data).filter(isUnprovenLive).sort((a, b) => Number(b.state === 'not_proven') - Number(a.state === 'not_proven'));
  const first = rows[0];
  if (!first) return null;
  const reason = splitParts(first.parts ?? []).open[0];
  const others = new Set(rows.slice(1).map((r) => `${r.release} ${r.platform ?? ''}`)).size;
  const what = first.state === 'partly' ? 'only partly proven that its monitoring works' : 'not proven it receives its errors';
  return (
    <ul className="today-lines today-monitoring" aria-label="Release monitoring">
    <li data-kind="monitoring">
      <Badge tone={monitoringTone(first.state)}>{monitoringStateLabel(first.state)}</Badge>
      <span className="break">
        Release <Link to={`${paths.release(project, first.release)}#monitoring`} className="mono">{first.release}</Link>
        {first.platform && <> ({first.platform}{first.environment ? `, ${first.environment}` : ''})</>} has been live for {liveFor(first.live_since)} with traffic, but Argus has {what}
        {reason ? <>: {partReason(reason).replace(/\.$/, '')}.</> : '.'}
      </span>
      {others > 0 && <Link to={paths.intake(project)} className="dim">{fmtInt(others)} more on Data intake</Link>}
    </li>
    </ul>
  );
}
