import { useState } from 'react';
import { api } from '../api';
import { useProject } from '../components/Shell';
import { Badge, Empty, ErrorPanel, JsonTree, Loading, Mono, Notices, Panel, PlatformTag, RowBars, SymbolicationMix, Time } from '../components/ui';
import type { Json } from '../api';
import { fmtAge, fmtInt, percent, relTime, shortId } from '../lib/format';
import { useQuery } from '../lib/useQuery';

const WINDOWS = [{ hours: 1, label: 'Last hour' }, { hours: 24, label: 'Last 24 hours' }, { hours: 168, label: 'Last 7 days' }, { hours: 336, label: 'Last 14 days' }];

const DROP_HELP: Record<string, string> = {
  queue_overflow: 'the local spool was full',
  sampled: 'sampling decided not to keep the event',
  quota: 'the server refused it for quota',
  backpressure: 'the server asked the SDK to slow down',
};
function dropLabel(reason: string): string {
  if (reason.startsWith('rejected:')) return `rejected by the server (${reason.slice(9)})`;
  return DROP_HELP[reason] ?? '';
}

/** One health report in a sentence; anything unexpected stays reachable as the raw attributes. */
function ReportState({ attributes }: { attributes: Record<string, Json> | null }) {
  if (!attributes || Object.keys(attributes).length === 0) return <span className="muted">No attributes reported.</span>;
  const { queue_depth: depth, dropped, last_success_at: last, capabilities, ...rest } = attributes;
  const drops = typeof dropped === 'object' && dropped !== null && !Array.isArray(dropped) ? Object.entries(dropped).filter(([, v]) => typeof v === 'number' && v > 0) : [];
  const caps = Array.isArray(capabilities) ? capabilities.filter((c): c is string => typeof c === 'string') : [];
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
      <div className="tags">
        <span>queue depth <b>{typeof depth === 'number' ? fmtInt(depth) : 'not reported'}</b></span>
        {drops.length === 0
          ? <span className="muted">no drops</span>
          : <Badge tone="hatched">dropped {drops.map(([k, v]) => `${fmtInt(v as number)} ${k}`).join(', ')}</Badge>}
        {typeof last === 'string' && <span className="muted">last delivery {relTime(last)}</span>}
      </div>
      {caps.length > 0 && <div className="mono muted break" style={{ fontSize: 12 }}>{caps.join(', ')}</div>}
      {Object.keys(rest).length > 0 && <JsonTree value={rest} />}
    </div>
  );
}

