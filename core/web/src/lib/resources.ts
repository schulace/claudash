// Process metrics (design §7b, claudash-proto `ingest::stats`): the run page's
// "Resources" panel and the overview's tiny readout. Pure; unit-tested.
import type { MetricName } from "../gen/MetricName";
import type { Value } from "../gen/Value";
import { formatBytes } from "./views";
import { formatNumber, valueToNumber } from "./values";

/** Series the relay samples itself, kept apart from the app's own metrics. */
export const RESOURCE_PREFIXES = ["proc.", "gpu.", "host."] as const;

export function isResourceSeries(name: MetricName): boolean {
  return RESOURCE_PREFIXES.some((p) => name.startsWith(p));
}

export interface Readout {
  key: string;
  label: string;
  value: string;
  /** Smaller second line: peak, total, the other direction. */
  sub: string | null;
  /** Series for the sparkline. */
  series: MetricName;
}

type Latest = { [k: MetricName]: Value };

function num(latest: Latest, name: string): number | null {
  const v = latest[name];
  if (v === undefined) return null;
  const x = valueToNumber(v);
  return Number.isFinite(x) ? x : null;
}

export const fmtBytes = (x: number) => formatBytes(x);
export const fmtRate = (x: number) => `${formatBytes(x)}/s`;
export const fmtCores = (x: number) =>
  `${x < 10 ? x.toFixed(2).replace(/\.?0+$/, "") || "0" : formatNumber(x, 3)} cores`;
export const fmtPct = (x: number) => `${Math.round(x * 100)}%`;

/** GPU indexes present as `gpu.<i>.…`, sorted. */
export function gpuIndexes(latest: Latest): number[] {
  const indexes = Object.keys(latest)
    .map((k) => /^gpu\.(\d+)\./.exec(k))
    .filter((m) => m !== null)
    .map((m) => Number(m[1]));
  return [...new Set(indexes)].sort((a, b) => a - b);
}

/** The panel's tiles, only for values that exist. */
export function resourceReadouts(latest: Latest): Readout[] {
  const out: Readout[] = [];
  const rss = num(latest, "proc.rss_bytes");
  const peak = num(latest, "proc.rss_peak_bytes");
  if (rss !== null)
    out.push({
      key: "rss",
      label: "Memory (RSS)",
      value: fmtBytes(rss),
      sub: peak !== null ? `peak ${fmtBytes(peak)}` : null,
      series: "proc.rss_bytes",
    });
  const cpu = num(latest, "proc.cpu_cores");
  if (cpu !== null)
    out.push({
      key: "cpu",
      label: "CPU",
      value: fmtCores(cpu),
      sub: null,
      series: "proc.cpu_cores",
    });
  const rd = num(latest, "proc.read_bytes_per_s");
  const wr = num(latest, "proc.write_bytes_per_s");
  if (rd !== null || wr !== null)
    out.push({
      key: "disk",
      label: "Disk",
      value: `r ${fmtRate(rd ?? 0)}`,
      sub: `w ${fmtRate(wr ?? 0)}`,
      series: rd !== null ? "proc.read_bytes_per_s" : "proc.write_bytes_per_s",
    });
  const count = num(latest, "proc.count");
  if (count !== null)
    out.push({
      key: "count",
      label: "Processes",
      value: formatNumber(count),
      sub: null,
      series: "proc.count",
    });
  const gmem = num(latest, "gpu.proc_mem_bytes");
  if (gmem !== null)
    out.push({
      key: "gpumem",
      label: "GPU memory (this run)",
      value: fmtBytes(gmem),
      sub: null,
      series: "gpu.proc_mem_bytes",
    });
  const gpus = gpuIndexes(latest)
    .map((i) => gpuReadout(latest, i))
    .filter((r) => r !== null);
  return [...out, ...gpus];
}

/** GPU `i`'s tile: its utilisation, else its memory, else none. */
function gpuReadout(latest: Latest, i: number): Readout | null {
  const util = num(latest, `gpu.${i}.util`);
  const used = num(latest, `gpu.${i}.mem_used_bytes`);
  const total = num(latest, `gpu.${i}.mem_total_bytes`);
  if (util !== null)
    return {
      key: `gpu${i}`,
      label: `GPU ${i}`,
      value: fmtPct(util),
      sub:
        used !== null
          ? `${fmtBytes(used)}${total !== null ? ` / ${fmtBytes(total)}` : ""}`
          : null,
      series: `gpu.${i}.util`,
    };
  if (used !== null)
    return {
      key: `gpu${i}`,
      label: `GPU ${i} memory`,
      value: fmtBytes(used),
      sub: total !== null ? `of ${fmtBytes(total)}` : null,
      series: `gpu.${i}.mem_used_bytes`,
    };
  return null;
}

/** Overview row readout: `3.2 GiB · 2.5 cores`, or null without stats. */
export function compactReadout(latest: Latest): string | null {
  const rss = num(latest, "proc.rss_bytes");
  const cpu = num(latest, "proc.cpu_cores");
  if (rss === null && cpu === null) return null;
  return [
    rss !== null ? fmtBytes(rss) : null,
    cpu !== null ? fmtCores(cpu) : null,
  ]
    .filter(Boolean)
    .join(" · ");
}
