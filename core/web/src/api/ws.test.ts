import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import type { ClientFrame } from "../gen/ClientFrame";
import type { ServerFrame } from "../gen/ServerFrame";
import type { RunSummary } from "../gen/RunSummary";
import type { Query } from "../gen/Query";
import {
  WsClient,
  backoffMs,
  nextConnState,
  type ConnState,
  type SocketLike,
} from "./ws";
import { applyUpdate, appendPoints } from "./reducers";

describe("connection state machine", () => {
  const states: ConnState[] = [
    "connecting",
    "open",
    "reconnecting",
    "unauthorized",
  ];
  test("every event leads to its state, from any state", () => {
    states.forEach((s) => {
      expect(nextConnState(s, { type: "dial", fresh: true })).toBe(
        "connecting",
      );
      expect(nextConnState(s, { type: "dial", fresh: false })).toBe(
        "reconnecting",
      );
      expect(nextConnState(s, { type: "hello" })).toBe("open");
      expect(nextConnState(s, { type: "lost" })).toBe("reconnecting");
      expect(nextConnState(s, { type: "unauthorized" })).toBe("unauthorized");
    });
  });
});

class FakeSocket implements SocketLike {
  readyState = 0;
  sent: ClientFrame[] = [];
  onopen: ((ev: unknown) => void) | null = null;
  onclose: ((ev: unknown) => void) | null = null;
  onerror: ((ev: unknown) => void) | null = null;
  onmessage: ((ev: { data: unknown }) => void) | null = null;
  send(d: string) {
    this.sent.push(JSON.parse(d) as ClientFrame);
  }
  close() {
    this.readyState = 3;
    this.onclose?.({});
  }
  open() {
    this.readyState = 1;
    this.onopen?.({});
  }
  frame(f: ServerFrame) {
    this.onmessage?.({ data: JSON.stringify(f) });
  }
  hello() {
    this.open();
    this.frame({ type: "hello", protocol: 1, version: "t", instance_id: "i" });
  }
}

const run = (
  id: number,
  status: RunSummary["status"] = "running",
  owner: string | null = null,
): RunSummary => ({
  id,
  run: `s/r${id}`,
  title: null,
  title_by_user: false,
  owner,
  project: null,
  archived: false,
  archived_at: null,
  waiting_on: null,
  dismissed: false,
  needs_you: false,
  lock: null,
  status,
  status_since: "2026-11-23T10:00:00Z",
  reason: null,
  first_seen: "2026-11-23T10:00:00Z",
  last_seen: "2026-11-23T10:00:00Z",
  n: 0,
  attrs: {},
  latest: {},
});

let sockets: FakeSocket[];
let client: WsClient;
let probe: "ok" | "unauthorized" | "down";

beforeEach(() => {
  sockets = [];
  probe = "ok";
  client = new WsClient({
    url: "ws://test",
    makeSocket: () => {
      const s = new FakeSocket();
      sockets.push(s);
      return s;
    },
    probeAuth: async () => probe,
    random: () => 0,
  });
  client.start();
});
afterEach(() => client.stop());

const watches = (s: FakeSocket) =>
  s.sent.filter(
    (f): f is Extract<ClientFrame, { op: "watch" }> => f.op === "watch",
  );
const q: Query = { q: "runs", active: true };

