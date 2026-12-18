import { useMemo, useState } from "react";
import { Link, useNavigate, useSearchParams } from "react-router-dom";
import { Button } from "../components/ui/button";
import type { RunDetail } from "../gen/RunDetail";
import type { RunSummary } from "../gen/RunSummary";
import type { XAxis } from "../gen/XAxis";
import type { Level } from "../gen/Level";
import type { RunStatus } from "../gen/RunStatus";
import type { JsonValue } from "../gen/serde_json/JsonValue";
import type { ProgressDef } from "../gen/ProgressDef";
import type { EventView } from "../gen/EventView";
import type { LeaseView } from "../gen/LeaseView";
import { describeEvent } from "../lib/events";
import { overviewHref, projectName } from "../lib/projects";
import { logsHref } from "../lib/logs";
import { runHost } from "../lib/device";
import { useViewPrefs, withLogsChildren } from "../lib/viewprefs";
import { runGoal } from "../lib/attrs";
import { SessionActions, SurfaceBadge } from "../components/SessionLink";
import { agentLabel } from "../lib/agent";
import { isResourceSeries, resourceReadouts } from "../lib/resources";
import {
  ArchiveRunButton,
  ArchivedBadge,
  RunTitle,
} from "../components/actions";
import { useCommand, useWatch } from "../api/hooks";
import { useNow, useProgress, useResolvedView, useViews } from "../lib/hooks";
import { findView, seriesViewOf, type ResolvedView } from "../lib/views";
import { normalize, type Norm } from "../lib/align";
import { topBars } from "../lib/progress";
import {
  formatClock,
  formatDateTime,
  formatDuration,
  parseTs,
} from "../lib/time";
import { jsonToString } from "../lib/values";
import { seriesColor, useFlavor } from "../lib/theme";
import { STATUS_COLOR, STATUS_LABEL, isFinal } from "../lib/status";
import { LockNote } from "../components/LockNote";
import { splitRunRef } from "../lib/glob";
import { assertNever } from "../lib/exhaustive";
import {
  Card,
  Empty,
  ErrorNote,
  HostTag,
  AgentTag,
  LevelBadge,
  Loading,
  RunLink,
  Section,
  Since,
  StatusBadge,
} from "../components/bits";
import { ProgressBar } from "../components/ProgressBar";
import { ProgressChart } from "../components/ProgressChart";
import { SeriesChart, type ChartX } from "../components/SeriesChart";

export function RunPage() {
  const [params] = useSearchParams();
  const ref = params.get("r") ?? "";
  const w = useWatch(ref ? { q: "run", run: ref } : null);
  if (!ref) return <Empty>No run given.</Empty>;
  if (w.error && !w.data) return <ErrorNote error={w.error} />;
  if (!w.data) return <Loading />;
  return <RunBody d={w.data} />;
}

function RunBody({ d }: { d: RunDetail }) {
  const r = d.summary;
  const names = useMemo(() => d.series.map((s) => s.name).sort(), [d.series]);
  const view = useResolvedView(r, names);
  const tops = view ? topBars(view.progress) : [];
  return (
    <div className="min-w-0">
      <Header d={d} />
      {view && tops.length > 0 && (
        <Section title="Progress">
          <div className="grid grid-cols-1 gap-3 lg:grid-cols-2">
            {tops.map((t) => (
              <ProgressBlock key={t.name} r={r} view={view} top={t} />
            ))}
          </div>
        </Section>
      )}
      {view && <ResourcesPanel r={r} names={names} />}
      {view && (
        <Charts
          r={r}
          names={names.filter((n) => !isResourceSeries(n))}
          view={view}
          title="Series"
        />
      )}
      {view && names.some(isResourceSeries) && (
        <ResourceCharts
          r={r}
          names={names.filter(isResourceSeries)}
          view={view}
        />
      )}
      <Timeline r={r} />
      <div className="grid grid-cols-1 gap-x-6 lg:grid-cols-2">
        <Children d={d} />
        <Leases run={r.run} />
      </div>
      <Attrs attrs={r.attrs} />
      <Events run={r.run} />
    </div>
  );
}

