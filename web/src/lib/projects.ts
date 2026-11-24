// Projects, drill-down and priorities (design §7a): pure helpers for the
// overview's URL state, filter composition and ordering. Unit-tested.
import type { ProjectInfo } from "../gen/ProjectInfo";
import type { ProjectPriority } from "../gen/ProjectPriority";
import type { RunFilter } from "../gen/RunFilter";
import type { RunSummary } from "../gen/RunSummary";
import type { RunRef } from "../gen/RunRef";
import { wantsYou } from "./status";
import { parseTs } from "./time";
import type { OverviewPrefs } from "./viewprefs";

export const PRIORITIES: readonly ProjectPriority[] = [
  "pinned",
  "high",
  "normal",
  "low",
  "hidden",
];
export const PRIORITY_RANK: { [P in ProjectPriority]: number } = {
  pinned: 0,
  high: 1,
  normal: 2,
  low: 3,
  hidden: 4,
};
export const PRIORITY_MARK: { [P in ProjectPriority]: string } = {
  pinned: "📌",
  high: "▲",
  normal: "",
  low: "▽",
  hidden: "⊘",
};

/** URL value for "runs without a project" (project ids never start with `~`). */
export const NO_PROJECT = "~none";

export interface OverviewState {
  /** A project id, `NO_PROJECT`, or null for all projects. */
  project: string | null;
  /** Focus: only this run and its subtree. */
  under: RunRef | null;
  /** Group the run tree by project. */
  group: boolean;
  /** Also show archived runs and projects. */
  archived: boolean;
}

export const DEFAULT_STATE: OverviewState = {
  project: null,
  under: null,
  group: false,
  archived: false,
};

/** The overview's view options (kept in React state, not the URL). */
export const OVERVIEW_PREF_KEYS = ["group", "archived"] as const;

/**
 * The overview's state: what you're looking at from the URL (`project`,
 * `under`), view options from `prefs`.
 */
export function parseOverviewState(
  params: URLSearchParams,
  prefs: OverviewPrefs = { group: false, archived: false },
): OverviewState {
  const project = params.get("project");
  const under = params.get("under");
  return {
    project: project ? project : null,
    under: under ? under : null,
    group: prefs.group,
    archived: prefs.archived,
  };
}

/** The view options part of a state. */
export function overviewPrefs(s: OverviewState): OverviewPrefs {
  return { group: s.group, archived: s.archived };
}

/**
 * Search string (without `?`) for what you're looking at, keeping unrelated
 * params; empty values are left out. View options never go in the URL.
 */
export function overviewSearch(
  state: Pick<OverviewState, "project" | "under">,
  keep?: URLSearchParams,
): string {
  const p = new URLSearchParams(keep);
  for (const k of ["project", "under"]) p.delete(k);
  if (state.project) p.set("project", state.project);
  if (state.under) p.set("under", state.under);
  return p.toString();
}

export function overviewHref(state: Partial<OverviewState>): string {
  const s = overviewSearch({ ...DEFAULT_STATE, ...state });
  return s ? `/?${s}` : "/";
}

/** Server-side part of the filter (a project id; `NO_PROJECT` can't be asked for). */
export function composeFilter(
  state: OverviewState,
  base: RunFilter,
): RunFilter {
  const f: RunFilter = { ...base };
  if (state.project && state.project !== NO_PROJECT) f.project = state.project;
  if (state.under) f.descendants_of = state.under;
  if (state.archived) f.archived = "include";
  return f;
}

/** Client-side part: "no project", and checking replies against the state (live updates). */
export function matchesState(
  state: OverviewState,
  r: RunSummary,
  isUnder?: (r: RunSummary) => boolean,
): boolean {
  if (state.project === NO_PROJECT && r.project !== null) return false;
  if (
    state.project &&
    state.project !== NO_PROJECT &&
    r.project !== state.project
  )
    return false;
  if (state.under && r.run !== state.under && isUnder && !isUnder(r))
    return false;
  return true;
}

