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
 * What has to be true for a run to be in each status: the status badge's
 * tooltip. Mirrors the server's rules (`runstate.rs`: `Facts::of`,
 * `PRECEDENCE`) and what the relay reports (`wrap.rs`, `hook.rs`); the
 * times are the server defaults (`[runs]` in claudash.toml: `expect` 2 min,
 * `silent_after` 5 min), which a run can override for itself.
 */
export const STATUS_MEANING: { [S in RunStatus]: string } = {
  running:
    "Running: the run reported running. A wrapped command (claudash relay run) started, or a Claude Code session got a prompt or is using tools. A run that only sent its title or goal also starts out as running.",
  needs_input:
    "Needs input: the run reported needs_input. A Claude Code session is waiting on a permission prompt or a question (e.g. an MCP elicitation).",
  idle: "Idle: the run reported idle. A Claude Code session finished its turn (or just started) and waits for your next prompt.",
  waiting:
    "Waiting on its job: the agent reported idle, but a job it is waiting on (a child run it awaits) is still running, even if it has gone quiet. Nothing for you to do yet; it goes back to idle when the job ends.",
  queued:
    "Queued: the run is waiting in a lock's queue (e.g. the GPU) and can't go on yet. It starts by itself when the lock is free.",
  error:
    "Error: the run reported error. The wrapped command exited with a non-zero code, was stopped, or couldn't start; or a Claude Code turn ended with an error. Final: it stays until the run reports running, idle or needs input again.",
  silent:
    "Silent: the run reported running, the relay's heartbeat indicates the process is alive, and no output lines, metrics, events, or state changes have happened in the last 5 minutes. Heartbeat process stats (CPU, disk, GPU) don't count as activity.",
  lost: "Lost: the run's liveness is watched (it sent heartbeats, or it reported running and isn't waiting for you), and nothing at all, not even a heartbeat, has arrived for 3× its expected interval (6 minutes). Any locks it held are released.",
  done: "Done: the run reported done. The wrapped command exited with code 0, or the Claude Code session or subagent ended. Final: it stays until the run reports running, idle or needs input again.",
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

/** `done` and `error` are final (as on the server; a `state` message reopens). */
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

/** States that belong in the "Needs you" strip (idle only for agents, see `wantsYou`). */
export const NEEDS_YOU: readonly RunStatus[] = [
  "needs_input",
  "idle",
  "error",
  "silent",
  "lost",
];
/** Errors and lost runs older than this drop out of "Needs you", unless
 * Settings says otherwise (`needsYouMaxAge`). */
export const DEFAULT_NEEDS_YOU_MAX_AGE_H = 3;
const DEFAULT_MAX_AGE_MS = DEFAULT_NEEDS_YOU_MAX_AGE_H * 3_600_000;
/** Sources whose `idle` means "an agent finished its turn and waits for you" (as the server counts). */
export const AGENT_SOURCES: readonly string[] = ["claude-code"];

/** Sources the server itself records under (`claudash/server`: audits of
 * server-wide actions). Not work you run, so not on the overview. */
export const SYSTEM_SOURCES: readonly string[] = ["claudash"];

/** Is this one of the server's own runs? */
export function isSystemRun(r: Pick<RunSummary, "run">): boolean {
  return SYSTEM_SOURCES.includes(r.run.slice(0, r.run.indexOf("/")));
}

const always = () => true;
const never = () => false;
const recent = (r: RunSummary, now: number, maxAgeMs: number) =>
  now - parseTs(r.status_since) < maxAgeMs;

/**
 * Per status: does a run in it want a person? The states in `NEEDS_YOU`
 * can; the rest never do.
 */
export const WANTS_YOU: {
  [S in RunStatus]: (r: RunSummary, now: number, maxAgeMs: number) => boolean;
} = {
  needs_input: always,
  silent: always,
  // An agent only once a turn ended: a session just opened or resumed and
  // not yet given anything waits quietly (`claude_turn_ended`).
  idle: (r) =>
    AGENT_SOURCES.includes(r.run.slice(0, r.run.indexOf("/"))) &&
    r.attrs.claude_turn_ended === true,
  error: recent,
  lost: recent,
  running: never,
  done: never,
  waiting: never,
  queued: never,
};

/**
 * Does this run want a person? The server's `needs_you` count has no age
 * limit, so the UI counts from its own list instead.
 */
export function wantsYou(
  r: RunSummary,
  now = Date.now(),
  maxAgeMs = DEFAULT_MAX_AGE_MS,
): boolean {
  return WANTS_YOU[r.status](r, now, maxAgeMs);
}

/** Runs that need a person, oldest first. */
export function needsYou(
  runs: readonly RunSummary[],
  now = Date.now(),
  maxAgeMs = DEFAULT_MAX_AGE_MS,
): RunSummary[] {
  return runs
    .filter((r) => wantsYou(r, now, maxAgeMs))
    .sort((a, b) => parseTs(a.status_since) - parseTs(b.status_since));
}
