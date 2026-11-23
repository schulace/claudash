import { expect, test } from "bun:test";
import { claudeLink, safeClaudeUrl, surfaceLabel } from "./claude";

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
