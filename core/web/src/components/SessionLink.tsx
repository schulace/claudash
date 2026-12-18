import { useEffect, useRef, useState } from "react";
import { cn } from "cn";
import type { JsonValue } from "../gen/serde_json/JsonValue";
import { Button, buttonVariants } from "./ui/button";
import { useLinkHosts, useSetLinkHost } from "../api/links";
import {
  browserPlatform,
  runHost,
  sameHost,
  useAppSchemes,
  useThisDevice,
} from "../lib/device";
import {
  agentSurface,
  appLink,
  remoteApp,
  sessionLink,
  type RemoteApp,
  type SessionLink,
} from "../lib/agent";
import { ErrorNote } from "./bits";

type Attrs = { [k: string]: JsonValue };

/** Where the session runs (cloud, remote control, desktop, cli). */
export function SurfaceBadge({ attrs }: { attrs: Attrs }) {
  const surface = agentSurface(attrs);
  if (!surface) return null;
  return (
    <span
      className="rounded bg-surface0 px-1 text-[11px] text-subtext1"
      data-tip={`where the session runs: ${surface}`}
    >
      {surface}
    </span>
  );
}

type CopyState = "idle" | "copied" | "failed";

const COPY_LABEL: Record<CopyState, string> = {
  idle: "Copy resume command",
  copied: "copied ✓",
  failed: "copy failed",
};

function CopyResume({ cmd }: { cmd: string }) {
  const [state, setState] = useState<CopyState>("idle");
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(cmd);
      setState("copied");
    } catch {
      setState("failed");
    }
    setTimeout(() => setState("idle"), 1800);
  };
  return (
    <Button size="sm" onClick={() => void copy()} data-tip={cmd}>
      {COPY_LABEL[state]}
    </Button>
  );
}

// Links that look like buttons: same component, rendered as anchors.
const LINK_CLASS = cn(
  buttonVariants({ variant: "outline", size: "sm" }),
  "no-underline",
);

const openTab = (url: string) =>
  window.open(url, "_blank", "noopener,noreferrer");

/**
 * A link to a host that isn't on the allowlist: asks first, and can add
 * the host so it doesn't ask again.
 */
function AskFirst({ url, host }: { url: string; host: string }) {
  const [open, setOpen] = useState(false);
  const allow = useSetLinkHost();
  const ref = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    if (!open) return;
    const onDown = (e: PointerEvent) =>
      ref.current?.contains(e.target as Node) || setOpen(false);
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && setOpen(false);
    document.addEventListener("pointerdown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("pointerdown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [open]);
  const go = (add: boolean) => {
    // Open first: after an await the browser would block it as a popup.
    openTab(url);
    setOpen(false);
    if (add) void allow.set(host, true).catch(() => {});
  };
  return (
    <span ref={ref} className="relative inline-flex">
      <Button
        variant="outline"
        size="sm"
        className="border-yellow"
        data-tip={`${host} isn't on the link allowlist`}
        onClick={(e) => {
          e.stopPropagation();
          setOpen(!open);
        }}
      >
        Open on {host} ?
      </Button>
      {open && (
        <div
          role="dialog"
          className="absolute right-0 top-full z-30 mt-1 w-72 rounded-lg border border-surface1 bg-mantle p-3 text-xs shadow-lg"
          onClick={(e) => e.stopPropagation()}
        >
          <p className="mb-1">
            This session's link goes to <b className="select-text">{host}</b>,
            which isn't on your link allowlist.
          </p>
          <p className="mb-2 break-all font-mono text-muted-foreground select-text">
            {url}
          </p>
          <div className="flex flex-wrap gap-2">
            <Button size="sm" onClick={() => go(true)}>
              Allow {host} and open
            </Button>
            <Button variant="outline" size="sm" onClick={() => go(false)}>
              Open once
            </Button>
            <Button variant="outline" size="sm" onClick={() => setOpen(false)}>
              Cancel
            </Button>
          </div>
          <ErrorNote error={allow.error} />
        </div>
      )}
    </span>
  );
}

