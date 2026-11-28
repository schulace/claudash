import { describe, expect, test } from "bun:test";
import type { View } from "../gen/View";
import {
  chartChoices,
  cleanFieldName,
  filterChoices,
  formatBytes,
  formatValue,
  guessDisplay,
  resolveView,
  seriesViewOf,
  tsUnitToMs,
  withPinned,
  withSeriesView,
} from "./views";
import { formatNumber, valueToNumber } from "./values";
import {
  formatDuration,
  parseDuration,
  parseTs,
  toDurationString,
} from "./time";
import { buildTree } from "./tree";
import { needsYou } from "./status";
import type { RunSummary } from "../gen/RunSummary";

describe("display", () => {
  const now = Date.UTC(2026, 10, 23, 10, 0, 0);
  test("number with unit and scale", () => {
    expect(
      formatValue(1234, { display: { as: "number" }, unit: "img/s" }),
    ).toBe("1,234 img/s");
    expect(formatValue(2.5, { display: { as: "number" }, scale: 1000 })).toBe(
      "2,500",
    );
    expect(formatNumber(0.000123)).toBe("1.23e-4");
    expect(formatNumber(3.14159)).toBe("3.142");
  });
  test("timestamp units", () => {
    expect(tsUnitToMs(1_795_428_000, "unix_s")).toBe(1_795_428_000_000);
    expect(tsUnitToMs(1_795_428_000_000_000, "unix_us")).toBe(
      1_795_428_000_000,
    );
    expect(tsUnitToMs(1_795_428_000_000_000_000, "unix_ns")).toBe(
      1_795_428_000_000,
    );
    const s = formatValue(
      now / 1000,
      { display: { as: "timestamp", unit: "unix_s" } },
      now,
    );
    expect(s).toMatch(/\d\d:00:00/);
  });
  test("duration, bytes, percent", () => {
    expect(formatValue(90, { display: { as: "duration", unit: "s" } })).toBe(
      "1m 30s",
    );
    expect(formatValue(250, { display: { as: "duration", unit: "ms" } })).toBe(
      "250ms",
    );
    expect(formatValue(1536, { display: { as: "bytes" } })).toBe("1.50 KiB");
    expect(formatBytes(7.2e9)).toBe("6.71 GiB");
    expect(formatValue(0.42, { display: { as: "percent" } })).toBe("42%");
    expect(formatValue(42, { display: { as: "percent" }, scale: 0.01 })).toBe(
      "42%",
    );
  });
  test("non-finite and bool values", () => {
    expect(formatValue("NaN", undefined)).toBe("NaN");
    expect(formatValue("-Inf", undefined)).toBe("-∞");
    expect(formatValue(true, undefined)).toBe("true");
    expect(valueToNumber(true)).toBe(1);
  });
  test("cleanFieldName follows the default rule", () => {
    expect(cleanFieldName("imgs/s")).toBe("imgs.s");
    expect(cleanFieldName("loss train")).toBe("loss_train");
    expect(cleanFieldName("a//b")).toBe("a.b");
  });
});

describe("resolveView", () => {
  const src: View = {
    scope: { scope: "source", source: "train" },
    x_axis: { x: "step" },
    series: {
      loss: { display: { as: "number" }, label: "Loss" },
      lr: { display: { as: "number" }, log_scale: true },
    },
    pinned: "loss",
  };
  const run: View = {
    scope: { scope: "run", run: "train/a" },
    x_axis: { x: "n" },
    series: { loss: { display: { as: "number" }, label: "L" } },
  };
  test("run overrides source per series; source fills the rest", () => {
    const v = resolveView([src, run], "train/a", ["loss", "lr"]);
    expect(v.x_axis).toEqual({ x: "n" });
    expect(v.series.loss?.label).toBe("L");
    expect(v.series.lr?.log_scale).toBe(true);
    expect(v.pinned).toBe("loss");
    expect(v.from).toMatchObject({
      source: true,
      run: true,
      pinnedGuessed: false,
    });
  });
  test("no views: defaults are guesses", () => {
    const now = 1_795_428_000_000;
    const v = resolveView(
      [],
      "train/b",
      ["epoch", "epoch_total", "loss", "time"],
      { time: now / 1000 },
      now,
    );
    expect(v.x_axis).toEqual({ x: "time" });
    expect(v.from.progressGuessed).toBe(true);
    expect(v.progress[0]?.name).toBe("epoch");
    expect(v.pinned).toBe("loss");
    expect(v.from.pinnedGuessed).toBe(true);
    expect(seriesViewOf(v, "time")?.display).toEqual({
      as: "timestamp",
      unit: "unix_s",
    });
  });
  test("guessDisplay picks the unix unit by magnitude, and only for time-like names", () => {
    const now = 1_795_428_000_000;
    expect(guessDisplay("ts", now, now)?.display).toEqual({
      as: "timestamp",
      unit: "unix_ms",
    });
    expect(guessDisplay("loss", now / 1000, now)).toBeNull();
    expect(guessDisplay("gpu.mem_bytes", 1, now)?.display).toEqual({
      as: "bytes",
    });
  });
  test("withSeriesView adds, replaces and removes", () => {
    const scope = { scope: "source" as const, source: "x" };
    const v1 = withSeriesView(undefined, scope, "a", {
      display: { as: "bytes" },
    });
    expect(v1).toEqual({
      scope,
      x_axis: { x: "time" },
      series: { a: { display: { as: "bytes" } } },
    });
    expect(withSeriesView(v1, scope, "a", null).series).toEqual({});
  });
});

