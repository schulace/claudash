// Agent sessions, whatever the agent (`api::attrs`: agent, effort,
// turn_ended, session_url, session_title, resume, app_url, app_name,
// app_platform, app_open_url, surface, link_hint). Attrs come from producers: links are checked here and only
// ever used as an `href`, never rendered as HTML.
import type { JsonValue } from "../gen/serde_json/JsonValue";
import { attrText as str } from "./attrs";

type Attrs = { [k: string]: JsonValue };

/** An agent session: `attrs.agent` is true or names the agent. */
export function isAgent(attrs: Attrs): boolean {
  return attrs.agent === true || str(attrs.agent) !== null;
}

/** The agent's own name for itself (usually its model), if it gave one. */
export function agentName(attrs: Attrs): string | null {
  return str(attrs.agent);
}

/** How hard it's set to think (`attrs.effort`), if it reports it. */
export function agentEffort(attrs: Attrs): string | null {
  return str(attrs.effort);
}

/** "claude-opus-5-5 · high": who the agent says it is and its effort, or null. */
export function agentLabel(attrs: Attrs): string | null {
  const parts = [agentName(attrs), agentEffort(attrs)].filter(
    (p): p is string => p !== null,
  );
  return parts.length ? parts.join(" · ") : null;
}

/** The agent finished a turn and waits for you (not just opened). */
export function turnEnded(attrs: Attrs): boolean {
  return attrs.turn_ended === true;
}

/**
 * The host of an `https://` URL a link may point at, lowercase, or null:
 * no user info (how `https://claude.ai@evil.com` fools a reader), nothing
 * that isn't a host name. Same rule as `api::https_link_host`.
 */
export function httpsLinkHost(url: string): string | null {
  const t = url.trim();
  if (!t.toLowerCase().startsWith("https://")) return null;
  const authority = t.slice(8).split(/[/?#]/, 1)[0] ?? "";
  if (authority.includes("@") || /\s/.test(authority)) return null;
  const host = (authority.split(":", 1)[0] ?? "")
    .toLowerCase()
    .replace(/\.+$/, "");
  return host.includes(".") && /^[a-z0-9.-]+$/.test(host) ? host : null;
}

/** On a listed host or one of its subdomains. */
export function hostAllowed(host: string, hosts: readonly string[]): boolean {
  return hosts.some((a) => host === a || host.endsWith(`.${a}`));
}

/** Where the session runs (`cloud`, `desktop`, …), for a badge. */
export function agentSurface(attrs: Attrs): string | null {
  return str(attrs.surface);
}

/**
 * A desktop-app deep link (`attrs.app_url`) whose scheme is allowed
 * (`[links] app_schemes`, from the server), with no whitespace or control
 * characters (it goes straight into an `href`); else null.
 */
export function appLink(
  attrs: Attrs,
  schemes: readonly string[],
): string | null {
  const s = str(attrs.app_url);
  const scheme = s?.match(/^([a-z][a-z0-9+.-]*):/i)?.[1]?.toLowerCase();
  if (!s || !scheme || !schemes.includes(scheme)) return null;
  return Array.from(s).some((c) => c <= " " || c.charCodeAt(0) === 127)
    ? null
    : s;
}

/**
 * An app that opens sessions of another machine (`attrs.app_platform`: the
 * OS it runs on), e.g. OpenClaw's Mac app.
 */
export interface RemoteApp {
  /** Brings the app to the front. */
  href: string;
  /** Asks it to show this session (a POST), on an allowed host. */
  openUrl: string;
  name: string;
}

/** The app to open this session in from a browser on `platform`, or null. */
export function remoteApp(
  attrs: Attrs,
  schemes: readonly string[],
  hosts: readonly string[],
  platform: string | null,
): RemoteApp | null {
  const href = appLink(attrs, schemes);
  const openUrl = str(attrs.app_open_url);
  const name = str(attrs.app_name);
  const host = openUrl ? httpsLinkHost(openUrl) : null;
  if (!platform || str(attrs.app_platform) !== platform) return null;
  if (!href || !openUrl || !name || !host || !hostAllowed(host, hosts))
    return null;
  return { href, openUrl, name };
}

export interface SessionLink {
  /** A checked https URL (allowed or not), or null. */
  url: string | null;
  /** Its host. */
  host: string | null;
  /** On the allowlist: opens without asking. */
  allowed: boolean;
  /** Shell command that resumes the session. */
  resume: string | null;
  /** The session's title in the agent's own app. */
  title: string | null;
  /** How to get a link when there's none (`attrs.link_hint`). */
  hint: string | null;
}

/** A session's way back in, or null if it has none. */
export function sessionLink(
  attrs: Attrs,
  hosts: readonly string[],
): SessionLink | null {
  const raw = str(attrs.session_url);
  const host = raw ? httpsLinkHost(raw) : null;
  const url = host ? raw : null;
  const resume = str(attrs.resume);
  const title = str(attrs.session_title);
  const hint = str(attrs.link_hint);
  if (!url && !resume && !title && !hint) return null;
  return {
    url,
    host,
    allowed: host !== null && hostAllowed(host, hosts),
    resume,
    title,
    hint,
  };
}
