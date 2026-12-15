import { expect, test } from "bun:test";
import type { JsonValue } from "../gen/serde_json/JsonValue";
import {
  agentLabel,
  appLink,
  remoteApp,
  hostAllowed,
  httpsLinkHost,
  isAgent,
  sessionLink,
  turnEnded,
} from "./agent";

const HOSTS = ["claude.ai", "chatgpt.com"];

test("agent marker: true or a name", () => {
  expect(isAgent({ agent: true })).toBe(true);
  expect(isAgent({ agent: "gpt-6-codex" })).toBe(true);
  const not: { [k: string]: JsonValue }[] = [
    {},
    { agent: false },
    { agent: "  " },
    { agent: 1 },
  ];
  not.forEach((a) => expect(isAgent(a)).toBe(false));
  expect(turnEnded({ turn_ended: true })).toBe(true);
  expect(turnEnded({ turn_ended: "true" })).toBe(false);
  expect(agentLabel({ agent: "claude-opus-5-5", effort: "high" })).toBe(
    "claude-opus-5-5 · high",
  );
  expect(agentLabel({ agent: true })).toBeNull();
  expect(agentLabel({ agent: true, effort: "low" })).toBe("low");
});

test("link hosts: https only, no user info, the same rule as the server", () => {
  expect(httpsLinkHost("https://Claude.AI/code/session_1")).toBe("claude.ai");
  expect(httpsLinkHost("https://chat.example.com:8443/a?b")).toBe(
    "chat.example.com",
  );
  [
    "javascript:alert(1)",
    "http://claude.ai/code/x",
    "https://claude.ai@evil.com/",
    "https://evil com/",
    "https://localhost/",
    "",
  ].forEach((bad) => expect(httpsLinkHost(bad)).toBeNull());
  expect(hostAllowed("www.chatgpt.com", HOSTS)).toBe(true);
  expect(hostAllowed("claude.ai.evil.com", HOSTS)).toBe(false);
  expect(hostAllowed("evilclaude.ai", HOSTS)).toBe(false);
});

test("sessionLink: allowed, asked-about, or just the resume command", () => {
  expect(
    sessionLink({ session_url: "https://claude.ai/code/session_1" }, HOSTS),
  ).toMatchObject({ host: "claude.ai", allowed: true });
  expect(
    sessionLink({ session_url: "https://agents.example.dev/s/1" }, HOSTS),
  ).toMatchObject({
    url: "https://agents.example.dev/s/1",
    host: "agents.example.dev",
    allowed: false,
  });
  // A bad URL is dropped, the rest still works.
  expect(
    sessionLink(
      { session_url: "javascript:x", resume: "codex resume c" },
      HOSTS,
    ),
  ).toMatchObject({ url: null, allowed: false, resume: "codex resume c" });
  expect(sessionLink({ cwd: "x" }, HOSTS)).toBeNull();
});

test("remoteApp: only on its platform, with an allowed scheme and host", () => {
  const attrs = {
    app_url: "openclaw://dashboard",
    app_name: "OpenClaw",
    app_platform: "mac",
    app_open_url: "https://gw.example.ts.net/claudash/open?session=s&sig=x",
  };
  const S = ["openclaw"];
  const H = ["gw.example.ts.net"];
  expect(remoteApp(attrs, S, H, "mac")).toEqual({
    href: attrs.app_url,
    openUrl: attrs.app_open_url,
    name: "OpenClaw",
  });
  expect(remoteApp(attrs, S, H, null)).toBeNull();
  expect(remoteApp(attrs, [], H, "mac")).toBeNull();
  expect(remoteApp(attrs, S, [], "mac")).toBeNull();
  expect(
    remoteApp({ ...attrs, app_open_url: "http://x.y/" }, S, H, "mac"),
  ).toBeNull();
  // Claude's app link has no platform: not a remote app.
  expect(remoteApp({ app_url: "claude://x" }, ["claude"], H, "mac")).toBeNull();
});

test("app links: only allowed schemes, nothing that breaks out of an href", () => {
  const APP = "claude://code/continue?session=local_1";
  const S = ["claude"];
  expect(appLink({ app_url: APP }, S)).toBe(APP);
  expect(appLink({ app_url: `  ${APP}  ` }, S)).toBe(APP);
  expect(appLink({ app_url: APP }, [])).toBeNull();
  [
    "javascript:alert(1)",
    "vscode://x",
    "https://claude.ai/x",
    "claude://code/a b",
    `claude://code/a${String.fromCharCode(0)}`,
    `claude://code/a${String.fromCharCode(127)}`,
    "nope",
  ].forEach((bad) => expect(appLink({ app_url: bad }, S)).toBeNull());
});