describe("time", () => {
  test("RFC 3339 with nanoseconds and offsets", () => {
    expect(parseTs("2026-11-23T10:00:00.123456789Z")).toBe(
      Date.UTC(2026, 10, 23, 10, 0, 0, 123),
    );
    expect(parseTs("2026-11-23T11:00:00+01:00")).toBe(
      Date.UTC(2026, 10, 23, 10, 0, 0),
    );
  });
  test("humantime durations", () => {
    expect(parseDuration("1h 30m")).toBe(5_400_000);
    expect(parseDuration("250ms")).toBe(250);
    expect(parseDuration("2days 3h")).toBe(2 * 86_400_000 + 3 * 3_600_000);
    expect(parseDuration("30")).toBeNaN();
    expect(toDurationString(5_400_000)).toBe("1h 30m");
    expect(formatDuration(65_000)).toBe("1m 05s");
  });
});

const run = (
  id: number,
  ref: string,
  owner: string | null,
  status: RunSummary["status"] = "running",
  since = "2026-11-23T10:00:00Z",
): RunSummary => ({
  id,
  run: ref,
  title: null,
  title_by_user: false,
  owner,
  project: null,
  archived: false,
  archived_at: null,
  waiting_on: null,
  dismissed: false,
  lock: null,
  status,
  status_since: since,
  reason: null,
  first_seen: `2026-11-23T0${id}:00:00Z`,
  last_seen: since,
  n: 0,
  attrs: {},
  latest: {},
});

describe("tree and needs-you", () => {
  test("nests under owners; missing owners become roots that remember them", () => {
    const t = buildTree([
      run(1, "cc/a", null),
      run(2, "s/x", "cc/a"),
      run(3, "s/y", "s/x"),
      run(4, "s/z", "cc/gone"),
    ]);
    expect(t.map((n) => n.run.run)).toEqual(["s/z", "cc/a"]);
    expect(t[0]!.orphanOf).toBe("cc/gone");
    expect(t[1]!.children[0]!.children[0]!.run.run).toBe("s/y");
  });
  test("host: shown on roots, and on children only when it changes", () => {
    const on = (r: ReturnType<typeof run>, host: string) => ({
      ...r,
      attrs: { host },
    });
    const t = buildTree([
      on(run(1, "cc/a", null), "PC"),
      on(run(2, "s/x", "cc/a"), "pc"),
      run(3, "s/y", "s/x"),
      on(run(4, "s/z", "s/x"), "laptop"),
    ]);
    const a = t[0]!;
    const x = a.children[0]!;
    expect(a.host).toBe("PC");
    expect(x.host).toBeNull(); // same machine, any case
    const kids = Object.fromEntries(x.children.map((n) => [n.run.run, n.host]));
    expect(kids).toEqual({ "s/y": null, "s/z": "laptop" });
  });
  test("owner cycles don't hang or drop runs", () => {
    const t = buildTree([run(1, "a/a", "b/b"), run(2, "b/b", "a/a")]);
    expect(t.length + t.reduce((s, n) => s + n.children.length, 0)).toBe(2);
  });
  test("needs-you: the right states, oldest first, old errors dropped", () => {
    const now = Date.parse("2026-11-23T12:00:00Z");
    const list = needsYou(
      [
        {
          ...run(1, "claude-code/1", null, "idle", "2026-11-23T11:00:00Z"),
          attrs: { agent: true, turn_ended: true },
        },
        // a session just opened, no turn ended yet: waits without needing you
        run(7, "claude-code/fresh", null, "idle", "2026-11-23T08:00:00Z"),
        run(6, "train/idle", null, "idle", "2026-11-23T09:00:00Z"), // idle only counts for agents
        run(2, "a/2", null, "needs_input", "2026-11-23T10:00:00Z"),
        run(3, "a/3", null, "running"),
        run(4, "a/4", null, "error", "2026-11-20T10:00:00Z"),
        run(5, "a/5", null, "lost", "2026-11-23T11:30:00Z"),
      ],
      now,
    );
    expect(list.map((r) => r.id)).toEqual([2, 1, 5]);
  });
});

describe("chart picker", () => {
  test("choices are the numeric series, plus the current one", () => {
    const latest = { loss: 0.2, "gpu.util": 87, done: true, step: 3 };
    // true / false chart as 1 / 0.
    expect(chartChoices(latest, null)).toEqual([
      "done",
      "gpu.util",
      "loss",
      "step",
    ]);
    expect(chartChoices(latest, "old.metric")).toContain("old.metric");
  });
  test("search matches every word, any case", () => {
    const names = ["proc.rss_bytes", "proc.cpu", "train.loss", "val.loss"];
    expect(filterChoices(names, "LOSS")).toEqual(["train.loss", "val.loss"]);
    expect(filterChoices(names, "val loss")).toEqual(["val.loss"]);
    expect(filterChoices(names, "  ")).toEqual(names);
  });
  test("setting and clearing keeps the rest of the view", () => {
    const scope = { scope: "run" as const, run: "train/a" };
    const v: View = {
      scope,
      x_axis: { x: "n" },
      series: { loss: { display: { as: "number" }, label: "L" } },
      pinned: "loss",
    };
    expect(withPinned(v, scope, "lr")).toEqual({ ...v, pinned: "lr" });
    const cleared = withPinned(v, scope, null);
    expect(cleared.pinned).toBeUndefined();
    expect(cleared.series).toEqual(v.series);
    expect(withPinned(undefined, scope, "lr")).toEqual({
      scope,
      x_axis: { x: "time" },
      pinned: "lr",
    });
  });
});
