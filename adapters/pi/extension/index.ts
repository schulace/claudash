// claudash adapter for pi (https://pi.dev): reports each pi session to the
// claudash dashboard as the run `pi/<session id>`, the way the Claude Code
// hooks do for `claude-code/<session id>`.
//
// It speaks the relay daemon's NDJSON ingest (POST 127.0.0.1:7702/ingest,
// see adapters/README.md), so it needs no new claudash binary. It also
// exports CLAUDASH_OWNER into pi's process environment, which pi's bash tool
// passes to commands: `claudash relay run` and `relay describe` started by
// the agent then nest under (or describe) this session.
//
// Nudges: it listens on 127.0.0.1 (a port and token of its own) and
// registers that inbox with the relay daemon (POST /inbox). When a job of
// this session goes silent, lost or fails, the daemon posts a short message
// there, and it goes to the agent as a custom message: steering a running
// turn, or starting one when idle.
//
// Load it with `pi -e <this file>`, or list this directory under
// `extensions` in ~/.pi/agent/settings.json.

import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { execFile } from "node:child_process";
import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";

const SOURCE = "pi";
const INGEST = process.env.CLAUDASH_RELAY_INGEST ?? "http://127.0.0.1:7702/ingest";
const INBOX = process.env.CLAUDASH_RELAY_INBOX ?? INGEST.replace(/\/ingest$/, "/inbox");
const NUDGE_MAX = 16_000;
const CLAUDASH = process.env.CLAUDASH_BIN ?? "claudash";
// Agent sessions send no heartbeats; a long turn can go quiet for minutes.
const EXPECT = "30m";
const TITLE_LEN = 60;
const MSG_LEN = 200;

type Json = Record<string, unknown>;

function oneLine(s: string, n: number): string {
  const t = s.split(/\s+/).filter(Boolean).join(" ");
  return t.length <= n ? t : t.slice(0, n) + "…";
}

// ---- delivery: ordered, fire-and-forget, never throws into pi ----

let queue: string[] = [];
let sending = false;
let downUntil = 0;
const MAX_BACKLOG = 2000;

function post(lines: Json[]): void {
  for (const l of lines) queue.push(JSON.stringify({ id: randomUUID(), ts: new Date().toISOString(), ...l }));
  if (queue.length > MAX_BACKLOG) queue = queue.slice(queue.length - MAX_BACKLOG);
  void flush();
}

async function flush(): Promise<void> {
  if (sending || queue.length === 0) return;
  if (Date.now() < downUntil) {
    setTimeout(() => void flush(), downUntil - Date.now() + 10).unref?.();
    return;
  }
  sending = true;
  const batch = queue.slice(0, 200);
  try {
    const res = await fetch(INGEST, { method: "POST", body: batch.join("\n") + "\n", signal: AbortSignal.timeout(2000) });
    // 400 means every line was rejected: drop them rather than retry forever.
    if (res.ok || res.status === 400) queue = queue.slice(batch.length);
    else downUntil = Date.now() + 5000;
  } catch {
    downUntil = Date.now() + 5000; // daemon down: keep the backlog, retry later
  } finally {
    sending = false;
  }
  if (queue.length > 0) void flush();
}

async function flushNow(ms: number): Promise<void> {
  const end = Date.now() + ms;
  downUntil = 0;
  while (queue.length > 0 && Date.now() < end) {
    await flush();
    if (queue.length > 0) await new Promise((r) => setTimeout(r, 50));
  }
}

// ---- project attrs, from `claudash relay project <dir>` ----

const projects = new Map<string, Promise<Json>>();

