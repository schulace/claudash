import { useMemo, useRef } from "react";
import type uPlot from "uplot";
import type { XAxis } from "../gen/XAxis";
import type { SeriesView } from "../gen/SeriesView";
import { align, ema, forLog, type Norm } from "../lib/align";
import { formatScaled, scaled, seriesLabel, tsUnitToMs } from "../lib/views";
import { formatNumber } from "../lib/values";
import { ctp, type Flavor } from "../lib/theme";
import { formatClock } from "../lib/time";
import { UPlot, markerPlugin, themedAxis } from "./UPlot";

export interface ChartX {
  axis: XAxis;
  /** The x series (for `x: series`). */
  norm?: Norm;
  view?: SeriesView;
}

/** Whether the x-axis shows wall-clock time (uPlot time scale, seconds). */
export function xIsTime(x: ChartX): boolean {
  return (
    x.axis.x === "time" ||
    (x.axis.x === "series" && x.view?.display.as === "timestamp")
  );
}

function xTransform(x: ChartX): ((v: number) => number) | undefined {
  if (x.axis.x !== "series") return undefined;
  const d = x.view?.display;
  if (d?.as === "timestamp")
    return (v) => tsUnitToMs(scaled(v, x.view), d.unit) / 1000;
  return (v) => scaled(v, x.view);
}

export function xLabel(x: ChartX): string {
  switch (x.axis.x) {
    case "time":
      return "time";
    case "n":
      return "message n";
    case "step":
      return "step";
    case "series":
      return seriesLabel(x.axis.name, x.view);
  }
}

export interface SeriesChartProps {
  norm: Norm;
  sv: SeriesView | undefined;
  x: ChartX;
  smoothing: number;
  log: boolean;
  syncKey: string;
  color: string;
  flavor: Flavor;
  /** Projected finish time (ms), drawn as a vertical marker on time axes. */
  finishAt: number | null;
  height?: number;
}

export function SeriesChart({
  norm,
  sv,
  x,
  smoothing,
  log,
  syncKey,
  color,
  flavor,
  finishAt,
  height = 180,
}: SeriesChartProps) {
  const time = xIsTime(x);
  const data = useMemo((): uPlot.AlignedData => {
    const a = align(x.axis, [norm], x.norm, { xTransform: xTransform(x) });
    let y = a.ys[0]!.map((v) => (v === null ? null : scaled(v, sv)));
    if (log) y = forLog(y);
    if (smoothing > 0) return [a.x, y, ema(y, smoothing)];
    return [a.x, y];
  }, [norm, sv, x, smoothing, log]);

  const finishS = finishAt !== null && time ? finishAt / 1000 : null;
  const finRef = useRef(finishS);
  finRef.current = finishS;
  const label = seriesLabel(norm.name, sv);
  const optsKey = `${norm.name}|${JSON.stringify(x.axis)}|${smoothing > 0}|${log}|${flavor}|${syncKey}|${finishS !== null}|${JSON.stringify(sv ?? {})}|${color}`;

  const makeOpts = (): uPlot.Options => {
    const fmtY = (v: number | null) => (v === null ? "–" : formatScaled(v, sv));
    const fmtX = (v: number | null) => {
      if (v === null) return "–";
      if (time) return formatClock(v * 1000, Date.now(), true);
      if (x.axis.x === "series") return formatScaled(v, x.view);
      return formatNumber(v);
    };
    const series: uPlot.Series[] = [
      { label: xLabel(x), value: (_u, v) => fmtX(v) },
      smoothing > 0
        ? {
            label: `${label} (raw)`,
            stroke: color.replace(")", " / 0.3)"),
            width: 1,
            value: (_u, v) => fmtY(v),
            points: { show: false },
          }
        : {
            label,
            stroke: color,
            width: 1.5,
            value: (_u, v) => fmtY(v),
            points: { show: false },
            spanGaps: true,
          },
    ];
    if (smoothing > 0)
      series.push({
        label,
        stroke: color,
        width: 1.75,
        value: (_u, v) => fmtY(v),
        points: { show: false },
        spanGaps: true,
      });
    return {
      width: 400,
      height,
      cursor: { sync: { key: syncKey }, points: { size: 6 } },
      legend: { show: true, live: true },
      scales: {
        x: {
          time,
          ...(finishS !== null
            ? {
                range: (_u, min, max): uPlot.Range.MinMax => {
                  const span = max - min;
                  const f = finRef.current;
                  return [
                    min,
                    f !== null && f > max && f - max <= span
                      ? f + span * 0.02
                      : max,
                  ];
                },
              }
            : {}),
        },
        y: log ? { distr: 3 } : {},
      },
      axes: [
        themedAxis(
          time ? {} : { values: (_u, splits) => splits.map((v) => fmtX(v)) },
        ),
        themedAxis({
          size: 60,
          values: (_u, splits) => splits.map((v) => fmtY(v)),
        }),
      ],
      series,
      plugins:
        finishS !== null
          ? [
              markerPlugin(
                () => finRef.current,
                "finish ≈",
                () => ctp("green"),
              ),
            ]
          : [],
    };
  };

  return (
    <UPlot optsKey={optsKey} makeOpts={makeOpts} data={data} height={height} />
  );
}
