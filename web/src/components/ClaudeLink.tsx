import { useState } from "react";
import type { JsonValue } from "../gen/serde_json/JsonValue";
import { claudeLink, type ClaudeLink } from "../lib/claude";

export function SurfaceBadge({ l }: { l: ClaudeLink }) {
  if (!l.surface) return null;
  return (
    <span
      className="rounded bg-surface0 px-1 text-[11px] text-subtext1"
      title={`Claude Code surface: ${l.rawSurface ?? l.surface}`}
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
      title={cmd}
    >
      {COPY_LABEL[state]}
    </button>
  );
}

/**
 * "Open in Claude ↗" when the session has a link; otherwise the resume
 * command, and for desktop sessions where to find it in the app.
 * `compact` (rows, cards): just the button, the hint goes in its tooltip.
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
  const l = claudeLink(run, attrs);
  if (!l) return null;
  if (l.url)
    return (
      <a
        href={l.url}
        target="_blank"
        rel="noopener noreferrer"
        className="btn inline-flex items-center px-2 text-xs no-underline"
        style={{ color: "inherit" }}
        onClick={(e) => e.stopPropagation()}
      >
        Open in Claude ↗
      </a>
    );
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
