import { useEffect, useState } from "react";
import { Button } from "../components/ui/button";
import { Input } from "../components/ui/input";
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
import {
  formatDateTime,
  parseDuration,
  parseTs,
  toDurationString,
} from "../lib/time";
import { Card, ErrorNote, Section } from "../components/bits";
import { usePutSettings, useServerSettings } from "../api/needs";
import { useSetLinkHost } from "../api/links";
import { httpsLinkHost } from "../lib/agent";

/** The server's default and limits (`DEFAULT_NEEDS_YOU_FOR`,
 * `NEEDS_YOU_FOR_MIN` / `_MAX` in claudash-proto; the server checks them). */
const NEEDS_YOU_DEFAULT_MS = 3 * 3_600_000;
const NEEDS_YOU_MIN_MS = 60_000;
const NEEDS_YOU_MAX_MS = 48 * 3_600_000;

/** A typed limit in ms, or why it can't be one. */
export function needsYouLimit(text: string): number | string {
  const ms = parseDuration(text);
  if (!Number.isFinite(ms)) return "Not a duration: try 90m, 3h or 1h 30m.";
  if (ms < NEEDS_YOU_MIN_MS) return "At least a minute.";
  if (ms > NEEDS_YOU_MAX_MS) return "At most 48h.";
  return ms;
}

/** The server-wide "needs you" age limit: every device and agent uses it. */
function NeedsYouCard() {
  const settings = useServerSettings();
  const { put, pending, error } = usePutSettings();
  const ms = settings ? parseDuration(settings.needs_you_for) : NaN;
  const current = Number.isFinite(ms)
    ? toDurationString(ms)
    : (settings?.needs_you_for ?? "");
  const [text, setText] = useState(current);
  useEffect(() => setText(current), [current]);
  const limit = needsYouLimit(text);
  const dirty = text.trim() !== current;
  const save = () => {
    if (settings && typeof limit === "number" && dirty)
      void put({ ...settings, needs_you_for: toDurationString(limit) });
  };
  return (
    <Card>
      <div className="mb-1 font-semibold">Needs you</div>
      <div className="mb-2 text-xs text-muted-foreground">
        How long a failed or lost run stays in "Needs you" and the counts (e.g.{" "}
        <code>90m</code>, <code>3h</code>, <code>1h 30m</code>; default{" "}
        {toDurationString(NEEDS_YOU_DEFAULT_MS)}, at most 48h). Runs waiting for
        input stay until they're answered. Kept on the server, so every device
        and agent counts the same runs.
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <Input
          className="w-32 text-sm"
          value={text}
          disabled={!settings}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && save()}
          onBlur={save}
          aria-label="needs you: how long errors stay"
        />
        <Button
          size="sm"
          disabled={!settings || typeof limit !== "number" || !dirty || pending}
          onClick={save}
        >
          save
        </Button>
        {settings && ms !== NEEDS_YOU_DEFAULT_MS && (
          <Button
            variant="outline"
            size="sm"
            disabled={pending}
            onClick={() =>
              void put({
                ...settings,
                needs_you_for: toDurationString(NEEDS_YOU_DEFAULT_MS),
              })
            }
          >
            reset
          </Button>
        )}
      </div>
      {typeof limit === "string" ? (
        <div className="mt-1 text-xs text-red">{limit}</div>
      ) : (
        dirty && (
          <div className="mt-1 text-xs text-muted-foreground">
            = {toDurationString(limit)}
          </div>
        )
      )}
      <ErrorNote error={error} />
    </Card>
  );
}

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
          <Button
            key={v}
            role="radio"
            aria-checked={t === v}
            variant={t === v ? "default" : "outline"}
            onClick={() => setTheme(v)}
          >
            {label}
          </Button>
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
      <div className="mb-2 text-xs text-muted-foreground">
        "Open in app" (an agent's desktop app, e.g. Claude) only works on the
        machine running the session, so it's shown only for sessions on this
        one. Now: <b>{current ?? "unknown"}</b>
        {saved === null && " (worked out)"}.
      </div>
      <select
        className="select-field"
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

function ServerCard() {
  const info = useCall({ q: "server" });
  const c = useClient();
  const state = useConnState();
  return (
    <Card>
      <div className="mb-1 font-semibold">Server</div>
      <ErrorNote error={info.error} />
      <dl className="m-0 grid grid-cols-[max-content_1fr] gap-x-4 text-sm">
        <dt className="text-muted-foreground">version</dt>
        <dd className="m-0">{info.data?.version ?? "…"}</dd>
        <dt className="text-muted-foreground">protocol</dt>
        <dd className="m-0">{info.data?.protocol ?? "…"}</dd>
        <dt className="text-muted-foreground">instance</dt>
        <dd className="m-0 break-all font-mono text-xs leading-5">
          {info.data?.instance_id ?? "…"}
        </dd>
        <dt className="text-muted-foreground">started</dt>
        <dd className="m-0">
          {info.data ? formatDateTime(parseTs(info.data.started)) : "…"}
        </dd>
        <dt className="text-muted-foreground">live connection</dt>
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
        <Input
          className="min-w-0 flex-1"
          placeholder="attr path"
          value={path}
          onChange={(e) => setPath(e.target.value)}
          aria-label="attr path"
        />
        <Button
          disabled={!p || exists || cmd.pending}
          onClick={() =>
            p &&
            void cmd
              .run({ cmd: "create_attr_index", path: p })
              .then(() => setPath(""))
          }
        >
          create
        </Button>
      </div>
      {path && !p && (
        <div className="mt-1 text-xs text-red">Not a valid path.</div>
      )}
      {exists && (
        <div className="mt-1 text-xs text-muted-foreground">
          Already indexed.
        </div>
      )}
      <ErrorNote error={cmd.error ?? list.error} />
      {paths.length === 0 ? (
        <p className="mb-0 mt-2 text-xs text-muted-foreground">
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
              <Button
                variant="outline"
                size="sm"
                disabled={cmd.pending}
                onClick={() =>
                  confirm(`Drop the index on ${show(x)}?`) &&
                  void cmd.run({ cmd: "drop_attr_index", path: x })
                }
              >
                drop
              </Button>
            </li>
          ))}
        </ul>
      )}
    </Card>
  );
}

