// Views (design §5.3): client-side display rules applied to all data.
import type { View } from "../gen/View";
import type { SeriesView } from "../gen/SeriesView";
import type { Display } from "../gen/Display";
import type { TsUnit } from "../gen/TsUnit";
import type { DurUnit } from "../gen/DurUnit";
import type { XAxis } from "../gen/XAxis";
import type { ProgressDef } from "../gen/ProgressDef";
import type { MetricName } from "../gen/MetricName";
import type { RunRef } from "../gen/RunRef";
import type { Value } from "../gen/Value";
import { splitRunRef } from "./glob";
import { formatClock, formatDuration } from "./time";
import { formatNumber, valueToNumber } from "./values";
import { suggestProgress } from "./progress";

export const NUMBER: Display = { as: "number" };

export function tsUnitToMs(x: number, unit: TsUnit): number {
  switch (unit) {
    case "unix_s":
      return x * 1e3;
    case "unix_ms":
      return x;
    case "unix_us":
      return x / 1e3;
    case "unix_ns":
      return x / 1e6;
    case "rfc3339":
      // A number can't be RFC 3339; read it as unix seconds (the common case).
      return x * 1e3;
  }
}

export function durUnitToMs(x: number, unit: DurUnit): number {
  switch (unit) {
    case "ns":
      return x / 1e6;
    case "us":
      return x / 1e3;
    case "ms":
      return x;
    case "s":
      return x * 1e3;
  }
}

export function formatBytes(x: number): string {
  if (!Number.isFinite(x)) return formatNumber(x);
  const units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
  // The largest unit that keeps the number ≥ 1.
  const i = Math.max(
    0,
    units.findLastIndex((_, k) => Math.abs(x) >= 1024 ** k),
  );
  const v = Math.abs(x) / 1024 ** i;
  const s = i === 0 ? String(Math.round(v)) : v.toFixed(sigDecimals(v));
  return `${x < 0 ? "-" : ""}${s} ${units[i]}`;
}

/** Decimals for about three significant digits: 1.23, 12.3, 123. */
function sigDecimals(v: number): number {
  if (v < 10) return 2;
  if (v < 100) return 1;
  return 0;
}

/** The value after `scale` (the number charts plot). */
export function scaled(x: number, sv: SeriesView | undefined): number {
  return sv?.scale != null ? x * sv.scale : x;
}

/**
 * Format an already-scaled value per its display. `percent` treats the
 * value as a fraction (0.42 → 42%); set `scale: 0.01` for 0–100 values.
 */
export function formatScaled(
  x: number,
  sv: SeriesView | undefined,
  now = Date.now(),
): string {
  const d = sv?.display ?? NUMBER;
  // "/s" hugs the number ("40 MiB/s"); other units get a space ("3.2 cores").
  const unit = sv?.unit
    ? sv.unit.startsWith("/")
      ? sv.unit
      : ` ${sv.unit}`
    : "";
  if (!Number.isFinite(x)) return formatNumber(x);
  switch (d.as) {
    case "number":
      return formatNumber(x) + unit;
    case "timestamp":
      return formatClock(tsUnitToMs(x, d.unit), now, true);
    case "duration":
      return formatDuration(durUnitToMs(x, d.unit));
    case "bytes":
      return formatBytes(x) + unit;
    case "percent":
      return `${formatNumber(x * 100, 3)}%`;
  }
}

/** Format a raw stored value through its series view (scale, then display). */
export function formatValue(
  v: Value | number | undefined,
  sv: SeriesView | undefined,
  now = Date.now(),
): string {
  if (v === undefined) return "–";
  if (typeof v === "boolean") return String(v);
  const x = typeof v === "number" ? v : valueToNumber(v);
  return formatScaled(scaled(x, sv), sv, now);
}

export function seriesLabel(
  name: MetricName,
  sv: SeriesView | undefined,
): string {
  return sv?.label || name;
}

