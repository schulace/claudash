import { useState } from "react";
import {
  useCall,
  useClient,
  useCommand,
  useConnState,
  useWatch,
} from "../api/hooks";
import {
  runHost,
  setThisDevice,
  useSavedDevice,
  useServerHost,
  useThisDevice,
} from "../lib/device";
import { setTheme, useThemeChoice, type ThemeChoice } from "../lib/theme";
import { formatDateTime, parseTs } from "../lib/time";
import { notifyEnabled, setNotifyEnabled } from "../components/Notifier";
import { Card, ErrorNote, Section } from "../components/bits";
import { needsYouMaxAge } from "../api/needs";
import { DEFAULT_NEEDS_YOU_MAX_AGE_H } from "../lib/status";

/** Choices for how long errors stay in "Needs you". At most the overview's
 * 48 h window of finished runs, so a project's list and its chip agree. */
const NEEDS_YOU_HOURS = [1, 2, 3, 6, 12, 24, 48];

function NeedsYouCard() {
  const hours = needsYouMaxAge.use();
  return (
    <Card>
      <div className="mb-1 font-semibold">Needs you</div>
      <div className="mb-2 text-xs text-muted">
        How long a failed or lost run stays in "Needs you" and the counts. Runs
        waiting for input stay until they're answered.
      </div>
      <select
        className="field text-sm"
        value={hours}
        onChange={(e) => needsYouMaxAge.set(Number(e.target.value))}
        aria-label="needs you: how long errors stay"
      >
        {NEEDS_YOU_HOURS.map((h) => (
          <option key={h} value={h}>
            {h} h{h === DEFAULT_NEEDS_YOU_MAX_AGE_H ? " (default)" : ""}
          </option>
        ))}
      </select>
    </Card>
  );
}

/** `opt.lr` or `["opt","lr"]` → path. */
export function parseAttrPath(s: string): string[] | null {
  const t = s.trim();
  if (!t) return null;
  if (t.startsWith("[")) {
    try {
      const v: unknown = JSON.parse(t);
      return Array.isArray(v) &&
        v.length > 0 &&
        v.every((x) => typeof x === "string" && x)
        ? (v as string[])
        : null;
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
          <button
            key={v}
            role="radio"
            aria-checked={t === v}
            className={`btn text-sm ${t === v ? "btn-primary" : ""}`}
            onClick={() => setTheme(v)}
          >
            {label}
          </button>
        ))}
      </div>
    </Card>
  );
}

/** Machines seen in runs (`host` or project location), plus the server's. */
export function knownHosts(
  hosts: readonly (string | null)[],
  serverHost: string | null,
): string[] {
  // One per name, ignoring case; the first spelling seen is kept.
  const named = [serverHost, ...hosts].filter((h): h is string => !!h);
  const unique = named.filter(
    (h, i) => named.findIndex((x) => x.toLowerCase() === h.toLowerCase()) === i,
  );
  return unique.sort((a, b) => a.localeCompare(b));
}

