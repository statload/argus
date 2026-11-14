// The noise and budget controls (docs/adr/0041): mute / snooze and sampling of one issue (mounted on the issue
// page), digest / quiet hours per alert rule (Alerts page), the project event budget and the triage model and
// cap ("Noise and budget" page). Every change says what it replaced and offers Undo (the server's `undo`);
// every control lists its history. Viewers see the state, never a form.

import { useEffect, useRef, useState, type FormEvent, type ReactNode } from 'react';
import { api } from '../api';
import { ApiError } from '../api/client';
import {
  noiseApi, type BudgetPeriod, type Delivery, type HistoryRow, type MuteBody, type TriageSettingsValue, type Undo,
} from '../api/noise';
import type { AlertRule, Json } from '../api/types';
import { useAuth } from '../auth';
import { fmtInt, percent } from '../lib/format';
import {
  DIGEST_CHOICES, MUTE_DURATIONS, TRIAGE_ONCE, actorLabel, budgetText, classText, deliveryText, historyText, localTimezone, samplingText, stageText,
  usd, usdAmount, valueText, type ControlKind,
} from '../lib/noise';
import { useQuery } from '../lib/useQuery';
import { Badge, Disclosure, ErrorPanel, FormField, Loading, Notices, Panel, Time } from './ui';

// ---- shared: the result of a change, with Undo ------------------------------------------------

export interface Done {
  /** "Muted." / "Saved." */
  text: string;
  kind: ControlKind;
  previous: Json | null | undefined;
  undo: Undo | null | undefined;
}

let serial = 0;
/** The last change of a control; every change gets a new note (its own Undo), even with the same values. */
function useDone(): [(Done & { serial: number }) | null, (d: Done | null) => void] {
  const [done, set] = useState<(Done & { serial: number }) | null>(null);
  return [done, (d) => set(d ? { ...d, serial: ++serial } : null)];
}

/** A write's error as one plain sentence. */
export function writeError(e: unknown, what: string): string {
  const err = e instanceof ApiError ? e : null;
  if (!err) return `${what} failed: unexpected error.`;
  if (err.status === 403) return `You cannot change this: ${err.message}.`;
  if (err.code === 'unknown_model_price') return 'This model has no price on the server, so Argus could not keep to the monthly cap. Pick a model from the list.';
  if (err.code === 'triage_not_configured') return 'Triage cannot be switched on: the server has no model provider key. Ask whoever runs the server to add it.';
  if (err.status === 0) return `${what} failed: the server could not be reached. Try again.`;
  return `${what} failed: ${err.message}`;
}

/** "Saved. Before: …" with an Undo that restores the previous value in one call. */
export function ChangeNote({ project, done, onUndone }: { project: string; done: Done; onUndone: () => void }) {
  const [state, setState] = useState<'idle' | 'busy' | 'undone'>('idle');
  const [error, setError] = useState<string | null>(null);
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => { ref.current?.focus(); }, []);
  const before = valueText(done.kind, done.previous ?? null);

  async function undo() {
    if (!done.undo) return;
    setState('busy');
    setError(null);
    try {
      await noiseApi.applyUndo(project, done.undo);
      setState('undone');
      onUndone();
    } catch (e) {
      setError(writeError(e, 'Undo'));
      setState('idle');
    }
  }

  return (
    <div className="noise-done" role="status" tabIndex={-1} ref={ref}>
      {state === 'undone'
        ? <p className="toast">Undone. Back to the value before: {before}</p>
        : (
          <>
            <p className="toast">{done.text} Before: {before}</p>
            {done.undo && <button type="button" className="btn" disabled={state === 'busy'} onClick={() => void undo()}>{state === 'busy' ? 'Undoing…' : 'Undo'}</button>}
          </>
        )}
      {error && <p className="form-error" role="alert">{error}</p>}
    </div>
  );
}

/** The newest changes of one control, newest first. */
export function History({ kind, rows, empty = 'No change yet.' }: { kind: ControlKind; rows: HistoryRow[] | undefined; empty?: string }) {
  const list = rows ?? [];
  return (
    <Disclosure title="History of changes" hint={list.length ? `${fmtInt(list.length)} newest` : 'none yet'}>
      {list.length === 0 ? <p className="muted">{empty}</p> : (
        <ol className="noise-history">
          {list.map((r, i) => (
            <li key={`${r.at}-${i}`} data-cause={r.cause}>
              <Time iso={r.at} />
              <div>
                <p>{historyText(kind, r)}</p>
                <p className="muted">Before: {valueText(kind, r.previous)}{r.note ? ` · ${r.note}` : ''}</p>
              </div>
            </li>
          ))}
        </ol>
      )}
    </Disclosure>
  );
}

