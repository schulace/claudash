import { describe, expect, test } from "bun:test";
import { cycleNext } from "./exhaustive";
import { nextTheme } from "./theme";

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

test("nextTheme cycles auto → frappe → latte → auto with the next icon", () => {
  expect(nextTheme("auto")).toEqual(["frappe", "☾"]);
  expect(nextTheme("frappe")).toEqual(["latte", "☀"]);
  expect(nextTheme("latte")).toEqual(["auto", "◐"]);
});
