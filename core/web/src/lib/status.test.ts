import { expect, test } from "bun:test";
import type { RunSummary } from "../gen/RunSummary";
import {
  ALL_STATUSES,
  FINAL,
  NEEDS_YOU,
  isSystemRun,
  wantsYou,
} from "./status";

test("the server's own runs are system runs", () => {
  expect(isSystemRun({ run: "claudash/server" })).toBe(true);
  expect(isSystemRun({ run: "claudash-relay/pc" })).toBe(false);
  expect(isSystemRun({ run: "claude-code/s1" })).toBe(false);
});

const T0 = 1_000_000;
const DAY = 24 * 3_600_000;

const run = (status: RunSummary["status"], extra: Partial<RunSummary> = {}) =>
  ({
    run: "claude-code/s1",
    status,
    status_since: new Date(T0).toISOString(),
    attrs: { agent: true, turn_ended: true },
    ...extra,
  }) as RunSummary;

test("only the NEEDS_YOU states can want you", () => {
  const can = ALL_STATUSES.filter((s) => wantsYou(run(s), T0));
  expect([...can].sort()).toEqual([...NEEDS_YOU].sort());
});

test("idle wants you only for an agent whose turn ended", () => {
  expect(wantsYou(run("idle"), T0)).toBe(true);
  expect(wantsYou(run("idle", { attrs: {} }), T0)).toBe(false);
  // Not an agent (whatever its source): idle is just idle.
  expect(wantsYou(run("idle", { attrs: { turn_ended: true } }), T0)).toBe(
    false,
  );
});

test("errors and lost runs drop out after the age limit (3 h unless set)", () => {
  const H = 3_600_000;
  expect(wantsYou(run("error"), T0 + 3 * H - 1)).toBe(true);
  expect(wantsYou(run("lost"), T0 + 3 * H)).toBe(false);
  expect(wantsYou(run("error"), T0 + 3 * H, DAY)).toBe(true);
  expect(wantsYou(run("error"), T0 + DAY, DAY)).toBe(false);
  expect(wantsYou(run("needs_input"), T0 + 10 * DAY, H)).toBe(true);
});

test("done and error are final", () => {
  expect(ALL_STATUSES.filter((s) => FINAL[s])).toEqual(["error", "done"]);
});