function ReadOnly({ children }: { children: ReactNode }) {
  return <p className="muted" style={{ fontSize: 12.5 }}>{children}</p>;
}

const num = (s: string): number | null => {
  const t = s.trim();
  if (t === '') return null;
  const n = Number(t);
  return Number.isFinite(n) ? n : null;
};

// ---- issue: mute / snooze ----------------------------------------------------------------------

function MuteControl({ project, issueId }: { project: string; issueId: string }) {
  const { canWrite } = useAuth();
  const q = useQuery((signal) => noiseApi.getMute(project, issueId, { signal }), [project, issueId]);
  const [open, setOpen] = useState(false);
  const [useDate, setUseDate] = useState(true);
  const [duration, setDuration] = useState('7d');
  const [date, setDate] = useState('');
  const [untilRegression, setUntilRegression] = useState(true);
  const [usePeople, setUsePeople] = useState(false);
  const [people, setPeople] = useState('10');
  const [reason, setReason] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useDone();

  async function save(e: FormEvent) {
    e.preventDefault();
    setError(null);
    let until: string | null = null;
    if (useDate) {
      if (duration === 'date') {
        const t = Date.parse(date);
        if (Number.isNaN(t)) { setError('Pick the date and time the mute ends.'); return; }
        if (t <= Date.now()) { setError('The end date must be in the future.'); return; }
        until = new Date(t).toISOString();
      } else {
        until = new Date(Date.now() + (MUTE_DURATIONS.find((d) => d.value === duration)?.ms ?? 0)).toISOString();
      }
    }
    const more = usePeople ? num(people) : null;
    if (usePeople && (more === null || !Number.isInteger(more) || more < 1)) { setError('Say how many more people: a whole number, 1 or more.'); return; }
    if (!useDate && !untilRegression && !usePeople) { setError('Choose when the mute ends: a mute always has an end, so a real problem is never hidden forever.'); return; }
    const body: MuteBody = { until, until_regression: untilRegression, until_more_people: more, reason: reason.trim() || null };
    setBusy(true);
    try {
      const res = await noiseApi.putMute(project, issueId, body);
      setDone({ text: 'Muted.', kind: 'mute', previous: res.data.previous as Json | null, undo: res.data.undo });
      setOpen(false);
      q.reload();
    } catch (err) {
      setError(writeError(err, 'Muting'));
    } finally {
      setBusy(false);
    }
  }

  async function unmute() {
    setBusy(true);
    setError(null);
    try {
      const res = await noiseApi.deleteMute(project, issueId);
      setDone({ text: 'Unmuted: alerts are sent again.', kind: 'mute', previous: res.data.previous as Json | null, undo: res.data.undo });
      q.reload();
    } catch (err) {
      setError(writeError(err, 'Unmuting'));
    } finally {
      setBusy(false);
    }
  }

  if (q.error) return <ErrorPanel error={q.error} what="mute setting" onRetry={q.reload} />;
  if (!q.data) return <Loading rows={2} label="Loading the mute setting" />;
  const m = q.data.data.mute;

  return (
    <div className="noise-control" data-control="mute">
      <h3>Alerts for this issue</h3>
      {m ? (
        <div className="stack-gap" style={{ gap: 4 }}>
          <p><Badge tone="warn">Muted</Badge> <span>{m.lifts_when}</span></p>
          <p className="muted">Muted by {actorLabel(m.muted_by)} <Time iso={m.muted_at} />{m.reason ? <> · Why: <span className="break">{m.reason}</span></> : null}</p>
        </div>
      ) : <p><Badge tone="good" plain>Not muted</Badge> <span className="dim">Alerts are sent as the alert rules say.</span></p>}
      <p className="dim" style={{ fontSize: 13 }}>Muting only stops alert messages. Every event is still stored and still counts for release health, priority and people affected.</p>
      {done && <ChangeNote key={done.serial} project={project} done={done} onUndone={q.reload} />}
      {canWrite ? (
        <div className="actions">
          <button type="button" className="btn" aria-expanded={open} onClick={() => setOpen((v) => !v)}>{m ? 'Change the mute…' : 'Mute alerts…'}</button>
          {m && <button type="button" className="btn" disabled={busy} onClick={() => void unmute()}>{busy ? 'Unmuting…' : 'Unmute'}</button>}
        </div>
      ) : <ReadOnly>Your role can see this setting but not change it.</ReadOnly>}
      {open && canWrite && (
        <form noValidate className="panel noise-form" onSubmit={(e) => void save(e)} aria-label="Mute alerts for this issue">
          <fieldset>
            <legend>End the mute at the first of</legend>
            <label className="check"><input type="checkbox" checked={useDate} onChange={(e) => setUseDate(e.target.checked)} /> A time</label>
            {useDate && (
              <div className="inline-form" style={{ paddingLeft: 24 }}>
                <label className="field"><span className="sr-only">How long</span>
                  <select aria-label="How long" value={duration} onChange={(e) => setDuration(e.target.value)}>
                    {MUTE_DURATIONS.map((d) => <option key={d.value} value={d.value}>{d.label}</option>)}
                    <option value="date">until a date…</option>
                  </select>
                </label>
                {duration === 'date' && <label className="field"><span>Ends on</span><input className="input" type="datetime-local" value={date} onChange={(e) => setDate(e.target.value)} /></label>}
              </div>
            )}
            <label className="check"><input type="checkbox" checked={untilRegression} onChange={(e) => setUntilRegression(e.target.checked)} /> When it comes back after being resolved</label>
            <label className="check"><input type="checkbox" checked={usePeople} onChange={(e) => setUsePeople(e.target.checked)} /> When more people are affected</label>
            {usePeople && (
              <div style={{ paddingLeft: 24 }}>
                <FormField label="How many more people" hint="Counted from the people affected when you mute.">
                  <input className="input" type="number" min={1} max={10_000_000} step={1} value={people} onChange={(e) => setPeople(e.target.value)} />
                </FormField>
              </div>
            )}
          </fieldset>
          <FormField label="Why (optional)" hint="Up to 200 characters. Do not write customer names: personal data is removed.">
            <input className="input" maxLength={200} value={reason} onChange={(e) => setReason(e.target.value)} placeholder="Known, fix ships Friday" />
          </FormField>
          <div className="actions">
            <button type="submit" className="btn btn-primary" disabled={busy}>{busy ? 'Muting…' : 'Mute alerts'}</button>
            <button type="button" className="btn" onClick={() => setOpen(false)}>Cancel</button>
          </div>
        </form>
      )}
      {error && <p className="form-error" role="alert">{error}</p>}
      <History kind="mute" rows={q.data.data.history} />
    </div>
  );
}

