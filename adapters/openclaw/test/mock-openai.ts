// A scripted OpenAI chat-completions server for the live test, so no real
// model (and never Strata) is called. It picks a reply from the newest
// message:
//   last message is a tool result         -> text "tool finished"
//   newest user text contains [claudash   -> text "NUDGE RECEIVED"
//   DO_TOOL    -> exec: prints CLAUDASH_OWNER and the blanked ids (PowerShell)
//   DO_GOAL    -> exec: echo claudash relay describe ... --goal ...  (harmless echo)
//   DO_SLOW    -> exec: Start-Sleep 25   (a running turn to nudge)
//   DO_APPROVE -> exec: Write-Output NEEDS_APPROVAL  (the test plugin asks for approval)
//   DO_SPAWN   -> sessions_spawn: a sub-agent whose task is DO_SLOW, with a 3 s run timeout
//   "Write the context checkpoint" (compaction) -> a checkpoint of empty sections
//   DO_FAIL    -> HTTP 400 (the turn fails)
//   DO_EXEC_JSON {...} -> exec with exactly these params (e.g. {"command":"x","ask":"always"})
//   anything else -> text "ok"
// Each request is logged as one JSON line to the file in argv[2].
//   bun run mock-openai.ts <log.jsonl> <portfile>

import { appendFileSync, writeFileSync } from "node:fs";

const [logFile, portFile] = process.argv.slice(2);
type Msg = { role: string; content?: unknown; tool_calls?: unknown };

function text(c: unknown): string {
  if (typeof c === "string") return c;
  if (Array.isArray(c))
    return c
      .map((p) =>
        typeof p === "string" ? p : ((p as { text?: string })?.text ?? ""),
      )
      .join("\n");
  return "";
}

// The user turn: every user message after the last assistant or tool message
// (OpenClaw appends a runtime-context message after the prompt).
function userTurn(messages: Msg[]): string {
  let i = messages.length;
  while (i > 0 && messages[i - 1].role === "user") i--;
  return messages
    .slice(i)
    .map((m) => text(m.content))
    .join(" | ");
}

let callN = 0;
function decide(messages: Msg[]): {
  text?: string;
  tool?: string;
  name?: string;
  args?: Record<string, unknown>;
  fail?: boolean;
} {
  const last = messages.at(-1);
  const u = userTurn(messages);
  // OpenClaw compaction (sessions.compact, /compact): a checkpoint with every heading, nothing to record
  if (last?.role === "user" && u.includes("Write the context checkpoint"))
    return {
      text: [
        "Goal",
        "Pending asks",
        "In progress",
        "Next",
        "Done",
        "Decisions",
        "Constraints",
        "Exact identifiers",
        "Unverified",
      ]
        .map((h) => `## ${h}\n(none)`)
        .join("\n\n"),
    };
  if (last?.role === "user" && u.includes("[claudash"))
    return { text: "NUDGE RECEIVED" };
  if (last?.role === "tool" || last?.role === "toolResult")
    return { text: "tool finished" };
  if (u.includes("DO_FAIL")) return { fail: true };
  const json = /DO_EXEC_JSON (\{.*?\})(?:\s|$)/.exec(u);
  if (json)
    return { tool: "", args: JSON.parse(json[1]) as Record<string, unknown> };
  if (u.includes("DO_SPAWN"))
    return {
      tool: "",
      name: "sessions_spawn",
      args: {
        task: "DO_SLOW run the slow thing",
        label: "w3 slow child",
        runTimeoutSeconds: 3,
        mode: "run",
      },
    };
  if (u.includes("DO_TOOL"))
    return {
      tool: 'Write-Output "OWNER=$env:CLAUDASH_OWNER CC=[$env:CLAUDE_CODE_SESSION_ID] PI=[$env:PI_SESSION_ID] CLAUDECODE=[$env:CLAUDECODE]"',
    };
  if (u.includes("DO_GOAL"))
    return {
      tool: 'echo claudash relay describe --title "live test" --goal "check the openclaw adapter"',
    };
  if (u.includes("DO_SLOW"))
    return { tool: "Start-Sleep -Seconds 25; Write-Output slept" };
  if (u.includes("DO_APPROVE")) return { tool: "Write-Output NEEDS_APPROVAL" };
  return { text: "ok" };
}

