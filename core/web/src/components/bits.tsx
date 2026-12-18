// Small shared UI pieces.
import type { ReactNode } from "react";
import { Link } from "react-router-dom";
import { cn } from "cn";
import { Card as CardRoot } from "./ui/card";
import type { RunStatus } from "../gen/RunStatus";
import type { Level } from "../gen/Level";
import type { RunRef } from "../gen/RunRef";
import {
  STATUS_COLOR,
  STATUS_FILLED,
  STATUS_LABEL,
  STATUS_MEANING,
} from "../lib/status";
import { formatDuration, parseTs } from "../lib/time";
import { useNow } from "../lib/hooks";
import { splitRunRef } from "../lib/glob";

export function runPath(ref: RunRef): string {
  return `/run?r=${encodeURIComponent(ref)}`;
}

/** A launcher that ended but whose jobs still run (see `isLaunched`). */
const LAUNCHED_MEANING =
  "Launched: the run itself is done (its command exited 0), but a job it started is still going, listed under it. Nothing for you to do here; follow the job.";

export function StatusBadge({
  status,
  launched = false,
  className = "",
}: {
  status: RunStatus;
  /** Show a `done` launcher with live jobs as "launched". */
  launched?: boolean;
  className?: string;
}) {
  const asLaunched = launched && status === "done";
  const c = asLaunched ? "teal" : STATUS_COLOR[status];
  const filled = STATUS_FILLED[status];
  const style = filled
    ? { background: `rgb(var(--ctp-${c}))`, color: `rgb(var(--on-${c}))` }
    : {
        background: `rgb(var(--ctp-${c}) / 0.16)`,
        color: "rgb(var(--ctp-text))",
      };
  return (
    <span
      className={`inline-flex items-center gap-1 rounded px-1.5 py-px text-xs font-semibold whitespace-nowrap ${className}`}
      style={style}
      data-tip={asLaunched ? LAUNCHED_MEANING : STATUS_MEANING[status]}
    >
      {!filled && (
        <span
          className="inline-block size-2 rounded-full"
          style={{ background: `rgb(var(--ctp-${c}))` }}
        />
      )}
      {asLaunched ? "launched" : STATUS_LABEL[status]}
    </span>
  );
}

const LEVEL_COLOR: { [L in Level]: string } = {
  trace: "overlay1",
  debug: "sapphire",
  info: "blue",
  warn: "yellow",
  error: "red",
};

export function LevelBadge({ level }: { level: Level }) {
  const c = LEVEL_COLOR[level];
  const strong = level === "warn" || level === "error";
  return (
    <span
      className="inline-block w-12 rounded px-1 text-center text-[11px] font-semibold uppercase"
      style={
        strong
          ? { background: `rgb(var(--ctp-${c}))`, color: `rgb(var(--on-${c}))` }
          : { background: `rgb(var(--ctp-${c}) / 0.16)` }
      }
    >
      {level}
    </span>
  );
}

/** "4m 05s", ticking. */
export function Since({ ts, suffix = "" }: { ts: string; suffix?: string }) {
  const now = useNow(1000);
  return (
    <span
      className="tabular-nums"
      data-tip={new Date(parseTs(ts)).toLocaleString()}
    >
      {formatDuration(Math.max(0, now - parseTs(ts)))}
      {suffix}
    </span>
  );
}

export function RunLink({
  run,
  title,
  className = "",
}: {
  run: RunRef;
  title?: string | null;
  className?: string;
}) {
  const { source, name } = splitRunRef(run);
  return (
    <Link
      to={runPath(run)}
      className={`min-w-0 no-underline select-text hover:underline ${className}`}
      style={{ color: "inherit" }}
      data-tip={title ? `${title}\n${run}` : run}
    >
      {title ? (
        <span className="font-medium">{title}</span>
      ) : (
        <>
          <span className="text-muted-foreground">{source}/</span>
          <span className="font-medium">{name}</span>
        </>
      )}
    </Link>
  );
}

/** The machine a run is on, as a small tag. */
export function HostTag({ host }: { host: string | null }) {
  if (!host) return null;
  return (
    <span
      className="max-w-[10rem] truncate rounded bg-surface0 px-1 font-mono text-[11px] text-subtext1 select-text"
      data-tip={`host: ${host}`}
    >
      {host}
    </span>
  );
}

/** Which agent (model) a session is, and its effort: `agentLabel`. */
export function AgentTag({ label }: { label: string | null }) {
  if (!label) return null;
  return (
    <span
      className="max-w-[14rem] truncate rounded bg-surface0 px-1 font-mono text-[11px] text-lavender select-text"
      data-tip={`agent: ${label}`}
    >
      {label}
    </span>
  );
}

export function Card({
  children,
  className = "",
}: {
  children: ReactNode;
  className?: string;
}) {
  // shadcn Card: block layout with the old padding, on the catppuccin tokens.
  return (
    <CardRoot className={cn("gap-0 py-0 p-3", className)}>{children}</CardRoot>
  );
}

export function Section({
  title,
  right,
  children,
}: {
  title: ReactNode;
  right?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section className="mb-6">
      <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
        <h2 className="m-0 text-[15px] font-semibold">{title}</h2>
        {right}
      </div>
      {children}
    </section>
  );
}

export function Empty({ children }: { children: ReactNode }) {
  return (
    <div className="rounded-lg border border-dashed border-surface1 p-4 text-center text-muted-foreground">
      {children}
    </div>
  );
}

export function ErrorNote({ error }: { error: Error | null | undefined }) {
  if (!error) return null;
  return (
    <div
      className="my-2 rounded border border-red/40 bg-red/10 px-3 py-2 text-sm select-text"
      role="alert"
    >
      {error.message}
    </div>
  );
}

export function Loading() {
  return <div className="p-4 text-muted-foreground">Loading…</div>;
}

/** A "guess" marker for defaults that aren't saved. */
export function Guess({
  title = "a default guess, not saved",
}: {
  title?: string;
}) {
  return (
    <span
      className="ml-1 rounded border border-dashed border-overlay0 px-1 text-[10px] uppercase text-muted-foreground"
      data-tip={title}
    >
      guess
    </span>
  );
}
