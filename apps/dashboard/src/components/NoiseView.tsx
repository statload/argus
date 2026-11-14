// The sections of the "Noise and budget" view (docs/adr/0041, docs/protocol/noise-view-v1.md): events per day
// against the budget, what was left out and where, storage, triage cost, alerts per rule acted on or ignored,
// the noisiest issues and rules, and the suggestions with Apply / Undo. Every number is printed as text next to
// its mark; charts are single-series columns or ranked bars (no colour carries meaning on its own).

import { useMemo, useState, type ReactNode } from 'react';
import { Link } from 'react-router';
import { noiseApi, type NoiseDay, type NoiseRule, type NoiseView, type Suggestion, type Undo } from '../api/noise';
import type { Json } from '../api/types';
import { useAuth } from '../auth';
import { fmtBytes, fmtInt, percent } from '../lib/format';
import {
  CONTROL_KIND, CONTROL_LABEL, SUGGESTION_KIND, actorLabel, deliveryText, dropWords, microUsd, pct, usd, usdAmount, valueText,
} from '../lib/noise';
import { paths } from '../lib/paths';
import { kindLabel } from '../lib/plain';
import { BudgetMeter, writeError } from './NoiseControls';
import { Badge, Empty, KV, Panel, PlatformTag, RowBars, SegmentBar, Time, platformLabel } from './ui';

// ---- day columns ------------------------------------------------------------------------------

const H = 96;
const TOP = 18;

const dayLabel = (day: string) => {
  const t = Date.parse(`${day}T00:00:00Z`);
  return Number.isNaN(t) ? day : new Intl.DateTimeFormat('en-GB', { day: '2-digit', month: 'short', timeZone: 'UTC' }).format(t);
};

/**
 * One value per UTC day as thin columns, with an optional limit line (the daily budget). One series, so no
 * legend: the panel title names it. Hover or the arrow keys read out a day.
 */
export function DayColumns({ days, label, unit, limit, limitLabel, height = H }: {
  days: Array<{ day: string; value: number; detail?: string }>; label: string; unit: string; limit?: number | null; limitLabel?: string; height?: number;
}) {
  const [active, setActive] = useState<number | null>(null);
  const base = height - 1;
  const max = Math.max(1, ...days.map((d) => d.value), limit ?? 0);
  const total = days.reduce((n, d) => n + d.value, 0);
  if (days.length === 0) return <p className="muted">No data in this window.</p>;
  const step = 100 / days.length;
  const barW = step * (days.length > 20 ? 0.7 : 0.6);
  const top = limit ? TOP : 6;
  const y = (v: number) => base - (v / max) * (base - top);
  const shown = active !== null ? days[active] : null;
  const over = limit ? days.filter((d) => d.value > limit).length : 0;
  const move = (delta: number) => setActive((a) => Math.min(days.length - 1, Math.max(0, (a ?? (delta > 0 ? -1 : days.length)) + delta)));
  return (
    <figure className="chart noise-days">
      <svg
        height={height}
        style={{ height }}
        role="img"
        tabIndex={0}
        aria-label={`${label}: ${fmtInt(total)} ${unit} in ${days.length} days${limit ? `, ${limitLabel ?? 'limit'} ${fmtInt(limit)} a day, over it on ${over} ${over === 1 ? 'day' : 'days'}` : ''}. Use left and right arrow keys to read each day.`}
        onMouseLeave={() => setActive(null)}
        onBlur={() => setActive(null)}
        onKeyDown={(e) => {
          if (e.key === 'ArrowRight') { e.preventDefault(); move(1); }
          if (e.key === 'ArrowLeft') { e.preventDefault(); move(-1); }
          if (e.key === 'Escape') setActive(null);
        }}
        onMouseMove={(e) => {
          const rect = e.currentTarget.getBoundingClientRect();
          if (rect.width === 0) return;
          setActive(Math.min(days.length - 1, Math.max(0, Math.floor(((e.clientX - rect.left) / rect.width) * days.length))));
        }}
      >
        {days.map((d, i) => {
          const x = `${i * step + (step - barW) / 2}%`;
          if (d.value === 0) return <rect key={d.day} className="bar zero" x={x} y={base - 1} width={`${barW}%`} height={1} />;
          const h = Math.max(2, base - y(d.value));
          return <rect key={d.day} className={`bar${i === active ? ' active' : ''}${limit && d.value > limit ? ' err' : ''}`} x={x} y={base - h} width={`${barW}%`} height={h + 4} rx={2} opacity={active === null || i === active ? 1 : 0.45} />;
        })}
        <line className="axis" x1="0" x2="100%" y1={base + 0.5} y2={base + 0.5} />
        {limit ? (
          <>
            <line className="limit" x1="0" x2="100%" y1={y(limit)} y2={y(limit)} />
            <text x="100%" y={y(limit) - 4} textAnchor="end">{limitLabel ?? 'limit'} {fmtInt(limit)}</text>
          </>
        ) : null}
      </svg>
      <figcaption className="chart-read" aria-live="polite">
        {shown
          ? <span><b style={{ color: 'var(--ink)' }}>{fmtInt(shown.value)}</b> {unit} on {dayLabel(shown.day)}{shown.detail ? ` · ${shown.detail}` : ''}</span>
          : <span>{dayLabel(days[0]!.day)} to {dayLabel(days[days.length - 1]!.day)} (UTC days)</span>}
        {over > 0 && !shown && <span className="muted">over the daily budget on {over} {over === 1 ? 'day' : 'days'}</span>}
      </figcaption>
    </figure>
  );
}

