// Golden cases for the Rust port of the progress/ETA math (claudash-mcp).
//
// Runs the browser's implementation (core/web/src/lib/progress.ts) on ~30 varied
// inputs and writes inputs plus outputs to
// core/crates/claudash-mcp/tests/progress_cases.json. The Rust test
// `core/crates/claudash-mcp/tests/progress_golden.rs` checks its port against it, so
// the dashboard and agents agree on fractions and ETAs.
//
// Rerun after changing core/web/src/lib/progress.ts (deterministic: same output
// every time), then `cargo test -p claudash-mcp`:
//
//   bun tools/progress-fixtures.ts
//
// Encoding: series values are numbers or "NaN" / "Inf" / "-Inf" (JSON has no
// non-finite numbers); a missing estimate is null.
import type { ProgressDef } from "../core/web/src/gen/ProgressDef";
import {
  chainFrom,
  chainValues,
  estimate,
  progressHistory,
  suggestProgress,
  topBars,
  type Cols,
  type FracPoint,
} from "../core/web/src/lib/progress";

type Num = number | "NaN" | "Inf" | "-Inf";
const enc = (x: number): Num => (Number.isNaN(x) ? "NaN" : x === Infinity ? "Inf" : x === -Infinity ? "-Inf" : x);

// Deterministic noise (mulberry32).
function rng(seed: number) {
  return () => {
    seed |= 0;
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const T0 = 1_795_428_000_000; // 2026-11-23T10:00:00Z
const epoch: ProgressDef = { name: "epoch", current: "epoch", total: { from: "series", name: "epoch_total" } };
const epoch0: ProgressDef = { ...epoch, zero_based: true };
const batch: ProgressDef = { name: "batch", current: "batch", total: { from: "const", value: 200 }, within: "epoch", zero_based: true };
const step: ProgressDef = { name: "step", current: "step", total: { from: "const", value: 10 }, within: "batch", zero_based: true };
const todo: ProgressDef = { name: "todo", current: "todo.done", total: { from: "series", name: "todo.total" }, zero_based: true };
const single: ProgressDef = { name: "items", current: "items", total: { from: "const", value: 1000 }, zero_based: true };

type Series = { [name: string]: [number, number, number][] }; // [ts_ms, n, value]

interface PipelineCase {
  name: string;
  defs: ProgressDef[];
  series: Series;
  /** Latest values (defaults to each series' last value). */
  latest?: { [name: string]: number };
  now: number;
}

/** Points every `dt` ms for `count` messages; `f(i)` gives each series' value at message i (undefined = not sent). */
function gen(count: number, dt: number, f: (i: number) => { [k: string]: number | undefined }, start = T0): Series {
  const out: Series = {};
  for (let i = 0; i < count; i++) {
    const vals = f(i);
    for (const [k, v] of Object.entries(vals)) {
      if (v === undefined) continue;
      (out[k] ??= []).push([start + i * dt, i, v]);
    }
  }
  return out;
}

const lastT = (s: Series) => Math.max(...Object.values(s).flatMap((pts) => pts.map((p) => p[0])));

const pipeline: PipelineCase[] = [];
function add(name: string, defs: ProgressDef[], series: Series, nowOffset = 0, latest?: { [k: string]: number }) {
  pipeline.push({ name, defs, series, now: lastT(series) + nowOffset, ...(latest ? { latest } : {}) });
}

// Epoch counting, 1-based, steady.
add("epoch steady 1-based", [epoch], gen(30, 20_000, (i) => ({ epoch: 1 + Math.floor(i / 3), epoch_total: i === 0 ? 30 : undefined })));
// Nested epoch / batch (0-based inner, const total).
add(
  "nested epoch/batch",
  [epoch, batch],
  gen(60, 5_000, (i) => ({ epoch: 3 + Math.floor((i * 10) / 200), epoch_total: i === 0 ? 30 : undefined, batch: (i * 10) % 200 })),
  2_000,
);
add(
  "nested 0-based outer",
  [epoch0, batch],
  gen(60, 5_000, (i) => ({ epoch: Math.floor((i * 10) / 200), epoch_total: i === 0 ? 30 : undefined, batch: (i * 10) % 200 })),
);
// Defs in a different order: inner listed first.
add(
  "nested, inner listed first",
  [batch, epoch],
  gen(40, 5_000, (i) => ({ epoch: 1 + Math.floor((i * 20) / 200), epoch_total: 10, batch: (i * 20) % 200 })),
);
// Three levels.
add(
  "three levels epoch/batch/step",
  [epoch, batch, step],
  gen(80, 1_000, (i) => ({ epoch: 1 + Math.floor(i / 400), epoch_total: i === 0 ? 2 : undefined, batch: Math.floor(i / 10) % 200, step: i % 10 })),
);
// Claude Code todo list: jumps.
add(
  "todo list jumps",
  [todo],
  gen(12, 45_000, (i) => ({ "todo.done": Math.min(7, Math.floor(i / 2)), "todo.total": 7 })),
  30_000,
);
// Todo total grows mid-way.
add(
  "todo total grows",
  [todo],
  gen(16, 30_000, (i) => ({ "todo.done": Math.floor(i / 2), "todo.total": i < 8 ? 5 : 9 })),
);
// Outer bar goes down: history restarts.
add(
  "restart when outer goes down",
  [epoch, batch],
  gen(50, 4_000, (i) => {
    const j = i < 20 ? i + 100 : i - 20;
    return { epoch: 1 + Math.floor((j * 10) / 200), epoch_total: 30, batch: (j * 10) % 200 };
  }),
);
// Single bar goes down: restart.
add("restart single bar", [single], gen(30, 3_000, (i) => ({ items: i < 10 ? 500 + i * 20 : (i - 10) * 15 })));
// Inner wraps around (not a restart).
add("inner wraps (no restart)", [epoch, batch], gen(30, 2_000, (i) => ({ epoch: 1 + Math.floor((i * 25) / 200), epoch_total: 6, batch: (i * 25) % 200 })));
// Too few points.
add("two points only", [single], gen(2, 10_000, (i) => ({ items: i * 100 })));
add("three points", [single], gen(3, 10_000, (i) => ({ items: i * 100 })));
// Stalled: flat.
add("stalled flat", [single], gen(25, 10_000, () => ({ items: 420 })), 60_000);
// Stalled after progress: rate falls, ETA stretches.
add("stalls after progress", [single], gen(40, 10_000, (i) => ({ items: Math.min(i, 20) * 20 })), 5_000);
// Noisy but monotone (a decrease would restart a single bar).
{
  const r = rng(7);
  let acc = 0;
  add("noisy rate", [single], gen(60, 5_000, () => ({ items: (acc += 2 + r() * 12) })));
}
{
  const r = rng(11);
  add("noisy nested", [epoch, batch], gen(70, 3_000, (i) => ({ epoch: 1 + Math.floor((i * 7) / 200), epoch_total: 12, batch: Math.floor((i * 7 + r() * 3) % 200) })));
}
// Accelerating.
add("accelerating", [single], gen(40, 10_000, (i) => ({ items: 0.3 * i * i })));
// Decelerating.
add("decelerating", [single], gen(40, 10_000, (i) => ({ items: 400 * Math.sqrt(i) / Math.sqrt(39) })));
// Long history: window by time (10 min) covers more than 20 points.
add("long history, window by time", [single], gen(200, 15_000, (i) => ({ items: i * 4 })));
// Sparse: window by count (20 points span > 10 min).
add("sparse, window by count", [single], gen(40, 120_000, (i) => ({ items: i * 20 })));
// Finished: fraction 1, remaining 0.
add("finished", [single], gen(20, 5_000, (i) => ({ items: Math.min(1000, i * 60) })));
// Clamped above 1.
add("clamped above total", [epoch0], gen(10, 5_000, (i) => ({ epoch: 25 + i, epoch_total: 30 })));
// Non-finite values are skipped (as-of keeps the last finite).
add(
  "NaN values skipped",
  [single],
  gen(20, 5_000, (i) => ({ items: i % 4 === 3 ? NaN : i * 30 })),
  0,
  { items: NaN },
);
// Zero total: no values, no history.
add("zero total", [epoch], gen(10, 5_000, (i) => ({ epoch: i + 1, epoch_total: 0 })));
// Missing series: empty history.
add("missing total series", [epoch], gen(10, 5_000, (i) => ({ epoch: i + 1 })));
// Orphan `within`: it's a top bar.
add("orphan within is top", [{ ...batch, within: "nope" }], gen(20, 5_000, (i) => ({ batch: i * 9 })));
// Same timestamp, different n: one history point, last fraction wins.
{
  const s: Series = { items: [] };
  for (let i = 0; i < 12; i++) {
    s.items!.push([T0 + Math.floor(i / 2) * 10_000, i, i * 10]);
  }
  add("duplicate timestamps", [single], s);
}
// Series arrive in separate messages (different n) — as-of join.
{
  const s: Series = { epoch: [], epoch_total: [[T0, 0, 20]], batch: [] };
  for (let i = 0; i < 30; i++) {
    s.batch!.push([T0 + i * 4_000 + 1, 2 * i + 1, (i * 30) % 200]);
    if (i % 7 === 0) s.epoch!.push([T0 + i * 4_000, 2 * i, 1 + Math.floor((i * 30) / 200)]);
  }
  add("separate messages per series", [epoch, batch], s);
}
// "now" long after the last point.
add("stale now", [single], gen(30, 10_000, (i) => ({ items: i * 10 })), 3_600_000);

// Estimate-only cases on hand-made points.
const estimateCases: { name: string; points: FracPoint[]; now: number }[] = [
  { name: "exact line", points: Array.from({ length: 30 }, (_, i) => ({ t: T0 + i * 1000, f: i * 0.01 })), now: T0 + 29_000 },
  { name: "all same time", points: [{ t: T0, f: 0.1 }, { t: T0, f: 0.2 }, { t: T0, f: 0.3 }], now: T0 },
  { name: "decreasing", points: Array.from({ length: 10 }, (_, i) => ({ t: T0 + i * 1000, f: 0.9 - i * 0.05 })), now: T0 + 9000 },
  { name: "alternating noise", points: Array.from({ length: 40 }, (_, i) => ({ t: T0 + i * 1000, f: i * 0.005 + (i % 2 ? 0.003 : -0.003) })), now: T0 + 40_000 },
  { name: "empty", points: [], now: T0 },
];

// Suggestion cases.
const suggestCases: { name: string; names: string[] }[] = [
  { name: "epoch + batch totals", names: ["batch", "batch_total", "epoch", "epoch_total", "loss"] },
  { name: "total_ prefix", names: ["total_steps", "steps", "lr"] },
  { name: "tqdm and todo", names: ["todo.done", "todo.total", "it.n", "it.total", "loss.train"] },
  { name: "nested via tqdm under epoch", names: ["epoch", "epoch_total", "batch.n", "batch.total"] },
  { name: "nothing", names: ["loss", "proc.rss_bytes", "gpu.0.util"] },
];

function lastValues(s: Series): { [k: string]: number } {
  const out: { [k: string]: number } = {};
  for (const [k, pts] of Object.entries(s)) out[k] = pts[pts.length - 1]![2];
  return out;
}

const encEstimate = (e: ReturnType<typeof estimate>) => (e ? { ...e } : null);

const pipelineOut = pipeline.map((c) => {
  const tops = topBars(c.defs);
  const chain = tops[0] ? chainFrom(c.defs, tops[0]) : [];
  const latest = c.latest ?? lastValues(c.series);
  const values = chainValues(chain, (n) => latest[n] ?? NaN);
  const cols = new Map<string, Cols>();
  for (const [k, pts] of Object.entries(c.series)) cols.set(k, { ts_ms: pts.map((p) => p[0]), n: pts.map((p) => p[1]), v: pts.map((p) => p[2]) });
  const history = progressHistory(chain, cols);
  const est = estimate(history, c.now);
  return {
    name: c.name,
    input: {
      defs: c.defs,
      series: Object.fromEntries(
        Object.entries(c.series).map(([k, pts]) => [k, { ts_ms: pts.map((p) => p[0]), n: pts.map((p) => p[1]), v: pts.map((p) => enc(p[2])) }]),
      ),
      latest: Object.fromEntries(Object.entries(latest).map(([k, v]) => [k, enc(v)])),
      now: c.now,
    },
    expected: {
      tops: tops.map((d) => d.name),
      chain: chain.map((d) => d.name),
      values: values ? values.map((v) => ({ name: v.def.name, current: v.current, total: v.total, fraction: v.fraction })) : null,
      history,
      estimate: encEstimate(est),
    },
  };
});

const out = {
  generated_by: "tools/progress-fixtures.ts from core/web/src/lib/progress.ts",
  pipeline: pipelineOut,
  estimate: estimateCases.map((c) => ({ name: c.name, input: c, expected: encEstimate(estimate(c.points, c.now)) })),
  suggest: suggestCases.map((c) => ({ name: c.name, input: c.names, expected: suggestProgress(c.names) })),
};

const path = `${import.meta.dir}/../core/crates/claudash-mcp/tests/progress_cases.json`;
await Bun.write(path, JSON.stringify(out, null, 1) + "\n");
console.log(`wrote ${out.pipeline.length + out.estimate.length + out.suggest.length} cases to ${path}`);
