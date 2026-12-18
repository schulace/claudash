// A stand-in for the claudash relay daemon's HTTP side, for the live test:
// records every /ingest line and /inbox registration as NDJSON instead of
// touching the real dashboard.
//   bun run fake-daemon.ts <ingest.ndjson> <inbox.ndjson> <portfile>
// GET /inboxes returns the latest registration per run (for the driver).

import { appendFileSync, writeFileSync } from "node:fs";

const [ingestFile, inboxFile, portFile] = process.argv.slice(2);
const inboxes: Record<string, unknown> = {};

const server = Bun.serve({
  port: 0,
  hostname: "127.0.0.1",
  async fetch(req) {
    const url = new URL(req.url);
    if (req.method === "GET" && url.pathname === "/health")
      return Response.json({ app: "fake-claudash-relay" });
    if (req.method === "GET" && url.pathname === "/inboxes")
      return Response.json(inboxes);
    if (req.method === "POST" && url.pathname === "/ingest") {
      const body = await req.text();
      const lines = body.split("\n").filter((l) => l.trim());
      for (const l of lines) JSON.parse(l); // a bad line fails the request, like the real one (400)
      appendFileSync(ingestFile, lines.map((l) => `${l}\n`).join(""));
      return Response.json({ accepted: lines.length });
    }
    if (req.method === "POST" && url.pathname === "/inbox") {
      const reg = (await req.json()) as { run: string; address: unknown };
      inboxes[reg.run] = reg;
      appendFileSync(
        inboxFile,
        `${JSON.stringify({ ts: new Date().toISOString(), ...reg })}\n`,
      );
      return new Response(null, { status: 204 });
    }
    return new Response("not found", { status: 404 });
  },
  error() {
    return new Response("bad request", { status: 400 });
  },
});
writeFileSync(portFile, String(server.port));
console.log(`fake claudash daemon on 127.0.0.1:${server.port}`);
