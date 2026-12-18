import { useMemo } from "react";
import type { RunRef } from "../gen/RunRef";
import type { MetricName } from "../gen/MetricName";
import type { SeriesView } from "../gen/SeriesView";
import { useWatch } from "../api/hooks";
import { normalize } from "../lib/align";
import { formatValue, scaled } from "../lib/views";

const W = 120;
const H = 28;

/** A value as plotted: scaled, and on a log axis its log (NaN if ≤ 0). */
function plotY(v: number, sv: SeriesView | undefined): number {
  const y = scaled(v, sv);
  if (!sv?.log_scale) return y;
  return y > 0 ? Math.log10(y) : NaN;
}

/** Tiny SVG line of one series over the whole run (server-bucketed). */
export function Sparkline({
  run,
  name,
  sv,
}: {
  run: RunRef;
  name: MetricName;
  sv: SeriesView | undefined;
}) {
  const w = useWatch({ q: "series", run, names: [name], max_points: 120 });
  const s = w.data?.series.find((x) => x.name === name);
  const { path, last } = useMemo(() => {
    if (!s) return { path: "", last: undefined as number | undefined };
    const n = normalize(s);
    const pts = n.v
      .map((v, i): [number, number] => [n.ts_ms[i]!, plotY(v, sv)])
      .filter(([, y]) => Number.isFinite(y));
    if (pts.length < 2) return { path: "", last: n.v[n.v.length - 1] };
    const x0 = pts[0]![0],
      x1 = pts[pts.length - 1]![0];
    const y0 = pts.reduce((m, [, y]) => Math.min(m, y), Infinity);
    const y1 = pts.reduce((m, [, y]) => Math.max(m, y), -Infinity);
    const sx = (x: number) => (x1 > x0 ? ((x - x0) / (x1 - x0)) * W : W / 2);
    const sy = (y: number) =>
      y1 > y0 ? H - 2 - ((y - y0) / (y1 - y0)) * (H - 4) : H / 2;
    const d = pts
      .map(
        ([x, y], i) =>
          `${i ? "L" : "M"}${sx(x).toFixed(1)},${sy(y).toFixed(1)}`,
      )
      .join("");
    return { path: d, last: n.v[n.v.length - 1] };
  }, [s, sv]);
  return (
    <div
      className="flex shrink-0 items-center gap-2"
      data-tip={`${name} (latest ${formatValue(last, sv)})`}
    >
      <svg
        width={W}
        height={H}
        viewBox={`0 0 ${W} ${H}`}
        className="block"
        aria-hidden
      >
        {path && (
          <path
            d={path}
            fill="none"
            stroke="rgb(var(--ctp-sapphire))"
            strokeWidth={1.5}
            strokeLinejoin="round"
          />
        )}
      </svg>
      <div className="w-20 truncate text-right text-xs tabular-nums text-subtext1">
        <div className="truncate text-[10px] text-muted-foreground">
          {sv?.label || name}
        </div>
        {formatValue(last, sv)}
      </div>
    </div>
  );
}
