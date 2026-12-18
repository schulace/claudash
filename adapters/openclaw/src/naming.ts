// Run names for OpenClaw sessions.
//
// An OpenClaw session is identified by its sessionKey (`agent:<agentId>:<rest>`,
// e.g. `agent:main:main`, `agent:main:dashboard:<uuid>`,
// `agent:main:subagent:<id>`). The sessionId
// under it changes on /new and compaction, so the key is what stays put.
//
// The claudash run is `openclaw/<agentId>/<rest>`. claudash caps the part
// after the source at 128 bytes (claudash-proto names.rs, MAX_RUN_NAME_LEN)
// and refuses control characters, so longer names keep a prefix and end in
// `~<hash>` of the whole key.

import { createHash } from "node:crypto";

export const SOURCE = "openclaw";
export const MAX_RUN_NAME_BYTES = 128;
const HASH_HEX = 16;

export type SessionKind = "main" | "subagent" | "dashboard" | "other";

export type ParsedKey = {
  key: string;
  agentId: string;
  rest: string;
  kind: SessionKind;
};

/** Splits `agent:<agentId>:<rest>`; anything else is agent "main" with the whole key as rest. */
export function parseSessionKey(
  key: string,
  fallbackAgentId = "main",
): ParsedKey {
  const k = key.trim();
  const m = /^agent:([^:]+):([\s\S]+)$/i.exec(k);
  const agentId = (m ? m[1] : fallbackAgentId).toLowerCase() || "main";
  const rest = m ? m[2] : k;
  const lower = rest.toLowerCase();
  let kind: SessionKind = "other";
  if (lower.startsWith("subagent:") || lower.includes(":subagent:"))
    kind = "subagent";
  else if (lower.startsWith("dashboard:")) kind = "dashboard";
  else if (lower === "main" || lower === "global") kind = "main";
  return { key: k, agentId, rest, kind };
}

/**
 * A cron (automation) session: a run (`cron:<job>:run:<id>`) or a trigger
 * script's check (`cron:<job>:trigger`), which makes tool calls but has no
 * turn, so nothing ever says it ended.
 */
export function isCronKey(key: string): boolean {
  return parseSessionKey(key).rest.toLowerCase().startsWith("cron:");
}

/**
 * Sessions that never get a run on the dashboard: cron sessions (the user
 * doesn't want them there; OpenClaw reports their failures itself), and
 * OpenClaw's own housekeeping: memory flushes and
 * other side effects run under `agent:<id>:internal-session-effects:<runId>-<hash>`
 * (a new key every time; src/config/sessions/internal-session-key.ts),
 * dreaming narratives under `dreaming-narrative-…` keys, the active-memory
 * recall before each reply under `<parent key>:active-memory:<12 hex>` (a
 * new key every reply), and GitHub publication under
 * `dashboard:github-publication-<32 hex>` / `dashboard:github-<uuid v8>`. The
 * last two are what OpenClaw's own session list hides as system-created
 * (src/shared/session-list-visibility.ts, isSystemCreatedSessionRow).
 */
export function isUnreportedKey(key: string): boolean {
  const rest = parseSessionKey(key).rest.toLowerCase();
  return (
    isCronKey(key) ||
    rest.startsWith("internal-session-effects:") ||
    rest.startsWith("dreaming-narrative-") ||
    key.trim().toLowerCase().startsWith("dreaming-narrative-") ||
    /(?:^|:)active-memory:[0-9a-f]+$/.test(rest) ||
    /^dashboard:(?:github-publication-[0-9a-f]{32}|github-[0-9a-f]{8}-[0-9a-f]{4}-8[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12})$/.test(
      rest,
    )
  );
}

function utf8Bytes(s: string): number {
  return Buffer.byteLength(s, "utf8");
}

/** Cuts `s` to at most `max` UTF-8 bytes without splitting a character. */
export function truncateBytes(s: string, max: number): string {
  if (utf8Bytes(s) <= max) return s;
  let out = "";
  let n = 0;
  for (const ch of s) {
    const b = utf8Bytes(ch);
    if (n + b > max) break;
    out += ch;
    n += b;
  }
  return out;
}

function clean(s: string): string {
  // claudash run names are "any printable text": no control characters,
  // so matching them in the regex is the point.
  // eslint-disable-next-line eslint/no-control-regex
  return s.replace(/[\u0000-\u001f\u007f-\u009f]/g, "_");
}

/** The run name without the source: `<agentId>/<rest>`, hashed if too long. */
export function runNameFor(key: string, fallbackAgentId?: string): string {
  const p = parseSessionKey(key, fallbackAgentId);
  const name = clean(`${p.agentId}/${p.rest}`);
  if (utf8Bytes(name) <= MAX_RUN_NAME_BYTES) return name;
  const hash = createHash("sha256")
    .update(p.key)
    .digest("hex")
    .slice(0, HASH_HEX);
  const suffix = `~${hash}`;
  return truncateBytes(name, MAX_RUN_NAME_BYTES - suffix.length) + suffix;
}

/** The full run reference, `openclaw/<agentId>/<rest>`. */
export function runRefFor(key: string, fallbackAgentId?: string): string {
  return `${SOURCE}/${runNameFor(key, fallbackAgentId)}`;
}

export function oneLine(s: string, n: number): string {
  const t = s.split(/\s+/).filter(Boolean).join(" ");
  return t.length <= n ? t : `${t.slice(0, n)}…`;
}

/** The first non-empty line of a prompt, as a title. A cron prompt (`[cron:<id> <name>] …`) is named after its job. */
export function titleFromPrompt(
  prompt: string | undefined,
  n: number,
): string | undefined {
  if (!prompt) return undefined;
  const line = prompt
    .split(/\r?\n/)
    .map((l) => l.trim())
    .find(Boolean);
  if (!line) return undefined;
  const cron = /^\[cron:[^\s\]]+\s*([^\]]*)\]\s*(.*)$/.exec(line);
  if (cron)
    return oneLine(`cron: ${cron[1].trim() || cron[2].trim() || "job"}`, n);
  return oneLine(line, n);
}
