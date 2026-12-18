import { memo, useEffect, useMemo, useRef, useState } from "react";
import { useSearchParams } from "react-router-dom";
import { useVirtualizer } from "@tanstack/react-virtual";
import { Button } from "../components/ui/button";
import { Input } from "../components/ui/input";
import type { EventView } from "../gen/EventView";
import type { Level } from "../gen/Level";
import type { ProjectInfo } from "../gen/ProjectInfo";
import { useQueryOnce, useWatch } from "../api/hooks";
import {
  LEVELS,
  PAGE,
  eventKey,
  logsQuery,
  LOGS_PREF_KEYS,
  logsPrefs,
  logsSearch,
  mergeEvents,
  newerThan,
  parseLogsState,
  type LogsState,
} from "../lib/logs";
import { describeEvent } from "../lib/events";
import { formatClock, parseTs } from "../lib/time";
import { useNow } from "../lib/hooks";
import { touches, useViewPrefs } from "../lib/viewprefs";
import {
  ErrorNote,
  LevelBadge,
  RunLink,
  StatusBadge,
} from "../components/bits";

/** Run → project id, for the project column (from runs seen in the last week). */
function useRunProjects(): Map<string, string> {
  const [after] = useState(() =>
    new Date(
      Math.floor((Date.now() - 7 * 86_400_000) / 3_600_000) * 3_600_000,
    ).toISOString(),
  );
  const w = useWatch({
    q: "runs",
    last_seen_after: after,
    archived: "include",
    limit: 2000,
  });
  return useMemo(
    () =>
      new Map(
        (w.data?.runs ?? [])
          .filter((r) => r.project)
          .map((r) => [r.run, r.project!]),
      ),
    [w.data],
  );
}

function useDebounced<T>(value: T, ms: number): T {
  const [v, setV] = useState(value);
  useEffect(() => {
    const t = setTimeout(() => setV(value), ms);
    return () => clearTimeout(t);
  }, [value, ms]);
  return v;
}

