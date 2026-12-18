import { useMemo, useRef } from "react";
import type uPlot from "uplot";
import type { Estimate, FracPoint } from "../lib/progress";
import { ctp, type Flavor } from "../lib/theme";
import { formatClock } from "../lib/time";
import { UPlot, themedAxis } from "./UPlot";

/**
 * Fraction over time, with a dashed projection to 100% at the ETA and a
 * band for the ± spread.
 */
export function ProgressChart({
  history,
  est,
  flavor,
  syncKey,
  height = 160,
}: {
  history: FracPoint[];
  est: Estimate | null;
  flavor: Flavor;
  syncKey: string;
  height?: number;
}) {
  const data = useMemo(
    (): uPlot.AlignedData => [
      history.map((p) => p.t / 1000),
      history.map((p) => p.f * 100),
    ],
    [history],
  );
  const estRef = useRef(est);
  estRef.current = est;
  const lastRef = useRef(history[history.length - 1]);
  lastRef.current = history[history.length - 1];

  const makeOpts = (): uPlot.Options => ({
    width: 400,
    height,
    cursor: { sync: { key: syncKey }, points: { size: 6 } },
    legend: { show: false },
    scales: {
      x: {
        time: true,
        range: (_u, min, max): uPlot.Range.MinMax => {
          const e = estRef.current;
          if (!e || e.remaining <= 0) return [min, max];
          const span = Math.max(60, max - min);
          const end = (e.eta + e.spread) / 1000;
          return [
            min,
            Math.min(Math.max(max, end + span * 0.03), max + 3 * span),
          ];
        },
      },
      y: { range: [0, 100] },
    },
    axes: [
      themedAxis(),
      themedAxis({ size: 44, values: (_u, s) => s.map((v) => `${v}%`) }),
    ],
    series: [
      {},
      {
        label: "progress",
        stroke: ctp("blue"),
        width: 2,
        fill: ctp("blue", 0.08),
        points: { show: false },
      },
    ],
    plugins: [
      {
        hooks: {
          draw: [
            (u) => {
              const e = estRef.current;
              const last = lastRef.current;
              if (!e || !last || e.remaining <= 0) return;
              const ctx = u.ctx;
              const X = (t: number) => u.valToPos(t / 1000, "x", true);
              const Y = (f: number) => u.valToPos(f * 100, "y", true);
              ctx.save();
              ctx.beginPath();
              ctx.rect(u.bbox.left, u.bbox.top, u.bbox.width, u.bbox.height);
              ctx.clip();
              // Band: from the last point to 100% at eta ± spread.
              ctx.fillStyle = ctp("green", 0.15);
              ctx.beginPath();
              ctx.moveTo(X(last.t), Y(last.f));
              ctx.lineTo(X(e.eta - e.spread), Y(1));
              ctx.lineTo(X(e.eta + e.spread), Y(1));
              ctx.closePath();
              ctx.fill();
              // Dashed projection.
              ctx.strokeStyle = ctp("green");
              ctx.lineWidth = 1.5 * devicePixelRatio;
              ctx.setLineDash([6 * devicePixelRatio, 4 * devicePixelRatio]);
              ctx.beginPath();
              ctx.moveTo(X(last.t), Y(last.f));
              ctx.lineTo(X(e.eta), Y(1));
              ctx.stroke();
              ctx.setLineDash([]);
              ctx.fillStyle = ctp("green");
              ctx.font = `${11 * devicePixelRatio}px system-ui, sans-serif`;
              ctx.textAlign = "right";
              ctx.fillText(
                `≈ ${formatClock(e.eta)}`,
                X(e.eta) - 4 * devicePixelRatio,
                Y(1) + 14 * devicePixelRatio,
              );
              ctx.restore();
            },
          ],
        },
      },
    ],
  });

  if (history.length < 2)
    return (
      <div className="py-6 text-center text-xs text-muted-foreground">
        Not enough recent points for a chart yet.
      </div>
    );
  return (
    <UPlot
      optsKey={`progress|${flavor}|${syncKey}`}
      makeOpts={makeOpts}
      data={data}
      height={height}
    />
  );
}
