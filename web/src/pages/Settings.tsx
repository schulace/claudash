import { useState } from "react";
import { useCall, useClient, useCommand, useConnState } from "../api/hooks";
import { setTheme, useThemeChoice, type ThemeChoice } from "../lib/theme";
import { formatDateTime, parseTs } from "../lib/time";
import { notifyEnabled, setNotifyEnabled } from "../components/Notifier";
import { Card, ErrorNote, Section } from "../components/bits";

/** `opt.lr` or `["opt","lr"]` → path. */
export function parseAttrPath(s: string): string[] | null {
  const t = s.trim();
  if (!t) return null;
  if (t.startsWith("[")) {
    try {
      const v: unknown = JSON.parse(t);
      return Array.isArray(v) && v.length > 0 && v.every((x) => typeof x === "string" && x) ? (v as string[]) : null;
    } catch {
      return null;
    }
  }
  const parts = t.split(".");
  return parts.every((p) => p) ? parts : null;
}

function ThemeCard() {
  const t = useThemeChoice();
  const opts: [ThemeChoice, string][] = [
    ["auto", "Auto (system)"],
    ["frappe", "Frappé (dark)"],
    ["latte", "Latte (light)"],
  ];
  return (
    <Card>
      <div className="mb-2 font-semibold">Theme</div>
      <div className="flex flex-wrap gap-2" role="radiogroup">
        {opts.map(([v, label]) => (
          <button key={v} role="radio" aria-checked={t === v} className={`btn text-sm ${t === v ? "btn-primary" : ""}`} onClick={() => setTheme(v)}>
            {label}
          </button>
        ))}
      </div>
    </Card>
  );
}

function NotifyCard() {
  const [on, setOn] = useState(notifyEnabled);
  const [perm, setPerm] = useState(typeof Notification === "undefined" ? "unsupported" : Notification.permission);
  const toggle = async () => {
    if (!on && typeof Notification !== "undefined" && Notification.permission === "default") setPerm(await Notification.requestPermission());
    setNotifyEnabled(!on);
    setOn(!on);
  };
  return (
    <Card>
      <div className="mb-1 font-semibold">Browser notifications</div>
      <p className="mt-0 text-sm text-subtext1">Notify on newly firing alerts while a dash tab is open (permission: {perm}).</p>
      <button className="btn text-sm" onClick={() => void toggle()} disabled={perm === "unsupported" || perm === "denied"}>
        {on ? "turn off" : "turn on"}
      </button>
    </Card>
  );
}

function ServerCard() {
  const info = useCall({ q: "server" });
  const c = useClient();
  const state = useConnState();
  return (
    <Card>
      <div className="mb-1 font-semibold">Server</div>
      <ErrorNote error={info.error} />
      <dl className="m-0 grid grid-cols-[max-content_1fr] gap-x-4 text-sm">
        <dt className="text-muted">version</dt>
        <dd className="m-0">{info.data?.version ?? "…"}</dd>
        <dt className="text-muted">protocol</dt>
        <dd className="m-0">{info.data?.protocol ?? "…"}</dd>
        <dt className="text-muted">instance</dt>
        <dd className="m-0 break-all font-mono text-xs leading-5">{info.data?.instance_id ?? "…"}</dd>
        <dt className="text-muted">started</dt>
        <dd className="m-0">{info.data ? formatDateTime(parseTs(info.data.started)) : "…"}</dd>
        <dt className="text-muted">live connection</dt>
        <dd className="m-0">
          {state} · {c.watchCount} watches
        </dd>
      </dl>
    </Card>
  );
}

function AttrIndexCard() {
  const cmd = useCommand();
  const [path, setPath] = useState("");
  const [done, setDone] = useState<string[]>([]);
  const p = parseAttrPath(path);
  const run = (kind: "create_attr_index" | "drop_attr_index") => {
    if (!p) return;
    void cmd.run({ cmd: kind, path: p }).then(() => setDone((d) => [`${kind === "create_attr_index" ? "created" : "dropped"} ${p.join(".")}`, ...d].slice(0, 5)));
  };
  return (
    <Card>
      <div className="mb-1 font-semibold">Attr indexes</div>
      <p className="mt-0 text-sm text-subtext1">
        Speed up run filters on an attr path, e.g. <code>opt.lr</code> or <code>["git","commit"]</code>.
      </p>
      <div className="flex flex-wrap gap-2">
        <input className="field min-w-0 flex-1" placeholder="attr path" value={path} onChange={(e) => setPath(e.target.value)} aria-label="attr path" />
        <button className="btn btn-primary text-sm" disabled={!p || cmd.pending} onClick={() => run("create_attr_index")}>
          create
        </button>
        <button className="btn text-sm" disabled={!p || cmd.pending} onClick={() => run("drop_attr_index")}>
          drop
        </button>
      </div>
      {path && !p && <div className="mt-1 text-xs text-red">Not a valid path.</div>}
      <ErrorNote error={cmd.error} />
      {done.length > 0 && (
        <ul className="m-0 mt-2 list-none p-0 text-xs text-muted">
          {done.map((d, i) => (
            <li key={i}>{d}</li>
          ))}
        </ul>
      )}
      <p className="mb-0 mt-2 text-xs text-muted">The API has no query listing existing indexes yet, so they aren't shown here.</p>
    </Card>
  );
}

export function SettingsPage() {
  return (
    <Section title="Settings">
      <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
        <ThemeCard />
        <NotifyCard />
        <ServerCard />
        <AttrIndexCard />
      </div>
    </Section>
  );
}