/** Every UTC day of the window, oldest first: the server lists only days with data, a day without any is a zero. */
export function windowDays(window: { from: string; to: string }): string[] {
  const from = Date.parse(window.from);
  const to = Date.parse(window.to);
  if (Number.isNaN(from) || Number.isNaN(to) || to < from) return [];
  const out: string[] = [];
  for (let t = Date.UTC(new Date(from).getUTCFullYear(), new Date(from).getUTCMonth(), new Date(from).getUTCDate()); t <= to && out.length < 400; t += 86_400_000) {
    out.push(new Date(t).toISOString().slice(0, 10));
  }
  return out;
}
function fill<T extends { day: string }>(window: { from: string; to: string }, rows: T[], zero: (day: string) => T): T[] {
  const by = new Map(rows.map((r) => [r.day, r]));
  const all = windowDays(window);
  const extra = rows.filter((r) => !all.includes(r.day));
  return [...all.map((d) => by.get(d) ?? zero(d)), ...extra].sort((a, b) => (a.day < b.day ? -1 : a.day > b.day ? 1 : 0));
}

// ---- events ------------------------------------------------------------------------------------

export function EventsSection({ view }: { view: NoiseView }) {
  const e = view.events;
  const l = e.limits;
  const daily = l.event_budget?.period === 'day' ? l.event_budget.max_events : null;
  const counted = Date.parse(e.counted_from) > Date.parse(view.window.from) + 60_000;
  const topKinds = fill<NoiseDay>(view.window, e.per_day, (day) => ({ day, events: 0, by_kind: {} })).map((d) => ({
    day: d.day, value: d.events,
    detail: Object.entries(d.by_kind).sort((a, b) => b[1] - a[1]).slice(0, 3).map(([k, n]) => `${kindLabel(k).toLowerCase()} ${fmtInt(n)}`).join(', '),
  }));
  return (
    <Panel title="Events stored" hint={`${fmtInt(e.total)} in ${view.window.days} days`} className="noise-events">
      {e.total === 0 ? <Empty title="No events in this window">Nothing was stored in the last {view.window.days} days. Events appear here as soon as an app sends them.</Empty> : (
        <div className="stack-gap">
          <DayColumns days={topKinds} label="Events stored per day" unit="events" limit={daily} limitLabel="daily budget" />
          {l.event_budget?.period === 'month' && l.budget_usage && (
            <p style={{ fontSize: 13 }}>Monthly budget: {fmtInt(l.budget_usage.events)} of {fmtInt(l.event_budget.max_events)} used ({pct(l.budget_usage.fraction)}).</p>
          )}
          {!l.event_budget && <p className="dim" style={{ fontSize: 13 }}>No event budget is set: there is no daily or monthly limit to compare with.</p>}
          {(l.max_events_per_minute || l.max_errors_per_minute) && (
            <p className="dim" style={{ fontSize: 13 }}>
              Limits per minute: {l.max_errors_per_minute ? `${fmtInt(l.max_errors_per_minute)} errors` : 'errors unlimited'}, {l.max_events_per_minute ? `${fmtInt(l.max_events_per_minute)} other events` : 'other events unlimited'}.
            </p>
          )}
          {counted && <p className="muted" style={{ fontSize: 12.5 }}>Events are kept 14 days, so counting starts <Time iso={e.counted_from} mode="abs" />.</p>}
          <div className="grid-3 noise-split">
            <div><h3>By kind</h3><RowBars rows={e.by_kind.map((k) => ({ key: k.kind, label: kindLabel(k.kind), value: k.events, note: percent(k.events, e.total) }))} /></div>
            <div><h3>By app</h3><RowBars rows={e.by_app.map((a) => ({ key: a.platform ?? '-', label: platformLabel(a.platform), value: a.events, note: percent(a.events, e.total) }))} /></div>
            <div>
              <h3>By release</h3>
              <RowBars rows={e.by_release.map((r) => ({ key: r.release ?? '-', label: r.release ? <span className="mono">{r.release}</span> : <span className="muted">no release</span>, value: r.events }))} />
              {e.other_releases > 0 && <p className="muted" style={{ fontSize: 12.5, marginTop: 6 }}>{fmtInt(e.other_releases)} more events from other releases.</p>}
            </div>
          </div>
        </div>
      )}
    </Panel>
  );
}

