const intFmt = new Intl.NumberFormat('en-US');
const compactFmt = new Intl.NumberFormat('en-US', { notation: 'compact', maximumFractionDigits: 1 });

export function fmtInt(n: number | null | undefined): string {
  return typeof n === 'number' && Number.isFinite(n) ? intFmt.format(n) : '–';
}

export function fmtCompact(n: number | null | undefined): string {
  if (typeof n !== 'number' || !Number.isFinite(n)) return '–';
  return Math.abs(n) < 10000 ? intFmt.format(n) : compactFmt.format(n);
}

export function parseTime(iso: string | null | undefined): number | null {
  if (!iso) return null;
  const t = Date.parse(iso);
  return Number.isNaN(t) ? null : t;
}

/** "42 s ago", "3 min ago", "5 h ago", "12 d ago". Future times read "in 3 min" (client clocks drift). */
export function relTime(iso: string | null | undefined, now: number = Date.now()): string {
  const t = parseTime(iso);
  if (t === null) return '–';
  const diff = now - t;
  const abs = Math.abs(diff);
  let text: string;
  if (abs < 5_000) return 'just now';
  if (abs < 60_000) text = `${Math.round(abs / 1000)} s`;
  else if (abs < 3_600_000) text = `${Math.round(abs / 60_000)} min`;
  else if (abs < 86_400_000) text = `${Math.round(abs / 3_600_000)} h`;
  else text = `${Math.round(abs / 86_400_000)} d`;
  return diff >= 0 ? `${text} ago` : `in ${text}`;
}

const dateTimeFmt = new Intl.DateTimeFormat('en-GB', {
  day: '2-digit', month: 'short', year: 'numeric', hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false, timeZoneName: 'short',
});
const shortDateFmt = new Intl.DateTimeFormat('en-GB', { day: '2-digit', month: 'short', hour: '2-digit', minute: '2-digit', hour12: false });
const hourFmt = new Intl.DateTimeFormat('en-GB', { day: '2-digit', month: 'short', hour: '2-digit', minute: '2-digit', hour12: false });

export function absTime(iso: string | null | undefined): string {
  const t = parseTime(iso);
  return t === null ? '–' : dateTimeFmt.format(t);
}
export function shortTime(iso: string | null | undefined): string {
  const t = parseTime(iso);
  return t === null ? '–' : shortDateFmt.format(t);
}
export function hourLabel(iso: string): string {
  const t = parseTime(iso);
  return t === null ? iso : hourFmt.format(t);
}

/** Wall clock with milliseconds, local time: `10:00:02.340`. */
export function clockTime(iso: string | null | undefined): string {
  const t = parseTime(iso);
  if (t === null) return '–';
  const d = new Date(t);
  const two = (n: number) => String(n).padStart(2, '0');
  return `${two(d.getHours())}:${two(d.getMinutes())}:${two(d.getSeconds())}.${String(d.getMilliseconds()).padStart(3, '0')}`;
}

export function fmtDuration(ms: number | null | undefined): string {
  if (typeof ms !== 'number' || !Number.isFinite(ms)) return '–';
  if (ms < 1) return '<1 ms';
  if (ms < 1000) return `${Math.round(ms)} ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(ms < 10_000 ? 2 : 1)} s`;
  const minutes = Math.floor(ms / 60_000);
  const seconds = Math.round((ms % 60_000) / 1000);
  if (minutes < 60) return `${minutes} min ${seconds} s`;
  return `${Math.floor(minutes / 60)} h ${minutes % 60} min`;
}

/** Offset from the start of a session or trace: `+0:12.340`, `+1:02:03.000`. */
export function fmtOffset(ms: number): string {
  const sign = ms < 0 ? '−' : '+';
  const abs = Math.abs(Math.round(ms));
  const h = Math.floor(abs / 3_600_000);
  const m = Math.floor((abs % 3_600_000) / 60_000);
  const s = Math.floor((abs % 60_000) / 1000);
  const frac = String(abs % 1000).padStart(3, '0');
  const two = (n: number) => String(n).padStart(2, '0');
  return h > 0 ? `${sign}${h}:${two(m)}:${two(s)}.${frac}` : `${sign}${m}:${two(s)}.${frac}`;
}

export function fmtAge(seconds: number | null | undefined): string {
  if (typeof seconds !== 'number' || !Number.isFinite(seconds)) return '–';
  return fmtDuration(seconds * 1000);
}

/**
 * Short form of an id for tight spaces: the tail, because UUIDv7 ids created close together share
 * their (timestamp) prefix and would all look the same. The full id belongs in a title or link.
 */
export function shortId(id: string | null | undefined, length = 8): string {
  if (!id) return '–';
  return id.length > length ? id.slice(-length) : id;
}

export function fmtBytes(n: number | null | undefined): string {
  if (typeof n !== 'number' || !Number.isFinite(n)) return '–';
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KiB`;
  return `${(n / 1024 / 1024).toFixed(1)} MiB`;
}

export function percent(part: number, whole: number): string {
  if (!(whole > 0)) return '–';
  const v = (part / whole) * 100;
  return `${v >= 10 || v === 0 ? v.toFixed(0) : v.toFixed(1)}%`;
}

export function plural(n: number, one: string, many = `${one}s`): string {
  return `${fmtInt(n)} ${n === 1 ? one : many}`;
}

/** A whole number of seconds in its largest exact unit: `90 s`, `5 min`, `2 h`, `1 d`. */
export function fmtSeconds(seconds: number | null | undefined): string {
  if (typeof seconds !== 'number' || !Number.isFinite(seconds)) return '–';
  if (seconds !== 0 && seconds % 86_400 === 0) return `${fmtInt(seconds / 86_400)} d`;
  if (seconds !== 0 && seconds % 3600 === 0) return `${fmtInt(seconds / 3600)} h`;
  if (seconds !== 0 && seconds % 60 === 0) return `${fmtInt(seconds / 60)} min`;
  return `${fmtInt(seconds)} s`;
}
