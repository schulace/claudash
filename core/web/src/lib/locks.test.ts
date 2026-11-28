import { expect, test } from "bun:test";
import { lockText } from "./locks";

test("lock text says what it waits for, and where it is in line", () => {
  const at = "2026-11-24T03:00:00Z";
  const waiting = (position: number | null) => ({
    resource: "gpu0",
    holding: false,
    since: at,
    position,
  });
  expect(lockText(waiting(1))).toBe("waiting for gpu0 · next in line");
  expect(lockText(waiting(3))).toBe("waiting for gpu0 · #3 in line");
  expect(lockText(waiting(null))).toBe("waiting for gpu0");
  expect(
    lockText({ resource: "gpu0", holding: true, since: at, position: null }),
  ).toBe("holds gpu0");
});
