// Checks that a nudge reaches a pi session: drives a real pi session over RPC
// mode, has it run a job that fails, lets the turn end, then waits for the
// relay daemon's nudge to start a new turn on its own. Needs a relay daemon
// with nudges (and its HTTP ingest) running; point at a test one with
// CLAUDASH_RELAY_INGEST=http://127.0.0.1:<port>/ingest.
//
//   bun run adapters/pi/test/nudge-smoke.ts [--model anthropic/claude-haiku-5-5] [--wait 180]
//
// Takes about two minutes (failures wait 90 s before a nudge) and a few
// cents of API usage with Haiku. Exits 0 when the nudge arrived.

import { spawn, execSync } from "node:child_process";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";

const args = process.argv.slice(2);
const opt = (name: string, dflt: string) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : dflt;
};
const model = opt("--model", "anthropic/claude-haiku-5-5");
const waitS = Number(opt("--wait", "180"));

const ext = resolve(import.meta.dir, "../extension/index.ts");
const cli = join(execSync("npm root -g", { encoding: "utf8" }).trim(), "@earendil-works/pi-coding-agent/dist/cli.js");
const pi = spawn("node", [cli, "--mode", "rpc", "--model", model, "--thinking", "off", "-ne", "-e", ext], {
  stdio: ["pipe", "pipe", "inherit"],
  env: { ...process.env, CLAUDASH_OWNER: "" },
});

const send = (o: object) => pi.stdin.write(JSON.stringify(o) + "\n");
const t0 = Date.now();
const log = (s: string) => console.log(`[${((Date.now() - t0) / 1000).toFixed(1)}s] ${s}`);

let phase: "job" | "waiting" | "nudged" = "job";
let timer: ReturnType<typeof setTimeout> | undefined;
const finish = (code: number, why: string) => {
  log(why);
  clearTimeout(timer);
  pi.stdin.end();
  setTimeout(() => process.exit(code), 3000);
};

send({ id: "s", type: "get_state" });
send({
  id: "p0",
  type: "prompt",
  message:
    'Use the bash tool to run exactly: claudash relay run --title "pi nudge smoke" -- bash -c "echo working; exit 3" ; ' +
    "then reply with one short line saying it failed. Do not dismiss it or do anything else.",
});

createInterface({ input: pi.stdout }).on("line", (line) => {
  let r: any;
  try {
    r = JSON.parse(line);
  } catch {
    return;
  }
  if (r.type === "response" && r.id === "s") log(`session pi/${r.data?.sessionId}`);
  if (r.type === "tool_execution_start") log(`tool ${r.toolName}: ${JSON.stringify(r.args).slice(0, 120)}`);
  // The nudge arrives as a custom message and starts a turn.
  const m = r.message ?? r;
  if ((r.type === "message_start" || r.type === "message_end") && m?.role === "custom" && m?.customType === "claudash" && phase !== "nudged") {
    phase = "nudged";
    const text = typeof m.content === "string" ? m.content : JSON.stringify(m.content);
    log(`nudge received:\n${text}`);
  }
  if (r.type === "agent_settled") {
    if (phase === "job") {
      phase = "waiting";
      log(`turn over; waiting up to ${waitS} s for the nudge`);
      timer = setTimeout(() => finish(1, "no nudge arrived"), waitS * 1000);
    } else if (phase === "nudged") {
      finish(0, "the nudge started a turn and it settled");
    }
  }
});
pi.on("exit", (code) => log(`pi exited ${code}`));
