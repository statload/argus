import { useEffect, useId, useRef, useState, type FormEvent } from 'react';
import { Link } from 'react-router';
import { ApiError, api, type Monitor, type MonitorInput, type MonitorState } from '../api';
import { useAuth } from '../auth';
import { useProject } from '../components/Shell';
import { Badge, ConfirmDelete, Empty, ErrorPanel, FormField, Loading, Mono, Notices, Panel, Time } from '../components/ui';
import { fmtDuration, fmtSeconds } from '../lib/format';
import type { Tone } from '../lib/frames';
import { paths } from '../lib/paths';
import { useQuery } from '../lib/useQuery';

const STATE_TONE: Record<MonitorState, Tone | 'outline'> = { ok: 'good', pending: 'neutral', missed: 'bad', timed_out: 'bad', failed: 'bad', disabled: 'outline' };
const STATE_LABEL: Record<MonitorState, string> = { ok: 'OK', pending: 'Pending', missed: 'Missed', timed_out: 'Timed out', failed: 'Failed', disabled: 'Disabled' };
const STATE_HELP: Record<MonitorState, string> = {
  ok: 'The last run checked in on time and succeeded.',
  pending: 'Waiting for the first check-in since the monitor was created or its schedule changed.',
  missed: 'No check-in arrived within the schedule plus the grace period.',
  timed_out: 'A run started and did not finish within the maximum runtime.',
  failed: 'The last run reported an error.',
  disabled: 'Switched off: not evaluated, no alerts.',
};
const CHECK_IN_LABEL: Record<string, string> = { ok: 'succeeded', error: 'failed', in_progress: 'started' };

function MonitorStateBadge({ state }: { state: string }) {
  const known = state in STATE_LABEL ? (state as MonitorState) : null;
  return <Badge tone={known ? STATE_TONE[known] : 'neutral'} title={known ? STATE_HELP[known] : undefined}>{known ? STATE_LABEL[known] : state}</Badge>;
}

function ScheduleCell({ monitor }: { monitor: Monitor }) {
  const s = monitor.schedule;
  return (
    <>
      {typeof s.cron === 'string'
        ? <div><Mono>{s.cron}</Mono> <span className="muted">{s.timezone ?? 'UTC'}</span></div>
        : <div>every {fmtSeconds(s.every_seconds)}</div>}
      <div className="cell-sub">grace {fmtSeconds(s.grace_seconds)} · max runtime {fmtSeconds(s.max_runtime_seconds)}</div>
    </>
  );
}

function LastCheckIn({ monitor }: { monitor: Monitor }) {
  const c = monitor.last_check_in;
  if (!c) return <span className="muted">never</span>;
  return (
    <>
      <div><Time iso={c.at} /> <span className="muted">{CHECK_IN_LABEL[c.status] ?? c.status}</span></div>
      <div className="cell-sub">
        {c.duration_ms !== null ? `took ${fmtDuration(c.duration_ms)}` : 'duration not reported'}
        {c.environment ? ` · ${c.environment}` : ''}
      </div>
      {monitor.in_progress_since && <div className="cell-sub">running since <Time iso={monitor.in_progress_since} /></div>}
    </>
  );
}

// ---- create / update --------------------------------------------------------------------------

type Kind = 'cron' | 'every';
interface Draft { slug: string; kind: Kind; cron: string; timezone: string; every: string; grace: string; maxRuntime: string; enabled: boolean }
const EMPTY: Draft = { slug: '', kind: 'cron', cron: '', timezone: 'UTC', every: '', grace: '', maxRuntime: '', enabled: true };
type Field = 'slug' | 'cron' | 'timezone' | 'every' | 'grace' | 'maxRuntime';

function draftOf(m: Monitor): Draft {
  const s = m.schedule;
  const cron = typeof s.cron === 'string';
  return {
    slug: m.slug, kind: cron ? 'cron' : 'every', cron: s.cron ?? '', timezone: s.timezone ?? 'UTC', every: cron ? '' : String(s.every_seconds ?? ''),
    grace: String(s.grace_seconds), maxRuntime: String(s.max_runtime_seconds), enabled: m.enabled,
  };
}

/** Which input a server validation message is about (`invalid_monitor`). The message itself is shown verbatim. */
function fieldOf(message: string): Field | null {
  if (message.startsWith('slug')) return 'slug';
  if (message.includes('grace_seconds')) return 'grace';
  if (message.includes('max_runtime_seconds')) return 'maxRuntime';
  if (message.includes('every_seconds')) return 'every';
  if (/time ?zone/.test(message)) return 'timezone';
  if (message.includes('cron')) return 'cron';
  return null;
}

const seconds = (text: string): number | undefined => (text.trim() === '' ? undefined : Number(text));

