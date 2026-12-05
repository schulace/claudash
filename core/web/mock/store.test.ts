import { expect, test } from "bun:test";
import type { Message } from "../src/gen/Message";
import type { Change } from "./store";
import { Store, needsYouRule } from "./store";
import { newWatch, updateFor } from "./watch";

const T0 = Date.parse("2026-11-23T10:00:00Z");
function mk() {
  const s = new Store();
  let now = T0;
  s.now = () => now;
  const set = (t: number) => (now = t);
  const send = (m: Partial<Message> & Pick<Message, "kind">, at = now) =>
    s.ingest({
      v: 1,
      messages: [
        {
          run: "train/a",
          level: "info",
          ts: new Date(at).toISOString(),
          ...m,
        } as Message,
      ],
    });
  return { s, set, send };
}

test("default interpretation: numbers → metrics sharing n, strings → attrs, rfc3339 ts field → time", () => {
  const { s, send } = mk();
  send({ kind: "record", fields: { epoch: 1, loss: 0.5, phase: "warmup" } });
  send({ kind: "record", fields: { loss: "NaN", ts: "2026-11-23T10:00:05Z" } });
  const r = s.query({ q: "run", run: "train/a" });
  expect(
    "ok" in r &&
      r.ok.reply === "run" && [
        r.ok.summary.n,
        r.ok.summary.attrs.phase,
        r.ok.summary.latest.loss,
      ],
  ).toEqual([2, "warmup", "NaN"]);
  const ser = s.query({
    q: "series",
    run: "train/a",
    names: ["loss", "epoch"],
    max_points: 100,
  });
  if (!("ok" in ser) || ser.ok.reply !== "series") throw new Error();
  const loss = ser.ok.series.find((x) => x.name === "loss")!;
  expect(loss.shape === "raw" && [loss.n, loss.ts_us[1]]).toEqual([
    [0, 1],
    Date.parse("2026-11-23T10:00:05Z") * 1000,
  ]);
});

test("ingest rules apply to new data: a unix-seconds field as the timestamp", () => {
  const { s, send } = mk();
  s.command({
    cmd: "put_ingest_rules",
    source: "train",
    fields: { time: { use: { as: "timestamp", unit: "unix_s" } } },
  });
  send({ kind: "record", fields: { time: 1_795_428_000, loss: 1 } });
  const ser = s.query({
    q: "series",
    run: "train/a",
    names: [],
    max_points: 10,
  });
  if (!("ok" in ser) || ser.ok.reply !== "series") throw new Error();
  expect(ser.ok.series.map((x) => x.name)).toEqual(["loss"]);
  expect(ser.ok.series[0]!.ts_us[0]).toBe(1_795_428_000 * 1e6);
});

test("silent and lost are derived from timing; status changes are events", () => {
  const { s, set, send } = mk();
  send({ kind: "run", silent_after: "1m", expect: "30s" });
  send({ kind: "heartbeat", alive: true });
  set(T0 + 61_000);
  send({ kind: "heartbeat", alive: true });
  expect(s.getRun("train/a")?.status).toBe("silent");
  set(T0 + 61_000 + 91_000);
  s.tick();
  expect(s.getRun("train/a")?.status).toBe("lost");
  send({ kind: "record", fields: { x: 1 } });
  expect(s.getRun("train/a")?.status).toBe("running");
  const ev = s.query({
    q: "events",
    run: "train/a",
    name: "status",
    limit: 10,
  });
  expect(
    "ok" in ev &&
      ev.ok.reply === "events" &&
      ev.ok.events.map((e) => e.attrs?.status),
  ).toEqual(["running", "lost", "silent", "running"]); // newest first; the first one has from: null
});

test("leases: exclusive queue, grant on release, release when the holder finishes", () => {
  const { s, send } = mk();
  s.declareResource("gpu0", 1);
  const a = s.acquire({
    cmd: "acquire",
    resource: "gpu0",
    mode: "exclusive",
    holder: "train/a",
    priority: 0,
  });
  const b = s.acquire({
    cmd: "acquire",
    resource: "gpu0",
    mode: "shared",
    holder: "train/b",
    priority: 0,
  });
  expect(a.state.state).toBe("granted");
  expect(b.state).toEqual({ state: "queued", position: 1 });
  send({ kind: "state", state: "done" });
  const lease = s.query({ q: "lease", lease: b.id });
  expect(
    "ok" in lease && lease.ok.reply === "lease" && lease.ok.state.state,
  ).toBe("granted");
});

