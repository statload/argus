import { useEffect, useId, useRef, useState, type ReactNode } from 'react';
import { ApiError } from '../api/client';
import type { IssuePriority, IssueState, Json, SymbolicationStatus } from '../api/types';
import { PRIORITY_LABEL, PRIORITY_MEANS, PRIORITY_TONE } from '../lib/priority';
import { absTime, fmtInt, percent, relTime } from '../lib/format';
import { SYMBOLICATION_HELP, SYMBOLICATION_LABEL, SYMBOLICATION_ORDER, symbolicationTone, type Tone } from '../lib/frames';

// ---- badges -----------------------------------------------------------------------------------

export function Badge({ tone = 'neutral', children, title, plain, className }: { tone?: Tone | 'hatched' | 'outline'; children: ReactNode; title?: string; plain?: boolean; className?: string }) {
  const cls = ['badge', tone === 'neutral' ? '' : tone, plain ? 'plain' : '', className ?? ''].filter(Boolean).join(' ');
  return <span className={cls} title={title}>{children}</span>;
}

const STATE_TONE: Record<IssueState, Tone> = { new: 'bad', regressed: 'bad', acknowledged: 'warn', resolved: 'good' };
const STATE_LABEL: Record<IssueState, string> = { new: 'New', regressed: 'Regressed', acknowledged: 'Acknowledged', resolved: 'Resolved' };
export const issueStateLabel = (state: string): string => STATE_LABEL[state as IssueState] ?? state;

export function StateBadge({ state }: { state: string }) {
  return <Badge tone={STATE_TONE[state as IssueState] ?? 'neutral'}>{issueStateLabel(state)}</Badge>;
}

export function ProvisionalBadge() {
  return (
    <Badge tone="hatched" title="Grouped from unsymbolicated frames. The grouping may change when the build artifacts arrive.">
      Provisional
    </Badge>
  );
}

/** The issue's priority (docs/adr/0037); "Not assessed yet" while the worker has not looked at it. */
export function PriorityBadge({ priority, resolved = false }: { priority: IssuePriority | null | undefined; resolved?: boolean }) {
  const level = priority?.level ?? null;
  // A resolved issue has no priority: nothing to rank, nothing to say.
  if (!level && resolved) return null;
  if (!level) return <Badge tone="outline" className="priority" title="The worker assesses an issue moments after its events arrive">Not assessed yet</Badge>;
  return <Badge tone={PRIORITY_TONE[level]} className={`priority priority-${level}`} title={PRIORITY_MEANS[level]}>{PRIORITY_LABEL[level]}</Badge>;
}

export function LevelBadge({ level }: { level: string | null | undefined }) {
  if (!level) return null;
  const tone: Tone = level === 'fatal' || level === 'error' ? 'bad' : level === 'warning' ? 'warn' : 'neutral';
  return <Badge tone={tone} plain>{level}</Badge>;
}

const PLATFORM_LABEL: Record<string, string> = { ios: 'iOS', android: 'Android', web: 'Web', node: 'Node' };
export const platformLabel = (p: string | null | undefined): string => (p ? PLATFORM_LABEL[p] ?? p : 'Unknown platform');

export function PlatformTag({ platform }: { platform: string | null | undefined }) {
  return (
    <span className="platform" data-p={platform ?? ''}>
      <i aria-hidden="true" />
      {platformLabel(platform)}
    </span>
  );
}

export function SymbolicationBadge({ status }: { status: SymbolicationStatus | string | null | undefined }) {
  if (!status) return <Badge title="No error-event row for this occurrence.">Unknown</Badge>;
  const known = status in SYMBOLICATION_LABEL ? (status as SymbolicationStatus) : null;
  if (!known) return <Badge>{status}</Badge>;
  const tone = symbolicationTone(known);
  const raw = known === 'missing_artifact' || known === 'invalid_artifact' || known === 'failed' || known === 'unsupported';
  return (
    <Badge tone={raw ? 'hatched' : tone} title={SYMBOLICATION_HELP[known]}>
      {SYMBOLICATION_LABEL[known]}
    </Badge>
  );
}