function MonitorForm({ project, editing, onSaved, onCancelEdit }: { project: string; editing: Monitor | null; onSaved: (text: string, warnings: string[]) => void; onCancelEdit: () => void }) {
  const [d, setD] = useState<Draft>(EMPTY);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<{ text: string; field: Field | null } | null>(null);
  const slugRef = useRef<HTMLInputElement>(null);
  const errorId = useId();
  const set = (patch: Partial<Draft>) => setD((prev) => ({ ...prev, ...patch }));

  // "Edit" on a row loads it here and moves focus to the form.
  useEffect(() => {
    if (!editing) return;
    setD(draftOf(editing));
    setError(null);
    slugRef.current?.focus();
  }, [editing]);

  async function submit(e: FormEvent) {
    e.preventDefault();
    const body: MonitorInput = {
      slug: d.slug.trim(),
      schedule: {
        ...(d.kind === 'cron' ? { cron: d.cron.trim(), timezone: d.timezone.trim() || undefined } : { every_seconds: seconds(d.every) }),
        grace_seconds: seconds(d.grace),
        max_runtime_seconds: seconds(d.maxRuntime),
      },
      enabled: d.enabled,
    };
    setBusy(true);
    setError(null);
    try {
      const env = await api.upsertMonitor(project, body);
      setD(EMPTY);
      onSaved(`Monitor ${body.slug} ${env.data.created ? 'created' : 'updated'}.`, env.warnings);
    } catch (err) {
      const failure = err instanceof ApiError ? err : null;
      if (failure?.code === 'invalid_monitor') setError({ text: failure.message, field: fieldOf(failure.message) });
      else if (failure?.status === 403) setError({ text: `You cannot change monitors: ${failure.message}.`, field: null });
      else setError({ text: `The monitor was not saved: ${failure?.message ?? 'unexpected error'}.`, field: null });
    } finally {
      setBusy(false);
    }
  }

  const invalid = (f: Field) => (error?.field === f ? { 'aria-invalid': true as const, 'aria-describedby': errorId } : {});
  const at = (f: Field) => ({ error: error?.field === f ? error.text : null, errorId });

  return (
    <Panel title={editing ? `Update monitor ${editing.slug}` : 'Declare or update a monitor'} hint="saving an existing slug updates it">
      <form onSubmit={submit} noValidate>
        <div className="form-grid">
          <FormField label="Slug" hint={<>The name the job checks in with: lower-case letters, digits, <span className="mono">. _ -</span></>} {...at('slug')}>
            <input ref={slugRef} className="input mono" value={d.slug} onChange={(e) => set({ slug: e.target.value })} placeholder="nightly-report" maxLength={100} autoComplete="off" required {...invalid('slug')} />
          </FormField>
          <fieldset className="choice">
            <legend>Schedule</legend>
            <label className="check"><input type="radio" name="monitor-kind" checked={d.kind === 'cron'} onChange={() => set({ kind: 'cron' })} /> By cron expression</label>
            <label className="check"><input type="radio" name="monitor-kind" checked={d.kind === 'every'} onChange={() => set({ kind: 'every' })} /> At a fixed interval</label>
          </fieldset>
          {d.kind === 'cron' ? (
            <>
              <FormField label="Cron expression" {...at('cron')}>
                <input className="input mono" value={d.cron} onChange={(e) => set({ cron: e.target.value })} placeholder="0 3 * * *" maxLength={200} autoComplete="off" required {...invalid('cron')} />
              </FormField>
              <FormField label="Time zone" hint="IANA name; UTC if left empty" {...at('timezone')}>
                <input className="input mono" value={d.timezone} onChange={(e) => set({ timezone: e.target.value })} placeholder="Europe/Istanbul" autoComplete="off" {...invalid('timezone')} />
              </FormField>
            </>
          ) : (
            <FormField label="Every (seconds)" {...at('every')}>
              <input className="input" type="number" inputMode="numeric" min={1} step={1} value={d.every} onChange={(e) => set({ every: e.target.value })} placeholder="300" required {...invalid('every')} />
            </FormField>
          )}
          <FormField label="Grace period (seconds)" hint="How late a check-in may be before the run counts as missed; server default if empty" {...at('grace')}>
            <input className="input" type="number" inputMode="numeric" min={0} step={1} value={d.grace} onChange={(e) => set({ grace: e.target.value })} placeholder="60" {...invalid('grace')} />
          </FormField>
          <FormField label="Maximum runtime (seconds)" hint="A run longer than this counts as timed out; server default if empty" {...at('maxRuntime')}>
            <input className="input" type="number" inputMode="numeric" min={1} step={1} value={d.maxRuntime} onChange={(e) => set({ maxRuntime: e.target.value })} placeholder="1800" {...invalid('maxRuntime')} />
          </FormField>
          <label className="check"><input type="checkbox" checked={d.enabled} onChange={(e) => set({ enabled: e.target.checked })} /> Enabled</label>
        </div>
        <div className="actions" style={{ marginTop: 12 }}>
          <button type="submit" className="btn btn-primary" disabled={busy}>{busy ? 'Saving…' : 'Save monitor'}</button>
          {editing && <button type="button" className="btn" onClick={() => { setD(EMPTY); setError(null); onCancelEdit(); }}>Cancel</button>}
        </div>
        {error && error.field === null && <p className="form-error" role="alert" style={{ marginTop: 10 }}>{error.text}</p>}
      </form>
    </Panel>
  );
}