test("watches: runs filter adds and removes; series watch gets points", () => {
  const { s, send } = mk();
  const changes: Change[] = [];
  s.onChange((c) => changes.push(c));
  const w = newWatch({ q: "runs", active: true }, s);
  const sw = newWatch(
    { q: "series", run: "train/a", names: ["loss"], max_points: 10 },
    s,
  );
  send({ kind: "record", fields: { loss: 1 } });
  send({ kind: "state", state: "done" });
  const ups = changes
    .map((c) => updateFor(w, c, s))
    .filter(Boolean)
    .map((u) => u!.update);
  expect(ups).toContain("run");
  expect(ups[ups.length - 1]).toBe("run_removed");
  expect(
    changes
      .map((c) => updateFor(sw, c, s))
      .filter(Boolean)
      .map((u) => u!.update),
  ).toEqual(["points"]);
});

test("mutes: mute, list, unmute and expiry send mute / unmuted; delete_view sends view_removed", () => {
  const { s, set } = mk();
  const changes: Change[] = [];
  s.onChange((c) => changes.push(c));
  const mw = newWatch({ q: "mutes" }, s);
  const vw = newWatch({ q: "views", scope: null }, s);
  s.command({ cmd: "mute", target: { mute: "rule", rule: "x" }, for: "1m" });
  s.command({
    cmd: "mute",
    target: { mute: "run", run: "train/a" },
    for: "1h",
  });
  const m = s.query({ q: "mutes" });
  expect("ok" in m && m.ok.reply === "mutes" && m.ok.mutes.length).toBe(2);
  s.command({ cmd: "unmute", target: { mute: "run", run: "train/a" } });
  set(T0 + 61_000);
  s.tick();
  const ups = changes
    .map((c) => updateFor(mw, c, s))
    .filter(Boolean)
    .map((u) => u!.update);
  expect(ups).toEqual(["mute", "mute", "unmuted", "unmuted"]);
  s.command({
    cmd: "put_view",
    scope: { scope: "source", source: "train" },
    x_axis: { x: "n" },
  });
  s.command({
    cmd: "delete_view",
    scope: { scope: "source", source: "train" },
  });
  expect(
    changes
      .map((c) => updateFor(vw, c, s))
      .filter(Boolean)
      .map((u) => u!.update),
  ).toEqual(["view", "view_removed"]);
});

test("new queries: alert rules (with channels), attr indexes", () => {
  const { s } = mk();
  const r = s.query({ q: "alert_rules" });
  expect(
    "ok" in r &&
      r.ok.reply === "alert_rules" &&
      r.ok.rules.find((x) => x.name === "agent needs me")?.browser,
  ).toBe(true);
  s.command({ cmd: "create_attr_index", path: ["opt", "lr"] });
  const a = s.query({ q: "attr_indexes" });
  expect("ok" in a && a.ok.reply === "attr_indexes" && a.ok.paths).toEqual([
    ["opt", "lr"],
  ]);
});