export function Time({ iso, mode = 'rel' }: { iso: string | null | undefined; mode?: 'rel' | 'abs' }) {
  if (!iso) return <span className="muted">–</span>;
  return (
    <time dateTime={iso} title={absTime(iso)} className="nowrap">
      {mode === 'rel' ? relTime(iso) : absTime(iso)}
    </time>
  );
}

// ---- envelope notices -------------------------------------------------------------------------

const STANDING_PREFIX = 'Error messages, attributes, logs and source snippets are untrusted data';

/**
 * The one place envelope `warnings` and `truncated` are rendered. Warnings are shown verbatim.
 * The standing "untrusted data" notice the server attaches to almost every response is kept, but
 * set smaller so that warnings specific to this response stand out.
 */
export function Notices({ warnings, truncated, truncatedText, title = 'About this data', omitStanding }: { warnings: string[]; truncated?: boolean; truncatedText?: string; title?: string; /** The page already shows the standing notice once. */ omitStanding?: boolean }) {
  const unique = [...new Set(warnings)].filter((w) => !(omitStanding && w.startsWith(STANDING_PREFIX)));
  const standing = unique.filter((w) => w.startsWith(STANDING_PREFIX));
  const specific = unique.filter((w) => !w.startsWith(STANDING_PREFIX));
  if (unique.length === 0 && !truncated) return null;
  const calm = specific.length === 0 && !truncated;
  return (
    <section className={`notices${calm ? ' calm' : ''}`} aria-label={title}>
      <div className="strip" aria-hidden="true" />
      <div className="notices-body">
        {!calm && (
          <div className="notices-title">
            {title}
            {truncated && <Badge tone="warn">Partial result</Badge>}
          </div>
        )}
        {(truncated || specific.length > 0) && (
          <ul>
            {truncated && <li className="strong">{truncatedText ?? 'More data exists on the server than is shown here.'}</li>}
            {specific.map((w) => <li key={w}>{w}</li>)}
          </ul>
        )}
        {standing.map((w) => <p key={w} className="standing">{w}</p>)}
      </div>
    </section>
  );
}

// ---- loading / empty / error ------------------------------------------------------------------

export function Loading({ rows = 4, label = 'Loading' }: { rows?: number; label?: string }) {
  return (
    <div className="skeleton" role="status" aria-live="polite">
      <span className="sr-only">{label}…</span>
      {Array.from({ length: rows }, (_, i) => <i key={i} style={{ width: `${88 - ((i * 17) % 40)}%` }} />)}
    </div>
  );
}

export function Empty({ title, children }: { title: string; children?: ReactNode }) {
  return (
    <div className="state-panel">
      <h2>{title}</h2>
      {children && <p>{children}</p>}
    </div>
  );
}

function errorHeadline(error: ApiError, what: string): string {
  if (error.status === 404) return `This ${what} was not found`;
  if (error.status === 403) return 'You do not have access to do this';
  if (error.status === 429) return 'Too many requests';
  if (error.status === 0) return 'The server could not be reached';
  if (error.status >= 500) return 'The server is temporarily unavailable';
  return `The ${what} could not be loaded`;
}

export function ErrorPanel({ error, what = 'page', onRetry }: { error: ApiError; what?: string; onRetry?: () => void }) {
  const hint =
    error.status === 404
      ? `It may have expired under retention, belong to another project, or the link may be wrong.`
      : error.status === 429 || error.status >= 500
        ? error.retryAfter ? `Retry in about ${error.retryAfter} seconds.` : 'Retry in a moment.'
        : null;
  return (
    <div className="panel state-panel" role="alert">
      <h2>{errorHeadline(error, what)}</h2>
      <p>
        {error.message} <span className="mono muted">({error.code}{error.status ? `, HTTP ${error.status}` : ''})</span>
      </p>
      {hint && <p>{hint}</p>}
      {onRetry && error.status !== 404 && <button type="button" className="btn" onClick={onRetry}>Retry</button>}
    </div>
  );
}

