import { describe, expect, test } from "bun:test";
import type { EventView } from "../gen/EventView";
import {
  DEFAULT_LOGS,
  eventKey,
  logsHref,
  logsPrefs,
  logsQuery,
  logsSearch,
  mergeEvents,
  newerThan,
  parseLogsState,
  type LogsState,
} from "./logs";

describe("logs state", () => {
  const filters = {
    level: "warn",
    source: "train-*",
    children: true,
    name: "exit",
    text: "cuda error",
  } as const;
  test("the URL holds what you look at; filters come from React state", () => {
    const s: LogsState = {
      ...filters,
      project: "github.com/you/a",
      run: "train/a/b?c",
    };
    const q = logsSearch(s, new URLSearchParams("x=1"));
    expect(new URLSearchParams(q).get("x")).toBe("1");
    expect(parseLogsState(new URLSearchParams(q), logsPrefs(s))).toEqual(s);
  });
  test("filters never go in the URL", () => {
    const s: LogsState = { ...DEFAULT_LOGS, ...filters, run: "s/r" };
    expect(logsSearch(s)).toBe("run=s%2Fr");
    expect(logsHref({})).toBe("/logs");
    expect(logsHref({ run: "s/r" })).toBe("/logs?run=s%2Fr");
    // old links with filter params: ignored
    expect(parseLogsState(new URLSearchParams("level=warn&q=x"))).toEqual(
      DEFAULT_LOGS,
    );
  });
});

describe("logs query", () => {
  test("every filter maps onto the cross-run EventQuery", () => {
    expect(
      logsQuery(
        {
          level: "info",
          project: "p",
          source: "train-*",
          run: "s/r",
          children: true,
          name: "exit",
          text: "  boom ",
        },
        100,
        "2026-11-23T10:00:00Z",
      ),
    ).toEqual({
      q: "events",
      run: "s/r",
      descendants: true,
      project: "p",
      source: "train-*",
      min_level: "info",
      name: "exit",
      text: "boom",
      before: "2026-11-23T10:00:00Z",
      limit: 100,
    });
  });
  test("no filters: all runs; descendants never without a run; blank text dropped", () => {
    expect(
      logsQuery({ ...DEFAULT_LOGS, children: true, text: "   " }, 300),
    ).toEqual({ q: "events", limit: 300 });
  });
});

describe("merging pages and the live tail", () => {
  const ev = (ts: string, msg: string, run = "s/r"): EventView => ({
    run,
    ts,
    level: "info",
    name: "log",
    msg,
  });
  test("dedupes, keeps newest first, and caps", () => {
    const a = [
      ev("2026-11-23T10:00:02Z", "b"),
      ev("2026-11-23T10:00:01Z", "a"),
    ];
    const live = [
      ev("2026-11-23T10:00:03Z", "c"),
      ev("2026-11-23T10:00:02Z", "b"),
    ];
    const m = mergeEvents(a, live);
    expect(m.map((e) => e.msg)).toEqual(["c", "b", "a"]);
    expect(
      mergeEvents(m, [ev("2026-11-23T09:59:00Z", "older")]).map((e) => e.msg),
    ).toEqual(["c", "b", "a", "older"]);
    expect(mergeEvents(m, live)).toBe(m); // nothing new: the same array
    expect(mergeEvents([], m, 2).map((e) => e.msg)).toEqual(["c", "b"]);
  });
  test("new rows above a frozen view are counted", () => {
    const m = [
      ev("2026-11-23T10:00:03Z", "c"),
      ev("2026-11-23T10:00:02Z", "b"),
      ev("2026-11-23T10:00:01Z", "a"),
    ];
    expect(newerThan(m, eventKey(m[1]!))).toBe(1);
    expect(newerThan(m, null)).toBe(0);
    expect(newerThan(m, "gone")).toBe(0);
  });
});