// ---- issue: sampling ---------------------------------------------------------------------------

function SamplingControl({ project, issueId }: { project: string; issueId: string }) {
  const { canWrite } = useAuth();
  const q = useQuery((signal) => noiseApi.getSampling(project, issueId, { signal }), [project, issueId]);
  const [keep, setKeep] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useDone();

  if (q.error) return <ErrorPanel error={q.error} what="sampling setting" onRetry={q.reload} />;
  if (!q.data) return <Loading rows={2} label="Loading the sampling setting" />;
  const d = q.data.data;
  const value = keep ?? String(d.sampling?.keep_per_hour ?? 100);
  const hours = d.counts.hours.filter((h) => h.sampled > 0 || h.kept > 0).slice(0, 6);

  async function save(e: FormEvent) {
    e.preventDefault();
    const n = num(value);
    if (n === null || !Number.isInteger(n) || n < 1 || n > 100_000) { setError('Keep between 1 and 100,000 events an hour.'); return; }
    setBusy(true);
    setError(null);
    try {
      const res = await noiseApi.putSampling(project, issueId, n);
      setDone({ text: `Saved: the first ${fmtInt(n)} events of each hour are kept whole.`, kind: 'sampling', previous: res.data.previous as Json | null, undo: res.data.undo });
      setKeep(null);
      q.reload();
    } catch (err) {
      setError(writeError(err, 'Saving'));
    } finally {
      setBusy(false);
    }
  }
  async function off() {
    setBusy(true);
    setError(null);
    try {
      const res = await noiseApi.deleteSampling(project, issueId);
      setDone({ text: 'Sampling off: every event is kept whole again.', kind: 'sampling', previous: res.data.previous as Json | null, undo: res.data.undo });
      q.reload();
    } catch (err) {
      setError(writeError(err, 'Turning sampling off'));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="noise-control" data-control="sampling">
      <h3>Stored events of this issue</h3>
      <p>{d.sampling ? <Badge tone="info">Sampled</Badge> : <Badge tone="good" plain>All kept</Badge>} <span>{samplingText(d.sampling)}</span></p>
      {d.sampling && <p className="muted">Set by {actorLabel(d.sampling.set_by)} <Time iso={d.sampling.set_at} /></p>}
      <p className="dim" style={{ fontSize: 13 }}>
        People counts stay exact: an event that is only counted still records its time, release and person. The event that opens the issue or brings it back, and app crashes, are always kept whole.
      </p>
      <p data-testid="sampled-count">
        {d.counts.sampled_events > 0
          ? <><b>{fmtInt(d.counts.sampled_events)}</b> {d.counts.sampled_events === 1 ? 'event was' : 'events were'} only counted, not kept whole.</>
          : <span className="muted">No event of this issue was left without its details.</span>}
      </p>
      {hours.length > 0 && (
        <div className="table-wrap">
          <table className="data">
            <caption className="sr-only">Events per hour, kept whole and only counted</caption>
            <thead><tr><th>Hour</th><th className="num">Kept whole</th><th className="num">Only counted</th><th className="num">People among them</th></tr></thead>
            <tbody>
              {hours.map((h) => (
                <tr key={h.hour}><td><Time iso={h.hour} mode="abs" /></td><td className="num">{fmtInt(h.kept)}</td><td className="num">{fmtInt(h.sampled)}</td><td className="num">{fmtInt(h.people_sampled)}</td></tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {done && <ChangeNote key={done.serial} project={project} done={done} onUndone={q.reload} />}
      {canWrite ? (
        <form noValidate className="inline-form" onSubmit={(e) => void save(e)} aria-label="Sampling of this issue">
          <FormField label="Keep whole, per hour">
            <input className="input" type="number" min={1} max={100_000} step={1} value={value} onChange={(e) => setKeep(e.target.value)} style={{ maxWidth: 140 }} />
          </FormField>
          <button type="submit" className="btn btn-primary" disabled={busy}>{busy ? 'Saving…' : d.sampling ? 'Save' : 'Start sampling'}</button>
          {d.sampling && <button type="button" className="btn" disabled={busy} onClick={() => void off()}>Keep every event</button>}
        </form>
      ) : <ReadOnly>Your role can see this setting but not change it.</ReadOnly>}
      {error && <p className="form-error" role="alert">{error}</p>}
      <History kind="sampling" rows={d.history} />
    </div>
  );
}

// ---- issue: the triage runs (one automatic run per issue) ---------------------------------------

function TriageRunsLine({ project, issueId }: { project: string; issueId: string }) {
  const q = useQuery((signal) => noiseApi.issueTriageRuns(project, issueId, { signal }), [project, issueId]);
  if (!q.data) return null; // the triage panel of the investigation shows its own errors
  const d = q.data.data;
  const manual = (d.runs ?? []).filter((r) => r.run_kind === 'manual').length;
  if (d.automatic_run === undefined && manual === 0) return null; // an older server: nothing to say
  return (
    <p className="dim" style={{ fontSize: 13 }} data-testid="triage-runs">
      {d.automatic_run
        ? <>Automatic triage ran once for this issue <Time iso={d.automatic_run.at} />; it will not run on its own again, even if the issue comes back.</>
        : 'Automatic triage has not run for this issue.'}
      {manual > 0 && <> {fmtInt(manual)} manual {manual === 1 ? 're-run' : 're-runs'} started by hand.</>}
    </p>
  );
}

/** Mute and sampling of one issue: the one-line mount on the issue page. */
export function IssueNoise({ project, issueId }: { project: string; issueId: string }) {
  return (
    <Panel title="Noise controls" hint="pause alerts, store fewer copies" className="noise-issue">
      <div className="noise-pair">
        <MuteControl project={project} issueId={issueId} />
        <SamplingControl project={project} issueId={issueId} />
      </div>
      <TriageRunsLine project={project} issueId={issueId} />
    </Panel>
  );
}

// ---- issue list: the muted filter and badge -----------------------------------------------------

export type MutedChoice = 'exclude' | 'include' | 'only';
/** The list's `muted` URL value: muted issues leave the default list (docs/adr/0041). */
export const mutedChoice = (raw: string | null): MutedChoice => (raw === 'include' || raw === 'only' ? raw : 'exclude');

/** "Muted issues: hidden / shown / only", and how many are hidden. Mounted in the issue list toolbar. */
export function MutedFilter({ project, value, onChange }: { project: string; value: MutedChoice; onChange: (v: MutedChoice) => void }) {
  const q = useQuery((signal) => listMuted(project, signal), [project]);
  const count = q.data ?? 0;
  return (
    <div className="field">
      <label className="field">
        <span>Muted issues</span>
        <select value={value} onChange={(e) => onChange(e.target.value as MutedChoice)}>
          <option value="exclude">Hidden</option>
          <option value="include">Shown with the others</option>
          <option value="only">Only muted</option>
        </select>
      </label>
      {value === 'exclude' && count > 0 && <small data-testid="muted-hidden">{fmtInt(count)}{count >= 50 ? '+' : ''} hidden: their alerts are paused</small>}
    </div>
  );
}

async function listMuted(project: string, signal: AbortSignal): Promise<number> {
  const res = await api.listIssues(project, { muted: 'only', limit: 50 }, { signal });
  return res.data.length;
}

export function MuteBadge({ mute }: { mute: { lifts_when?: string } | null | undefined }) {
  if (!mute) return null;
  return <Badge tone="warn" plain title={mute.lifts_when}>Muted</Badge>;
}

// ---- alert rules: digest / quiet hours -----------------------------------------------------------

type RuleWithDelivery = AlertRule & { delivery?: Delivery | null };

/** The form's values for a delivery setting (quiet hours default to 22:00–08:00 in the viewer's zone). */
function draftOf(d: Delivery) {
  return {
    digest: d.digest_minutes ? String(d.digest_minutes) : '', quiet: !!d.quiet_hours,
    start: d.quiet_hours?.start ?? '22:00', end: d.quiet_hours?.end ?? '08:00', tz: d.quiet_hours?.timezone ?? localTimezone(), urgent: d.quiet_hours?.urgent_bypass ?? true,
  };
}

function DeliveryEditor({ project, rule, onClose, onSaved }: { project: string; rule: RuleWithDelivery; onClose: () => void; onSaved: () => void }) {
  const { canWrite } = useAuth();
  const q = useQuery((signal) => noiseApi.getDelivery(project, rule.id, { signal }), [project, rule.id]);
  const [draft, setDraft] = useState<ReturnType<typeof draftOf> | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useDone();

  useEffect(() => {
    if (!q.data || draft) return;
    setDraft(draftOf(q.data.data.delivery));
  }, [q.data, draft]);

  async function save(e: FormEvent) {
    e.preventDefault();
    if (!draft) return;
    if (draft.quiet && draft.start === draft.end) { setError('The quiet time must start and end at different times.'); return; }
    const body: Delivery = {
      digest_minutes: draft.digest ? Number(draft.digest) : null,
      quiet_hours: draft.quiet ? { start: draft.start, end: draft.end, timezone: draft.tz.trim() || 'UTC', urgent_bypass: draft.urgent } : null,
    };
    setBusy(true);
    setError(null);
    try {
      const res = await noiseApi.putDelivery(project, rule.id, body);
      setDone({ text: `Saved: ${deliveryText(res.data.delivery)}`, kind: 'delivery', previous: res.data.previous as unknown as Json, undo: res.data.undo });
      q.reload();
      onSaved();
    } catch (err) {
      setError(writeError(err, 'Saving'));
    } finally {
      setBusy(false);
    }
  }

  const digestKnown = draft && (draft.digest === '' || DIGEST_CHOICES.some((c) => String(c.value) === draft.digest));
  return (
    <section className="panel" aria-label={`When ${rule.name} sends`}>
      <div className="panel-head">
        <h3>When “{rule.name}” sends</h3>
        <button type="button" className="btn btn-quiet" onClick={onClose}>Close</button>
      </div>
      <div className="panel-body stack-gap">
        {q.error ? <ErrorPanel error={q.error} what="delivery setting" onRetry={q.reload} />
          : !q.data || !draft ? <Loading rows={3} label="Loading the delivery setting" />
          : (
            <>
              <p>{deliveryText(q.data.data.delivery)}</p>
              {q.data.data.held.count > 0 && (
                <p data-testid="held"><Badge tone="info">{fmtInt(q.data.data.held.count)} waiting</Badge> {q.data.data.held.count === 1 ? 'alert is' : 'alerts are'} held and go out as one message <Time iso={q.data.data.held.next_send_at} />.</p>
              )}
              {done && <ChangeNote key={done.serial} project={project} done={done} onUndone={() => { setDraft(draftOf((done.previous as unknown as Delivery | null) ?? { digest_minutes: null, quiet_hours: null })); q.reload(); onSaved(); }} />}
              {canWrite ? (
                <form noValidate className="noise-form" onSubmit={(e) => void save(e)} aria-label={`Delivery of ${rule.name}`}>
                  <FormField label="Collect alerts" hint="Alerts of this rule are held and sent together, with a count per kind and the first 20 issues.">
                    <select value={draft.digest} onChange={(e) => setDraft({ ...draft, digest: e.target.value })}>
                      {DIGEST_CHOICES.map((c) => <option key={String(c.value)} value={c.value === null ? '' : String(c.value)}>{c.label}</option>)}
                      {!digestKnown && <option value={draft.digest}>One message every {draft.digest} minutes</option>}
                    </select>
                  </FormField>
                  <label className="check"><input type="checkbox" checked={draft.quiet} onChange={(e) => setDraft({ ...draft, quiet: e.target.checked })} /> Quiet hours: send nothing at night</label>
                  {draft.quiet && (
                    <div className="form-grid">
                      <FormField label="Quiet from"><input className="input" type="time" value={draft.start} onChange={(e) => setDraft({ ...draft, start: e.target.value })} required /></FormField>
                      <FormField label="Until"><input className="input" type="time" value={draft.end} onChange={(e) => setDraft({ ...draft, end: e.target.value })} required /></FormField>
                      <FormField label="Time zone" hint="Like Europe/Istanbul or UTC"><input className="input mono" value={draft.tz} onChange={(e) => setDraft({ ...draft, tz: e.target.value })} maxLength={64} /></FormField>
                      <label className="check wide"><input type="checkbox" checked={draft.urgent} onChange={(e) => setDraft({ ...draft, urgent: e.target.checked })} /> Urgent issues still go out at once</label>
                    </div>
                  )}
                  <p className="muted" style={{ fontSize: 12.5 }}>Test messages, flood warnings, recovery messages and “monitoring not proven” alarms are never held.</p>
                  <div className="actions">
                    <button type="submit" className="btn btn-primary" disabled={busy}>{busy ? 'Saving…' : 'Save'}</button>
                  </div>
                </form>
              ) : <ReadOnly>Your role can see this setting but not change it.</ReadOnly>}
              {error && <p className="form-error" role="alert">{error}</p>}
              <History kind="delivery" rows={q.data.data.history} />
            </>
          )}
      </div>
    </section>
  );
}

/** One line in the rule's row of the Alerts page: when its messages go out. */
export function DeliveryLine({ rule }: { rule: AlertRule }) {
  const d = (rule as RuleWithDelivery).delivery;
  if (d === undefined) return null; // an older server: nothing to say
  return <div className="cell-sub" data-delivery={d && (d.digest_minutes || d.quiet_hours) ? 'held' : 'now'}>{deliveryText(d)}</div>;
}

/** The row's button that opens the delivery setting below the table. */
export function DeliveryToggle({ rule, open, onToggle }: { rule: AlertRule; open: boolean; onToggle: () => void }) {
  return <button type="button" className="btn" aria-expanded={open} aria-label={`When ${rule.name} sends`} onClick={onToggle}>When to send</button>;
}

/** Digest and quiet hours of the rule opened with `DeliveryToggle`; nothing while none is open. */
export function RuleDeliveryEditor({ project, rule, onClose, onSaved }: { project: string; rule: AlertRule | null; onClose: () => void; onSaved: () => void }) {
  if (!rule) return null;
  return <DeliveryEditor key={rule.id} project={project} rule={rule} onClose={onClose} onSaved={onSaved} />;
}

// ---- project: event budget ---------------------------------------------------------------------

/** Used share against the budget, with the 80 % and 100 % marks the budget acts on. */
export function BudgetMeter({ used, max, label }: { used: number; max: number; label: string }) {
  const share = max > 0 ? used / max : 0;
  const tone = share >= 1 ? 'bad' : share >= 0.8 ? 'warn' : 'good';
  return (
    <div className="noise-meter" role="img" aria-label={`${label}: ${fmtInt(used)} of ${fmtInt(max)} (${percent(used, max)})`}>
      <span className={`fill ${tone}`} style={{ width: `${Math.min(100, share * 100)}%` }} />
      <i className="mark" style={{ left: '80%' }} aria-hidden="true" />
    </div>
  );
}

export function EventBudgetPanel({ project, onChanged }: { project: string; /** After a change or an undo (the view reloads). */ onChanged?: () => void }) {
  const { canWrite } = useAuth();
  const q = useQuery((signal) => noiseApi.getBudget(project, { signal }), [project]);
  const [period, setPeriod] = useState<BudgetPeriod | null>(null);
  const [max, setMax] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useDone();

  if (q.error) return <Panel title="Event budget"><ErrorPanel error={q.error} what="event budget" onRetry={q.reload} /></Panel>;
  if (!q.data) return <Panel title="Event budget"><Loading rows={3} label="Loading the event budget" /></Panel>;
  const d = q.data.data;
  const p = period ?? ((d.budget?.period as BudgetPeriod | undefined) ?? 'day');
  const m = max ?? (d.budget ? String(d.budget.max_events) : '');

  async function put(body: { period: BudgetPeriod; max_events: number } | null, text: string) {
    setBusy(true);
    setError(null);
    try {
      const res = await noiseApi.putBudget(project, body);
      setDone({ text, kind: 'budget', previous: res.data.previous as unknown as Json, undo: res.data.undo });
      setPeriod(null);
      setMax(null);
      q.reload();
      onChanged?.();
    } catch (err) {
      setError(writeError(err, 'Saving'));
    } finally {
      setBusy(false);
    }
  }
  function save(e: FormEvent) {
    e.preventDefault();
    const n = num(m);
    if (n === null || !Number.isInteger(n) || n < 1) { setError('Give the budget as a whole number of events, 1 or more.'); return; }
    void put({ period: p, max_events: n }, `Saved: ${budgetText({ period: p, max_events: n })}`);
  }

  return (
    <Panel title="Event budget" hint={d.budget ? `per ${d.budget.period === 'month' ? 'calendar month' : 'day'}, UTC` : 'off'}>
      <div className="stack-gap" data-control="budget">
        <p>{budgetText(d.budget)}</p>
        {d.budget && d.usage && (
          <>
            <div>
              <p style={{ fontSize: 13 }}><b>{fmtInt(d.usage.events)}</b> of {fmtInt(d.budget.max_events)} events stored this {d.budget.period === 'month' ? 'month' : 'day'} ({percent(d.usage.events, d.budget.max_events)}), until <Time iso={d.usage.period_end} mode="abs" /></p>
              <BudgetMeter used={d.usage.events} max={d.budget.max_events} label="Events stored against the budget" />
            </div>
            <p data-stage={d.usage.stage}><Badge tone={d.usage.stage === 'normal' ? 'good' : d.usage.stage === 'shedding_low' ? 'warn' : 'bad'}>{d.usage.stage === 'normal' ? 'Within budget' : d.usage.stage === 'shedding_low' ? 'Saving' : 'Budget used up'}</Badge> {stageText(d.usage.stage)}</p>
          </>
        )}
        {d.dropped_in_period > 0 && <p data-testid="budget-dropped"><b>{fmtInt(d.dropped_in_period)}</b> events were not stored in this period because of the budget. Each one is counted on Data intake.</p>}
        <div>
          <h3 style={{ fontSize: 13.5 }}>What is kept when the budget fills up</h3>
          <ul className="noise-classes">{d.classes.map((c) => <li key={c.class} data-class={c.class} data-kept={c.dropped_from === null ? 'always' : 'no'}>{classText(c)}</li>)}</ul>
        </div>
        {done && <ChangeNote key={done.serial} project={project} done={done} onUndone={() => { q.reload(); onChanged?.(); }} />}
        {canWrite ? (
          <form noValidate className="inline-form" onSubmit={save} aria-label="Event budget">
            <FormField label="Period"><select value={p} onChange={(e) => setPeriod(e.target.value as BudgetPeriod)}><option value="day">Per day</option><option value="month">Per month</option></select></FormField>
            <FormField label="At most, events"><input className="input" type="number" min={1} step={1} value={m} onChange={(e) => setMax(e.target.value)} style={{ maxWidth: 170 }} /></FormField>
            <button type="submit" className="btn btn-primary" disabled={busy}>{busy ? 'Saving…' : d.budget ? 'Save' : 'Set the budget'}</button>
            {d.budget && <button type="button" className="btn" disabled={busy} onClick={() => void put(null, 'The event budget is off.')}>Turn the budget off</button>}
          </form>
        ) : <ReadOnly>Your role can see the budget but not change it.</ReadOnly>}
        {error && <p className="form-error" role="alert">{error}</p>}
        <History kind="budget" rows={d.history} />
        <Notices warnings={q.data.warnings} title="About the budget" />
      </div>
    </Panel>
  );
}

// ---- project: triage model and monthly cap -----------------------------------------------------

function modelLabel(id: string, prices: Record<string, { input_per_mtok?: number; output_per_mtok?: number } | undefined> | undefined): string {
  const pr = prices?.[id];
  if (!pr || typeof pr.input_per_mtok !== 'number' || typeof pr.output_per_mtok !== 'number') return id;
  return `${id} — ${usdAmount(pr.input_per_mtok)} in / ${usdAmount(pr.output_per_mtok)} out per million tokens`;
}

export function TriageSettingsPanel({ project, history, onChanged }: { project: string; /** Changes of this setting from the Noise and budget view, when the settings answer has none. */ history?: HistoryRow[]; onChanged?: () => void }) {
  const { canWrite } = useAuth();
  const q = useQuery((signal) => noiseApi.getTriageSettings(project, { signal }), [project]);
  const [draft, setDraft] = useState<{ enabled: boolean; model: string; cap: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useDone();

  if (q.error) return <Panel title="Triage"><ErrorPanel error={q.error} what="triage settings" onRetry={q.reload} /></Panel>;
  if (!q.data) return <Panel title="Triage"><Loading rows={3} label="Loading the triage settings" /></Panel>;
  const d = q.data.data;
  const s = d.settings;
  const cur = draft ?? { enabled: s.enabled, model: s.model, cap: String(s.monthly_budget_usd_cents / 100) };
  const models = d.priced_models.includes(cur.model) ? d.priced_models : [...d.priced_models, cur.model];
  const maxCents = d.limits?.max_monthly_budget_usd_cents ?? 1_000_000;

  async function save(e: FormEvent) {
    e.preventDefault();
    const dollars = num(cur.cap);
    if (dollars === null || dollars < 0 || Math.round(dollars * 100) > maxCents) { setError(`Give the monthly cap in US dollars, 0 to ${usd(maxCents)}.`); return; }
    const cents = Math.round(dollars * 100);
    if (cur.enabled && cents === 0) { setError('Triage needs a monthly cap above 0 to be switched on: it is the most Argus may spend.'); return; }
    if (!d.priced_models.includes(cur.model)) { setError('This model has no price on the server, so Argus could not keep to the monthly cap. Pick a model from the list.'); return; }
    const body: TriageSettingsValue = { ...s, enabled: cur.enabled, model: cur.model, monthly_budget_usd_cents: cents };
    setBusy(true);
    setError(null);
    try {
      const res = await noiseApi.putTriageSettings(project, body);
      setDone({ text: `Saved: ${valueText('triage', body as unknown as Json)}`, kind: 'triage', previous: res.data.previous as unknown as Json, undo: res.data.undo });
      setDraft(null);
      q.reload();
      onChanged?.();
    } catch (err) {
      setError(writeError(err, 'Saving'));
    } finally {
      setBusy(false);
    }
  }

  const b = d.budget;
  const capCents = b.cap_usd_cents ?? s.monthly_budget_usd_cents;
  return (
    <Panel title="Triage" hint="the model that suggests causes, and what it may cost">
      <div className="stack-gap" data-control="triage">
        <p><Badge tone={s.enabled ? 'good' : 'outline'}>{s.enabled ? 'On' : 'Off'}</Badge> Model <span className="mono">{s.model}</span>, at most {usd(s.monthly_budget_usd_cents)} a month.</p>
        <div>
          <p style={{ fontSize: 13 }}><b>{usdAmount(b.spent_usd)}</b> spent in {b.month} of {usd(capCents)} ({fmtInt(b.model_calls)} model {b.model_calls === 1 ? 'call' : 'calls'}){b.exhausted ? ' — the cap is reached: no more runs this month.' : '.'}</p>
          {capCents > 0 && <BudgetMeter used={Math.round(b.spent_usd * 100)} max={capCents} label="Triage spend this month against the cap" />}
        </div>
        <p className="dim" style={{ fontSize: 13 }} data-testid="triage-once">{TRIAGE_ONCE}</p>
        {!d.available && <p className="dim" style={{ fontSize: 13 }}>Triage cannot be switched on here: the server has no model provider key.</p>}
        {done && <ChangeNote key={done.serial} project={project} done={done} onUndone={() => { q.reload(); onChanged?.(); }} />}
        {canWrite ? (
          <form noValidate className="noise-form" onSubmit={(e) => void save(e)} aria-label="Triage settings">
            <label className="check"><input type="checkbox" checked={cur.enabled} disabled={!d.available && !cur.enabled} onChange={(e) => setDraft({ ...cur, enabled: e.target.checked })} /> Run triage on new issues</label>
            <div className="form-grid">
              <FormField label="Model" hint={d.prices_as_of ? `Only models the server has a price for. Prices checked ${d.prices_as_of}.` : 'Only models the server has a price for.'}>
                <select value={cur.model} onChange={(e) => setDraft({ ...cur, model: e.target.value })}>
                  {models.map((id) => <option key={id} value={id}>{d.priced_models.includes(id) ? modelLabel(id, d.prices) : `${id} (no price on this server)`}</option>)}
                </select>
              </FormField>
              <FormField label="Monthly cap (US dollars)" hint="Argus never makes a call that could go over it.">
                <input className="input" type="number" min={0} step="1" value={cur.cap} onChange={(e) => setDraft({ ...cur, cap: e.target.value })} />
              </FormField>
            </div>
            <div className="actions"><button type="submit" className="btn btn-primary" disabled={busy}>{busy ? 'Saving…' : 'Save'}</button></div>
          </form>
        ) : <ReadOnly>Your role can see these settings but not change them.</ReadOnly>}
        {error && <p className="form-error" role="alert">{error}</p>}
        {(d.history ?? history) ? <History kind="triage" rows={d.history ?? history} /> : <p className="muted" style={{ fontSize: 12.5 }}>The server keeps every change of this setting; it does not list them here.</p>}
        <Notices warnings={q.data.warnings} title="About triage" />
      </div>
    </Panel>
  );
}

