import { expect, test } from "bun:test";
import type { ResourceView } from "../gen/ResourceView";
import { lockText, resourceKey, scopeText } from "./locks";

test("lock text says what it waits for, and where it is in line", () => {
  const at = "2026-11-24T03:00:00Z";
  const waiting = (position: number | null) => ({
    resource: "gpu0",
    scope: { scope: "global" } as const,
    holding: false,
    since: at,
    position,
  });
  expect(lockText(waiting(1))).toBe("waiting for gpu0 · next in line");
  expect(lockText(waiting(3))).toBe("waiting for gpu0 · #3 in line");
  expect(lockText(waiting(null))).toBe("waiting for gpu0");
  expect(
    lockText({
      resource: "gpu0",
      scope: { scope: "global" },
      holding: true,
      since: at,
      position: null,
    }),
  ).toBe("holds gpu0");
});

const view = (name: string, scope: ResourceView["scope"]): ResourceView => ({
  name,
  scope,
  capacity: 1,
  holders: [],
  queue: [],
});

test("resource key separates machines, scope text names them", () => {
  expect(resourceKey(view("gpu0", { scope: "global" }))).toBe("gpu0");
  expect(resourceKey(view("gpu0", { scope: "machine", host: "chef" }))).toBe(
    "gpu0@chef",
  );
  expect(scopeText({ scope: "machine", host: "chef" })).toBe("@chef");
  expect(scopeText({ scope: "global" })).toBe("global");
});