describe("WsClient", () => {
  test("waits for hello, then sends watches; reply and updates reach the snapshot", () => {
    let calls = 0;
    client.subscribe(q, () => calls++);
    const s = sockets[0]!;
    s.open();
    expect(s.sent.length).toBe(0); // not before hello
    s.frame({ type: "hello", protocol: 1, version: "t", instance_id: "i" });
    expect(client.state).toBe("open");
    const w = watches(s)[0]!;
    expect(w.query).toEqual(q);
    s.frame({
      type: "reply",
      id: w.id,
      response: { ok: { reply: "runs", runs: [run(1)] } },
    });
    expect(client.snapshot(q).loading).toBe(false);
    s.frame({ type: "update", id: w.id, update: { update: "run", ...run(2) } });
    s.frame({
      type: "update",
      id: w.id,
      update: { update: "run", ...run(1, "idle") },
    });
    const r = client.snapshot(q).reply;
    expect(r?.reply === "runs" && r.runs.map((x) => [x.id, x.status])).toEqual([
      [1, "idle"],
      [2, "running"],
    ]);
    expect(calls).toBeGreaterThan(2);
  });

  test("shares one watch per query", () => {
    client.subscribe(q, () => {});
    client.subscribe({ active: true, q: "runs" }, () => {});
    sockets[0]!.hello();
    expect(watches(sockets[0]!).length).toBe(1);
  });

  test("resync cancels and watches again with a new id", () => {
    client.subscribe(q, () => {});
    const s = sockets[0]!;
    s.hello();
    const id = watches(s)[0]!.id;
    s.frame({
      type: "reply",
      id,
      response: { ok: { reply: "runs", runs: [] } },
    });
    s.frame({ type: "update", id, update: { update: "resync" } });
    expect(s.sent).toContainEqual({ op: "cancel", id });
    const again = watches(s);
    expect(again.length).toBe(2);
    expect(again[1]!.id).not.toBe(id);
    // Late updates for the old id are ignored.
    s.frame({ type: "update", id, update: { update: "run", ...run(9) } });
    const r = client.snapshot(q).reply;
    expect(r?.reply === "runs" && r.runs.length).toBe(0);
  });

  test("reconnects with backoff and re-watches everything, keeping old data as stale", async () => {
    client.subscribe(q, () => {});
    client.subscribe({ q: "alerts", open_only: true }, () => {});
    const s = sockets[0]!;
    s.hello();
    const id = watches(s)[0]!.id;
    s.frame({
      type: "reply",
      id,
      response: { ok: { reply: "runs", runs: [run(1)] } },
    });
    s.close();
    expect(client.state).toBe("reconnecting");
    expect(client.snapshot(q).stale).toBe(true);
    expect(client.snapshot(q).reply).toBeDefined();
    await Bun.sleep(300); // backoff(0) with random 0 = 250 ms
    const s2 = sockets[1]!;
    expect(s2).toBeDefined();
    s2.hello();
    expect(watches(s2).length).toBe(2);
  });

  test("a failure before hello that the probe calls unauthorized stops reconnecting", async () => {
    probe = "unauthorized";
    sockets[0]!.close();
    await Bun.sleep(10);
    expect(client.state).toBe("unauthorized");
    await Bun.sleep(400);
    expect(sockets.length).toBe(1);
    client.reconnectNow();
    expect(sockets.length).toBe(2);
  });

  test("calls queue until hello, resolve by id, and reject on disconnect", async () => {
    const p1 = client.call({ query: { q: "server" } });
    const s = sockets[0]!;
    s.hello();
    const c = s.sent.find((f) => f.op === "call") as Extract<
      ClientFrame,
      { op: "call" }
    >;
    s.frame({ type: "reply", id: c.id, response: { ok: { reply: "ok" } } });
    expect(await p1).toEqual({ ok: { reply: "ok" } });
    const p2 = client.call({ command: { cmd: "release", lease: 1 } });
    s.close();
    await expect(p2).rejects.toMatchObject({ code: "disconnected" });
  });

  test("server-ended watches are watched again", async () => {
    client.subscribe(q, () => {});
    const s = sockets[0]!;
    s.hello();
    const id = watches(s)[0]!.id;
    s.frame({ type: "ended", id, reason: "restart" });
    await Bun.sleep(1100);
    expect(watches(s).length).toBe(2);
  });

  test("backoff grows and caps at 30 s", () => {
    expect(backoffMs(0, () => 1)).toBe(500);
    expect(backoffMs(3, () => 1)).toBe(4000);
    expect(backoffMs(20, () => 1)).toBe(30_000);
    expect(backoffMs(20, () => 0)).toBe(15_000);
  });
});

