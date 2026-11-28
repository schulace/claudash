import { describe, expect, test } from "bun:test";
import { cycleNext } from "./exhaustive";
import { THEME_ICON, nextTheme } from "./theme";

describe("cycleNext", () => {
  test("steps forward and wraps around", () => {
    const xs: [string, ...string[]] = ["a", "b", "c"];
    expect(cycleNext(xs, "a")).toBe("b");
    expect(cycleNext(xs, "c")).toBe("a");
  });

  test("starts at the first element for an unknown value", () => {
    expect(cycleNext(["a", "b"], "z")).toBe("a");
  });
});

test("nextTheme cycles auto → frappe → latte → auto", () => {
  expect(nextTheme("auto")).toBe("frappe");
  expect(nextTheme("frappe")).toBe("latte");
  expect(nextTheme("latte")).toBe("auto");
});

test("each theme has its own icon (the button shows the current one)", () => {
  expect(THEME_ICON).toEqual({ auto: "◐", frappe: "☾", latte: "☀" });
});