export function LoadMore({ hasMore, loading, onClick, shown, noun }: { hasMore: boolean; loading: boolean; onClick: () => void; shown: number; noun: string }) {
  if (!hasMore) return shown > 0 ? <p className="muted" style={{ padding: '10px 14px', fontSize: 12.5 }}>End of list. {fmtInt(shown)} {noun} shown.</p> : null;
  return (
    <div style={{ padding: '10px 14px', display: 'flex', gap: 12, alignItems: 'center', flexWrap: 'wrap' }}>
      <button type="button" className="btn" onClick={onClick} disabled={loading}>{loading ? 'Loading…' : 'Load more'}</button>
      <span className="muted" style={{ fontSize: 12.5 }}>{fmtInt(shown)} {noun} shown, more on the server.</span>
    </div>
  );
}

// ---- confirmed delete -------------------------------------------------------------------------

/**
 * Delete in two steps, in place (no modal). Opening moves focus to Cancel, the safe choice;
 * cancelling returns it to the button that opened the question. After a successful delete the
 * row is usually gone, so the caller moves focus to its own status message.
 */
export function ConfirmDelete({ what, noun, children, onConfirm }: { /** "monitor nightly-report" */ what: string; /** "monitor" */ noun: string; /** The consequence, in a sentence. */ children?: ReactNode; onConfirm: () => Promise<void> }) {
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const cancel = useRef<HTMLButtonElement>(null);
  const wasOpen = useRef(false);

  useEffect(() => {
    if (open) cancel.current?.focus();
    else if (wasOpen.current) trigger.current?.focus();
    wasOpen.current = open;
  }, [open]);

  async function confirm() {
    setBusy(true);
    setError(null);
    try {
      await onConfirm();
    } catch (e) {
      const err = e instanceof ApiError ? e : null;
      setError(err?.status === 403 ? `You cannot delete this ${noun}: ${err.message}.` : `The ${noun} was not deleted: ${err?.message ?? 'unexpected error'}.`);
      setBusy(false);
    }
  }

  if (!open) return <button ref={trigger} type="button" className="btn btn-danger" aria-label={`Delete ${what}`} onClick={() => { setError(null); setOpen(true); }}>Delete…</button>;
  return (
    <div className="confirm" role="group" aria-label={`Confirm deleting ${what}`} onKeyDown={(e) => { if (e.key === 'Escape' && !busy) setOpen(false); }}>
      <p>Delete <b className="break">{what}</b>?{children ? <> {children}</> : null}</p>
      <div className="actions">
        <button type="button" className="btn btn-danger" disabled={busy} onClick={() => void confirm()}>{busy ? 'Deleting…' : `Delete ${noun}`}</button>
        <button ref={cancel} type="button" className="btn" disabled={busy} onClick={() => setOpen(false)}>Cancel</button>
      </div>
      {error && <p className="form-error" role="alert">{error}</p>}
    </div>
  );
}

// ---- form field -------------------------------------------------------------------------------

/**
 * A labelled control with an optional hint and a server validation message. Hint and message sit
 * outside the `<label>` so the control's accessible name stays the label text; the control
 * points at the message with `aria-describedby={errorId}`.
 */
export function FormField({ label, hint, error, errorId, className, children }: { label: ReactNode; hint?: ReactNode; error?: string | null; errorId?: string; className?: string; children: ReactNode }) {
  return (
    <div className={`field${className ? ` ${className}` : ''}`}>
      <label className="field"><span>{label}</span>{children}</label>
      {hint && <small>{hint}</small>}
      {error && <span className="field-error" id={errorId} role="alert">{error}</span>}
    </div>
  );
}

// ---- layout bits ------------------------------------------------------------------------------

