import { expect, test } from "bun:test";
import type { Message } from "../src/gen/Message";
import type { Change } from "./store";
import { Store } from "./store";
import { newWatch, updateFor } from "./watch";

const T0 = Date.parse("2026-11-23T10:00:00Z");

const shown = (v: boolean | string | undefined): string =>
  v === undefined ? "undefined" : String(v);
function mk() {
  const s = new Store();
  s.now = () => T0;
  const ing = (m: Partial<Message> & Pick<Message, "kind" | "run">) =>
    s.ingest({ v: 1, messages: [{ level: "info", ...m } as Message] });
  return { s, ing };
}

test("archive: hidden by default, include/only, state reopen and new run unarchive, events recorded", () => {
  const { s, ing } = mk();
  ing({ run: "cc/a", kind: "run", attrs: { project: "p/x" } });
  ing({ run: "cc/a", kind: "state", state: "done" });
  s.command({ cmd: "archive_run", run: "cc/a", archived: true });
  const runs = (f: object) => {
    const r = s.query({ q: "runs", ...f });
    return "ok" in r && r.ok.reply === "runs"
      ? r.ok.runs.map((x) => x.run)
      : [];
  };
  expect(runs({})).toEqual([]);
  expect(runs({ archived: "include" })).toEqual(["cc/a"]);
  expect(runs({ archived: "only" })).toEqual(["cc/a"]);
  // Only an explicit state message reopens, and it unarchives.
  ing({ run: "cc/a", kind: "record", fields: { x: 1 } });
  expect(s.getRun("cc/a")?.status).toBe("done");
  ing({ run: "cc/a", kind: "state", state: "running" });
  expect([s.getRun("cc/a")?.status, s.getRun("cc/a")?.archived]).toEqual([
    "running",
    false,
  ]);
  // A project archive makes its runs archived; a new run in it brings the project back.
  s.command({ cmd: "archive_project", id: "p/x", archived: true });
  expect(s.getRun("cc/a")?.archived).toBe(true);
  const pr = s.query({ q: "projects" });
  expect(
    "ok" in pr && pr.ok.reply === "projects" && pr.ok.projects.length,
  ).toBe(0);
  const pa = s.query({ q: "projects", include_archived: true });
  expect(
    "ok" in pa && pa.ok.reply === "projects" && pa.ok.projects[0]?.archived,
  ).toBe(true);
  ing({ run: "script/new", kind: "record", owner: "cc/a", fields: { y: 1 } });
  expect([
    s.getRun("cc/a")?.archived,
    s.getRun("script/new")?.archived,
  ]).toEqual([false, false]);
  const ev = s.query({
    q: "events",
    name: "archived",
    archived: "include",
    limit: 50,
  });
  const by =
    "ok" in ev && ev.ok.reply === "events"
      ? ev.ok.events.map((e) => {
          const a = e.attrs as { archived?: boolean; by?: string } | undefined;
          return `${e.run} ${shown(a?.archived)}:${shown(a?.by)}`;
        })
      : [];
  expect(by).toEqual([
    "script/new false:new_run",
    "cc/a true:user",
    "cc/a false:reopened",
    "cc/a true:user",
  ]);
  const d = s.command({ cmd: "delete_project", id: "p/x" });
  expect("ok" in d && d.ok.reply === "deleted" && d.ok.runs).toBe(2);
  expect(runs({ archived: "include" })).toEqual([]);
});

test("cross-run events: project, source glob, run with descendants, text, level, archived, live watch", () => {
  const { s, ing } = mk();
  ing({ run: "cc/a", kind: "run", attrs: { project: "p/x" } });
  ing({
    run: "train/t",
    kind: "record",
    owner: "cc/a",
    msg: "CUDA Error here",
  });
  ing({ run: "other/o", kind: "record", msg: "cuda fine", level: "warn" });
  const q = (f: object) => {
    const r = s.query({ q: "events", limit: 100, name: "log", ...f });
    return "ok" in r && r.ok.reply === "events"
      ? r.ok.events.map((e) => e.run)
      : [];
  };
  expect(q({})).toEqual(["other/o", "train/t"]);
  expect(q({ project: "p/x" })).toEqual(["train/t"]);
  expect(q({ source: "oth*" })).toEqual(["other/o"]);
  expect(q({ run: "cc/a" })).toEqual([]);
  expect(q({ run: "cc/a", descendants: true })).toEqual(["train/t"]);
  expect(q({ text: "cuda error" })).toEqual(["train/t"]);
  expect(q({ min_level: "warn" })).toEqual(["other/o"]);
  s.command({ cmd: "archive_run", run: "other/o", archived: true });
  expect(q({})).toEqual(["train/t"]);
  expect(q({ archived: "only" })).toEqual(["other/o"]);
  const changes: Change[] = [];
  s.onChange((c) => changes.push(c));
  const w = newWatch(
    { q: "events", project: "p/x", text: "boom", limit: 10 },
    s,
  );
  ing({ run: "train/t", kind: "record", msg: "BOOM" });
  ing({ run: "other/o", kind: "record", msg: "boom elsewhere" });
  const got = changes
    .map((c) => updateFor(w, c, s))
    .filter((u) => u?.update === "event");
  expect(got.map((u) => (u && u.update === "event" ? u.msg : null))).toEqual([
    "BOOM",
  ]);
});

test("heartbeat stats become series without counting as activity", () => {
  const { s, ing } = mk();
  ing({ run: "train/t", kind: "run", silent_after: "1m" });
  ing({
    run: "train/t",
    kind: "heartbeat",
    alive: true,
    stats: { "proc.rss_bytes": 1e9 },
  });
  expect(s.getRun("train/t")?.latest["proc.rss_bytes"]).toBe(1e9);
  s.now = () => T0 + 61_000;
  ing({
    run: "train/t",
    kind: "heartbeat",
    alive: true,
    stats: { "proc.rss_bytes": 1.1e9 },
  });
  expect(s.getRun("train/t")?.status).toBe("silent");
});
