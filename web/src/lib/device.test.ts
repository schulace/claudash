import { describe, expect, test } from "bun:test";
import { runHost, sameHost, thisDevice } from "./device";

describe("thisDevice", () => {
  test("a choice made in Settings wins", () => {
    expect(thisDevice("my-mac", "localhost", "DESKTOP-1")).toBe("my-mac");
  });
  test("over loopback, the browser is on the server's machine", () => {
    ["localhost", "127.0.0.1", "[::1]"].forEach((h) =>
      expect(thisDevice(null, h, "DESKTOP-1")).toBe("DESKTOP-1"),
    );
  });
  test("over the LAN it's unknown", () => {
    expect(thisDevice(null, "192.168.1.16", "DESKTOP-1")).toBeNull();
  });
});

test("runHost: the host attr, else the project location's host", () => {
  expect(runHost({ host: "DESKTOP-1", project_loc: "other:c:/x" })).toBe(
    "DESKTOP-1",
  );
  expect(runHost({ project_loc: "desktop-1:c:/users/me/x" })).toBe("desktop-1");
  expect(runHost({ project_loc: "nohost" })).toBeNull();
  expect(runHost({})).toBeNull();
});

test("sameHost ignores case, and unknown never matches", () => {
  expect(sameHost("DESKTOP-1", "desktop-1")).toBe(true);
  expect(sameHost("my-mac", "desktop-1")).toBe(false);
  expect(sameHost(null, "desktop-1")).toBe(false);
  expect(sameHost(null, null)).toBe(false);
});
