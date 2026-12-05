import { expect, test } from "bun:test";
import { ALL_STATUSES, FINAL, isActive, isSystemRun } from "./status";

test("the server's own runs are system runs", () => {
  expect(isSystemRun({ run: "claudash/server" })).toBe(true);
  expect(isSystemRun({ run: "claudash-relay/pc" })).toBe(false);
  expect(isSystemRun({ run: "claude-code/s1" })).toBe(false);
});

// Written by the server's own code (`cargo test -p claudash-proto
// --features ts`), so this copy can't drift from `RunStatus::is_final`.
test("final statuses are the server's", async () => {
  const facts = (await Bun.file(
    `${import.meta.dir}/../gen/status_facts.json`,
  ).json()) as Record<string, { final: boolean }>;
  expect([...ALL_STATUSES].sort() as string[]).toEqual(
    Object.keys(facts).sort(),
  );
  for (const s of ALL_STATUSES)
    expect([s, FINAL[s]]).toEqual([s, facts[s]!.final]);
});

test("active: not archived and not final", () => {
  expect(isActive({ status: "lost", archived: false })).toBe(true);
  expect(isActive({ status: "error", archived: false })).toBe(false);
  expect(isActive({ status: "running", archived: true })).toBe(false);
});
