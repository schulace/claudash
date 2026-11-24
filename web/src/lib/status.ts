import type { RunStatus } from "../gen/RunStatus";
import type { RunSummary } from "../gen/RunSummary";
import { parseTs } from "./time";

export const ALL_STATUSES: readonly RunStatus[] = [
  "running",
  "needs_input",
  "idle",
  "waiting",
  "queued",
  "error",
  "silent",
  "lost",
  "done",
];

export const STATUS_LABEL: { [S in RunStatus]: string } = {
  running: "running",
  needs_input: "needs input",
  idle: "idle",
  error: "error",
  done: "done",
  silent: "silent",
  lost: "lost",
  waiting: "waiting on its job",
  queued: "queued",
};

/**
 * Status → Catppuccin accent. needs_input and idle stand out (filled),
 * error is red, lost/silent are peach/yellow, done is muted.
 */
export const STATUS_COLOR: { [S in RunStatus]: string } = {
  running: "blue",
  needs_input: "mauve",
  idle: "sky",
  error: "red",
  done: "overlay1",
  silent: "yellow",
  lost: "peach",
  waiting: "teal",
  queued: "pink",
};

/** Filled badges for states that want a person; tinted for the rest. */
export const STATUS_FILLED: { [S in RunStatus]: boolean } = {
  running: false,
  needs_input: true,
  idle: true,
  error: true,
  done: false,
  silent: true,
  lost: true,
  // An agent waiting on its own job: nothing for you yet.
  waiting: false,
  // Waiting for a lock (the GPU): it goes on by itself.
  queued: false,
};

export const isFinal = (s: RunStatus) => s === "done" || s === "error";

/** States that belong in the "Needs you" strip (idle only for agents, see `wantsYou`). */
export const NEEDS_YOU: readonly RunStatus[] = [
  "needs_input",
  "idle",
  "error",
  "silent",
  "lost",
];
/** Errors and lost runs older than this drop out of "Needs you". */
export const NEEDS_YOU_MAX_AGE_MS = 24 * 3_600_000;
/** Sources whose `idle` means "an agent finished its turn and waits for you" (as the server counts). */
export const AGENT_SOURCES: readonly string[] = ["claude-code"];

/** Sources the server itself records under (`claudash/server`: audits of
 * server-wide actions). Not work you run, so not on the overview. */
export const SYSTEM_SOURCES: readonly string[] = ["claudash"];

/** Is this one of the server's own runs? */
export function isSystemRun(r: Pick<RunSummary, "run">): boolean {
  return SYSTEM_SOURCES.includes(r.run.slice(0, r.run.indexOf("/")));
}

/** Does this run want a person? Same rule as the server's `needs_you` count. */
export function wantsYou(r: RunSummary, now = Date.now()): boolean {
  if (!NEEDS_YOU.includes(r.status)) return false;
  // An agent only once a turn ended: a session just opened or resumed and
  // not yet given anything waits quietly (`claude_turn_ended`).
  if (r.status === "idle")
    return (
      AGENT_SOURCES.includes(r.run.slice(0, r.run.indexOf("/"))) &&
      r.attrs.claude_turn_ended === true
    );
  if (r.status === "error" || r.status === "lost")
    return now - parseTs(r.status_since) < NEEDS_YOU_MAX_AGE_MS;
  return true;
}

/** Runs that need a person, oldest first. */
export function needsYou(
  runs: readonly RunSummary[],
  now = Date.now(),
): RunSummary[] {
  return runs
    .filter((r) => wantsYou(r, now))
    .sort((a, b) => parseTs(a.status_since) - parseTs(b.status_since));
}
