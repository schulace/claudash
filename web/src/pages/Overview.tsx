import { useMemo, useState } from "react";
import type { RunSummary } from "../gen/RunSummary";
import { useWatch } from "../api/hooks";
import { needsYou, isFinal, STATUS_COLOR } from "../lib/status";
import { buildTree, countTree, type RunNode } from "../lib/tree";
import { useProgress, useResolvedView } from "../lib/hooks";
import { seriesViewOf } from "../lib/views";
import { toRfc3339 } from "../lib/time";
import { Empty, ErrorNote, Guess, Loading, RunLink, Section, Since, StatusBadge } from "../components/bits";
import { ProgressBar } from "../components/ProgressBar";
import { Sparkline } from "../components/Sparkline";

const FINISHED_WINDOW_MS = 48 * 3_600_000;

function NeedsYouCard({ r }: { r: RunSummary }) {
  const c = STATUS_COLOR[r.status];
  return (
    <div className="flex min-w-0 flex-col gap-1 rounded-lg border bg-mantle p-2.5" style={{ borderColor: `rgb(var(--ctp-${c}) / 0.7)` }}>
      <div className="flex items-center justify-between gap-2">
        <StatusBadge status={r.status} />
        <span className="text-xs text-muted">
          for <Since ts={r.status_since} />
        </span>
      </div>
      <RunLink run={r.run} title={r.title} className="truncate" />
      <div className="truncate text-xs text-muted">{r.title ? r.run : ""}</div>
      {r.reason && <div className="truncate text-xs text-subtext1" title={r.reason}>{r.reason}</div>}
    </div>
  );
}

function RunRow({ r, depth, orphanOf }: { r: RunSummary; depth: number; orphanOf: string | null }) {
  const view = useResolvedView(r);
  const p = useProgress(r, view);
  const pinned = view?.pinned ?? null;
  return (
    <div className="flex min-w-0 flex-col gap-2 border-b border-surface0 py-2 sm:flex-row sm:items-center" style={{ paddingLeft: Math.min(depth, 4) * 14 }}>
      <div className="min-w-0 flex-1">
        <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
          {depth > 0 && <span className="text-overlay0" aria-hidden>└</span>}
          <StatusBadge status={r.status} />
          <RunLink run={r.run} title={r.title} className="truncate" />
          <span className="text-xs text-muted">
            <Since ts={r.status_since} />
          </span>
          {orphanOf && <span className="truncate text-xs text-muted">· owner {orphanOf}</span>}
        </div>
        {r.title && <div className="truncate text-xs text-muted">{r.run}</div>}
        {r.reason && !isFinal(r.status) && <div className="truncate text-xs text-subtext1">{r.reason}</div>}
        {p && (
          <div className="mt-1.5 max-w-xl">
            <ProgressBar p={p} attrs={r.attrs} guessed={view?.from.progressGuessed} compact />
          </div>
        )}
      </div>
      {pinned && (
        <div className="flex items-center">
          <Sparkline run={r.run} name={pinned} sv={view ? seriesViewOf(view, pinned) : undefined} />
          {view?.from.pinnedGuessed && <Guess title="sparkline series guessed; pin one on the Fields page" />}
        </div>
      )}
    </div>
  );
}

function hasActive(n: RunNode): boolean {
  return !isFinal(n.run.status) || n.children.some(hasActive);
}

function Tree({ nodes, depth }: { nodes: RunNode[]; depth: number }) {
  const active = nodes.filter(hasActive);
  const finished = nodes.filter((n) => !hasActive(n));
  return (
    <>
      {active.map((n) => (
        <div key={n.run.id}>
          <RunRow r={n.run} depth={depth} orphanOf={n.orphanOf} />
          <Tree nodes={n.children} depth={depth + 1} />
        </div>
      ))}
      {finished.length > 0 && depth > 0 && <FinishedGroup nodes={finished} depth={depth} />}
    </>
  );
}

function FinishedGroup({ nodes, depth }: { nodes: RunNode[]; depth: number }) {
  const [open, setOpen] = useState(false);
  return (
    <div style={{ paddingLeft: Math.min(depth, 4) * 14 }}>
      <button className="my-1 cursor-pointer border-0 bg-transparent p-1 text-xs text-muted hover:text-text" onClick={() => setOpen(!open)}>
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
      <div className="flex min-w-0 flex-wrap items-center gap-2 py-1 text-sm" style={{ paddingLeft: depth * 14 }}>
        <StatusBadge status={r.status} />
        <RunLink run={r.run} title={r.title} className="truncate" />
        <span className="text-xs text-muted">
          <Since ts={r.status_since} suffix=" ago" />
        </span>
        {r.reason && <span className="truncate text-xs text-muted">· {r.reason}</span>}
      </div>
      {n.children.map((c) => (
        <FinishedRow key={c.run.id} n={c} depth={depth + 1} />
      ))}
    </>
  );
}

export function Overview() {
  const active = useWatch({ q: "runs", active: true });
  const [after] = useState(() => toRfc3339(Math.floor((Date.now() - FINISHED_WINDOW_MS) / 3_600_000) * 3_600_000));
  const finished = useWatch({ q: "runs", status: ["done", "error"], last_seen_after: after, limit: 200 });
  const runs = useMemo(() => {
    const m = new Map<number, RunSummary>();
    for (const r of finished.data?.runs ?? []) m.set(r.id, r);
    for (const r of active.data?.runs ?? []) m.set(r.id, r);
    return [...m.values()];
  }, [active.data, finished.data]);
  const needs = needsYou(runs);
  const tree = useMemo(() => buildTree(runs), [runs]);
  const activeRoots = tree.filter(hasActive);
  const finishedRoots = tree.filter((n) => !hasActive(n));
  if (active.loading && !active.data) return <Loading />;
  return (
    <div>
      <ErrorNote error={active.error ?? finished.error} />
      <Section title={<>Needs you {needs.length > 0 && <span className="text-muted">({needs.length})</span>}</>}>
        {needs.length === 0 ? (
          <Empty>Nothing needs you right now.</Empty>
        ) : (
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2 lg:grid-cols-3">
            {needs.map((r) => (
              <NeedsYouCard key={r.id} r={r} />
            ))}
          </div>
        )}
      </Section>
      <Section title="Active">
        {activeRoots.length === 0 ? <Empty>No active runs.</Empty> : <Tree nodes={activeRoots} depth={0} />}
      </Section>
      {finishedRoots.length > 0 && (
        <details className="mb-6">
          <summary className="cursor-pointer text-[15px] font-semibold">
            Finished <span className="text-sm font-normal text-muted">(active in the last 48 h, {countTree(finishedRoots)})</span>
          </summary>
          <div className="mt-2">
            {finishedRoots.map((n) => (
              <FinishedRow key={n.run.id} n={n} depth={0} />
            ))}
          </div>
        </details>
      )}
    </div>
  );
}
