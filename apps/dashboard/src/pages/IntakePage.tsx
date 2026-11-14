import { useEffect, useState, type FormEvent } from 'react';
import { Link } from 'react-router';
import { ApiError, api, type DiagnosisCheck, type FloodCaps, type IngestSettings, type IngestSettingsValue } from '../api';
import { useAuth } from '../auth';
import { LiveMonitoringPanel } from '../components/ReleaseMonitoring';
import { useProject } from '../components/Shell';
import { Badge, Disclosure, ErrorPanel, JsonTree, Loading, Notices, Panel, RowBars, Time } from '../components/ui';
import { fmtBytes, fmtInt } from '../lib/format';
import { CHECK_LABEL, CHECK_TONE, DROP_REASON, kindLabel } from '../lib/plain';
import { useQuery } from '../lib/useQuery';

const ORDER: Record<string, number> = { fail: 0, warn: 1, unknown: 2, pass: 3 };

function CheckRow({ c }: { c: DiagnosisCheck }) {
  return (
    <li>
      <Badge tone={CHECK_TONE[c.status] ?? 'neutral'}>{CHECK_LABEL[c.status] ?? c.status}</Badge>
      <div className="stack-gap" style={{ gap: 3 }}>
        <h3>{c.title.charAt(0).toUpperCase() + c.title.slice(1)}</h3>
        <p>{c.summary}</p>
        {c.cause && <p>Why: {c.cause}</p>}
        {c.fix && <p className="fix">What to do: {c.fix}</p>}
        {c.evidence !== undefined && c.status !== 'pass' && (
          <Disclosure title="Details" hint="what the server counted"><JsonTree value={c.evidence} /></Disclosure>
        )}
      </div>
    </li>
  );
}

/** Integration health: is everything the apps send arriving, readable and processed? */
function HealthCheck({ project }: { project: string }) {
  const q = useQuery((s) => api.diagnose(project, { signal: s }), [project]);
  if (q.error) return <ErrorPanel error={q.error} what="health check" onRetry={q.reload} />;
  if (!q.data) return <div className="panel"><Loading rows={6} label="Checking the setup" /></div>;
  const d = q.data.data;
  const checks = [...d.checks].sort((a, b) => (ORDER[a.status] ?? 9) - (ORDER[b.status] ?? 9));
  return (
    <>
      <Panel title="Setup check" hint={<>last hour, checked <Time iso={d.scope.to} /></>} actions={<button type="button" className="btn btn-quiet" onClick={q.reload}>Check again</button>} flush>
        <p className="status-line" style={{ padding: '0 14px 10px' }}>
          <Badge tone={d.verdict.status === 'ok' ? 'good' : d.verdict.status === 'problems' ? 'bad' : 'warn'}>{d.verdict.status === 'ok' ? 'Everything arrives' : d.verdict.status === 'problems' ? 'Problems found' : 'Needs attention'}</Badge>
          <span className="dim break" style={{ fontSize: 13 }}>{d.verdict.summary}</span>
        </p>
        <ul className="check-list" style={{ borderTop: '1px solid var(--line)' }}>{checks.map((c) => <CheckRow key={c.id} c={c} />)}</ul>
      </Panel>
      <Notices warnings={q.data.warnings} title="About this check" />
    </>
  );
}

function Drops({ project }: { project: string }) {
  const q = useQuery((s) => api.ingestDrops(project, 24, { signal: s }), [project]);
  return (
    <Panel title="Events left out" hint="last 24 hours, by the limits and sampling below">
      {q.error ? <ErrorPanel error={q.error} what="dropped events" onRetry={q.reload} />
        : !q.data ? <Loading rows={3} label="Loading dropped events" />
        : q.data.data.total === 0 ? <p className="dim">No event was left out in the last 24 hours.</p>
        : (
          <div className="stack-gap" style={{ gap: 10 }}>
            <p><b>{fmtInt(q.data.data.total)}</b> events left out{q.data.data.last_drop_at && <span className="muted">, the last <Time iso={q.data.data.last_drop_at} /></span>}</p>
            <RowBars rows={q.data.data.by_kind.map((k) => ({ key: k.kind + k.reason, label: <>{kindLabel(k.kind)} <span className="muted">· {DROP_REASON[k.reason] ?? k.reason}</span></>, value: k.count, hatched: true }))} />
            <p className="cell-sub">Errors are never sampled, and crashes and monitor check-ins are never dropped.</p>
          </div>
        )}
    </Panel>
  );
}

