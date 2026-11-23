// Links back to a Claude Code session (design §6.4, `api::attrs::CLAUDE_*`).
// Attrs come from producers, so they're only used to build links, after
// checking them; never rendered as HTML.
import type { JsonValue } from "../gen/serde_json/JsonValue";
import { attrText as str } from "./attrs";

export const CLAUDE_URL_PREFIX = "https://claude.ai/";
/** Deep links into the Claude desktop app (`api::attrs::CLAUDE_APP_URL`). */
export const CLAUDE_APP_URL_PREFIX = "claude://code/";

export interface ClaudeLink {
  /** A checked `https://claude.ai/...` URL, or null. */
  url: string | null;
  /** A checked `claude://code/...` desktop-app deep link, or null. */
  appUrl: string | null;
  resume: string | null;
  title: string | null;
  surface: "cloud" | "remote control" | "desktop" | "cli" | null;
  /** Raw `claude_surface`, for the badge's tooltip. */
  rawSurface: string | null;
}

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

/**
 * A safe desktop-app link: `claude://code/...` only, with no whitespace or
 * control characters (it goes straight into an `href`).
 */
export function safeClaudeAppUrl(v: JsonValue | undefined): string | null {
  const s = str(v);
  if (!s || !s.startsWith(CLAUDE_APP_URL_PREFIX)) return null;
  return [...s].some((c) => c <= " " || c === "\x7f") ? null : s;
}

export type OpenKind = "web" | "app";

/**
 * The "open" buttons for a session, best first: claude.ai, then the desktop
 * app. The app link only works on the session's own machine, so it's offered
 * only when this browser is known to be there (`onSessionMachine`).
 */
export function openLinks(
  l: ClaudeLink,
  onSessionMachine: boolean,
): { kind: OpenKind; href: string }[] {
  const all: { kind: OpenKind; href: string | null }[] = [
    { kind: "web", href: l.url },
    { kind: "app", href: onSessionMachine ? l.appUrl : null },
  ];
  return all.flatMap(({ kind, href }) => (href ? [{ kind, href }] : []));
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
  const appUrl = safeClaudeAppUrl(attrs.claude_app_url);
  const resume = str(attrs.claude_resume);
  const title = str(attrs.claude_title);
  const rawSurface = str(attrs.claude_surface);
  if (!url && !appUrl && !resume && !title) return null;
  return {
    url,
    appUrl,
    resume,
    title,
    surface: surfaceLabel(rawSurface, url !== null),
    rawSurface,
  };
}
