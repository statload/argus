import { useMemo, useState } from 'react';
import type { ErrorBucket } from '../api/types';
import { fmtInt, hourLabel } from '../lib/format';

const H = 84;
const TOP = 18; // room for the peak label
const BASE = H - 1;

/**
 * Hourly error occurrences as thin columns (counts per interval, so bars, not a line).
 * One series, so no legend: the panel title names it. Hover or arrow keys read out an hour.
 */
export function ErrorChart({ buckets, basis }: { buckets: ErrorBucket[]; basis?: string }) {
  const [active, setActive] = useState<number | null>(null);
  const { max, total, peak } = useMemo(() => {
    let max = 0;
    let total = 0;
    let peak = 0;
    buckets.forEach((b, i) => {
      total += b.count;
      if (b.count > max) {
        max = b.count;
        peak = i;
      }
    });
    return { max, total, peak };
  }, [buckets]);

  if (buckets.length === 0) return <p className="muted">No data for this window.</p>;

  // Horizontal geometry is in percent so the chart follows its container without a viewBox:
  // bar corners and label text keep their pixel size at any width.
  const step = 100 / buckets.length;
  const barW = step * (buckets.length > 80 ? 0.7 : 0.82);
  const scale = (count: number) => (max === 0 ? 0 : Math.max(count > 0 ? 2 : 0, (count / max) * (BASE - TOP)));
  const shown = active !== null ? buckets[active] : null;
  const move = (delta: number) => setActive((a) => Math.min(buckets.length - 1, Math.max(0, (a ?? (delta > 0 ? -1 : buckets.length)) + delta)));

  return (
    <figure className="chart">
      <svg
        height={H}
        role="img"
        tabIndex={0}
        aria-label={`Error occurrences per hour. ${fmtInt(total)} in total, peak ${fmtInt(max)} at ${hourLabel(buckets[peak]!.hour)}. Use left and right arrow keys to read individual hours.`}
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
          const i = Math.floor(((e.clientX - rect.left) / rect.width) * buckets.length);
          setActive(Math.min(buckets.length - 1, Math.max(0, i)));
        }}
      >
        {buckets.map((b, i) => {
          const h = scale(b.count);
          const x = `${i * step + (step - barW) / 2}%`;
          if (b.count === 0) return <rect key={b.hour} className="bar zero" x={x} y={BASE - 1} width={`${barW}%`} height={1} />;
          // rounded data end; the rounding at the baseline is pushed below the clip edge
          return <rect key={b.hour} className={`bar${i === active ? ' active' : ''}`} x={x} y={BASE - h} width={`${barW}%`} height={h + 4} rx={2} opacity={active === null || i === active ? 1 : 0.45} />;
        })}
        <line className="axis" x1="0" x2="100%" y1={BASE + 0.5} y2={BASE + 0.5} />
        {max > 0 && active === null && (
          <text x={`${peak * step + step / 2}%`} y={BASE - scale(max) - 5} textAnchor={peak > buckets.length * 0.9 ? 'end' : peak < buckets.length * 0.1 ? 'start' : 'middle'}>
            peak {fmtInt(max)}
          </text>
        )}
      </svg>
      <figcaption className="chart-read" aria-live="polite">
        {shown ? (
          <span><b style={{ color: 'var(--ink)' }}>{fmtInt(shown.count)}</b> {shown.count === 1 ? 'occurrence' : 'occurrences'} in the hour from {hourLabel(shown.hour)}</span>
        ) : (
          <span>{hourLabel(buckets[0]!.hour)} to {hourLabel(buckets[buckets.length - 1]!.hour)}</span>
        )}
        <span className="muted">{basis ? `Bucketed by ${basis === 'server received_at' ? 'server receive time' : basis}` : ''}</span>
      </figcaption>
    </figure>
  );
}