const num = (s: string): number | null => (s.trim() === '' ? null : Number(s));

const FLOOD_FIELDS: Array<[keyof FloodCaps, string]> = [
  ['new_issues_per_hour', 'New issues per hour (project)'],
  ['alerts_per_hour', 'Alerts per hour (project)'],
  ['subject_new_issues_per_hour', 'New issues per hour (one user)'],
  ['subject_alerts_per_hour', 'Alerts per hour (one user)'],
];
const GIB = 1024 * 1024 * 1024;

/** Hours in which the flood caps held new issues or alerts back (docs/adr/0034 §1). */
function Flood({ project }: { project: string }) {
  const q = useQuery((s) => api.floodStats(project, 24, { signal: s }), [project]);
  const tripped = q.data?.data.windows.filter((w) => w.flood_alert_at) ?? [];
  return (
    <Panel title="Flood caps" hint="last 24 hours, per hour of arrival">
      {q.error ? <ErrorPanel error={q.error} what="flood caps" onRetry={q.reload} />
        : !q.data ? <Loading rows={3} label="Loading flood caps" />
        : tripped.length === 0 ? (
          <p className="dim">No cap was reached. At most {fmtInt(q.data.data.caps.new_issues_per_hour)} new issues and {fmtInt(q.data.data.caps.alerts_per_hour)} alerts per hour; {fmtInt(q.data.data.caps.subject_new_issues_per_hour)} new issues per user.</p>
        ) : (
          <div className="stack-gap" style={{ gap: 12 }}>
            {tripped.map((w) => (
              <div key={w.window_start} className="stack-gap" style={{ gap: 6 }}>
                <p>
                  <Badge tone="warn">Cap reached</Badge>{' '}
                  <b>{fmtInt(w.events_held)}</b> errors stored without opening an issue, <b>{fmtInt(w.alerts_held)}</b> alerts not sent, in the hour from <Time iso={w.window_start} mode="abs" />
                </p>
                {w.flood_alert && (
                  <p className="cell-sub">
                    {w.flood_alert.cap.replace(/_/g, ' ')} at {fmtInt(w.flood_alert.limit)}
                    {w.flood_alert.subject ? <> by user <code>{w.flood_alert.subject}</code></> : w.flood_alert.top_subject ? <>; most new issues from user <code>{w.flood_alert.top_subject}</code></> : null}
                  </p>
                )}
                {w.held_fingerprints.length > 0 && (
                  <RowBars rows={w.held_fingerprints.slice(0, 5).map((f) => ({ key: f.fingerprint, label: <Link to={`/p/${project}/events/${f.sample_event_id}`}>{f.fingerprint.slice(0, 12)}</Link>, value: f.events, hatched: true }))} />
                )}
              </div>
            ))}
            <p className="cell-sub">Held errors are kept; each joins its issue when its fingerprint comes back in an hour with room.</p>
          </div>
        )}
    </Panel>
  );
}

/** What the project's build artifacts take against the storage quota (docs/adr/0034 §3). */
function ArtifactStorage({ project }: { project: string }) {
  const q = useQuery((s) => api.ingestSettings(project, { signal: s }), [project]);
  const a = q.data?.data.artifact_storage;
  return (
    <Panel title="Artifact storage" hint="source maps, mappings and native symbols">
      {q.error ? <ErrorPanel error={q.error} what="artifact storage" onRetry={q.reload} />
        : !q.data ? <Loading rows={3} label="Loading artifact storage" />
        : !a ? <p className="dim">This server does not report artifact storage.</p>
        : (
          <div className="stack-gap" style={{ gap: 10 }}>
            <p>
              <b>{fmtBytes(a.usage.used_bytes)}</b> of {fmtBytes(a.quota_bytes)} used ({Math.round(a.used_share * 100)} %) by {fmtInt(a.usage.builds)} builds
              {a.used_share >= 0.8 && <> <Badge tone="warn">Nearly full</Badge></>}
            </p>
            {a.usage.undeduplicated_bytes > a.usage.used_bytes && (
              <p className="cell-sub">Files shared by several builds are stored once ({fmtBytes(a.usage.undeduplicated_bytes)} if every build kept its own copy).</p>
            )}
            {a.recent_evictions.length > 0 && (
              <>
                <p className="cell-sub">The oldest builds go first when an upload needs room; builds of releases with recent events go last. Their events then show "artifact missing" (evicted by quota) until the build is uploaded again.</p>
                <ul className="stack-gap" style={{ gap: 4, fontSize: 13 }}>
                  {a.recent_evictions.slice(0, 5).map((e) => (
                    <li key={e.artifact_set_id + e.evicted_at}><code>{e.artifact_set_id}</code> {e.release && <span className="muted">· {e.release}</span>} <span className="muted">· evicted <Time iso={e.evicted_at} /></span></li>
                  ))}
                </ul>
              </>
            )}
          </div>
        )}
    </Panel>
  );
}