// ---- dropped / sampled -------------------------------------------------------------------------

function reasons(by: Record<string, number> | Array<{ reason: string; count: number }>): string {
  const list = Array.isArray(by) ? by.map((r) => [r.reason, r.count] as const) : Object.entries(by);
  return list.filter(([, n]) => n > 0).sort((a, b) => b[1] - a[1]).map(([r, n]) => `${dropWords(r)} ${fmtInt(n)}`).join(', ');
}

export function DroppedSection({ project, view }: { project: string; view: NoiseView }) {
  const d = view.dropped;
  const rows = [
    { key: 'sdk', label: 'Left out in the app by the SDK', value: d.sdk.total, note: reasons(d.sdk.by_reason) },
    { key: 'ingest', label: 'Refused when it arrived (limits per minute, sampling, invalid)', value: d.ingest.total, note: reasons([...Object.entries(d.ingest.by_reason).map(([reason, count]) => ({ reason, count })), ...d.ingest.rejected.by_reason]) },
    { key: 'budget', label: 'Not stored because of the event budget', value: d.budget.total, note: d.budget.by_kind.map((k) => `${kindLabel(k.kind).toLowerCase()} ${fmtInt(k.count)}`).join(', ') },
    { key: 'flood', label: 'Stored, but no issue opened and no alert sent (flood protection)', value: d.flood.events_held, note: d.flood.hours_tripped ? `in ${fmtInt(d.flood.hours_tripped)} ${d.flood.hours_tripped === 1 ? 'hour' : 'hours'}` : '', hatched: true },
    { key: 'sampling', label: 'Kept only as a count (issue sampling)', value: d.server_sampling.sampled_events, note: 'counted with time, release and person', hatched: true },
  ];
  const nothing = rows.every((r) => r.value === 0);
  return (
    <Panel title="Left out or thinned" hint={`${fmtInt(d.total)} not stored in ${view.window.days} days`} className="noise-dropped">
      {nothing ? <p className="dim">Nothing was left out or thinned in this window: every event that arrived was stored whole.</p> : (
        <div className="stack-gap">
          <ul className="noise-drops">
            {rows.map((r) => (
              <li key={r.key} data-stage={r.key}>
                <span className="break">{r.label}</span>
                <b className="num">{fmtInt(r.value)}</b>
                {r.note && <span className="muted break">{r.note}</span>}
              </li>
            ))}
          </ul>
          <p className="muted" style={{ fontSize: 12.5 }}>
            The first three were never stored; each one is counted. The last two were stored: flood protection only skips the issue and alert, and a sampled event keeps its time, release and person, so counts and people stay exact.
            {d.sdk.runtimes_reporting > 0 ? ` SDK numbers come from ${fmtInt(d.sdk.runtimes_reporting)} running ${d.sdk.runtimes_reporting === 1 ? 'app' : 'apps'} that reported them.` : ''}
          </p>
          {d.server_sampling.issues.length > 0 && (
            <div>
              <h3 style={{ fontSize: 13.5 }}>Sampled issues</h3>
              <ul className="noise-plain">
                {d.server_sampling.issues.map((i) => (
                  <li key={i.issue_id}>
                    <Link to={paths.issue(project, i.short_id)}>#{i.short_id} {i.title}</Link>
                    <span className="muted"> · {fmtInt(i.kept)} kept whole, {fmtInt(i.sampled)} only counted{i.keep_per_hour ? `, first ${fmtInt(i.keep_per_hour)} an hour` : ''}</span>
                  </li>
                ))}
              </ul>
            </div>
          )}
        </div>
      )}
    </Panel>
  );
}