function sse(res: object[]): Response {
  const body = `${res.map((r) => `data: ${JSON.stringify(r)}\n\n`).join("")}data: [DONE]\n\n`;
  return new Response(body, {
    headers: { "content-type": "text/event-stream" },
  });
}

const server = Bun.serve({
  port: 0,
  hostname: "127.0.0.1",
  async fetch(req) {
    const url = new URL(req.url);
    if (url.pathname.endsWith("/models"))
      return Response.json({
        object: "list",
        data: [{ id: "mock-1", object: "model" }],
      });
    if (!url.pathname.endsWith("/chat/completions"))
      return new Response("not found", { status: 404 });
    const body = (await req.json()) as {
      model: string;
      stream?: boolean;
      messages: Msg[];
      tools?: Array<{ function?: { name?: string } }>;
    };
    const d = decide(body.messages ?? []);
    const sys = text(
      body.messages?.find((m) => m.role === "system" || m.role === "developer")
        ?.content,
    );
    const lastUser = userTurn(body.messages ?? []).replace(/\s+/g, " ");
    appendFileSync(
      logFile,
      `${JSON.stringify({
        ts: new Date().toISOString(),
        n: body.messages?.length,
        last: body.messages?.at(-1)?.role,
        lastUser: lastUser.slice(0, 200),
        lastTool:
          body.messages?.at(-1)?.role === "tool"
            ? text(body.messages.at(-1)?.content).slice(0, 240)
            : undefined,
        tools: (body.tools ?? [])
          .map((t) => t.function?.name)
          .filter(Boolean)
          .slice(0, 40),
        sysClaudash: /claudash dashboard as the run (\S+)/.exec(sys)?.[1],
        goalLine: sys.includes("Give this session a dashboard goal"),
        decision: d,
      })}\n`,
    );
    if (d.fail)
      return Response.json(
        {
          error: {
            message: "mock: DO_FAIL asked for a failure",
            type: "invalid_request_error",
          },
        },
        { status: 400 },
      );
    const id = `chatcmpl-${++callN}`;
    const base = {
      id,
      object: "chat.completion.chunk",
      created: Math.floor(Date.now() / 1000),
      model: body.model,
    };
    const usage = { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15 };
    if (d.tool !== undefined) {
      const call = {
        index: 0,
        id: `call_${callN}`,
        type: "function",
        function: {
          name: d.name ?? "exec",
          arguments: JSON.stringify(d.args ?? { command: d.tool }),
        },
      };
      if (!body.stream)
        return Response.json({
          ...base,
          object: "chat.completion",
          choices: [
            {
              index: 0,
              message: {
                role: "assistant",
                content: null,
                tool_calls: [
                  { id: call.id, type: "function", function: call.function },
                ],
              },
              finish_reason: "tool_calls",
            },
          ],
          usage,
        });
      return sse([
        {
          ...base,
          choices: [
            {
              index: 0,
              delta: { role: "assistant", tool_calls: [call] },
              finish_reason: null,
            },
          ],
        },
        {
          ...base,
          choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }],
          usage,
        },
      ]);
    }
    if (!body.stream)
      return Response.json({
        ...base,
        object: "chat.completion",
        choices: [
          {
            index: 0,
            message: { role: "assistant", content: d.text },
            finish_reason: "stop",
          },
        ],
        usage,
      });
    return sse([
      {
        ...base,
        choices: [
          {
            index: 0,
            delta: { role: "assistant", content: d.text },
            finish_reason: null,
          },
        ],
      },
      {
        ...base,
        choices: [{ index: 0, delta: {}, finish_reason: "stop" }],
        usage,
      },
    ]);
  },
});
writeFileSync(portFile, String(server.port));
console.log(`mock openai on 127.0.0.1:${server.port}, log ${logFile}`);
