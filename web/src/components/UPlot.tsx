// Thin React wrapper around uPlot: create when `optsKey` changes, setData on
// data changes, follow the container's width.
import { useEffect, useRef } from "react";
import uPlot from "uplot";
import { ctp } from "../lib/theme";

export interface UPlotProps {
  /** Rebuild the chart when this changes (series set, axes, theme, ...). */
  optsKey: string;
  makeOpts: (width: number) => uPlot.Options;
  data: uPlot.AlignedData;
  height: number;
  className?: string;
}

export function UPlot({
  optsKey,
  makeOpts,
  data,
  height,
  className,
}: UPlotProps) {
  const box = useRef<HTMLDivElement>(null);
  const chart = useRef<uPlot | null>(null);
  const dataRef = useRef(data);
  dataRef.current = data;
  const makeRef = useRef(makeOpts);
  makeRef.current = makeOpts;

  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const width = Math.max(100, el.clientWidth);
    const u = new uPlot(
      { ...makeRef.current(width), width, height },
      dataRef.current,
      el,
    );
    chart.current = u;
    const ro = new ResizeObserver(() => {
      const w = Math.max(100, el.clientWidth);
      if (Math.abs(w - u.width) > 1) u.setSize({ width: w, height });
    });
    ro.observe(el);
    return () => {
      ro.disconnect();
      u.destroy();
      chart.current = null;
    };
  }, [optsKey, height]);

  useEffect(() => {
    chart.current?.setData(data);
  }, [data]);

  return <div ref={box} className={`min-w-0 ${className ?? ""}`} />;
}

/** Axis and grid styling from the live palette. */
export function themedAxis(extra: Partial<uPlot.Axis> = {}): uPlot.Axis {
  return {
    stroke: ctp("subtext1"),
    grid: { stroke: ctp("surface0"), width: 1 },
    ticks: { stroke: ctp("surface1"), width: 1, size: 4 },
    font: "11px system-ui, sans-serif",
    ...extra,
  };
}

/** Draw a vertical dashed line at x (in scale units) with a label. */
export function markerPlugin(
  getX: () => number | null,
  label: string,
  color: () => string,
): uPlot.Plugin {
  return {
    hooks: {
      draw: [
        (u) => {
          const x = getX();
          if (x === null) return;
          const min = u.scales.x?.min,
            max = u.scales.x?.max;
          if (min == null || max == null || x < min || x > max) return;
          const px = u.valToPos(x, "x", true);
          const ctx = u.ctx;
          ctx.save();
          ctx.strokeStyle = color();
          ctx.lineWidth = 1.5 * devicePixelRatio;
          ctx.setLineDash([5 * devicePixelRatio, 4 * devicePixelRatio]);
          ctx.beginPath();
          ctx.moveTo(px, u.bbox.top);
          ctx.lineTo(px, u.bbox.top + u.bbox.height);
          ctx.stroke();
          ctx.setLineDash([]);
          ctx.fillStyle = color();
          ctx.font = `${11 * devicePixelRatio}px system-ui, sans-serif`;
          ctx.textAlign =
            px > u.bbox.left + u.bbox.width - 60 * devicePixelRatio
              ? "right"
              : "left";
          ctx.fillText(
            label,
            px + (ctx.textAlign === "right" ? -4 : 4) * devicePixelRatio,
            u.bbox.top + 12 * devicePixelRatio,
          );
          ctx.restore();
        },
      ],
    },
  };
}