/** A host as typed: a bare host, or a URL whose host is taken. */
export function typedHost(s: string): string | null {
  const t = s.trim();
  if (!t) return null;
  return httpsLinkHost(
    t.includes("://") ? t.replace(/^\w+:\/\//, "https://") : `https://${t}`,
  );
}

function LinkHostsCard() {
  const list = useWatch({ q: "link_hosts" });
  const allow = useSetLinkHost();
  const [text, setText] = useState("");
  const host = typedHost(text);
  const hosts = list.data?.hosts ?? [];
  const listed = host !== null && hosts.some((h) => h.host === host);
  return (
    <Card>
      <div className="mb-1 font-semibold">Session link allowlist</div>
      <p className="mt-0 text-sm text-subtext1">
        Agent session links on these hosts (and their subdomains) open directly;
        others ask first. Hosts from the config (
        <code>[links] allowed_hosts</code>) can only be changed there.
      </p>
      <div className="flex flex-wrap gap-2">
        <Input
          className="min-w-0 flex-1"
          placeholder="host, e.g. agents.example.com"
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) =>
            e.key === "Enter" &&
            host &&
            !listed &&
            void allow.set(host, true).then(() => setText(""))
          }
          aria-label="host to allow"
        />
        <Button
          disabled={!host || listed || allow.pending}
          onClick={() =>
            host && void allow.set(host, true).then(() => setText(""))
          }
        >
          allow
        </Button>
      </div>
      {text.trim() && !host && (
        <div className="mt-1 text-xs text-red">Not a host name.</div>
      )}
      {listed && (
        <div className="mt-1 text-xs text-muted-foreground">
          Already allowed.
        </div>
      )}
      <ErrorNote error={allow.error ?? list.error} />
      <ul className="m-0 mt-2 list-none p-0 text-sm">
        {hosts.map((h) => (
          <li
            key={h.host}
            className="flex items-center gap-2 border-b border-surface0 py-1"
          >
            <code className="min-w-0 flex-1 truncate select-text">
              {h.host}
            </code>
            {h.builtin ? (
              <span className="text-xs text-muted-foreground">config</span>
            ) : (
              <Button
                variant="outline"
                size="sm"
                disabled={allow.pending}
                onClick={() => void allow.set(h.host, false).catch(() => {})}
              >
                remove
              </Button>
            )}
          </li>
        ))}
      </ul>
    </Card>
  );
}

export function SettingsPage() {
  return (
    <Section title="Settings">
      <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
        <ThemeCard />
        <NeedsYouCard />
        <DeviceCard />
        <LinkHostsCard />
        <ServerCard />
        <AttrIndexCard />
      </div>
    </Section>
  );
}
