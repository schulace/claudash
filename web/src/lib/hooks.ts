import { useEffect, useMemo, useState } from "react";
import type { RunSummary } from "../gen/RunSummary";
import type { View } from "../gen/View";
import type { MetricName } from "../gen/MetricName";
import type { SeriesData } from "../gen/SeriesData";
import type { ProgressDef } from "../gen/ProgressDef";
import { useWatch } from "../api/hooks";
import { resolveView, type ResolvedView } from "./views";
import {
  chainFrom,
  chainFromLatest,
  chainSeries,
  estimate,
  progressHistory,
  topBars,
  type BarValue,
  type Cols,
  type Estimate,
  type FracPoint,
} from "./progress";
import { normalize } from "./align";
import { toRfc3339 } from "./time";

/** Current time, re-rendering every `ms`. */
export function useNow(ms = 1000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), ms);
    return () => clearInterval(t);
  }, [ms]);
  return now;
}

const EMPTY_VIEWS: View[] = [];

/** All saved views (one shared watch). */
export function useViews(): View[] {
  const w = useWatch({ q: "views", scope: null });
  return w.data?.views ?? EMPTY_VIEWS;
}

export function useResolvedView(
  run: RunSummary | undefined,
  seriesNames: readonly MetricName[] = [],
): ResolvedView | undefined {
  const views = useViews();
  const latestKey = run ? Object.keys(run.latest).join(",") : "";
  const namesKey = seriesNames.join(",");
  // Re-resolve when the views or the set of series change, not on every value.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  return useMemo(
    () =>
      run ? resolveView(views, run.run, seriesNames, run.latest) : undefined,
    [views, run?.run, latestKey, namesKey],
  );
}

/** Start of the recent window for ETA fits, rounded so watches are shared. */
function recentFrom(): string {
  const step = 5 * 60_000;
  return toRfc3339(Math.floor((Date.now() - 30 * 60_000) / step) * step);
}

export interface ProgressState {
  chain: ProgressDef[];
  /** From `latest` (always available). */
  values: BarValue[] | null;
  history: FracPoint[];
  estimate: Estimate | null;
}

export function colsOf(
  series: readonly SeriesData[] | undefined,
  agg: "avg" | "last" = "last",
): Map<MetricName, Cols> {
  return new Map(
    (series ?? [])
      .map((s) => normalize(s, agg))
      .map((n): [MetricName, Cols] => [
        n.name,
        { ts_ms: n.ts_ms, n: n.n, v: n.v },
      ]),
  );
}

/**
 * The main progress bar of a run: values from `latest`, and the ETA from a
 * live watch of the bar's series over the recent window.
 */
export function useProgress(
  run: RunSummary | undefined,
  view: ResolvedView | undefined,
  top?: ProgressDef,
  enabled = true,
): ProgressState | null {
  const tops = view ? topBars(view.progress) : [];
  const main = top ?? tops[0];
  const chain = useMemo(
    () => (view && main ? chainFrom(view.progress, main) : []),
    [view, main],
  );
  const names = chainSeries(chain);
  const [from] = useState(recentFrom);
  const live =
    enabled &&
    run !== undefined &&
    chain.length > 0 &&
    run.status !== "done" &&
    run.status !== "error";
  const w = useWatch(
    live ? { q: "series", run: run.run, names, from, max_points: 600 } : null,
  );
  const now = useNow(5000);
  const history = useMemo(
    () => (w.data ? progressHistory(chain, colsOf(w.data.series)) : []),
    [w.data, chain],
  );
  if (!run || chain.length === 0) return null;
  const values = chainFromLatest(chain, run.latest);
  return {
    chain,
    values,
    history,
    estimate: live ? estimate(history, now) : null,
  };
}
