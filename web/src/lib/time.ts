import { sum } from "./values";

// Time helpers. Wire timestamps are RFC 3339 strings with an offset (possibly
// with up to nanosecond fractions); chart times are integer microseconds.

/** RFC 3339 → milliseconds since the epoch (NaN if unparseable). */
export function parseTs(s: string): number {
  // Date.parse handles at most millisecond fractions everywhere; trim the rest.
  const trimmed = s.replace(/(\.\d{3})\d+/, "$1");
  return Date.parse(trimmed);
}

export function toRfc3339(ms: number): string {
  return new Date(ms).toISOString();
}

const UNIT_MS: { [k: string]: number } = {
  ns: 1e-6,
  nsec: 1e-6,
  us: 1e-3,
  usec: 1e-3,
  µs: 1e-3,
  ms: 1,
  msec: 1,
  millis: 1,
  s: 1e3,
  sec: 1e3,
  secs: 1e3,
  second: 1e3,
  seconds: 1e3,
  m: 6e4,
  min: 6e4,
  mins: 6e4,
  minute: 6e4,
  minutes: 6e4,
  h: 3.6e6,
  hr: 3.6e6,
  hrs: 3.6e6,
  hour: 3.6e6,
  hours: 3.6e6,
  d: 8.64e7,
  day: 8.64e7,
  days: 8.64e7,
  w: 6.048e8,
  week: 6.048e8,
  weeks: 6.048e8,
  M: 2.63e9,
  month: 2.63e9,
  months: 2.63e9,
  y: 3.15576e10,
  year: 3.15576e10,
  years: 3.15576e10,
};

/** humantime duration (`"1h 30m"`, `"250ms"`, `"2days 3h"`) → ms, or NaN. */
export function parseDuration(s: string): number {
  const re = /(\d+(?:\.\d+)?)\s*([a-zA-Zµ]+)/g;
  const parts = [...s.matchAll(re)].map((m) => ({
    text: m[0],
    ms: Number(m[1]) * (UNIT_MS[m[2]!] ?? NaN),
  }));
  // Every part a known unit (else NaN), and nothing else in the string.
  const rest = parts.reduce((r, p) => r.replace(p.text, ""), s);
  return parts.length && rest.trim() === "" ? sum(parts.map((p) => p.ms)) : NaN;
}

/** ms → humantime string the server accepts (`"1h 30m"`). */
export function toDurationString(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s === 0) return `${Math.max(0, Math.round(ms))}ms`;
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = s % 60;
  const parts: string[] = [];
  if (d) parts.push(`${d}d`);
  if (h) parts.push(`${h}h`);
  if (m) parts.push(`${m}m`);
  if (sec) parts.push(`${sec}s`);
  return parts.join(" ");
}

/** Short human duration: `850ms`, `12s`, `4m 05s`, `2h 10m`, `3d 4h`. */
export function formatDuration(ms: number): string {
  if (!Number.isFinite(ms)) return "–";
  const neg = ms < 0;
  const a = Math.abs(ms);
  let out: string;
  if (a < 1000) out = `${Math.round(a)}ms`;
  else if (a < 60_000)
    out = `${a < 10_000 ? (a / 1000).toFixed(1) : Math.round(a / 1000)}s`;
  else if (a < 3_600_000) {
    const m = Math.floor(a / 60_000);
    const s = Math.floor((a % 60_000) / 1000);
    out = `${m}m ${String(s).padStart(2, "0")}s`;
  } else if (a < 86_400_000) {
    const h = Math.floor(a / 3_600_000);
    const m = Math.floor((a % 3_600_000) / 60_000);
    out = `${h}h ${String(m).padStart(2, "0")}m`;
  } else {
    const d = Math.floor(a / 86_400_000);
    const h = Math.floor((a % 86_400_000) / 3_600_000);
    out = `${d}d ${h}h`;
  }
  return neg ? `-${out}` : out;
}

/** Coarse duration for ETAs: `~42 min`, `~3 h 10 min`, `<1 min`. */
export function formatEta(ms: number): string {
  if (!Number.isFinite(ms)) return "–";
  if (ms < 60_000) return "<1 min";
  const min = Math.round(ms / 60_000);
  if (min < 60) return `~${min} min`;
  const h = Math.floor(min / 60);
  const m = min % 60;
  if (h < 48) return m ? `~${h} h ${m} min` : `~${h} h`;
  return `~${Math.round(h / 24)} d`;
}

/** Spread in the same coarse units: `±5 min`, `±1 h`. */
export function formatSpread(ms: number): string {
  if (!Number.isFinite(ms)) return "";
  if (ms < 60_000) return `±${Math.max(1, Math.round(ms / 1000))}s`;
  const min = Math.round(ms / 60_000);
  if (min < 90) return `±${min} min`;
  return `±${Math.round(min / 60)} h`;
}

function sameDay(a: Date, b: Date) {
  return (
    a.getFullYear() === b.getFullYear() &&
    a.getMonth() === b.getMonth() &&
    a.getDate() === b.getDate()
  );
}

/** Wall-clock time: `14:20` today, `Tue 14:20` this week, else `Nov 24 14:20`. */
export function formatClock(
  ms: number,
  now: number = Date.now(),
  seconds = false,
): string {
  if (!Number.isFinite(ms)) return "–";
  const d = new Date(ms);
  const n = new Date(now);
  const hm = d.toLocaleTimeString(undefined, {
    hour: "2-digit",
    minute: "2-digit",
    ...(seconds ? { second: "2-digit" } : {}),
    hour12: false,
  });
  if (sameDay(d, n)) return hm;
  if (Math.abs(ms - now) < 6 * 86_400_000)
    return `${d.toLocaleDateString(undefined, { weekday: "short" })} ${hm}`;
  return `${d.toLocaleDateString(undefined, { month: "short", day: "numeric" })} ${hm}`;
}

export function formatDateTime(ms: number): string {
  if (!Number.isFinite(ms)) return "–";
  return new Date(ms).toLocaleString(undefined, { hour12: false });
}

/** "3m 05s ago" style. */
export function formatAgo(ms: number, now: number = Date.now()): string {
  return `${formatDuration(Math.max(0, now - ms))} ago`;
}
