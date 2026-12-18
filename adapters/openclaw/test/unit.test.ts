// bun test adapters/openclaw/test/unit.test.ts
import { describe, expect, test } from "bun:test";
import { Adapter, GATE_REASON, CRON_LINE, GOAL_LINE } from "../src/adapter.ts";
import {
  existsSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import http from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { register } from "../index.ts";
import { DEFAULT_PORT, startInbox } from "../src/inbox.ts";
import {
  isCronKey,
  isUnreportedKey,
  MAX_RUN_NAME_BYTES,
  parseSessionKey,
  runNameFor,
  runRefFor,
  titleFromPrompt,
  truncateBytes,
} from "../src/naming.ts";
import { ArchiveSync, archiveVia, type Entry } from "../src/archive-sync.ts";
import { FileKeys, MemoryKeys } from "../src/key-memory.ts";
import { OPEN_PATH, OPEN_TTL_MS, Opener } from "../src/open.ts";
import { projectAttrsVia, type Exec } from "../src/project.ts";
import { IngestQueue, type Json } from "../src/queue.ts";
import { Serial } from "../src/serial.ts";
import { loadToken } from "../src/token.ts";

type StateMsg = {
  kind: "state";
  state: string;
  reason?: string;
  run?: string;
};
const isStateMsg = (m: Json): m is StateMsg => m.kind === "state";

/** Registers with a stand-in that has only the parts of the plugin API a test needs. */
const registerFake = (api: object) =>
  register(api as Parameters<typeof register>[0]);

describe("naming", () => {
  test("agent keys become openclaw/<agentId>/<rest>", () => {
    expect(runRefFor("agent:main:main")).toBe("openclaw/main/main");
    expect(runRefFor("agent:Ops:dashboard:1f0c")).toBe(
      "openclaw/ops/dashboard:1f0c",
    );
    expect(runRefFor("agent:main:cron:nightly:run:r1")).toBe(
      "openclaw/main/cron:nightly:run:r1",
    );
    expect(runRefFor("agent:main:subagent:abc")).toBe(
      "openclaw/main/subagent:abc",
    );
  });
  test("a bare key falls back to the given agent", () => {
    expect(runRefFor("global", "work")).toBe("openclaw/work/global");
  });
  test("kinds", () => {
    expect(parseSessionKey("agent:main:main").kind).toBe("main");
    expect(parseSessionKey("agent:main:subagent:x").kind).toBe("subagent");
    expect(parseSessionKey("agent:main:dashboard:u").kind).toBe("dashboard");
    for (const k of [
      "agent:main:cron:j1:run:r9",
      "agent:main:cron:j1:trigger",
      "agent:main:cron:j1",
    ])
      expect([isCronKey(k), isUnreportedKey(k)]).toEqual([true, true]);
    expect(isCronKey("agent:main:dashboard:cron:x")).toBe(false);
  });
  test("long names are cut and hashed, under 128 bytes, stable and distinct", () => {
    const long = `agent:main:dashboard:${"x".repeat(200)}`;
    const a = runNameFor(long);
    expect(Buffer.byteLength(a)).toBeLessThanOrEqual(MAX_RUN_NAME_BYTES);
    expect(a).toMatch(/^main\/dashboard:x+~[0-9a-f]{16}$/);
    expect(runNameFor(long)).toBe(a);
    expect(runNameFor(`${long}y`)).not.toBe(a);
    // exactly at the limit is kept as is
    const exact = `agent:main:${"y".repeat(MAX_RUN_NAME_BYTES - "main/".length)}`;
    expect(runNameFor(exact)).toBe(
      `main/${"y".repeat(MAX_RUN_NAME_BYTES - 5)}`,
    );
  });
  test("multi-byte characters are never split", () => {
    const n = runNameFor(`agent:main:${"é".repeat(100)}`);
    expect(Buffer.byteLength(n)).toBeLessThanOrEqual(MAX_RUN_NAME_BYTES);
    expect(n).not.toContain("\uFFFD");
    expect(truncateBytes("aé", 2)).toBe("a");
  });
  test("housekeeping keys are internal: active-memory recalls, GitHub publication", () => {
    expect(isUnreportedKey("agent:main:main:active-memory:a3ef1656216f")).toBe(
      true,
    );
    expect(
      isUnreportedKey(
        "agent:main:dashboard:6c2ee222-0e50-4db3-8602-41dbcec2b7cb:active-memory:7cc3d0e1e097",
      ),
    ).toBe(true);
    expect(
      isUnreportedKey(
        "agent:main:ios-c481df6d-3925-49ab-88f0-9453cc7bb57b:active-memory:2277deaf6d57",
      ),
    ).toBe(true);
    expect(
      isUnreportedKey("agent:main:gate-mcp:active-memory:5d3faa66429c"),
    ).toBe(true);
    expect(
      isUnreportedKey(
        `agent:main:dashboard:github-publication-${"a".repeat(32)}`,
      ),
    ).toBe(true);
    expect(
      isUnreportedKey(
        "agent:main:dashboard:github-1b2c3d4e-0000-8abc-9def-0123456789ab",
      ),
    ).toBe(true);
    expect(isUnreportedKey("agent:main:internal-session-effects:r1-ab")).toBe(
      true,
    );
    // real sessions
    for (const k of [
      "agent:main:main",
      "agent:main:ios-c481df6d-3925-49ab-88f0-9453cc7bb57b",
      "agent:main:dashboard:6c2ee222-0e50-4db3-8602-41dbcec2b7cb",
      "agent:main:subagent:x",
    ])
      expect(isUnreportedKey(k)).toBe(false);
  });
  test("title memory file survives a restart and keeps the newest keys", () => {
    const dir = mkdtempSync(join(tmpdir(), "claudash-titles-"));
    try {
      const f = join(dir, "claudash", "titled.json");
      const t = new FileKeys(f, 3);
      for (const k of ["a", "b", "c", "d"]) t.add(k);
      t.delete("c");
      const u = new FileKeys(f, 3);
      expect(["a", "b", "c", "d"].map((k) => u.has(k))).toEqual([
        false,
        true,
        false,
        true,
      ]);
      writeFileSync(f, "not json");
      expect(new FileKeys(f).has("b")).toBe(false);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
  test("titles: first line, cron prompts named after the job", () => {
    expect(titleFromPrompt("\n  Fix the bug \nmore", 60)).toBe("Fix the bug");
    expect(
      titleFromPrompt("[cron:2a16-f820 Nightly sweep] DO_TOOL from cron", 60),
    ).toBe("cron: Nightly sweep");
    expect(titleFromPrompt("[cron:2a16] summarise", 60)).toBe(
      "cron: summarise",
    );
    expect(titleFromPrompt("x".repeat(80), 60)).toBe(`${"x".repeat(60)}…`);
  });
  test("control characters are replaced", () => {
    expect(runNameFor("agent:main:a\nb\tc")).toBe("main/a_b_c");
  });
});

describe("queue", () => {
  function setup(statuses: Array<number | "throw">) {
    const bodies: string[] = [];
    let t = 1000;
    const timers: Array<() => void> = [];
    const q = new IngestQueue({
      url: "http://x/ingest",
      now: () => t,
      setTimer: (fn) => timers.push(fn),
      id: (() => {
        let i = 0;
        return () => `id${i++}`;
      })(),
      fetch: async (_u, init) => {
        const s = statuses.shift() ?? 200;
        if (s === "throw") throw new Error("down");
        bodies.push(
          typeof init.body === "string" ? init.body : JSON.stringify(init.body),
        );
        return { ok: s >= 200 && s < 300, status: s };
      },
    });
    return { q, bodies, timers, advance: (ms: number) => (t += ms) };
  }
  const tick = () => new Promise((r) => setTimeout(r, 0));

  test("sends in order with id and ts", async () => {
    const { q, bodies } = setup([]);
    q.post([
      { run: "a", n: 1 },
      { run: "a", n: 2 },
    ]);
    await tick();
    await tick();
    const lines = bodies
      .join("")
      .trim()
      .split("\n")
      .map((l) => JSON.parse(l));
    expect(lines.map((l) => l.n)).toEqual([1, 2]);
    expect(lines[0].id).toBe("id0");
    expect(typeof lines[0].ts).toBe("string");
    expect(q.length).toBe(0);
  });
  test("keeps the backlog while the daemon is down and backs off", async () => {
    const { q, bodies, timers, advance } = setup(["throw", "throw"]);
    q.post([{ n: 1 }]);
    await tick();
    expect(q.length).toBe(1);
    q.post([{ n: 2 }]); // still inside the backoff: no send
    await tick();
    expect(bodies.length).toBe(0);
    expect(timers.length).toBe(1);
    advance(1100);
    timers.shift()?.();
    await tick();
    expect(q.length).toBe(2); // second failure, backoff now 2 s
    advance(1100);
    await q.flush();
    expect(bodies.length).toBe(0);
    advance(1000);
    await q.flush();
    await tick();
    const lines = bodies
      .join("")
      .trim()
      .split("\n")
      .map((l) => JSON.parse(l).n);
    expect(lines).toEqual([1, 2]);
  });
  test("a 400 drops the batch, a 500 keeps it", async () => {
    const a = setup([400]);
    a.q.post([{ n: 1 }]);
    await tick();
    expect(a.q.length).toBe(0);
    expect(a.q.dropped).toBe(1);
    const b = setup([500]);
    b.q.post([{ n: 1 }]);
    await tick();
    expect(b.q.length).toBe(1);
  });
  test("the backlog is capped, oldest dropped", () => {
    const q = new IngestQueue({
      url: "x",
      maxBacklog: 3,
      fetch: () => new Promise(() => {}),
    });
    q.post([{ n: 1 }, { n: 2 }, { n: 3 }, { n: 4 }, { n: 5 }]);
    expect(q.length).toBe(3);
    expect(q.dropped).toBe(2);
  });
  test("post never throws", () => {
    const q = new IngestQueue({
      url: "x",
      fetch: () => Promise.reject(new Error("x")),
    });
    const cyclic: Json = {};
    cyclic.self = cyclic;
    expect(() => q.post([cyclic])).not.toThrow();
  });
});

describe("state machine", () => {
  function setup(
    extra: Partial<ConstructorParameters<typeof Adapter>[0]> = {},
  ) {
    const out: Json[] = [];
    const inbox: string[] = [];
    const a = new Adapter({
      post: (m) => out.push(...m),
      registerInbox: (run, _key, on) => inbox.push(`${on ? "+" : "-"}${run}`),
      sessionUrl: (k) => `https://host/chat/${k}`,
      ...extra,
    });
    const states = () =>
      out
        .filter(isStateMsg)
        .map((m) => (m.reason ? `${m.state}:${m.reason}` : m.state));
    return { a, out, inbox, states };
  }
  const K = "agent:main:main";
  const ctx = {
    sessionKey: K,
    agentId: "main",
    runId: "r1",
    modelId: "qwen",
    workspaceDir: "C:/w",
    trigger: "user",
  };

  test("first prompt: start meta + idle, title, running, prompt additions", () => {
    const { a, out, states, inbox } = setup();
    const res = a.promptBuild({ prompt: "  \nFix the login bug\nmore" }, ctx);
    expect(out[0]).toMatchObject({
      kind: "run",
      run: "openclaw/main/main",
      expect: "30m",
      attrs: {
        agent: "qwen",
        surface: "openclaw",
        resume: "openclaw resume agent:main:main",
        turn_ended: false,
        cwd: "C:/w",
        session_url: "https://host/chat/agent:main:main",
      },
    });
    expect(states()).toEqual(["idle", "running"]);
    expect(out.find((m) => m.title)?.title).toBe("Fix the login bug");
    expect(res?.appendSystemContext).toContain("openclaw/main/main");
    expect(res?.appendSystemContext).toContain(GOAL_LINE);
    expect(inbox).toEqual(["+openclaw/main/main"]);
  });
  test("a rebuilt prompt for the same runId reports nothing new", () => {
    const { a, out } = setup();
    a.promptBuild({ prompt: "x" }, ctx);
    const n = out.length;
    a.promptBuild({ prompt: "x" }, ctx);
    expect(out.length).toBe(n);
  });
  test("goal gate: blocks the first exec once, never returns params; describe sets the goal", () => {
    const { a, out } = setup();
    a.promptBuild({ prompt: "x" }, ctx);
    const r1 = a.toolCall({ toolName: "exec", params: { command: "ls" } }, ctx);
    expect(r1).toEqual({ block: true, blockReason: GATE_REASON });
    expect(
      a.toolCall({ toolName: "exec", params: { command: "ls" } }, ctx),
    ).toBeUndefined();
    expect(a.sessions.get(K)?.goalSet).toBe(false);
    a.toolCall(
      {
        toolName: "exec",
        params: { command: 'claudash relay describe --title "t" --goal "g"' },
      },
      ctx,
    );
    expect(a.sessions.get(K)?.goalSet).toBe(true);
    // the system context stays the same all session (OpenClaw keeps the first one anyway)
    expect(
      a.promptBuild({ prompt: "y" }, { ...ctx, runId: "r2" })
        ?.appendSystemContext,
    ).toBe(a.systemContext(a.sessions.get(K)!));
    const ev = out.filter((m) => m.kind === "event" && m.name === "tool_use");
    expect(ev[0]).toMatchObject({ msg: "exec: ls", attrs: { tool: "exec" } });
  });
  test("a goal survives a reload or restart; /new asks again; a session without one is asked again", () => {
    const goals = new MemoryKeys();
    const exec = (a: Adapter, command: string, c: object = ctx) =>
      a.toolCall({ toolName: "exec", params: { command } }, c as typeof ctx);
    const blocked = { block: true, blockReason: GATE_REASON } as const;
    const first = setup({ goals });
    first.a.promptBuild({ prompt: "x" }, {
      ...ctx,
      sessionId: "s1",
    } as typeof ctx);
    exec(first.a, 'claudash relay describe --title "t" --goal "g"');
    const other = { ...ctx, sessionKey: "agent:main:dashboard:nogoal" };
    expect(exec(first.a, "ls", other)).toEqual(blocked);
    // a new adapter with the same memory: the plugin was reloaded
    const second = setup({ goals });
    second.a.promptBuild({ prompt: "y" }, {
      ...ctx,
      sessionId: "s1",
    } as typeof ctx);
    expect(exec(second.a, "ls")).toBeUndefined();
    expect(exec(second.a, "ls", other)).toEqual(blocked);
    second.a.agentEnd({ success: true }, ctx);
    second.a.sessionStart({ sessionId: "s2", sessionKey: K }, {}); // /new
    expect(goals.has(K)).toBe(false);
    expect(exec(second.a, "ls")).toEqual(blocked);
  });
  test("the gate lets describe itself and read-only tools through, and is off for cron", () => {
    const { a } = setup();
    expect(
      a.toolCall({ toolName: "read", params: { path: "x" } }, ctx),
    ).toBeUndefined();
    expect(
      a.toolCall(
        {
          toolName: "exec",
          params: { command: "claudash relay describe --title t" },
        },
        ctx,
      ),
    ).toBeUndefined();
    const c = { ...ctx, trigger: "cron" }; // a job that runs inside a chat
    expect(
      a.toolCall({ toolName: "exec", params: { command: "ls" } }, c),
    ).toBeUndefined();
    const off = setup({ goalGate: false });
    expect(
      off.a.toolCall({ toolName: "exec", params: { command: "ls" } }, ctx),
    ).toBeUndefined();
  });
  test("approvals: needs_input with the command, back to running, deduped across streams", () => {
    const { a, states } = setup();
    a.promptBuild({ prompt: "x" }, ctx);
    a.toolCall({ toolName: "read", params: {} }, ctx);
    a.agentEvent({
      stream: "execution",
      runId: "r1",
      data: { approval: { id: "ap1", state: "pending" } },
    });
    a.agentEvent({
      stream: "approval",
      runId: "r1",
      sessionKey: K,
      data: {
        phase: "requested",
        status: "pending",
        approvalId: "ap1",
        command: "ssh localhost",
      },
    });
    a.agentEvent({
      stream: "execution",
      runId: "r1",
      data: { approval: { id: "ap1", state: "pending" } },
    });
    a.toolCall({ toolName: "read", params: {} }, ctx); // no running while waiting
    a.agentEvent({
      stream: "execution",
      sessionKey: K,
      data: { approval: { id: "ap1", state: "resolved" } },
    });
    a.agentEvent({
      stream: "lifecycle",
      sessionKey: K,
      data: { phase: "approval-resolved", approvalId: "ap1" },
    }); // already resolved: ignored
    expect(states()).toEqual([
      "idle",
      "running",
      "running",
      "needs_input:waiting for an approval",
      "needs_input:approve: ssh localhost",
      "running",
    ]);
  });
  test("turn end: idle, error, stopped by you (either order), inbox re-registered", () => {
    const { a, states, out, inbox } = setup();
    a.promptBuild({ prompt: "x" }, ctx);
    a.agentEnd({ success: true }, ctx);
    a.promptBuild({ prompt: "x" }, { ...ctx, runId: "r2" });
    a.agentEnd({ success: false, error: "provider 500" }, ctx);
    a.promptBuild({ prompt: "x" }, { ...ctx, runId: "r3" });
    a.runStopped({ sessions: [{ sessionKey: K }] });
    a.agentEnd({ success: false, error: "x" }, ctx);
    a.runStopped({ sessions: [{ sessionKey: K }] }); // after agent_end
    expect(states()).toEqual([
      "idle",
      "running",
      "idle",
      "running",
      "error:provider 500",
      "running",
      "idle:stopped by you",
      "idle:stopped by you",
    ]);
    expect(
      out.filter((m) => (m.attrs as Json)?.turn_ended === true).length,
    ).toBe(3);
    expect(inbox.filter((x) => x.startsWith("+")).length).toBe(4);
    expect(out.find((m) => m.state === "error")?.level).toBe("error");
  });
  test("a provider error arrives as an assistant message with stopReason error", () => {
    const { a, states } = setup();
    a.promptBuild({ prompt: "x" }, ctx);
    a.agentEnd(
      {
        success: true,
        messages: [
          { role: "user" },
          {
            role: "assistant",
            stopReason: "error",
            errorMessage: "LLM request rejected | 400",
          },
        ],
      },
      ctx,
    );
    a.promptBuild({ prompt: "x" }, { ...ctx, runId: "r2" });
    a.agentEnd(
      {
        success: true,
        messages: [{ role: "assistant", stopReason: "aborted" }],
      },
      ctx,
    );
    a.promptBuild({ prompt: "x" }, { ...ctx, runId: "r3" });
    a.agentEnd(
      {
        success: true,
        messages: [
          { role: "assistant", stopReason: "error" },
          { role: "user" },
        ],
      },
      ctx,
    ); // an old error: not this turn
    expect(states()).toEqual([
      "idle",
      "running",
      "error:LLM request rejected | 400",
      "running",
      "idle:aborted",
      "running",
      "idle",
    ]); // no run_stopped: not "stopped by you"
  });
  test("a known session seen first after a restart is not re-titled", () => {
    const { a, out } = setup();
    a.promptBuild(
      {
        prompt: "later prompt",
        messages: [{ role: "user" }, { role: "assistant" }],
      },
      ctx,
    );
    expect(out.some((m) => m.title)).toBe(false);
    a.promptBuild(
      { prompt: "first", messages: [{ role: "user" }] },
      { ...ctx, sessionKey: "agent:main:dashboard:n", runId: "q" },
    );
    expect(out.find((m) => m.title)?.title).toBe("first");
  });
  test("with title memory, a session first seen after a restart is named by its next prompt, once", () => {
    const titles = new MemoryKeys();
    const { a, out } = setup({ titles });
    const later = {
      prompt: "Check the iOS build\nmore",
      messages: [{ role: "user" }, { role: "assistant" }],
    };
    a.promptBuild(later, ctx);
    expect(out.filter((m) => m.title).map((m) => m.title)).toEqual([
      "Check the iOS build",
    ]);
    expect(titles.has(K)).toBe(true);
    a.promptBuild({ ...later, prompt: "another" }, { ...ctx, runId: "r2" });
    expect(out.filter((m) => m.title).length).toBe(1);
    // the next gateway process remembers it: no rename
    const b = setup({ titles });
    b.a.promptBuild({ ...later, prompt: "third" }, ctx);
    expect(b.out.some((m) => m.title)).toBe(false);
  });
  test("title memory: describe --title and subagent labels count as titles; /new forgets", () => {
    const titles = new MemoryKeys();
    const { a, out } = setup({ titles });
    const D = "agent:main:dashboard:d1";
    const dctx = { ...ctx, sessionKey: D, runId: "d" };
    a.toolCall(
      {
        toolName: "exec",
        params: {
          command: 'claudash relay describe --title "Fix login" --goal "g"',
        },
      },
      dctx,
    );
    expect(titles.has(D)).toBe(true);
    a.subagentSpawned(
      {
        childSessionKey: "agent:main:subagent:s1",
        agentId: "main",
        label: "research X",
        mode: "run",
      },
      { requesterSessionKey: D },
    );
    expect(titles.has("agent:main:subagent:s1")).toBe(true);
    // a fresh process sees D mid-life: describe named it, the prompt doesn't override
    const b = setup({ titles });
    b.a.promptBuild(
      { prompt: "later", messages: [{ role: "assistant" }] },
      dctx,
    );
    expect(b.out.some((m) => m.title)).toBe(false);
    // /new under the key: a new session, named again
    a.promptBuild({ prompt: "old topic" }, { ...ctx, sessionId: "s1" });
    expect(titles.has(K)).toBe(true);
    a.agentEnd({ success: true }, ctx);
    out.length = 0;
    a.sessionStart({ sessionId: "s2", sessionKey: K }, ctx);
    expect(titles.has(K)).toBe(false);
    a.promptBuild({ prompt: "new topic" }, { ...ctx, runId: "n1" });
    expect(
      out
        .filter((m) => m.run === "openclaw/main/main" && m.title)
        .map((m) => m.title),
    ).toEqual(["new topic"]);
  });
  test("plugin approvals published on the asking plugin's stream", () => {
    const { a, states } = setup();
    a.promptBuild({ prompt: "x" }, ctx);
    a.agentEvent({
      stream: "enclave-exec",
      runId: "r1",
      data: {
        phase: "approval-requested",
        toolCallId: "t1",
        command: "ssh localhost",
      },
    });
    a.agentEvent({
      stream: "enclave-exec",
      runId: "r1",
      data: {
        phase: "approval-resolved",
        toolCallId: "t1",
        decision: "allow-once",
      },
    });
    a.agentEvent({
      stream: "enclave-exec",
      runId: "r1",
      data: { phase: "something-else", toolCallId: "t2" },
    });
    expect(states()).toEqual([
      "idle",
      "running",
      "needs_input:approve: ssh localhost",
      "running",
    ]);
  });
  test("an approval still pending at turn end keeps needs_input", () => {
    const { a, states } = setup();
    a.promptBuild({ prompt: "x" }, ctx);
    a.agentEvent({
      stream: "approval",
      sessionKey: K,
      data: {
        phase: "requested",
        status: "pending",
        approvalId: "q",
        title: "Command approval requested",
      },
    });
    a.agentEnd({ success: true }, ctx);
    a.agentEvent({
      stream: "approval",
      sessionKey: K,
      data: { phase: "resolved", approvalId: "q" },
    });
    expect(states().slice(-3)).toEqual([
      "needs_input:approve: Command approval requested",
      "needs_input:approve: Command approval requested",
      "idle",
    ]);
  });
  test("lazy creation: any hook for an unknown key creates the run first", () => {
    const { a, states } = setup();
    a.agentEnd({ success: true }, { sessionKey: "agent:main:dashboard:u1" });
    expect(states()).toEqual(["idle", "idle"]);
    expect(a.sessions.has("agent:main:dashboard:u1")).toBe(true);
  });
  test("a chat nobody has typed into has no run: session_start alone reports nothing", () => {
    const { a, out, inbox, states } = setup();
    a.sessionStart({ sessionId: "s1", sessionKey: K }, ctx);
    a.sessionEnd({ sessionKey: K, reason: "reset" }, ctx);
    a.sessionStart({ sessionId: "s2", sessionKey: K }, ctx);
    expect([out, inbox]).toEqual([[], []]);
    a.promptBuild({ prompt: "first" }, { ...ctx, sessionId: "s2" });
    expect(states()).toEqual(["idle", "running"]);
  });
  test("a new sessionId under the key resets title and goal", () => {
    const { a, out } = setup();
    a.promptBuild({ prompt: "first" }, { ...ctx, sessionId: "s1" });
    a.sessions.get(K)!.goalSet = true;
    a.agentEnd({ success: true }, ctx);
    a.sessionStart({ sessionId: "s1", sessionKey: K }, {}); // same: nothing
    const n = out.length;
    a.sessionStart({ sessionId: "s2", sessionKey: K }, {});
    expect(out.length).toBe(n + 2);
    expect(a.sessions.get(K)).toMatchObject({
      titled: false,
      goalSet: false,
      sessionId: "s2",
    });
  });
  test("session_end: only deleted is done", () => {
    const { a, states, inbox } = setup();
    a.promptBuild({ prompt: "x" }, ctx);
    a.agentEnd({ success: true }, ctx);
    for (const r of [
      "new",
      "reset",
      "idle",
      "daily",
      "compaction",
      "shutdown",
      "restart",
    ])
      a.sessionEnd({ reason: r }, ctx);
    expect(states().at(-1)).toBe("idle");
    a.sessionEnd({ reason: "deleted" }, ctx);
    expect(states().at(-1)).toBe("done");
    expect(inbox.at(-1)).toBe("-openclaw/main/main");
    expect(a.sessions.has(K)).toBe(false);
  });
  test("cron sessions are never reported: runs, trigger checks, and no owner for what they start", () => {
    const { a, out, inbox } = setup();
    // a trigger script: tool calls with no turn around them
    const t = { sessionKey: "agent:main:cron:mail:trigger", agentId: "main" };
    expect(
      a.toolCall({ toolName: "exec", params: { command: "ls" } }, t),
    ).toBeUndefined();
    // a run
    const c = {
      sessionKey: "agent:main:cron:nightly:run:r7",
      agentId: "main",
      runId: "c1",
      trigger: "cron",
      jobId: "nightly",
    };
    expect(a.promptBuild({ prompt: "Summarise the night" }, c)).toEqual({
      appendSystemContext: CRON_LINE,
    });
    expect(
      a.toolCall({ toolName: "write", params: { path: "x" } }, c),
    ).toBeUndefined(); // no goal gate either
    expect(a.execEnv({}, c).CLAUDASH_OWNER).toBe(""); // a job it starts is its own top-level run
    a.agentEnd({ success: false, error: "boom" }, c);
    a.sessionEnd({ reason: "deleted" }, c);
    expect([out, inbox, a.sessions.size]).toEqual([[], [], 0]);
    // its subagents are real work: reported, without an owner
    a.subagentSpawned(
      {
        childSessionKey: "agent:main:subagent:n1",
        agentId: "main",
        label: "dig",
        mode: "run",
      },
      { requesterSessionKey: c.sessionKey },
    );
    expect(out[0]).toMatchObject({
      run: "openclaw/main/subagent:n1",
      title: "dig",
    });
    expect(out.every((m) => m.owner === undefined)).toBe(true);
    a.agentEnd({ success: true }, { sessionKey: "agent:main:subagent:n1" });
    expect(out.at(-1)).toMatchObject({ state: "done" });
  });
  test("model and effort: reported only on change", () => {
    const { a, out } = setup();
    a.promptBuild({ prompt: "x" }, ctx);
    const n = out.length;
    a.modelSeen({ sessionKey: K, model: "qwen" }, {});
    expect(out.length).toBe(n);
    a.modelSeen({ model: "qwen", reasoningEffort: "high" }, { sessionKey: K });
    a.modelSeen({ model: "qwen", reasoningEffort: "high" }, { sessionKey: K });
    a.modelSeen({ sessionKey: K, model: "claude-sonnet" }, {});
    a.modelSeen(
      { model: "claude-sonnet", reasoningEffort: "off" },
      { sessionKey: K },
    );
    expect(out.slice(n).map((m) => m.attrs)).toEqual([
      { agent: "qwen", effort: "high" },
      { agent: "claude-sonnet", effort: "high" },
      { agent: "claude-sonnet", effort: null },
    ]);
    a.modelSeen({ sessionKey: "agent:main:unknown", model: "z" }, {});
    expect(a.sessions.has("agent:main:unknown")).toBe(false);
  });
  test("subagents: owned by the parent, done/error on end, either hook order", () => {
    const { a, out } = setup();
    a.promptBuild({ prompt: "x" }, ctx);
    a.subagentSpawned(
      {
        childSessionKey: "agent:main:subagent:c1",
        agentId: "main",
        label: "research X",
        mode: "run",
      },
      { requesterSessionKey: K },
    );
    const child = out.filter((m) => m.run === "openclaw/main/subagent:c1");
    expect(child[0]).toMatchObject({
      owner: "openclaw/main/main",
      title: "research X",
      attrs: { surface: "subagent" },
    });
    a.subagentEnded({
      targetSessionKey: "agent:main:subagent:c1",
      outcome: "error",
      error: "boom",
    });
    expect(out.at(-1)).toMatchObject({
      run: "openclaw/main/subagent:c1",
      state: "error",
      reason: "boom",
      owner: "openclaw/main/main",
    });
    // child hook first, spawn second
    a.promptBuild(
      { prompt: "child task" },
      { sessionKey: "agent:main:subagent:c2", runId: "x2" },
    );
    a.subagentSpawned(
      { childSessionKey: "agent:main:subagent:c2", mode: "session" },
      { requesterSessionKey: K },
    );
    expect(a.sessions.get("agent:main:subagent:c2")).toMatchObject({
      owner: "openclaw/main/main",
      oneShot: false,
    });
  });
  test("exec env: CLAUDASH_OWNER per session, leaked ids blanked", () => {
    const { a } = setup({ inheritedOwner: "relay/gw" });
    expect(a.execEnv({ sessionKey: K }, {})).toEqual({
      CLAUDASH_OWNER: "openclaw/main/main",
      CLAUDE_CODE_SESSION_ID: "",
      PI_SESSION_ID: "",
      CLAUDECODE: "",
    });
    expect(a.execEnv({}, { sessionKey: "agent:b:main" }).CLAUDASH_OWNER).toBe(
      "openclaw/b/main",
    );
    expect(a.execEnv({}, {}).CLAUDASH_OWNER).toBe("relay/gw");
    expect(a.sessions.get(K)?.owner).toBe("relay/gw");
  });
  test("internal sessions (memory flush, dreaming) are ignored; memory/manual triggers skip the gate", () => {
    const { a, out } = setup();
    const ik = "agent:main:internal-session-effects:run_1-0123456789abcdef";
    expect(
      a.promptBuild(
        { prompt: "flush" },
        { sessionKey: ik, runId: "m1", trigger: "memory" },
      ),
    ).toBeUndefined();
    expect(
      a.toolCall(
        { toolName: "write", params: { path: "memory/x.md" } },
        { sessionKey: ik, trigger: "memory" },
      ),
    ).toBeUndefined();
    a.agentEnd({ success: true }, { sessionKey: ik });
    a.promptBuild(
      { prompt: "x" },
      { sessionKey: "agent:main:dreaming-narrative-abc", runId: "d1" },
    );
    expect(out.length).toBe(0);
    expect(a.sessions.size).toBe(0);
    expect(a.target(ik)).toBeUndefined();
    expect(
      a.toolCall(
        { toolName: "write", params: { path: "m.md" } },
        { ...ctx, trigger: "memory" },
      ),
    ).toBeUndefined();
    expect(
      a.toolCall(
        { toolName: "exec", params: { command: "ls" } },
        { ...ctx, trigger: "manual" },
      ),
    ).toBeUndefined();
  });
  test("compaction keeps title, goal and turn; /new still resets", () => {
    const { a, out, states } = setup();
    a.promptBuild({ prompt: "first" }, { ...ctx, sessionId: "s1" });
    a.toolCall(
      {
        toolName: "exec",
        params: { command: "claudash relay describe --title t --goal g" },
      },
      ctx,
    );
    a.sessionEnd(
      { sessionKey: K, reason: "compaction", nextSessionId: "s2" },
      {},
    );
    const n = out.length;
    a.sessionStart({ sessionId: "s2", sessionKey: K }, {});
    expect(out.length).toBe(n); // nothing posted mid-turn
    expect(a.sessions.get(K)).toMatchObject({
      sessionId: "s2",
      titled: true,
      goalSet: true,
      active: true,
    });
    // compaction without a next id, then the turn ends and a new id arrives
    a.sessionEnd({ sessionKey: K, reason: "compaction" }, {});
    a.agentEnd({ success: true }, ctx);
    a.sessionStart({ sessionId: "s3", sessionKey: K }, {});
    expect(a.sessions.get(K)).toMatchObject({ sessionId: "s3", goalSet: true });
    // a real /new resets
    a.sessionStart({ sessionId: "s4", sessionKey: K }, {});
    expect(a.sessions.get(K)).toMatchObject({
      sessionId: "s4",
      goalSet: false,
      titled: false,
    });
    expect(states().at(-1)).toBe("idle");
  });
  test("a subagent gets no owner until subagent_spawned names the parent", () => {
    const { a, out } = setup({ inheritedOwner: "relay/gw" });
    a.promptBuild(
      { prompt: "child" },
      { sessionKey: "agent:main:subagent:c9", runId: "z" },
    );
    expect(
      out
        .filter((m) => m.run === "openclaw/main/subagent:c9")
        .every((m) => m.owner === undefined),
    ).toBe(true);
    a.subagentSpawned(
      { childSessionKey: "agent:main:subagent:c9", mode: "run" },
      { requesterSessionKey: K },
    );
    expect(out.at(-1)).toMatchObject({
      run: "openclaw/main/subagent:c9",
      owner: "openclaw/main/main",
    });
    // other sessions still take the gateway's owner
    expect(out.find((m) => m.run === "openclaw/main/main")?.owner).toBe(
      "relay/gw",
    );
  });
  test("idle sessions are dropped after the TTL, kept while active or waiting, and come back lazily", () => {
    let now = 0;
    const { a, out, inbox } = setup({ now: () => now, idleTtlMs: 1000 });
    a.promptBuild({ prompt: "x" }, ctx);
    a.agentEnd({ success: true }, ctx);
    a.promptBuild(
      { prompt: "y" },
      { ...ctx, sessionKey: "agent:main:dashboard:busy", runId: "b" },
    ); // active
    a.promptBuild(
      { prompt: "z" },
      { ...ctx, sessionKey: "agent:main:dashboard:wait", runId: "w" },
    );
    a.agentEvent({
      stream: "lifecycle",
      sessionKey: "agent:main:dashboard:wait",
      data: { phase: "waiting-approval", approvalId: "q" },
    });
    a.agentEnd({ success: true }, { sessionKey: "agent:main:dashboard:wait" });
    now = 5000;
    expect(a.sweep()).toBe(1);
    expect([...a.sessions.keys()].sort()).toEqual([
      "agent:main:dashboard:busy",
      "agent:main:dashboard:wait",
    ]);
    expect(inbox.some((x) => x.startsWith("-"))).toBe(false); // the inbox stays registered
    const n = out.length;
    a.promptBuild(
      { prompt: "back", messages: [{ role: "assistant" }] },
      { ...ctx, runId: "r9" },
    );
    expect(
      out
        .slice(n)
        .map((m) => m.state)
        .filter(Boolean),
    ).toEqual(["idle", "running"]);
    expect(out.slice(n).some((m) => m.title)).toBe(false);
  });
  test("deleted sessions we hold no state for only forget their inbox; failed subagents are reported", () => {
    const { a, out, inbox } = setup();
    a.sessionEnd(
      { sessionKey: "agent:main:dashboard:old", reason: "deleted" },
      {},
    );
    a.subagentEnded({
      targetSessionKey: "agent:main:subagent:gone",
      outcome: "timeout",
    });
    a.sessionEnd(
      { sessionKey: "agent:main:dashboard:old2", reason: "idle" },
      {},
    ); // not deleted: nothing
    // a deleted session: only the inbox goes (its run may be done or an error already); a failed subagent is reported
    expect(out).toEqual([
      expect.objectContaining({
        run: "openclaw/main/subagent:gone",
        kind: "state",
        state: "error",
        reason: "timed out",
      }),
    ]);
    expect(inbox).toEqual([
      "-openclaw/main/dashboard:old",
      "-openclaw/main/subagent:gone",
    ]);
  });
  test("a repeated session_end for a deleted session ends it once", () => {
    const { a, states, inbox } = setup();
    a.promptBuild({ prompt: "x", messages: [] }, ctx);
    a.agentEnd({ success: true }, ctx);
    a.sessionEnd({ sessionKey: K, reason: "deleted" }, ctx);
    a.sessionEnd({ sessionKey: K, reason: "deleted" }, ctx);
    expect(states().filter((x) => x === "done")).toHaveLength(1);
    expect(inbox.filter((x) => x.startsWith("-"))).toHaveLength(1);
    // the key can be used again afterwards
    a.promptBuild({ prompt: "again", messages: [] }, { ...ctx, runId: "r2" });
    a.sessionEnd({ sessionKey: K, reason: "deleted" }, ctx);
    expect(states().filter((x) => x === "done")).toHaveLength(2);
  });
  test("a subagent timeout is an error, not 'done, stopped by you'", () => {
    const { a, states, out } = setup();
    a.subagentSpawned(
      { childSessionKey: "agent:main:subagent:t1", mode: "run" },
      { requesterSessionKey: K },
    );
    const c = { sessionKey: "agent:main:subagent:t1", runId: "t" };
    a.promptBuild({ prompt: "work" }, c);
    a.agentEnd(
      {
        success: false,
        error: "aborted",
        messages: [{ role: "assistant", stopReason: "aborted" }],
      },
      c,
    );
    expect(out.at(-1)).toMatchObject({
      run: "openclaw/main/subagent:t1",
      state: "done",
    });
    expect(out.at(-1)?.reason).toBeUndefined();
    a.subagentEnded({
      targetSessionKey: "agent:main:subagent:t1",
      outcome: "timeout",
    });
    expect(out.at(-1)).toMatchObject({
      run: "openclaw/main/subagent:t1",
      state: "error",
      reason: "timed out",
      owner: "openclaw/main/main",
    });
    // a subagent the user stopped
    a.subagentSpawned(
      { childSessionKey: "agent:main:subagent:t2", mode: "run" },
      { requesterSessionKey: K },
    );
    const c2 = { sessionKey: "agent:main:subagent:t2", runId: "t2" };
    a.promptBuild({ prompt: "work" }, c2);
    a.runStopped({ sessions: [{ sessionKey: "agent:main:subagent:t2" }] });
    a.agentEnd({ success: false, error: "aborted" }, c2);
    a.subagentEnded({
      targetSessionKey: "agent:main:subagent:t2",
      outcome: "killed",
    });
    expect(
      out
        .filter(
          (m) => m.run === "openclaw/main/subagent:t2" && m.kind === "state",
        )
        .map((m) => m.reason ?? m.state)
        .slice(-1),
    ).toEqual(["stopped by you"]);
    expect(states().length).toBeGreaterThan(0);
  });
  test("nudge targets", () => {
    const { a } = setup();
    expect(a.target("agent:main:main")).toEqual({
      agentId: "main",
      sessionKey: "agent:main:main",
    });
    expect(a.target("nonsense")).toBeUndefined();
  });
});

describe("inbox", () => {
  test("token, path, body; delivers to the decoded key", async () => {
    const got: string[] = [];
    const ib = startInbox(
      "tok",
      async (k, t) => {
        got.push(`${k}|${t}`);
        return k !== "agent:main:fail";
      },
      (k) => k.startsWith("agent:"),
      0,
    );
    const url = await ib.urlFor("agent:main:dashboard:a b");
    expect(url).toMatch(
      /^http:\/\/127\.0\.0\.1:\d+\/nudge\/agent%3Amain%3Adashboard%3Aa%20b$/,
    );
    const post = (u: string, body: string, token = "tok") =>
      fetch(u, {
        method: "POST",
        headers: { authorization: `Bearer ${token}` },
        body,
      }).then((r) => r.status);
    expect(await post(url, JSON.stringify({ text: "hi" }))).toBe(204);
    expect(got).toEqual(["agent:main:dashboard:a b|hi"]);
    expect(await post(url, JSON.stringify({ text: "hi" }), "bad")).toBe(403);
    expect(await post(url, "not json")).toBe(400);
    expect(
      await post(
        url.replace(/nudge\/.*/, "nudge/zzz"),
        JSON.stringify({ text: "x" }),
      ),
    ).toBe(404);
    expect(
      await post(
        await ib.urlFor("agent:main:fail"),
        JSON.stringify({ text: "x" }),
      ),
    ).toBe(503);
    await ib.close();
  });
});

const freePort = (): number => {
  const s = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    fetch: () => new Response(""),
  });
  const p = s.port as number;
  void s.stop(true);
  return p;
};

// A whole plugin instance against a fake daemon and a fake OpenClaw api.
function boot(
  stateDir: string,
  port: number,
  extra: Record<string, unknown> = {},
  start = true,
) {
  const posts: Array<{ path: string; body: Record<string, unknown> }> = [];
  const daemon = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    async fetch(req) {
      const text = await req.text();
      const path = new URL(req.url).pathname;
      for (const l of path === "/ingest"
        ? text.split("\n").filter(Boolean)
        : [text])
        posts.push({ path, body: JSON.parse(l) });
      return path === "/ingest"
        ? Response.json({})
        : new Response(null, { status: 204 });
    },
  });
  const hooks: Record<
    string,
    (e: Record<string, unknown>, c: Record<string, unknown>) => unknown
  > = {};
  const events: Array<{ text: string; opts: unknown }> = [];
  const api = {
    registrationMode: "full",
    pluginConfig: {
      ingestUrl: `http://127.0.0.1:${daemon.port}/ingest`,
      inboxPort: port,
      ...extra,
    },
    runtime: {
      state: { resolveStateDir: () => stateDir },
      system: {
        enqueueSessionEvent: (text: string, opts: unknown) => (
          events.push({ text, opts }),
          { accepted: Promise.resolve({ ok: true }) }
        ),
      },
    },
    session: { workflow: { steerActiveRun: async () => ({ steered: false }) } },
    logger: { info() {}, warn(_m: string) {} },
    agent: { events: { registerAgentEventSubscription() {} } },
    on: (
      n: string,
      h: (e: Record<string, unknown>, c: Record<string, unknown>) => unknown,
    ) => {
      hooks[n] = h;
    },
  };
  registerFake(api);
  if (start) hooks.gateway_start?.({}, {});
  const registrations = () =>
    posts
      .filter((p) => p.path === "/inbox")
      .map(
        (p) =>
          p.body as {
            run: string;
            address: { url: string; token: string } | null;
          },
      );
  return {
    api,
    hooks,
    events,
    posts,
    registrations,
    stop: async () => {
      await hooks.gateway_stop?.({}, {});
      await daemon.stop(true);
    },
  };
}
const settle = () => new Promise((r) => setTimeout(r, 150));

