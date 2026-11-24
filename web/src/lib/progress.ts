// Progress bars (design §7), computed in the browser from ordinary series:
// fraction (with nested bars), a weighted linear fit of recent
// (time, fraction) points for the rate, and an ETA with a ± spread.
import type { ProgressDef } from "../gen/ProgressDef";
import type { MetricName } from "../gen/MetricName";
import type { Value } from "../gen/Value";
import { sum, valueToNumber } from "./values";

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
  const extend = (chain: ProgressDef[]): ProgressDef[] => {
    const last = chain[chain.length - 1]!;
    const inner = defs.find(
      (d) => d.within === last.name && !chain.some((c) => c.name === d.name),
    );
    return inner ? extend([...chain, inner]) : chain;
  };
  return extend([top]);
}

/** The series a bar reads: its current, and its total if that's a series. */
const barSeries = (d: ProgressDef): MetricName[] =>
  d.total.from === "series" ? [d.current, d.total.name] : [d.current];

/** Series names a chain needs (current and series totals). */
export function chainSeries(chain: readonly ProgressDef[]): MetricName[] {
  return [...new Set(chain.flatMap(barSeries))];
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
  // Innermost first: each level needs the fraction of the one inside it.
  return chain.reduceRight<BarValue[] | null>((inside, d) => {
    if (!inside) return null;
    const cur = get(d.current);
    const tot = totalOf(d, get);
    if (!Number.isFinite(cur) || !Number.isFinite(tot) || tot <= 0) return null;
    const completed = d.zero_based ? cur : cur - 1;
    const inner = inside[0]?.fraction ?? 0;
    const fraction = clamp01((completed + inner) / tot);
    return [{ def: d, current: cur, total: tot, fraction }, ...inside];
  }, []);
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
  const cols = chainSeries(chain).map((name) => ({
    name,
    c: series.get(name),
  }));
  if (cols.some(({ c }) => !c)) return [];
  const rows = cols
    .flatMap(({ name, c }) =>
      c!.n.map((n, i): Row => ({ n, t: c!.ts_ms[i]!, name, v: c!.v[i]! })),
    )
    .sort((a, b) => a.n - b.n || a.t - b.t);
  // One message (`n`) is one step: its rows update the values together.
  // (The accumulators grow in place: copying them per row would be quadratic
  // over the hundreds of points a chart holds.)
  const steps = rows.reduce<Row[][]>((groups, r) => {
    const last = groups[groups.length - 1];
    if (last && last[0]!.n === r.n) last.push(r);
    else groups.push([r]);
    return groups;
  }, []);
  // Bars whose decrease restarts history: all but the innermost, or the only one.
  const outer = chain.length === 1 ? chain : chain.slice(0, -1);
  type Acc = {
    state: Map<MetricName, number>;
    prevCur: Map<string, number>;
    out: FracPoint[];
  };
  const start: Acc = { state: new Map(), prevCur: new Map(), out: [] };
  return steps.reduce<Acc>((acc, step) => {
    const state = new Map([
      ...acc.state,
      ...step
        .filter((r) => Number.isFinite(r.v))
        .map((r) => [r.name, r.v] as const),
    ]);
    const t = Math.max(...step.map((r) => r.t));
    const vals = chainValues(chain, (m) => state.get(m) ?? NaN);
    if (!vals) return { ...acc, state };
    const cur = (d: ProgressDef) => state.get(d.current)!;
    const restarted = outer.some((d) => {
      const prev = acc.prevCur.get(d.name);
      return prev !== undefined && cur(d) < prev;
    });
    const prevCur = new Map([
      ...acc.prevCur,
      ...outer.map((d) => [d.name, cur(d)] as const),
    ]);
    const out = restarted ? [] : acc.out;
    const f = vals[0]!.fraction;
    const last = out[out.length - 1];
    // Points at the same time: the later message's value wins.
    if (last && last.t === t) last.f = f;
    else out.push({ t, f });
    return { state, prevCur, out };
  }, start).out;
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
  // Just after the last point older than the window.
  const byTime = points.findLastIndex((p) => p.t < tLast - FIT_WINDOW_MS) + 1;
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
  // Weighted points, x relative to the last one.
  const pts = win.map((p) => ({
    w: Math.pow(2, -(tLast - p.t) / half),
    x: p.t - tLast,
    y: p.f,
  }));
  const W = sum(pts.map((p) => p.w));
  const xm = sum(pts.map((p) => p.w * p.x)) / W;
  const ym = sum(pts.map((p) => p.w * p.y)) / W;
  const sxx = sum(pts.map((p) => p.w * (p.x - xm) ** 2));
  const sxy = sum(pts.map((p) => p.w * (p.x - xm) * (p.y - ym)));
  if (sxx <= 0) return null;
  const b = sxy / sxx;
  if (!(b > 0)) return null;
  const a = ym - b * xm; // fitted fraction at tLast
  const ss = sum(pts.map((p) => p.w * (p.y - (a + b * p.x)) ** 2));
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
  // `X` with `X_total` or `total_X`.
  const totals: ProgressDef[] = names
    .filter((x) => !x.endsWith("_total") && !x.startsWith("total_"))
    .map((x) => ({
      x,
      tot: [`${x}_total`, `total_${x}`].find((t) => set.has(t)),
    }))
    .filter(({ tot }) => tot !== undefined)
    .map(({ x, tot }) => ({
      name: x,
      current: x,
      total: { from: "series", name: tot! },
    }));
  // `X.n` or `X.done` with `X.total`.
  const counters: ProgressDef[] = names
    .map((x) => ({ x, m: /^(.*)\.(n|done)$/.exec(x) }))
    .filter(({ m }) => m && set.has(`${m[1]}.total`))
    .map(({ x, m }) => ({
      name: m![1]!,
      current: x,
      total: { from: "series", name: `${m![1]}.total` },
      zero_based: true,
    }));
  const found = [...totals, ...counters];
  const outer = found.find((d) => OUTER_NAMES.test(d.name));
  const nested = found.map((d) =>
    outer && d !== outer && INNER_NAMES.test(d.name)
      ? { ...d, within: outer.name }
      : d,
  );
  // Outer bars first.
  return [
    ...nested.filter((d) => !d.within),
    ...nested.filter((d) => d.within),
  ];
}
