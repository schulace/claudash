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
//   resolve_exec_env, gateway_stop; agent events on the approval, execution
//   and lifecycle streams for needs_input.
// Gates (plugins.entries.claudash.hooks): allowConversationAccess: true
// (before_prompt_build, agent_end, llm_output); allowPromptModification must
// not be false (prompt additions, steerActiveRun). See README.md.

import { execFile } from "node:child_process";
import { randomUUID } from "node:crypto";
import { Adapter, type Ctx } from "./src/adapter.ts";
import { type Inbox, startInbox } from "./src/inbox.ts";
import { SOURCE } from "./src/naming.ts";
import { IngestQueue, type Json } from "./src/queue.ts";

type Cfg = {
  ingestUrl?: string;
  inboxUrl?: string;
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

function projectAttrsVia(bin: string): (cwd: string) => Promise<Json> {
  const cache = new Map<string, Promise<Json>>();
  return (cwd) => {
    let p = cache.get(cwd);
    if (!p) {
      p = new Promise((resolve) => {
        try {
          execFile(bin, ["relay", "project", cwd], { timeout: 5000, windowsHide: true }, (err, stdout) => {
            if (err) return resolve({});
            const kv: Record<string, string> = {};
            for (const line of String(stdout).split(/\r?\n/)) {
              const m = /^(\w+):\s*(.*)$/.exec(line);
              if (m) kv[m[1]] = m[2].trim();
            }
            const out: Json = {};
            if (kv.id) out.project = kv.id;
            if (kv.name) out.project_name = kv.name;
            if (kv.root) out.project_root = kv.root === "." ? cwd : kv.root;
            if (kv.location) out.project_loc = kv.location;
            resolve(out);
          });
        } catch {
          resolve({});
        }
      });
      cache.set(cwd, p);
    }
    return p;
  };
}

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
  const token = randomUUID();
  let inbox: Inbox | undefined;
  const getInbox = () => {
    inbox ??= startInbox(token, (key, text) => deliver(key, text), (key) => adapter.target(key) !== undefined);
    return inbox;
  };

  async function registerInbox(run: string, key: string, on: boolean): Promise<void> {
    try {
      const address = on ? { url: await getInbox().urlFor(key), token } : null;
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
    try {
      const r = await api.session?.workflow?.steerActiveRun?.({ sessionKey: key, text, displayText: text });
      if (r?.steered) {
        adapter.note(key, "nudge", text, { via: "steer" });
        return true;
      }
    } catch {
      // fall through to a new turn
    }
    try {
      const receipt = api.runtime?.system?.enqueueSessionEvent?.(text, { agentId: t.agentId, sessionKey: key });
      if (!receipt) return false;
      const res = await Promise.race([
        Promise.resolve(receipt.accepted),
        // the daemon gives an inbox 5 s (http_inbox.rs DELIVER_BUDGET): answer well inside it
        new Promise<{ ok: true }>((r) => setTimeout(() => r({ ok: true }), 2500).unref?.()),
      ]);
      if (res?.ok) adapter.note(key, "nudge", text, { via: "session_event" });
      return !!res?.ok;
    } catch (e) {
      log(`claudash: nudge for ${key} failed: ${(e as Error)?.message ?? e}`);
      return false;
    }
  }

  const inherited = process.env.CLAUDASH_OWNER;
  const adapter = new Adapter({
    post: (m) => queue.post(m),
    projectAttrs: projectAttrsVia(bin),
    registerInbox: (run, key, on) => void registerInbox(run, key, on),
    sessionUrl,
    surface: cfg.surface ?? SOURCE,
    goalGate: cfg.goalGate,
    inheritedOwner: inherited && !inherited.startsWith(`${SOURCE}/`) ? inherited : undefined,
  });

  const on = (name: string, handler: (e: Ctx & Record<string, unknown>, ctx: Ctx & Record<string, unknown>) => unknown, opts?: object) => {
    try {
      api.on(name, safe(handler, log), opts);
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
  on("gateway_stop", async () => {
    await Promise.all(adapter.runs().map((r) => registerInbox(r.run, r.key, false)));
    await queue.drain(3000);
    await inbox?.close();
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
