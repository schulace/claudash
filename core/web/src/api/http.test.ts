import { afterEach, expect, test } from "bun:test";
import { probeAuth, SESSION_PATH, RPC_PATH } from "./http";

const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
});

function fakeFetch(routes: { [path: string]: () => Response }) {
  const seen: string[] = [];
  globalThis.fetch = (async (input: RequestInfo | URL) => {
    const p =
      typeof input === "string"
        ? input
        : input instanceof URL
          ? input.toString()
          : input.url;
    seen.push(p);
    const r = routes[p];
    if (!r) return new Response("not found", { status: 404 });
    return r();
  }) as typeof fetch;
  return seen;
}

const json = (b: unknown, status = 200) =>
  new Response(JSON.stringify(b), {
    status,
    headers: { "content-type": "application/json" },
  });

test("session endpoint decides, with relative URLs only", async () => {
  const seen = fakeFetch({
    [SESSION_PATH]: () => json({ authenticated: false, auth_disabled: false }),
  });
  expect(await probeAuth()).toBe("unauthorized");
  expect(seen).toEqual(["/api/v1/session"]);
  fakeFetch({
    [SESSION_PATH]: () => json({ authenticated: false, auth_disabled: true }),
  });
  expect(await probeAuth()).toBe("ok");
  fakeFetch({
    [SESSION_PATH]: () => json({ authenticated: true, auth_disabled: false }),
  });
  expect(await probeAuth()).toBe("ok");
});

test("falls back to the /rpc 401 when there is no session endpoint", async () => {
  const seen = fakeFetch({
    [RPC_PATH]: () =>
      json({ error: { code: "unauthorized", message: "x" } }, 401),
  });
  expect(await probeAuth()).toBe("unauthorized");
  expect(seen).toEqual(["/api/v1/session", "/api/v1/rpc"]);
  fakeFetch({
    [RPC_PATH]: () =>
      json({
        ok: {
          reply: "server",
          version: "1",
          protocol: 1,
          instance_id: "i",
          started: "2026-11-23T10:00:00Z",
        },
      }),
  });
  expect(await probeAuth()).toBe("ok");
});

test("network failure is 'down', not a login prompt", async () => {
  globalThis.fetch = (async () => {
    throw new TypeError("offline");
  }) as unknown as typeof fetch;
  expect(await probeAuth()).toBe("down");
});
