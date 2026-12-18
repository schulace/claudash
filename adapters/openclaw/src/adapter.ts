// The per-session state machine: OpenClaw hook events in, claudash ingest
// messages out. It knows nothing about OpenClaw's plugin API (index.ts maps
// hooks onto these methods), so it runs under `bun test` with fakes.
//
// One OpenClaw gateway hosts many sessions, so all state is keyed by
// sessionKey, and a run is created lazily on the first event seen for a key:
// `session_start` does not fire again for sessions that existed before a
// gateway restart.

import {
  isCronKey,
  isUnreportedKey,
  oneLine,
  parseSessionKey,
  runRefFor,
  SOURCE,
  titleFromPrompt,
  type ParsedKey,
} from "./naming.ts";
import type { Json } from "./queue.ts";
import type { KeyMemory } from "./key-memory.ts";

// Agent sessions send no heartbeats; a long turn can go quiet for minutes.
export const EXPECT = "30m";
export const TITLE_LEN = 60;
export const MSG_LEN = 200;

/** Tools the goal gate holds once per session until a goal is set. */
const GATED_TOOLS = new Set(["exec", "edit", "write", "apply_patch"]);
const DESCRIBE_RE = /claudash(\.exe)?\s+relay\s+describe\b/;
const DESCRIBE_GOAL_RE = /claudash(\.exe)?\s+relay\s+describe\b[^\n]*--goal/;
const DESCRIBE_TITLE_RE = /claudash(\.exe)?\s+relay\s+describe\b[^\n]*--title/;

export const GOAL_LINE = `Give this session a dashboard goal as soon as you understand the task, before editing files or running commands: claudash relay describe --title "<3-6 words>" --goal "<one sentence: what you're working towards>". Run it again when the task changes.`;
/** For cron sessions, which have no run: the workspace rules may still ask them for a goal, and `describe` fails without a run. */
export const CRON_LINE =
  "This scheduled run is not shown on the claudash dashboard, so it needs no goal: skip `claudash relay describe`. Start jobs over a minute with `claudash relay run` as usual; they get their own entry.";
export const GATE_REASON = `First set this session's dashboard goal: claudash relay describe --title "<3-6 words>" --goal "<one sentence: what you're working towards>", then repeat this call.`;

export type Deps = {
  post: (msgs: Json[]) => void;
  /** `claudash relay project <dir>` attrs; may resolve later or to {}. */
  projectAttrs?: (cwd: string) => Promise<Json>;
  /** Tell the daemon where this run takes nudges (`on: false` forgets it). */
  registerInbox?: (run: string, key: string, on: boolean) => void;
  sessionUrl?: (key: string) => string | undefined;
  /** Attrs that let the dashboard open the session in the OpenClaw app. */
  appAttrs?: (key: string) => Record<string, string>;
  surface?: string;
  goalGate?: boolean;
  /** CLAUDASH_OWNER of the gateway process: the parent of its session runs. */
  inheritedOwner?: string;
  now?: () => number;
  /** Idle sessions with nothing pending are dropped after this (default 6 h); they come back lazily. */
  idleTtlMs?: number;
  /**
   * Sessions that already have a title, across gateway restarts. With it, a
   * session first seen mid-life is named by its next prompt; without it,
   * only a session's first prompt names it.
   */
  titles?: KeyMemory;
  /** which sessions have a goal */
  goals?: KeyMemory;
};

export const IDLE_TTL_MS = 6 * 3600_000;
const MAX_ENDED = 200;
const MAX_PARENTS = 500;

export type Ctx = {
  sessionKey?: string;
  sessionId?: string;
  agentId?: string;
  runId?: string;
  modelId?: string;
  modelProviderId?: string;
  workspaceDir?: string;
  trigger?: string;
  jobId?: string;
};

