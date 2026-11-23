// Mock claudash server (Bun.serve) for UI development: `/api/v1/rpc`,
// `/api/v1/ws` (hello, call/watch/cancel, ping), `/api/v1/ingest` (NDJSON),
// `/api/v1/login`, `/api/v1/session`, `/api/health`, with live fake data.
//
//   MOCK_PORT=7799    port (default 7799)
//   MOCK_TOKEN=secret require login with this UI token (default: no auth)
//   MOCK_CHAOS=1      drop connections and send resyncs now and then
//
// `acquire` with `wait` answers at once with the lease as it is (granted
// or queued), which is what the real server returns when a wait runs out.
import type { ServerWebSocket } from "bun";
import type { ClientFrame } from "../src/gen/ClientFrame";
import type { ServerFrame } from "../src/gen/ServerFrame";
import type { Request } from "../src/gen/Request";
import type { Message } from "../src/gen/Message";
import { Store } from "./store";
import { startScenario } from "./scenario";
import { newWatch, updateFor, type WatchState } from "./watch";

const PORT = Number(process.env.MOCK_PORT ?? 7799);
const TOKEN = process.env.MOCK_TOKEN ?? "";
const CHAOS = process.env.MOCK_CHAOS === "1";
const COOKIE = "claudash_session";
const MAX_BUFFERED = 1 << 20;

const store = new Store();
const step = startScenario(store);
setInterval(() => step(Date.now()), 1000);

const sessions = new Set<string>();

interface Conn {
  watches: Map<number, WatchState>;
  /** Watches that got `resync` and wait for the client to watch again. */
  resynced: Set<number>;
}
const conns = new Set<ServerWebSocket<Conn>>();

function sendFrame(ws: ServerWebSocket<Conn>, f: ServerFrame) {
  ws.send(JSON.stringify(f));
}

store.onChange((c) => {
  for (const ws of conns) {
    for (const [id, w] of ws.data.watches) {
      if (ws.data.resynced.has(id)) continue;
      const u = updateFor(w, c, store);
      if (!u) continue;
      if (ws.getBufferedAmount() > MAX_BUFFERED) {
        // Slow client: tell it to watch again instead of queueing more.
        ws.data.resynced.add(id);
        sendFrame(ws, { type: "update", id, update: { update: "resync" } });
        continue;
      }
      sendFrame(ws, { type: "update", id, update: u });
    }
  }
});

if (CHAOS) {
  setInterval(() => {
    const all = [...conns];
    const ws = all[Math.floor(Math.random() * all.length)];
    if (ws && Math.random() < 0.5) ws.close(1012, "chaos: restart");
  }, 90_000);
  setInterval(() => {
    for (const ws of conns) {
      const ids = [...ws.data.watches.keys()];
      const id = ids[Math.floor(Math.random() * ids.length)];
      if (id !== undefined) {
        ws.data.resynced.add(id);
        sendFrame(ws, { type: "update", id, update: { update: "resync" } });
      }
    }
  }, 60_000);
}

function authed(req: globalThis.Request): boolean {
  if (!TOKEN) return true;
  const auth = req.headers.get("authorization");
  if (auth === `Bearer ${TOKEN}`) return true;
  const cookie = req.headers.get("cookie") ?? "";
  const m = new RegExp(`(?:^|;\\s*)${COOKIE}=([^;]+)`).exec(cookie);
  return !!m && sessions.has(m[1]!);
}

const json = (
  body: unknown,
  status = 200,
  headers: Record<string, string> = {},
) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json", ...headers },
  });

function isRequest(x: unknown): x is Request {
  return (
    typeof x === "object" && x !== null && ("query" in x || "command" in x)
  );
}

const server = Bun.serve<Conn, never>({
  port: PORT,
  hostname: "127.0.0.1",
  async fetch(req, srv) {
    const url = new URL(req.url);
    const path = url.pathname;
    if (path === "/api/health")
      return json({
        app: "claudash",
        version: "0.0.0-mock",
        instance_id: store.instanceId,
        data_dir: "(mock)",
      });
    if (path === "/api/v1/session")
      return json({ authenticated: authed(req), auth_disabled: !TOKEN });
    if (path === "/api/v1/login" && req.method === "POST") {
      const body = (await req.json().catch(() => null)) as {
        token?: unknown;
      } | null;
      if (TOKEN && body?.token !== TOKEN)
        return json(
          { error: { code: "unauthorized", message: "wrong token" } },
          401,
        );
      const sid = crypto.randomUUID();
      sessions.add(sid);
      return new Response(null, {
        status: 204,
        headers: {
          "set-cookie": `${COOKIE}=${sid}; HttpOnly; SameSite=Strict; Path=/`,
        },
      });
    }
    if (!authed(req))
      return json(
        { error: { code: "unauthorized", message: "log in first" } },
        401,
      );
    if (path === "/api/v1/ws") {
      if (
        srv.upgrade(req, { data: { watches: new Map(), resynced: new Set() } })
      )
        return undefined;
      return new Response("expected a WebSocket upgrade", { status: 400 });
    }
    if (path === "/api/v1/rpc" && req.method === "POST") {
      const body = await req.json().catch(() => undefined);
      if (!isRequest(body))
        return json(
          { error: { code: "bad_request", message: "body must be a Request" } },
          400,
        );
      return json(store.handle(body));
    }
    if (path === "/api/v1/ingest" && req.method === "POST") {
      const text = await req.text();
      const messages: Message[] = [];
      for (const line of text.split("\n"))
        if (line.trim()) messages.push(JSON.parse(line) as Message);
      return json({ ok: store.ingest({ v: 1, messages }) });
    }
    return new Response("not found", { status: 404 });
  },
  websocket: {
    open(ws) {
      conns.add(ws);
      sendFrame(ws, {
        type: "hello",
        protocol: 1,
        version: "0.0.0-mock",
        instance_id: store.instanceId,
      });
    },
    close(ws) {
      conns.delete(ws);
    },
    message(ws, raw) {
      let f: ClientFrame;
      try {
        f = JSON.parse(String(raw)) as ClientFrame;
      } catch {
        ws.close(1003, "bad frame");
        return;
      }
      switch (f.op) {
        case "ping":
          sendFrame(ws, { type: "pong" });
          return;
        case "call":
          sendFrame(ws, {
            type: "reply",
            id: f.id,
            response: store.handle(f.request),
          });
          return;
        case "watch": {
          // Reply and register together, so no change falls in between.
          const response = store.query(f.query);
          sendFrame(ws, { type: "reply", id: f.id, response });
          if ("ok" in response)
            ws.data.watches.set(f.id, newWatch(f.query, store));
          else
            sendFrame(ws, {
              type: "ended",
              id: f.id,
              reason: response.error.message,
            });
          return;
        }
        case "cancel":
          ws.data.watches.delete(f.id);
          ws.data.resynced.delete(f.id);
          sendFrame(ws, { type: "ended", id: f.id });
          return;
      }
    },
  },
});

console.log(
  `claudash mock on http://${server.hostname}:${server.port}${TOKEN ? " (token required)" : ""}${CHAOS ? " (chaos)" : ""}`,
);