// ---- page -------------------------------------------------------------------------------------

export function MonitorsPage() {
  const project = useProject();
  const { canWrite } = useAuth();
  const q = useQuery((signal) => api.listMonitors(project, { signal }), [project]);
  const [editing, setEditing] = useState<Monitor | null>(null);
  const [done, setDone] = useState<{ text: string; warnings: string[] } | null>(null);
  const doneRef = useRef<HTMLParagraphElement>(null);

  // The row (and its buttons) may be gone after a change: put focus on the result instead.
  useEffect(() => { if (done) doneRef.current?.focus(); }, [done]);
  useEffect(() => { setDone(null); setEditing(null); }, [project]);

  const monitors = q.data?.data ?? [];
  const finish = (text: string, warnings: string[]) => { setEditing(null); setDone({ text, warnings }); q.reload(); };

  return (
    <>
      <header className="page-head">
        <div><h1>Monitors</h1><p className="sub">Scheduled jobs that check in. A run that is missed, fails or runs too long opens one issue and resolves it on recovery.</p></div>
      </header>
      {done && <p className="toast" role="status" tabIndex={-1} ref={doneRef}>{done.text}</p>}
      {done && done.warnings.length > 0 && <Notices warnings={done.warnings} title="About this change" />}

      {q.error ? <ErrorPanel error={q.error} what="monitor list" onRetry={q.reload} />
        : !q.data ? <div className="panel"><Loading rows={5} label="Loading monitors" /></div>
        : (
          <>
            <Panel title="All monitors" hint="by slug" flush>
              {monitors.length === 0 ? (
                <Empty title="No monitors yet">
                  A monitor appears when a job checks in with a schedule (<span className="mono">monitor()</span> in <span className="mono">@argus-sdk/node</span>, or the BullMQ helper)
                  {canWrite ? ', or when you declare one below before its first run.' : '.'}
                </Empty>
              ) : (
                <div className="table-wrap">
                  <table className="data">
                    <thead>
                      <tr><th>Monitor</th><th>State</th><th>Schedule</th><th>Last check-in</th><th>Next expected</th><th>Issue</th>{canWrite && <th><span className="sr-only">Actions</span></th>}</tr>
                    </thead>
                    <tbody>
                      {monitors.map((m) => (
                        <tr key={m.id}>
                          <td><Mono>{m.slug}</Mono></td>
                          <td>
                            <MonitorStateBadge state={m.state} />
                            {m.state_changed_at && <div className="cell-sub">since <Time iso={m.state_changed_at} /></div>}
                          </td>
                          <td><ScheduleCell monitor={m} /></td>
                          <td><LastCheckIn monitor={m} /></td>
                          <td>{m.next_expected_at ? <Time iso={m.next_expected_at} /> : <span className="muted">{m.enabled ? 'not scheduled' : 'disabled'}</span>}</td>
                          <td>{m.issue_id ? <Link to={paths.issue(project, m.issue_id)} aria-label={`Issue of monitor ${m.slug}`}>Open issue</Link> : <span className="muted">none</span>}</td>
                          {canWrite && (
                            <td>
                              <div className="actions" style={{ flexWrap: 'nowrap', alignItems: 'flex-start' }}>
                                <button type="button" className="btn" aria-label={`Edit monitor ${m.slug}`} onClick={() => { setDone(null); setEditing({ ...m }); }}>Edit</button>
                                <ConfirmDelete
                                  what={`monitor ${m.slug}`}
                                  noun="monitor"
                                  onConfirm={async () => {
                                    const env = await api.deleteMonitor(project, m.slug);
                                    finish(`Monitor ${m.slug} deleted.`, env.warnings);
                                  }}
                                >
                                  Its issue is kept and resolved. A job that still checks in with a schedule creates it again.
                                </ConfirmDelete>
                              </div>
                            </td>
                          )}
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </Panel>
            <Notices warnings={q.data.warnings} truncated={q.data.truncated} title="About this list" />
            {canWrite
              ? <MonitorForm project={project} editing={editing} onSaved={finish} onCancelEdit={() => setEditing(null)} />
              : <p className="muted" style={{ fontSize: 12.5 }}>Your role is read-only: declaring, changing and deleting monitors needs write access to this project.</p>}
          </>
        )}
    </>
  );
}