export type Session = {
  key: string;
  run: string;
  parsed: ParsedKey;
  sessionId?: string;
  owner?: string;
  titled: boolean;
  goalSet: boolean;
  goalGateUsed: boolean;
  active: boolean;
  activeRunId?: string;
  stopped: boolean;
  /** approval id -> reason shown on the dashboard */
  pending: Map<string, string>;
  model?: string;
  effort?: string | null;
  cwd?: string;
  /** a one-shot subagent: done when its turn ends */
  oneShot: boolean;
  subagentMode?: "run" | "session";
  done: boolean;
  /** the sessionId compaction said comes next (session_end nextSessionId) */
  expectSessionId?: string;
  compacting?: boolean;
  lastSeen: number;
};

/** What is kept of a finished subagent run, so subagent_ended can correct it. */
type Ended = { run: string; owner?: string; state: "done" | "error" };

type ApprovalEvent = {
  runId?: string;
  stream?: string;
  sessionKey?: string;
  data?: Record<string, unknown>;
};

function str(v: unknown): string | undefined {
  return typeof v === "string" && v.trim() ? v : undefined;
}

function lastAssistant(
  messages: unknown[] | undefined,
): Record<string, unknown> | undefined {
  if (!Array.isArray(messages)) return undefined;
  const m = messages.at(-1) as Record<string, unknown> | null | undefined;
  return m && typeof m === "object" && m.role === "assistant" ? m : undefined;
}

/** No assistant message in the history yet: this is the session's first prompt. */
function isFirstPrompt(messages: unknown[] | undefined): boolean {
  return (
    !Array.isArray(messages) ||
    !messages.some(
      (m) => (m as { role?: unknown } | null)?.role === "assistant",
    )
  );
}

function effortOf(v: unknown): string | null | undefined {
  const s = str(v)?.toLowerCase();
  if (s === undefined) return undefined;
  return s === "off" || s === "none" ? null : s;
}

export class Adapter {
  readonly sessions = new Map<string, Session>();
  /** OpenClaw run id -> sessionKey, for agent events without a key */
  private runKeys = new Map<string, string>();
  /** child sessionKey -> parent run, from subagent_spawned */
  private parents = new Map<
    string,
    { owner?: string; mode?: "run" | "session"; label?: string }
  >();
  /** finished subagent runs, for subagent_ended (item: a timeout is an error, not "done") */
  private ended = new Map<string, Ended>();
  /** keys we finished: a repeated session_end (seen live on sessions.delete) must not end them twice */
  private finished = new Set<string>();

  constructor(private deps: Deps) {}

  private now(): number {
    return this.deps.now ? this.deps.now() : Date.now();
  }

  /**
   * Drops idle sessions with nothing pending that weren't seen for the TTL.
   * Their inbox registration stays, and the next hook re-creates them.
   */
  sweep(): number {
    const ttl = this.deps.idleTtlMs ?? IDLE_TTL_MS;
    const cutoff = this.now() - ttl;
    let n = 0;
    for (const [k, s] of this.sessions) {
      if (!s.active && s.pending.size === 0 && s.lastSeen < cutoff) {
        this.sessions.delete(k);
        n++;
      }
    }
    return n;
  }

  // ---- messages ----

  private msg(s: Session, body: Json): Json {
    return {
      run: s.run,
      level: "info",
      ...(s.owner ? { owner: s.owner } : {}),
      ...body,
    };
  }
  private state(s: Session, st: string, reason?: string, level = "info"): Json {
    return this.msg(s, {
      kind: "state",
      state: st,
      level,
      ...(reason ? { reason } : {}),
    });
  }
  private meta(s: Session, attrs: Json, title?: string): Json {
    return this.msg(s, {
      kind: "run",
      attrs,
      expect: EXPECT,
      ...(title ? { title } : {}),
    });
  }
  private surfaceOf(p: ParsedKey): string {
    if (p.kind === "subagent") return "subagent";
    return this.deps.surface ?? SOURCE;
  }

  // ---- runs ----

  /**
   * The session for a key, created (and reported idle) on first sight. This
   * is a real start (a prompt, a tool call, session_start, a spawn): it also
   * clears the finished mark. An end-of-turn hook uses `live` instead.
   */
  ensure(key: string, ctx: Ctx = {}): Session {
    this.finished.delete(key);
    return this.create(key, ctx);
  }

