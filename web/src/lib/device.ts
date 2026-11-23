// Which machine this browser is on, so "Open in Claude app" (a claude://
// link, which only opens in the desktop app on the session's own machine)
// shows only where it can work. Remembered per browser (not a secret).
import { useSyncExternalStore } from "react";
import type { JsonValue } from "../gen/serde_json/JsonValue";
import { attrText } from "./attrs";
import { useCall } from "../api/hooks";

const KEY = "claudash.device";
const LOOPBACK = ["localhost", "127.0.0.1", "[::1]", "::1"];

const listeners = new Set<() => void>();

function load(): string | null {
  try {
    return localStorage.getItem(KEY);
  } catch {
    return null;
  }
}

let saved: string | null = typeof window === "undefined" ? null : load();

/** Set this browser's machine (`null`: work it out). */
export function setThisDevice(host: string | null): void {
  saved = host;
  try {
    if (host === null) localStorage.removeItem(KEY);
    else localStorage.setItem(KEY, host);
  } catch {
    /* private mode etc.: just don't remember */
  }
  for (const fn of listeners) fn();
}

/** The machine set in Settings, or null for automatic. */
export function useSavedDevice(): string | null {
  return useSyncExternalStore(
    (fn) => {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
    () => saved,
  );
}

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

/** This browser's machine, from Settings or worked out (see [`thisDevice`]). */
export function useThisDevice(): string | null {
  const savedHost = useSavedDevice();
  const serverHost = useServerHost();
  return thisDevice(savedHost, window.location.hostname, serverHost);
}

/** Host names compare case-insensitively (Windows shouts, WSL doesn't). */
export function sameHost(a: string | null, b: string | null): boolean {
  return a !== null && b !== null && a.toLowerCase() === b.toLowerCase();
}