/** Is `r` in the subtree of `root`, following owners through `byRef`? */
export function isDescendant(
  r: RunSummary,
  root: RunRef,
  byRef: ReadonlyMap<RunRef, RunSummary>,
): boolean {
  let cur = r.owner;
  const seen = new Set<RunRef>();
  while (cur && !seen.has(cur)) {
    if (cur === root) return true;
    seen.add(cur);
    cur = byRef.get(cur)?.owner ?? null;
  }
  return false;
}

export type PriorityOf = (project: string | null) => ProjectPriority;

export function priorityLookup(
  projects: readonly ProjectInfo[] | undefined,
): PriorityOf {
  const m = new Map((projects ?? []).map((p) => [p.id, p.priority]));
  return (id) => (id === null ? "normal" : (m.get(id) ?? "normal"));
}

/**
 * "Needs you": runs in a state that wants a person (recent errors / lost
 * only) or with an open, unacknowledged alert (`alerted`, by run ref);
 * never archived ones. Sorted by project priority, then by how long each
 * has waited (oldest first). Hidden projects are left out unless
 * `includeHidden`. The nav badge and the overview count both come from
 * this, so they agree.
 */
export function needsYouSorted(
  runs: readonly RunSummary[],
  prio: PriorityOf,
  now = Date.now(),
  includeHidden = false,
  alerted: ReadonlySet<string> = new Set(),
): RunSummary[] {
  return runs
    .filter(
      (r) =>
        (wantsYou(r, now) || alerted.has(r.run)) && !r.archived && !r.dismissed,
    )
    .filter((r) => includeHidden || prio(r.project) !== "hidden")
    .sort(
      (a, b) =>
        PRIORITY_RANK[prio(a.project)] - PRIORITY_RANK[prio(b.project)] ||
        parseTs(a.status_since) - parseTs(b.status_since),
    );
}

export interface ProjectGroup {
  /** null: runs without a project. */
  id: string | null;
  name: string;
  priority: ProjectPriority;
  runs: RunSummary[];
}

/**
 * Runs grouped by project in display order: the server's project order
 * (priority first), with "no project" placed among the normal ones and
 * projects the list doesn't know yet after their priority peers.
 */
export function groupByProject(
  runs: readonly RunSummary[],
  projects: readonly ProjectInfo[],
): ProjectGroup[] {
  const byId = new Map<string | null, RunSummary[]>();
  for (const r of runs) {
    const k = r.project;
    const list = byId.get(k);
    if (list) list.push(r);
    else byId.set(k, [r]);
  }
  const groups: ProjectGroup[] = [];
  const known = new Set<string>();
  for (const p of projects) {
    known.add(p.id);
    const list = byId.get(p.id);
    if (list)
      groups.push({ id: p.id, name: p.name, priority: p.priority, runs: list });
  }
  for (const [id, list] of byId) {
    if (id === null || known.has(id)) continue;
    groups.push({
      id,
      name: id.split("/").pop() || id,
      priority: "normal",
      runs: list,
    });
  }
  const none = byId.get(null);
  if (none)
    groups.push({
      id: null,
      name: "No project",
      priority: "normal",
      runs: none,
    });
  // Stable sort keeps the server's order within a priority.
  return groups
    .map((g, i) => ({ g, i }))
    .sort(
      (a, b) =>
        PRIORITY_RANK[a.g.priority] - PRIORITY_RANK[b.g.priority] || a.i - b.i,
    )
    .map((x) => x.g);
}

export function projectName(
  id: string | null,
  projects: readonly ProjectInfo[] | undefined,
): string {
  if (id === null) return "No project";
  if (id === NO_PROJECT) return "No project";
  return (
    projects?.find((p) => p.id === id)?.name ?? (id.split("/").pop() || id)
  );
}

/** The server's display order: priority, then most "needs you", then most recent. */
export function sortProjects(list: readonly ProjectInfo[]): ProjectInfo[] {
  const ts = (p: ProjectInfo) => (p.last_seen ? parseTs(p.last_seen) : 0);
  return list
    .slice()
    .sort(
      (a, b) =>
        PRIORITY_RANK[a.priority] - PRIORITY_RANK[b.priority] ||
        b.needs_you - a.needs_you ||
        ts(b) - ts(a),
    );
}
