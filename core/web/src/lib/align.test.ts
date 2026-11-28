import { describe, expect, test } from "bun:test";
import type { SeriesData } from "../gen/SeriesData";
import { align, ema, forLog, lastAtOrBefore, normalize } from "./align";

const raw = (
  name: string,
  pts: [number, number, number | null, number][],
): SeriesData => ({
  shape: "raw",
  run: "s/r",
  name,
  ts_us: pts.map((p) => p[0] * 1000),
  n: pts.map((p) => p[1]),
  step: pts.map((p) => p[2]),
  value: pts.map((p) => p[3]),
});

describe("normalize", () => {
  test("raw: ms times, non-finite strings to numbers", () => {
    const n = normalize({
      shape: "raw",
      run: "s/r",
      name: "a",
      ts_us: [1_000_000],
      n: [0],
      step: [null],
      value: ["NaN"],
    });
    expect(n.ts_ms).toEqual([1000]);
    expect(Number.isNaN(n.v[0])).toBe(true);
  });
  test("buckets use last_n and avg or last", () => {
    const b: SeriesData = {
      shape: "buckets",
      run: "s/r",
      name: "a",
      width: "10s",
      ts_us: [0, 10_000_000],
      count: [2, 3],
      min: [1, 2],
      max: [3, 4],
      avg: [2, 3],
      last: [3, 4],
      last_n: [5, 9],
    };
    expect(normalize(b).v).toEqual([2, 3]);
    expect(normalize(b, "last").v).toEqual([3, 4]);
    expect(normalize(b).n).toEqual([5, 9]);
    expect(normalize(b).bucketed).toBe(true);
  });
});

describe("align", () => {
  const loss = normalize(
    raw("loss", [
      [1000, 0, null, 1],
      [2000, 1, 10, 0.5],
      [3000, 2, 20, 0.25],
    ]),
  );
  const acc = normalize(
    raw("acc", [
      [2000, 1, 10, 0.7],
      [4000, 3, null, 0.9],
    ]),
  );
  test("time: union of timestamps (seconds), nulls where a series has no point", () => {
    const a = align({ x: "time" }, [loss, acc]);
    expect(a.x).toEqual([1, 2, 3, 4]);
    expect(a.ys[0]).toEqual([1, 0.5, 0.25, null]);
    expect(a.ys[1]).toEqual([null, 0.7, null, 0.9]);
  });
  test("n", () => {
    expect(align({ x: "n" }, [loss, acc]).x).toEqual([0, 1, 2, 3]);
  });
  test("step falls back to n", () => {
    const a = align({ x: "step" }, [loss]);
    expect(a.x).toEqual([0, 10, 20]);
  });
  test("series: matched by n, as-of for sparse x series, transformed", () => {
    const clock = normalize(
      raw("time", [
        [1000, 0, null, 1_700_000_000],
        [3000, 2, null, 1_700_000_002],
      ]),
    );
    const a = align({ x: "series", name: "time" }, [loss], clock, {
      xTransform: (v) => v - 1_700_000_000,
    });
    // n=1 has no clock point: uses the one at n=0, so it lands on x=0 and wins over n=0's value.
    expect(a.x).toEqual([0, 2]);
    expect(a.ys[0]).toEqual([0.5, 0.25]);
  });
  test("series x-axis works on buckets (last_n)", () => {
    const xb: SeriesData = {
      shape: "buckets",
      run: "s/r",
      name: "epoch",
      width: "10s",
      ts_us: [0, 1],
      count: [1, 1],
      min: [1, 2],
      max: [1, 2],
      avg: [1, 2],
      last: [1, 2],
      last_n: [0, 2],
    };
    const a = align(
      { x: "series", name: "epoch" },
      [loss],
      normalize(xb, "last"),
    );
    expect(a.x).toEqual([1, 2]);
  });
  test("x series without points before the first y point drops it", () => {
    const late = normalize(raw("e", [[3000, 2, null, 7]]));
    expect(align({ x: "series", name: "e" }, [loss], late).x).toEqual([7]);
  });
});

test("lastAtOrBefore", () => {
  expect(lastAtOrBefore([1, 3, 5], 0)).toBe(-1);
  expect(lastAtOrBefore([1, 3, 5], 3)).toBe(1);
  expect(lastAtOrBefore([1, 3, 5], 4)).toBe(1);
  expect(lastAtOrBefore([1, 3, 5], 9)).toBe(2);
});

describe("smoothing and log", () => {
  test("ema: weight 0 is identity; debiased start equals the first value; nulls kept", () => {
    expect(ema([1, 2, null, 3], 0)).toEqual([1, 2, null, 3]);
    const s = ema([4, null, 4, 4], 0.9);
    expect(s[0]).toBeCloseTo(4);
    expect(s[1]).toBeNull();
    expect(s[3]).toBeCloseTo(4);
    const t = ema([0, 10], 0.5);
    expect(t[1]!).toBeGreaterThan(0);
    expect(t[1]!).toBeLessThan(10);
  });
  test("forLog drops values ≤ 0", () => {
    expect(forLog([1, 0, -1, null, 2])).toEqual([1, null, null, null, 2]);
  });
});
