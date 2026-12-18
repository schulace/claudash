import { describe, expect, test } from "bun:test";
import type { RunSummary } from "../gen/RunSummary";
import type { ProjectInfo } from "../gen/ProjectInfo";
import { applyUpdate } from "./reducers";
import { describeEvent } from "../lib/events";
import { deleteProjectPrompt } from "../components/actions";

const run = (id: number, archived = false): RunSummary => ({
  id,
  run: `s/r${id}`,
  title: null,
  title_by_user: false,
  owner: null,
  project: null,
  archived,
  archived_at: null,
  waiting_on: null,
  dismissed: false,
  needs_you: false,
  lock: null,
  status: "running",
  status_since: "2026-11-23T10:00:00Z",
  reason: null,
  first_seen: "2026-11-23T10:00:00Z",
  last_seen: "2026-11-23T10:00:00Z",
  n: 0,
  attrs: {},
  latest: {},
});

const ids = (r: ReturnType<typeof applyUpdate>) =>
  r !== "resync" && r.reply === "runs"
    ? r.runs.map((x) => x.id).sort((a, b) => a - b)
    : null;

describe("archive reducer", () => {
  test("default run queries drop a run when it's archived; include keeps it; only keeps only archived", () => {
    const base = { reply: "runs" as const, runs: [run(1), run(2)] };
    const u = { update: "run" as const, ...run(1, true) };
    expect(ids(applyUpdate({ q: "runs", active: true }, base, u))).toEqual([2]);
    expect(
      ids(
        applyUpdate({ q: "runs", active: true, archived: "include" }, base, u),
      ),
    ).toEqual([1, 2]);
    expect(
      ids(
        applyUpdate(
          { q: "runs", archived: "only" },
          { reply: "runs", runs: [run(1, true)] },
          { update: "run", ...run(1) },
        ),
      ),
    ).toEqual([]);
  });
  test("archived projects leave a default projects watch and stay with include_archived", () => {
    const p: ProjectInfo = {
      id: "a",
      name: "a",
      priority: "normal",
      label: null,
      roots: [],
      runs: 1,
      active: 1,
      needs_you: 0,
      last_seen: null,
      archived: false,
    };
    const base = { reply: "projects" as const, projects: [p] };
    const u = { update: "project" as const, ...p, archived: true };
    const a = applyUpdate({ q: "projects" }, base, u);
    expect(a !== "resync" && a.reply === "projects" && a.projects.length).toBe(
      0,
    );
    const b = applyUpdate({ q: "projects", include_archived: true }, base, u);
    expect(
      b !== "resync" && b.reply === "projects" && b.projects[0]!.archived,
    ).toBe(true);
  });
});

test("archived events read nicely", () => {
  const ev = (attrs: { [k: string]: string | boolean }) =>
    describeEvent({
      run: "s/r",
      ts: "2026-11-23T10:00:00Z",
      level: "info",
      name: "archived",
      attrs,
    });
  expect(ev({ archived: true, by: "user" }).text).toBe("archived by user");
  expect(ev({ archived: false, by: "reopened" }).text).toBe(
    "unarchived: reopened",
  );
  expect(ev({ archived: false, by: "new_run", project: "p/x" }).text).toBe(
    "unarchived: new run (project p/x)",
  );
});

test("the delete confirmation shows the run count and that it can't be undone", () => {
  const t = deleteProjectPrompt({
    name: "claudash",
    id: "github.com/you/claudash",
    runs: 12,
  });
  expect(t).toContain("12 runs");
  expect(t).toContain("can't be undone");
  expect(deleteProjectPrompt({ name: "x", id: "x", runs: 1 })).toContain(
    "1 run ",
  );
});
