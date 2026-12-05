// View options (grouping, archived, log filters): kept in React state for
// the life of the tab, never in the URL. The URL only says what you're looking
// at (a project, a subtree, a run), so links stay short and shareable.
import {
  createContext,
  useContext,
  useState,
  type Dispatch,
  type ReactNode,
  type SetStateAction,
} from "react";
import type { Level } from "../gen/Level";

export interface OverviewPrefs {
  /** Group the run tree by project. */
  group: boolean;
  /** Also show archived runs and projects. */
  archived: boolean;
  /** Leave projects with nothing going on out of the run list. */
  hideInactive: boolean;
}

export interface LogsPrefs {
  level: Level | null;
  /** Glob on the source name. */
  source: string | null;
  /** With a run: its descendants' events too. */
  children: boolean;
  name: string | null;
  text: string | null;
}

export interface ViewPrefs {
  overview: OverviewPrefs;
  logs: LogsPrefs;
}

export const DEFAULT_PREFS: ViewPrefs = {
  overview: { group: true, archived: false, hideInactive: true },
  logs: { level: null, source: null, children: false, name: null, text: null },
};

type PrefsState = [ViewPrefs, Dispatch<SetStateAction<ViewPrefs>>];

const PrefsContext = createContext<PrefsState | null>(null);

export function ViewPrefsProvider({ children }: { children: ReactNode }) {
  const state = useState<ViewPrefs>(DEFAULT_PREFS);
  return (
    <PrefsContext.Provider value={state}>{children}</PrefsContext.Provider>
  );
}

export function useViewPrefs(): PrefsState {
  const s = useContext(PrefsContext);
  if (!s) throw new Error("useViewPrefs outside ViewPrefsProvider");
  return s;
}

/** Keys of `T` that `patch` sets. */
export function touches<T extends object>(
  patch: Partial<T>,
  keys: readonly (keyof T)[],
): boolean {
  return keys.some((k) => k in patch);
}

/** Prefs with the logs' "with children" set (the run page's logs link). */
export function withLogsChildren(p: ViewPrefs, on: boolean): ViewPrefs {
  return { ...p, logs: { ...p.logs, children: on } };
}