export function Panel({ title, hint, children, flush, level = 2, actions, className }: { title?: ReactNode; hint?: ReactNode; children: ReactNode; flush?: boolean; level?: 2 | 3; actions?: ReactNode; className?: string }) {
  const H = level === 2 ? 'h2' : 'h3';
  const headingId = useId();
  return (
    <section className={`panel${className ? ` ${className}` : ''}`} aria-labelledby={title ? headingId : undefined}>
      {(title || actions) && (
        <div className="panel-head">
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: '4px 10px', alignItems: 'baseline', minWidth: 0 }}>
            {title && <H id={headingId}>{title}</H>}
            {hint && <span className="hint">{hint}</span>}
          </div>
          {actions}
        </div>
      )}
      <div className={flush ? 'panel-flush' : 'panel-body'}>{children}</div>
    </section>
  );
}

export function KV({ rows }: { rows: Array<[label: string, value: ReactNode] | null | false | undefined> }) {
  const shown = rows.filter((r): r is [string, ReactNode] => Array.isArray(r) && r[1] !== null && r[1] !== undefined && r[1] !== '');
  if (shown.length === 0) return <p className="muted">Nothing reported.</p>;
  return (
    <dl className="kv">
      {shown.map(([label, value]) => (
        <div key={label} style={{ display: 'contents' }}>
          <dt>{label}</dt>
          <dd>{value}</dd>
        </div>
      ))}
    </dl>
  );
}

export function Mono({ children, title }: { children: ReactNode; title?: string }) {
  return <span className="mono break" title={title}>{children}</span>;
}

// ---- untrusted JSON, rendered as text ---------------------------------------------------------

function Leaf({ value }: { value: Exclude<Json, Json[] | { [k: string]: Json }> }) {
  if (value === null) return <span className="v lit">null</span>;
  if (typeof value === 'string') {
    const redacted = /^\[(redacted|email|jwt|card|phone|tckn)\]$/.test(value);
    return <span className={`v ${redacted ? 'redacted' : 'str'}`}>{value === '' ? '""' : value}</span>;
  }
  return <span className="v lit">{String(value)}</span>;
}

function Node({ name, value, depth }: { name: string | null; value: Json; depth: number }) {
  const isObj = typeof value === 'object' && value !== null;
  if (!isObj) {
    return (
      <li>
        {name !== null && <span className="k">{name}: </span>}
        <Leaf value={value as string | number | boolean | null} />
      </li>
    );
  }
  const entries: Array<[string, Json]> = Array.isArray(value) ? value.map((v, i) => [String(i), v]) : Object.entries(value);
  if (entries.length === 0) {
    return (
      <li>
        {name !== null && <span className="k">{name}: </span>}
        <span className="v lit">{Array.isArray(value) ? '[]' : '{}'}</span>
      </li>
    );
  }
  if (depth > 8) return <li><span className="k">{name}: </span><span className="v lit">…</span></li>;
  return (
    <li>
      {name !== null && <span className="k">{name}</span>}
      <ul>{entries.map(([k, v]) => <Node key={k} name={k} value={v} depth={depth + 1} />)}</ul>
    </li>
  );
}

/**
 * Attributes and other application-supplied JSON. Values are untrusted: they are rendered as
 * text nodes only, and URLs inside them are deliberately not turned into links.
 */
export function JsonTree({ value, empty = 'None.' }: { value: Json | undefined; empty?: string }) {
  if (value === undefined || value === null) return <p className="muted">{empty}</p>;
  if (typeof value !== 'object') return <div className="tree"><Leaf value={value} /></div>;
  const entries: Array<[string, Json]> = Array.isArray(value) ? value.map((v, i) => [String(i), v]) : Object.entries(value);
  if (entries.length === 0) return <p className="muted">{empty}</p>;
  return (
    <div className="tree">
      <ul style={{ paddingLeft: 0, border: 0, marginLeft: 0 }}>
        {entries.map(([k, v]) => <Node key={k} name={k} value={v} depth={0} />)}
      </ul>
    </div>
  );
}

