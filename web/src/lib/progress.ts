// Progress bars (design §7), computed in the browser from ordinary series:
// fraction (with nested bars), a weighted linear fit of recent
// (time, fraction) points for the rate, and an ETA with a ± spread.
import type { ProgressDef } from "../gen/ProgressDef";
import type { MetricName } from "../gen/MetricName";
import type { Value } from "../gen/Value";
import { valueToNumber } from "./values";

/** Fit window: the last 10 minutes or the last 20 points, whichever covers more. */
export const FIT_WINDOW_MS = 10 * 60_000;
export const FIT_MIN_WINDOW_POINTS = 20;
export const FIT_MIN_POINTS = 3;

// ------------------------------------------------------------ structure

/** Top-level bars: no `within`, or `within` names a bar that doesn't exist. */
export function topBars(defs: readonly ProgressDef[]): ProgressDef[] {
  const names = new Set(defs.map((d) => d.name));
  return defs.filter((d) => !d.within || !names.has(d.within));
}

/** `top` and its nested bars, outermost first (the first inner bar at each level). */
export function chainFrom(
  defs: readonly ProgressDef[],
  top: ProgressDef,
): ProgressDef[] {
  const chain = [top];
  const seen = new Set([top.name]);
  for (;;) {
    const last = chain[chain.length - 1]!;
    const inner = defs.find((d) => d.within === last.name && !seen.has(d.name));
    if (!inner) return chain;
    chain.push(inner);
    seen.add(inner.name);
  }
}

/** Series names a chain needs (current and series totals). */
export function chainSeries(chain: readonly ProgressDef[]): MetricName[] {
  const out = new Set<MetricName>();
  for (const d of chain) {
    out.add(d.current);
    if (d.total.from === "series") out.add(d.total.name);
  }
  return [...out];
}

export interface BarValue {
  def: ProgressDef;
  current: number;
  total: number;
  /** This bar's fraction, refined by its inner bars. */
  fraction: number;
}

function totalOf(d: ProgressDef, get: (n: MetricName) => number): number {
  return d.total.from === "const" ? d.total.value : get(d.total.name);
}

const clamp01 = (x: number) => Math.min(1, Math.max(0, x));

/**
 * Fractions along a chain. Each level: `(completed + inner) / total`, where
 * `completed` is `current` (zero-based) or `current − 1` (1-based) and
 * `inner` is the next bar's fraction (0 for the innermost):
 * `(epoch − 1 + batch / batches) / epochs`. Returns null if a value is missing.
 */
export function chainValues(
  chain: readonly ProgressDef[],
  get: (n: MetricName) => number,
): BarValue[] | null {
  const vals: BarValue[] = [];
  let inner = 0;
  for (let i = chain.length - 1; i >= 0; i--) {
    const d = chain[i]!;
    const cur = get(d.current);
    const tot = totalOf(d, get);
    if (!Number.isFinite(cur) || !Number.isFinite(tot) || tot <= 0) return null;
    const completed = d.zero_based ? cur : cur - 1;
    const f = clamp01((completed + inner) / tot);
    vals.unshift({ def: d, current: cur, total: tot, fraction: f });
    inner = f;
  }
  return vals;
}

/** Bar values from a run's `latest` map. */
export function chainFromLatest(
  chain: readonly ProgressDef[],
  latest: { [k: MetricName]: Value },
): BarValue[] | null {
  return chainValues(chain, (n) => valueToNumber(latest[n]));
}

// ------------------------------------------------------------ history

/** One series as plain columns (ms times). */
export interface Cols {
  ts_ms: readonly number[];
  n: readonly number[];
  v: readonly number[];
}

export interface FracPoint {
  t: number;
  f: number;
}

/**
 * (time, fraction) points of a chain, lined up by message counter `n`
 * (as-of: each series keeps its latest value). History restarts when an
 * outer bar's `current` goes down.
 */
export function progressHistory(
  chain: readonly ProgressDef[],
  series: ReadonlyMap<MetricName, Cols>,
): FracPoint[] {
  type Row = { n: number; t: number; name: MetricName; v: number };
  const rows: Row[] = [];
  for (const name of chainSeries(chain)) {
    const c = series.get(name);
    if (!c) return [];
    for (let i = 0; i < c.n.length; i++)
      rows.push({ n: c.n[i]!, t: c.ts_ms[i]!, name, v: c.v[i]! });
  }
  rows.sort((a, b) => a.n - b.n || a.t - b.t);
  const state = new Map<MetricName, number>();
  // Bars whose decrease restarts history: all but the innermost, or the only one.
  const outer = chain.length === 1 ? chain : chain.slice(0, -1);
  const prevCur = new Map<string, number>();
  let out: FracPoint[] = [];
  let i = 0;
  while (i < rows.length) {
    const n = rows[i]!.n;
    let t = rows[i]!.t;
    while (i < rows.length && rows[i]!.n === n) {
      const r = rows[i]!;
      if (Number.isFinite(r.v)) state.set(r.name, r.v);
      t = Math.max(t, r.t);
      i++;
    }
    const vals = chainValues(chain, (m) => state.get(m) ?? NaN);
    if (!vals) continue;
    for (const d of outer) {
      const cur = state.get(d.current)!;
      const prev = prevCur.get(d.name);
      if (prev !== undefined && cur < prev) out = [];
      prevCur.set(d.name, cur);
    }
    const f = vals[0]!.fraction;
    const last = out[out.length - 1];
    if (last && last.t === t) last.f = f;
    else out.push({ t, f });
  }
  return out;
}

