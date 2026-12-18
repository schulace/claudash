// Right-click a run's overview chart to choose the series it shows.
import { useState, type ReactNode } from "react";
import type { MetricName } from "../gen/MetricName";
import type { RunSummary } from "../gen/RunSummary";
import type { View } from "../gen/View";
import { useCommand } from "../api/hooks";
import { useViews } from "../lib/hooks";
import { splitRunRef } from "../lib/glob";
import {
  chartChoices,
  filterChoices,
  findView,
  formatValue,
  seriesViewOf,
  withPinned,
  type ResolvedView,
} from "../lib/views";
import { ErrorNote } from "./bits";
import { Button } from "./ui/button";
import { Input } from "./ui/input";
import { Floating, useContextMenu, type Pos } from "./Floating";

const MENU_W = 300;
/** Above this many series the list gets a search box. */
const SEARCH_FROM = 8;

type Target = "run" | "source";

/** The view scope each choice of "for" writes to. */
const SCOPE_OF: Record<Target, (r: RunSummary) => View["scope"]> = {
  run: (r) => ({ scope: "run", run: r.run }),
  source: (r) => ({ scope: "source", source: splitRunRef(r.run).source }),
};

/** How each choice of "for" reads, for a run of `source`. */
const TARGET_LABEL: Record<Target, (source: string) => string> = {
  run: () => "this run",
  source: (source) => `all ${source}`,
};

/** What clearing a choice falls back to. */
const CLEAR_HINT: Record<Target, (source: string) => string> = {
  run: (source) => `back to what all ${source} runs show`,
  source: () => "back to the automatic choice",
};

/**
 * Wraps the chart area of a run's row. With no chart yet, `children` is
 * null and a small "chart…" button stands in, so there's something to click.
 */
export function ChartPicker({
  r,
  view,
  children,
}: {
  r: RunSummary;
  view: ResolvedView | undefined;
  children: ReactNode;
}) {
  const menu = useContextMenu(MENU_W);
  const pinned = view?.pinned ?? null;
  const choices = chartChoices(r.latest, pinned);
  if (choices.length === 0 && !children) return null;
  return (
    <div
      {...menu.handlers}
      data-tip="right-click to choose what this chart shows"
      className="flex items-center"
    >
      {children ?? (
        <Button
          variant="link"
          size="sm"
          className="p-0 text-xs text-muted-foreground hover:text-text"
          onClick={(e) => {
            const b = e.currentTarget.getBoundingClientRect();
            menu.openAt(b.left, b.bottom + 4);
          }}
        >
          chart…
        </Button>
      )}
      {menu.pos && view && (
        <PickerPanel
          r={r}
          view={view}
          choices={choices}
          pos={menu.pos}
          onClose={menu.close}
        />
      )}
    </div>
  );
}

function PickerPanel({
  r,
  view,
  choices,
  pos,
  onClose,
}: {
  r: RunSummary;
  view: ResolvedView;
  choices: MetricName[];
  pos: Pos;
  onClose: () => void;
}) {
  const views = useViews();
  const cmd = useCommand();
  const source = splitRunRef(r.run).source;
  const saved = (t: Target) => findView(views, SCOPE_OF[t](r));
  // Start on the scope the current choice came from: this run's own, else all.
  const [target, setTarget] = useState<Target>(
    saved("run")?.pinned ? "run" : "source",
  );
  const [q, setQ] = useState("");
  const shown = filterChoices(choices, q);
  const current = saved(target)?.pinned ?? null;
  const pick = (name: MetricName | null) =>
    void cmd
      .run({
        cmd: "put_view",
        ...withPinned(saved(target), SCOPE_OF[target](r), name),
      })
      .then(onClose);
  return (
    <Floating pos={pos} width={MENU_W} onClose={onClose} label="chart series">
      <div className="flex items-center gap-1 px-3 pb-1.5 pt-1 text-xs">
        <span className="text-muted-foreground">show for</span>
        {(["run", "source"] as const).map((t) => (
          <Button
            key={t}
            size="sm"
            variant={target === t ? "default" : "outline"}
            className="px-2 py-0.5 text-xs"
            aria-pressed={target === t}
            onClick={() => setTarget(t)}
          >
            {TARGET_LABEL[t](source)}
          </Button>
        ))}
      </div>
      {choices.length > SEARCH_FROM && (
        <Input
          autoFocus
          className="mx-3 mb-1 w-auto text-sm"
          placeholder={`search ${choices.length} series`}
          aria-label="search series"
          value={q}
          onChange={(e) => setQ(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && shown[0] && pick(shown[0])}
        />
      )}
      <div className="min-h-0 flex-1 overflow-y-auto">
        {shown.map((name) => (
          <button
            key={name}
            role="menuitemradio"
            aria-checked={name === view.pinned}
            className="flex w-full cursor-pointer items-baseline justify-between gap-2 border-0 bg-transparent px-3 py-1 text-left hover:bg-surface0 disabled:opacity-50"
            disabled={cmd.pending}
            onClick={() => pick(name)}
          >
            <span className="min-w-0 truncate">
              <span className="inline-block w-4 text-blue">
                {name === view.pinned ? "✓" : ""}
              </span>
              {name}
            </span>
            <span className="shrink-0 text-xs tabular-nums text-muted-foreground">
              {formatValue(r.latest[name], seriesViewOf(view, name))}
            </span>
          </button>
        ))}
        {shown.length === 0 && (
          <div className="px-3 py-1 text-xs text-muted-foreground">
            no series match
          </div>
        )}
      </div>
      {current && (
        <button
          className="mt-1 cursor-pointer border-0 border-t border-surface1 bg-transparent px-3 pt-1.5 text-left text-xs text-muted-foreground hover:text-text"
          disabled={cmd.pending}
          onClick={() => pick(null)}
          data-tip={CLEAR_HINT[target](source)}
        >
          clear the choice for {TARGET_LABEL[target](source)} ({current})
        </button>
      )}
      <div className="px-3 empty:hidden">
        <ErrorNote error={cmd.error} />
      </div>
    </Floating>
  );
}
