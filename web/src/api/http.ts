// HTTP transport: `POST /api/v1/rpc` with a `Request` body → a `Response`.
// The browser authenticates with the session cookie (HttpOnly, set by login).
import type { Request } from "../gen/Request";
import type { Response } from "../gen/Response";
import { DashError } from "./types";

export const RPC_PATH = "/api/v1/rpc";
/**
 * Swaps the UI token for the session cookie. Assumed endpoint (not in
 * dash-proto): `POST` with JSON `{"token": "..."}`; 2xx sets an HttpOnly
 * cookie, 401 means a wrong token.
 */
export const LOGIN_PATH = "/api/v1/login";
export const HEALTH_PATH = "/api/health";

export async function rpc(request: Request, signal?: AbortSignal): Promise<Response> {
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
    throw new DashError("network", e instanceof Error ? e.message : "network error");
  }
  if (res.status === 401) throw new DashError("unauthorized", "not logged in");
  const text = await res.text();
  try {
    return JSON.parse(text) as Response;
  } catch {
    throw new DashError("protocol", `HTTP ${res.status}: ${text.slice(0, 200)}`);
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
    throw new DashError("network", e instanceof Error ? e.message : "network error");
  }
  if (res.status === 401 || res.status === 403) throw new DashError("unauthorized", "wrong token");
  if (!res.ok) throw new DashError("internal", `login failed: HTTP ${res.status}`);
}

/** Used by the WebSocket client when a connection fails before `hello`. */
export async function probeAuth(): Promise<"ok" | "unauthorized" | "down"> {
  try {
    const r = await rpc({ query: { q: "server" } });
    if ("error" in r && r.error.code === "unauthorized") return "unauthorized";
    return "ok";
  } catch (e) {
    if (e instanceof DashError && e.code === "unauthorized") return "unauthorized";
    return "down";
  }
}