function QuotaForm({ project, value, onSaved }: { project: string; value: IngestSettings; onSaved: () => void }) {
  const { canWrite } = useAuth();
  const s = value.settings;
  const [events, setEvents] = useState(s.max_events_per_minute?.toString() ?? '');
  const [errors, setErrors] = useState(s.max_errors_per_minute?.toString() ?? '');
  const [rates, setRates] = useState<Record<string, string>>(() => Object.fromEntries(value.samplable_kinds.map((k) => [k, s.sample_rates?.[k] !== undefined ? String(Math.round(s.sample_rates[k]! * 100)) : '100'])));
  const [limits, setLimits] = useState<Record<string, string>>(() => Object.fromEntries(value.limitable_kinds.map((k) => [k, s.max_per_kind_per_minute?.[k]?.toString() ?? ''])));
  const [flood, setFlood] = useState<Record<string, string>>(() => Object.fromEntries(FLOOD_FIELDS.map(([k]) => [k, s.flood?.[k]?.toString() ?? ''])));
  const [quotaGib, setQuotaGib] = useState(s.artifact_storage?.quota_bytes ? String(+(s.artifact_storage.quota_bytes / GIB).toFixed(2)) : '');
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);

  async function save(e: FormEvent) {
    e.preventDefault();
    const body: IngestSettingsValue = {};
    const ev = num(events), er = num(errors);
    if (ev !== null) body.max_events_per_minute = ev;
    if (er !== null) body.max_errors_per_minute = er;
    const per: Record<string, number> = {};
    for (const [k, v] of Object.entries(limits)) if (num(v) !== null) per[k] = num(v)!;
    if (Object.keys(per).length) body.max_per_kind_per_minute = per;
    const sr: Record<string, number> = {};
    for (const [k, v] of Object.entries(rates)) { const n = num(v); if (n !== null && n < 100) sr[k] = n / 100; }
    if (Object.keys(sr).length) body.sample_rates = sr;
    const caps: Partial<FloodCaps> = {};
    for (const [k] of FLOOD_FIELDS) { const n = num(flood[k] ?? ''); if (n !== null) caps[k] = n; }
    if (Object.keys(caps).length) body.flood = caps;
    const gib = num(quotaGib);
    const storage = { ...(s.artifact_storage ?? {}) };
    if (gib !== null) storage.quota_bytes = Math.round(gib * GIB);
    else delete storage.quota_bytes;
    if (Object.keys(storage).length) body.artifact_storage = storage;
    // The event budget is set on the Noise and budget page: saving the limits here must not switch it off.
    if (s.event_budget) body.event_budget = s.event_budget;
    setBusy(true);
    setMsg(null);
    try {
      await api.putIngestSettings(project, body);
      setMsg({ ok: true, text: `Saved. It applies on every server within ${value.applies_within_seconds} seconds.` });
      onSaved();
    } catch (err) {
      const a = err instanceof ApiError ? err : null;
      setMsg({ ok: false, text: a?.status === 403 ? `You cannot change the limits: ${a.message}.` : `Not saved: ${a?.message ?? 'unexpected error'}.` });
    } finally {
      setBusy(false);
    }
  }

  const disabled = !canWrite || busy;
  return (
    <form onSubmit={(e) => void save(e)} className="stack-gap" style={{ gap: 14 }}>
      {!canWrite && <p className="dim">Your role can see these settings but not change them.</p>}
      <div className="form-grid">
        <label className="field"><span>Errors per minute at most</span><input className="input" type="number" min={1} value={errors} onChange={(e) => setErrors(e.target.value)} placeholder="no limit" disabled={disabled} /></label>
        <label className="field"><span>Other events per minute at most</span><input className="input" type="number" min={0} value={events} onChange={(e) => setEvents(e.target.value)} placeholder="no limit" disabled={disabled} /></label>
      </div>
      <fieldset className="choice" style={{ display: 'block' }}>
        <legend>Keep this share of each kind (sampling; whole sessions are kept or left out together)</legend>
        <div className="form-grid">
          {value.samplable_kinds.map((k) => (
            <label key={k} className="field"><span>{kindLabel(k)} %</span><input className="input" type="number" min={0} max={100} value={rates[k] ?? '100'} onChange={(e) => setRates({ ...rates, [k]: e.target.value })} disabled={disabled} /></label>
          ))}
        </div>
      </fieldset>
      <fieldset className="choice" style={{ display: 'block' }}>
        <legend>Own limit per minute for a kind (instead of the shared one)</legend>
        <div className="form-grid">
          {value.limitable_kinds.map((k) => (
            <label key={k} className="field"><span>{kindLabel(k)}</span><input className="input" type="number" min={0} value={limits[k] ?? ''} onChange={(e) => setLimits({ ...limits, [k]: e.target.value })} placeholder="shared limit" disabled={disabled} /></label>
          ))}
        </div>
      </fieldset>
      <fieldset className="choice" style={{ display: 'block' }}>
        <legend>Flood caps: past these, errors are still stored but open no new issue and send no alert until the next hour</legend>
        <div className="form-grid">
          {FLOOD_FIELDS.map(([k, label]) => (
            <label key={k} className="field"><span>{label}</span><input className="input" type="number" min={1} value={flood[k] ?? ''} onChange={(e) => setFlood({ ...flood, [k]: e.target.value })} placeholder={`default ${value.flood_defaults?.[k] ?? ''}`} disabled={disabled} /></label>
          ))}
        </div>
      </fieldset>
      <div className="form-grid">
        <label className="field"><span>Artifact storage quota (GiB)</span><input className="input" type="number" min={0.001} step="any" value={quotaGib} onChange={(e) => setQuotaGib(e.target.value)} placeholder={`default ${value.artifact_quota ? +(value.artifact_quota.quota_bytes / GIB).toFixed(0) : 20}`} disabled={disabled} /></label>
      </div>
      <div className="actions">
        <button type="submit" className="btn btn-primary" disabled={disabled}>{busy ? 'Saving…' : 'Save limits'}</button>
        <span className="muted" style={{ fontSize: 12.5 }}>The whole server also accepts at most {fmtInt(value.server.events_per_second)} events per second per project (bursts up to {fmtInt(value.server.burst)}).</span>
      </div>
      {msg && <p className={msg.ok ? 'toast' : 'form-error'} role={msg.ok ? 'status' : 'alert'}>{msg.text}</p>}
    </form>
  );
}

function Quotas({ project }: { project: string }) {
  const q = useQuery((s) => api.ingestSettings(project, { signal: s }), [project]);
  const [key, setKey] = useState(0);
  useEffect(() => setKey((k) => k + 1), [q.data]);
  return (
    <Panel title="Limits and sampling" hint={q.data?.data.unlimited ? 'nothing is limited now' : 'what the server keeps'}>
      {q.error ? <ErrorPanel error={q.error} what="settings" onRetry={q.reload} />
        : !q.data ? <Loading rows={4} label="Loading settings" />
        : <QuotaForm key={key} project={project} value={q.data.data} onSaved={q.reload} />}
    </Panel>
  );
}

export function IntakePage() {
  const project = useProject();
  return (
    <>
      <header className="page-head">
        <div>
          <h1>Data intake</h1>
          <p className="sub">Is everything the apps send arriving, readable and processed — and what is left out on purpose.</p>
        </div>
      </header>
      <HealthCheck project={project} />
      <LiveMonitoringPanel project={project} />
      <div className="grid-2">
        <Quotas project={project} />
        <Drops project={project} />
      </div>
      <div className="grid-2">
        <Flood project={project} />
        <ArtifactStorage project={project} />
      </div>
    </>
  );
}
