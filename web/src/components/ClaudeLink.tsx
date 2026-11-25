import { useState } from "react";
import type { JsonValue } from "../gen/serde_json/JsonValue";
import { runHost, sameHost, useThisDevice } from "../lib/device";
import {
  claudeLink,
  openLinks,
  type ClaudeLink,
  type OpenKind,
} from "../lib/claude";

export function SurfaceBadge({ l }: { l: ClaudeLink }) {
  if (!l.surface) return null;
  return (
    <span
      className="rounded bg-surface0 px-1 text-[11px] text-subtext1"
      data-tip={`Claude Code surface: ${l.rawSurface ?? l.surface}`}
    >
      {l.surface}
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
    <button
      className="btn px-2 text-xs"
      onClick={() => void copy()}
      data-tip={cmd}
    >
      {COPY_LABEL[state]}
    </button>
  );
}

/** How each "open" button looks and opens (claude.ai in a new tab; the app in place). */
const OPEN: Record<
  OpenKind,
  { label: string; tip: string; target?: string; rel?: string }
> = {
  web: {
    label: "Open in Claude ↗",
    tip: "Open this session on claude.ai",
    target: "_blank",
    rel: "noopener noreferrer",
  },
  // A custom scheme: `target="_blank"` would only leave an empty tab behind.
  app: {
    label: "Open in Claude app ↗",
    tip: "Opens the Claude desktop app; works only in a browser on the machine running this session",
  },
};

function OpenButtons({ links }: { links: ReturnType<typeof openLinks> }) {
  return (
    <span className="inline-flex flex-wrap gap-2">
      {links.map(({ kind, href }) => (
        <a
          key={kind}
          href={href}
          target={OPEN[kind].target}
          rel={OPEN[kind].rel}
          data-tip={OPEN[kind].tip}
          className="btn inline-flex items-center px-2 text-xs no-underline"
          style={{ color: "inherit" }}
          onClick={(e) => e.stopPropagation()}
        >
          {OPEN[kind].label}
        </a>
      ))}
    </span>
  );
}

/**
 * "Open in Claude ↗" (claude.ai) and/or "Open in Claude app ↗" when the
 * session has links; otherwise the resume command, and for desktop sessions
 * where to find it in the app.
 * `compact` (rows, cards): just the buttons, the hint goes in a tooltip.
 */
export function ClaudeActions({
  run,
  attrs,
  compact = false,
}: {
  run: string;
  attrs: { [k: string]: JsonValue };
  compact?: boolean;
}) {
  const device = useThisDevice();
  const l = claudeLink(run, attrs);
  if (!l) return null;
  const links = openLinks(l, sameHost(device, runHost(attrs)));
  if (links.length > 0) return <OpenButtons links={links} />;
  const desktop = l.surface === "desktop";
  if (compact) return l.resume ? <CopyResume cmd={l.resume} /> : null;
  return (
    <div className="flex flex-col gap-1 text-xs">
      <div className="flex flex-wrap items-center gap-2">
        {l.resume && <CopyResume cmd={l.resume} />}
        {l.resume && (
          <code className="min-w-0 truncate text-muted">{l.resume}</code>
        )}
      </div>
      {desktop && l.title && (
        <div className="text-subtext1">
          Open the Claude app and find <b>‘{l.title}’</b>.
        </div>
      )}
      <div className="text-muted">
        Turn on Remote Control for this session to get a link.
      </div>
    </div>
  );
}
