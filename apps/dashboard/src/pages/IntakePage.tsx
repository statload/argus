import { useEffect, useState, type FormEvent } from 'react';
import { ApiError, api, type DiagnosisCheck, type IngestSettings, type IngestSettingsValue } from '../api';
import { useAuth } from '../auth';
import { useProject } from '../components/Shell';
import { Badge, Disclosure, ErrorPanel, JsonTree, Loading, Notices, Panel, RowBars, Time } from '../components/ui';
import { fmtInt } from '../lib/format';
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

function QuotaForm({ project, value, onSaved }: { project: string; value: IngestSettings; onSaved: () => void }) {
  const { canWrite } = useAuth();
  const s = value.settings;
  const [events, setEvents] = useState(s.max_events_per_minute?.toString() ?? '');
  const [errors, setErrors] = useState(s.max_errors_per_minute?.toString() ?? '');
  const [rates, setRates] = useState<Record<string, string>>(() => Object.fromEntries(value.samplable_kinds.map((k) => [k, s.sample_rates?.[k] !== undefined ? String(Math.round(s.sample_rates[k]! * 100)) : '100'])));
  const [limits, setLimits] = useState<Record<string, string>>(() => Object.fromEntries(value.limitable_kinds.map((k) => [k, s.max_per_kind_per_minute?.[k]?.toString() ?? ''])));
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
      <div className="grid-2">
        <Quotas project={project} />
        <Drops project={project} />
      </div>
    </>
  );
}