  /** The session for a key, unless we finished it: a late end-of-turn hook must not resurrect a run. */
  live(key: string, ctx: Ctx = {}): Session | undefined {
    return this.finished.has(key) ? undefined : this.create(key, ctx);
  }

  private create(key: string, ctx: Ctx): Session {
    let s = this.sessions.get(key);
    if (s && !s.done) {
      s.lastSeen = this.now();
      return s;
    }
    const parsed = parseSessionKey(key, ctx.agentId);
    const parent = this.parents.get(key);
    this.ended.delete(key);
    s = {
      key,
      run: runRefFor(key, ctx.agentId),
      parsed,
      sessionId: ctx.sessionId,
      // claudash keeps the first owner it sees: a subagent gets none until
      // subagent_spawned names its parent.
      owner:
        parent?.owner ??
        (parsed.kind === "subagent" ? undefined : this.deps.inheritedOwner),
      titled: this.deps.titles?.has(key) ?? false,
      goalSet: this.deps.goals?.has(key) ?? false,
      goalGateUsed: false,
      active: false,
      stopped: false,
      pending: new Map(),
      model: ctx.modelId,
      effort: undefined,
      cwd: ctx.workspaceDir,
      // a subagent whose parent info is lost (gateway restart) is not assumed one-shot; subagent_ended ends it
      oneShot:
        parsed.kind === "subagent" && !!parent && parent.mode !== "session",
      subagentMode: parent?.mode,
      done: false,
      lastSeen: this.now(),
    };
    this.sessions.set(key, s);
    let url: string | undefined;
    try {
      url = this.deps.sessionUrl?.(key);
    } catch {
      url = undefined;
    }
    const attrs: Json = {
      agent: s.model ?? true,
      surface: this.surfaceOf(parsed),
      resume: `openclaw resume ${key}`,
      turn_ended: false,
      ...(s.cwd ? { cwd: s.cwd } : {}),
      ...(url ? { session_url: url } : {}),
      ...this.deps.appAttrs?.(key),
    };
    // Report before anything async, so this idle comes before the turn's running.
    const label =
      !s.titled && parent?.label ? oneLine(parent.label, TITLE_LEN) : undefined;
    this.deps.post([this.meta(s, attrs, label), this.state(s, "idle")]);
    if (label) this.markTitled(s);
    this.deps.registerInbox?.(s.run, key, true);
    if (s.cwd) this.loadProject(s, s.cwd);
    return s;
  }

  private markTitled(s: Session): void {
    s.titled = true;
    this.deps.titles?.add(s.key);
  }

  private loadProject(s: Session, cwd: string): void {
    const p = this.deps.projectAttrs?.(cwd);
    if (!p) return;
    void p
      .then((attrs) => {
        if (
          Object.keys(attrs).length > 0 &&
          this.sessions.get(s.key) === s &&
          s.cwd === cwd
        )
          this.deps.post([this.meta(s, attrs)]);
      })
      .catch(() => {});
  }

  private modelAttrs(s: Session): Json {
    return {
      agent: s.model ?? true,
      ...(s.effort !== undefined ? { effort: s.effort } : {}),
    };
  }

  private keyOf(
    ctx: { sessionKey?: string },
    event?: { sessionKey?: string; runId?: string },
  ): string | undefined {
    const key =
      str(event?.sessionKey) ??
      str(ctx.sessionKey) ??
      (event?.runId ? this.runKeys.get(event.runId) : undefined);
    // Cron sessions and OpenClaw's housekeeping (memory flush, dreaming) are never runs.
    return key && !isUnreportedKey(key) ? key : undefined;
  }

  private noteRun(runId: string | undefined, key: string): void {
    if (!runId) return;
    this.runKeys.set(runId, key);
    if (this.runKeys.size > 1000)
      this.runKeys.delete(this.runKeys.keys().next().value as string);
  }

  // ---- hooks ----