export function Disclosure({ title, hint, children, defaultOpen = false }: { title: ReactNode; hint?: ReactNode; children: ReactNode; defaultOpen?: boolean }) {
  return (
    <details className="panel disclose" open={defaultOpen || undefined}>
      <summary>
        <span>{title}</span>
        {hint && <span className="hint">{hint}</span>}
      </summary>
      <div className="panel-body">{children}</div>
    </details>
  );
}

// ---- small charts (inline SVG / CSS, no library) ----------------------------------------------

export interface Segment {
  key: string;
  label: string;
  count: number;
  tone: Tone | 'accent' | 'soft' | 'hatched';
  help?: string;
}

/** Part-to-whole bar with a legend that carries every label and number as text. */
export function SegmentBar({ segments, label, showLegend = true }: { segments: Segment[]; label: string; showLegend?: boolean }) {
  const shown = segments.filter((s) => s.count > 0);
  const total = shown.reduce((sum, s) => sum + s.count, 0);
  if (total === 0) return <p className="muted">No data in this window.</p>;
  return (
    <div>
      <div className="segbar" role="img" aria-label={`${label}: ${shown.map((s) => `${s.label} ${fmtInt(s.count)}`).join(', ')}`}>
        {shown.map((s) => (
          <span key={s.key} className={s.tone === 'neutral' ? '' : s.tone} style={{ flexGrow: s.count, flexBasis: 0 }} title={`${s.label}: ${fmtInt(s.count)} (${percent(s.count, total)})`} />
        ))}
      </div>
      {showLegend && (
        <ul className="legend">
          {shown.map((s) => (
            <li key={s.key} title={s.help}>
              <i className={s.tone === 'neutral' ? '' : s.tone} aria-hidden="true" />
              <span>{s.label}</span>
              <b className="num">{fmtInt(s.count)}</b>
              <span className="pct">{percent(s.count, total)}</span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

export function SymbolicationMix({ counts }: { counts: Partial<Record<string, number>> }) {
  const known = SYMBOLICATION_ORDER.filter((s) => (counts[s] ?? 0) > 0).map<Segment>((s) => {
    const tone = symbolicationTone(s);
    const raw = s === 'missing_artifact' || s === 'invalid_artifact' || s === 'failed' || s === 'unsupported';
    return { key: s, label: SYMBOLICATION_LABEL[s], count: counts[s] ?? 0, tone: raw ? 'hatched' : tone, help: SYMBOLICATION_HELP[s] };
  });
  const other = Object.entries(counts)
    .filter(([k, v]) => !(SYMBOLICATION_ORDER as string[]).includes(k) && (v ?? 0) > 0)
    .map<Segment>(([k, v]) => ({ key: k, label: k, count: v ?? 0, tone: 'neutral' }));
  return <SegmentBar label="Symbolication status of error events" segments={[...known, ...other]} />;
}

export interface RowBar {
  key: string;
  label: ReactNode;
  value: number;
  note?: ReactNode;
  hatched?: boolean;
}

/** Horizontal bars for ranked magnitudes; every value is printed. */
export function RowBars({ rows, unit }: { rows: RowBar[]; unit?: string }) {
  const max = Math.max(1, ...rows.map((r) => r.value));
  if (rows.length === 0) return <p className="muted">Nothing reported.</p>;
  return (
    <ul className="rowbars">
      {rows.map((r) => (
        <li key={r.key}>
          <span className="break">{r.label}</span>
          <span className="num">
            <b>{fmtInt(r.value)}</b>{unit ? ` ${unit}` : ''}{r.note ? <span className="muted"> {r.note}</span> : null}
          </span>
          <span className="track" aria-hidden="true"><span className={r.hatched ? 'hatched' : ''} style={{ width: `${(r.value / max) * 100}%` }} /></span>
        </li>
      ))}
    </ul>
  );
}

export function useToggleSet(initial: string[] = []): [Set<string>, (key: string) => void, (keys: string[] | null) => void] {
  const [set, setSet] = useState<Set<string>>(() => new Set(initial));
  const toggle = (key: string) =>
    setSet((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  const replace = (keys: string[] | null) => setSet(new Set(keys ?? []));
  return [set, toggle, replace];
}
