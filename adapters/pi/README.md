# Connecting pi to claudash

[pi](https://pi.dev) sessions show up on the dashboard as `pi/<session id>`,
with the same states and alerts as Claude Code sessions: running,
needs input (a dialog waits for you), idle after each turn, error, done.
Jobs the agent starts through `claudash relay run` nest under the session.

There are two parts:

| | What | Where |
|---|---|---|
| `extension/index.ts` | A pi extension. It reports the session to the relay daemon's HTTP ingest (`127.0.0.1:7702`), tells the model how to report its goal and run long jobs, and puts `CLAUDASH_OWNER` in front of each shell command. | Loaded by pi from this directory |
| `src/lib.rs` (`claudash-pi`) | The relay's side: finds the pi session a shell runs in from `PI_SESSION_ID`, which pi sets on every command. Needs a `claudash` binary built with it. | Linked into `claudash` |
| `skills/claudash/SKILL.md` | The claudash skill, for pi: no background tasks there, so long jobs run detached with `--awaited`. | Loaded by pi as a skill |

## Set up

1. The relay daemon runs on this machine (`claudash relay daemon`, as for
   Claude Code; on Windows the logon task from `scripts/windows-service.sh`).
2. Point pi at the extension and the skill, in `~/.pi/agent/settings.json`:

   ```json
   {
     "extensions": ["~/prog/claudash/adapters/pi/extension"],
     "skills": ["~/prog/claudash/adapters/pi/skills"]
   }
   ```

   Or for one run: `pi -e ~/prog/claudash/adapters/pi/extension/index.ts`.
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

## Testing

`bun run adapters/pi/test/rpc-smoke.ts` drives a real pi session over RPC
mode (two turns, one confirm dialog held for a few seconds, then quit) with
Haiku; check the run on the dashboard afterwards. It costs a fraction of a
cent.

## Not done yet

- Nudges: the relay daemon can't put a message in front of a pi session
  (`Adapter::deliver`). An extension could poll for them.
- Subagents: pi has none built in; a subagent extension's runs would need
  `owner` set to the session.