  /**
   * session_start: a new sessionId under a known key is /new or a reset. A
   * session we don't know gets its run with its first prompt, not here: one
   * nobody has typed into has nothing to show.
   */
  sessionStart(
    event: { sessionId?: string; sessionKey?: string },
    ctx: Ctx,
  ): void {
    const key = this.keyOf(ctx, event);
    if (!key) return;
    const known = this.sessions.get(key);
    if (known && !known.done) {
      known.lastSeen = this.now();
      // Compaction (and anything mid-turn) only moves the session to a new
      // sessionId; /new and reset start over.
      const continuation =
        known.compacting ||
        (event.sessionId !== undefined &&
          event.sessionId === known.expectSessionId) ||
        known.active;
      known.compacting = false;
      known.expectSessionId = undefined;
      if (
        !continuation &&
        event.sessionId &&
        known.sessionId &&
        event.sessionId !== known.sessionId
      ) {
        known.titled = false;
        this.deps.titles?.delete(key);
        known.goalSet = false;
        this.deps.goals?.delete(key);
        known.goalGateUsed = false;
        known.pending.clear();
        this.deps.post([
          this.meta(known, { turn_ended: false }),
          this.state(known, "idle"),
        ]);
      }
      if (event.sessionId) known.sessionId = event.sessionId;
    }
  }

  /**
   * before_prompt_build: a turn starts (or its prompt is rebuilt: the same
   * runId is reported once). Returns the prompt additions.
   */
  promptBuild(
    event: {
      prompt?: string;
      currentUserMessage?: string;
      messages?: unknown[];
    },
    ctx: Ctx,
  ): { appendSystemContext: string } | undefined {
    const key = this.keyOf(ctx);
    if (!key)
      return ctx.sessionKey && isCronKey(ctx.sessionKey)
        ? { appendSystemContext: CRON_LINE }
        : undefined;
    const s = this.ensure(key, ctx);
    s.compacting = false; // a compaction without a successor is over once the next turn starts
    this.noteRun(ctx.runId, key);
    const out: Json[] = [];
    if (ctx.workspaceDir && ctx.workspaceDir !== s.cwd) {
      s.cwd = ctx.workspaceDir;
      out.push(this.meta(s, { cwd: s.cwd }));
      this.loadProject(s, s.cwd);
    }
    if (ctx.modelId && ctx.modelId !== s.model) s.model = ctx.modelId;
    const newTurn =
      !s.active || (ctx.runId !== undefined && ctx.runId !== s.activeRunId);
    if (newTurn) {
      const user = ctx.trigger === undefined || ctx.trigger === "user";
      if (user) s.pending.clear(); // the user is here: earlier approvals were seen
      s.active = true;
      s.activeRunId = ctx.runId;
      s.stopped = false;
      // A session first seen mid-life (gateway restart, idle sweep) is named by
      // its next prompt if the title memory says it has none yet; without that
      // memory only its first prompt may name it (it may have a title already).
      if (
        !s.titled &&
        (user || ctx.trigger === "cron") &&
        (isFirstPrompt(event.messages) || this.deps.titles !== undefined)
      ) {
        const t = titleFromPrompt(
          event.currentUserMessage ?? event.prompt,
          TITLE_LEN,
        );
        if (t) {
          this.markTitled(s);
          out.push(this.meta(s, {}, t));
        }
      }
      out.push(this.meta(s, { ...this.modelAttrs(s), turn_ended: false }));
      out.push(
        s.pending.size > 0 ? this.pendingState(s) : this.state(s, "running"),
      );
    }
    if (out.length) this.deps.post(out);
    // The same text every turn: OpenClaw keeps a session's plugin system
    // context from its first turn (seen live: a changed text never reached
    // the model), and appendContext would be saved into each user message.
    // So no "you have no goal yet" status here; the goal gate enforces it.
    return { appendSystemContext: this.systemContext(s) };
  }

  systemContext(s: Session): string {
    const lines = [
      `This OpenClaw session reports to the claudash dashboard as the run ${s.run} (CLAUDASH_OWNER is set in your shell). The \`claudash\` skill says how to run long jobs and take the GPU.`,
    ];
    if (!s.oneShot) lines.push(GOAL_LINE);
    return lines.join("\n");
  }