function Header({ d }: { d: RunDetail }) {
  const r = d.summary;
  const { source } = splitRunRef(r.run);
  const chain = [...d.ancestors].reverse();
  const cmd = useCommand();
  const nav = useNavigate();
  const [, setPrefs] = useViewPrefs();
  const goal = runGoal(r.attrs);
  return (
    <div className="mb-5">
      {chain.length > 0 && (
        <nav
          className="mb-1 flex flex-wrap items-center gap-1 text-xs text-muted-foreground"
          aria-label="owner chain"
        >
          {chain.map((a) => (
            <span key={a} className="flex items-center gap-1">
              <RunLink run={a} /> <span aria-hidden>›</span>
            </span>
          ))}
        </nav>
      )}
      <div className="flex flex-wrap items-center gap-2">
        <StatusBadge status={r.status} />
        <RunTitle r={r} />
        <HostTag host={runHost(r.attrs)} />
        <AgentTag label={agentLabel(r.attrs)} />
        {r.archived && <ArchivedBadge />}
        <SurfaceBadge attrs={r.attrs} />
      </div>
      {goal && (
        <div className="mt-0.5 text-sm break-words text-muted-foreground select-text">
          {goal}
        </div>
      )}
      <div className="mt-1 flex flex-wrap gap-x-3 gap-y-1 text-xs text-muted-foreground">
        {r.title && <span className="break-all select-text">{r.run}</span>}
        <span>
          {STATUS_LABEL[r.status]} for <Since ts={r.status_since} />
        </span>
        <LockNote lock={r.lock} />
        <span>started {formatDateTime(parseTs(r.first_seen))}</span>
        <span>
          last message <Since ts={r.last_seen} suffix=" ago" />
        </span>
        <span>n = {r.n.toLocaleString()}</span>
        <ProjectLink id={r.project} />
        <Link
          to={logsHref({ run: r.run })}
          onClick={() =>
            setPrefs((p) => withLogsChildren(p, d.children.length > 0))
          }
        >
          logs{d.children.length > 0 ? " (with children)" : ""}
        </Link>
        <ArchiveRunButton r={r} className="text-xs" />
        {d.children.length > 0 && (
          <Link to={overviewHref({ under: r.run })}>focus on overview</Link>
        )}
        <Link to={`/fields/${encodeURIComponent(source)}`}>
          fields of {source}
        </Link>
        <button
          className="cursor-pointer border-0 bg-transparent p-0 text-xs text-red underline"
          disabled={cmd.pending}
          onClick={() => {
            if (
              !confirm(`Delete ${r.run} with all its series and events?

Its children are kept (they lose their owner link). This can't be undone.`)
            )
              return;
            void cmd
              .run({ cmd: "delete_run", run: r.run })
              .then(() => nav("/"));
          }}
        >
          delete run
        </button>
      </div>
      {r.reason && <div className="mt-1 text-sm text-subtext1">{r.reason}</div>}
      {r.waiting_on && (
        <div className="mt-1 text-sm text-subtext1">
          waiting on its job <RunLink run={r.waiting_on} />
        </div>
      )}
      <div className="mt-2 empty:hidden">
        <SessionActions attrs={r.attrs} />
      </div>
      <ErrorNote error={cmd.error} />
    </div>
  );
}

function ProgressBlock({
  r,
  view,
  top,
}: {
  r: RunSummary;
  view: ResolvedView;
  top: ProgressDef;
}) {
  const p = useProgress(r, view, top);
  const flavor = useFlavor();
  if (!p) return null;
  return (
    <Card>
      <ProgressBar p={p} attrs={r.attrs} guessed={view.from.progressGuessed} />
      {!isFinal(r.status) && (
        <div className="mt-2">
          <ProgressChart
            history={p.history}
            est={p.estimate}
            flavor={flavor}
            syncKey={`progress:${r.run}`}
          />
        </div>
      )}
      {p.estimate && (
        <div className="mt-1 text-xs text-muted-foreground">
          rate {(p.estimate.rate * 3_600_000 * 100).toFixed(1)}%/h from{" "}
          {p.estimate.used} points
        </div>
      )}
    </Card>
  );
}

