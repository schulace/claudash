# Connecting pi to claudash

[pi](https://pi.dev) sessions show up on the dashboard as `pi/<session id>`,
with the same states as Claude Code sessions: running,
needs input (a dialog waits for you), idle after each turn, error, done.
Jobs the agent starts through `claudash relay run` nest under the session.

There are two parts:

| | What | Where |
|---|---|---|
| `extension/index.ts` | A pi extension. It reports the session to the relay daemon's HTTP ingest (`127.0.0.1:7702`), tells the model how to report its goal and run long jobs, puts `CLAUDASH_OWNER` in front of each shell command, and takes the daemon's nudges (see below). | Loaded by pi from this directory |
| `src/lib.rs` (`claudash-pi`) | The relay's side: finds the pi session a shell runs in from `PI_SESSION_ID`, which pi sets on every command, and delivers nudges to the extension. Needs a `claudash` binary built with it. | Linked into `claudash` |
| `skills/claudash/SKILL.md` | The claudash skill, for pi: no background tasks there, so long jobs run detached with `--awaited`. | Loaded by pi as a skill |

## Set up

1. The relay daemon runs on this machine (`claudash relay daemon`, as for
   Claude Code; on Windows the logon task from `scripts/windows-service.sh`).
2. Point pi at the extension and the skill, in `~/.pi/agent/settings.json`:

   ```json
   {
     "extensions": ["~/prog/personal/claudash/adapters/pi/extension"],
     "skills": ["~/prog/personal/claudash/adapters/pi/skills"]
   }
   ```

   Or for one run: `pi -e ~/prog/personal/claudash/adapters/pi/extension/index.ts`.
3. For the claudash MCP tools, add the server to `~/.pi/agent/mcp.json`:

   ```json
   {
     "mcpServers": {
       "claudash": {
         "url": "http://<server>:7700/mcp",
         "headers": { "Authorization": "Bearer ${CLAUDASH_AGENT_TOKEN}" }
       }
     }
   }
   ```

## Environment the extension reads

| Variable | Default | Meaning |
|---|---|---|
| `CLAUDASH_RELAY_INGEST` | `http://127.0.0.1:7702/ingest` | Where to post |
| `CLAUDASH_BIN` | `claudash` | For `relay project` and `relay adopt` |
| `CLAUDASH_PI_SURFACE` | `pi`, or `pi <mode>` | Badge for a GUI host, e.g. `pi-web` |
| `CLAUDASH_PI_SESSION_URL` | none | Link template for a GUI host, e.g. `https://host/?session={id}` (https only) |

## Nudges

When a job of a pi session goes silent, lost or fails, the relay daemon
tells the session, as it does Claude Code sessions (see the main README).
The extension listens on `127.0.0.1` (a random port, with a random token)
and registers that inbox with the daemon (`POST /inbox` next to
`/ingest`; `CLAUDASH_RELAY_INBOX` overrides it) when the session starts
and after each turn, and forgets it when the session ends. The daemon
posts the message there, and the extension hands it to pi as a custom
message (`customType: "claudash"`): it steers a running turn, or starts a
turn when the session is idle. A job under a pi session that was itself
started from a Claude Code shell is told to the pi session only.

## Testing

`bun run adapters/pi/test/rpc-smoke.ts` drives a real pi session over RPC
mode (two turns, one confirm dialog held for a few seconds, then quit) with
Haiku; check the run on the dashboard afterwards. It costs a fraction of a
cent.

`bun run adapters/pi/test/nudge-smoke.ts` checks nudges: the pi session
runs a job that fails, and the test waits (about two minutes) for the
daemon's nudge to start a turn. It needs a daemon with nudges; point it at
a test one with `CLAUDASH_RELAY_INGEST=http://127.0.0.1:<port>/ingest`.

## Not done yet

- Pre-empting nudges: Claude Code jobs that fail inside a command the
  agent waits on aren't nudged (the hooks track open calls); pi's extension
  doesn't report its open calls yet, so pi gets the nudge after 90 s.
- Subagents: pi has none built in; a subagent extension's runs would need
  `owner` set to the session.
