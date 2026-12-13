// The per-session state machine: OpenClaw hook events in, claudash ingest
// messages out. It knows nothing about OpenClaw's plugin API (index.ts maps
// hooks onto these methods), so it runs under `bun test` with fakes.
//
// One OpenClaw gateway hosts many sessions, so all state is keyed by
// sessionKey, and a run is created lazily on the first event seen for a key:
// `session_start` does not fire again for sessions that existed before a
// gateway restart.

import { isCronRunKey, isInternalSessionKey, oneLine, parseSessionKey, runRefFor, SOURCE, titleFromPrompt, type ParsedKey } from "./naming.ts";
import type { Json } from "./queue.ts";

// Agent sessions send no heartbeats; a long turn can go quiet for minutes.
export const EXPECT = "30m";
export const TITLE_LEN = 60;
export const MSG_LEN = 200;

/** Tools the goal gate holds once per session until a goal is set. */
const GATED_TOOLS = new Set(["exec", "edit", "write", "apply_patch"]);
const DESCRIBE_RE = /claudash(\.exe)?\s+relay\s+describe\b/;
const DESCRIBE_GOAL_RE = /claudash(\.exe)?\s+relay\s+describe\b[^\n]*--goal/;

export const GOAL_LINE = `Give this session a dashboard goal as soon as you understand the task, before editing files or running commands: claudash relay describe --title "<3-6 words>" --goal "<one sentence: what you're working towards>". Run it again when the task changes.`;
export const GATE_REASON = `First set this session's dashboard goal: claudash relay describe --title "<3-6 words>" --goal "<one sentence: what you're working towards>", then repeat this call.`;

export type Deps = {
  post: (msgs: Json[]) => void;
  /** `claudash relay project <dir>` attrs; may resolve later or to {}. */
  projectAttrs?: (cwd: string) => Promise<Json>;
  /** Tell the daemon where this run takes nudges (`on: false` forgets it). */
  registerInbox?: (run: string, key: string, on: boolean) => void;
  sessionUrl?: (key: string) => string | undefined;
  surface?: string;
  goalGate?: boolean;
  /** CLAUDASH_OWNER of the gateway process: the parent of its session runs. */
  inheritedOwner?: string;
};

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
  /** a cron run or a one-shot subagent: done when its turn ends */
  oneShot: boolean;
  subagentMode?: "run" | "session";
  done: boolean;
};

type ApprovalEvent = {
  runId?: string;
  stream?: string;
  sessionKey?: string;
  data?: Record<string, unknown>;
};

function str(v: unknown): string | undefined {
  return typeof v === "string" && v.trim() ? v : undefined;
}

function lastAssistant(messages: unknown[] | undefined): Record<string, unknown> | undefined {
  if (!Array.isArray(messages)) return undefined;
  const m = messages.at(-1) as Record<string, unknown> | null | undefined;
  return m && typeof m === "object" && m.role === "assistant" ? m : undefined;
}