// ---- storage -----------------------------------------------------------------------------------

export function StorageSection({ view }: { view: NoiseView }) {
  const s = view.storage;
  const a = s.artifacts;
  return (
    <Panel title="Storage" hint="against its limits">
      <div className="stack-gap">
        <KV rows={[
          ['Events stored', `${fmtInt(s.events.stored_in_window)} in ${view.window.days} days, kept ${s.events.timeline_retention_days} days`],
          ['Full error copies', `${fmtInt(s.errors_stored)} now, kept ${s.events.error_retention_days} days`],
          ['Database size', s.database.bytes !== null ? fmtBytes(s.database.bytes) : (s.database.reason ?? 'not reported')],
        ]} />
        <div>
          <p style={{ fontSize: 13 }}>Build files (source maps, symbols): <b>{fmtBytes(a.used_bytes)}</b> of {fmtBytes(a.quota_bytes)} ({pct(a.used_share)}), {fmtInt(a.files)} files. Builds used in the last {a.protect_active_days} days are never removed.</p>
          <BudgetMeter used={a.used_bytes} max={a.quota_bytes} label="Build file storage against its quota" />
        </div>
      </div>
    </Panel>
  );
}

// ---- triage cost -------------------------------------------------------------------------------

export function TriageCostSection({ view }: { view: NoiseView }) {
  const t = view.triage;
  const b = t.budget;
  const cap = b.cap_usd_cents;
  const projected = t.projected_month_micro_usd;
  const overPace = projected !== null && cap > 0 && projected / 10_000 > cap;
  return (
    <Panel title="Triage cost" hint={`${b.month}, ${pct(t.month_elapsed_share)} of the month gone`}>
      <div className="stack-gap">
        <p>{t.enabled ? <Badge tone="good">On</Badge> : <Badge tone="outline">Off</Badge>} <span className="mono">{t.model}</span></p>
        <div>
          <p style={{ fontSize: 13 }}><b>{usdAmount(b.spent_usd)}</b> spent of {usd(cap)} this month{b.exhausted && cap > 0 ? ' — the cap is reached.' : '.'}</p>
          {cap > 0 && <BudgetMeter used={Math.round(b.spent_usd * 100)} max={cap} label="Triage spend this month against the cap" />}
        </div>
        {projected !== null && (
          <p data-testid="triage-pace" style={{ fontSize: 13 }}>{overPace ? <Badge tone="warn">On pace to run out</Badge> : null} At this pace the month ends near {microUsd(projected)}.</p>
        )}
        <p className="dim" style={{ fontSize: 13 }} data-testid="triage-runs-window">
          In {view.window.days} days: {fmtInt(t.runs_in_window.automatic)} automatic {t.runs_in_window.automatic === 1 ? 'run' : 'runs'} (at most one per issue) and {fmtInt(t.runs_in_window.manual)} manual {t.runs_in_window.manual === 1 ? 're-run' : 're-runs'}.
        </p>
      </div>
    </Panel>
  );
}