export function SdkHealthPage() {
  const project = useProject();
  const [hours, setHours] = useState(24);
  const q = useQuery((signal) => api.sdkHealth(project, hours, { signal }), [project, hours]);

  const picker = (
    <select aria-label="Time window" value={hours} onChange={(e) => setHours(Number(e.target.value))}>
      {WINDOWS.map((w) => <option key={w.hours} value={w.hours}>{w.label}</option>)}
    </select>
  );
  if (q.error) return <><header className="page-head"><h1>SDK health</h1>{picker}</header><ErrorPanel error={q.error} what="SDK health" onRetry={q.reload} /></>;
  if (!q.data) return <><header className="page-head"><h1>SDK health</h1>{picker}</header><div className="panel"><Loading rows={6} label="Loading SDK health" /></div></>;

  const { sdk, server } = q.data.data;
  const drops = Object.entries(sdk.drops_by_reason).map(([reason, count]) => ({ reason, count: Number(count) || 0 })).sort((a, b) => b.count - a.count);
  const totalDrops = drops.reduce((sum, d) => sum + d.count, 0);
  const queueTone = server.ingest_backpressure || server.jobs_dead > 0 ? 'bad' : (server.oldest_queued_age_seconds ?? 0) > 300 ? 'warn' : 'good';
  const queueLabel = server.ingest_backpressure ? 'Backpressure engaged' : server.jobs_dead > 0 ? 'Dead jobs present' : (server.oldest_queued_age_seconds ?? 0) > 300 ? 'Queue is lagging' : 'Keeping up';

  return (
    <>
      <header className="page-head">
        <div><h1>SDK health</h1><p className="sub">What SDKs report about their own queues and drops since <Time iso={sdk.since} mode="abs" />.</p></div>
        {picker}
      </header>
      <Notices warnings={q.data.warnings} truncated={q.data.truncated} title="Read before trusting this page" />

      <section className="panel" aria-label="Summary">
        <dl className="figures" style={{ marginTop: 0, borderTop: 0, borderRadius: 'var(--r-m)', overflow: 'hidden' }}>
          <div><dt>Runtimes reporting</dt><dd>{fmtInt(sdk.runtimes_reporting)}{sdk.runtimes_reporting >= 200 && <small title="The server inspects the latest report of at most 200 runtimes">capped at 200</small>}</dd></div>
          <div><dt>Sessions</dt><dd>{fmtInt(sdk.sessions.total)}</dd></div>
          <div><dt>Sessions with drops</dt><dd>{fmtInt(sdk.sessions.with_drops)}<small>{percent(sdk.sessions.with_drops, sdk.sessions.total)}</small></dd></div>
          <div><dt>Crashed sessions</dt><dd>{fmtInt(sdk.sessions.crashed)}<small>{percent(sdk.sessions.crashed, sdk.sessions.total)}</small></dd></div>
          <div><dt>Events dropped in sessions</dt><dd>{fmtInt(sdk.sessions.sdk_dropped)}</dd></div>
        </dl>
      </section>

      <div className="grid-2">
        <Panel title="Runtimes by platform" hint="latest report per runtime" flush>
          {sdk.by_platform.length === 0 ? <Empty title="No SDK has reported">No health report arrived in this window. That is not the same as healthy: check that the SDK is initialised and can reach the server.</Empty> : (
            <div className="table-wrap">
              <table className="data">
                <thead><tr><th>Platform</th><th className="num">Runtimes</th><th className="num">Deepest queue</th><th>Last report</th></tr></thead>
                <tbody>
                  {[...sdk.by_platform].sort((a, b) => b.runtimes - a.runtimes).map((p) => (
                    <tr key={p.platform ?? 'unknown'}>
                      <td><PlatformTag platform={p.platform} /></td>
                      <td className="num">{fmtInt(p.runtimes)}</td>
                      <td className="num">{p.queue_depth_max === null ? <span className="muted">not reported</span> : <>{fmtInt(p.queue_depth_max)} <span className="muted">events</span></>}</td>
                      <td><Time iso={p.last_report_at} /></td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </Panel>

        <Panel title="Server processing queue" hint="this server, right now">
          <div className="tags" style={{ marginBottom: 10 }}><Badge tone={queueTone}>{queueLabel}</Badge></div>
          <dl className="kv">
            <dt>Jobs queued</dt><dd><b>{fmtInt(server.jobs_queued)}</b></dd>
            <dt>Jobs running</dt><dd><b>{fmtInt(server.jobs_running)}</b></dd>
            <dt>Dead jobs</dt><dd><b>{fmtInt(server.jobs_dead)}</b>{server.jobs_dead > 0 && <span className="muted"> gave up after all retries; their events stay unprocessed</span>}</dd>
            <dt>Oldest queued job</dt><dd>{server.oldest_queued_age_seconds === null ? <span className="muted">queue is empty</span> : <><b>{fmtAge(server.oldest_queued_age_seconds)}</b> old</>}</dd>
            <dt>Ingest backpressure</dt><dd>{server.ingest_backpressure ? <><b>engaged</b><span className="muted">: SDKs are told to retry later</span></> : 'not engaged'}</dd>
          </dl>
        </Panel>

        <Panel title="Drops by reason" hint={`${fmtInt(totalDrops)} events reported dropped`}>
          {drops.length === 0 ? <p className="muted">No drops were reported in this window.</p> : (
            <RowBars rows={drops.map((d) => ({ key: d.reason, label: <><Mono>{d.reason}</Mono>{dropLabel(d.reason) ? <span className="muted"> {dropLabel(d.reason)}</span> : null}</>, value: d.count, note: percent(d.count, totalDrops), hatched: true }))} />
          )}
        </Panel>

        <Panel title="Symbolication" hint="status of error events received in this window">
          <SymbolicationMix counts={sdk.symbolication} />
        </Panel>
      </div>

      <Panel title="Recent reports" hint="latest report of up to 20 runtimes" flush>
        {sdk.recent_reports.length === 0 ? <p className="muted" style={{ padding: '0 14px 14px' }}>No reports in this window.</p> : (
          <div className="table-wrap">
            <table className="data">
              <thead><tr><th>Reported</th><th>Platform</th><th>Release</th><th>Runtime</th><th>Reported state</th></tr></thead>
              <tbody>
                {sdk.recent_reports.map((r, i) => (
                  <tr key={`${r.runtime_id ?? 'rt'}-${i}`}>
                    <td><Time iso={r.occurred_at} /></td>
                    <td><PlatformTag platform={r.platform} /></td>
                    <td className="mono">{r.release ?? <span className="muted">none</span>}</td>
                    <td className="mono" title={r.runtime_id ?? undefined}>{shortId(r.runtime_id)}</td>
                    <td style={{ minWidth: 260 }}><ReportState attributes={r.attributes} /></td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Panel>
    </>
  );
}