test("projects: own attr wins, children inherit (and follow), filter, settings, hidden is quiet", () => {
  const { s } = mk();
  const changes: Change[] = [];
  s.onChange((c) => changes.push(c));
  const ing = (run: string, m: Partial<Message> & Pick<Message, "kind">) =>
    s.ingest({ v: 1, messages: [{ run, level: "info", ...m } as Message] });
  ing("cc/agent", {
    kind: "run",
    attrs: {
      project: "github.com/you/a",
      project_name: "a",
      project_root: "c:/src/a",
    },
  });
  ing("script/child", { kind: "record", owner: "cc/agent", fields: { x: 1 } });
  ing("script/own", {
    kind: "run",
    owner: "cc/agent",
    attrs: { project: "github.com/you/b" },
  });
  expect(s.getRun("script/child")?.project).toBe("github.com/you/a");
  expect(s.getRun("script/own")?.project).toBe("github.com/you/b");
  // The owner's project changes: the inheriting child follows.
  ing("cc/agent", { kind: "run", attrs: { project: "github.com/you/c" } });
  expect(s.getRun("script/child")?.project).toBe("github.com/you/c");
  const f = s.query({ q: "runs", project: "github.com/you/c" });
  expect(
    "ok" in f && f.ok.reply === "runs" && f.ok.runs.map((r) => r.run).sort(),
  ).toEqual(["cc/agent", "script/child"]);
  s.command({
    cmd: "put_project",
    id: "github.com/you/c",
    priority: "hidden",
    label: "C!",
  });
  const p = s.query({ q: "projects" });
  if (!("ok" in p) || p.ok.reply !== "projects") throw new Error();
  const c = p.ok.projects.find((x) => x.id === "github.com/you/c")!;
  expect([c.name, c.priority, c.runs]).toEqual(["C!", "hidden", 2]);
  expect(p.ok.projects[p.ok.projects.length - 1]!.id).toBe("github.com/you/c"); // hidden sorts last
  const pw = newWatch({ q: "projects" }, s);
  expect(
    changes
      .map((x) => updateFor(pw, x, s))
      .some((u) => u?.update === "project"),
  ).toBe(true);
  // Hidden: alerts are recorded but not sent to the browser.
  ing("claude-code/h", {
    kind: "run",
    owner: "cc/agent",
    attrs: { agent: true },
  });
  ing("claude-code/h", { kind: "state", state: "needs_input" });
  s.now = () => T0 + 60_000;
  s.tick();
  const al = s.query({ q: "alerts", open_only: true });
  if (!("ok" in al) || al.ok.reply !== "alerts") throw new Error();
  const a = al.ok.alerts.find(
    (x) => x.run === "claude-code/h" && x.rule === "agent needs me",
  )!;
  expect([a.state, a.notify.includes("browser"), a.browser]).toEqual([
    "firing",
    true,
    false,
  ]);
});

test("projects: settings alone don't make a project; the last run leaving sends runs: 0", () => {
  const { s } = mk();
  s.command({
    cmd: "put_project",
    id: "github.com/you/empty",
    priority: "pinned",
  });
  const p0 = s.query({ q: "projects" });
  expect(
    "ok" in p0 && p0.ok.reply === "projects" && p0.ok.projects.length,
  ).toBe(0);
  const changes: Change[] = [];
  s.onChange((c) => changes.push(c));
  s.ingest({
    v: 1,
    messages: [
      {
        run: "x/one",
        level: "info",
        kind: "run",
        attrs: { project: "github.com/you/one" },
      } as Message,
    ],
  });
  s.command({ cmd: "delete_run", run: "x/one" });
  const last = changes.filter((c) => c.kind === "project").pop();
  expect(
    last?.kind === "project" && [last.project.id, last.project.runs],
  ).toEqual(["github.com/you/one", 0]);
  // idle counts as "needs you" only for agents.
  s.ingest({
    v: 1,
    messages: [
      {
        run: "train/i",
        level: "info",
        kind: "run",
        attrs: { project: "p/q" },
      } as Message,
      {
        run: "train/i",
        level: "info",
        kind: "state",
        state: "idle",
      } as Message,
    ],
  });
  const p1 = s.query({ q: "projects" });
  expect(
    "ok" in p1 &&
      p1.ok.reply === "projects" &&
      p1.ok.projects.find((x) => x.id === "p/q")?.needs_you,
  ).toBe(0);
});

// The server's rule and this copy are both checked against these cases.
test("the mock's needs-you rule matches the server's cases", async () => {
  const file = (await Bun.file(
    `${import.meta.dir}/../../crates/claudash-server/tests/needs_cases.json`,
  ).json()) as {
    cases: {
      name: string;
      status: Parameters<typeof needsYouRule>[0]["status"];
      age_h: number;
      max_h: number;
      agent?: boolean;
      turn_ended?: boolean;
      archived?: boolean;
      dismissed?: boolean;
      implicit?: boolean;
      alerted?: boolean;
      needs_you: boolean;
    }[];
  };
  for (const c of file.cases) {
    // The mock has no implicit runs; the server never flags them.
    if (c.implicit) continue;
    const got = needsYouRule({
      status: c.status,
      ageMs: c.age_h * 3_600_000,
      maxAgeMs: c.max_h * 3_600_000,
      agent: c.agent ?? false,
      turnEnded: c.turn_ended ?? false,
      archived: c.archived ?? false,
      dismissed: c.dismissed ?? false,
      alerted: c.alerted ?? false,
    });
    expect([c.name, got]).toEqual([c.name, c.needs_you]);
  }
});
