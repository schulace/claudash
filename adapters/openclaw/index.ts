// claudash adapter for OpenClaw: reports every session of the gateway to the
// claudash dashboard as the run `openclaw/<agentId>/<rest of sessionKey>`,
// the way the pi extension does for `pi/<session id>`, and takes the relay
// daemon's nudges.
//
// It speaks the relay daemon's NDJSON ingest (POST 127.0.0.1:7702/ingest),
// gives each exec call its session's CLAUDASH_OWNER through
// `resolve_exec_env` (one gateway hosts many sessions, so process.env can't),
// and listens on 127.0.0.1 for nudges, registered with the daemon's generic
// `http-inbox` adapter.
//
// Hooks (all void or fast; none throws):
//   session_start, before_prompt_build, before_tool_call (goal gate: block
//   only, never params), agent_end, run_stopped, session_end,
//   model_call_started, llm_output, subagent_spawned, subagent_ended,
//   resolve_exec_env, gateway_start, gateway_stop; agent events on the approval, execution
//   and lifecycle streams for needs_input.
// Gates (plugins.entries.claudash.hooks): allowConversationAccess: true
// (before_prompt_build, agent_end, llm_output); allowPromptModification must
// not be false (prompt additions, steerActiveRun). See README.md.

import { randomUUID } from "node:crypto";
import { join } from "node:path";
import { Adapter, type Ctx } from "./src/adapter.ts";
import { DEFAULT_PORT, type Inbox, startInbox } from "./src/inbox.ts";
import { SOURCE } from "./src/naming.ts";
import { OPEN_PATH, Opener } from "./src/open.ts";
import { projectAttrsVia } from "./src/project.ts";
import { IngestQueue } from "./src/queue.ts";
import { Serial } from "./src/serial.ts";
import { FileKeys } from "./src/key-memory.ts";
import { loadToken } from "./src/token.ts";

type Cfg = {
  ingestUrl?: string;
  inboxUrl?: string;
  inboxPort?: number;
  claudashBin?: string;
  sessionUrlBase?: string;
  controlUiBasePath?: string;
  surface?: string;
  goalGate?: boolean;
  approvalStreams?: string[];
};

// The plugin API is @experimental and pinned (package.json); typed loosely
// here so this file has no compile-time dependency on the openclaw package.
// biome-ignore lint/suspicious/noExplicitAny: see above
type Api = any;

function safe<A extends unknown[], R>(f: (...a: A) => R, log?: (m: string) => void): (...a: A) => R | undefined {
  return (...a: A) => {
    try {
      return f(...a);
    } catch (e) {
      try {
        log?.(`claudash: ${(e as Error)?.message ?? e}`);
      } catch {
        // nothing
      }
      return undefined;
    }
  };
}

/** `p`, or undefined after `ms`: a hung call must not eat the whole answer budget (a late rejection is swallowed). */
function within<T>(ms: number, p: T | Promise<T>): Promise<T | undefined> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<undefined>((r) => {
    timer = setTimeout(() => r(undefined), ms);
    timer.unref?.();
  });
  return Promise.race([Promise.resolve(p), late]).finally(() => clearTimeout(timer));
}

/** Idle sessions are swept this often (Adapter.sweep drops those idle for its TTL). */
const SWEEP_MS = 10 * 60_000;