describe("reducers", () => {
  test("runs: run_removed, and runs that leave the filter are dropped", () => {
    const base = { reply: "runs" as const, runs: [run(1), run(2)] };
    const a = applyUpdate(q, base, { update: "run", ...run(1, "done") });
    expect(
      a !== "resync" && a.reply === "runs" && a.runs.map((r) => r.id),
    ).toEqual([2]);
    const b = applyUpdate(q, base, { update: "run_removed", id: 2 });
    expect(
      b !== "resync" && b.reply === "runs" && b.runs.map((r) => r.id),
    ).toEqual([1]);
  });
  test("run: summary, children and series_added", () => {
    const d = {
      reply: "run" as const,
      summary: run(1),
      series: [],
      children: [],
      ancestors: [],
    };
    const qr: Query = { q: "run", run: "s/r1" };
    let r = applyUpdate(qr, d, { update: "run", ...run(1, "idle") });
    r = applyUpdate(qr, r as typeof d, {
      update: "run",
      ...run(5, "running", "s/r1"),
    });
    r = applyUpdate(qr, r as typeof d, {
      update: "series_added",
      run: "s/r1",
      name: "loss",
      count: 1,
      first: "x",
      last: "x",
      last_value: 1,
    });
    expect(
      r !== "resync" &&
        r.reply === "run" && [
          r.summary.status,
          r.children.length,
          r.series.length,
        ],
    ).toEqual(["idle", 1, 1]);
  });
  test("series: points append and skip duplicates; onto buckets as one-point buckets", () => {
    const base = {
      shape: "raw" as const,
      run: "s/r",
      name: "a",
      ts_us: [1, 2],
      n: [0, 1],
      step: [null, null],
      value: [1, 2],
    };
    const out = appendPoints(base, {
      ...base,
      ts_us: [2, 3],
      n: [1, 2],
      step: [null, 5],
      value: [2, 3],
    });
    expect(out.shape === "raw" && [out.n, out.step]).toEqual([
      [0, 1, 2],
      [null, null, 5],
    ]);
    const b = {
      shape: "buckets" as const,
      run: "s/r",
      name: "a",
      width: "10s",
      ts_us: [0],
      count: [4],
      min: [0],
      max: [2],
      avg: [1],
      last: [2],
      last_n: [3],
    };
    const ob = appendPoints(b, {
      ...base,
      ts_us: [5, 6],
      n: [3, 4],
      value: [7, 8],
    });
    expect(ob.shape === "buckets" && [ob.last_n, ob.avg, ob.count]).toEqual([
      [3, 4],
      [1, 8],
      [4, 1],
    ]);
  });
  test("events newest first with the limit; alerts open_only drops resolved", () => {
    const qe: Query = { q: "events", run: "s/r", limit: 2 };
    const ev = (ts: string) => ({
      run: "s/r",
      ts,
      level: "info" as const,
      msg: ts,
    });
    const r = applyUpdate(
      qe,
      {
        reply: "events",
        events: [ev("2026-01-02T00:00:00Z"), ev("2026-01-01T00:00:00Z")],
      },
      { update: "event", ...ev("2026-01-03T00:00:00Z") },
    );
    expect(
      r !== "resync" && r.reply === "events" && r.events.map((e) => e.msg),
    ).toEqual(["2026-01-03T00:00:00Z", "2026-01-02T00:00:00Z"]);
    const a = {
      id: 1,
      rule: "x",
      run: "s/r",
      state: "firing" as const,
      since: "t",
      acked: false,
      message: "",
      notify: [],
      browser: false,
    };
    const r2 = applyUpdate(
      { q: "alerts", open_only: true },
      { reply: "alerts", alerts: [a] },
      { update: "alert", ...a, state: "resolved" },
    );
    expect(r2 !== "resync" && r2.reply === "alerts" && r2.alerts.length).toBe(
      0,
    );
  });
  test("views upsert by scope; resync is reported", () => {
    const v = {
      scope: { scope: "source" as const, source: "a" },
      x_axis: { x: "time" as const },
    };
    const r = applyUpdate(
      { q: "views", scope: null },
      { reply: "views", views: [v] },
      { update: "view", ...v, x_axis: { x: "n" } },
    );
    expect(r !== "resync" && r.reply === "views" && r.views).toEqual([
      { ...v, x_axis: { x: "n" } },
    ]);
    expect(
      applyUpdate(q, { reply: "runs", runs: [] }, { update: "resync" }),
    ).toBe("resync");
  });
});

