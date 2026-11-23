import { expect, test } from "bun:test";
import {
  claudeLink,
  openLinks,
  safeClaudeAppUrl,
  safeClaudeUrl,
  surfaceLabel,
} from "./claude";

const APP =
  "claude://code/continue?session=local_00000000-0000-4000-8000-000000000001";

test("only https://claude.ai/ URLs become links", () => {
  expect(safeClaudeUrl("https://claude.ai/code/session_01ABC")).toBe(
    "https://claude.ai/code/session_01ABC",
  );
  for (const bad of [
    "javascript:alert(1)",
    "http://claude.ai/code/x",
    "https://claude.ai.evil.com/x",
    "https://evil.com/?https://claude.ai/",
    "https://claude.ai@evil.com/",
    42,
    null,
    undefined,
    "",
  ])
    expect(safeClaudeUrl(bad as never)).toBeNull();
});

test("surfaces", () => {
  expect(surfaceLabel("cloud", true)).toBe("cloud");
  expect(surfaceLabel("remote_control", true)).toBe("remote control");
  expect(surfaceLabel("claude-desktop", false)).toBe("desktop");
  expect(surfaceLabel("cli", false)).toBe("cli");
  expect(surfaceLabel(null, true)).toBe("remote control");
  expect(surfaceLabel(null, false)).toBeNull();
});

test("claudeLink: only for claude-code runs with something to offer", () => {
  expect(
    claudeLink("train/a", { claude_url: "https://claude.ai/code/session_1" }),
  ).toBeNull();
  expect(claudeLink("claude-code/a", { cwd: "x" })).toBeNull();
  expect(
    claudeLink("claude-code/a", {
      claude_url: "https://claude.ai/code/session_1",
      claude_surface: "remote_control",
    }),
  ).toMatchObject({
    url: "https://claude.ai/code/session_1",
    surface: "remote control",
  });
  const desk = claudeLink("claude-code/b", {
    claude_surface: "claude-desktop",
    claude_title: "Docs pass",
    claude_resume: "claude --resume b",
  });
  expect(desk).toMatchObject({
    url: null,
    surface: "desktop",
    title: "Docs pass",
    resume: "claude --resume b",
  });
  // A bad URL is dropped, the rest still works.
  expect(
    claudeLink("claude-code/c", {
      claude_url: "javascript:x",
      claude_resume: "claude --resume c",
    }),
  ).toMatchObject({ url: null, resume: "claude --resume c" });
});

test("only claude://code/ URLs become app links", () => {
  expect(safeClaudeAppUrl(APP)).toBe(APP);
  expect(safeClaudeAppUrl(`  ${APP}  `)).toBe(APP);
  for (const bad of [
    "claude://settings",
    "claude://code",
    "CLAUDE://code/continue",
    "https://claude.ai/code/x",
    "javascript:claude://code/",
    "claude://code/continue?session=a b",
    "claude://code/continue?session=a\nb",
    "claude://code/\u0000",
    42,
    null,
    undefined,
    "",
  ])
    expect(safeClaudeAppUrl(bad as never)).toBeNull();
});

test("openLinks: claude.ai first, then the app; both when both exist", () => {
  const both = claudeLink("claude-code/a", {
    claude_url: "https://claude.ai/code/session_1",
    claude_app_url: APP,
  });
  expect(both).not.toBeNull();
  expect(openLinks(both!, true)).toEqual([
    { kind: "web", href: "https://claude.ai/code/session_1" },
    { kind: "app", href: APP },
  ]);
  // An app link alone is enough to make a ClaudeLink.
  const app = claudeLink("claude-code/b", { claude_app_url: APP });
  expect(app).toMatchObject({ url: null, appUrl: APP });
  expect(openLinks(app!, true)).toEqual([{ kind: "app", href: APP }]);
  // From another machine the app link can't open the session: not offered.
  expect(openLinks(app!, false)).toEqual([]);
  expect(openLinks(both!, false)).toEqual([
    { kind: "web", href: "https://claude.ai/code/session_1" },
  ]);
  // A bad app link is dropped: back to the resume fallback.
  const bad = claudeLink("claude-code/c", {
    claude_app_url: "https://evil.com/",
    claude_resume: "claude --resume c",
  });
  expect(bad).toMatchObject({ appUrl: null, resume: "claude --resume c" });
  expect(openLinks(bad!, true)).toEqual([]);
  expect(claudeLink("claude-code/d", { claude_app_url: "nope" })).toBeNull();
});