function Filters({
  st,
  set,
  projects,
}: {
  st: LogsState;
  set: (s: Partial<LogsState>, replace?: boolean) => void;
  projects: readonly ProjectInfo[];
}) {
  const [text, setText] = useState(st.text ?? "");
  const debounced = useDebounced(text, 300);
  useEffect(() => {
    if ((debounced || null) !== st.text) set({ text: debounced || null }, true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [debounced]);
  useEffect(() => setText(st.text ?? ""), [st.text]);
  const field = (
    key: "source" | "run" | "name",
    placeholder: string,
    w: string,
  ) => (
    <Input
      key={`${key}:${st[key] ?? ""}`}
      className={w}
      placeholder={placeholder}
      defaultValue={st[key] ?? ""}
      aria-label={placeholder}
      onBlur={(e) =>
        e.target.value.trim() !== (st[key] ?? "") &&
        set({ [key]: e.target.value.trim() || null })
      }
      onKeyDown={(e) =>
        e.key === "Enter" && (e.target as HTMLInputElement).blur()
      }
    />
  );
  return (
    <div className="mb-2 flex flex-wrap items-center gap-2 text-sm">
      <Input
        className="min-w-0 flex-1 basis-48"
        placeholder="search messages…"
        value={text}
        onChange={(e) => setText(e.target.value)}
        aria-label="search messages"
      />
      <select
        className="select-field"
        value={st.level ?? ""}
        onChange={(e) =>
          set({ level: (e.target.value || null) as Level | null })
        }
        aria-label="minimum level"
      >
        <option value="">all levels</option>
        {LEVELS.map((l) => (
          <option key={l} value={l}>
            ≥ {l}
          </option>
        ))}
      </select>
      <select
        className="select-field max-w-[12rem]"
        value={st.project ?? ""}
        onChange={(e) => set({ project: e.target.value || null })}
        aria-label="project"
      >
        <option value="">all projects</option>
        {projects.map((p) => (
          <option key={p.id} value={p.id}>
            {p.name}
          </option>
        ))}
      </select>
      {field("source", "source (glob)", "w-32")}
      {field("run", "run (source/name)", "w-44")}
      {st.run && (
        <label className="flex items-center gap-1 text-xs">
          <input
            type="checkbox"
            checked={st.children}
            onChange={(e) => set({ children: e.target.checked })}
          />{" "}
          include children
        </label>
      )}
      {field("name", "event name", "w-28")}
    </div>
  );
}

const Row = memo(function Row({
  e,
  project,
  open,
  onToggle,
  now,
}: {
  e: EventView;
  project: string | undefined;
  open: boolean;
  onToggle: () => void;
  now: number;
}) {
  const d = describeEvent(e);
  const expandable = !!d.block || !!d.rest || (e.msg ?? "").includes("\n");
  return (
    <div className="border-b border-surface0 px-1 py-1 text-sm">
      <div
        className={`grid grid-cols-[5.5rem_3.25rem_minmax(0,1fr)] items-baseline gap-x-2 sm:grid-cols-[6.5rem_3.25rem_7rem_minmax(0,12rem)_7rem_minmax(0,1fr)] ${expandable ? "cursor-pointer" : ""}`}
        onClick={expandable ? onToggle : undefined}
        aria-expanded={expandable ? open : undefined}
      >
        <span
          className="tabular-nums text-xs text-muted-foreground"
          data-tip={e.ts}
        >
          {formatClock(parseTs(e.ts), now, true)}
        </span>
        <LevelBadge level={e.level} />
        <span
          className="hidden truncate text-xs text-subtext1 sm:block"
          data-tip={project}
        >
          {project ? project.split("/").pop() : ""}
        </span>
        <span
          className="min-w-0 truncate text-xs"
          onClick={(x) => x.stopPropagation()}
        >
          <RunLink run={e.run} />
        </span>
        <span className="col-span-3 flex min-w-0 items-baseline gap-2 sm:col-span-1 sm:block sm:truncate">
          <span className="font-mono text-xs text-mauve">{d.tag ?? ""}</span>
        </span>
        <span className="col-span-3 flex min-w-0 items-baseline gap-1 sm:col-span-1">
          {d.status && <StatusBadge status={d.status} />}
          <span
            className={`min-w-0 select-text ${open ? "whitespace-pre-wrap break-words" : "truncate"}`}
          >
            {d.text}
          </span>
          {expandable && (
            <span className="shrink-0 text-xs text-muted-foreground">
              {open ? "▾" : "▸"}
            </span>
          )}
        </span>
      </div>
      {open && (
        <div className="mt-1 pl-0 sm:pl-[10rem]">
          {d.block && (
            <pre className="m-0 max-h-72 overflow-auto whitespace-pre-wrap break-all rounded bg-crust/40 p-2 font-mono text-xs">
              {d.block}
            </pre>
          )}
          {d.rest && (
            <pre className="m-0 mt-1 overflow-x-auto whitespace-pre-wrap break-all font-mono text-xs">
              {JSON.stringify(d.rest, null, 2)}
            </pre>
          )}
        </div>
      )}
    </div>
  );
});

type TailState = "reconnecting" | "paused" | "live";

const TAIL_LABEL: Record<TailState, string> = {
  reconnecting: "reconnecting…",
  paused: "paused while scrolled",
  live: "live",
};

function tailState(stale: boolean, frozen: boolean): TailState {
  if (stale) return "reconnecting";
  if (frozen) return "paused";
  return "live";
}

export function LogsPage() {
  const [params, setParams] = useSearchParams();
  const [prefs, setPrefs] = useViewPrefs();
  const st = parseLogsState(params, prefs.logs);
  // Filters go to React state; only what you look at goes in the URL.
  const set = (s: Partial<LogsState>, replace = false) => {
    const next = { ...st, ...s };
    if (touches(s, LOGS_PREF_KEYS))
      setPrefs((p) => ({ ...p, logs: logsPrefs(next) }));
    if (touches(s, ["project", "run"]))
      setParams(new URLSearchParams(logsSearch(next, params)), { replace });
  };
  const projectsW = useWatch({ q: "projects" });
  const runProjects = useRunProjects();
  const query = logsQuery(st);
  const queryKeyStr = JSON.stringify(query);
  const live = useWatch(query);
  const once = useQueryOnce();
  const now = useNow(30_000);

  const [rows, setRows] = useState<EventView[]>([]);
  const [olderDone, setOlderDone] = useState(false);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [err, setErr] = useState<Error | null>(null);
  const [open, setOpen] = useState<Set<string>>(new Set());
  // Filters changed: start over.
  useEffect(() => {
    setRows([]);
    setOlderDone(false);
    setOpen(new Set());
    setFrozenKey(null);
  }, [queryKeyStr]);
  useEffect(() => {
    if (live.data) setRows((r) => mergeEvents(r, live.data!.events));
  }, [live.data]);

  // Following the tail at the top; scrolled away, the view freezes and counts new rows.
  const [frozenKey, setFrozenKey] = useState<string | null>(null);
  const skip = newerThan(rows, frozenKey);
  const shown = skip ? rows.slice(skip) : rows;
  const scrollRef = useRef<HTMLDivElement>(null);
  const v = useVirtualizer({
    count: shown.length + 1,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => 30,
    overscan: 12,
    getItemKey: (i) => (i < shown.length ? eventKey(shown[i]!) : "~more"),
  });
  const onScroll = () => {
    const top = scrollRef.current?.scrollTop ?? 0;
    if (top > 40 && frozenKey === null && shown[0])
      setFrozenKey(eventKey(shown[0]));
    else if (top <= 40 && frozenKey !== null) setFrozenKey(null);
  };
  const backToTop = () => {
    setFrozenKey(null);
    scrollRef.current?.scrollTo({ top: 0 });
  };

  const loadOlder = async () => {
    const last = rows[rows.length - 1];
    if (!last || loadingOlder) return;
    setLoadingOlder(true);
    try {
      const r = await once(logsQuery(st, PAGE, last.ts));
      if (r.events.length < PAGE) setOlderDone(true);
      setRows((x) => mergeEvents(x, r.events));
      setErr(null);
    } catch (e) {
      setErr(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setLoadingOlder(false);
    }
  };

  const toggle = (k: string) =>
    setOpen((o) => {
      const n = new Set(o);
      if (n.has(k)) n.delete(k);
      else n.add(k);
      return n;
    });

  return (
    <div className="flex min-w-0 flex-col">
      <div className="mb-2 flex flex-wrap items-baseline gap-2">
        <h1 className="m-0 text-lg font-semibold">Logs</h1>
        <span className="text-xs text-muted-foreground">
          {rows.length.toLocaleString()} events
          {" · " + TAIL_LABEL[tailState(live.stale, frozenKey !== null)]}
        </span>
      </div>
      <Filters st={st} set={set} projects={projectsW.data?.projects ?? []} />
      <ErrorNote error={live.error ?? err} />
      <div className="relative">
        {skip > 0 && (
          <Button
            size="sm"
            className="absolute left-1/2 top-2 z-10 -translate-x-1/2 text-xs shadow"
            onClick={backToTop}
          >
            ↑ {skip} new
          </Button>
        )}
        <div
          ref={scrollRef}
          onScroll={onScroll}
          className="h-[calc(100dvh-13rem)] min-h-[20rem] overflow-y-auto overflow-x-hidden rounded-lg border border-surface0 bg-mantle"
          role="log"
          aria-live="off"
        >
          <div className="hidden grid-cols-[6.5rem_3.25rem_7rem_minmax(0,12rem)_7rem_minmax(0,1fr)] gap-x-2 border-b border-surface1 bg-mantle px-1 py-1 text-xs font-semibold text-muted-foreground sm:sticky sm:top-0 sm:z-[1] sm:grid">
            <span>time</span>
            <span>level</span>
            <span>project</span>
            <span>run</span>
            <span>name</span>
            <span>message</span>
          </div>
          {rows.length === 0 && !live.loading && (
            <div className="p-6 text-center text-muted-foreground">
              No events match.
            </div>
          )}
          <div style={{ height: v.getTotalSize(), position: "relative" }}>
            {v.getVirtualItems().map((it) => {
              const e = shown[it.index];
              return (
                <div
                  key={it.key}
                  data-index={it.index}
                  ref={v.measureElement}
                  style={{
                    position: "absolute",
                    top: 0,
                    left: 0,
                    right: 0,
                    transform: `translateY(${it.start}px)`,
                  }}
                >
                  {e ? (
                    <Row
                      e={e}
                      project={runProjects.get(e.run)}
                      open={open.has(eventKey(e))}
                      onToggle={() => toggle(eventKey(e))}
                      now={now}
                    />
                  ) : (
                    <div className="p-2 text-center">
                      {olderDone ? (
                        <span className="text-xs text-muted-foreground">
                          That's all.
                        </span>
                      ) : (
                        rows.length > 0 && (
                          <Button
                            size="sm"
                            disabled={loadingOlder}
                            onClick={() => void loadOlder()}
                          >
                            {loadingOlder ? "loading…" : "load older"}
                          </Button>
                        )
                      )}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        </div>
      </div>
    </div>
  );
}
