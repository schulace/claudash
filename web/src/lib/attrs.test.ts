import { expect, test } from "bun:test";
import { attrText, runGoal } from "./attrs";

test("runGoal: a trimmed, non-empty string", () => {
  expect(runGoal({ goal: "  Ship the docs pass.  " })).toBe(
    "Ship the docs pass.",
  );
  expect(runGoal({})).toBeNull();
  for (const bad of ["", "   ", 42, true, null, ["x"], { a: "x" }])
    expect(runGoal({ goal: bad as never })).toBeNull();
});

test("attrText", () => {
  expect(attrText(" a ")).toBe("a");
  expect(attrText(undefined)).toBeNull();
  expect(attrText(0)).toBeNull();
});