describe("new updates", () => {
  test("view_removed drops the view; mute / unmuted keep the mutes list", () => {
    const v = {
      scope: { scope: "source" as const, source: "a" },
      x_axis: { x: "time" as const },
    };
    const r = applyUpdate(
      { q: "views", scope: null },
      { reply: "views", views: [v] },
      { update: "view_removed", scope: v.scope },
    );
    expect(r !== "resync" && r.reply === "views" && r.views).toEqual([]);
    const qm: Query = { q: "mutes" };
    const t = { mute: "rule" as const, rule: "x" };
    let m = applyUpdate(
      qm,
      { reply: "mutes", mutes: [] },
      { update: "mute", target: t, until: "2026-11-23T11:00:00Z" },
    );
    m = applyUpdate(qm, m as Exclude<typeof m, "resync">, {
      update: "mute",
      target: t,
      until: "2026-11-23T12:00:00Z",
    });
    expect(
      m !== "resync" && m.reply === "mutes" && m.mutes.map((x) => x.until),
    ).toEqual(["2026-11-23T12:00:00Z"]);
    m = applyUpdate(qm, m as Exclude<typeof m, "resync">, {
      update: "unmuted",
      target: t,
    });
    expect(m !== "resync" && m.reply === "mutes" && m.mutes.length).toBe(0);
  });
});

describe("project updates", () => {
  const p = (
    id: string,
    o: Partial<import("../gen/ProjectInfo").ProjectInfo> = {},
  ) => ({
    id,
    name: id,
    priority: "normal" as const,
    label: null,
    roots: [],
    runs: 1,
    active: 1,
    needs_you: 0,
    last_seen: "2026-11-23T10:00:00Z",
    archived: false,
    ...o,
  });
  const q: Query = { q: "projects" };
  const base = {
    reply: "projects" as const,
    projects: [
      p("a", { needs_you: 2 }),
      p("b", { last_seen: "2026-11-23T09:00:00Z" }),
      p("c", { last_seen: "2026-11-23T08:00:00Z" }),
    ],
  };
  const ids = (r: ReturnType<typeof applyUpdate>) =>
    r !== "resync" && r.reply === "projects"
      ? r.projects.map((x) => x.id)
      : null;
  test("last_seen-only updates keep the order", () => {
    expect(
      ids(
        applyUpdate(q, base, {
          update: "project",
          ...p("c", { last_seen: "2026-11-23T11:00:00Z" }),
        }),
      ),
    ).toEqual(["a", "b", "c"]);
  });
  test("priority or needs_you changes re-sort", () => {
    expect(
      ids(
        applyUpdate(q, base, {
          update: "project",
          ...p("c", { needs_you: 5 }),
        }),
      ),
    ).toEqual(["c", "a", "b"]);
    expect(
      ids(
        applyUpdate(q, base, {
          update: "project",
          ...p("a", { needs_you: 2, priority: "low" }),
        }),
      ),
    ).toEqual(["b", "c", "a"]);
  });
  test("runs: 0 drops it; a new one is placed in order", () => {
    expect(
      ids(applyUpdate(q, base, { update: "project", ...p("b", { runs: 0 }) })),
    ).toEqual(["a", "c"]);
    expect(
      ids(
        applyUpdate(q, base, {
          update: "project",
          ...p("z", { priority: "pinned" }),
        }),
      ),
    ).toEqual(["z", "a", "b", "c"]);
  });
});
