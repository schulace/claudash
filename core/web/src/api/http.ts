// HTTP transport: `POST /api/v1/rpc` with a `Request` body → a `Response`.
// The browser authenticates with the session cookie (HttpOnly, set by login).
import type { Request } from "../gen/Request";
import type { Response } from "../gen/Response";
import { ClaudashError } from "./types";

export const RPC_PATH = "/api/v1/rpc";
/**
 * Swaps the UI token for the session cookie. Assumed endpoint (not in
 * claudash-proto): `POST` with JSON `{"token": "..."}`; 2xx sets an HttpOnly
 * cookie, 401 means a wrong token.
 */
export const LOGIN_PATH = "/api/v1/login";
export const HEALTH_PATH = "/api/health";

export async function rpc(
  request: Request,
  signal?: AbortSignal,
): Promise<Response> {
  let res: globalThis.Response;
  try {
    res = await fetch(RPC_PATH, {
      method: "POST",
      headers: { "content-type": "application/json" },
      credentials: "same-origin",
      body: JSON.stringify(request),
      signal,
    });
  } catch (e) {
    throw new ClaudashError(
      "network",
      e instanceof Error ? e.message : "network error",
    );
  }
  if (res.status === 401)
    throw new ClaudashError("unauthorized", "not logged in");
  const text = await res.text();
  try {
    return JSON.parse(text) as Response;
  } catch {
    throw new ClaudashError(
      "protocol",
      `HTTP ${res.status}: ${text.slice(0, 200)}`,
    );
  }
}

export async function login(token: string): Promise<void> {
  let res: globalThis.Response;
  try {
    res = await fetch(LOGIN_PATH, {
      method: "POST",
      headers: { "content-type": "application/json" },
      credentials: "same-origin",
      body: JSON.stringify({ token }),
    });
  } catch (e) {
    throw new ClaudashError(
      "network",
      e instanceof Error ? e.message : "network error",
    );
  }
  if (res.status === 401 || res.status === 403)
    throw new ClaudashError("unauthorized", "wrong token");
  if (!res.ok)
    throw new ClaudashError("internal", `login failed: HTTP ${res.status}`);
}

/** `GET /api/v1/session` (no auth): whether this browser is logged in. */
export const SESSION_PATH = "/api/v1/session";

export interface SessionInfo {
  authenticated: boolean;
  auth_disabled: boolean;
}

function isSessionInfo(x: unknown): x is SessionInfo {
  return (
    typeof x === "object" &&
    x !== null &&
    typeof (x as SessionInfo).authenticated === "boolean"
  );
}

/**
 * Do we need the login page? Asks `/api/v1/session`; if that endpoint is
 * missing or odd, falls back to whether `/rpc` answers 401.
 */
export async function probeAuth(): Promise<"ok" | "unauthorized" | "down"> {
  try {
    const res = await fetch(SESSION_PATH, {
      credentials: "same-origin",
      headers: { accept: "application/json" },
    });
    if (res.ok) {
      const body: unknown = await res.json().catch(() => null);
      if (isSessionInfo(body))
        return body.authenticated || body.auth_disabled ? "ok" : "unauthorized";
    }
  } catch {
    return "down";
  }
  try {
    const r = await rpc({ query: { q: "server" } });
    if ("error" in r && r.error.code === "unauthorized") return "unauthorized";
    return "ok";
  } catch (e) {
    if (e instanceof ClaudashError && e.code === "unauthorized")
      return "unauthorized";
    return "down";
  }
}
