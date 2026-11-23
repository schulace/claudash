// X-axis alignment (design §3.5): points of one message share `n`, so any
// series can be the x-axis for the others. Works on raw points and on
// buckets (which carry `last_n`).
import type { SeriesData } from "../gen/SeriesData";
import type { XAxis } from "../gen/XAxis";
import type { MetricName } from "../gen/MetricName";
import { valueToNumber } from "./values";

export interface Norm {
  name: MetricName;
  ts_ms: number[];
  n: number[];
  /** Null where the message had no step. Always null for buckets. */
  step: (number | null)[];
  v: number[];
  bucketed: boolean;
}

/** Columns in ms with numeric values. Buckets use `avg` (charts) or `last` (progress). */
export function normalize(s: SeriesData, agg: "avg" | "last" = "avg"): Norm {
  if (s.shape === "raw") {
    return {
      name: s.name,
      ts_ms: s.ts_us.map((t) => t / 1000),
      n: s.n.slice(),
      step: s.step.slice(),
      v: s.value.map(valueToNumber),
      bucketed: false,
    };
  }
  return {
    name: s.name,
    ts_ms: s.ts_us.map((t) => t / 1000),
    n: s.last_n.slice(),
    step: s.last_n.map(() => null),
    v: (agg === "avg" ? s.avg : s.last).map(valueToNumber),
    bucketed: true,
  };
}

export interface Aligned {
  /** Sorted, unique x values (seconds for time axes, as uPlot expects). */
  x: number[];
  /** One column per y series, `null` where it has no point at that x. */
  ys: (number | null)[][];
}

/** Index of the last element of sorted `arr` that is ≤ `x`, or −1. */
export function lastAtOrBefore(arr: readonly number[], x: number): number {
  let lo = 0,
    hi = arr.length - 1,
    ans = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (arr[mid]! <= x) {
      ans = mid;
      lo = mid + 1;
    } else hi = mid - 1;
  }
  return ans;
}

export interface AlignOpts {
  /** Map x-series values before plotting (e.g. a unix-seconds field → chart seconds). */
  xTransform?: (x: number) => number;
}

/**
 * Line `ys` up on a shared x-axis:
 * - `time`: each point's timestamp (seconds);
 * - `n`: the message counter;
 * - `step`: the step, falling back to `n` where a message had none;
 * - `series`: the x series' value from the same message, or the latest
 *   before it (as-of join on `n`), so sparse x series still work.
 */
export function align(
  xAxis: XAxis,
  ys: readonly Norm[],
  xSeries?: Norm,
  opts: AlignOpts = {},
): Aligned {
  const rows = new Map<number, (number | null)[]>();
  const put = (x: number, col: number, y: number) => {
    if (!Number.isFinite(x)) return;
    let row = rows.get(x);
    if (!row) {
      row = new Array<number | null>(ys.length).fill(null);
      rows.set(x, row);
    }
    row[col] = Number.isFinite(y) ? y : null;
  };
  let xs: { n: number[]; v: number[] } | null = null;
  if (xAxis.x === "series" && xSeries) {
    const idx = xSeries.n
      .map((_, i) => i)
      .sort((a, b) => xSeries.n[a]! - xSeries.n[b]!);
    xs = { n: idx.map((i) => xSeries.n[i]!), v: idx.map((i) => xSeries.v[i]!) };
  }
  const tx = opts.xTransform ?? ((x: number) => x);
  ys.forEach((s, col) => {
    for (let i = 0; i < s.v.length; i++) {
      let x: number;
      switch (xAxis.x) {
        case "time":
          x = s.ts_ms[i]! / 1000;
          break;
        case "n":
          x = s.n[i]!;
          break;
        case "step":
          x = s.step[i] ?? s.n[i]!;
          break;
        case "series": {
          if (!xs) return;
          const j = lastAtOrBefore(xs.n, s.n[i]!);
          if (j < 0) continue;
          x = tx(xs.v[j]!);
          break;
        }
      }
      put(x, col, s.v[i]!);
    }
  });
  const x = [...rows.keys()].sort((a, b) => a - b);
  const out: (number | null)[][] = ys.map(() =>
    new Array<number | null>(x.length).fill(null),
  );
  x.forEach((xv, i) => {
    const row = rows.get(xv)!;
    row.forEach((y, c) => (out[c]![i] = y));
  });
  return { x, ys: out };
}

/**
 * Debiased exponential moving average (TensorBoard-style) over non-null
 * values. `weight` in [0, 1): 0 = no smoothing.
 */
export function ema(
  ys: readonly (number | null)[],
  weight: number,
): (number | null)[] {
  if (weight <= 0) return ys.slice();
  let last = 0;
  let k = 0;
  return ys.map((y) => {
    if (y === null || !Number.isFinite(y)) return y;
    last = last * weight + (1 - weight) * y;
    k++;
    return last / (1 - Math.pow(weight, k));
  });
}

/** Log-scale charts can't show values ≤ 0. */
export function forLog(ys: readonly (number | null)[]): (number | null)[] {
  return ys.map((y) => (y !== null && y > 0 ? y : null));
}
