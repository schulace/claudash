import { describe, expect, test } from "bun:test";
import type { ProgressDef } from "../gen/ProgressDef";
import {
  chainFrom,
  chainValues,
  estimate,
  fitWindowStart,
  progressHistory,
  suggestProgress,
  topBars,
  type Cols,
  type FracPoint,
} from "./progress";

const epoch: ProgressDef = {
  name: "epoch",
  current: "epoch",
  total: { from: "series", name: "epoch_total" },
};
const batch: ProgressDef = {
  name: "batch",
  current: "batch",
  total: { from: "const", value: 200 },
  within: "epoch",
  zero_based: true,
};

describe("fraction", () => {
  test("1-based outer with 0-based inner: (epoch − 1 + batch/batches) / epochs", () => {
    const v = chainValues(
      [epoch, batch],
      (n) => ({ epoch: 15, epoch_total: 30, batch: 100 })[n] ?? NaN,
    )!;
    expect(v[0]!.fraction).toBeCloseTo((14 + 0.5) / 30);
    expect(v[1]!.fraction).toBeCloseTo(0.5);
  });
  test("0-based outer: (epoch + batch/batches) / epochs", () => {
    const v = chainValues(
      [{ ...epoch, zero_based: true }, batch],
      (n) => ({ epoch: 15, epoch_total: 30, batch: 100 })[n] ?? NaN,
    )!;
    expect(v[0]!.fraction).toBeCloseTo(15.5 / 30);
  });
  test("leaf counters (todo.done / todo.total)", () => {
    const todo: ProgressDef = {
      name: "todo",
      current: "todo.done",
      total: { from: "series", name: "todo.total" },
      zero_based: true,
    };
    expect(
      chainValues(
        [todo],
        (n) => ({ "todo.done": 3, "todo.total": 7 })[n] ?? NaN,
      )![0]!.fraction,
    ).toBeCloseTo(3 / 7);
  });
  test("missing values or a zero total give null; fractions are clamped", () => {
    expect(chainValues([epoch], () => NaN)).toBeNull();
    expect(chainValues([epoch], (n) => (n === "epoch" ? 3 : 0))).toBeNull();
    expect(
      chainValues([{ ...epoch, zero_based: true }], (n) =>
        n === "epoch" ? 40 : 30,
      )![0]!.fraction,
    ).toBe(1);
  });
  test("chains follow `within`; top bars have no existing parent", () => {
    const orphan: ProgressDef = { ...batch, name: "x", within: "nope" };
    expect(topBars([epoch, batch, orphan]).map((d) => d.name)).toEqual([
      "epoch",
      "x",
    ]);
    expect(chainFrom([epoch, batch], epoch).map((d) => d.name)).toEqual([
      "epoch",
      "batch",
    ]);
  });
});

describe("history", () => {
  const cols = (pts: [number, number, number][]): Cols => ({
    ts_ms: pts.map((p) => p[0]),
    n: pts.map((p) => p[1]),
    v: pts.map((p) => p[2]),
  });
  test("lines series up by n with as-of values", () => {
    const s = new Map([
      [
        "epoch",
        cols([
          [0, 0, 1],
          [3000, 3, 2],
        ]),
      ],
      ["epoch_total", cols([[0, 0, 10]])], // sent once
      [
        "batch",
        cols([
          [0, 0, 0],
          [1000, 1, 100],
          [2000, 2, 150],
          [3000, 3, 0],
        ]),
      ],
    ]);
    const h = progressHistory([epoch, batch], s);
    expect(h.map((p) => p.t)).toEqual([0, 1000, 2000, 3000]);
    expect(h[1]!.f).toBeCloseTo(0.5 / 10);
    expect(h[3]!.f).toBeCloseTo(1 / 10);
  });
  test("restarts when an outer bar's current goes down (not the inner one)", () => {
    const s = new Map([
      [
        "epoch",
        cols([
          [0, 0, 5],
          [1000, 1, 6],
          [2000, 2, 1],
          [3000, 3, 1],
        ]),
      ],
      ["epoch_total", cols([[0, 0, 10]])],
      [
        "batch",
        cols([
          [0, 0, 150],
          [1000, 1, 10],
          [2000, 2, 0],
          [3000, 3, 50],
        ]),
      ],
    ]);
    const h = progressHistory([epoch, batch], s);
    expect(h.map((p) => p.t)).toEqual([2000, 3000]);
  });
  test("a single bar going down also restarts", () => {
    const todo: ProgressDef = {
      name: "t",
      current: "d",
      total: { from: "const", value: 5 },
      zero_based: true,
    };
    const h = progressHistory(
      [todo],
      new Map([
        [
          "d",
          cols([
            [0, 0, 3],
            [1, 1, 4],
            [2, 2, 0],
            [3, 3, 1],
          ]),
        ],
      ]),
    );
    expect(h.length).toBe(2);
  });
});