function WebLink({ l }: { l: SessionLink & { url: string; host: string } }) {
  if (!l.allowed) return <AskFirst url={l.url} host={l.host} />;
  return (
    <a
      href={l.url}
      target="_blank"
      rel="noopener noreferrer"
      data-tip={`Open this session on ${l.host}`}
      className={LINK_CLASS}
      style={{ color: "inherit" }}
      onClick={(e) => e.stopPropagation()}
    >
      Open on {l.host} ↗
    </a>
  );
}

function AppLink({ href }: { href: string }) {
  // A custom scheme: `target="_blank"` would only leave an empty tab behind.
  return (
    <a
      href={href}
      data-tip="Opens the agent's desktop app; works only in a browser on the machine running this session"
      className={LINK_CLASS}
      style={{ color: "inherit" }}
      onClick={(e) => e.stopPropagation()}
    >
      Open in app ↗
    </a>
  );
}

/** Opens the session in an app on this computer, whichever machine runs it. */
function RemoteAppLink({ app }: { app: RemoteApp }) {
  const [failed, setFailed] = useState(false);
  const ask = async () => {
    setFailed(false);
    try {
      const res = await fetch(app.openUrl, { method: "POST", keepalive: true });
      setFailed(!res.ok);
    } catch {
      setFailed(true);
    }
  };
  return (
    <a
      href={app.href}
      data-tip={
        failed
          ? `${app.name} didn't take the request, so it opened without switching to this session`
          : `Open this session in the ${app.name} app`
      }
      className={`${LINK_CLASS} ${failed ? "border-yellow" : ""}`}
      style={{ color: "inherit" }}
      onClick={(e) => {
        e.stopPropagation();
        // The link itself brings the app to the front.
        void ask();
      }}
    >
      {failed ? "Couldn't switch session" : `Open in ${app.name} ↗`}
    </a>
  );
}

/** Where to find a session without a link, for the run page. */
function NoLinkHint({ l, desktop }: { l: SessionLink; desktop: boolean }) {
  return (
    <div className="flex flex-col gap-1 text-xs">
      <div className="flex flex-wrap items-center gap-2">
        {l.resume && <CopyResume cmd={l.resume} />}
        {l.resume && (
          <code className="min-w-0 truncate text-muted-foreground">
            {l.resume}
          </code>
        )}
      </div>
      {desktop && l.title && (
        <div className="text-subtext1">
          Find <b className="select-text">‘{l.title}’</b> in the agent's app.
        </div>
      )}
      {l.hint && <div className="text-muted-foreground">{l.hint}</div>}
    </div>
  );
}

/**
 * The way back into an agent session: "Open on <host> ↗" (asking first for
 * a host not on the allowlist), or "Open in <app> ↗" instead when this
 * computer can have the session's app; the desktop-app link on the session's
 * own machine; else the resume command and how to get a link.
 * `compact` (rows, cards): just the buttons.
 */
export function SessionActions({
  attrs,
  compact = false,
}: {
  attrs: Attrs;
  compact?: boolean;
}) {
  const device = useThisDevice();
  const hosts = useLinkHosts();
  const schemes = useAppSchemes();
  const l = sessionLink(attrs, hosts);
  const remote = remoteApp(attrs, schemes, hosts, browserPlatform());
  if (remote) return <RemoteAppLink app={remote} />;
  // An app for one platform only opens there, not on the session's machine.
  const app =
    !attrs.app_platform && sameHost(device, runHost(attrs))
      ? appLink(attrs, schemes)
      : null;
  if (!l && !app) return null;
  const web = l?.url && l.host ? { ...l, url: l.url, host: l.host } : null;
  if (web || app)
    return (
      <span className="inline-flex flex-wrap gap-2">
        {web && <WebLink l={web} />}
        {app && <AppLink href={app} />}
      </span>
    );
  if (!l) return null;
  if (compact) return l.resume ? <CopyResume cmd={l.resume} /> : null;
  return <NoLinkHint l={l} desktop={agentSurface(attrs) === "desktop"} />;
}
