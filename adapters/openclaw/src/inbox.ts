// The nudge inbox: one HTTP listener on 127.0.0.1 (random port, random
// bearer token) for every session of the gateway. The relay daemon's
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

export function startInbox(token: string, deliver: Deliver, known: (key: string) => boolean): Inbox {
  let server: Server | undefined;
  const base = new Promise<string>((resolve, reject) => {
    server = createServer((req, res) => {
      const reply = (code: number) => {
        try {
          if (!res.headersSent) res.writeHead(code).end();
        } catch {
          // the connection is gone
        }
      };
      try {
        if (req.method !== "POST" || req.headers.authorization !== `Bearer ${token}`) {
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
            text = String((JSON.parse(body) as { text?: unknown }).text ?? "").trim();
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
    server.on("error", reject); // before listening: fails the start; later: keeps errors from crashing the gateway
    server.listen(0, "127.0.0.1", () => resolve(`http://127.0.0.1:${(server?.address() as AddressInfo).port}`));
    server.unref();
  });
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
