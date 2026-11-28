import { expect, test } from "bun:test";
import { needsYouLimit, typedHost } from "./Settings";

test("needs-you limit: a typed duration, 1 min to 48 h", () => {
  expect(needsYouLimit("90m")).toBe(90 * 60_000);
  expect(needsYouLimit("1h 30m")).toBe(90 * 60_000);
  expect(needsYouLimit("48h")).toBe(48 * 3_600_000);
  ["", "soon", "3 hours-ish", "30s", "49h"].forEach((t) =>
    expect(typeof needsYouLimit(t)).toBe("string"),
  );
});

test("typed hosts: bare, or the host of a URL", () => {
  expect(typedHost("Agents.Example.com")).toBe("agents.example.com");
  expect(typedHost("http://x.dev/a/b")).toBe("x.dev");
  expect(typedHost("not a host")).toBeNull();
});
