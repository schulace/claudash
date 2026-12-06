// Drives a real pi session over RPC mode to exercise the claudash extension:
// two turns, one tool call that waits on a confirm dialog (needs_input),
// then quit. Check the result on the dashboard (run pi/<id>) afterwards.
//
//   bun run adapters/pi/test/rpc-smoke.ts [--model anthropic/claude-haiku-5-5] [--hold 4000]
//
// Costs a few cents of API usage per run with Haiku.

import { spawn, execSync } from "node:child_process";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";

const args = process.argv.slice(2);
const opt = (name: string, dflt: string) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : dflt;
};
const model = opt("--model", "anthropic/claude-haiku-5-5");
const hold = Number(opt("--hold", "4000"));
const answer = opt("--answer", "no") === "yes";

const here = import.meta.dir;
const ext = resolve(here, "../extension/index.ts");
const extra = args.filter((a, i) => a === "-e" || args[i - 1] === "-e");
const cli = join(execSync("npm root -g", { encoding: "utf8" }).trim(), "@earendil-works/pi-coding-agent/dist/cli.js");

// A tiny extension that asks before a marker command, so the test does not
// depend on any guard extension being installed.
const askExt = resolve(here, "ask-on-marker.ts");

const pi = spawn(process.execPath.endsWith("bun.exe") ? "node" : process.execPath, [cli, "--mode", "rpc", "--model", model, "--thinking", "off", "-ne", "-e", ext, "-e", askExt, ...extra], {
  stdio: ["pipe", "pipe", "inherit"],
  env: { ...process.env, CLAUDASH_OWNER: "" },
});

const send = (o: object) => pi.stdin.write(JSON.stringify(o) + "\n");
const t0 = Date.now();
const log = (s: string) => console.log(`[${((Date.now() - t0) / 1000).toFixed(1)}s] ${s}`);

const prompts = [
  "Use the bash tool to run exactly: echo CLAUDASH_MARKER $CLAUDASH_OWNER . Then reply with one short line.",
  "Reply with the single word: finished",
];
let turn = 0;

send({ id: "s", type: "get_state" });
send({ id: "p0", type: "prompt", message: prompts[turn] });

const rl = createInterface({ input: pi.stdout });
rl.on("line", (line) => {
  let r: any;
  try {
    r = JSON.parse(line);
  } catch {
    return;
  }
  if (r.type === "response" && r.id === "s") log(`session ${r.data?.sessionId ?? JSON.stringify(r.data).slice(0, 120)}`);
  if (r.type === "tool_execution_start") log(`tool ${r.toolName}: ${JSON.stringify(r.args).slice(0, 100)}`);
  if (r.type === "extension_ui_request" && ["confirm", "select", "input", "editor"].includes(r.method)) {
    log(`dialog ${r.method}: ${r.title} (holding ${hold} ms, then ${answer ? "yes" : "no"})`);
    setTimeout(() => send({ type: "extension_ui_response", id: r.id, confirmed: answer }), hold);
  }
  if (r.type === "agent_settled") {
    log(`settled (aborted=${r.aborted})`);
    turn++;
    if (turn < prompts.length) setTimeout(() => send({ id: `p${turn}`, type: "prompt", message: prompts[turn] }), 1500);
    else setTimeout(() => pi.stdin.end(), 1500);
  }
});
pi.on("exit", (code) => log(`pi exited ${code}`));
