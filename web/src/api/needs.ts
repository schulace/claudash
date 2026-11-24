// "Needs you", once for the whole app: the nav badge and the overview's
// "Needs you" header read the same list, so their counts can't disagree.
import { useMemo, useState } from "react";
import type { AlertView } from "../gen/AlertView";
import type { RunSummary } from "../gen/RunSummary";
import { useWatch } from "./hooks";
import { needsYouSorted, priorityLookup } from "../lib/projects";
import { isSystemRun, NEEDS_YOU_MAX_AGE_MS } from "../lib/status";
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

export interface NeedsYou {
  /** Every run that needs you (all projects but hidden ones), in order. */
  runs: RunSummary[];
  loading: boolean;
}

export function useNeedsYou(): NeedsYou {
  // Hour-aligned, so the query key (and the watch) stays the same for an hour.
  const [after] = useState(() =>
    toRfc3339(
      Math.floor((Date.now() - NEEDS_YOU_MAX_AGE_MS) / 3_600_000) * 3_600_000,
    ),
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
      ),
    [active.data, failed.data, alerts.data, projects.data, now],
  );
  return { runs, loading: active.loading && !active.data };
}