describe("review item 3: nudges survive a gateway restart", () => {
  test("the token is persisted under <stateDir>/claudash and reused", () => {
    const dir = mkdtempSync(join(tmpdir(), "claudash-tok-"));
    try {
      const t = loadToken(dir);
      expect(t).toMatch(/^[0-9a-f]{48}$/);
      expect(
        readFileSync(join(dir, "claudash", "inbox-token"), "utf8").trim(),
      ).toBe(t);
      expect(loadToken(dir)).toBe(t);
      expect(loadToken(undefined)).not.toBe(t); // no state dir: random, nothing written
      expect(
        loadToken(join(dir, "claudash", "inbox-token", "not-a-dir")),
      ).toMatch(/^[0-9a-f]{48}$/); // unwritable: still a token
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
  test("a corrupt token file is replaced", async () => {
    const dir = mkdtempSync(join(tmpdir(), "claudash-tok-"));
    try {
      await Bun.write(join(dir, "claudash", "inbox-token"), "short\n");
      const t = loadToken(dir);
      expect(t).toMatch(/^[0-9a-f]{48}$/);
      expect(loadToken(dir)).toBe(t);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
  test("the inbox takes the configured port, and a random one when it is taken", async () => {
    const port = freePort();
    const a = startInbox(
      "t",
      async () => true,
      () => true,
      port,
    );
    expect(await a.urlFor("agent:main:x")).toStartWith(
      `http://127.0.0.1:${port}/nudge/`,
    );
    const b = startInbox(
      "t",
      async () => true,
      () => true,
      port,
    ); // EADDRINUSE
    const url = await b.urlFor("agent:main:x");
    expect(url).toStartWith("http://127.0.0.1:");
    expect(url).not.toContain(`:${port}/`);
    expect(
      await fetch(url, {
        method: "POST",
        headers: { authorization: "Bearer t" },
        body: '{"text":"hi"}',
      }).then((r) => r.status),
    ).toBe(204);
    await a.close();
    await b.close();
    expect(DEFAULT_PORT).toBe(18769);
  });

  test("after a restart the same address (port and token) takes a nudge for a session it has not seen yet", async () => {
    const dir = mkdtempSync(join(tmpdir(), "claudash-restart-"));
    const port = freePort();
    try {
      const first = boot(dir, port);
      first.hooks.before_prompt_build(
        { prompt: "hi", messages: [] },
        {
          sessionKey: "agent:main:main",
          agentId: "main",
          runId: "r1",
          trigger: "user",
        },
      );
      await settle();
      const reg = first
        .registrations()
        .filter((r) => r.address)
        .at(-1);
      expect(reg?.address?.url).toBe(
        `http://127.0.0.1:${port}/nudge/agent%3Amain%3Amain`,
      );
      await first.stop();
      // the gateway stopping must not have unregistered anything
      expect(first.registrations().some((r) => r.address === null)).toBe(false);

      const t0 = Date.now();
      const second = boot(dir, port); // same state dir: same token; same port
      const r = await fetch(reg?.address?.url as string, {
        method: "POST",
        headers: { authorization: `Bearer ${reg?.address?.token}` },
        body: JSON.stringify({ text: "job x went silent" }),
      });
      expect(r.status).toBe(204);
      expect(Date.now() - t0).toBeLessThan(2000); // far inside the daemon's 5 s budget
      expect(second.events).toEqual([
        {
          text: "job x went silent",
          opts: { agentId: "main", sessionKey: "agent:main:main" },
        },
      ]);
      // and a wrong token is still refused
      expect(
        await fetch(reg?.address?.url as string, {
          method: "POST",
          headers: { authorization: "Bearer nope" },
          body: "{}",
        }).then((x) => x.status),
      ).toBe(403);
      // the session's next hook registers the very same address: the daemon keeps it untouched
      second.hooks.before_prompt_build(
        { prompt: "hi", messages: [] },
        {
          sessionKey: "agent:main:main",
          agentId: "main",
          runId: "r2",
          trigger: "user",
        },
      );
      await settle();
      expect(second.registrations().at(-1)).toEqual(reg!);
      await second.stop();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
  test("a nudge just after a gateway start waits for the agent database (Retry the request shortly) instead of failing", async () => {
    const dir = mkdtempSync(join(tmpdir(), "claudash-retry-"));
    try {
      const p = boot(dir, 0);
      let n = 0;
      const rt = p.api.runtime.system;
      rt.enqueueSessionEvent = () => ({
        accepted: Promise.resolve(
          ++n < 3
            ? {
                ok: false,
                error:
                  "AgentDatabaseAdmissionError: Retry the request shortly.",
              }
            : { ok: true },
        ),
      });
      p.hooks.before_prompt_build(
        { prompt: "hi", messages: [] },
        {
          sessionKey: "agent:main:main",
          agentId: "main",
          runId: "r1",
          trigger: "user",
        },
      );
      await settle();
      const reg = p.registrations().at(-1)?.address as {
        url: string;
        token: string;
      };
      const t0 = Date.now();
      const r = await fetch(reg.url, {
        method: "POST",
        headers: { authorization: `Bearer ${reg.token}` },
        body: JSON.stringify({ text: "x" }),
      });
      expect(r.status).toBe(204);
      expect(n).toBe(3);
      expect(Date.now() - t0).toBeLessThan(3000);
      // any other refusal is final, at once
      rt.enqueueSessionEvent = () => ({
        accepted: Promise.resolve({ ok: false, error: "nope" }),
      });
      const t1 = Date.now();
      expect(
        (
          await fetch(reg.url, {
            method: "POST",
            headers: { authorization: `Bearer ${reg.token}` },
            body: JSON.stringify({ text: "x" }),
          })
        ).status,
      ).toBe(503);
      expect(Date.now() - t1).toBeLessThan(1000);
      await p.stop();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
  test("a finished run still unregisters its inbox", async () => {
    const dir = mkdtempSync(join(tmpdir(), "claudash-restart-"));
    try {
      const p = boot(dir, 0);
      const c = {
        sessionKey: "agent:main:dashboard:d1",
        agentId: "main",
        runId: "r1",
      };
      p.hooks.before_prompt_build({ prompt: "x", messages: [] }, c);
      p.hooks.session_end({ reason: "deleted" }, c);
      await settle();
      const r = p.registrations();
      // the register was still waiting when the run ended: only the final word goes out
      expect(r.map((x) => x.address === null)).toEqual([true]);
      await p.stop();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("review item 5: the sweep is wired", () => {
  test("an unref'd 10-minute interval runs Adapter.sweep and is cleared on gateway_stop", async () => {
    const dir = mkdtempSync(join(tmpdir(), "claudash-sweep-"));
    const realSet = globalThis.setInterval;
    const realClear = globalThis.clearInterval;
    const set: Array<{
      ms: number;
      unref: boolean;
      fn: () => void;
      cleared: boolean;
    }> = [];
    (
      globalThis as unknown as {
        setInterval: (fn: () => void, ms: number) => unknown;
      }
    ).setInterval = (fn: () => void, ms: number) => {
      const t = { ms, unref: false, fn, cleared: false };
      set.push(t);
      return Object.assign(t, {
        unref() {
          t.unref = true;
          return t;
        },
      });
    };
    (
      globalThis as unknown as {
        clearInterval: (t?: { cleared: boolean }) => void;
      }
    ).clearInterval = (t?: { cleared: boolean }) => {
      if (t) t.cleared = true;
    };
    try {
      const p = boot(dir, 0);
      const mine = set.filter((t) => t.ms === 600_000);
      expect(mine).toHaveLength(1);
      expect(mine[0].unref).toBe(true);
      expect(() => mine[0].fn()).not.toThrow();
      await p.stop();
      expect(mine[0].cleared).toBe(true);
    } finally {
      globalThis.setInterval = realSet;
      globalThis.clearInterval = realClear;
      rmSync(dir, { recursive: true, force: true });
    }
  });
  test("register alone opens nothing; the listener and the interval come with gateway_start, and go with gateway_stop", async () => {
    const dir = mkdtempSync(join(tmpdir(), "claudash-start-"));
    const port = freePort();
    const hooks: Record<
      string,
      (e: Record<string, unknown>, c: Record<string, unknown>) => unknown
    > = {};
    registerFake({
      registrationMode: "full",
      pluginConfig: { inboxPort: port },
      runtime: { state: { resolveStateDir: () => dir } },
      logger: {},
      agent: { events: { registerAgentEventSubscription() {} } },
      on: (
        n: string,
        h: (e: Record<string, unknown>, c: Record<string, unknown>) => unknown,
      ) => void (hooks[n] = h),
    });
    const up = () =>
      fetch(`http://127.0.0.1:${port}/nudge/x`, { method: "POST" }).then(
        () => true,
        () => false,
      );
    try {
      expect(await up()).toBe(false);
      hooks.gateway_start({}, {});
      expect(await up()).toBe(true);
      await hooks.gateway_stop({}, {});
      expect(await up()).toBe(false);
      hooks.gateway_start({}, {}); // a plugin replacement starts again
      expect(await up()).toBe(true);
    } finally {
      await hooks.gateway_stop({}, {});
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("review item 7: one run's inbox calls keep their order", () => {
  test("a slow register can't overtake the later unregister; a waiting job is replaced by the newest", async () => {
    const s = new Serial();
    const log: string[] = [];
    const slow = (name: string, ms: number) => () =>
      new Promise<void>((r) => setTimeout(() => (log.push(name), r()), ms));
    void s.run("a", slow("register", 60));
    await new Promise((r) => setTimeout(r, 10)); // the register is in flight
    void s.run("a", slow("middle", 0)); // superseded before it starts
    const last = s.run("a", slow("unregister", 0));
    const other = s.run("b", slow("b", 0)); // another run isn't held up
    await other;
    expect(log).toEqual(["b"]);
    await last;
    expect(log).toEqual(["b", "register", "unregister"]);
  });
  test("a failing job doesn't break the chain, and idle keys are forgotten", async () => {
    const s = new Serial();
    const log: string[] = [];
    await s.run("a", () => Promise.reject(new Error("boom")));
    await s.run("a", async () => void log.push("next"));
    expect(log).toEqual(["next"]);
    const peek = s as unknown as {
      tails: Map<unknown, unknown>;
      latest: Map<unknown, unknown>;
    };
    expect(peek.tails.size + peek.latest.size).toBe(0);
  });
  test("through the plugin: register then unregister reach the daemon in that order even when the daemon is slow", async () => {
    const dir = mkdtempSync(join(tmpdir(), "claudash-order-"));
    const seen: Array<boolean> = [];
    const daemon = Bun.serve({
      port: 0,
      hostname: "127.0.0.1",
      async fetch(req) {
        const path = new URL(req.url).pathname;
        if (path !== "/inbox") return Response.json({});
        const body = (await req.json()) as { address: unknown };
        if (body.address) await new Promise((r) => setTimeout(r, 120)); // registering is slow
        seen.push(body.address !== null);
        return new Response(null, { status: 204 });
      },
    });
    try {
      const hooks: Record<
        string,
        (e: Record<string, unknown>, c: Record<string, unknown>) => unknown
      > = {};
      registerFake({
        registrationMode: "full",
        pluginConfig: {
          ingestUrl: `http://127.0.0.1:${daemon.port}/ingest`,
          inboxPort: 0,
        },
        runtime: { state: { resolveStateDir: () => dir } },
        logger: {},
        agent: { events: { registerAgentEventSubscription() {} } },
        on: (
          n: string,
          h: (
            e: Record<string, unknown>,
            c: Record<string, unknown>,
          ) => unknown,
        ) => void (hooks[n] = h),
      });
      hooks.gateway_start?.({}, {});
      const c = {
        sessionKey: "agent:main:dashboard:d2",
        agentId: "main",
        runId: "r",
      };
      hooks.before_prompt_build({ prompt: "x", messages: [] }, c); // registers (slow)
      await new Promise((r) => setTimeout(r, 40)); // the daemon is busy with it
      hooks.session_end({ reason: "deleted" }, c); // the chat is deleted: unregisters
      await new Promise((r) => setTimeout(r, 500));
      expect(seen).toEqual([true, false]); // the unregister waited for the register, and is the last word
      await hooks.gateway_stop({}, {});
    } finally {
      void daemon.stop(true);
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("review item 9: projectAttrsVia doesn't cache failures or empty answers", () => {
  const answer = (
    results: Array<string | Error>,
  ): { exec: Exec; calls: () => number } => {
    let n = 0;
    return {
      calls: () => n,
      exec: (_b, _a, _o, cb) => {
        const r = results[Math.min(n++, results.length - 1)];
        if (r instanceof Error) cb(r, "");
        else cb(null, r);
      },
    };
  };
  const GOOD = "id: p1\nname: Proj\nroot: .\nlocation: local\n";
  test("an error is asked again", async () => {
    const { exec, calls } = answer([new Error("ENOENT"), GOOD]);
    const f = projectAttrsVia("claudash", exec);
    expect(await f("C:/w")).toEqual({});
    expect(await f("C:/w")).toEqual({
      project: "p1",
      project_name: "Proj",
      project_root: "C:/w",
      project_loc: "local",
    });
    expect(calls()).toBe(2);
  });
  test("an empty answer is asked again", async () => {
    const { exec, calls } = answer(["", GOOD]);
    const f = projectAttrsVia("claudash", exec);
    expect(await f("C:/w")).toEqual({});
    expect((await f("C:/w")).project).toBe("p1");
    expect(calls()).toBe(2);
  });
  test("a good answer is cached, per directory; concurrent calls share one run", async () => {
    const { exec, calls } = answer([GOOD]);
    const f = projectAttrsVia("claudash", exec);
    const [a, b] = await Promise.all([f("C:/w"), f("C:/w")]);
    expect(a).toEqual(b);
    await f("C:/w");
    expect(calls()).toBe(1);
    await f("C:/other");
    expect(calls()).toBe(2);
  });
  test("an exec that throws is asked again", async () => {
    let n = 0;
    const f = projectAttrsVia("claudash", () => {
      n++;
      throw new Error("spawn");
    });
    expect(await f("C:/w")).toEqual({});
    expect(await f("C:/w")).toEqual({});
    expect(n).toBe(2);
  });
});

describe("re-review round 2", () => {
  const K = "agent:main:main";
  const ctx = { sessionKey: K, agentId: "main", runId: "r1", trigger: "user" };
  function setup(
    extra: Partial<ConstructorParameters<typeof Adapter>[0]> = {},
  ) {
    const out: Json[] = [];
    const inbox: string[] = [];
    const a = new Adapter({
      post: (m) => out.push(...m),
      registerInbox: (run, _k, on) => inbox.push(`${on ? "+" : "-"}${run}`),
      ...extra,
    });
    const states = (run?: string) =>
      out
        .filter((m): m is StateMsg => isStateMsg(m) && (!run || m.run === run))
        .map((m) => (m.reason ? `${m.state}:${m.reason}` : m.state));
    return { a, out, inbox, states };
  }

  describe("M1/M2: an end-of-turn hook after the run finished doesn't resurrect it", () => {
    const T = "agent:main:subagent:t1";
    const TR = "openclaw/main/subagent:t1";
    test("subagent_ended(timeout) before agent_end(aborted): the run stays an error, no new idle, no inbox", () => {
      const { a, states, inbox } = setup();
      a.subagentSpawned(
        { childSessionKey: T, mode: "run" },
        { requesterSessionKey: K },
      );
      const c = { sessionKey: T, runId: "t" };
      a.promptBuild({ prompt: "work" }, c);
      a.subagentEnded({ targetSessionKey: T, outcome: "timeout" });
      a.agentEnd(
        {
          success: false,
          error: "aborted",
          messages: [{ role: "assistant", stopReason: "aborted" }],
        },
        c,
      );
      expect(states(TR)).toEqual(["idle", "running", "error:timed out"]);
      expect(inbox.filter((x) => x.endsWith(TR))).toEqual([`+${TR}`, `-${TR}`]);
    });
    test("agent_end and a second session_end after session_end(deleted)", () => {
      const { a, states, inbox } = setup();
      a.promptBuild({ prompt: "x", messages: [] }, ctx);
      a.sessionEnd({ sessionKey: K, reason: "deleted" }, ctx);
      a.agentEnd({ success: true }, ctx);
      a.sessionEnd({ sessionKey: K, reason: "deleted" }, ctx);
      expect(states()).toEqual(["idle", "running", "done"]);
      expect(inbox).toEqual(["+openclaw/main/main", "-openclaw/main/main"]);
      expect(a.sessions.size).toBe(0);
    });
    test("late approval events and exec env don't resurrect it either", () => {
      const { a, states } = setup();
      a.promptBuild({ prompt: "x", messages: [] }, ctx);
      a.sessionEnd({ sessionKey: K, reason: "deleted" }, ctx);
      a.agentEvent({
        stream: "lifecycle",
        sessionKey: K,
        data: { phase: "waiting-approval", approvalId: "q" },
      });
      expect(a.execEnv({}, ctx).CLAUDASH_OWNER).toBe("openclaw/main/main");
      expect(states()).toEqual(["idle", "running", "done"]);
      expect(a.sessions.size).toBe(0);
    });
    test("only promptBuild and toolCall start it again", () => {
      for (const start of [
        (a: Adapter) =>
          a.promptBuild(
            { prompt: "again", messages: [] },
            { ...ctx, runId: "r2" },
          ),
        (a: Adapter) => a.toolCall({ toolName: "read", params: {} }, ctx),
      ]) {
        const { a, states, inbox } = setup();
        a.promptBuild({ prompt: "x", messages: [] }, ctx);
        a.sessionEnd({ sessionKey: K, reason: "deleted" }, ctx);
        start(a);
        expect(states().slice(3, 4)).toEqual(["idle"]);
        expect(inbox.filter((x) => x.startsWith("+"))).toHaveLength(2);
        a.agentEnd({ success: true }, ctx); // and its end of turn counts again
        expect(states().at(-1)).toBe("idle");
      }
    });
  });

  describe("M3: an abort that isn't a user stop", () => {
    const aborted = [{ role: "assistant", stopReason: "aborted" }];
    test("a main session abort without run_stopped is 'aborted', a timeout an error; a user stop in either order is 'stopped by you'", () => {
      const m = setup();
      m.a.promptBuild({ prompt: "x", messages: [] }, ctx);
      m.a.agentEnd({ success: false, messages: aborted }, ctx);
      expect(m.states().at(-1)).toBe("idle:aborted");
      m.a.promptBuild({ prompt: "x", messages: [] }, { ...ctx, runId: "r2" });
      m.a.agentEnd(
        { success: false, error: "request timed out", messages: aborted },
        ctx,
      );
      expect(m.states().at(-1)).toBe("error:request timed out");
      m.a.promptBuild({ prompt: "x", messages: [] }, { ...ctx, runId: "r3" });
      m.a.agentEnd({ success: false, messages: aborted }, ctx);
      m.a.runStopped({ sessions: [{ sessionKey: K }] }); // after agent_end
      expect(m.states().at(-1)).toBe("idle:stopped by you");
    });
  });

  test("M5: session_end(deleted) for a key we hold no state for posts no state, only unregisters", () => {
    const k = "agent:main:dashboard:d9";
    const first = setup();
    first.a.promptBuild(
      { prompt: "x", messages: [] },
      { sessionKey: k, agentId: "main", runId: "c" },
    );
    first.a.agentEnd(
      { success: false, error: "boom" },
      { sessionKey: k, agentId: "main" },
    );
    expect(first.states().at(-1)).toBe("error:boom");
    const second = setup(); // gateway restarted: `finished` is gone
    second.a.sessionEnd(
      { sessionKey: k, reason: "deleted" },
      { agentId: "main" },
    );
    expect(second.out).toEqual([]);
    expect(second.inbox).toEqual(["-openclaw/main/dashboard:d9"]);
    // and a late end-of-turn hook for it afterwards doesn't bring it back
    second.a.agentEnd({ success: true }, { sessionKey: k, agentId: "main" });
    expect(second.out).toEqual([]);
  });

  test("L1: compacting without a successor is cleared by the next promptBuild, so a later /new resets", () => {
    const { a } = setup();
    a.promptBuild({ prompt: "x", messages: [] }, { ...ctx, sessionId: "s1" });
    a.toolCall(
      {
        toolName: "exec",
        params: { command: "claudash relay describe --title t --goal g" },
      },
      ctx,
    );
    a.agentEnd({ success: true }, ctx);
    a.sessionEnd({ sessionKey: K, reason: "compaction" }, ctx); // in place: no successor, no session_start
    expect(a.sessions.get(K)?.compacting).toBe(true);
    a.promptBuild(
      { prompt: "more", messages: [{ role: "assistant" }] },
      { ...ctx, runId: "r2", sessionId: "s1" },
    );
    expect(a.sessions.get(K)?.compacting).toBe(false);
    a.agentEnd({ success: true }, ctx);
    a.sessionStart({ sessionId: "s2" }, { ...ctx, sessionId: "s2" }); // /new
    expect(a.sessions.get(K)?.goalSet).toBe(false);
  });

  test("L2: a subagent with no parent info is not one-shot; with subagentMode it follows the mode", () => {
    const { a, states } = setup();
    const k = "agent:main:subagent:thread1";
    const c = { sessionKey: k, runId: "a" };
    a.promptBuild({ prompt: "x", messages: [] }, c);
    a.agentEnd({ success: true }, c);
    a.promptBuild({ prompt: "y", messages: [] }, { ...c, runId: "b" });
    expect(states("openclaw/main/subagent:thread1")).toEqual([
      "idle",
      "running",
      "idle",
      "running",
    ]); // never "done"
    const r = setup();
    r.a.subagentSpawned(
      { childSessionKey: "agent:main:subagent:one", mode: "run" },
      { requesterSessionKey: K },
    );
    r.a.promptBuild(
      { prompt: "x", messages: [] },
      { sessionKey: "agent:main:subagent:one", runId: "o" },
    );
    r.a.agentEnd({ success: true }, { sessionKey: "agent:main:subagent:one" });
    expect(r.states("openclaw/main/subagent:one").at(-1)).toBe("done");
  });

  describe("plugin level", () => {
    const post = (url: string, token: string) =>
      fetch(url, {
        method: "POST",
        headers: { authorization: `Bearer ${token}` },
        body: JSON.stringify({ text: "x" }),
      });
    const addr = (p: ReturnType<typeof boot>) =>
      p
        .registrations()
        .filter((r) => r.address)
        .at(-1)?.address as { url: string; token: string };

    test("M4: a steer that hangs is raced against 2 s; the whole answer stays under the daemon's 5 s", async () => {
      const dir = mkdtempSync(join(tmpdir(), "claudash-m4-"));
      try {
        const p = boot(dir, 0);
        p.api.session.workflow.steerActiveRun = () =>
          new Promise(() => {}) as never; // never answers
        p.hooks.before_prompt_build({ prompt: "hi", messages: [] }, ctx);
        await settle();
        const reg = addr(p);
        let t0 = Date.now();
        expect((await post(reg.url, reg.token)).status).toBe(204); // the session event takes it
        expect(Date.now() - t0).toBeGreaterThan(1800);
        expect(Date.now() - t0).toBeLessThan(3000);
        expect(p.events).toHaveLength(1);
        // steer hangs and the session event never answers either: one deadline, not 2 s + 4 s
        p.api.runtime.system.enqueueSessionEvent = () => ({
          accepted: new Promise(() => {}),
        });
        t0 = Date.now();
        const r = await post(reg.url, reg.token);
        expect(r.status).toBe(204); // accepted-by-timeout, as before
        expect(Date.now() - t0).toBeLessThan(4600);
        // a steer that answers in time still wins
        p.api.session.workflow.steerActiveRun = (async () => ({
          steered: true,
        })) as never;
        t0 = Date.now();
        expect((await post(reg.url, reg.token)).status).toBe(204);
        expect(Date.now() - t0).toBeLessThan(500);
        await p.stop();
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    }, 20_000);

    test("L3: no listener and no registration before gateway_start; unregisters still go out while stopping", async () => {
      const dir = mkdtempSync(join(tmpdir(), "claudash-l3-"));
      const port = freePort();
      try {
        const p = boot(dir, port, {}, false);
        const up = () =>
          fetch(`http://127.0.0.1:${port}/nudge/x`, { method: "POST" }).then(
            () => true,
            () => false,
          );
        p.hooks.before_prompt_build({ prompt: "hi", messages: [] }, ctx);
        await settle();
        expect(await up()).toBe(false);
        expect(p.registrations()).toEqual([]);
        p.hooks.gateway_start({}, {});
        p.hooks.agent_end({ success: true, messages: [] }, ctx);
        await settle();
        expect(p.registrations().at(-1)?.address).toBeTruthy();
        await p.hooks.gateway_stop({}, {});
        const n = p.registrations().length;
        p.hooks.session_end({ reason: "deleted", sessionKey: K }, ctx); // deleted while the gateway stops
        await settle();
        expect(p.registrations().length).toBe(n + 1);
        expect(p.registrations().at(-1)?.address).toBeNull();
        // a plain re-registration is still held back while stopped
        p.hooks.before_prompt_build(
          { prompt: "hi", messages: [] },
          { ...ctx, runId: "r2" },
        );
        await settle();
        expect(p.registrations().length).toBe(n + 1);
        await p.stop();
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    });

    test("L4: the token file: exactly 48 hex, tmp + link, no temp files left, a partial file is replaced", () => {
      const dir = mkdtempSync(join(tmpdir(), "claudash-l4-"));
      try {
        const file = join(dir, "claudash", "inbox-token");
        const t = loadToken(dir);
        expect(readdirSync(join(dir, "claudash"))).toEqual(["inbox-token"]);
        expect(loadToken(dir)).toBe(t);
        // a half-written file (32..47 chars) is not a token
        writeFileSync(file, `${t.slice(0, 40)}\n`);
        const t2 = loadToken(dir);
        expect(t2).toMatch(/^[0-9a-f]{48}$/);
        expect(t2).not.toBe(t);
        expect(readFileSync(file, "utf8").trim()).toBe(t2);
        // two starts racing on an empty dir end up with the same token
        const d2 = mkdtempSync(join(tmpdir(), "claudash-l4-"));
        try {
          const [x, y] = [loadToken(d2), loadToken(d2)];
          expect(x).toBe(y);
          expect(readdirSync(join(d2, "claudash"))).toEqual(["inbox-token"]);
        } finally {
          rmSync(d2, { recursive: true, force: true });
        }
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    });
    test("L4: a registration that isn't 'full' doesn't touch the token file", () => {
      const dir = mkdtempSync(join(tmpdir(), "claudash-l4b-"));
      try {
        registerFake({
          registrationMode: "cli-metadata",
          pluginConfig: {},
          runtime: { state: { resolveStateDir: () => dir } },
          logger: {},
          agent: { events: { registerAgentEventSubscription() {} } },
          on() {},
        });
        expect(existsSync(join(dir, "claudash"))).toBe(false);
        registerFake({
          registrationMode: "full",
          pluginConfig: {},
          runtime: { state: { resolveStateDir: () => dir } },
          logger: {},
          agent: { events: { registerAgentEventSubscription() {} } },
          on() {},
        });
        expect(existsSync(join(dir, "claudash", "inbox-token"))).toBe(true);
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    });

    test("L6: a taken fixed port is tried again briefly (a replaced plugin's listener closing) before a random one", async () => {
      const port = freePort();
      const old = startInbox(
        "t",
        async () => true,
        () => true,
        port,
      );
      await old.urlFor("k");
      const next = startInbox(
        "t",
        async () => true,
        () => true,
        port,
        { times: 6, ms: 100 },
      );
      setTimeout(() => void old.close(), 250);
      expect(await next.urlFor("k")).toStartWith(`http://127.0.0.1:${port}/`);
      await next.close();
      // still taken after the retries: a random port
      const hold = startInbox(
        "t",
        async () => true,
        () => true,
        port,
      );
      await hold.urlFor("k");
      const other = startInbox(
        "t",
        async () => true,
        () => true,
        port,
        { times: 1, ms: 10 },
      );
      const url = await other.urlFor("k");
      expect(url).not.toContain(`:${port}/`);
      await other.close();
      await hold.close();
    });

    test("L7: a listen that fails for good is logged once, and the next registration tries again", async () => {
      const dir = mkdtempSync(join(tmpdir(), "claudash-l7-"));
      // Captured to restore the prototype after the test double.
      // eslint-disable-next-line typescript/unbound-method
      const realListen = http.Server.prototype.listen;
      let fail = true;
      (
        http.Server.prototype as unknown as {
          listen: (this: http.Server, ...args: unknown[]) => http.Server;
        }
      ).listen = function (this: http.Server, ...args: unknown[]) {
        if (!fail)
          return (realListen as (...a: unknown[]) => http.Server).apply(
            this,
            args,
          );
        queueMicrotask(() =>
          this.emit(
            "error",
            Object.assign(new Error("listen EPERM"), { code: "EPERM" }),
          ),
        );
        return this;
      };
      try {
        const p = boot(dir, 0);
        const warns: string[] = [];
        p.api.logger.warn = (m: string) => void warns.push(m);
        // Sequential test steps: each turn must settle before the next.
        /* eslint-disable eslint/no-await-in-loop */
        for (let i = 1; i <= 3; i++) {
          p.hooks.before_prompt_build(
            { prompt: "hi", messages: [] },
            { ...ctx, runId: `f${i}` },
          );
          p.hooks.agent_end({ success: true, messages: [] }, ctx); // each turn end registers again
          await settle();
        }
        /* eslint-enable eslint/no-await-in-loop */
        expect(warns.filter((w) => w.includes("not listening"))).toHaveLength(
          1,
        );
        expect(p.registrations()).toEqual([]);
        fail = false;
        p.hooks.before_prompt_build(
          { prompt: "hi", messages: [] },
          { ...ctx, runId: "ok" },
        );
        p.hooks.agent_end({ success: true, messages: [] }, ctx);
        await settle();
        const reg = addr(p);
        expect(reg?.url).toMatch(/^http:\/\/127\.0\.0\.1:\d+\/nudge\//);
        expect((await post(reg.url, reg.token)).status).toBe(204);
        await p.stop();
      } finally {
        http.Server.prototype.listen = realListen;
        rmSync(dir, { recursive: true, force: true });
      }
    });
  });
});

describe("Open in OpenClaw", () => {
  const K = "agent:ops:dashboard:1f0c";
  const path = (u: string) => u.slice("https://gw.ts.net".length);

  test("a signed URL opens its session once; anything else is refused", () => {
    let told = 0;
    const o = new Opener("secret", () => told++);
    const url = path(o.urlFor(K, "https://gw.ts.net"));
    expect(url).toStartWith(`${OPEN_PATH}?`);
    expect(o.request("GET", url)).toBe(405);
    expect(o.request("POST", OPEN_PATH)).toBe(403);
    expect(o.request("POST", url.replace("1f0c", "beef"))).toBe(403);
    expect(
      o.request(
        "POST",
        path(new Opener("other", () => {}).urlFor(K, "https://gw.ts.net")),
      ),
    ).toBe(403);
    expect(o.take()).toBeNull();
    expect(told).toBe(0);
    expect(o.request("POST", url)).toBe(204);
    expect(told).toBe(1);
    expect(o.take()).toEqual({ sessionKey: K, agentId: "ops" });
    expect(o.take()).toBeNull();
  });
  test("a request nobody took expires", () => {
    let now = 0;
    const o = new Opener(
      "secret",
      () => {},
      () => now,
    );
    o.request("POST", path(o.urlFor(K, "https://gw.ts.net")));
    now = OPEN_TTL_MS + 1;
    expect(o.take()).toBeNull();
  });

  test("a run gets the app attrs only when the route is registered", async () => {
    const attrs = async (methods: object) => {
      const dir = mkdtempSync(join(tmpdir(), "claudash-open-"));
      const posts: Array<{ attrs?: Json }> = [];
      const daemon = Bun.serve({
        port: 0,
        hostname: "127.0.0.1",
        async fetch(req) {
          if (new URL(req.url).pathname === "/ingest")
            for (const l of (await req.text()).split("\n").filter(Boolean))
              posts.push(JSON.parse(l));
          return Response.json({});
        },
      });
      const hooks: Record<string, (e: object, c: object) => unknown> = {};
      registerFake({
        registrationMode: "full",
        pluginConfig: {
          ingestUrl: `http://127.0.0.1:${daemon.port}/ingest`,
          inboxPort: 0,
          sessionUrlBase: "https://gw.ts.net",
        },
        runtime: { state: { resolveStateDir: () => dir } },
        logger: {},
        agent: { events: { registerAgentEventSubscription() {} } },
        on: (n: string, h: (e: object, c: object) => unknown) =>
          void (hooks[n] = h),
        ...methods,
      });
      hooks.before_prompt_build(
        { prompt: "hi", messages: [] },
        { sessionKey: K, agentId: "ops", runId: "r" },
      );
      await settle();
      await hooks.gateway_stop({}, {});
      await daemon.stop(true);
      rmSync(dir, { recursive: true, force: true });
      return posts.find((p) => p.attrs?.agent)?.attrs;
    };
    const ok = await attrs({
      registerService() {},
      registerGatewayMethod() {},
      registerHttpRoute() {},
    });
    expect(ok).toMatchObject({
      app_name: "OpenClaw",
      app_platform: "mac",
      app_url: "openclaw://dashboard",
    });
    expect(String(ok?.app_open_url)).toStartWith(
      `https://gw.ts.net${OPEN_PATH}?session=${encodeURIComponent(K)}&sig=`,
    );
    expect((await attrs({}))?.app_url).toBeUndefined();
  });

  async function ui(inApp: boolean) {
    const plugin = (await import("../dist/control-ui/index.js")).default;
    const opened: unknown[] = [];
    let pending: unknown = { sessionKey: K, agentId: "ops" };
    let changed = () => {};
    let event = () => {};
    const connection = { connected: false };
    const g = globalThis as { webkit?: unknown };
    if (inApp) g.webkit = { messageHandlers: { openclawCommands: {} } };
    try {
      plugin.activate({
        connection,
        request: async () => {
          const p = pending;
          pending = null;
          return p;
        },
        sessions: { open: (t: unknown) => opened.push(t) },
        onEvent: (_n: string, f: () => void) => ((event = f), () => {}),
        subscribe: (f: () => void) => ((changed = f), () => {}),
      });
    } finally {
      delete g.webkit;
    }
    return {
      opened,
      connect: () => ((connection.connected = true), changed()),
      ask: (t: unknown) => ((pending = t), event()),
    };
  }
  test("the app opens a waiting request on connecting, and later ones on the event", async () => {
    const u = await ui(true);
    expect(u.opened).toEqual([]);
    u.connect();
    await settle();
    expect(u.opened).toEqual([{ sessionKey: K, agentId: "ops" }]);
    u.ask({ sessionKey: "agent:main:main", agentId: "main" });
    await settle();
    expect(u.opened).toHaveLength(2);
  });
  test("a browser tab leaves the request alone", async () => {
    const u = await ui(false);
    u.connect();
    u.ask({ sessionKey: K, agentId: "ops" });
    await settle();
    expect(u.opened).toEqual([]);
  });
});

describe("archive sync", () => {
  const A = "agent:main:dashboard:a";
  const B = "agent:lean:ios-b";
  const withSync = async (
    run: (t: {
      entries: Entry[];
      sent: string[][];
      server: { up: boolean };
      pass: () => Promise<void>;
    }) => Promise<void>,
  ) => {
    const dir = mkdtempSync(join(tmpdir(), "claudash-archive-"));
    const entries: Entry[] = [];
    const sent: string[][] = [];
    const server = { up: true };
    const archive = async (runs: string[]) => {
      if (!server.up) throw new Error("down");
      sent.push(runs);
    };
    // a new ArchiveSync each time: nothing may depend on what one remembers
    const pass = () =>
      new ArchiveSync({
        path: join(dir, "claudash", "archived.json"),
        list: async () => entries,
        archive,
      }).pass();
    try {
      await run({ entries, sent, server, pass });
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  };
  test("each archive is mirrored once, in one call; live chats and cron sessions never", () =>
    withSync(async ({ entries, sent, pass }) => {
      entries.push(
        { sessionKey: A, archivedAt: 5 },
        { sessionKey: B, archivedAt: 5 },
        { sessionKey: "agent:main:main" },
        { sessionKey: "agent:main:cron:j:run:r", archivedAt: 5 },
      );
      await pass();
      await pass();
      expect(sent).toEqual([
        ["openclaw/main/dashboard:a", "openclaw/lean/ios-b"],
      ]);
    }));
  test("a chat restored and archived again is mirrored again", () =>
    withSync(async ({ entries, sent, pass }) => {
      entries.push({ sessionKey: A, archivedAt: 5 });
      await pass();
      entries[0].archivedAt = undefined;
      await pass();
      entries[0].archivedAt = 9;
      await pass();
      expect(sent).toHaveLength(2);
    }));
  test("the dashboard being down loses nothing", () =>
    withSync(async ({ entries, sent, server, pass }) => {
      entries.push({ sessionKey: A, archivedAt: 5 });
      server.up = false;
      const down = await pass().catch((e: unknown) => e);
      expect(down).toBeInstanceOf(Error);
      expect((down as Error).message).toContain("down");
      server.up = true;
      await pass();
      expect(sent).toEqual([["openclaw/main/dashboard:a"]]);
    }));
  test("archiveVia: runs the dashboard doesn't know are fine, anything else throws", async () => {
    const via = (err: unknown, stderr: string) =>
      archiveVia(
        "claudash",
        (_b, args, _o, cb) => (
          expect(args.slice(-2)).toEqual(["openclaw/x", "openclaw/y"]),
          cb(err, "", stderr)
        ),
      )(["openclaw/x", "openclaw/y"]);
    const unknown =
      "claudash relay: couldn't dismiss openclaw/x: server error (NotFound): no run openclaw/x\n";
    await via(null, "claudash relay: archived openclaw/x\n");
    await via(
      new Error("exit 1"),
      `${unknown}claudash relay: archived openclaw/y\n`,
    );
    const unreachable = await via(
      new Error("exit 1"),
      `${unknown}claudash relay: couldn't dismiss openclaw/y: can't reach the claudash server\n`,
    ).catch((e: unknown) => e);
    expect(unreachable).toBeInstanceOf(Error);
    expect((unreachable as Error).message).toContain("can't reach");
    const missing = await via(new Error("ENOENT"), "").catch((e: unknown) => e);
    expect(missing).toBeInstanceOf(Error);
    expect((missing as Error).message).toContain("ENOENT");
  });
});
