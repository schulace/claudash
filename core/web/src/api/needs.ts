// "Needs you", once for the whole app: the nav badge, the "All" and "No
// project" chips and the overview's strip all read this list. Which runs
// are in it is the server's call (`RunSummary.needs_you`, design §10); the
// project chips and group headers show the server's per-project count of
// the same flag (`ProjectInfo.needs_you`), so no two places can disagree.
import { useCallback, useMemo } from "react";
import type { RunSummary } from "../gen/RunSummary";
import type { ServerSettings } from "../gen/ServerSettings";
import { useCommand, useWatch } from "./hooks";
import { needsYouSorted, priorityLookup } from "../lib/projects";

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
  const flagged = useWatch({ q: "runs", needs_you: true, limit: 1000 });
  const projects = useWatch({ q: "projects" });
  const runs = useMemo(
    () =>
      needsYouSorted(
        flagged.data?.runs ?? [],
        priorityLookup(projects.data?.projects ?? []),
      ),
    [flagged.data, projects.data],
  );
  return { runs, loading: flagged.loading && !flagged.data };
}

/** The server-wide settings (undefined until the server answers). */
export function useServerSettings(): ServerSettings | undefined {
  return useWatch({ q: "settings" }).data;
}

/** Change the server-wide settings (all devices see the change). */
export function usePutSettings() {
  const cmd = useCommand();
  const { run } = cmd;
  const put = useCallback(
    (s: ServerSettings) => run({ cmd: "put_settings", ...s }),
    [run],
  );
  return { put, pending: cmd.pending, error: cmd.error };
}