/** No assistant message in the history yet: this is the session's first prompt. */
function isFirstPrompt(messages: unknown[] | undefined): boolean {
  return !Array.isArray(messages) || !messages.some((m) => (m as { role?: unknown } | null)?.role === "assistant");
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
  private parents = new Map<string, { owner: string; mode?: "run" | "session"; label?: string }>();

  constructor(private deps: Deps) {}

  // ---- messages ----

  private msg(s: Session, body: Json): Json {
    return { run: s.run, level: "info", ...(s.owner ? { owner: s.owner } : {}), ...body };
  }
  private state(s: Session, st: string, reason?: string, level = "info"): Json {
    return this.msg(s, { kind: "state", state: st, level, ...(reason ? { reason } : {}) });
  }
  private meta(s: Session, attrs: Json, title?: string): Json {
    return this.msg(s, { kind: "run", attrs, expect: EXPECT, ...(title ? { title } : {}) });
  }
  private surfaceOf(p: ParsedKey): string {
    if (p.kind === "cron") return "cron";
    if (p.kind === "subagent") return "subagent";
    return this.deps.surface ?? SOURCE;
  }

  // ---- runs ----

  /** The session for a key, created (and reported idle) on first sight. */
  ensure(key: string, ctx: Ctx = {}): Session {
    let s = this.sessions.get(key);
    if (s && !s.done) return s;
    const parsed = parseSessionKey(key, ctx.agentId);
    const parent = this.parents.get(key);
    s = {
      key,
      run: runRefFor(key, ctx.agentId),
      parsed,
      sessionId: ctx.sessionId,
      owner: parent?.owner ?? this.deps.inheritedOwner,
      titled: false,
      goalSet: false,
      goalGateUsed: false,
      active: false,
      stopped: false,
      pending: new Map(),
      model: ctx.modelId,
      effort: undefined,
      cwd: ctx.workspaceDir,
      oneShot: isCronRunKey(key) || (parsed.kind === "subagent" && parent?.mode !== "session"),
      subagentMode: parent?.mode,
      done: false,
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
      ...(parsed.cronJob ? { cron_job: parsed.cronJob } : {}),
    };
    // Report before anything async, so this idle comes before the turn's running.
    this.deps.post([this.meta(s, attrs, parent?.label ? oneLine(parent.label, TITLE_LEN) : undefined), this.state(s, "idle")]);
    if (parent?.label) s.titled = true;
    this.deps.registerInbox?.(s.run, key, true);
    if (s.cwd) this.loadProject(s, s.cwd);
    return s;
  }

  private loadProject(s: Session, cwd: string): void {
    const p = this.deps.projectAttrs?.(cwd);
    if (!p) return;
    void p
      .then((attrs) => {
        if (Object.keys(attrs).length > 0 && this.sessions.get(s.key) === s && s.cwd === cwd) this.deps.post([this.meta(s, attrs)]);
      })
      .catch(() => {});
  }

  private modelAttrs(s: Session): Json {
    return { agent: s.model ?? true, ...(s.effort !== undefined ? { effort: s.effort } : {}) };
  }

  private keyOf(ctx: { sessionKey?: string }, event?: { sessionKey?: string; runId?: string }): string | undefined {
    const key = str(event?.sessionKey) ?? str(ctx.sessionKey) ?? (event?.runId ? this.runKeys.get(event.runId) : undefined);
    // OpenClaw's housekeeping sessions (memory flush, dreaming) are never runs.
    return key && !isInternalSessionKey(key) ? key : undefined;
  }

  private noteRun(runId: string | undefined, key: string): void {
    if (!runId) return;
    this.runKeys.set(runId, key);
    if (this.runKeys.size > 1000) this.runKeys.delete(this.runKeys.keys().next().value as string);
  }

  // ---- hooks ----

  /** session_start: a new or resumed session. A new sessionId under a known key is /new or a reset. */
  sessionStart(event: { sessionId?: string; sessionKey?: string }, ctx: Ctx): void {
    const key = this.keyOf(ctx, event);
    if (!key) return;
    const known = this.sessions.get(key);
    if (known && !known.done) {
      if (event.sessionId && known.sessionId && event.sessionId !== known.sessionId) {
        known.titled = false;
        known.goalSet = false;
        known.goalGateUsed = false;
        known.pending.clear();
        this.deps.post([this.meta(known, { turn_ended: false }), this.state(known, "idle")]);
      }
      if (event.sessionId) known.sessionId = event.sessionId;
      return;
    }
    this.ensure(key, { ...ctx, sessionId: event.sessionId ?? ctx.sessionId });
  }

  /**
   * before_prompt_build: a turn starts (or its prompt is rebuilt: the same
   * runId is reported once). Returns the prompt additions.
   */
  promptBuild(event: { prompt?: string; currentUserMessage?: string; messages?: unknown[] }, ctx: Ctx): { appendSystemContext: string } | undefined {
    const key = this.keyOf(ctx);
    if (!key) return undefined;
    const s = this.ensure(key, ctx);
    this.noteRun(ctx.runId, key);
    const out: Json[] = [];
    if (ctx.workspaceDir && ctx.workspaceDir !== s.cwd) {
      s.cwd = ctx.workspaceDir;
      out.push(this.meta(s, { cwd: s.cwd }));
      this.loadProject(s, s.cwd);
    }
    if (ctx.modelId && ctx.modelId !== s.model) s.model = ctx.modelId;
    const newTurn = !s.active || (ctx.runId !== undefined && ctx.runId !== s.activeRunId);
    if (newTurn) {
      const user = ctx.trigger === undefined || ctx.trigger === "user";
      if (user) s.pending.clear(); // the user is here: earlier approvals were seen
      s.active = true;
      s.activeRunId = ctx.runId;
      s.stopped = false;
      // After a gateway restart a known session is new to us: only its first prompt names it.
      if (!s.titled && (user || ctx.trigger === "cron") && isFirstPrompt(event.messages)) {
        const t = titleFromPrompt(event.currentUserMessage ?? event.prompt, TITLE_LEN);
        if (t) {
          s.titled = true;
          out.push(this.meta(s, {}, t));
        }
      }
      out.push(this.meta(s, { ...this.modelAttrs(s), turn_ended: false }));
      out.push(s.pending.size > 0 ? this.pendingState(s) : this.state(s, "running"));
    }
    if (out.length) this.deps.post(out);
    // The same text every turn: OpenClaw keeps a session's plugin system
    // context from its first turn (seen live: a changed text never reached
    // the model), and appendContext would be saved into each user message.
    // So no "you have no goal yet" status here; the goal gate enforces it.
    return { appendSystemContext: this.systemContext(s) };
  }

  systemContext(s: Session): string {
    const lines = [`This OpenClaw session reports to the claudash dashboard as the run ${s.run} (CLAUDASH_OWNER is set in your shell). The \`claudash\` skill says how to run long jobs and take the GPU.`];
    if (!s.oneShot) lines.push(GOAL_LINE);
    return lines.join("\n");
  }

  /**
   * before_tool_call: reports the call; once per session, blocks the first
   * shell or file edit until a goal is set. Never returns params: the exec
   * rewrite belongs to enclave-exec.
   */
  toolCall(event: { toolName: string; params?: Record<string, unknown>; runId?: string }, ctx: Ctx & { toolName?: string }): { block: true; blockReason: string } | undefined {
    const key = this.keyOf(ctx, event);
    if (!key) return undefined;
    const s = this.ensure(key, ctx);
    this.noteRun(event.runId ?? ctx.runId, key);
    const name = event.toolName;
    const p = event.params ?? {};
    const detail = str(p.command) ?? str(p.path) ?? str(p.file_path) ?? str(p.pattern) ?? str(p.query) ?? str(p.url) ?? "";
    const command = name === "exec" ? (str(p.command) ?? "") : "";
    if (command && DESCRIBE_GOAL_RE.test(command)) s.goalSet = true;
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
      this.deps.post([this.msg(s, { kind: "event", name: "goal_gate", msg: oneLine(`held ${name} until a goal is set`, MSG_LEN), attrs: { tool: name } })]);
      return { block: true, blockReason: GATE_REASON };
    }
    const out: Json[] = [this.msg(s, { kind: "event", name: "tool_use", msg: oneLine(detail ? `${name}: ${detail}` : name, MSG_LEN), attrs: { tool: name } })];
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
    const reason = reasons.length === 1 ? reasons[0] : `${reasons.length} approvals waiting: ${reasons[0]}`;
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
      else if (d.phase === "resolved" || (d.phase === "requested" && status !== "pending")) pending = false;
      const what = str(d.command) ?? str(d.title);
      if (what) reason = `approve: ${what}`;
    } else if (evt.stream === "execution") {
      const a = d.approval as Record<string, unknown> | undefined;
      if (a && typeof a === "object") {
        id = str(a.id);
        pending = a.state === "pending" ? true : a.state === "resolved" ? false : undefined;
      }
    } else if (evt.stream === "lifecycle") {
      id = str(d.approvalId);
      pending = d.phase === "waiting-approval" ? true : d.phase === "approval-resolved" ? false : undefined;
    } else if (d.phase === "approval-requested" || d.phase === "approval-resolved") {
      id = str(d.approvalId) ?? str(d.toolCallId);
      pending = d.phase === "approval-requested";
      const what = str(d.command) ?? str(d.title);
      if (what) reason = `approve: ${what}`;
    }
    if (!id || pending === undefined) return;
    const key = this.keyOf({}, evt);
    if (!key) return;
    if (pending) {
      const s = this.ensure(key);
      const had = s.pending.get(id);
      // keep the most telling reason for an approval reported on several streams
      if (had !== undefined && reason === "waiting for an approval") return;
      if (had === reason) return;
      s.pending.set(id, reason);
      this.deps.post([this.pendingState(s)]);
    } else {
      const s = this.sessions.get(key);
      if (!s || s.done || !s.pending.delete(id)) return;
      this.deps.post([s.pending.size > 0 ? this.pendingState(s) : s.active ? this.state(s, "running") : this.state(s, "idle")]);
    }
  }

  /** agent_end: the turn is over. */
  agentEnd(event: { success?: boolean; error?: string; runId?: string; messages?: unknown[] }, ctx: Ctx): void {
    const key = this.keyOf(ctx, event);
    if (!key) return;
    const s = this.ensure(key, ctx);
    s.active = false;
    s.activeRunId = undefined;
    // A provider failure ends the turn "successfully" with an assistant
    // message whose stopReason is "error" (as in pi); success=false is for
    // errors thrown around the prompt.
    const last = lastAssistant(event.messages);
    const stopReason = str(last?.stopReason);
    const aborted = s.stopped || stopReason === "aborted" || (!!event.error && /abort|cancel|stopped/i.test(event.error));
    const failed = event.success === false || stopReason === "error";
    const error = failed && !aborted ? (event.error ?? str(last?.errorMessage) ?? "the turn failed") : undefined;
    s.stopped = false;
    const out: Json[] = [this.meta(s, { turn_ended: true })];
    if (s.oneShot) {
      out.push(error ? this.state(s, "error", oneLine(error, MSG_LEN), "error") : this.state(s, "done", aborted ? "stopped by you" : undefined));
      this.finish(s, out);
      return;
    }
    if (error) out.push(this.state(s, "error", oneLine(error, MSG_LEN), "error"));
    else if (s.pending.size > 0) out.push(this.pendingState(s));
    else out.push(this.state(s, "idle", aborted ? "stopped by you" : undefined));
    this.deps.post(out);
    // A daemon started (or restarted) since, or it dropped the inbox after failures.
    this.deps.registerInbox?.(s.run, s.key, true);
  }

  /** run_stopped: the user stopped these sessions' runs. agent_end may come before or after. */
  runStopped(event: { sessions?: Array<{ sessionKey?: string; agentId?: string }> }): void {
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
  sessionEnd(event: { sessionKey?: string; reason?: string; nextSessionKey?: string }, ctx: Ctx): void {
    const key = this.keyOf(ctx, event);
    if (!key) return;
    const s = this.sessions.get(key);
    if (!s || s.done) return;
    if (event.reason === "deleted") this.finish(s, [this.state(s, "done")]);
  }

  private finish(s: Session, out: Json[]): void {
    s.done = true;
    s.active = false;
    s.pending.clear();
    this.deps.post(out);
    this.deps.registerInbox?.(s.run, s.key, false);
    this.sessions.delete(s.key);
    this.parents.delete(s.key);
  }

  /** model_call_started / llm_output: report model and effort when they change. */
  modelSeen(event: { sessionKey?: string; runId?: string; model?: string; reasoningEffort?: unknown }, ctx: Ctx): void {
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
  subagentSpawned(event: { childSessionKey?: string; agentId?: string; label?: string; mode?: "run" | "session" }, ctx: { requesterSessionKey?: string }): void {
    const child = str(event.childSessionKey);
    const parentKey = str(ctx.requesterSessionKey);
    if (!child) return;
    const parent = parentKey ? this.ensure(parentKey) : undefined;
    const owner = parent?.run ?? this.deps.inheritedOwner;
    if (owner) this.parents.set(child, { owner, mode: event.mode, label: event.label });
    const known = this.sessions.get(child);
    if (known && !known.done) {
      // the child's first hook came first: attach it now
      known.owner = owner;
      known.oneShot = event.mode !== "session";
      known.subagentMode = event.mode;
      const title = !known.titled && event.label ? oneLine(event.label, TITLE_LEN) : undefined;
      if (title) known.titled = true;
      this.deps.post([this.meta(known, { surface: "subagent" }, title)]);
    } else this.ensure(child, { agentId: event.agentId });
  }

  /** subagent_ended: the child run is over. */
  subagentEnded(event: { targetSessionKey?: string; outcome?: string; error?: string; reason?: string }): void {
    const key = str(event.targetSessionKey);
    if (!key) return;
    const s = this.sessions.get(key);
    if (!s || s.done) return;
    const o = event.outcome;
    if (o === "error" || o === "timeout") this.finish(s, [this.state(s, "error", oneLine(event.error ?? (o === "timeout" ? "timed out" : (event.reason ?? "failed")), MSG_LEN), "error")]);
    else this.finish(s, [this.state(s, "done", o === "killed" ? "stopped" : undefined)]);
  }

  /**
   * resolve_exec_env: this session's run for `claudash relay` commands, and
   * empty values for the ids a parent Claude Code or pi session leaked into
   * the gateway's environment (claudash treats "" as unset).
   */
  execEnv(event: { sessionKey?: string }, ctx: Ctx): Record<string, string> {
    const key = this.keyOf(ctx, event);
    const run = key ? this.ensure(key, ctx).run : (this.deps.inheritedOwner ?? "");
    return { CLAUDASH_OWNER: run, CLAUDE_CODE_SESSION_ID: "", PI_SESSION_ID: "", CLAUDECODE: "" };
  }

  /** Where a nudge for this key goes, if it's a session we know or a well-formed key. */
  target(key: string): { agentId: string; sessionKey: string } | undefined {
    const s = this.sessions.get(key);
    if (s) return { agentId: s.parsed.agentId, sessionKey: key };
    if (/^agent:[^:]+:.+/i.test(key) && !isInternalSessionKey(key)) return { agentId: parseSessionKey(key).agentId, sessionKey: key };
    return undefined;
  }

  /** A plain event on a session's run (e.g. a nudge delivered). */
  note(key: string, name: string, text: string, attrs: Json = {}): void {
    const s = this.sessions.get(key);
    if (s && !s.done) this.deps.post([this.msg(s, { kind: "event", name, msg: oneLine(text, MSG_LEN), attrs })]);
  }

  /** Every live run, for unregistering inboxes on shutdown. */
  runs(): Array<{ run: string; key: string }> {
    return [...this.sessions.values()].filter((s) => !s.done).map((s) => ({ run: s.run, key: s.key }));
  }
}
