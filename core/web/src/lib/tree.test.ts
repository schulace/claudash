import { expect, test } from "bun:test";
import type { RunSummary } from "../gen/RunSummary";
import { buildTree, isLaunched, stackRepeats } from "./tree";

let t = 0;
const run = (
  ref: string,
  status: RunSummary["status"],
  extra: Partial<RunSummary> = {},
) =>
  ({
    run: ref,
    status,
    title: null,
    owner: null,
    attrs: {},
    first_seen: new Date(1_000_000 + t++ * 1000).toISOString(),
    ...extra,
  }) as RunSummary;

test("a done launcher with a live job is launched; with only finished ones it isn't", () => {
  const tree = buildTree([
    run("movement/a", "done"),
    run("brandmask/a1", "queued", { owner: "movement/a" }),
    run("movement/b", "done"),
    run("brandmask/b1", "done", { owner: "movement/b" }),
    run("movement/c", "error"),
    run("brandmask/c1", "running", { owner: "movement/c" }),
  ]);
  const by = (r: string) => tree.find((n) => n.run.run === r)!;
  expect(isLaunched(by("movement/a"))).toBe(true);
  expect(isLaunched(by("movement/b"))).toBe(false);
  // A failure stays a failure.
  expect(isLaunched(by("movement/c"))).toBe(false);
});

test("repeats of a job stack under the newest; untitled runs and other sources don't", () => {
  const title = "DINO movement pruning";
  const tree = buildTree([
    run("movement/1", "done", { title }),
    run("movement/2", "done", { title }),
    run("other/3", "done", { title }),
    run("x/4", "running"),
    run("x/5", "running"),
    run("movement/6", "done", { title }),
  ]);
  const stacks = stackRepeats(tree).map((s) => [
    s.head.run.run,
    s.rest.map((n) => n.run.run),
  ]);
  expect(stacks).toEqual([
    ["movement/6", ["movement/2", "movement/1"]],
    ["x/5", []],
    ["x/4", []],
    ["other/3", []],
  ]);
});
