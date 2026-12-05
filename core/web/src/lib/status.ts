import type { RunStatus } from "../gen/RunStatus";
import type { RunSummary } from "../gen/RunSummary";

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
 * What has to be true for a run to be in each status: the status badge's
 * tooltip. Mirrors the server's rules (`runstate.rs`: `Facts::of`,
 * `PRECEDENCE`) and what the relay reports (`wrap.rs`, `hook.rs`); the
 * times are the server defaults (`[runs]` in claudash.toml: `expect` 2 min,
 * `silent_after` 5 min), which a run can override for itself.
 */
export const STATUS_MEANING: { [S in RunStatus]: string } = {
  running:
    "Running: the run reported running. A wrapped command (claudash relay run) started, or an agent session got a prompt or is using tools. A run that only sent its title or goal also starts out as running.",
  needs_input:
    "Needs input: the run reported needs_input. An agent session is waiting on a permission prompt or a question.",
  idle: "Idle: the run reported idle. An agent session finished its turn (or just started) and waits for your next prompt.",
  waiting:
    "Waiting on its job: the agent reported idle, but a job it is waiting on (a child run it awaits) is still running, even if it has gone quiet. Nothing for you to do yet; it goes back to idle when the job ends.",
  queued:
    "Queued: the run is waiting in a lock's queue (e.g. the GPU) and can't go on yet. It starts by itself when the lock is free.",
  error:
    "Error: the run reported error. The wrapped command exited with a non-zero code, was stopped, or couldn't start; or an agent's turn ended with an error. Final: it stays until the run reports running, idle or needs input again.",
  silent:
    "Silent: the run reported running, the relay's heartbeat indicates the process is alive, and no output lines, metrics, events, or state changes have happened in the last 5 minutes. Heartbeat process stats (CPU, disk, GPU) don't count as activity.",
  lost: "Lost: the run's liveness is watched (it sent heartbeats, or it reported running and isn't waiting for you), and nothing at all, not even a heartbeat, has arrived for 3× its expected interval (6 minutes). Any locks it held are released.",
  done: "Done: the run reported done. The wrapped command exited with code 0, or the agent session or subagent ended. Final: it stays until the run reports running, idle or needs input again.",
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

/**
 * `done` and `error` are final (as on the server: `RunStatus::is_final`; a
 * `state` message reopens). Checked against the server's own answer in
 * `gen/status_facts.json` by `status.test.ts`.
 */
export const FINAL: { [S in RunStatus]: boolean } = {
  running: false,
  needs_input: false,
  idle: false,
  error: true,
  done: true,
  silent: false,
  lost: false,
  waiting: false,
  queued: false,
};

export const isFinal = (s: RunStatus) => FINAL[s];

/** Counted as active: not archived and not final (`ProjectInfo.active`). */
export const isActive = (r: Pick<RunSummary, "status" | "archived">) =>
  !r.archived && !isFinal(r.status);

/** Sources the server itself records under (`claudash/server`: audits of
 * server-wide actions). Not work you run, so not on the overview. */
export const SYSTEM_SOURCES: readonly string[] = ["claudash"];

/** Is this one of the server's own runs? */
export function isSystemRun(r: Pick<RunSummary, "run">): boolean {
  return SYSTEM_SOURCES.includes(r.run.slice(0, r.run.indexOf("/")));
}