// ------------------------------------------------------------ charts

function xKey(x: XAxis): string {
  return x.x === "series" ? `series:${x.name}` : x.x;
}
function parseXKey(k: string): XAxis {
  if (k.startsWith("series:")) return { x: "series", name: k.slice(7) };
  return { x: k as "time" | "n" | "step" };
}

function Charts({
  r,
  names,
  view,
  title,
}: {
  r: RunSummary;
  names: string[];
  view: ResolvedView;
  title: string;
}) {
  const flavor = useFlavor();
  const views = useViews();
  const cmd = useCommand();
  const [xk, setXk] = useState<string | null>(null);
  const [smoothing, setSmoothing] = useState(0);
  const [logOverride, setLogOverride] = useState<{ [k: string]: boolean }>({});
  const [showHidden, setShowHidden] = useState(false);
  const xAxis = xk ? parseXKey(xk) : view.x_axis;
  const w = useWatch(
    names.length ? { q: "series", run: r.run, names, max_points: 1500 } : null,
  );
  const norms = useMemo(() => {
    return new Map(
      (w.data?.series ?? []).map((s): [string, Norm] => [s.name, normalize(s)]),
    );
  }, [w.data]);
  const tops = topBars(view.progress);
  const p = useProgress(r, view, tops[0]);
  const finishAt =
    p?.estimate && p.estimate.remaining > 0 ? p.estimate.eta : null;
  const x: ChartX = {
    axis: xAxis,
    norm: xAxis.x === "series" ? norms.get(xAxis.name) : undefined,
    view: xAxis.x === "series" ? seriesViewOf(view, xAxis.name) : undefined,
  };
  const visible = names.filter(
    (n) =>
      (showHidden || !view.series[n]?.hidden) &&
      !(xAxis.x === "series" && xAxis.name === n),
  );
  const hiddenCount = names.filter((n) => view.series[n]?.hidden).length;
  const { source } = splitRunRef(r.run);
  const saveX = () => {
    const scope = { scope: "source" as const, source };
    const base = findView(views, scope) ?? {
      scope,
      x_axis: { x: "time" as const },
    };
    void cmd.run({ cmd: "put_view", ...base, x_axis: xAxis });
  };
  return (
    <Section
      title={title}
      right={
        <div className="flex flex-wrap items-center gap-2 text-sm">
          <label className="flex items-center gap-1">
            x
            <select
              className="select-field"
              value={xKey(xAxis)}
              onChange={(e) => setXk(e.target.value)}
            >
              <option value="time">time</option>
              <option value="n">message n</option>
              <option value="step">step (or n)</option>
              {names.map((n) => (
                <option key={n} value={`series:${n}`}>
                  series: {n}
                </option>
              ))}
            </select>
          </label>
          {xk && xKey(xAxis) !== xKey(view.x_axis) && (
            <Button
              size="sm"
              onClick={saveX}
              disabled={cmd.pending}
              data-tip={`Save as the default x-axis in the ${source} view`}
            >
              save for {source}
            </Button>
          )}
          <label
            className="flex items-center gap-1"
            data-tip="Exponential moving average"
          >
            smooth
            <input
              type="range"
              min={0}
              max={0.99}
              step={0.01}
              value={smoothing}
              onChange={(e) => setSmoothing(Number(e.target.value))}
              className="w-24"
            />
            <span className="w-8 tabular-nums text-xs">
              {smoothing.toFixed(2)}
            </span>
          </label>
          {hiddenCount > 0 && (
            <label className="flex items-center gap-1 text-xs">
              <input
                type="checkbox"
                checked={showHidden}
                onChange={(e) => setShowHidden(e.target.checked)}
              />{" "}
              hidden ({hiddenCount})
            </label>
          )}
        </div>
      }
    >
      <ErrorNote error={w.error ?? cmd.error} />
      {names.length === 0 ? (
        <Empty>No series yet.</Empty>
      ) : (
        <div className="grid grid-cols-1 gap-3 md:grid-cols-2 2xl:grid-cols-3">
          {visible.map((n, i) => {
            const norm = norms.get(n);
            const sv = seriesViewOf(view, n);
            const log = logOverride[n] ?? sv?.log_scale ?? false;
            return (
              <Card key={n} className="min-w-0 p-2">
                <div className="mb-1 flex items-center justify-between gap-2 text-sm">
                  <span className="truncate font-medium" data-tip={n}>
                    {sv?.label ? `${sv.label} ` : ""}
                    <span className="text-xs text-muted-foreground">
                      {sv?.label ? n : <span className="text-text">{n}</span>}
                    </span>
                    {sv?.unit && (
                      <span className="text-xs text-muted-foreground">
                        {" "}
                        ({sv.unit})
                      </span>
                    )}
                  </span>
                  <label className="flex shrink-0 items-center gap-1 text-xs text-muted-foreground">
                    <input
                      type="checkbox"
                      checked={log}
                      onChange={(e) =>
                        setLogOverride({
                          ...logOverride,
                          [n]: e.target.checked,
                        })
                      }
                    />{" "}
                    log
                  </label>
                </div>
                {norm ? (
                  <SeriesChart
                    norm={norm}
                    sv={sv}
                    x={x}
                    smoothing={smoothing}
                    log={log}
                    syncKey={`run:${r.run}:${xKey(xAxis)}`}
                    color={seriesColor(flavor, i)}
                    flavor={flavor}
                    finishAt={finishAt}
                  />
                ) : (
                  <div className="h-[180px]" />
                )}
                {norm?.bucketed && (
                  <div className="text-[10px] text-muted-foreground">
                    server-side buckets (avg)
                  </div>
                )}
              </Card>
            );
          })}
        </div>
      )}
    </Section>
  );
}