function DeviceCard() {
  const saved = useSavedDevice();
  const serverHost = useServerHost();
  const current = useThisDevice();
  const runs = useWatch({ q: "runs", active: true });
  const hosts = knownHosts(
    (runs.data?.runs ?? []).map((r) => runHost(r.attrs)),
    serverHost,
  );
  return (
    <Card>
      <div className="mb-1 font-semibold">This device</div>
      <div className="mb-2 text-xs text-muted">
        "Open in Claude app" only works on the machine running the session, so
        it's shown only for sessions on this one. Now:{" "}
        <b>{current ?? "unknown"}</b>
        {saved === null && " (worked out)"}.
      </div>
      <select
        className="field text-sm"
        value={saved ?? ""}
        onChange={(e) => setThisDevice(e.target.value || null)}
        aria-label="this device"
      >
        <option value="">
          Automatic (the server's machine when opened via localhost)
        </option>
        {hosts.map((h) => (
          <option key={h} value={h}>
            {h}
          </option>
        ))}
      </select>
    </Card>
  );
}

function NotifyCard() {
  const [on, setOn] = useState(notifyEnabled);
  const [perm, setPerm] = useState(
    typeof Notification === "undefined"
      ? "unsupported"
      : Notification.permission,
  );
  const toggle = async () => {
    if (
      !on &&
      typeof Notification !== "undefined" &&
      Notification.permission === "default"
    )
      setPerm(await Notification.requestPermission());
    setNotifyEnabled(!on);
    setOn(!on);
  };
  return (
    <Card>
      <div className="mb-1 font-semibold">Browser notifications</div>
      <p className="mt-0 text-sm text-subtext1">
        Notify on newly firing alerts while a claudash tab is open (permission:{" "}
        {perm}).
      </p>
      <button
        className="btn text-sm"
        onClick={() => void toggle()}
        disabled={perm === "unsupported" || perm === "denied"}
      >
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
        <dd className="m-0 break-all font-mono text-xs leading-5">
          {info.data?.instance_id ?? "…"}
        </dd>
        <dt className="text-muted">started</dt>
        <dd className="m-0">
          {info.data ? formatDateTime(parseTs(info.data.started)) : "…"}
        </dd>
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
  const list = useCall({ q: "attr_indexes" });
  const [path, setPath] = useState("");
  const p = parseAttrPath(path);
  const paths = list.data?.paths ?? [];
  const exists =
    p !== null && paths.some((x) => JSON.stringify(x) === JSON.stringify(p));
  const show = (x: string[]) =>
    x.every((k) => /^[\w-]+$/.test(k)) ? x.join(".") : JSON.stringify(x);
  return (
    <Card>
      <div className="mb-1 font-semibold">Attr indexes</div>
      <p className="mt-0 text-sm text-subtext1">
        Speed up run filters on an attr path, e.g. <code>opt.lr</code> or{" "}
        <code>["git","commit"]</code>.
      </p>
      <div className="flex flex-wrap gap-2">
        <input
          className="field min-w-0 flex-1"
          placeholder="attr path"
          value={path}
          onChange={(e) => setPath(e.target.value)}
          aria-label="attr path"
        />
        <button
          className="btn btn-primary text-sm"
          disabled={!p || exists || cmd.pending}
          onClick={() =>
            p &&
            void cmd
              .run({ cmd: "create_attr_index", path: p })
              .then(() => setPath(""))
          }
        >
          create
        </button>
      </div>
      {path && !p && (
        <div className="mt-1 text-xs text-red">Not a valid path.</div>
      )}
      {exists && (
        <div className="mt-1 text-xs text-muted">Already indexed.</div>
      )}
      <ErrorNote error={cmd.error ?? list.error} />
      {paths.length === 0 ? (
        <p className="mb-0 mt-2 text-xs text-muted">
          {list.isLoading ? "Loading…" : "No attr indexes yet."}
        </p>
      ) : (
        <ul className="m-0 mt-2 list-none p-0 text-sm">
          {paths.map((x) => (
            <li
              key={JSON.stringify(x)}
              className="flex items-center gap-2 border-b border-surface0 py-1"
            >
              <code className="min-w-0 flex-1 truncate">{show(x)}</code>
              <button
                className="btn px-2 text-xs"
                disabled={cmd.pending}
                onClick={() =>
                  confirm(`Drop the index on ${show(x)}?`) &&
                  void cmd.run({ cmd: "drop_attr_index", path: x })
                }
              >
                drop
              </button>
            </li>
          ))}
        </ul>
      )}
    </Card>
  );
}

export function SettingsPage() {
  return (
    <Section title="Settings">
      <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
        <ThemeCard />
        <NotifyCard />
        <NeedsYouCard />
        <DeviceCard />
        <ServerCard />
        <AttrIndexCard />
      </div>
    </Section>
  );
}
