// "Open in OpenClaw" on the dashboard. The Mac app has a link that brings it
// to the front (openclaw://dashboard) but none that opens a session
// (openclaw/openclaw#204020), so the dashboard also POSTs to this plugin's
// `/claudash/open` route on the gateway. The plugin's Control UI code
// (../dist/control-ui/index.js), running inside the app, then takes the request
// and opens the session there. An app that was closed takes it once loaded.
//
// The route has no gateway login (the dashboard is another origin), so each
// URL is signed for its session: only someone who sees the run can use it.

import { createHmac, timingSafeEqual } from "node:crypto";
import { parseSessionKey } from "./naming.ts";

export const OPEN_PATH = "/claudash/open";
/** Time for a closed app to start and take the request. */
export const OPEN_TTL_MS = 60_000;

export type OpenTarget = { sessionKey: string; agentId: string };

export class Opener {
  private pending: (OpenTarget & { at: number }) | undefined;

  constructor(
    private readonly secret: string,
    private readonly notify: () => void,
    private readonly now: () => number = Date.now,
  ) {}

  private sign(key: string): string {
    return createHmac("sha256", this.secret)
      .update(`open:${key}`)
      .digest("hex");
  }

  urlFor(key: string, origin: string): string {
    const u = new URL(OPEN_PATH, origin);
    u.searchParams.set("session", key);
    u.searchParams.set("sig", this.sign(key));
    return u.href;
  }

  /** Answers the dashboard's POST with an HTTP status. */
  request(method: string | undefined, url: string | undefined): number {
    if (method !== "POST") return 405;
    const q = new URL(url ?? "", "http://x").searchParams;
    const key = q.get("session") ?? "";
    const want = Buffer.from(this.sign(key));
    const got = Buffer.from(q.get("sig") ?? "");
    if (!key || got.length !== want.length || !timingSafeEqual(got, want))
      return 403;
    this.pending = {
      sessionKey: key,
      agentId: parseSessionKey(key).agentId,
      at: this.now(),
    };
    this.notify();
    return 204;
  }

  /** The session to open, once. */
  take(): OpenTarget | null {
    const p = this.pending;
    this.pending = undefined;
    return p && this.now() - p.at <= OPEN_TTL_MS
      ? { sessionKey: p.sessionKey, agentId: p.agentId }
      : null;
  }
}