// ------------------------------------------------------------ timeline

interface Segment {
  status: RunStatus;
  from: number;
  to: number;
  reason: string | null;
}

/** Status segments from `status` events (assumed: name "status", attrs.status). */
export function segmentsFrom(
  events: { ts: string; attrs?: { [k: string]: JsonValue } }[],
  r: RunSummary,
  now: number,
): Segment[] {
  const pts = events
    .map((e) => ({
      t: parseTs(e.ts),
      status: e.attrs?.status,
      reason: e.attrs?.reason,
    }))
    .filter(
      (
        p,
      ): p is { t: number; status: RunStatus; reason: JsonValue | undefined } =>
        typeof p.status === "string" && p.status in STATUS_COLOR,
    )
    .sort((a, b) => a.t - b.t);
  const start = parseTs(r.first_seen);
  const segs: Segment[] = [];
  if (pts.length === 0 || pts[0]!.t > start + 1000) {
    segs.push({
      status: pts.length ? "running" : r.status,
      from: start,
      to: pts[0]?.t ?? now,
      reason: null,
    });
  }
  pts.forEach((p, i) =>
    segs.push({
      status: p.status,
      from: p.t,
      to: pts[i + 1]?.t ?? now,
      reason: typeof p.reason === "string" ? p.reason : null,
    }),
  );
  if (segs.length) {
    const last = segs[segs.length - 1]!;
    if (last.status !== r.status)
      segs.push({
        status: r.status,
        from: parseTs(r.status_since),
        to: now,
        reason: r.reason,
      });
    if (isFinal(r.status))
      segs[segs.length - 1]!.to = Math.max(
        segs[segs.length - 1]!.from,
        parseTs(r.status_since),
      );
  }
  return segs;
}

