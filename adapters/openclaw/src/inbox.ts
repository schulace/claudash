// The nudge inbox: one HTTP listener on 127.0.0.1 (a fixed port, so the
// address the daemon holds survives a gateway restart; a random one when
// that is taken, and a persisted bearer token) for every session of the gateway. The relay daemon's
// generic `http-inbox` adapter POSTs `{"text": "..."}` to
// `/nudge/<urlencoded sessionKey>`; `deliver` hands it to that session.
//
// Answers: 204 delivered, 400 bad body, 403 bad token, 404 unknown path or
// session, 503 delivery failed. The daemon counts anything but 2xx as a
// failed delivery and drops the inbox after 3 in a row, so the adapter
// registers again after each turn.

import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";

export const NUDGE_MAX = 16_000;

export type Deliver = (sessionKey: string, text: string) => Promise<boolean>;

export type Inbox = {
  /** `http://127.0.0.1:<port>/nudge/<encoded key>` once listening. */
  urlFor: (sessionKey: string) => Promise<string>;
  token: string;
  close: () => Promise<void>;
};

export function nudgePath(sessionKey: string): string {
  return `/nudge/${encodeURIComponent(sessionKey)}`;
}

export const DEFAULT_PORT = 18769;

/**
 * `retry`: how often a taken fixed port is tried again (every `retryMs`)
 * before a random one: a plugin replacement closes the old listener a moment
 * after the new one starts.
 */
export function startInbox(
  token: string,
  deliver: Deliver,
  known: (key: string) => boolean,
  port = DEFAULT_PORT,
  retry = { times: 3, ms: 250 },
): Inbox {
  let server: Server | undefined;
  const make = () =>
    createServer((req, res) => {
      const reply = (code: number) => {
        try {
          if (!res.headersSent) res.writeHead(code).end();
        } catch {
          // the connection is gone
        }
      };
      try {
        if (
          req.method !== "POST" ||
          req.headers.authorization !== `Bearer ${token}`
        ) {
          req.resume();
          return reply(403);
        }
        const m = /^\/nudge\/([^/?#]+)$/.exec(req.url ?? "");
        let key = "";
        try {
          key = m ? decodeURIComponent(m[1]) : "";
        } catch {
          key = "";
        }
        if (!key || !known(key)) {
          req.resume();
          return reply(404);
        }
        let body = "";
        req.setEncoding("utf8");
        req.on("data", (c: string) => {
          body += c;
          if (body.length > NUDGE_MAX) {
            reply(413);
            req.destroy();
          }
        });
        req.on("error", () => {});
        req.on("end", () => {
          // Nothing here may throw: it runs inside the gateway process.
          let text = "";
          try {
            const parsed = JSON.parse(body) as { text?: unknown };
            text = typeof parsed.text === "string" ? parsed.text.trim() : "";
          } catch {
            text = "";
          }
          if (!text) return reply(400);
          deliver(key, text).then(
            (ok) => reply(ok ? 204 : 503),
            () => reply(503),
          );
        });
      } catch {
        reply(500);
      }
    });

  // A taken port (EADDRINUSE; EACCES on Windows) falls back to a random one.
  const listen = (p: number) =>
    new Promise<string>((resolve, reject) => {
      const srv = make();
      server = srv;
      srv.once("error", reject);
      srv.listen(p, "127.0.0.1", () => {
        srv.removeListener("error", reject);
        srv.on("error", () => {}); // later errors must not crash the gateway
        resolve(`http://127.0.0.1:${(srv.address() as AddressInfo).port}`);
      });
      srv.unref();
    });
  const taken = (e: { code?: string }) =>
    e?.code === "EADDRINUSE" || e?.code === "EACCES";
  const fixed = async (): Promise<string> => {
    // Sequential retry with backoff: the next attempt waits for the sleep.
    /* eslint-disable eslint/no-await-in-loop */
    for (let i = 0; ; i++) {
      try {
        return await listen(port);
      } catch (e) {
        if (port === 0 || !taken(e as { code?: string })) throw e;
        if (i >= retry.times) return listen(0);
        await new Promise((r) => setTimeout(r, retry.ms));
      }
      /* eslint-enable eslint/no-await-in-loop */
    }
  };
  const base = fixed();
  base.catch(() => {});
  return {
    token,
    urlFor: async (key) => `${await base}${nudgePath(key)}`,
    close: () =>
      new Promise((r) => {
        if (!server) return r();
        server.close(() => r());
        server.closeAllConnections?.();
      }),
  };
}