  /**
   * before_tool_call: reports the call; once per session, blocks the first
   * shell or file edit until a goal is set. Never returns params: the exec
   * rewrite belongs to enclave-exec.
   */
  toolCall(
    event: {
      toolName: string;
      params?: Record<string, unknown>;
      runId?: string;
    },
    ctx: Ctx & { toolName?: string },
  ): { block: true; blockReason: string } | undefined {
    const key = this.keyOf(ctx, event);
    if (!key) return undefined;
    const s = this.ensure(key, ctx);
    this.noteRun(event.runId ?? ctx.runId, key);
    const name = event.toolName;
    const p = event.params ?? {};
    const detail =
      str(p.command) ??
      str(p.path) ??
      str(p.file_path) ??
      str(p.pattern) ??
      str(p.query) ??
      str(p.url) ??
      "";
    const command = name === "exec" ? (str(p.command) ?? "") : "";
    if (command && DESCRIBE_GOAL_RE.test(command)) {
      s.goalSet = true;
      this.deps.goals?.add(key);
    }
    if (command && DESCRIBE_TITLE_RE.test(command)) this.markTitled(s); // the agent named it: no prompt overrides that
    const gate =
      this.deps.goalGate !== false &&
      !s.goalSet &&
      !s.goalGateUsed &&
      !s.oneShot &&
      ctx.trigger !== "cron" &&
      ctx.trigger !== "heartbeat" &&
      ctx.trigger !== "memory" && // the memory flush writes files
      ctx.trigger !== "manual" && // compaction
      GATED_TOOLS.has(name) &&
      !DESCRIBE_RE.test(command);
    if (gate) {
      s.goalGateUsed = true;
      this.deps.post([
        this.msg(s, {
          kind: "event",
          name: "goal_gate",
          msg: oneLine(`held ${name} until a goal is set`, MSG_LEN),
          attrs: { tool: name },
        }),
      ]);
      return { block: true, blockReason: GATE_REASON };
    }
    const out: Json[] = [
      this.msg(s, {
        kind: "event",
        name: "tool_use",
        msg: oneLine(detail ? `${name}: ${detail}` : name, MSG_LEN),
        attrs: { tool: name },
      }),
    ];
    if (s.pending.size === 0) out.push(this.state(s, "running"));
    if (!s.active) {
      // a tool call outside a turn we saw start (plugin loaded mid-turn)
      s.active = true;
      s.activeRunId = event.runId ?? ctx.runId;
    }
    this.deps.post(out);
    return undefined;
  }

  private pendingState(s: Session): Json {
    const reasons = [...s.pending.values()];
    const reason =
      reasons.length === 1
        ? reasons[0]
        : `${reasons.length} approvals waiting: ${reasons[0]}`;
    return this.state(s, "needs_input", oneLine(reason, MSG_LEN), "warn");
  }