// ---- alerts per rule ---------------------------------------------------------------------------

function ActedBar({ r }: { r: NoiseRule }) {
  return (
    <SegmentBar label={`Alerts of ${r.name}`} segments={[
      { key: 'acted', label: 'Acted on', count: r.acted_on, tone: 'good', help: 'acknowledged, resolved or a fix reported within a day' },
      { key: 'ignored', label: 'Ignored', count: r.ignored, tone: 'warn', help: 'nobody acted within a day' },
      { key: 'pending', label: 'Too recent to judge', count: r.pending, tone: 'soft' },
    ]} />
  );
}

export function AlertsSection({ view }: { view: NoiseView }) {
  const a = view.alerts;
  const window = view.window.days;
  return (
    <Panel title="Alerts per rule" hint={`acted on means acknowledged, resolved or a fix reported within ${a.acted_window_hours} hours`}>
      {a.rules.length === 0 ? <Empty title="No alert rules">Nothing is sent to anyone without a rule. Rules are set on the Alert rules page.</Empty> : (
        <div className="stack-gap">
          <p data-testid="alert-totals">
            {fmtInt(a.totals.alerts)} {a.totals.alerts === 1 ? 'alert' : 'alerts'} in {window} days: <b>{fmtInt(a.totals.acted_on)}</b> acted on, <b>{fmtInt(a.totals.ignored)}</b> ignored, {fmtInt(a.totals.pending)} too recent to judge.
          </p>
          <ul className="noise-rule-list">
            {a.rules.map((r) => (
              <li key={r.rule_id} data-rule={r.rule_id}>
                <div className="noise-rule-head">
                  <b className="break">{r.name}</b>
                  {!r.enabled && <Badge tone="outline">Off</Badge>}
                  <span className="muted" style={{ fontSize: 12.5 }}>{deliveryText(r.delivery)}{r.held_in_digest > 0 ? ` ${fmtInt(r.held_in_digest)} collected into ${fmtInt(r.messages)} messages.` : ''}</span>
                </div>
                {r.alerts === 0 ? <p className="muted" style={{ fontSize: 13 }}>No alert in this window.</p> : (
                  <div className="noise-rule-body">
                    <DayColumns days={fill(view.window, r.per_day, (day) => ({ day, alerts: 0 })).map((d) => ({ day: d.day, value: d.alerts }))} label={`Alerts of ${r.name} per day`} unit="alerts" height={48} />
                    <div>
                      <p style={{ fontSize: 13 }}>{fmtInt(r.alerts)} alerts, {r.acted_share === null ? 'none judged yet' : `${pct(r.acted_share)} acted on`}</p>
                      <ActedBar r={r} />
                    </div>
                  </div>
                )}
              </li>
            ))}
          </ul>
        </div>
      )}
    </Panel>
  );
}

// ---- noisiest ----------------------------------------------------------------------------------

