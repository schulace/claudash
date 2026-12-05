// Projects, drill-down and priorities (design §7a): pure helpers for the
// overview's URL state, filter composition and ordering. Unit-tested.
import type { ProjectInfo } from "../gen/ProjectInfo";
import type { ProjectPriority } from "../gen/ProjectPriority";
import type { RunFilter } from "../gen/RunFilter";
import type { RunSummary } from "../gen/RunSummary";
import type { RunRef } from "../gen/RunRef";
import { isFinal, wantsYou } from "./status";
import { parseTs } from "./time";
import { DEFAULT_PREFS, type OverviewPrefs } from "./viewprefs";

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
  /** Leave inactive projects ([`inactiveProjects`]) out of the run list. */
  hideInactive: boolean;
}

export const DEFAULT_STATE: OverviewState = {
  project: null,
  under: null,
  group: true,
  archived: false,
  hideInactive: true,
};

/** The overview's view options (kept in React state, not the URL). */
export const OVERVIEW_PREF_KEYS = [
  "group",
  "archived",
  "hideInactive",
] as const;

/**
 * The overview's state: what you're looking at from the URL (`project`,
 * `under`), view options from `prefs`.
 */
export function parseOverviewState(
  params: URLSearchParams,
  prefs: OverviewPrefs = DEFAULT_PREFS.overview,
): OverviewState {
  const project = params.get("project");
  const under = params.get("under");
  return {
    project: project ? project : null,
    under: under ? under : null,
    group: prefs.group,
    archived: prefs.archived,
    hideInactive: prefs.hideInactive,
  };
}

/** The view options part of a state. */
export function overviewPrefs(s: OverviewState): OverviewPrefs {
  return { group: s.group, archived: s.archived, hideInactive: s.hideInactive };
}

/**
 * Projects in `runs` with nothing going on, as the run list shows them: no
 * run that isn't over (a group header's "0 active") and none of their runs
 * in "needs you" (`needs`: the strip's runs, so its age limit and
 * dismissals apply; the server's per-project count has neither). Runs
 * without a project never count as inactive.
 */
export function inactiveProjects(
  runs: readonly RunSummary[],
  needs: readonly RunSummary[],
): Set<string> {
  const busy = new Set(
    [...runs.filter((r) => !isFinal(r.status)), ...needs].map((r) => r.project),
  );
  return new Set(
    runs
      .map((r) => r.project)
      .filter((p): p is string => p !== null && !busy.has(p)),
  );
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
  ["project", "under"].forEach((k) => p.delete(k));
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
  // Up the owner chain; `seen` stops at a cycle.
  const climb = (cur: RunRef | null, seen: ReadonlySet<RunRef>): boolean =>
    cur !== null &&
    !seen.has(cur) &&
    (cur === root ||
      climb(byRef.get(cur)?.owner ?? null, new Set([...seen, cur])));
  return climb(r.owner, new Set());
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
  maxAgeMs?: number,
): RunSummary[] {
  return runs
    .filter(
      (r) =>
        (wantsYou(r, now, maxAgeMs) || alerted.has(r.run)) &&
        !r.archived &&
        !r.dismissed,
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
  // Project ids in the order their runs first appear.
  const ids = [...new Set(runs.map((r) => r.project))];
  const runsOf = (id: string | null) => runs.filter((r) => r.project === id);
  const known = new Set(projects.map((p) => p.id));
  const listed: ProjectGroup[] = projects
    .filter((p) => ids.includes(p.id))
    .map((p) => ({
      id: p.id,
      name: p.name,
      priority: p.priority,
      runs: runsOf(p.id),
    }));
  const unlisted: ProjectGroup[] = ids
    .filter((id): id is string => id !== null && !known.has(id))
    .map((id) => ({
      id,
      name: id.split("/").pop() || id,
      priority: "normal",
      runs: runsOf(id),
    }));
  const none: ProjectGroup[] = ids.includes(null)
    ? [{ id: null, name: "No project", priority: "normal", runs: runsOf(null) }]
    : [];
  const groups = [...listed, ...unlisted, ...none];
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