function Timeline({ r }: { r: RunSummary }) {
  const w = useWatch({ q: "events", run: r.run, name: "status", limit: 500 });
  const now = useNow(5000);
  const segs = useMemo(
    () =>
      segmentsFrom(
        w.data?.events ?? [],
        r,
        isFinal(r.status) ? parseTs(r.status_since) : now,
      ),
    [w.data, r, now],
  );
  if (segs.length === 0) return null;
  const t0 = segs[0]!.from;
  const t1 = Math.max(segs[segs.length - 1]!.to, t0 + 1);
  return (
    <Section title="State timeline">
      <div
        className="flex h-5 w-full overflow-hidden rounded bg-surface0"
        role="img"
        aria-label="state timeline"
      >
        {segs.map((s, i) => (
          <div
            key={i}
            style={{
              width: `${((s.to - s.from) / (t1 - t0)) * 100}%`,
              background: `rgb(var(--ctp-${STATUS_COLOR[s.status]}))`,
              minWidth: s.to > s.from ? 1 : 0,
            }}
            data-tip={`${STATUS_LABEL[s.status]} ${formatClock(s.from)} – ${formatClock(s.to)} (${formatDuration(s.to - s.from)})${s.reason ? `: ${s.reason}` : ""}`}
          />
        ))}
      </div>
      <div className="mt-1 flex justify-between text-[11px] text-muted-foreground">
        <span>{formatClock(t0)}</span>
        <span>{formatClock(t1)}</span>
      </div>
      <details className="mt-1 text-xs">
        <summary className="cursor-pointer text-muted-foreground">
          {segs.length} changes
        </summary>
        <ul className="m-0 mt-1 list-none p-0">
          {segs
            .slice()
            .reverse()
            .slice(0, 50)
            .map((s, i) => (
              <li key={i} className="flex flex-wrap items-center gap-2 py-0.5">
                <span className="w-28 tabular-nums text-muted-foreground">
                  {formatClock(s.from, now, true)}
                </span>
                <StatusBadge status={s.status} />
                <span className="tabular-nums text-muted-foreground">
                  {formatDuration(s.to - s.from)}
                </span>
                {s.reason && (
                  <span className="truncate text-subtext1">{s.reason}</span>
                )}
              </li>
            ))}
        </ul>
      </details>
    </Section>
  );
}

// ------------------------------------------------------------ side panels

function Children({ d }: { d: RunDetail }) {
  if (d.children.length === 0) return null;
  const kids = d.children
    .slice()
    .sort((a, b) => parseTs(b.first_seen) - parseTs(a.first_seen));
  return (
    <Section title={`Children (${kids.length})`}>
      <ul className="m-0 list-none p-0">
        {kids.map((c) => (
          <li
            key={c.id}
            className="flex min-w-0 flex-wrap items-center gap-2 border-b border-surface0 py-1"
          >
            <StatusBadge status={c.status} />
            <RunLink run={c.run} title={c.title} className="truncate" />
            <span className="text-xs text-muted-foreground">
              <Since ts={c.status_since} />
            </span>
          </li>
        ))}
      </ul>
    </Section>
  );
}

function LeaseState({ l }: { l: LeaseView }) {
  const st = l.state;
  switch (st.state) {
    case "granted":
      return (
        <span className="text-xs">
          held <Since ts={st.granted} /> · fence {st.fence}
        </span>
      );
    case "queued":
      return (
        <span className="text-xs font-medium">
          waiting #{st.position} for <Since ts={l.requested} />
        </span>
      );
    case "released":
    case "expired":
      return <span className="text-xs text-muted-foreground">{st.state}</span>;
    default:
      return assertNever(st);
  }
}

