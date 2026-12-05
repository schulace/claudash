import { describe, expect, test } from "bun:test";
import type { ProjectInfo } from "../gen/ProjectInfo";
import type { RunSummary } from "../gen/RunSummary";
import {
  NO_PROJECT,
  composeFilter,
  groupByProject,
  isDescendant,
  matchesState,
  needsYouSorted,
  overviewHref,
  overviewPrefs,
  overviewSearch,
  parseOverviewState,
  priorityLookup,
  sortProjects,
  inactiveProjects,
  type OverviewState,
} from "./projects";

const run = (
  id: number,
  ref: string,
  o: Partial<RunSummary> = {},
): RunSummary => ({
  id,
  run: ref,
  title: null,
  title_by_user: false,
  owner: null,
  project: null,
  archived: false,
  archived_at: null,
  waiting_on: null,
  dismissed: false,
  lock: null,
  status: "running",
  status_since: "2026-11-23T10:00:00Z",
  reason: null,
  first_seen: "2026-11-23T09:00:00Z",
  last_seen: "2026-11-23T10:00:00Z",
  n: 0,
  attrs: {},
  latest: {},
  ...o,
});

const proj = (id: string, o: Partial<ProjectInfo> = {}): ProjectInfo => ({
  id,
  name: id.split("/").pop()!,
  priority: "normal",
  label: null,
  roots: [],
  runs: 1,
  active: 1,
  needs_you: 0,
  last_seen: "2026-11-23T10:00:00Z",
  archived: false,
  ...o,
});

const A = "github.com/you/a";
const B = "github.com/you/b";
const H = "github.com/you/hidden";
const projects = [
  proj(A, { priority: "high" }),
  proj(B, { priority: "low" }),
  proj(H, { priority: "hidden" }),
];
const now = Date.parse("2026-11-23T12:00:00Z");

describe("needs-you order", () => {
  test("project priority first, then oldest wait; hidden left out unless asked", () => {
    const runs = [
      run(1, "claude-code/low-old", {
        project: B,
        status: "idle",
        attrs: { agent: true, turn_ended: true },
        status_since: "2026-11-23T08:00:00Z",
      }),
      run(2, "x/high-new", {
        project: A,
        status: "needs_input",
        status_since: "2026-11-23T11:50:00Z",
      }),
      run(3, "claude-code/high-old", {
        project: A,
        status: "idle",
        attrs: { agent: true, turn_ended: true },
        status_since: "2026-11-23T11:00:00Z",
      }),
      run(4, "x/none", {
        project: null,
        status: "silent",
        status_since: "2026-11-23T09:00:00Z",
      }),
      run(5, "x/hidden", {
        project: H,
        status: "needs_input",
        status_since: "2026-11-23T07:00:00Z",
      }),
      run(6, "x/running", { project: A }),
    ];
    const prio = priorityLookup(projects);
    expect(needsYouSorted(runs, prio, now).map((r) => r.id)).toEqual([
      3, 2, 4, 1,
    ]);
    expect(needsYouSorted(runs, prio, now, true).map((r) => r.id)).toEqual([
      3, 2, 4, 1, 5,
    ]);
  });
  test("unknown projects count as normal", () => {
    const prio = priorityLookup([]);
    expect(prio("github.com/x/y")).toBe("normal");
    expect(prio(null)).toBe("normal");
  });
  test("projects sort by priority, then needs-you, then most recent", () => {
    const list = sortProjects([
      proj("n1", { needs_you: 0, last_seen: "2026-11-23T11:00:00Z" }),
      proj("h", { priority: "hidden", needs_you: 9 }),
      proj("n2", { needs_you: 2 }),
      proj("p", { priority: "pinned" }),
      proj("n3", { needs_you: 0, last_seen: "2026-11-23T11:30:00Z" }),
    ]);
    expect(list.map((p) => p.id)).toEqual(["p", "n2", "n3", "n1", "h"]);
  });
  test("group by project follows priority; no-project sits with the normal ones; unknown ids too", () => {
    const runs = [
      run(1, "a/1", { project: B }),
      run(2, "a/2", { project: A }),
      run(3, "a/3"),
      run(4, "a/4", { project: "c:/scratch/x" }),
      run(5, "a/5", { project: H }),
    ];
    const g = groupByProject(runs, sortProjects(projects));
    expect(g.map((x) => [x.id, x.priority])).toEqual([
      [A, "high"],
      ["c:/scratch/x", "normal"],
      [null, "normal"],
      [B, "low"],
      [H, "hidden"],
    ]);
    expect(g[1]!.name).toBe("x");
  });
});