  /**
   * Agent events on the approval, execution and lifecycle streams: an
   * approval waits (needs_input) or was answered.
   *   approval  {phase: requested|resolved, status, title, command, approvalId}
   *   execution {approval: {id, state: pending|resolved}}  (exec and plugin approvals)
   *   lifecycle {phase: waiting-approval|approval-resolved, approvalId}
   * and, from a plugin that asks for approval in before_tool_call (plugin
   * approvals reach no agent stream on their own), on that plugin's stream:
   *   <plugin id> {phase: approval-requested|approval-resolved, approvalId?, toolCallId?, command?, title?}
   */
  agentEvent(evt: ApprovalEvent): void {
    const d = evt.data ?? {};
    let id: string | undefined;
    let pending: boolean | undefined;
    let reason = "waiting for an approval";
    if (evt.stream === "approval") {
      id = str(d.approvalId) ?? str(d.toolCallId) ?? str(d.itemId);
      const status = str(d.status);
      if (d.phase === "requested" && status === "pending") pending = true;
      else if (
        d.phase === "resolved" ||
        (d.phase === "requested" && status !== "pending")
      )
        pending = false;
      const what = str(d.command) ?? str(d.title);
      if (what) reason = `approve: ${what}`;
    } else if (evt.stream === "execution") {
      const a = d.approval as Record<string, unknown> | undefined;
      if (a && typeof a === "object") {
        id = str(a.id);
        pending =
          a.state === "pending"
            ? true
            : a.state === "resolved"
              ? false
              : undefined;
      }
    } else if (evt.stream === "lifecycle") {
      id = str(d.approvalId);
      pending =
        d.phase === "waiting-approval"
          ? true
          : d.phase === "approval-resolved"
            ? false
            : undefined;
    } else if (
      d.phase === "approval-requested" ||
      d.phase === "approval-resolved"
    ) {
      id = str(d.approvalId) ?? str(d.toolCallId);
      pending = d.phase === "approval-requested";
      const what = str(d.command) ?? str(d.title);
      if (what) reason = `approve: ${what}`;
    }
    if (!id || pending === undefined) return;
    const key = this.keyOf({}, evt);
    if (!key) return;
    if (pending) {
      const s = this.live(key);
      if (!s) return;
      const had = s.pending.get(id);
      // keep the most telling reason for an approval reported on several streams
      if (had !== undefined && reason === "waiting for an approval") return;
      if (had === reason) return;
      s.pending.set(id, reason);
      this.deps.post([this.pendingState(s)]);
    } else {
      const s = this.sessions.get(key);
      if (!s || s.done || !s.pending.delete(id)) return;
      this.deps.post([
        s.pending.size > 0
          ? this.pendingState(s)
          : s.active
            ? this.state(s, "running")
            : this.state(s, "idle"),
      ]);
    }
  }

  /** agent_end: the turn is over. */
  agentEnd(
    event: {
      success?: boolean;
      error?: string;
      runId?: string;
      messages?: unknown[];
    },
    ctx: Ctx,
  ): void {
    const key = this.keyOf(ctx, event);
    if (!key) return;
    const s = this.live(key, ctx);
    if (!s) return; // already finished: this hook came late
    s.active = false;
    s.activeRunId = undefined;
    // A provider failure ends the turn "successfully" with an assistant
    // message whose stopReason is "error" (as in pi); success=false is for
    // errors thrown around the prompt.
    const last = lastAssistant(event.messages);
    const stopReason = str(last?.stopReason);
    // Only run_stopped says the user stopped it. Any other abort is a timeout
    // or a gateway stop: a subagent stays quiet (subagent_ended says why), a
    // timed-out turn is an error, other aborts read "aborted".
    const err = event.error;
    const abortLike =
      stopReason === "aborted" ||
      (!!err && /abort|cancel|stopped|timeout|timed out/i.test(err));
    const timedOut = !!err && /timeout|timed out/i.test(err);
    let error: string | undefined;
    let note: string | undefined;
    if (s.stopped) note = "stopped by you";
    else if (abortLike) {
      if (s.parsed.kind === "subagent") note = undefined;
      else if (timedOut) error = err ?? "aborted";
      else note = "aborted";
    } else if (event.success === false || stopReason === "error")
      error = err ?? str(last?.errorMessage) ?? "the turn failed";
    s.stopped = false;
    const out: Json[] = [this.meta(s, { turn_ended: true })];
    if (s.oneShot) {
      out.push(
        error
          ? this.state(s, "error", oneLine(error, MSG_LEN), "error")
          : this.state(s, "done", note),
      );
      this.finish(s, out);
      return;
    }
    if (error)
      out.push(this.state(s, "error", oneLine(error, MSG_LEN), "error"));
    else if (s.pending.size > 0) out.push(this.pendingState(s));
    else out.push(this.state(s, "idle", note));
    this.deps.post(out);
    // A daemon started (or restarted) since, or it dropped the inbox after failures.
    this.deps.registerInbox?.(s.run, s.key, true);
  }

