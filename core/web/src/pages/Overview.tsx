import {
  createContext,
  useCallback,
  useContext,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { Link, useSearchParams } from "react-router-dom";
import type { RunSummary } from "../gen/RunSummary";
import type { ProjectInfo } from "../gen/ProjectInfo";
import { useCommand, useWatch } from "../api/hooks";
import { countByProject, useNeedsYou } from "../api/needs";
import { touches, useViewPrefs } from "../lib/viewprefs";
import { isActive, isFinal, isSystemRun, STATUS_COLOR } from "../lib/status";
import {
  buildTree,
  countTree,
  hasActive,
  isLaunched,
  stackRepeats,
  type RunNode,
  type Stack,
} from "../lib/tree";
import { useProgress, useResolvedView } from "../lib/hooks";
import { seriesViewOf } from "../lib/views";
import { toRfc3339 } from "../lib/time";
import {
  NO_PROJECT,
  PRIORITY_MARK,
  composeFilter,
  groupByProject,
  inactiveProjects,
  isDescendant,
  matchesState,
  needsYouSorted,
  OVERVIEW_PREF_KEYS,
  overviewPrefs,
  overviewSearch,
  parseOverviewState,
  priorityLookup,
  projectName,
  type OverviewState,
} from "../lib/projects";
import {
  Empty,
  ErrorNote,
  Guess,
  HostTag,
  AgentTag,
  Loading,
  RunLink,
  Section,
  Since,
  StatusBadge,
} from "../components/bits";
import { ProgressBar } from "../components/ProgressBar";
import { Button } from "../components/ui/button";
import { RunMenu, type Undoable } from "../components/RunMenu";
import { Sparkline } from "../components/Sparkline";
import { ChartPicker } from "../components/ChartPicker";
import { LockNote } from "../components/LockNote";
import { ProjectBarMemo, ProjectSettingsForm } from "../components/ProjectBar";
import {
  ArchiveRunButton,
  ArchivedBadge,
  ProjectActions,
} from "../components/actions";
import { compactReadout } from "../lib/resources";
import { SessionActions } from "../components/SessionLink";
import { runGoal } from "../lib/attrs";
import { logsHref } from "../lib/logs";

const FINISHED_WINDOW_MS = 48 * 3_600_000;

const NeedsCtx = createContext<{
  projects: readonly ProjectInfo[];
  onDone: (u: Undoable) => void;
}>({ projects: [], onDone: () => {} });

/** Lets rows link to "focus" without threading the setter everywhere. */
const FocusCtx = createContext<(under: string | null) => void>(() => {});

function ProjectTag({
  id,
  projects,
}: {
  id: string | null;
  projects: readonly ProjectInfo[];
}) {
  if (id === null) return null;
  const p = projects.find((x) => x.id === id);
  return (
    <span
      className="max-w-[10rem] truncate rounded bg-surface0 px-1 text-[11px] text-subtext1 select-text"
      data-tip={id}
    >
      {p?.name ?? id.split("/").pop()}
    </span>
  );
}

function NeedsYouCard({
  r,
  projects,
  onDone,
}: {
  r: RunSummary;
  projects: readonly ProjectInfo[];
  onDone: (u: Undoable) => void;
}) {
  const c = STATUS_COLOR[r.status];
  return (
    <RunMenu r={r} onDone={onDone}>
      {(menuButton) => (
        <div
          className="flex h-full min-w-0 flex-col gap-1 rounded-lg border bg-mantle p-2.5"
          style={{ borderColor: `rgb(var(--ctp-${c}) / 0.7)` }}
        >
          <div className="flex items-center justify-between gap-2">
            <span className="flex min-w-0 items-center gap-1.5">
              <StatusBadge status={r.status} />
              <ProjectTag id={r.project} projects={projects} />
            </span>
            <span className="flex shrink-0 items-center text-xs text-muted-foreground">
              for <Since ts={r.status_since} />
              {menuButton}
            </span>
          </div>
          <RunLink run={r.run} title={r.title} className="truncate" />
          <LockNote lock={r.lock} />
          <Goal attrs={r.attrs} />
          <div className="truncate text-xs text-muted-foreground">
            {r.title ? r.run : ""}
          </div>
          {r.reason && (
            <div className="truncate text-xs text-subtext1" data-tip={r.reason}>
              {r.reason}
            </div>
          )}
          <div className="mt-0.5 flex flex-wrap gap-2 empty:hidden">
            <SessionActions attrs={r.attrs} compact />
          </div>
        </div>
      )}
    </RunMenu>
  );
}

/** A collapsible group of needs-you cards. */
function NeedsGroup({
  title,
  runs,
  open,
  children,
}: {
  title: string;
  runs: RunSummary[];
  open: boolean;
  children?: ReactNode;
}) {
  const { projects, onDone } = useContext(NeedsCtx);
  return (
    <details className="mb-6" open={open}>
      <summary className="mb-2 cursor-pointer text-[15px] font-semibold">
        {title}{" "}
        {runs.length > 0 && (
          <span className="text-muted-foreground">({runs.length})</span>
        )}
      </summary>
      {runs.length === 0 ? (
        children
      ) : (
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-2 lg:grid-cols-3">
          {runs.map((r) => (
            <NeedsYouCard
              key={r.id}
              r={r}
              projects={projects}
              onDone={onDone}
            />
          ))}
        </div>
      )}
    </details>
  );
}

/** "Dismissed <run> · undo" after a pick from a card's menu. */
function UndoLine({ u, onClear }: { u: Undoable; onClear: () => void }) {
  const cmd = useCommand();
  return (
    <div className="mb-2 flex flex-wrap items-center gap-2 text-sm text-subtext1">
      <span className="min-w-0 truncate">
        {u.done} {u.r.title ?? u.r.run}
      </span>
      <Button
        size="sm"
        disabled={cmd.pending}
        onClick={() => void cmd.run(u.undo).then(onClear)}
      >
        undo
      </Button>
      <Button
        variant="ghost"
        size="sm"
        className="text-muted-foreground"
        aria-label="close"
        onClick={onClear}
      >
        ✕
      </Button>
      <ErrorNote error={cmd.error} />
    </div>
  );
}

/** The run's goal (`attrs.goal`) as a one-line muted subtitle. */
function Goal({ attrs }: { attrs: RunSummary["attrs"] }) {
  const goal = runGoal(attrs);
  if (!goal) return null;
  return (
    <div
      className="truncate text-xs text-muted-foreground select-text"
      data-tip={goal}
    >
      {goal}
    </div>
  );
}

/** "waiting on <job>" for an agent whose job it needs is still running. */
function WaitingOn({ r }: { r: RunSummary }) {
  if (!r.waiting_on) return null;
  return (
    <div className="truncate text-xs text-subtext1">
      waiting on <RunLink run={r.waiting_on} />
    </div>
  );
}

/** "×N" on the newest of N runs of the same job; toggles the older ones. */
function RepeatsToggle({
  stack,
  open,
  onToggle,
}: {
  stack: Stack;
  open: boolean;
  onToggle: () => void;
}) {
  const n = stack.rest.length + 1;
  return (
    <button
      className="cursor-pointer rounded border-0 bg-surface0 px-1.5 py-px text-xs font-semibold text-subtext1 hover:text-text"
      onClick={onToggle}
      data-tip={`the same job (same source and title) was started ${n} times; this is the newest. ${open ? "Hide" : "Show"} the ${n - 1} earlier.`}
    >
      ×{n} {open ? "▾" : "▸"}
    </button>
  );
}

function RunRow({
  n,
  depth,
  repeats,
}: {
  n: RunNode;
  depth: number;
  /** The newest of a stack of repeats: its "×N" toggle. */
  repeats?: ReactNode;
}) {
  const r = n.run;
  const view = useResolvedView(r);
  const p = useProgress(r, view);
  const focus = useContext(FocusCtx);
  const usage = compactReadout(r.latest);
  const pinned = view?.pinned ?? null;
  return (
    <div
      className={`flex min-w-0 flex-col gap-2 border-b border-surface0 py-2 sm:flex-row sm:items-center ${r.archived ? "opacity-60" : ""}`}
      style={{ paddingLeft: Math.min(depth, 4) * 14 }}
    >
      <div className="min-w-0 flex-1">
        <div className="flex min-w-0 items-center gap-x-2">
          {depth > 0 && (
            <span className="text-overlay0" aria-hidden>
              └
            </span>
          )}
          <StatusBadge status={r.status} launched={isLaunched(n)} />
          <RunLink
            run={r.run}
            title={r.title}
            className="min-w-0 flex-1 truncate"
          />
          {/* Fixed action column: right-aligned, so it doesn't shift with the title's length. */}
          <div className="flex shrink-0 flex-wrap items-center justify-end gap-x-2">
            {repeats}
            <HostTag host={n.host} />
            <AgentTag label={n.agent} />
            <span className="text-xs text-muted-foreground">
              <Since ts={r.status_since} />
            </span>
            <LockNote lock={r.lock} />
            {n.orphanOf && (
              <span className="truncate text-xs text-muted-foreground">
                · owner {n.orphanOf}
              </span>
            )}
            {r.archived && <ArchivedBadge />}
            <ArchiveRunButton r={r} />
            <SessionActions attrs={r.attrs} compact />
            {n.children.length > 0 && (
              <Button
                variant="link"
                size="sm"
                className="p-0 text-xs text-blue"
                onClick={() => focus(r.run)}
                data-tip="show only this run and what it started"
              >
                focus ({countTree(n.children)})
              </Button>
            )}
          </div>
        </div>
        <Goal attrs={r.attrs} />
        {r.title && (
          <div className="truncate text-xs text-muted-foreground select-text">
            {r.run}
          </div>
        )}
        <WaitingOn r={r} />
        {r.reason && !isFinal(r.status) && (
          <div className="truncate text-xs text-subtext1">{r.reason}</div>
        )}
        {usage && (
          <div
            className="text-xs tabular-nums text-muted-foreground"
            data-tip="process memory (RSS) · CPU, from the relay"
          >
            {usage}
          </div>
        )}
        {p && (
          <div className="mt-1.5 max-w-xl">
            <ProgressBar
              p={p}
              attrs={r.attrs}
              guessed={view?.from.progressGuessed}
              compact
            />
          </div>
        )}
      </div>
      <ChartPicker r={r} view={view}>
        {pinned && (
          <>
            <Sparkline
              run={r.run}
              name={pinned}
              sv={view ? seriesViewOf(view, pinned) : undefined}
            />
            {view?.from.pinnedGuessed && (
              <Guess title="chart series guessed; right-click it to choose one" />
            )}
          </>
        )}
      </ChartPicker>
    </div>
  );
}

function Branch({
  n,
  depth,
  repeats,
}: {
  n: RunNode;
  depth: number;
  repeats?: ReactNode;
}) {
  return (
    <>
      <RunRow n={n} depth={depth} repeats={repeats} />
      <Tree nodes={n.children} depth={depth + 1} />
    </>
  );
}

/** A job run several times: the newest in full, the older ones folded. */
function StackBranch({ stack, depth }: { stack: Stack; depth: number }) {
  const [open, setOpen] = useState(false);
  if (stack.rest.length === 0) return <Branch n={stack.head} depth={depth} />;
  return (
    <>
      <Branch
        n={stack.head}
        depth={depth}
        repeats={
          <RepeatsToggle
            stack={stack}
            open={open}
            onToggle={() => setOpen(!open)}
          />
        }
      />
      {open &&
        stack.rest.map((n) => (
          <div key={n.run.id} className="border-l-2 border-surface1">
            <Branch n={n} depth={depth} />
          </div>
        ))}
    </>
  );
}

function Tree({ nodes, depth }: { nodes: RunNode[]; depth: number }) {
  const active = nodes.filter(hasActive);
  const finished = nodes.filter((n) => !hasActive(n));
  return (
    <>
      {stackRepeats(active).map((st) => (
        <div key={st.head.run.id}>
          <StackBranch stack={st} depth={depth} />
        </div>
      ))}
      {finished.length > 0 && depth > 0 && (
        <FinishedGroup nodes={finished} depth={depth} />
      )}
    </>
  );
}

function FinishedGroup({ nodes, depth }: { nodes: RunNode[]; depth: number }) {
  const [open, setOpen] = useState(false);
  return (
    <div style={{ paddingLeft: Math.min(depth, 4) * 14 }}>
      <button
        className="my-1 cursor-pointer border-0 bg-transparent p-1 text-xs text-muted-foreground hover:text-text"
        onClick={() => setOpen(!open)}
      >
        {open ? "▾" : "▸"} {countTree(nodes)} finished
      </button>
      {open && nodes.map((n) => <FinishedRow key={n.run.id} n={n} depth={0} />)}
    </div>
  );
}

function FinishedRow({ n, depth }: { n: RunNode; depth: number }) {
  const r = n.run;
  return (
    <>
      <div
        className="flex min-w-0 flex-wrap items-center gap-2 py-1 text-sm"
        style={{ paddingLeft: depth * 14 }}
      >
        <StatusBadge status={r.status} />
        <RunLink run={r.run} title={r.title} className="truncate" />
        <HostTag host={n.host} />
        {r.archived && <ArchivedBadge />}
        <span className="text-xs text-muted-foreground">
          <Since ts={r.status_since} suffix=" ago" />
        </span>
        {r.reason && (
          <span className="truncate text-xs text-muted-foreground">
            · {r.reason}
          </span>
        )}
      </div>
      {n.children.map((c) => (
        <FinishedRow key={c.run.id} n={c} depth={depth + 1} />
      ))}
    </>
  );
}

/** Active tree, then finished roots folded. */
function RunsBlock({ runs, empty }: { runs: RunSummary[]; empty: ReactNode }) {
  const tree = useMemo(() => buildTree(runs), [runs]);
  const activeRoots = tree.filter(hasActive);
  const finishedRoots = tree.filter((n) => !hasActive(n));
  return (
    <>
      {activeRoots.length === 0 ? (
        <Empty>{empty}</Empty>
      ) : (
        <Tree nodes={activeRoots} depth={0} />
      )}
      {finishedRoots.length > 0 && (
        <details className="mt-2">
          <summary className="cursor-pointer text-sm text-subtext1">
            Finished ({countTree(finishedRoots)}, active in the last 48 h)
          </summary>
          <div className="mt-1">
            {finishedRoots.map((n) => (
              <FinishedRow key={n.run.id} n={n} depth={0} />
            ))}
          </div>
        </details>
      )}
    </>
  );
}

/**
 * A project's counts are the server's (`ProjectInfo`), as on its chip and
 * in "hide inactive projects". Only a group the server has no project for
 * ("No project", or one it hasn't listed yet) counts its own runs, by the
 * same definitions and the same `needs_you` flag.
 */
function GroupHeader({
  name,
  priority,
  runs,
  onOpen,
  project,
}: {
  name: string;
  priority: ProjectInfo["priority"];
  runs: RunSummary[];
  onOpen?: () => void;
  project?: ProjectInfo;
}) {
  const active = project?.active ?? runs.filter(isActive).length;
  const total = project?.runs ?? runs.length;
  const needs = project?.needs_you ?? runs.filter((r) => r.needs_you).length;
  return (
    <div className="mb-1 flex flex-wrap items-baseline gap-2 border-b border-surface1 pb-1">
      <h3
        className="m-0 min-w-0 truncate text-[15px] font-semibold"
        data-tip={project?.id ?? name}
      >
        {PRIORITY_MARK[priority] && (
          <span className="mr-1">{PRIORITY_MARK[priority]}</span>
        )}
        {name}
      </h3>
      {project?.archived && <ArchivedBadge />}
      <span className="text-xs text-muted-foreground">
        {active} active · {total} runs
        {needs ? ` · ${needs} need you` : ""}
      </span>
      {onOpen && (
        <Button
          variant="link"
          size="sm"
          className="p-0 text-xs text-blue"
          onClick={onOpen}
        >
          only this
        </Button>
      )}
      {project && (
        <details className="ml-auto text-xs">
          <summary className="cursor-pointer text-muted-foreground">
            ⋯ project
          </summary>
          <div className="mt-1">
            <ProjectActions p={project} />
          </div>
        </details>
      )}
    </div>
  );
}

function Grouped({
  runs,
  projects,
  onSelect,
}: {
  runs: RunSummary[];
  projects: readonly ProjectInfo[];
  onSelect: (id: string) => void;
}) {
  const groups = groupByProject(runs, projects);
  const shown = groups.filter((g) => g.priority !== "hidden");
  const hidden = groups.filter((g) => g.priority === "hidden");
  return (
    <>
      {shown.length === 0 && <Empty>No runs.</Empty>}
      {shown.map((g) => (
        <section key={g.id ?? "~none"} className="mb-5">
          <GroupHeader
            name={g.name}
            priority={g.priority}
            runs={g.runs}
            onOpen={() => onSelect(g.id ?? NO_PROJECT)}
            project={projects.find((p) => p.id === g.id)}
          />
          <RunsBlock runs={g.runs} empty="No active runs." />
        </section>
      ))}
      {hidden.length > 0 && (
        <HiddenRuns
          runs={hidden.flatMap((g) => g.runs)}
          label={`${hidden.length} hidden project${hidden.length > 1 ? "s" : ""}`}
        />
      )}
    </>
  );
}

function HiddenRuns({ runs, label }: { runs: RunSummary[]; label: string }) {
  return (
    <details className="mb-5 opacity-80">
      <summary className="cursor-pointer text-sm text-muted-foreground">
        {label} ({runs.length} runs, not notified)
      </summary>
      <div className="mt-2">
        <RunsBlock runs={runs} empty="No active runs." />
      </div>
    </details>
  );
}

function FocusBar({
  state,
  set,
  root,
  ancestors,
}: {
  state: OverviewState;
  set: (s: Partial<OverviewState>) => void;
  root: RunSummary | undefined;
  ancestors: string[];
}) {
  if (!state.under) return null;
  const chain = [...ancestors].reverse();
  return (
    <nav
      className="mb-3 flex min-w-0 flex-wrap items-center gap-1 rounded-lg border border-blue/50 bg-blue/10 px-3 py-2 text-sm"
      aria-label="focus"
    >
      <span className="text-muted-foreground">Focus:</span>
      <Button
        variant="link"
        size="sm"
        className="p-0 text-blue"
        onClick={() => set({ under: null })}
      >
        all runs
      </Button>
      {chain.map((a) => (
        <span key={a} className="flex min-w-0 items-center gap-1">
          <span aria-hidden className="text-muted-foreground">
            ›
          </span>
          <Button
            variant="link"
            size="sm"
            className="max-w-[12rem] p-0 text-blue"
            onClick={() => set({ under: a })}
            data-tip={a}
          >
            {a}
          </Button>
        </span>
      ))}
      <span aria-hidden className="text-muted-foreground">
        ›
      </span>
      <span
        className="min-w-0 max-w-full truncate font-semibold"
        data-tip={state.under}
      >
        {root?.title ?? state.under}
      </span>
      <Button
        size="sm"
        className="ml-auto"
        onClick={() => set({ under: null })}
        aria-label="leave focus"
      >
        ✕ leave focus
      </Button>
    </nav>
  );
}

function ProjectHeader({ p }: { p: ProjectInfo }) {
  const [edit, setEdit] = useState(false);
  return (
    <div className="mb-4 rounded-lg border border-surface0 bg-mantle p-3">
      <div className="flex flex-wrap items-baseline gap-2">
        <h1
          className="m-0 min-w-0 truncate text-lg font-semibold select-text"
          data-tip={p.id}
        >
          {PRIORITY_MARK[p.priority] && (
            <span className="mr-1">{PRIORITY_MARK[p.priority]}</span>
          )}
          {p.name}
        </h1>
        {p.archived && <ArchivedBadge />}
        <span className="text-xs text-muted-foreground">
          {p.priority} · {p.active} active · {p.runs} runs · {p.needs_you} need
          you
        </span>
        <Link to={logsHref({ project: p.id })} className="text-xs">
          logs
        </Link>
        <Button size="sm" className="ml-auto" onClick={() => setEdit(!edit)}>
          {edit ? "close" : "priority / label"}
        </Button>
      </div>
      <div
        className="mt-1 truncate text-xs text-muted-foreground"
        data-tip={[p.id, ...p.roots].join("\n")}
      >
        {p.id}
        {p.roots.length > 0 && <> · {p.roots.join(", ")}</>}
      </div>
      {edit && (
        <div className="mt-2">
          <ProjectSettingsForm p={p} />
          <div className="mt-3 border-t border-surface1 pt-2">
            <ProjectActions p={p} />
          </div>
        </div>
      )}
    </div>
  );
}

export function Overview() {
  const [params, setParams] = useSearchParams();
  const [prefs, setPrefs] = useViewPrefs();
  const state = parseOverviewState(params, prefs.overview);
  // View options go to React state; only what you look at goes in the URL.
  const set = (s: Partial<OverviewState>) => {
    const next = { ...state, ...s };
    if (touches(s, OVERVIEW_PREF_KEYS))
      setPrefs((p) => ({ ...p, overview: overviewPrefs(next) }));
    if (touches(s, ["project", "under"]))
      setParams(new URLSearchParams(overviewSearch(next, params)));
  };
  const setRef = useRef(set);
  setRef.current = set;
  const selectProject = useCallback(
    (project: string | null) => setRef.current({ project, under: null }),
    [],
  );
  const [after] = useState(() =>
    toRfc3339(
      Math.floor((Date.now() - FINISHED_WINDOW_MS) / 3_600_000) * 3_600_000,
    ),
  );
  const projectsW = useWatch(
    state.archived
      ? { q: "projects", include_archived: true }
      : { q: "projects" },
  );
  const projects = projectsW.data?.projects ?? [];
  const prio = priorityLookup(projects);
  const active = useWatch({
    q: "runs",
    ...composeFilter(state, { active: true }),
  });
  const finished = useWatch({
    q: "runs",
    ...composeFilter(state, {
      status: ["done", "error"],
      last_seen_after: after,
      limit: 200,
    }),
  });
  // Every run the server flags in this view, so a project's or subtree's
  // "Needs you" has all of them (an old failure can be outside the finished
  // window).
  const flagged = useWatch({
    q: "runs",
    ...composeFilter(state, { needs_you: true, limit: 1000 }),
  });
  // App-wide "Needs you" (also the "All" / "No project" badges and the nav).
  const allNeedsYou = useNeedsYou();
  const focusW = useWatch(state.under ? { q: "run", run: state.under } : null);
  const focusRoot = focusW.data?.summary;
  const [undo, setUndo] = useState<Undoable | null>(null);

  const runs = useMemo(() => {
    // By id; later lists win (active over finished, the focused run last).
    const m = new Map(
      [
        ...(flagged.data?.runs ?? []),
        ...(finished.data?.runs ?? []),
        ...(active.data?.runs ?? []),
        ...(focusRoot ? [focusRoot] : []),
      ].map((r) => [r.id, r]),
    );
    const byRef = new Map([...m.values()].map((r) => [r.run, r]));
    const under = state.under;
    return [...m.values()].filter(
      (r) =>
        !isSystemRun(r) &&
        matchesState(
          state,
          r,
          under ? (x) => isDescendant(x, under, byRef) : undefined,
        ),
    );
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    active.data,
    finished.data,
    flagged.data,
    focusRoot,
    state.project,
    state.under,
  ]);

  const selectedProject =
    state.project && state.project !== NO_PROJECT
      ? projects.find((p) => p.id === state.project)
      : undefined;
  const showHidden = selectedProject?.priority === "hidden";
  // Unfiltered, "Needs you" is exactly the app-wide list the nav badge counts;
  // narrowed to a project or subtree, the flagged runs of this view.
  const filtered = state.project !== null || state.under !== null;
  const needs = filtered
    ? needsYouSorted(runs, prio, showHidden || state.under !== null)
    : allNeedsYou.runs;
  const allNeeds = allNeedsYou.runs.length;
  const attention = needs.filter((r) => r.status !== "idle");
  const idle = needs.filter((r) => r.status === "idle");
  // Chips: each project's count is the server's; "No project" (which the
  // server has no project for) counts the app-wide list's.
  const needsBy = useMemo(() => {
    const m = new Map<string | null, number>(
      projects.map((p) => [p.id, p.needs_you]),
    );
    m.set(null, countByProject(allNeedsYou.runs).get(null) ?? 0);
    return m;
  }, [projects, allNeedsYou.runs]);
  // All projects: those with nothing going on can be left out of the list
  // (not of "needs you": an inactive project has nothing there).
  const inactive = useMemo(() => inactiveProjects(projects), [projects]);
  const hidingInactive =
    state.hideInactive && state.project === null && state.under === null;
  const listed = hidingInactive
    ? runs.filter((r) => r.project === null || !inactive.has(r.project))
    : runs;
  const inactiveShown = new Set(
    runs
      .map((r) => r.project)
      .filter((p): p is string => p !== null && inactive.has(p)),
  ).size;
  // Outside a hidden project's own view, its runs are folded at the bottom.
  const foldHidden = !showHidden && state.under === null;
  const visibleRuns = foldHidden
    ? listed.filter((r) => prio(r.project) !== "hidden")
    : listed;
  const hiddenRuns = foldHidden
    ? listed.filter((r) => prio(r.project) === "hidden")
    : [];

  if (active.loading && !active.data) return <Loading />;
  return (
    <FocusCtx.Provider value={(under) => set({ under })}>
      <NeedsCtx.Provider value={{ projects, onDone: setUndo }}>
        <ProjectBarMemo
          projects={projects}
          selected={state.project}
          onSelect={selectProject}
          allNeeds={allNeeds}
          needsBy={needsBy}
        />
        {selectedProject && <ProjectHeader p={selectedProject} />}
        <FocusBar
          state={state}
          set={set}
          root={focusRoot}
          ancestors={focusW.data?.ancestors ?? []}
        />
        <ErrorNote error={active.error ?? finished.error ?? projectsW.error} />
        {undo && <UndoLine u={undo} onClear={() => setUndo(null)} />}
        <NeedsGroup title="Needs you" runs={attention} open>
          <Empty>
            Nothing needs you{" "}
            {state.project || state.under ? "here" : "right now"}.
          </Empty>
        </NeedsGroup>
        {idle.length > 0 && (
          <NeedsGroup title="Idle" runs={idle} open={false} />
        )}
        <Section
          title={
            state.project
              ? `Runs in ${projectName(state.project, projects)}`
              : "Runs"
          }
          right={
            <span className="flex flex-wrap items-center gap-3 text-sm">
              {!state.project && !state.under && (
                <label
                  className="flex items-center gap-1"
                  data-tip="leave out projects with no active runs and nothing that needs you"
                >
                  <input
                    type="checkbox"
                    checked={state.hideInactive}
                    onChange={(e) => set({ hideInactive: e.target.checked })}
                  />{" "}
                  hide inactive projects
                  {state.hideInactive && inactiveShown > 0 && (
                    <span className="text-muted-foreground">
                      ({inactiveShown})
                    </span>
                  )}
                </label>
              )}
              {!state.project && (
                <label className="flex items-center gap-1">
                  <input
                    type="checkbox"
                    checked={state.group}
                    onChange={(e) => set({ group: e.target.checked })}
                  />{" "}
                  group by project
                </label>
              )}
              <label
                className="flex items-center gap-1"
                data-tip="also show archived runs and projects (dimmed)"
              >
                <input
                  type="checkbox"
                  checked={state.archived}
                  onChange={(e) => set({ archived: e.target.checked })}
                />{" "}
                show archived
              </label>
              <Link
                to="/archived"
                className="text-muted-foreground"
                data-tip="archived runs, most recently archived first (to undo one)"
              >
                recently archived
              </Link>
            </span>
          }
        >
          {state.group && !state.project ? (
            <Grouped
              runs={listed}
              projects={projects}
              onSelect={(project) => set({ project, under: null })}
            />
          ) : (
            <>
              <RunsBlock runs={visibleRuns} empty="No active runs." />
              {hiddenRuns.length > 0 && (
                <HiddenRuns runs={hiddenRuns} label="Hidden projects" />
              )}
            </>
          )}
        </Section>
        {state.project && (
          <p className="text-xs text-muted-foreground">
            <Link to={`/?${overviewSearch({ ...state, project: null })}`}>
              Show all projects
            </Link>
          </p>
        )}
      </NeedsCtx.Provider>
    </FocusCtx.Provider>
  );
}