describe("estimate", () => {
  const line = (n: number, dt: number, rate: number, f0 = 0): FracPoint[] =>
    Array.from({ length: n }, (_, i) => ({ t: i * dt, f: f0 + i * dt * rate }));
  test("exact linear progress: ETA where the line hits 1, ~zero spread", () => {
    const pts = line(30, 1000, 1e-5); // 1% per second, reaches 0.29
    const now = pts[pts.length - 1]!.t;
    const e = estimate(pts, now)!;
    expect(e.rate).toBeCloseTo(1e-5, 12);
    expect(e.eta).toBeCloseTo(now + (1 - pts[pts.length - 1]!.f) / 1e-5, 3);
    expect(e.spread).toBeLessThan(1);
  });
  test("noise gives a spread", () => {
    const pts = line(40, 1000, 1e-5).map((p, i) => ({
      ...p,
      f: p.f + (i % 2 ? 0.002 : -0.002),
    }));
    const e = estimate(pts, 40_000)!;
    expect(e.spread).toBeGreaterThan(0);
    expect(e.remaining).toBeGreaterThan(0);
  });
  test("no ETA with fewer than 3 points or a rate ≤ 0", () => {
    expect(estimate(line(2, 1000, 1e-4))).toBeNull();
    expect(estimate(line(10, 1000, 0, 0.5))).toBeNull();
    expect(estimate(line(10, 1000, -1e-5, 0.5))).toBeNull();
  });
  test("window: last 10 minutes or 20 points, whichever covers more", () => {
    // 100 points 1 min apart: 10 min covers 11 points, 20 points cover more.
    expect(fitWindowStart(line(100, 60_000, 1e-7))).toBe(80);
    // 100 points 1 s apart: 10 min covers all of them.
    expect(fitWindowStart(line(100, 1000, 1e-7))).toBe(0);
  });
  test("recent points weigh more: a speed-up shows in the rate", () => {
    const slow = line(20, 10_000, 1e-6);
    const last = slow[slow.length - 1]!;
    const fast = Array.from({ length: 10 }, (_, i) => ({
      t: last.t + (i + 1) * 10_000,
      f: last.f + (i + 1) * 10_000 * 4e-6,
    }));
    const e = estimate([...slow, ...fast], fast[fast.length - 1]!.t)!;
    expect(e.rate).toBeGreaterThan(2e-6);
  });
  test("done: remaining 0", () => {
    const e = estimate([...line(5, 1000, 1e-4), { t: 5000, f: 1 }]);
    expect(e?.remaining).toBe(0);
  });
});

describe("suggestions", () => {
  test("X + X_total / total_X, tqdm X.n / X.total, todo.done / todo.total, with nesting", () => {
    const s = suggestProgress([
      "epoch",
      "epoch_total",
      "batch",
      "total_batch",
      "train.n",
      "train.total",
      "todo.done",
      "todo.total",
      "loss",
    ]);
    expect(s).toEqual([
      {
        name: "epoch",
        current: "epoch",
        total: { from: "series", name: "epoch_total" },
      },
      {
        name: "train",
        current: "train.n",
        total: { from: "series", name: "train.total" },
        zero_based: true,
      },
      {
        name: "todo",
        current: "todo.done",
        total: { from: "series", name: "todo.total" },
        zero_based: true,
      },
      {
        name: "batch",
        current: "batch",
        total: { from: "series", name: "total_batch" },
        within: "epoch",
      },
    ]);
  });
  test("nothing to suggest", () => {
    expect(suggestProgress(["loss", "lr"])).toEqual([]);
  });
});
