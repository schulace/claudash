import { useMemo, useState, type CSSProperties } from "react";
import type { AlertView } from "../gen/AlertView";
import type { MuteTarget } from "../gen/MuteTarget";
import type { AlertState } from "../gen/AlertState";
import { useCall, useCommand, useWatch } from "../api/hooks";
import { muteTargetKey } from "../api/reducers";
import { splitRunRef } from "../lib/glob";
import { assertNever } from "../lib/exhaustive";
import { formatClock, formatDuration, parseTs, toRfc3339 } from "../lib/time";
import { useNow } from "../lib/hooks";
import {
  Empty,
  ErrorNote,
  Loading,
  RunLink,
  Section,
  Since,
} from "../components/bits";

const MUTE_FOR = ["1h", "4h", "1d", "7d"];
type Tab = "firing" | "pending" | "history";

/** How the empty-state text names each tab's alerts. */
const TAB_NOUN: Record<Tab, string> = {
  firing: "firing",
  pending: "pending",
  history: "resolved",
};

const ALERT_STATE_STYLE: Record<AlertState, CSSProperties> = {
  firing: { background: "rgb(var(--ctp-red))", color: "rgb(var(--on-red))" },
  pending: {
    background: "rgb(var(--ctp-yellow))",
    color: "rgb(var(--on-yellow))",
  },
  resolved: { background: "rgb(var(--ctp-surface1))" },
};

type MuteKind = MuteTarget["mute"];

/** What muting an alert by `kind` targets: its run, its run's source, or its rule. */
function muteTargetFor(kind: MuteKind, a: AlertView): MuteTarget {
  switch (kind) {
    case "run":
      return { mute: "run", run: a.run };
    case "source":
      return { mute: "source", source: splitRunRef(a.run).source };
    case "rule":
      return { mute: "rule", rule: a.rule };
    default:
      return assertNever(kind);
  }
}

function MuteMenu({
  a,
  onMute,
  busy,
}: {
  a: AlertView;
  onMute: (t: MuteTarget, d: string) => void;
  busy: boolean;
}) {
  const [target, setTarget] = useState<MuteKind>("run");
  const [dur, setDur] = useState("1h");
  const t = muteTargetFor(target, a);
  return (
    <span className="flex flex-wrap items-center gap-1 text-xs">
      <select
        className="field py-0 text-xs"
        value={target}
        onChange={(e) => setTarget(e.target.value as MuteKind)}
        aria-label="mute what"
      >
        <option value="run">this run</option>
        <option value="source">source {splitRunRef(a.run).source}</option>
        <option value="rule">rule</option>
      </select>
      <select
        className="field py-0 text-xs"
        value={dur}
        onChange={(e) => setDur(e.target.value)}
        aria-label="mute for"
      >
        {MUTE_FOR.map((d) => (
          <option key={d}>{d}</option>
        ))}
      </select>
      <button
        className="btn px-2 text-xs"
        disabled={busy}
        onClick={() => onMute(t, dur)}
      >
        mute
      </button>
    </span>
  );
}

export function AlertsPage() {
  const w = useWatch({ q: "alerts", open_only: false });
  const cmd = useCommand();
  const [tab, setTab] = useState<Tab>("firing");
  const [muted, setMuted] = useState<string | null>(null);
  const now = useNow(30_000);
  const hidden = useHiddenRuns();
  if (w.loading && !w.data) return <Loading />;
  const all = (w.data?.alerts ?? [])
    .slice()
    .sort((a, b) => parseTs(b.since) - parseTs(a.since));
  const by: { [T in Tab]: AlertView[] } = {
    firing: all.filter((a) => a.state === "firing"),
    pending: all.filter((a) => a.state === "pending"),
    history: all.filter((a) => a.state === "resolved"),
  };
  const list = by[tab];
  return (
    <>
      <Section title="Alerts">
        <div className="mb-3 flex gap-1" role="tablist">
          {(["firing", "pending", "history"] as Tab[]).map((t) => (
            <button
              key={t}
              role="tab"
              aria-selected={tab === t}
              className={`btn text-sm ${tab === t ? "btn-primary" : ""}`}
              onClick={() => setTab(t)}
            >
              {t} ({by[t].length})
            </button>
          ))}
        </div>
        <ErrorNote error={w.error ?? cmd.error} />
        {muted && <div className="mb-2 text-sm text-subtext1">{muted}</div>}
        {list.length === 0 ? (
          <Empty>No {TAB_NOUN[tab]} alerts.</Empty>
        ) : (
          <ul className="m-0 list-none p-0">
            {list.map((a) => (
              <li
                key={a.id}
                className={`flex min-w-0 flex-col gap-1 border-b border-surface0 py-2 ${hidden.has(a.run) ? "opacity-60" : ""}`}
              >
                <div className="flex min-w-0 flex-wrap items-center gap-2">
                  <span
                    className="rounded px-1.5 text-xs font-semibold"
                    style={ALERT_STATE_STYLE[a.state]}
                  >
                    {a.state}
                  </span>
                  <span className="font-medium">{a.rule}</span>
                  <RunLink run={a.run} className="truncate text-sm" />
                  <span className="text-xs text-muted">
                    {a.state === "resolved" ? (
                      `at ${formatClock(parseTs(a.since), now)}`
                    ) : (
                      <>
                        for <Since ts={a.since} />
                      </>
                    )}
                  </span>
                  {a.acked && (
                    <span className="rounded border border-surface2 px-1 text-xs text-muted">
                      acked
                    </span>
                  )}
                  {hidden.has(a.run) ? (
                    <span
                      className="rounded border border-dashed border-overlay0 px-1 text-[11px] text-muted"
                      data-tip="its project is hidden: recorded, but no channel is sent"
                    >
                      hidden project, not notified
                    </span>
                  ) : (
                    <Channels notify={a.notify} />
                  )}
                </div>
                <div className="text-sm text-subtext1 select-text">
                  {a.message}
                </div>
                {a.state !== "resolved" && (
                  <div className="flex flex-wrap items-center gap-2">
                    {!a.acked && (
                      <button
                        className="btn px-2 text-xs"
                        disabled={cmd.pending}
                        onClick={() =>
                          void cmd.run({ cmd: "ack_alert", alert: a.id })
                        }
                        data-tip="stop repeats"
                      >
                        ack
                      </button>
                    )}
                    <MuteMenu
                      a={a}
                      busy={cmd.pending}
                      onMute={(target, d) =>
                        void cmd
                          .run({ cmd: "mute", target, for: d })
                          .then(() =>
                            setMuted(`Muted ${targetText(target)} for ${d}.`),
                          )
                      }
                    />
                  </div>
                )}
              </li>
            ))}
          </ul>
        )}
      </Section>
      <MutesSection />
      <RulesSection />
    </>
  );
}