  /** run_stopped: the user stopped these sessions' runs. agent_end may come before or after. */
  runStopped(event: {
    sessions?: Array<{ sessionKey?: string; agentId?: string }>;
  }): void {
    for (const x of event.sessions ?? []) {
      const key = str(x.sessionKey);
      if (!key) continue;
      const s = this.sessions.get(key);
      if (!s || s.done) continue;
      if (s.active) s.stopped = true;
      else this.deps.post([this.state(s, "idle", "stopped by you")]);
    }
  }

  /** session_end: only a deleted session is done; /new, reset, compaction and restarts keep the key. */
  sessionEnd(
    event: {
      sessionKey?: string;
      reason?: string;
      nextSessionKey?: string;
      nextSessionId?: string;
    },
    ctx: Ctx,
  ): void {
    const key = this.keyOf(ctx, event);
    if (!key) return;
    const s = this.sessions.get(key);
    if (!s || s.done) {
      // a session we haven't seen since a restart (or dropped after the TTL)
      if (event.reason === "deleted") this.forget(key, ctx.agentId);
      return;
    }
    if (event.reason === "compaction") {
      s.compacting = !event.nextSessionId;
      s.expectSessionId = event.nextSessionId;
    } else if (event.reason === "deleted")
      this.finish(s, [this.state(s, "done")]);
  }

  /**
   * A deleted session we hold no state for (after a restart, the TTL, or the
   * eviction of `finished`): its run may already be done or an error, so post
   * no state, only forget its inbox.
   */
  private forget(key: string, agentId?: string): void {
    if (this.finished.has(key)) return;
    this.deps.registerInbox?.(runRefFor(key, agentId), key, false);
    this.markFinished(key);
  }

  private markFinished(key: string): void {
    this.finished.add(key);
    if (this.finished.size > MAX_ENDED)
      this.finished.delete(this.finished.keys().next().value as string);
  }

  /** done/error for a subagent run we hold no state for, and forget its inbox. */
  private finishUnknown(
    key: string,
    state: "done" | "error",
    reason?: string,
    agentId?: string,
  ): void {
    if (this.finished.has(key)) return;
    const run = runRefFor(key, agentId);
    this.deps.post([
      {
        run,
        level: state === "error" ? "error" : "info",
        kind: "state",
        state,
        ...(reason ? { reason } : {}),
      },
    ]);
    this.deps.registerInbox?.(run, key, false);
  }

  private finish(s: Session, out: Json[]): void {
    s.done = true;
    s.active = false;
    s.pending.clear();
    this.deps.post(out);
    this.deps.registerInbox?.(s.run, s.key, false);
    this.sessions.delete(s.key);
    this.markFinished(s.key);
    if (s.parsed.kind === "subagent") {
      const last = [...out].reverse().find((m) => m.kind === "state")?.state;
      this.ended.set(s.key, {
        run: s.run,
        owner: s.owner,
        state: last === "error" ? "error" : "done",
      });
      if (this.ended.size > MAX_ENDED)
        this.ended.delete(this.ended.keys().next().value as string);
    }
    this.parents.delete(s.key);
  }

  /** model_call_started / llm_output: report model and effort when they change. */
  modelSeen(
    event: {
      sessionKey?: string;
      runId?: string;
      model?: string;
      reasoningEffort?: unknown;
    },
    ctx: Ctx,
  ): void {
    const key = this.keyOf(ctx, event);
    if (!key) return;
    const s = this.sessions.get(key);
    if (!s || s.done) return; // a call outside any session we track (e.g. a summariser)
    let changed = false;
    const model = str(event.model);
    if (model && model !== s.model) {
      s.model = model;
      changed = true;
    }
    if ("reasoningEffort" in event) {
      const e = effortOf(event.reasoningEffort);
      if (e !== undefined && e !== s.effort) {
        s.effort = e;
        changed = true;
      }
    }
    if (changed) this.deps.post([this.meta(s, this.modelAttrs(s))]);
  }

