import { useState } from "react";
import type { AlertView } from "../gen/AlertView";
import type { MuteTarget } from "../gen/MuteTarget";
import { useCommand, useWatch } from "../api/hooks";
import { splitRunRef } from "../lib/glob";
import { formatClock, parseTs } from "../lib/time";
import { useNow } from "../lib/hooks";
import { Empty, ErrorNote, Loading, RunLink, Section, Since } from "../components/bits";

const MUTE_FOR = ["1h", "4h", "1d", "7d"];
type Tab = "firing" | "pending" | "history";

function stateStyle(a: AlertView) {
  if (a.state === "firing") return { background: "rgb(var(--ctp-red))", color: "rgb(var(--on-red))" };
  if (a.state === "pending") return { background: "rgb(var(--ctp-yellow))", color: "rgb(var(--on-yellow))" };
  return { background: "rgb(var(--ctp-surface1))" };
}

function MuteMenu({ a, onMute, busy }: { a: AlertView; onMute: (t: MuteTarget, d: string) => void; busy: boolean }) {
  const [target, setTarget] = useState<"run" | "source" | "rule">("run");
  const [dur, setDur] = useState("1h");
  const t: MuteTarget =
    target === "run" ? { mute: "run", run: a.run } : target === "source" ? { mute: "source", source: splitRunRef(a.run).source } : { mute: "rule", rule: a.rule };
  return (
    <span className="flex flex-wrap items-center gap-1 text-xs">
      <select className="field py-0 text-xs" value={target} onChange={(e) => setTarget(e.target.value as typeof target)} aria-label="mute what">
        <option value="run">this run</option>
        <option value="source">source {splitRunRef(a.run).source}</option>
        <option value="rule">rule</option>
      </select>
      <select className="field py-0 text-xs" value={dur} onChange={(e) => setDur(e.target.value)} aria-label="mute for">
        {MUTE_FOR.map((d) => (
          <option key={d}>{d}</option>
        ))}
      </select>
      <button className="btn px-2 text-xs" disabled={busy} onClick={() => onMute(t, dur)}>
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
  if (w.loading && !w.data) return <Loading />;
  const all = (w.data?.alerts ?? []).slice().sort((a, b) => parseTs(b.since) - parseTs(a.since));
  const by: { [T in Tab]: AlertView[] } = {
    firing: all.filter((a) => a.state === "firing"),
    pending: all.filter((a) => a.state === "pending"),
    history: all.filter((a) => a.state === "resolved"),
  };
  const list = by[tab];
  return (
    <Section title="Alerts">
      <div className="mb-3 flex gap-1" role="tablist">
        {(["firing", "pending", "history"] as Tab[]).map((t) => (
          <button key={t} role="tab" aria-selected={tab === t} className={`btn text-sm ${tab === t ? "btn-primary" : ""}`} onClick={() => setTab(t)}>
            {t} ({by[t].length})
          </button>
        ))}
      </div>
      <ErrorNote error={w.error ?? cmd.error} />
      {muted && <div className="mb-2 text-sm text-subtext1">{muted}</div>}
      {list.length === 0 ? (
        <Empty>No {tab === "history" ? "resolved" : tab} alerts.</Empty>
      ) : (
        <ul className="m-0 list-none p-0">
          {list.map((a) => (
            <li key={a.id} className="flex min-w-0 flex-col gap-1 border-b border-surface0 py-2">
              <div className="flex min-w-0 flex-wrap items-center gap-2">
                <span className="rounded px-1.5 text-xs font-semibold" style={stateStyle(a)}>
                  {a.state}
                </span>
                <span className="font-medium">{a.rule}</span>
                <RunLink run={a.run} className="truncate text-sm" />
                <span className="text-xs text-muted">
                  {a.state === "resolved" ? `at ${formatClock(parseTs(a.since), now)}` : <>for <Since ts={a.since} /></>}
                </span>
                {a.acked && <span className="rounded border border-surface2 px-1 text-xs text-muted">acked</span>}
              </div>
              <div className="text-sm text-subtext1">{a.message}</div>
              {a.state !== "resolved" && (
                <div className="flex flex-wrap items-center gap-2">
                  {!a.acked && (
                    <button className="btn px-2 text-xs" disabled={cmd.pending} onClick={() => void cmd.run({ cmd: "ack_alert", alert: a.id })} title="stop repeats">
                      ack
                    </button>
                  )}
                  <MuteMenu
                    a={a}
                    busy={cmd.pending}
                    onMute={(target, d) =>
                      void cmd.run({ cmd: "mute", target, for: d }).then(() => setMuted(`Muted ${target.mute} ${target.mute === "run" ? target.run : target.mute === "source" ? target.source : target.rule} for ${d}.`))
                    }
                  />
                </div>
              )}
            </li>
          ))}
        </ul>
      )}
      <p className="mt-3 text-xs text-muted">Alert rules live in the server's TOML config and are read-only here. Mutes aren't listed: the API has no query for them yet.</p>
    </Section>
  );
}