describe("URL state", () => {
  test("round trip, keeping unrelated params", () => {
    const states: OverviewState[] = [
      {
        project: null,
        under: null,
        group: false,
        archived: false,
        hideInactive: true,
      },
      {
        project: A,
        under: null,
        group: false,
        archived: false,
        hideInactive: false,
      },
      {
        project: NO_PROJECT,
        under: "claude-code/8c1e",
        group: true,
        archived: true,
        hideInactive: true,
      },
      {
        project: "c:/users/me/x y",
        under: "train/a/b?c",
        group: false,
        archived: false,
        hideInactive: false,
      },
    ];
    states.forEach((s) => {
      const q = overviewSearch(s, new URLSearchParams("other=1"));
      const back = parseOverviewState(new URLSearchParams(q), overviewPrefs(s));
      expect(back).toEqual(s);
      expect(q).not.toMatch(/group|archived|hide/);
      expect(new URLSearchParams(q).get("other")).toBe("1");
    });
  });
  test("defaults give a clean URL", () => {
    // view options never go in the URL; old links that have them: ignored
    const options: OverviewState = {
      project: null,
      under: null,
      group: true,
      archived: true,
      hideInactive: true,
    };
    expect(overviewSearch(options)).toBe("");
    expect(
      parseOverviewState(new URLSearchParams("group=project&archived=1")),
    ).toMatchObject({ group: true, archived: false, hideInactive: true });
    expect(overviewHref({})).toBe("/");
    expect(overviewHref({ project: A })).toBe("/?project=github.com%2Fyou%2Fa");
    expect(parseOverviewState(new URLSearchParams("project=&under="))).toEqual({
      project: null,
      under: null,
      group: true,
      archived: false,
      hideInactive: true,
    });
  });
});

describe("inactive projects", () => {
  test("no run that isn't over and nothing in needs you", () => {
    const runs = [
      run(1, "t/done", { project: "quiet", status: "done" }),
      run(2, "t/old-fail", { project: "quiet", status: "error" }), // aged out of needs you
      run(3, "t/a", { project: "busy", status: "done" }),
      run(4, "t/b", { project: "busy", status: "running" }),
      run(5, "t/new-fail", { project: "failed", status: "error" }),
      run(6, "t/lost", { project: "lost", status: "lost" }),
      run(7, "t/np", { status: "done" }),
    ];
    const needs = [runs[4]!];
    expect([...inactiveProjects(runs, needs)]).toEqual(["quiet"]);
  });
});

describe("filter composition", () => {
  test("project + under go to the server; no-project stays client-side", () => {
    expect(
      composeFilter(
        {
          project: A,
          under: "cc/x",
          group: false,
          archived: false,
          hideInactive: false,
        },
        { active: true },
      ),
    ).toEqual({ active: true, project: A, descendants_of: "cc/x" });
    expect(
      composeFilter(
        {
          project: NO_PROJECT,
          under: null,
          group: true,
          archived: false,
          hideInactive: true,
        },
        { active: true },
      ),
    ).toEqual({ active: true });
    expect(
      composeFilter(
        {
          project: null,
          under: null,
          group: false,
          archived: false,
          hideInactive: false,
        },
        { status: ["done"] },
      ),
    ).toEqual({ status: ["done"] });
  });
  test("client check: project, no project, and the focused subtree including its root", () => {
    const root = run(1, "cc/root", { project: A });
    const child = run(2, "s/child", { owner: "cc/root", project: A });
    const grand = run(3, "s/grand", { owner: "s/child", project: A });
    const other = run(4, "s/other", { project: A });
    const noProj = run(5, "s/np", { owner: "cc/root" });
    const byRef = new Map(
      [root, child, grand, other, noProj].map((r) => [r.run, r]),
    );
    const under = (r: RunSummary) => isDescendant(r, "cc/root", byRef);
    const st: OverviewState = {
      project: A,
      under: "cc/root",
      group: false,
      archived: false,
      hideInactive: true,
    };
    expect(
      [root, child, grand, other, noProj]
        .filter((r) => matchesState(st, r, under))
        .map((r) => r.id),
    ).toEqual([1, 2, 3]);
    const none: OverviewState = {
      project: NO_PROJECT,
      under: "cc/root",
      group: false,
      archived: false,
      hideInactive: false,
    };
    expect(
      [root, child, grand, other, noProj]
        .filter((r) => matchesState(none, r, under))
        .map((r) => r.id),
    ).toEqual([5]);
    expect(
      [root, other].filter((r) =>
        matchesState(
          {
            project: null,
            under: null,
            group: false,
            archived: false,
            hideInactive: true,
          },
          r,
        ),
      ).length,
    ).toBe(2);
  });
  test("isDescendant survives owner cycles", () => {
    const a = run(1, "a/a", { owner: "b/b" });
    const b = run(2, "b/b", { owner: "a/a" });
    expect(isDescendant(a, "z/z", new Map([a, b].map((r) => [r.run, r])))).toBe(
      false,
    );
  });
});

test("needs you: an open alert counts, archived never does", () => {
  const prio = priorityLookup([]);
  const now = Date.parse("2026-11-23T10:05:00Z");
  const runs = [
    run(1, "train/nan"),
    run(2, "claude-code/s", { status: "needs_input" }),
    run(3, "claude-code/old", {
      status: "needs_input",
      archived: true,
    }),
    run(4, "train/quiet-archived", { archived: true }),
  ];
  const alerted = new Set(["train/nan", "train/quiet-archived"]);
  const ids = needsYouSorted(runs, prio, now, false, alerted).map((r) => r.id);
  expect(ids.sort()).toEqual([1, 2]);
  expect(needsYouSorted(runs, prio, now).map((r) => r.id)).toEqual([2]);
});