/** Field name → metric name, the way the default ingest rule cleans it (`/` → `.`, others → `_`). */
export function cleanFieldName(field: string): MetricName {
  const s = field
    .replace(/\//g, ".")
    .replace(/[^A-Za-z0-9_.-]/g, "_")
    .replace(/\.{2,}/g, ".")
    .replace(/^\.+|\.+$/g, "");
  return (
    s
      .split(".")
      .map((p) => p || "_")
      .join(".") || "_"
  );
}

// ------------------------------------------------------------ resolution

export interface ResolvedView {
  x_axis: XAxis;
  series: { [name: MetricName]: SeriesView };
  progress: ProgressDef[];
  pinned: MetricName | null;
  /** Where things came from, to label defaults as guesses in the UI. */
  from: {
    source: boolean;
    run: boolean;
    progressGuessed: boolean;
    pinnedGuessed: boolean;
  };
  /** Display rules guessed from values (not saved); shown as guesses. */
  guessed: { [name: MetricName]: SeriesView };
}

export function findView(
  views: readonly View[],
  scope: View["scope"],
): View | undefined {
  return views.find((v) =>
    scope.scope === "source"
      ? v.scope.scope === "source" && v.scope.source === scope.source
      : v.scope.scope === "run" && v.scope.run === scope.run,
  );
}

/** Guess a display for a series from its name and latest value. Never saved automatically. */
export function guessDisplay(
  name: MetricName,
  latest: Value | undefined,
  now = Date.now(),
): SeriesView | null {
  const x = valueToNumber(latest);
  const leaf = name.split(".").pop() ?? name;
  if (
    Number.isFinite(x) &&
    /^(time|ts|timestamp|t|wall|wall_time|.*_time|.*_at)$/.test(leaf)
  ) {
    const nowS = now / 1000;
    const units: [TsUnit, number][] = [
      ["unix_s", 1],
      ["unix_ms", 1e3],
      ["unix_us", 1e6],
      ["unix_ns", 1e9],
    ];
    // The unit that puts it within five years of now.
    const unit = units.find(
      ([, f]) => Math.abs(x / f - nowS) < 5 * 365 * 86400,
    )?.[0];
    if (unit) return { display: { as: "timestamp", unit } };
  }
  return defaultDisplay(name);
}

/**
 * Default display rules by series name (design §7b), used when no view
 * rule exists and shown as guesses: `*_bytes_per_s` → bytes "/s",
 * `*_bytes` → bytes, `*_cores` → "cores", `*.util` → percent,
 * `*_per_s` → "/s".
 */
export function defaultDisplay(name: MetricName): SeriesView | null {
  if (/_bytes_per_s$/.test(name))
    return { display: { as: "bytes" }, unit: "/s" };
  if (/_bytes$/.test(name)) return { display: { as: "bytes" } };
  if (/_cores(_total)?$/.test(name))
    return { display: { as: "number" }, unit: "cores" };
  if (/(^|\.)util$/.test(name)) return { display: { as: "percent" } };
  if (/_per_s$/.test(name)) return { display: { as: "number" }, unit: "/s" };
  if (/(^|[._])(bytes|mem|memory|rss|vram)($|[._])/.test(name))
    return { display: { as: "bytes" } };
  if (/(^|[._])(lr|learning_rate)$/.test(name))
    return { display: NUMBER, log_scale: true };
  return null;
}

/** Merge the source view and the run view (run wins), then add guesses for what neither says. */
export function resolveView(
  views: readonly View[],
  run: RunRef,
  seriesNames: readonly MetricName[],
  latest: { [k: MetricName]: Value } = {},
  now = Date.now(),
): ResolvedView {
  const { source } = splitRunRef(run);
  const sv = findView(views, { scope: "source", source });
  const rv = findView(views, { scope: "run", run });
  const series = { ...(sv?.series ?? {}), ...(rv?.series ?? {}) };
  let progress = rv?.progress?.length ? rv.progress : (sv?.progress ?? []);
  let progressGuessed = false;
  const names = Array.from(new Set([...seriesNames, ...Object.keys(latest)]));
  if (progress.length === 0) {
    progress = suggestProgress(names);
    progressGuessed = progress.length > 0;
  }
  let pinned = rv?.pinned ?? sv?.pinned ?? null;
  let pinnedGuessed = false;
  if (!pinned) {
    pinned = guessPinned(names, progress);
    pinnedGuessed = pinned !== null;
  }
  const guessed: { [k: string]: SeriesView } = Object.fromEntries(
    names
      .filter((n) => !series[n])
      .map((n) => [n, guessDisplay(n, latest[n], now)] as const)
      .filter((e): e is readonly [string, SeriesView] => e[1] !== null),
  );
  return {
    x_axis: rv?.x_axis ?? sv?.x_axis ?? { x: "time" },
    series,
    progress,
    pinned,
    from: { source: !!sv, run: !!rv, progressGuessed, pinnedGuessed },
    guessed,
  };
}

/** The view for a series: saved rules first, then guesses. */
export function seriesViewOf(
  v: ResolvedView,
  name: MetricName,
): SeriesView | undefined {
  return v.series[name] ?? v.guessed[name];
}

function guessPinned(
  names: readonly MetricName[],
  progress: readonly ProgressDef[],
): MetricName | null {
  const used = new Set(
    progress.flatMap((p) => [
      p.current,
      p.total.from === "series" ? p.total.name : "",
    ]),
  );
  const pref =
    names.find((n) => /(^|\.)loss$/.test(n)) ??
    names.find((n) => /loss/.test(n));
  if (pref) return pref;
  return (
    names.find(
      (n) => !used.has(n) && !/(^|\.)(time|ts|timestamp|lr)$/.test(n),
    ) ?? null
  );
}

/** Return a copy of `view` (or a new one for `scope`) with one series' rule changed. */
export function withSeriesView(
  view: View | undefined,
  scope: View["scope"],
  name: MetricName,
  sv: SeriesView | null,
): View {
  const base: View = view ?? { scope, x_axis: { x: "time" } };
  const series = { ...(base.series ?? {}) };
  if (sv) series[name] = sv;
  else delete series[name];
  return { ...base, series };
}

// ------------------------------------------------------------ chart picker

/** The series a run's overview chart can show: those with a numeric latest value, by name. */
export function chartChoices(
  latest: { [k: MetricName]: Value },
  pinned: MetricName | null,
): MetricName[] {
  const names = Object.keys(latest).filter((k) =>
    Number.isFinite(valueToNumber(latest[k])),
  );
  if (pinned && !names.includes(pinned)) names.push(pinned);
  return names.sort((a, b) => a.localeCompare(b));
}

/** Names containing every space-separated word of `q` (any case). */
export function filterChoices(
  names: readonly MetricName[],
  q: string,
): MetricName[] {
  const words = q.toLowerCase().split(/\s+/).filter(Boolean);
  return names.filter((n) => {
    const l = n.toLowerCase();
    return words.every((w) => l.includes(w));
  });
}

/** `view` (or a new one for `scope`) with its chart series set, or cleared with `null`. */
export function withPinned(
  view: View | undefined,
  scope: View["scope"],
  name: MetricName | null,
): View {
  const { pinned: _, ...base } = view ?? { scope, x_axis: { x: "time" } };
  return name ? { ...base, pinned: name } : base;
}
