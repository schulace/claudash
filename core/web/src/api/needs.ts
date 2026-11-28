// "Needs you", once for the whole app: the nav badge, the project chips and
// the overview's "Needs you" all read this list, so their counts can't
// disagree. (The server's per-project `needs_you` has no age limit.)
import { useMemo } from "react";
import type { AlertView } from "../gen/AlertView";
import type { RunSummary } from "../gen/RunSummary";
import { useWatch } from "./hooks";
import { needsYouSorted, priorityLookup } from "../lib/projects";
import { DEFAULT_NEEDS_YOU_MAX_AGE_H, isSystemRun } from "../lib/status";
import { stored } from "../lib/stored";
import { toRfc3339 } from "../lib/time";
import { useNow } from "../lib/hooks";

/** Runs with an alert that's open (pending or firing) and not acknowledged. */
export function alertedRuns(alerts: readonly AlertView[]): Set<string> {
  return new Set(
    alerts.filter((a) => a.state !== "resolved" && !a.acked).map((a) => a.run),
  );
}

/** Active runs plus recent errors, by id (a run is in one list at a time). */
export function mergeRuns(
  ...lists: (readonly RunSummary[] | undefined)[]
): RunSummary[] {
  const m = new Map<number, RunSummary>();
  // Later lists win for a run in several.
  return [
    ...new Map(lists.flatMap((l) => l ?? []).map((r) => [r.id, r])).values(),
  ];
}

/** Hours (maybe fractional) an error or lost run stays in "Needs you" (Settings, per browser). */
export const needsYouMaxAge = stored<number>(
  "claudash.needs_you_max_age_h",
  (raw) => {
    const h = Number(raw);
    return raw !== null && Number.isFinite(h) && h > 0
      ? h
      : DEFAULT_NEEDS_YOU_MAX_AGE_H;
  },
  (h) => (h === DEFAULT_NEEDS_YOU_MAX_AGE_H ? null : String(h)),
);

/** The age limit in ms; re-renders when Settings changes it. */
export function useNeedsYouMaxAgeMs(): number {
  return needsYouMaxAge.use() * 3_600_000;
}

/** How many of `runs` are in each project (`null`: no project). */
export function countByProject(
  runs: readonly RunSummary[],
): Map<string | null, number> {
  return runs.reduce(
    (m, r) => m.set(r.project, (m.get(r.project) ?? 0) + 1),
    new Map<string | null, number>(),
  );
}

export interface NeedsYou {
  /** Every run that needs you (all projects but hidden ones), in order. */
  runs: RunSummary[];
  loading: boolean;
}

export function useNeedsYou(): NeedsYou {
  const maxAgeMs = useNeedsYouMaxAgeMs();
  // Hour-aligned, so the query key (and the watch) stays the same while
  // the page is open; the age limit then picks the recent errors.
  const after = useMemo(
    () =>
      toRfc3339(Math.floor((Date.now() - maxAgeMs) / 3_600_000) * 3_600_000),
    [maxAgeMs],
  );
  const active = useWatch({ q: "runs", active: true });
  const failed = useWatch({
    q: "runs",
    status: ["error"],
    last_seen_after: after,
    limit: 200,
  });
  const alerts = useWatch({ q: "alerts", open_only: true });
  const projects = useWatch({ q: "projects" });
  const now = useNow(10_000);
  const runs = useMemo(
    () =>
      needsYouSorted(
        mergeRuns(failed.data?.runs, active.data?.runs).filter(
          (r) => !isSystemRun(r),
        ),
        priorityLookup(projects.data?.projects ?? []),
        now,
        false,
        alertedRuns(alerts.data?.alerts ?? []),
        maxAgeMs,
      ),
    [active.data, failed.data, alerts.data, projects.data, now, maxAgeMs],
  );
  return { runs, loading: active.loading && !active.data };
}