export function register(api: Api): void {
  const cfg: Cfg = (api.pluginConfig ?? {}) as Cfg;
  const log = (m: string) => api.logger?.warn?.(m);
  const ingestUrl = cfg.ingestUrl ?? process.env.CLAUDASH_RELAY_INGEST ?? "http://127.0.0.1:7702/ingest";
  const inboxUrl = cfg.inboxUrl ?? process.env.CLAUDASH_RELAY_INBOX ?? ingestUrl.replace(/\/ingest$/, "/inbox");
  const bin = cfg.claudashBin ?? process.env.CLAUDASH_BIN ?? "claudash";
  const queue = new IngestQueue({ url: ingestUrl });
  // CLAUDASH_OPENCLAW_DEBUG=1: log what the approval subscription receives (for re-testing on upgrades).
  const debug = process.env.CLAUDASH_OPENCLAW_DEBUG ? (m: string) => api.logger?.info?.(`claudash debug: ${m}`) : undefined;
  api.logger?.info?.(`claudash: registered mode=${api.registrationMode} pid=${process.pid} instance=${randomUUID().slice(0, 8)}`);

  // session_url: the Control UI's path for the key on a configured base URL
  // (e.g. the Tailscale Serve origin). claudash only links https.
  let buildPath: ((p: Record<string, unknown>) => string | null) | undefined;
  if (cfg.sessionUrlBase) {
    import("openclaw/plugin-sdk/session-discussion")
      .then((m: { buildControlUiSessionPath?: typeof buildPath }) => {
        buildPath = m.buildControlUiSessionPath;
      })
      .catch(() => log("claudash: openclaw/plugin-sdk/session-discussion not found; no session_url"));
  }
  const sessionUrl = (key: string): string | undefined => {
    if (!cfg.sessionUrlBase || !buildPath) return undefined;
    const path = buildPath({
      namespace: "chat",
      sessionKey: key,
      exactKey: true,
      basePath: cfg.controlUiBasePath ?? api.config?.gateway?.controlUi?.basePath,
      mainKey: api.config?.session?.mainKey,
    });
    if (!path) return undefined;
    const u = new URL(cfg.sessionUrlBase);
    return `${u.origin}${path}`;
  };

  // ---- nudges ----
  // The port and token stay the same across gateway restarts, so the address
  // the daemon holds for a run keeps working (it forgets an inbox only after
  // 3 failed deliveries, and a restart is shorter than that).
  let stateDir: string | undefined;
  try {
    stateDir = api.runtime?.state?.resolveStateDir?.();
  } catch {
    stateDir = undefined;
  }
  // Only a full registration serves hooks (the others just describe the plugin): leave the token file alone then.
  const full = (api.registrationMode ?? "full") === "full";
  const token = loadToken(full ? stateDir : undefined);

  // ---- "Open in OpenClaw" (src/open.ts) ----
  let openEvents: { emit: (name: string, payload: unknown, opts: { scope: string }) => void } | undefined;
  const opener = new Opener(token, () => openEvents?.emit("open", {}, { scope: "operator.read" }));
  let opens = false;
  if (full && cfg.sessionUrlBase) {
    try {
      api.registerService({
        id: "claudash-open",
        start(ctx: { gatewayEvents?: typeof openEvents }) {
          openEvents = ctx.gatewayEvents;
        },
        stop() {
          openEvents = undefined;
        },
      });
      api.registerGatewayMethod("claudash.open.take", async () => opener.take(), { scope: "operator.read" });
      api.registerHttpRoute({
        path: OPEN_PATH,
        auth: "plugin",
        match: "exact",
        handler: async (req: { method?: string; url?: string }, res: { writeHead: (code: number, headers: object) => { end: () => void } }) => {
          // The dashboard is another origin and reads the status.
          res.writeHead(opener.request(req.method, req.url), { "access-control-allow-origin": "*" }).end();
          return true;
        },
      });
      opens = true;
    } catch (e) {
      log(`claudash: "Open in OpenClaw" not registered: ${(e as Error)?.message ?? e}`);
    }
  }
  const appAttrs = (key: string): Record<string, string> =>
    opens && cfg.sessionUrlBase
      ? { app_name: "OpenClaw", app_platform: "mac", app_url: "openclaw://dashboard", app_open_url: opener.urlFor(key, cfg.sessionUrlBase) }
      : {};

  // Which sessions have a title already, so one seen after a restart is named by its next prompt (key-memory.ts).
  // No state dir: no memory across restarts, so only first prompts name sessions.
  const titles = full && stateDir ? new FileKeys(join(stateDir, "claudash", "titled.json")) : undefined;
  // Which have a goal, so the goal gate doesn't ask those again.
  const goals = full && stateDir ? new FileKeys(join(stateDir, "claudash", "goals.json")) : undefined;
  const port = Number.isInteger(cfg.inboxPort) && (cfg.inboxPort as number) >= 0 && (cfg.inboxPort as number) < 65536 ? (cfg.inboxPort as number) : DEFAULT_PORT;
  let inbox: Inbox | undefined;
  // Until gateway_start the plugin runtime isn't active: no listener, no registrations.
  let stopped = true;
  const getInbox = () => {
    inbox ??= startInbox(token, (key, text) => deliver(key, text), (key) => adapter.target(key) !== undefined, port);
    return inbox;
  };
  // A listen that fails for good is logged once and forgotten, so a later call tries again.
  let listenFailed = false;
  async function nudgeUrl(key: string): Promise<string> {
    const ib = getInbox();
    try {
      const url = await ib.urlFor(key);
      listenFailed = false;
      return url;
    } catch (e) {
      if (inbox === ib) inbox = undefined;
      if (!listenFailed) log(`claudash: nudge inbox not listening: ${(e as Error)?.message ?? e}`);
      listenFailed = true;
      throw e;
    }
  }

  // One run's register/unregister calls go out in order.
  const serial = new Serial();
  async function registerInbox(run: string, key: string, on: boolean): Promise<void> {
    // Going down: the daemon keeps the addresses for the next start, but a run
    // that ended for good (unregister) is still told; that needs no listener.
    if (stopped && on) return;
    try {
      const address = on ? { url: await nudgeUrl(key), token } : null;
      await fetch(inboxUrl, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ run, adapter: "http-inbox", address }),
        signal: AbortSignal.timeout(2000),
      });
    } catch {
      // no daemon (or an older one): no nudges; tried again after each turn
    }
  }

  // Running turn: steer it. Idle: a session event starts a turn.
  async function deliver(key: string, text: string): Promise<boolean> {
    const t = adapter.target(key);
    if (!t) return false;
    // The daemon gives an inbox 5 s (http_inbox.rs DELIVER_BUDGET): one
    // deadline for the whole answer, taken here, well inside it.
    const deadline = Date.now() + 4000;
    try {
      const r = await within(2000, api.session?.workflow?.steerActiveRun?.({ sessionKey: key, text, displayText: text }));
      if (r?.steered) {
        adapter.note(key, "nudge", text, { via: "steer" });
        return true;
      }
    } catch {
      // fall through to a new turn
    }
    // Just after a gateway start the agent database may still be preparing
    // ("Retry the request shortly", seen live): retry within the budget.
    try {
      for (;;) {
        const receipt = api.runtime?.system?.enqueueSessionEvent?.(text, { agentId: t.agentId, sessionKey: key });
        if (!receipt) {
          log(`claudash: nudge for ${key} not delivered: no session event receipt`);
          return false;
        }
        const left = Math.min(2500, Math.max(deadline - Date.now(), 0));
        const res = await Promise.race([Promise.resolve(receipt.accepted), new Promise<{ ok: true }>((r) => setTimeout(() => r({ ok: true }), left).unref?.())]);
        if (res?.ok) {
          adapter.note(key, "nudge", text, { via: "session_event" });
          return true;
        }
        if (Date.now() + 500 < deadline && /retry|not completed startup/i.test(String((res as { error?: unknown })?.error))) {
          await new Promise((r) => setTimeout(r, 500));
          continue;
        }
        log(`claudash: nudge for ${key} not delivered: ${JSON.stringify(res).slice(0, 300)}`);
        return false;
      }
    } catch (e) {
      log(`claudash: nudge for ${key} failed: ${(e as Error)?.message ?? e}`);
      return false;
    }
  }

  const inherited = process.env.CLAUDASH_OWNER;
  const adapter = new Adapter({
    post: (m) => queue.post(m),
    projectAttrs: projectAttrsVia(bin),
    registerInbox: (run, key, on) => void serial.run(run, () => registerInbox(run, key, on)),
    sessionUrl,
    appAttrs,
    surface: cfg.surface ?? SOURCE,
    goalGate: cfg.goalGate,
    inheritedOwner: inherited && !inherited.startsWith(`${SOURCE}/`) ? inherited : undefined,
    titles,
    goals,
  });

  const on = (name: string, handler: (e: Ctx & Record<string, unknown>, ctx: Ctx & Record<string, unknown>) => unknown, opts?: object) => {
    try {
      api.on(
        name,
        safe((e, c) => {
          if (debug && /^(session_|before_prompt_build|subagent_|agent_end)/.test(name)) debug(`hook ${name} key=${c?.sessionKey ?? e?.sessionKey ?? e?.targetSessionKey ?? ""} reason=${e?.reason ?? ""} trigger=${c?.trigger ?? ""} sessionId=${e?.sessionId ?? c?.sessionId ?? ""} next=${e?.nextSessionId ?? ""}`);
          return handler(e, c);
        }, log),
        opts,
      );
    } catch (e) {
      log(`claudash: hook ${name} not registered: ${(e as Error)?.message ?? e}`);
    }
  };

  on("session_start", (e, c) => adapter.sessionStart(e, c));
  on("before_prompt_build", (e, c) => adapter.promptBuild(e as { prompt?: string }, c));
  on("before_tool_call", (e, c) => adapter.toolCall(e as unknown as { toolName: string; params?: Record<string, unknown> }, c));
  on("agent_end", (e, c) => adapter.agentEnd(e as { success?: boolean; error?: string }, c));
  on("run_stopped", (e) => adapter.runStopped(e as { sessions?: Array<{ sessionKey?: string }> }));
  on("session_end", (e, c) => adapter.sessionEnd(e as { reason?: string }, c));
  on("model_call_started", (e, c) => adapter.modelSeen(e as { model?: string }, c));
  on("llm_output", (e, c) => adapter.modelSeen(e as { model?: string; reasoningEffort?: unknown }, c));
  on("subagent_spawned", (e, c) => adapter.subagentSpawned(e as { childSessionKey?: string }, c as { requesterSessionKey?: string }));
  on("subagent_ended", (e) => adapter.subagentEnded(e as { targetSessionKey?: string }));
  on("resolve_exec_env", (e, c) => adapter.execEnv(e, c));
  // The listener opens at gateway_start, not at register: while the gateway
  // loads, the plugin runtime isn't active yet and a nudge couldn't be
  // delivered (seen live: "runtime is no longer active", answered 503). A
  // plugin replacement runs gateway_stop and gateway_start again.
  // Stopping keeps the inboxes registered: the gateway is back before the
  // daemon gives up on them, and the same port and token take the nudges then.
  // (Finished runs, and cron runs, have unregistered theirs already.)
  let sweepTimer: ReturnType<typeof setInterval> | undefined;
  on("gateway_start", () => {
    stopped = false;
    getInbox();
    if (!sweepTimer) {
      sweepTimer = setInterval(safe(() => adapter.sweep(), log), SWEEP_MS);
      sweepTimer.unref?.();
    }
  });
  on("gateway_stop", async () => {
    stopped = true;
    if (sweepTimer) clearInterval(sweepTimer);
    sweepTimer = undefined;
    const closing = inbox?.close();
    inbox = undefined;
    await queue.drain(3000);
    await closing;
  });

  try {
    api.agent.events.registerAgentEventSubscription({
      id: "claudash-approvals",
      description: "needs_input on the claudash dashboard while an approval waits",
      // Plugin approvals (requireApproval from before_tool_call) reach no agent
      // stream, so the plugin that asks publishes them on its own stream.
      streams: ["approval", "execution", "lifecycle", ...(cfg.approvalStreams ?? ["enclave-exec"])],
      payload: "full",
      handle: safe((evt: { stream?: string; runId?: string; sessionKey?: string; data?: Record<string, unknown> }) => {
        if (debug && (evt.stream !== "lifecycle" || /approval/.test(String(evt.data?.phase)))) debug(`agent event ${evt.stream} run=${evt.runId} key=${evt.sessionKey} data=${JSON.stringify(evt.data).slice(0, 300)}`);
        adapter.agentEvent(evt);
      }, log),
    });
  } catch (e) {
    log(`claudash: approval subscription not registered: ${(e as Error)?.message ?? e}`);
  }
}

export default {
  id: "claudash",
  name: "claudash",
  description: "Reports OpenClaw sessions to the claudash dashboard and takes its nudges",
  register,
};
