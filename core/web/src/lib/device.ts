// Which machine this browser is on, so "Open in app" (a desktop-app deep
// link, e.g. claude://, which only opens on the session's own machine)
// shows only where it can work. Remembered per browser (not a secret).
import type { JsonValue } from "../gen/serde_json/JsonValue";
import { attrText } from "./attrs";
import { useCall } from "../api/hooks";
import { stored } from "./stored";

const LOOPBACK = ["localhost", "127.0.0.1", "[::1]", "::1"];

const saved = stored<string | null>(
  "claudash.device",
  (raw) => raw,
  (v) => v,
);

/** Set this browser's machine (`null`: work it out). */
export const setThisDevice = saved.set;

/** The machine set in Settings, or null for automatic. */
export const useSavedDevice = saved.use;

/**
 * This browser's machine: the one set in Settings, else the server's own
 * machine when the page came over loopback, else unknown (null).
 */
export function thisDevice(
  savedHost: string | null,
  pageHost: string,
  serverHost: string | null,
): string | null {
  if (savedHost) return savedHost;
  return LOOPBACK.includes(pageHost.toLowerCase()) ? serverHost : null;
}

/**
 * The machine a run is on: `attrs.host` (the relay sends it), else the
 * host part of its project location (`host:path`).
 */
export function runHost(attrs: { [k: string]: JsonValue }): string | null {
  const host = attrText(attrs.host);
  if (host) return host;
  const loc = attrText(attrs.project_loc);
  const i = loc?.indexOf(":") ?? -1;
  return loc && i > 0 ? loc.slice(0, i) : null;
}

/** The server's own host name (`ServerInfo.host`), fetched once. */
export function useServerHost(): string | null {
  const info = useCall({ q: "server" });
  return info.data?.host ?? null;
}

const NO_SCHEMES: readonly string[] = [];

/** The URL schemes desktop-app links may use (`[links] app_schemes`). */
export function useAppSchemes(): readonly string[] {
  const info = useCall({ q: "server" });
  return info.data?.app_schemes ?? NO_SCHEMES;
}

/** This browser's machine, from Settings or worked out (see [`thisDevice`]). */
export function useThisDevice(): string | null {
  const savedHost = useSavedDevice();
  const serverHost = useServerHost();
  return thisDevice(savedHost, window.location.hostname, serverHost);
}

/** This browser's OS as `attrs.app_platform` names it; only "mac" so far. */
export function browserPlatform(
  platform = navigator.platform,
  touchPoints = navigator.maxTouchPoints,
): string | null {
  // An iPad also says "MacIntel", but has a touch screen.
  return platform.startsWith("Mac") && touchPoints <= 1 ? "mac" : null;
}

/** Host names compare case-insensitively (Windows shouts, WSL doesn't). */
export function sameHost(a: string | null, b: string | null): boolean {
  return a !== null && b !== null && a.toLowerCase() === b.toLowerCase();
}
