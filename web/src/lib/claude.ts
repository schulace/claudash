// Links back to a Claude Code session (design §6.4, `api::attrs::CLAUDE_*`).
// Attrs come from producers, so they're only used to build links, after
// checking them; never rendered as HTML.
import type { JsonValue } from "../gen/serde_json/JsonValue";

export const CLAUDE_URL_PREFIX = "https://claude.ai/";

export interface ClaudeLink {
  /** A checked `https://claude.ai/...` URL, or null. */
  url: string | null;
  resume: string | null;
  title: string | null;
  surface: "cloud" | "remote control" | "desktop" | "cli" | null;
  /** Raw `claude_surface`, for the badge's tooltip. */
  rawSurface: string | null;
}

const str = (v: JsonValue | undefined): string | null =>
  typeof v === "string" && v.trim() ? v.trim() : null;

/** A safe link: https on claude.ai itself (no lookalike hosts, no `javascript:`). */
export function safeClaudeUrl(v: JsonValue | undefined): string | null {
  const s = str(v);
  if (!s || !s.startsWith(CLAUDE_URL_PREFIX)) return null;
  try {
    const u = new URL(s);
    return u.protocol === "https:" && u.hostname === "claude.ai"
      ? u.toString()
      : null;
  } catch {
    return null;
  }
}

export function surfaceLabel(
  raw: string | null,
  hasUrl: boolean,
): ClaudeLink["surface"] {
  switch (raw) {
    case "cloud":
      return "cloud";
    case "remote_control":
      return "remote control";
    case "claude-desktop":
    case "desktop":
      return "desktop";
    case "cli":
      return "cli";
    case null:
      return hasUrl ? "remote control" : null;
    default:
      return raw.includes("desktop") ? "desktop" : "cli";
  }
}

/** The link info for a run, or null if it isn't a Claude Code session with any of it. */
export function claudeLink(
  run: string,
  attrs: { [k: string]: JsonValue },
): ClaudeLink | null {
  if (!run.startsWith("claude-code/")) return null;
  const url = safeClaudeUrl(attrs.claude_url);
  const resume = str(attrs.claude_resume);
  const title = str(attrs.claude_title);
  const rawSurface = str(attrs.claude_surface);
  if (!url && !resume && !title) return null;
  return {
    url,
    resume,
    title,
    surface: surfaceLabel(rawSurface, url !== null),
    rawSurface,
  };
}
