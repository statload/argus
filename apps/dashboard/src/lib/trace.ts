import type { TimelineEvent, TraceSpan } from '../api/types';

export interface WaterfallRow {
  span: TraceSpan;
  depth: number;
  /** Milliseconds from the start of the trace. */
  startMs: number;
  durationMs: number;
  /** False when the span carries no duration; the bar is then drawn as a point. */
  hasDuration: boolean;
  missingParent: boolean;
  isError: boolean;
  errorEvents: TimelineEvent[];
  /** `client` for device/browser platforms, `server` for node. */
  side: 'client' | 'server' | 'unknown';
}

export interface Waterfall {
  rows: WaterfallRow[];
  /** Total extent in ms (at least 1). */
  totalMs: number;
  startAt: number | null;
  missingParents: number;
  errorSpans: number;
}

export function spanStart(span: TimelineEvent): number {
  // `span.start` is explicit for kind=span. Network events only carry occurred_at.
  const explicit = span.span?.start ? Date.parse(span.span.start) : NaN;
  if (!Number.isNaN(explicit)) return explicit;
  return Date.parse(span.occurred_at);
}

export function platformSide(platform: string | undefined | null): WaterfallRow['side'] {
  if (!platform) return 'unknown';
  return platform === 'node' ? 'server' : 'client';
}

function isErrorEvent(e: TimelineEvent): boolean {
  return e.kind === 'error' || e.kind === 'crash';
}

export function spanIsError(span: TraceSpan): boolean {
  return span.outcome === 'error' || span.outcome === 'timeout' || span.span?.status === 'error' || (span.events ?? []).some(isErrorEvent);
}

const MAX_DEPTH = 64;

/** Flattens the server's span tree into waterfall rows in display order (parents before children). */
export function buildWaterfall(spans: TraceSpan[]): Waterfall {
  const rows: Array<Omit<WaterfallRow, 'startMs'> & { startAbs: number }> = [];
  const visit = (span: TraceSpan, depth: number) => {
    const duration = typeof span.duration_ms === 'number' && span.duration_ms >= 0 ? span.duration_ms : 0;
    rows.push({
      span,
      depth,
      startAbs: spanStart(span),
      durationMs: duration,
      hasDuration: typeof span.duration_ms === 'number',
      missingParent: span.missing_parent === true,
      isError: spanIsError(span),
      errorEvents: (span.events ?? []).filter(isErrorEvent),
      side: platformSide(span.platform),
    });
    if (depth >= MAX_DEPTH) return;
    const children = [...(span.children ?? [])].sort((a, b) => spanStart(a) - spanStart(b));
    for (const child of children) visit(child, depth + 1);
  };
  for (const root of [...spans].sort((a, b) => spanStart(a) - spanStart(b))) visit(root, 0);

  const starts = rows.map((r) => r.startAbs).filter((t) => !Number.isNaN(t));
  const startAt = starts.length > 0 ? Math.min(...starts) : null;
  const end = rows.reduce((max, r) => (Number.isNaN(r.startAbs) ? max : Math.max(max, r.startAbs + r.durationMs)), startAt ?? 0);
  const totalMs = Math.max(1, startAt === null ? 1 : end - startAt);

  return {
    rows: rows.map(({ startAbs, ...r }) => ({ ...r, startMs: startAt === null || Number.isNaN(startAbs) ? 0 : startAbs - startAt })),
    totalMs,
    startAt,
    missingParents: rows.filter((r) => r.missingParent).length,
    errorSpans: rows.filter((r) => r.isError).length,
  };
}

/** Round tick positions for the waterfall axis. */
export function axisTicks(totalMs: number, target = 4): number[] {
  if (!(totalMs > 0)) return [0];
  const rough = totalMs / target;
  const pow = Math.pow(10, Math.floor(Math.log10(rough)));
  const step = [1, 2, 5, 10].map((m) => m * pow).find((s) => s >= rough) ?? 10 * pow;
  const ticks: number[] = [];
  for (let t = 0; t <= totalMs + 1e-9; t += step) ticks.push(Math.round(t * 1000) / 1000);
  return ticks;
}