function targetText(t: MuteTarget): string {
  switch (t.mute) {
    case "run":
      return `run ${t.run}`;
    case "source":
      return `source ${t.source}`;
    case "rule":
      return `rule "${t.rule}"`;
    default:
      return assertNever(t);
  }
}

function MutesSection() {
  const w = useWatch({ q: "mutes" });
  const cmd = useCommand();
  const now = useNow(1000);
  const mutes = (w.data?.mutes ?? [])
    .filter((m) => parseTs(m.until) > now)
    .sort((a, b) => parseTs(a.until) - parseTs(b.until));
  return (
    <Section title={`Mutes (${mutes.length})`}>
      <ErrorNote error={w.error ?? cmd.error} />
      {mutes.length === 0 ? (
        <Empty>Nothing is muted.</Empty>
      ) : (
        <ul className="m-0 list-none p-0">
          {mutes.map((m) => (
            <li
              key={muteTargetKey(m.target)}
              className="flex min-w-0 flex-wrap items-center gap-2 border-b border-surface0 py-1.5 text-sm"
            >
              <span
                className="min-w-0 truncate"
                data-tip={targetText(m.target)}
              >
                {targetText(m.target)}
              </span>
              <span
                className="text-xs tabular-nums text-muted"
                data-tip={new Date(parseTs(m.until)).toLocaleString()}
              >
                {formatDuration(parseTs(m.until) - now)} left
              </span>
              <button
                className="btn ml-auto px-2 text-xs"
                disabled={cmd.pending}
                onClick={() =>
                  void cmd.run({ cmd: "unmute", target: m.target })
                }
              >
                unmute
              </button>
            </li>
          ))}
        </ul>
      )}
    </Section>
  );
}

function RulesSection() {
  const r = useCall({ q: "alert_rules" });
  const rules = r.data?.rules ?? [];
  return (
    <Section title={`Rules (${rules.length})`}>
      <p className="mt-0 text-xs text-muted">
        Read-only: rules live in the server's TOML config, which it reloads when
        the file changes.
      </p>
      <ErrorNote error={r.error} />
      <ul className="m-0 list-none p-0">
        {rules.map((x) => (
          <li key={x.name} className="border-b border-surface0 py-1.5">
            <div className="flex flex-wrap items-center gap-2 text-sm">
              <span className="font-medium select-text">{x.name}</span>
              {x.priority && (
                <span className="rounded bg-surface0 px-1 text-xs">
                  {x.priority}
                </span>
              )}
              <Channels notify={x.notify} />
            </div>
            <details className="text-xs">
              <summary className="cursor-pointer text-muted">rule</summary>
              <pre className="m-0 whitespace-pre-wrap break-all font-mono">
                {JSON.stringify(x.rule, null, 2)}
              </pre>
            </details>
          </li>
        ))}
      </ul>
    </Section>
  );
}

function Channels({ notify }: { notify: string[] }) {
  if (notify.length === 0) return null;
  return (
    <span className="flex flex-wrap gap-1">
      {notify.map((c) => (
        <span
          key={c}
          className="rounded border border-surface1 px-1 text-[11px] text-muted"
        >
          {c}
        </span>
      ))}
    </span>
  );
}

const RECENT_MS = 7 * 86_400_000;

/** Runs (seen in the last week) whose project is hidden. */
function useHiddenRuns(): Set<string> {
  const [after] = useState(() =>
    toRfc3339(Math.floor((Date.now() - RECENT_MS) / 3_600_000) * 3_600_000),
  );
  const projects = useWatch({ q: "projects" });
  const hiddenIds = (projects.data?.projects ?? [])
    .filter((p) => p.priority === "hidden")
    .map((p) => p.id);
  const runs = useWatch(
    hiddenIds.length
      ? { q: "runs", last_seen_after: after, limit: 2000 }
      : null,
  );
  return useMemo(() => {
    const ids = new Set(hiddenIds);
    return new Set(
      (runs.data?.runs ?? [])
        .filter((r) => r.project !== null && ids.has(r.project))
        .map((r) => r.run),
    );
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [runs.data, hiddenIds.join("\n")]);
}
