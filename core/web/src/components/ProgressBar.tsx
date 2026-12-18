import type { ProgressState } from "../lib/hooks";
import { formatClock, formatEta, formatSpread } from "../lib/time";
import { formatNumber } from "../lib/values";
import type { JsonValue } from "../gen/serde_json/JsonValue";
import { Guess } from "./bits";

/** `epoch 15/30 · 52% · ~42 min (±5 min) · done ≈ 14:20` */
export function progressText(
  p: ProgressState,
  now = Date.now(),
): { head: string; eta: string | null } {
  const v = p.values?.[0];
  if (!v)
    return {
      head: `${p.chain[0]?.name ?? "progress"}: no data yet`,
      eta: null,
    };
  const pct = `${Math.floor(v.fraction * 100)}%`;
  const head = `${v.def.name} ${formatNumber(v.current)}/${formatNumber(v.total)} · ${pct}`;
  const e = p.estimate;
  if (!e) return { head, eta: null };
  if (e.remaining <= 0) return { head, eta: "done" };
  const spread = e.spread > 0 ? ` (${formatSpread(e.spread)})` : "";
  return {
    head,
    eta: `${formatEta(e.remaining)}${spread} · done ≈ ${formatClock(e.eta, now)}`,
  };
}

/** The current item's text, e.g. Claude Code's `todo.current` attr. */
export function currentItem(
  p: ProgressState,
  attrs: { [k: string]: JsonValue },
): string | null {
  const cur = p.chain[0]?.current;
  if (!cur) return null;
  const prefix = cur.includes(".") ? cur.slice(0, cur.lastIndexOf(".")) : cur;
  const v = attrs[`${prefix}.current`];
  return typeof v === "string" ? v : null;
}

export function ProgressBar({
  p,
  attrs,
  guessed,
  compact = false,
}: {
  p: ProgressState;
  attrs: { [k: string]: JsonValue };
  guessed?: boolean;
  compact?: boolean;
}) {
  const t = progressText(p);
  const frac = p.values?.[0]?.fraction ?? 0;
  const inner = p.values?.[1];
  const item = currentItem(p, attrs);
  return (
    <div className="min-w-0">
      <div
        className="relative h-2 overflow-hidden rounded bg-surface0"
        role="progressbar"
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={Math.round(frac * 100)}
      >
        <div
          className="absolute inset-y-0 left-0 rounded bg-blue"
          style={{ width: `${frac * 100}%` }}
        />
        {inner && !compact && (
          <div
            className="absolute bottom-0 left-0 h-[2px] bg-teal"
            style={{ width: `${inner.fraction * 100}%` }}
            data-tip={`${inner.def.name}`}
          />
        )}
      </div>
      <div className="mt-1 flex flex-wrap gap-x-2 text-xs text-subtext1">
        <span className="tabular-nums">{t.head}</span>
        {t.eta && <span className="tabular-nums">· {t.eta}</span>}
        {inner && !compact && (
          <span className="tabular-nums text-muted-foreground">
            · {inner.def.name} {formatNumber(inner.current)}/
            {formatNumber(inner.total)}
          </span>
        )}
        {guessed && (
          <Guess title="progress bar guessed from series names; save one on the Fields page" />
        )}
      </div>
      {item && (
        <div className="mt-0.5 truncate text-xs text-muted-foreground">
          {item}
        </div>
      )}
    </div>
  );
}