export function NoisiestIssues({ project, view }: { project: string; view: NoiseView }) {
  const rows = view.noisiest_issues;
  return (
    <Panel title="Noisiest issues" hint="most events, and how few people they hit" flush>
      {rows.length === 0 ? <Empty title="No issue had events in this window" /> : (
        <div className="table-wrap">
          <table className="data noise-issues">
            <thead><tr><th>Issue</th><th className="num">Events</th><th className="num">Share</th><th className="num">People</th><th className="num">Alerts</th></tr></thead>
            <tbody>
              {rows.map((i) => (
                <tr key={i.issue_id} data-issue={i.short_id}>
                  <td>
                    <Link to={paths.issue(project, i.short_id)} className="break">#{i.short_id} {i.title}</Link>
                    <div className="cell-sub tags">
                      <PlatformTag platform={i.platform} />
                      {i.muted && <Badge tone="warn" plain>Muted</Badge>}
                      {i.sampling && <Badge tone="info" plain>First {fmtInt(i.sampling.keep_per_hour)} an hour kept</Badge>}
                    </div>
                  </td>
                  <td className="num">{fmtInt(i.events)}</td>
                  <td className="num">{pct(i.share)}</td>
                  <td className="num">{fmtInt(i.people)}</td>
                  <td className="num">{fmtInt(i.alerts)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </Panel>
  );
}

export function NoisiestRules({ view }: { view: NoiseView }) {
  const rows = view.noisiest_rules;
  return (
    <Panel title="Noisiest alert rules" hint="most alerts, fewest acted on">
      {rows.length === 0 ? <p className="dim">No rule sent an alert in this window.</p> : (
        <RowBars rows={rows.map((r) => ({ key: r.rule_id, label: r.name, value: r.alerts, note: `alerts, ${fmtInt(r.ignored)} ignored${r.acted_share !== null ? `, ${pct(r.acted_share)} acted on` : ''}` }))} />
      )}
    </Panel>
  );
}

// ---- suggestions -------------------------------------------------------------------------------

type Handled = { s: Suggestion; state: 'applied' | 'dismissed' | 'undone'; undo: Undo | null; busy?: boolean; error?: string | null };

function SuggestionRow({ s, h, canApply, onApply, onDismiss, onUndo }: {
  s: Suggestion; h: Handled | undefined; canApply: boolean; onApply: () => void; onDismiss: () => void; onUndo: () => void;
}) {
  const busy = h?.busy === true;
  return (
    <li data-suggestion={s.id} data-state={h?.state ?? 'open'}>
      <div className="tags"><Badge tone="info" plain>{SUGGESTION_KIND[s.kind] ?? s.kind}</Badge>{s.target.type !== 'project' && <span className="muted break" style={{ fontSize: 12.5 }}>{s.target.label}</span>}</div>
      <p>{s.text}</p>
      {h?.state === 'applied' && <p className="toast" role="status">Applied. {s.reversible}</p>}
      {h?.state === 'dismissed' && <p className="toast" role="status">Hidden. It comes back only with new evidence.</p>}
      {h?.state === 'undone' && <p className="toast" role="status">Undone: back to how it was.</p>}
      {!h || h.state === 'undone' ? (
        canApply ? (
          <div className="actions">
            <button type="button" className="btn btn-primary" disabled={busy} onClick={onApply}>{busy ? 'Applying…' : 'Apply'}</button>
            <button type="button" className="btn" disabled={busy} onClick={onDismiss}>Not now</button>
          </div>
        ) : <p className="muted" style={{ fontSize: 12.5 }}>{s.reversible} Only a project administrator can apply it.</p>
      ) : (
        <div className="actions"><button type="button" className="btn" disabled={busy} onClick={onUndo}>{busy ? 'Undoing…' : 'Undo'}</button></div>
      )}
      {h?.error && <p className="form-error" role="alert">{h.error}</p>}
    </li>
  );
}

/** Data-backed suggestions, each one click to apply and one to undo (the control's own `undo` first). */
export function SuggestionsSection({ project, view, onChanged }: { project: string; view: NoiseView; onChanged: () => void }) {
  const { canWrite } = useAuth();
  const [handled, setHandled] = useState<Record<string, Handled>>({});
  const canApply = canWrite && view.can_apply !== false;
  // A suggestion applied or dismissed here stays on screen (with its Undo) after the view reloads without it.
  const list = useMemo(() => {
    const current = view.suggestions.map((s) => s.id);
    const kept = Object.values(handled).filter((h) => !current.includes(h.s.id)).map((h) => h.s);
    return [...kept, ...view.suggestions];
  }, [view.suggestions, handled]);

  const set = (id: string, patch: Partial<Handled> & { s?: Suggestion }) =>
    setHandled((prev) => ({ ...prev, [id]: { ...(prev[id] ?? { s: patch.s!, state: 'undone', undo: null }), ...patch } as Handled }));

  async function run(s: Suggestion, kind: 'apply' | 'dismiss') {
    set(s.id, { s, busy: true, error: null });
    try {
      const res = await noiseApi.serverAction(project, kind === 'apply' ? s.action : s.dismiss);
      const own = (res.data as { undo?: Json }).undo as Undo | undefined;
      // The control's own undo restores exactly what it replaced; the suggestion's is the fallback (a PATCH answers none).
      const undo = own && typeof own === 'object' && typeof own.path === 'string' ? own : kind === 'apply' ? s.undo : null;
      set(s.id, { s, state: kind === 'apply' ? 'applied' : 'dismissed', undo, busy: false });
      onChanged();
    } catch (e) {
      set(s.id, { s, busy: false, error: writeError(e, kind === 'apply' ? 'Applying' : 'Hiding') });
    }
  }
  async function undo(s: Suggestion) {
    const h = handled[s.id];
    if (!h?.undo) return;
    set(s.id, { busy: true, error: null });
    try {
      await noiseApi.serverAction(project, h.undo);
      set(s.id, { state: 'undone', undo: null, busy: false });
      onChanged();
    } catch (e) {
      set(s.id, { busy: false, error: writeError(e, 'Undo') });
    }
  }

  return (
    <Panel title="Suggestions" hint="from this project’s own numbers; nothing changes until you apply one" className="noise-suggestions">
      {list.length === 0 ? (
        <p className="dim">No suggestion right now: no issue, rule or limit stands out in the last {view.window.days} days.{view.dismissed.length > 0 ? ` ${fmtInt(view.dismissed.length)} hidden earlier.` : ''}</p>
      ) : (
        <ul className="noise-sugg">
          {list.map((s) => (
            <SuggestionRow key={s.id} s={s} h={handled[s.id]} canApply={canApply} onApply={() => void run(s, 'apply')} onDismiss={() => void run(s, 'dismiss')} onUndo={() => void undo(s)} />
          ))}
        </ul>
      )}
    </Panel>
  );
}

// ---- recent changes ----------------------------------------------------------------------------

export function RecentChanges({ view }: { view: NoiseView }) {
  const rows = view.history;
  return (
    <Panel title="Recent changes" hint="mutes, sampling, alert timing, budget and triage, newest first">
      {rows.length === 0 ? <p className="dim">No noise or budget setting changed in this window.</p> : (
        <ol className="noise-history">
          {rows.map((r, i) => {
            const kind = CONTROL_KIND[r.control];
            return (
              <li key={`${r.at}-${i}`} data-control={r.control} data-cause={r.cause}>
                <Time iso={r.at} />
                <div>
                  <p><b>{CONTROL_LABEL[r.control] ?? r.control}</b> · {r.cause === 'automatic' ? 'Argus' : actorLabel(r.actor)}: {kind ? valueText(kind, r.value) : JSON.stringify(r.value)}</p>
                  <p className="muted">Before: {kind ? valueText(kind, r.previous) : JSON.stringify(r.previous)}{r.note ? ` · ${r.note}` : ''}</p>
                </div>
              </li>
            );
          })}
        </ol>
      )}
    </Panel>
  );
}

export function Section({ id, children }: { id: string; children: ReactNode }) {
  return <section id={id} className="anchor stack-gap" tabIndex={-1}>{children}</section>;
}