function projectAttrs(cwd: string): Promise<Json> {
  let p = projects.get(cwd);
  if (!p) {
    p = new Promise((resolve) => {
      execFile(CLAUDASH, ["relay", "project", cwd], { timeout: 5000, windowsHide: true }, (err, stdout) => {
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
    });
    projects.set(cwd, p);
  }
  return p;
}

// ---- the adapter ----

export default function claudash(pi: ExtensionAPI) {
  // An owner from outside (pi launched by another session's job) is kept as
  // the parent of this session's run; our own value is not.
  const inheritedOwner = process.env.CLAUDASH_OWNER?.startsWith(`${SOURCE}/`) ? undefined : process.env.CLAUDASH_OWNER;

  let run = "";
  let titled = false; // a title came from the first prompt, /name or `relay describe`
  let goalSet = false;
  let goalGateUsed = false; // the goal gate in tool_call fires once per session
  let waiting = false; // in a ui prompt

  const msg = (body: Json): Json => ({ run, level: "info", ...(inheritedOwner ? { owner: inheritedOwner } : {}), ...body });
  const state = (st: string, reason?: string, level = "info"): Json => msg({ kind: "state", state: st, level, ...(reason ? { reason } : {}) });
  const meta = (attrs: Json, title?: string): Json => msg({ kind: "run", attrs, expect: EXPECT, ...(title ? { title } : {}) });

  // ---- nudges: an inbox the relay daemon posts to ----

  const token = randomUUID();
  let inboxUrl: Promise<string> | undefined;

  function startInbox(): Promise<string> {
    inboxUrl ??= new Promise((resolve, reject) => {
      const server = createServer((req, res) => {
        if (req.method !== "POST" || req.headers.authorization !== `Bearer ${token}`) {
          res.writeHead(403).end();
          return;
        }
        let body = "";
        req.setEncoding("utf8");
        req.on("data", (c: string) => {
          body += c;
          if (body.length > NUDGE_MAX) req.destroy();
        });
        req.on("error", () => {});
        req.on("end", () => {
          // Nothing here may throw: an exception in this callback would take pi down.
          try {
            let text = "";
            try {
              text = String((JSON.parse(body) as { text?: unknown }).text ?? "");
            } catch {
              // not JSON: refused below
            }
            if (!text) {
              res.writeHead(400).end();
              return;
            }
            // Returns nothing: the message is queued (steering a running
            // turn) or starts a turn when idle.
            pi.sendMessage({ customType: "claudash", content: text, display: true }, { triggerTurn: true, deliverAs: "steer" });
            res.writeHead(204).end();
          } catch {
            try {
              res.writeHead(500).end();
            } catch {
              // the connection is gone
            }
          }
        });
      });
      // Before listening this fails the start; later it's a no-op, but the
      // listener keeps a server error from crashing pi.
      server.on("error", reject);
      // Loopback only; the token keeps other local processes from posting.
      server.listen(0, "127.0.0.1", () => resolve(`http://127.0.0.1:${(server.address() as AddressInfo).port}/nudge`));
      server.unref(); // never keeps pi alive
    });
    return inboxUrl;
  }

  // Tell the daemon where this session takes nudges (`on: false` forgets it).
  async function registerInbox(r: string, on: boolean): Promise<void> {
    if (!r) return;
    try {
      const address = on ? { url: await startInbox(), token } : null;
      await fetch(INBOX, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ run: r, adapter: SOURCE, address }),
        signal: AbortSignal.timeout(2000),
      });
    } catch {
      // no daemon (or an older one): no nudges; tried again after each turn
    }
  }

  function modelAttrs(ctx: ExtensionContext): Json {
    const a: Json = { agent: ctx.model?.id ?? true };
    if (ctx.thinkingLevel && ctx.thinkingLevel !== "off") a.effort = ctx.thinkingLevel;
    return a;
  }

  function idOfSessionFile(file: string | undefined): string | undefined {
    if (!file) return undefined;
    try {
      const first = readFileSync(file, "utf8").split("\n", 1)[0];
      const h = JSON.parse(first);
      return typeof h.id === "string" ? h.id : undefined;
    } catch {
      return undefined;
    }
  }

  pi.on("session_start", async (event, ctx) => {
    const sm = ctx.sessionManager;
    const previous = run;
    run = `${SOURCE}/${sm.getSessionId()}`;
    if (previous && previous !== run) void registerInbox(previous, false);
    void registerInbox(run, true);
    process.env.CLAUDASH_OWNER = run;
    process.env.CLAUDASH_AGENT = SOURCE;
    // pi started from a Claude Code shell inherits that session's ids, and
    // claudash finds Claude Code's session from them before CLAUDASH_OWNER:
    // `relay describe` would then describe the Claude session, not this one.
    for (const k of Object.keys(process.env)) if (/^CLAUDE_CODE_(\w+_)?SESSION_ID$|^CLAUDE_CODE_ENTRYPOINT$|^CLAUDECODE$/.test(k)) delete process.env[k];
    titled = !!sm.getSessionName();
    goalSet = false;
    goalGateUsed = false;
    waiting = false;

    const attrs: Json = {
      ...modelAttrs(ctx),
      cwd: ctx.cwd,
      // A GUI host (pi-web, pi Desktop) names itself through these: its
      // badge, and a link template like https://host/?session={id}.
      surface: process.env.CLAUDASH_PI_SURFACE ?? (ctx.mode === "tui" ? "pi" : `pi ${ctx.mode}`),
      ...(process.env.CLAUDASH_PI_SESSION_URL ? { session_url: process.env.CLAUDASH_PI_SESSION_URL.replaceAll("{id}", sm.getSessionId()) } : {}),
      resume: `cd "${ctx.cwd}" && pi --session ${sm.getSessionId()}`,
      turn_ended: false,
      ...(sm.getSessionName() ? { session_title: sm.getSessionName() } : {}),
    };
    // Report before awaiting anything: pi may start the first prompt while
    // this handler waits, and its `running` must come after this `idle`.
    post([meta(attrs, sm.getSessionName()), state("idle")]);
    const thisRun = run;
    void projectAttrs(ctx.cwd).then((p) => {
      if (Object.keys(p).length > 0 && run === thisRun) post([meta(p)]);
    });

    // A fork carries on the old session's work: take over its open jobs.
    if (event.reason === "fork") {
      const prev = idOfSessionFile(event.previousSessionFile);
      if (prev) execFile(CLAUDASH, ["relay", "adopt", `${SOURCE}/${prev}`], { timeout: 5000, windowsHide: true, env: process.env }, () => {});
    }
    if (ctx.hasUI) ctx.ui.setStatus("claudash", `claudash: ${run}`);
  });

  pi.on("session_info_changed", async (event) => {
    if (!run) return;
    if (event.name) titled = true;
    post([meta({ session_title: event.name ?? null }, event.name)]);
  });

  pi.on("model_select", async (_e, ctx) => {
    if (run) post([meta(modelAttrs(ctx))]);
  });
  pi.on("thinking_level_select", async (_e, ctx) => {
    if (run) post([meta({ ...modelAttrs(ctx), effort: ctx.thinkingLevel && ctx.thinkingLevel !== "off" ? ctx.thinkingLevel : null })]);
  });

  pi.on("before_agent_start", async (event, ctx) => {
    if (!run) return;
    const out: Json[] = [];
    if (!titled && event.messageType === "user" && event.prompt) {
      const line = event.prompt.split(/\r?\n/).map((l) => l.trim()).find(Boolean);
      if (line) {
        titled = true;
        out.push(meta({}, oneLine(line, TITLE_LEN)));
      }
    }
    out.push(meta({ ...modelAttrs(ctx), turn_ended: false }), state("running"));
    post(out);

    // Tell the model how this session reports, and nudge for a goal until it has one.
    const lines = [`This pi session reports to the claudash dashboard as the run ${run} (CLAUDASH_OWNER is set in your shell). The \`claudash\` skill says how to run long jobs and take the GPU.`];
    if (!goalSet)
      lines.push(
        `This session has no goal on the dashboard yet. As soon as you understand the task, run: claudash relay describe --title "<3-6 words>" --goal "<one sentence: what you're working towards>". Run it again when the task changes.`,
      );
    event.systemPromptOptions.sections ??= {};
    event.systemPromptOptions.sections["claudash"] = lines.join("\n");
  });

  pi.on("tool_execution_start", async (event) => {
    if (!run) return;
    const input = (event as { args?: Json; input?: Json }).args ?? (event as { input?: Json }).input ?? {};
    const name = event.toolName;
    let detail = "";
    if (typeof input.command === "string") detail = input.command;
    else if (typeof input.path === "string") detail = input.path;
    else if (typeof input.file_path === "string") detail = input.file_path;
    else if (typeof input.pattern === "string") detail = input.pattern;
    if (name === "bash" && /claudash(\.exe)?\s+relay\s+describe\b[^\n]*--goal/.test(detail)) goalSet = true;
    post([
      msg({ kind: "event", name: "tool_use", msg: oneLine(detail ? `${name}: ${detail}` : name, MSG_LEN), attrs: { tool: name } }),
      ...(waiting ? [] : [state("running")]),
    ]);
  });

  // Hosts like pi-web run many sessions in one process, so process.env can
  // only hold one session's id. Give each shell command this session's own,
  // in front of the command (`tool_execution_start` above already recorded
  // the command as the model wrote it).
  // Once per session, hold the first edit/write/shell call until the dashboard
  // goal is set: models skim past the prompt line asking for it.
  pi.on("tool_call", async (event) => {
    if (!run) return undefined;
    const input = event.input as { command?: unknown };
    if (!goalSet && !goalGateUsed && ["bash", "powershell", "edit", "write"].includes(event.toolName)) {
      const cmd = typeof input.command === "string" ? input.command : "";
      if (!/claudash(\.exe)?\s+relay\s+describe\b/.test(cmd)) {
        goalGateUsed = true;
        return { block: true, reason: `First set this session's dashboard goal: claudash relay describe --title "<3-6 words>" --goal "<one sentence: what you're working towards>", then repeat this call.` };
      }
    }
    if (typeof input.command !== "string") return undefined;
    if (event.toolName === "bash") input.command = `export CLAUDASH_OWNER='${run}' CLAUDASH_AGENT=${SOURCE}; unset CLAUDE_CODE_SESSION_ID CLAUDECODE\n${input.command}`;
    else if (event.toolName === "powershell") input.command = `$env:CLAUDASH_OWNER='${run}'; $env:CLAUDASH_AGENT='${SOURCE}'; Remove-Item Env:CLAUDE_CODE_SESSION_ID -ErrorAction SilentlyContinue\n${input.command}`;
    return undefined;
  });

  pi.on("ui_prompt_start", async (event) => {
    if (!run) return;
    waiting = true;
    post([state("needs_input", oneLine(event.title ? `${event.kind}: ${event.title}` : `waiting for you (${event.kind})`, MSG_LEN), "warn")]);
  });
  pi.on("ui_prompt_end", async (_e, ctx) => {
    if (!run) return;
    waiting = false;
    post([ctx.isIdle() ? state("idle") : state("running")]);
  });

  let lastError: string | undefined;
  pi.on("agent_end", async (event) => {
    lastError = undefined;
    const last = [...(event.messages ?? [])].reverse().find((m: { role?: string }) => m.role === "assistant") as
      | { stopReason?: string; errorMessage?: string }
      | undefined;
    if (last?.stopReason === "error") lastError = last.errorMessage ?? "the turn failed";
  });

  pi.on("agent_settled", async (event) => {
    if (!run) return;
    waiting = false;
    void registerInbox(run, true); // a daemon started (or restarted) since
    if (lastError && !event.aborted) {
      post([meta({ turn_ended: true }), state("error", oneLine(lastError, MSG_LEN), "error")]);
    } else {
      post([meta({ turn_ended: true }), state("idle", event.aborted ? "stopped by you" : undefined)]);
    }
    lastError = undefined;
  });

  pi.on("session_shutdown", async (event) => {
    if (!run) return;
    // A reload keeps the same session; anything else ends it in this process.
    if (event.reason !== "reload") {
      post([state("done")]);
      await registerInbox(run, false);
    }
    await flushNow(1500);
  });
}