function Leases({ run }: { run: string }) {
  const w = useWatch({ q: "resources" });
  const leases = (w.data?.resources ?? []).flatMap((res) =>
    [...res.holders, ...res.queue].filter((l) => l.holder === run),
  );
  if (leases.length === 0) return null;
  return (
    <Section title="Leases">
      <ul className="m-0 list-none p-0 text-sm">
        {leases.map((l) => (
          <li
            key={l.id}
            className="flex flex-wrap items-center gap-2 border-b border-surface0 py-1"
          >
            <Link to="/resources" className="font-medium">
              {l.resource}
            </Link>
            <span className="text-xs text-muted-foreground">{l.mode}</span>
            <LeaseState l={l} />
            {l.note && (
              <span className="truncate text-xs text-muted-foreground">
                {l.note}
              </span>
            )}
          </li>
        ))}
      </ul>
    </Section>
  );
}

/** Nested objects as dotted `[key, text]` rows; other values as one row. */
function flatten(prefix: string, v: JsonValue): [string, string][] {
  if (v !== null && typeof v === "object" && !Array.isArray(v))
    return Object.entries(v).flatMap(([k, x]) =>
      flatten(prefix ? `${prefix}.${k}` : k, x),
    );
  return [[prefix, jsonToString(v)]];
}

function Attrs({ attrs }: { attrs: { [k: string]: JsonValue } }) {
  const rows = flatten("", attrs);
  if (rows.length === 0) return null;
  return (
    <Section title="Attrs">
      <dl className="m-0 grid grid-cols-[minmax(0,max-content)_minmax(0,1fr)] gap-x-4 gap-y-0.5 text-sm">
        {rows.map(([k, v]) => (
          <div key={k} className="contents">
            <dt className="truncate text-muted-foreground">{k}</dt>
            <dd className="m-0 break-all font-mono text-xs leading-5">{v}</dd>
          </div>
        ))}
      </dl>
    </Section>
  );
}

const LEVELS: Level[] = ["trace", "debug", "info", "warn", "error"];

function Events({ run }: { run: string }) {
  const [min, setMin] = useState<Level>("debug");
  const w = useWatch({ q: "events", run, min_level: min, limit: 200 });
  const events = w.data?.events ?? [];
  const now = useNow(30_000);
  return (
    <Section
      title="Events"
      right={
        <label className="flex items-center gap-1 text-sm">
          level ≥
          <select
            className="select-field"
            value={min}
            onChange={(e) => setMin(e.target.value as Level)}
          >
            {LEVELS.map((l) => (
              <option key={l} value={l}>
                {l}
              </option>
            ))}
          </select>
        </label>
      }
    >
      <ErrorNote error={w.error} />
      {events.length === 0 ? (
        <Empty>{w.loading ? "Loading…" : "No events at this level."}</Empty>
      ) : (
        <ul className="m-0 list-none p-0 text-sm">
          {events.map((e, i) => (
            <EventRow key={`${e.ts}-${i}`} e={e} now={now} />
          ))}
        </ul>
      )}
    </Section>
  );
}

function EventRow({ e, now }: { e: EventView; now: number }) {
  const d = describeEvent(e);
  return (
    <li className="flex min-w-0 flex-wrap items-baseline gap-x-2 border-b border-surface0 py-1">
      <span
        className="w-[5.5rem] shrink-0 tabular-nums text-xs text-muted-foreground"
        data-tip={e.ts}
      >
        {formatClock(parseTs(e.ts), now, true)}
      </span>
      <LevelBadge level={e.level} />
      {d.tag && <span className="font-mono text-xs text-mauve">{d.tag}</span>}
      {d.status && <StatusBadge status={d.status} />}
      <span className="min-w-0 flex-1 break-words select-text">{d.text}</span>
      {d.block && (
        <pre className="m-0 mt-1 max-h-60 w-full overflow-auto whitespace-pre-wrap break-all rounded bg-crust/40 p-2 font-mono text-xs">
          {d.block}
        </pre>
      )}
      {d.rest && (
        <details className="w-full pl-[5.5rem] text-xs">
          <summary className="cursor-pointer text-muted-foreground">
            attrs
          </summary>
          <pre className="m-0 overflow-x-auto whitespace-pre-wrap break-all font-mono">
            {JSON.stringify(d.rest, null, 2)}
          </pre>
        </details>
      )}
    </li>
  );
}