// ------------------------------------------------------------ rate and ETA

export interface Estimate {
  /** Fraction per millisecond. */
  rate: number;
  /** Latest observed fraction. */
  fraction: number;
  /** Absolute time (ms) when 100% is expected. */
  eta: number;
  /** ms still to go from `now`. */
  remaining: number;
  /** ± ms, from the fit's residuals and slope error. */
  spread: number;
  /** The fitted line: f(t) = f0 + rate * (t − t0). */
  t0: number;
  f0: number;
  /** Points the fit used. */
  used: number;
}

/** Index of the first point in the fit window. */
export function fitWindowStart(points: readonly FracPoint[]): number {
  if (points.length === 0) return 0;
  const tLast = points[points.length - 1]!.t;
  let byTime = points.length;
  while (byTime > 0 && points[byTime - 1]!.t >= tLast - FIT_WINDOW_MS) byTime--;
  const byCount = Math.max(0, points.length - FIT_MIN_WINDOW_POINTS);
  return Math.min(byTime, byCount);
}

/**
 * Weighted linear fit over the recent window (recent points weigh more:
 * the weight halves every half window). No estimate with fewer than 3
 * points or a rate ≤ 0.
 */
export function estimate(
  points: readonly FracPoint[],
  now: number = Date.now(),
): Estimate | null {
  const start = fitWindowStart(points);
  const win = points.slice(start);
  const k = win.length;
  if (k < FIT_MIN_POINTS) return null;
  const tLast = win[k - 1]!.t;
  const span = tLast - win[0]!.t;
  if (span <= 0) return null;
  const half = span / 2;
  let W = 0,
    sx = 0,
    sy = 0;
  const w: number[] = [];
  for (const p of win) {
    const wi = Math.pow(2, -(tLast - p.t) / half);
    w.push(wi);
    W += wi;
    sx += wi * (p.t - tLast);
    sy += wi * p.f;
  }
  const xm = sx / W,
    ym = sy / W;
  let sxx = 0,
    sxy = 0;
  win.forEach((p, i) => {
    const dx = p.t - tLast - xm;
    sxx += w[i]! * dx * dx;
    sxy += w[i]! * dx * (p.f - ym);
  });
  if (sxx <= 0) return null;
  const b = sxy / sxx;
  if (!(b > 0)) return null;
  const a = ym - b * xm; // fitted fraction at tLast
  let ss = 0;
  win.forEach((p, i) => {
    const r = p.f - (a + b * (p.t - tLast));
    ss += w[i]! * r * r;
  });
  const sigma2 = (ss / W) * (k / Math.max(1, k - 2));
  const seB = Math.sqrt(sigma2 / sxx);
  const fraction = win[k - 1]!.f;
  const remaining = fraction >= 1 ? 0 : (1 - fraction) / b;
  const spread =
    fraction >= 1
      ? 0
      : Math.sqrt(sigma2 / (b * b) + ((remaining * seB) / b) ** 2);
  return {
    rate: b,
    fraction,
    eta: now + remaining,
    remaining,
    spread,
    t0: tLast,
    f0: a,
    used: k,
  };
}

// ------------------------------------------------------------ suggestions

const INNER_NAMES =
  /^(batch|batches|step|steps|iter|iters|it|minibatch|sample|samples)$/;
const OUTER_NAMES = /^(epoch|epochs|round|rounds|stage|phase_n)$/;

/**
 * Default bars guessed from series names (shown as guesses, never saved
 * automatically): `X` + `X_total` / `total_X`; tqdm `X.n` + `X.total`;
 * `X.done` + `X.total` (Claude Code's `todo.done` / `todo.total`).
 */
export function suggestProgress(names: readonly MetricName[]): ProgressDef[] {
  const set = new Set(names);
  const out: ProgressDef[] = [];
  for (const x of names) {
    if (x.endsWith("_total") || x.startsWith("total_")) continue;
    const tot = set.has(`${x}_total`)
      ? `${x}_total`
      : set.has(`total_${x}`)
        ? `total_${x}`
        : null;
    if (tot)
      out.push({ name: x, current: x, total: { from: "series", name: tot } });
  }
  for (const x of names) {
    const m = /^(.*)\.(n|done)$/.exec(x);
    if (m && set.has(`${m[1]}.total`)) {
      out.push({
        name: m[1]!,
        current: x,
        total: { from: "series", name: `${m[1]}.total` },
        zero_based: true,
      });
    }
  }
  const outer = out.find((d) => OUTER_NAMES.test(d.name));
  if (outer) {
    for (const d of out)
      if (d !== outer && INNER_NAMES.test(d.name)) d.within = outer.name;
  }
  // Outer bars first.
  return [...out.filter((d) => !d.within), ...out.filter((d) => d.within)];
}