  /** subagent_spawned: the child is a run owned by the session that spawned it. */
  subagentSpawned(
    event: {
      childSessionKey?: string;
      agentId?: string;
      label?: string;
      mode?: "run" | "session";
    },
    ctx: { requesterSessionKey?: string },
  ): void {
    const child = str(event.childSessionKey);
    const parentKey = str(ctx.requesterSessionKey);
    if (!child) return;
    // A cron session has no run to own its subagents: they stand on their own.
    const reported = parentKey !== undefined && !isUnreportedKey(parentKey);
    const owner = reported
      ? (this.live(parentKey)?.run ?? runRefFor(parentKey))
      : this.deps.inheritedOwner;
    this.parents.set(child, { owner, mode: event.mode, label: event.label });
    if (this.parents.size > MAX_PARENTS)
      this.parents.delete(this.parents.keys().next().value as string);
    const known = this.sessions.get(child);
    if (known && !known.done) {
      // the child's first hook came first: attach it now
      known.owner = owner;
      known.oneShot = event.mode !== "session";
      known.subagentMode = event.mode;
      const title =
        !known.titled && event.label
          ? oneLine(event.label, TITLE_LEN)
          : undefined;
      if (title) this.markTitled(known);
      this.deps.post([this.meta(known, { surface: "subagent" }, title)]);
    } else this.ensure(child, { agentId: event.agentId });
  }

  /** subagent_ended: the child run is over. */
  subagentEnded(event: {
    targetSessionKey?: string;
    outcome?: string;
    error?: string;
    reason?: string;
  }): void {
    const key = str(event.targetSessionKey);
    if (!key || isUnreportedKey(key)) return;
    const o = event.outcome;
    const failed = o === "error" || o === "timeout";
    const why = oneLine(
      event.error ??
        (o === "timeout" ? "timed out" : (event.reason ?? "failed")),
      MSG_LEN,
    );
    const s = this.sessions.get(key);
    if (!s || s.done) {
      const e = this.ended.get(key);
      this.ended.delete(key);
      if (e) {
        // agent_end already ended it; correct a timeout or failure it read as done
        if (failed && e.state !== "error")
          this.deps.post([
            {
              run: e.run,
              level: "error",
              ...(e.owner ? { owner: e.owner } : {}),
              kind: "state",
              state: "error",
              reason: why,
            },
          ]);
      } else
        this.finishUnknown(
          key,
          failed ? "error" : "done",
          failed ? why : undefined,
        );
      return;
    }
    if (failed) this.finish(s, [this.state(s, "error", why, "error")]);
    else
      this.finish(s, [
        this.state(s, "done", o === "killed" ? "stopped" : undefined),
      ]);
  }

  /**
   * resolve_exec_env: this session's run for `claudash relay` commands, and
   * empty values for the ids a parent Claude Code or pi session leaked into
   * the gateway's environment (claudash treats "" as unset).
   */
  execEnv(event: { sessionKey?: string }, ctx: Ctx): Record<string, string> {
    const key = this.keyOf(ctx, event);
    const run = key
      ? (this.live(key, ctx)?.run ?? runRefFor(key, ctx.agentId))
      : (this.deps.inheritedOwner ?? "");
    return {
      CLAUDASH_OWNER: run,
      CLAUDE_CODE_SESSION_ID: "",
      PI_SESSION_ID: "",
      CLAUDECODE: "",
    };
  }

  /** Where a nudge for this key goes, if it's a session we know or a well-formed key. */
  target(key: string): { agentId: string; sessionKey: string } | undefined {
    const s = this.sessions.get(key);
    if (s) return { agentId: s.parsed.agentId, sessionKey: key };
    if (/^agent:[^:]+:.+/i.test(key) && !isUnreportedKey(key))
      return { agentId: parseSessionKey(key).agentId, sessionKey: key };
    return undefined;
  }

  /** A plain event on a session's run (e.g. a nudge delivered). */
  note(key: string, name: string, text: string, attrs: Json = {}): void {
    const s = this.sessions.get(key);
    if (s && !s.done)
      this.deps.post([
        this.msg(s, {
          kind: "event",
          name,
          msg: oneLine(text, MSG_LEN),
          attrs,
        }),
      ]);
  }
}
