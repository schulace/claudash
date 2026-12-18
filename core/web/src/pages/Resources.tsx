import type { LeaseView } from "../gen/LeaseView";
import type { ResourceView } from "../gen/ResourceView";
import { useCommand, useWatch } from "../api/hooks";
import { resourceKey, scopeText } from "../lib/locks";
import { useNow } from "../lib/hooks";
import { formatDuration, parseTs } from "../lib/time";
import { Button } from "../components/ui/button";
import {
  Card,
  Empty,
  ErrorNote,
  Loading,
  RunLink,
  Section,
} from "../components/bits";

function LeaseRow({
  l,
  now,
  onRelease,
  busy,
}: {
  l: LeaseView;
  now: number;
  onRelease: () => void;
  busy: boolean;
}) {
  const granted = l.state.state === "granted" ? l.state : null;
  return (
    <li className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-0.5 border-b border-surface0 py-1.5 text-sm">
      {l.state.state === "queued" && (
        <span className="w-6 text-right tabular-nums text-muted-foreground">
          #{l.state.position}
        </span>
      )}
      <RunLink run={l.holder} className="truncate" />
      <span className="rounded bg-surface0 px-1 text-xs">{l.mode}</span>
      {l.priority !== 0 && (
        <span className="text-xs text-muted-foreground">prio {l.priority}</span>
      )}
      {granted ? (
        <span className="text-xs tabular-nums">
          held {formatDuration(now - parseTs(granted.granted))} · fence{" "}
          {granted.fence}
          {l.expires && (
            <> · expires in {formatDuration(parseTs(l.expires) - now)}</>
          )}
        </span>
      ) : (
        <span className="text-xs font-medium tabular-nums">
          waiting {formatDuration(now - parseTs(l.requested))}
        </span>
      )}
      {l.note && (
        <span className="min-w-0 truncate font-mono text-xs text-muted-foreground">
          {l.note}
        </span>
      )}
      <Button
        size="sm"
        className="ml-auto"
        disabled={busy}
        onClick={onRelease}
        data-tip={granted ? "force-release this lease" : "cancel this request"}
      >
        {granted ? "release" : "cancel"}
      </Button>
    </li>
  );
}

function ResourceCard({ r, now }: { r: ResourceView; now: number }) {
  const cmd = useCommand();
  const release = (l: LeaseView) => {
    if (
      confirm(
        `Release lease ${l.id} on ${r.name} held by ${l.holder}? The holder isn't told.`,
      )
    )
      void cmd.run({ cmd: "release", lease: l.id });
  };
  const used = r.holders.length;
  const exclusive = r.holders.some((h) => h.mode === "exclusive");
  return (
    <Card>
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <h3 className="m-0 font-mono text-[15px] font-semibold select-text">
          {r.name}{" "}
          <span className="text-xs font-normal text-muted-foreground">
            {scopeText(r.scope)}
          </span>
        </h3>
        <span className="text-xs text-muted-foreground">
          {exclusive ? "exclusive" : `${used}/${r.capacity} used`} ·{" "}
          {r.queue.length} waiting
        </span>
      </div>
      <div className="mt-1 flex h-1.5 gap-0.5">
        {Array.from({ length: Math.max(r.capacity, 1) }, (_, i) => (
          <div
            key={i}
            className="flex-1 rounded"
            style={{
              background:
                i < used || exclusive
                  ? "rgb(var(--ctp-blue))"
                  : "rgb(var(--ctp-surface0))",
            }}
          />
        ))}
      </div>
      <div className="mt-2 text-xs font-semibold uppercase text-muted-foreground">
        Holders
      </div>
      {r.holders.length === 0 ? (
        <div className="text-sm text-muted-foreground">free</div>
      ) : (
        <ul className="m-0 list-none p-0">
          {r.holders.map((l) => (
            <LeaseRow
              key={l.id}
              l={l}
              now={now}
              onRelease={() => release(l)}
              busy={cmd.pending}
            />
          ))}
        </ul>
      )}
      {r.queue.length > 0 && (
        <>
          <div className="mt-2 text-xs font-semibold uppercase text-muted-foreground">
            Queue
          </div>
          <ul className="m-0 list-none p-0">
            {r.queue.map((l) => (
              <LeaseRow
                key={l.id}
                l={l}
                now={now}
                onRelease={() => release(l)}
                busy={cmd.pending}
              />
            ))}
          </ul>
        </>
      )}
      <ErrorNote error={cmd.error} />
    </Card>
  );
}

export function ResourcesPage() {
  const w = useWatch({ q: "resources" });
  const now = useNow(1000);
  if (w.loading && !w.data) return <Loading />;
  const list = (w.data?.resources ?? [])
    .slice()
    .sort((a, b) => resourceKey(a).localeCompare(resourceKey(b)));
  return (
    <Section title="Resources">
      <ErrorNote error={w.error} />
      {list.length === 0 ? (
        <Empty>
          No resources yet. They appear when declared in config or first locked.
        </Empty>
      ) : (
        <div className="grid grid-cols-1 gap-3 lg:grid-cols-2">
          {list.map((r) => (
            <ResourceCard key={resourceKey(r)} r={r} now={now} />
          ))}
        </div>
      )}
    </Section>
  );
}