/** The run's project, linking to the overview filtered to it; roots on hover. */
function ProjectLink({ id }: { id: string | null }) {
  const w = useWatch({ q: "projects" });
  if (id === null) return <span>no project</span>;
  const p = w.data?.projects.find((x) => x.id === id);
  const tip = [id, ...(p?.roots ?? [])].join("\n");
  return (
    <span>
      project{" "}
      <Link
        to={overviewHref({ project: id })}
        data-tip={tip}
        className="font-medium select-text"
      >
        {p?.name ?? projectName(id, undefined)}
      </Link>
      {p && p.priority !== "normal" && (
        <span className="text-muted-foreground"> ({p.priority})</span>
      )}
    </span>
  );
}

/** Compact process / GPU readout with sparklines, when the relay sends stats. */
function ResourcesPanel({ r, names }: { r: RunSummary; names: string[] }) {
  const tiles = resourceReadouts(r.latest);
  if (
    tiles.length === 0 ||
    !names.some((n) => n.startsWith("proc.") || n.startsWith("gpu."))
  )
    return null;
  return (
    <Section title="Resources">
      <div className="grid grid-cols-2 gap-2 sm:grid-cols-3 xl:grid-cols-6">
        {tiles.map((t) => (
          <Card key={t.key} className="min-w-0 p-2">
            <div className="truncate text-xs text-muted-foreground">
              {t.label}
            </div>
            <div className="truncate text-[15px] font-semibold tabular-nums">
              {t.value}
            </div>
            <div className="truncate text-xs tabular-nums text-subtext1">
              {t.sub ?? " "}
            </div>
            <MiniSpark run={r.run} name={t.series} />
          </Card>
        ))}
      </div>
    </Section>
  );
}

/** A bare sparkline (no label), for the resources tiles. */
function MiniSpark({ run, name }: { run: string; name: string }) {
  const w = useWatch({ q: "series", run, names: [name], max_points: 120 });
  const s = w.data?.series.find((x) => x.name === name);
  const path = useMemo(() => {
    if (!s) return "";
    const n = normalize(s);
    const pts = n.ts_ms
      .map((t, i) => [t, n.v[i]!] as const)
      .filter(([, y]) => Number.isFinite(y));
    if (pts.length < 2) return "";
    const x0 = pts[0]![0],
      x1 = pts[pts.length - 1]![0];
    const lo = pts.reduce((m, [, y]) => Math.min(m, y), Infinity);
    const hi = pts.reduce((m, [, y]) => Math.max(m, y), -Infinity);
    return pts
      .map(
        ([x, y], i) =>
          `${i ? "L" : "M"}${(((x - x0) / Math.max(1, x1 - x0)) * 100).toFixed(1)},${(hi > lo ? 22 - ((y - lo) / (hi - lo)) * 20 : 12).toFixed(1)}`,
      )
      .join("");
  }, [s]);
  return (
    <svg
      viewBox="0 0 100 24"
      preserveAspectRatio="none"
      className="mt-1 block h-6 w-full"
      aria-hidden
    >
      {path && (
        <path
          d={path}
          fill="none"
          stroke="rgb(var(--ctp-sapphire))"
          strokeWidth={1.5}
          vectorEffect="non-scaling-stroke"
        />
      )}
    </svg>
  );
}

/** `proc.*` / `gpu.*` / `host.*` charts, folded by default and only fetched when opened. */
function ResourceCharts({
  r,
  names,
  view,
}: {
  r: RunSummary;
  names: string[];
  view: ResolvedView;
}) {
  const [open, setOpen] = useState(false);
  return (
    <details
      className="mb-6"
      open={open}
      onToggle={(e) => setOpen((e.target as HTMLDetailsElement).open)}
    >
      <summary className="mb-2 cursor-pointer text-[15px] font-semibold">
        Process and GPU charts ({names.length})
      </summary>
      {open && (
        <Charts r={r} names={names} view={view} title="Process and GPU" />
      )}
    </details>
  );
}
