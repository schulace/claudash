// Logs page (design §7b): URL state, the cross-run EventQuery, and merging
// live and older pages. Pure; unit-tested.
import type { EventView } from "../gen/EventView";
import type { Level } from "../gen/Level";
import type { Query } from "../gen/Query";
import { parseTs } from "./time";
import { DEFAULT_PREFS, type LogsPrefs } from "./viewprefs";

export const LEVELS: readonly Level[] = [
  "trace",
  "debug",
  "info",
  "warn",
  "error",
];
/** Rows kept in the browser (live tail plus older pages). */
export const MAX_LOG_ROWS = 20_000;
export const PAGE = 300;

export interface LogsState {
  level: Level | null;
  project: string | null;
  /** Glob on the source name. */
  source: string | null;
  run: string | null;
  /** With `run`: its descendants' events too. */
  children: boolean;
  name: string | null;
  text: string | null;
}

export const DEFAULT_LOGS: LogsState = {
  level: null,
  project: null,
  source: null,
  run: null,
  children: false,
  name: null,
  text: null,
};

/** What the URL holds: what you're looking at. */
const URL_KEYS = ["project", "run"] as const;

/** The filters kept in React state (`ViewPrefs.logs`), not the URL. */
export const LOGS_PREF_KEYS = [
  "level",
  "source",
  "children",
  "name",
  "text",
] as const;

/** The logs state: `project` and `run` from the URL, filters from `prefs`. */
export function parseLogsState(
  p: URLSearchParams,
  prefs: LogsPrefs = DEFAULT_PREFS.logs,
): LogsState {
  const s = (k: string) => {
    const v = p.get(k);
    return v ? v : null;
  };
  return { ...prefs, project: s("project"), run: s("run") };
}

/** The filter part of a state. */
export function logsPrefs(st: LogsState): LogsPrefs {
  const { level, source, children, name, text } = st;
  return { level, source, children, name, text };
}

/** Search string (without `?`) for what you're looking at; filters never go in the URL. */
export function logsSearch(
  st: Pick<LogsState, "project" | "run">,
  keep?: URLSearchParams,
): string {
  const p = new URLSearchParams(keep);
  for (const k of URL_KEYS) p.delete(k);
  if (st.project) p.set("project", st.project);
  if (st.run) p.set("run", st.run);
  return p.toString();
}

export function logsHref(
  st: Partial<Pick<LogsState, "project" | "run">>,
): string {
  const s = logsSearch({ project: null, run: null, ...st });
  return s ? `/logs?${s}` : "/logs";
}

/** The cross-run `EventQuery` for a state (optionally a page before `before`). */
export function logsQuery(
  st: LogsState,
  limit = PAGE,
  before?: string,
): Extract<Query, { q: "events" }> {
  const text = st.text?.trim();
  return {
    q: "events",
    ...(st.run ? { run: st.run } : {}),
    ...(st.run && st.children ? { descendants: true } : {}),
    ...(st.project ? { project: st.project } : {}),
    ...(st.source ? { source: st.source } : {}),
    ...(st.level ? { min_level: st.level } : {}),
    ...(st.name ? { name: st.name } : {}),
    ...(text ? { text } : {}),
    ...(before ? { before } : {}),
    limit,
  };
}

/** Events carry no id: time, run, name and text identify one well enough. */
export function eventKey(e: EventView): string {
  return `${e.ts}\u0000${e.run}\u0000${e.name ?? ""}\u0000${e.level}\u0000${e.msg ?? ""}`;
}

/**
 * Merge `incoming` into `rows` (both newest first), dropping duplicates and
 * keeping at most `max` rows. Returns `rows` itself when nothing is new.
 */
export function mergeEvents(
  rows: readonly EventView[],
  incoming: readonly EventView[],
  max = MAX_LOG_ROWS,
): EventView[] {
  const seen = new Set(rows.map(eventKey));
  const add = incoming.filter((e) => {
    const k = eventKey(e);
    if (seen.has(k)) return false;
    seen.add(k);
    return true;
  });
  if (add.length === 0) return rows as EventView[];
  const all = [...rows, ...add];
  // Stable: equal times keep their order (newest written first within a reply).
  all.sort((a, b) => parseTs(b.ts) - parseTs(a.ts));
  return all.slice(0, max);
}

/** How many rows are newer than the row with `key` (new since the view froze). */
export function newerThan(
  rows: readonly EventView[],
  key: string | null,
): number {
  if (key === null) return 0;
  const i = rows.findIndex((e) => eventKey(e) === key);
  return i < 0 ? 0 : i;
}
