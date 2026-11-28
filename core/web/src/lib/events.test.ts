import { expect, test } from "bun:test";
import type { EventView } from "../gen/EventView";
import { describeEvent } from "./events";

const ev = (
  name: string | null,
  attrs?: EventView["attrs"],
  msg?: string,
): EventView => ({
  run: "s/r",
  ts: "2026-11-23T10:00:00Z",
  level: "info",
  name,
  msg: msg ?? null,
  ...(attrs ? { attrs } : {}),
});

test("status: badge, from, reason", () => {
  const d = describeEvent(
    ev("status", {
      status: "needs_input",
      from: "running",
      reason: "Permission: Bash",
    }),
  );
  expect([d.status, d.text, d.rest]).toEqual([
    "needs_input",
    "from running · Permission: Bash",
    null,
  ]);
  expect(
    describeEvent(ev("status", { status: "running", from: null, reason: null }))
      .text,
  ).toBe("first status");
});

test("attr_changed as key: from → to", () => {
  expect(
    describeEvent(
      ev("attr_changed", { key: "todo.current", from: "A", to: "B" }),
    ).text,
  ).toBe("todo.current: A → B");
  expect(
    describeEvent(
      ev("attr_changed", { key: "phase", from: null, to: "warmup" }),
    ).text,
  ).toBe("phase: ∅ → warmup");
});

test("exit with code and stderr tail", () => {
  const d = describeEvent(ev("exit", { code: 1, stderr_tail: "boom\nline 2" }));
  expect([d.text, d.block]).toEqual(["exited with code 1", "boom\nline 2"]);
  expect(
    describeEvent(ev("exit", { code: 0, stderr_tail: ["a", "b"] })).block,
  ).toBe("a\nb");
});

test("log uses the stream as its tag; tool_use; alert; reopened; counts", () => {
  expect(
    describeEvent(ev("log", { stream: "stderr" }, "warn: x")),
  ).toMatchObject({ tag: "stderr", text: "warn: x", rest: null });
  expect(
    describeEvent(ev("tool_use", { tool: "Bash", ms: 120 }, "cargo build"))
      .text,
  ).toBe("Bash: cargo build · 120 ms");
  expect(
    describeEvent(
      ev("alert", {
        alert: 3,
        rule: "agent needs me",
        state: "firing",
        acked: false,
      }),
    ).text,
  ).toBe("agent needs me firing");
  expect(describeEvent(ev("reopened", { from: "done" })).text).toBe(
    "reopened (was done)",
  );
  expect(
    describeEvent(ev("parse_errors", { lines: 3, samples: ["x", "y"] })).block,
  ).toBe("x\ny");
});

test("unknown names keep msg and attrs", () => {
  expect(describeEvent(ev("checkpoint", { path: "a" }, "saved"))).toMatchObject(
    { tag: "checkpoint", text: "saved", rest: { path: "a" } },
  );
});
