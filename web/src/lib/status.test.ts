import { expect, test } from "bun:test";
import { isSystemRun } from "./status";

test("the server's own runs are system runs", () => {
  expect(isSystemRun({ run: "claudash/server" })).toBe(true);
  expect(isSystemRun({ run: "claudash-relay/pc" })).toBe(false);
  expect(isSystemRun({ run: "claude-code/s1" })).toBe(false);
});
