# Connecting OpenClaw to claudash

[OpenClaw](https://openclaw.ai) sessions show up on the dashboard as
`openclaw/<agentId>/<rest of the session key>` (`agent:main:main` →
`openclaw/main/main`),
with the same states as Claude Code and pi sessions: running, needs input
(an approval waits), idle after each turn, error, done. Jobs the agent
starts through `claudash relay run` nest under the session, and the relay
daemon's nudges reach it.

One OpenClaw gateway hosts every session, so this is a single in-process
plugin. It needs no claudash binary of its own: it speaks the relay
daemon's NDJSON ingest, and nudges come through the daemon's generic
`http-inbox` adapter.

|                            | What                                                                                 |
| -------------------------- | ------------------------------------------------------------------------------------ |
| `index.ts`                 | Plugin entry: maps OpenClaw hooks onto the adapter, runs the nudge inbox             |
| `src/adapter.ts`           | Per-session state machine (hook events in, ingest messages out); no OpenClaw imports |
| `src/naming.ts`            | Session key → run name, hashed past claudash's 128-byte limit                        |
| `src/queue.ts`             | Ordered NDJSON queue to `/ingest` with backoff; never throws                         |
| `src/inbox.ts`             | The nudge listener                                                                   |
| `skills/claudash/SKILL.md` | The claudash skill for OpenClaw (bash via enclave-exec, `detach` for long jobs)      |
| `test/`                    | Unit tests and the live test (see below)                                             |

Pinned to OpenClaw **2026.12.10** (`peerDependencies`): every plugin API it
uses is `@experimental`. Re-run the tests before bumping it.

## Set up

1. The relay daemon runs on this machine (`claudash relay daemon`; on
   Windows the logon task), built with the `http-inbox` adapter for nudges.
2. Load the plugin and grant its hook gates, in the OpenClaw config:

   ```json5
   {
     plugins: {
       load: { paths: ["C:/Users/<you>/prog/claudash/adapters/openclaw"] },
       allow: ["claudash"],
       entries: {
         claudash: {
           enabled: true,
           // set explicitly so `openclaw doctor` can't drop them
           hooks: {
             allowConversationAccess: true,
             allowPromptModification: true,
           },
           config: {
             sessionUrlBase: "https://enclave.mahi-morpho.ts.net", // where the Control UI is reached
           },
         },
       },
     },
     skills: {
       load: {
         extraDirs: ["C:/Users/<you>/prog/claudash/adapters/openclaw/skills"],
       },
     },
     mcp: {
       servers: {
         claudash: {
           url: "http://<server>:7700/mcp",
           headers: { Authorization: "Bearer ${CLAUDASH_AGENT_TOKEN}" },
         },
       },
     },
   }
   ```

   Or `openclaw plugins install --link <this dir> --force --accept-capabilities`;
   the manifest declares `contracts.conversationAccess: ["read"]`, so an
   approved install needs no `allowConversationAccess`, but a
   `plugins.load.paths` entry does. Without `plugins.allow` the gateway
   warns that it can't verify the plugin's origin, and loads it anyway.

### Gates

| Gate (`plugins.entries.claudash.hooks`)            | Needed for                                                                                                        |
| -------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| `allowConversationAccess: true`                    | `before_prompt_build` (turn start, title, the prompt line), `agent_end` (turn end, errors), `llm_output` (effort) |
| `allowPromptModification` not `false` (default on) | the prompt line (`appendSystemContext`) and steering a running turn with a nudge (`steerActiveRun`)               |

### Plugin config (`plugins.entries.claudash.config`)

| Key                 | Default                                                       | Meaning                                                                                                                                                                                                                                                                                                                                                                                                                                |
| ------------------- | ------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ingestUrl`         | `$CLAUDASH_RELAY_INGEST`, else `http://127.0.0.1:7702/ingest` | Where to post                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `inboxUrl`          | `ingestUrl` with `/inbox`                                     | Where to register the nudge inbox                                                                                                                                                                                                                                                                                                                                                                                                      |
| `inboxPort`         | `18769`                                                       | Loopback port of the nudge inbox; a random one if it is taken (after a few retries), `0` = always random. The default is for **the real gateway only**: any other gateway (a test one, another state dir, hence another token) must set its own `inboxPort`, or it takes 18769 while the real one is down and the daemon's addresses for the real runs answer 403 (3 strikes and the daemon forgets them). `test/stack.sh` uses 18779. |
| `claudashBin`       | `$CLAUDASH_BIN`, else `claudash`                              | For `relay project`                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `sessionUrlBase`    | none                                                          | Origin of the Control UI; with it each run gets a `session_url` (`buildControlUiSessionPath`). claudash links https only. Also turns on "Open in OpenClaw" (below)                                                                                                                                                                                                                                                                     |
| `controlUiBasePath` | `gateway.controlUi.basePath`                                  | Control UI base path                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `surface`           | `openclaw`                                                    | Badge for interactive sessions (subagents: `subagent`)                                                                                                                                                                                                                                                                                                                                                                                 |
| `goalGate`          | `true`                                                        | Hold the first exec/edit/write/apply_patch of a session once until a goal is set                                                                                                                                                                                                                                                                                                                                                       |
| `approvalStreams`   | `["enclave-exec"]`                                            | Agent-event streams of plugins that raise approvals (below)                                                                                                                                                                                                                                                                                                                                                                            |

`CLAUDASH_OPENCLAW_DEBUG=1` in the gateway's environment logs every
approval-related agent event the plugin sees: the first thing to check after
an OpenClaw upgrade.

## What it reports, and from which hook

| claudash                           | OpenClaw                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| ---------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| run created                        | the first prompt (`before_prompt_build`, or any later hook for a key not seen since a gateway restart), not `session_start`: a chat nobody has typed into isn't shown                                                                                                                                                                                                                                                                                                                                                             |
| title from the first prompt        | `before_prompt_build`; a cron job that prompts inside a chat titles it `cron: <job name>`. The plugin keeps the keys of titled sessions in `<state dir>/claudash/titled.json`, so a session it first sees mid-life (after a gateway restart) is named by its next prompt, while one that has a title (first prompt, subagent label, `claudash relay describe --title`) is never renamed. Without a state dir, only a prompt with no assistant message in the history names a session                                              |
| not reported                       | cron sessions, both runs (`cron:<job>:run:<id>`) and trigger checks (`cron:<job>:trigger`): OpenClaw reports their failures itself. A job they start with `claudash relay run`, and a subagent, is its own top-level run. OpenClaw's housekeeping sessions: `internal-session-effects:…`, `dreaming-narrative-…`, the active-memory recall before each reply (`<key>:active-memory:<hex>`), GitHub publication (`dashboard:github-…`)                                                                                             |
| running, `turn_ended:false`, model | `before_prompt_build` (once per OpenClaw run id)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| tool call event                    | `before_tool_call`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| needs input / back to running      | agent events: `lifecycle` `waiting-approval`/`approval-resolved` and `approval`/`execution` (OpenClaw's own exec approvals); for plugin approvals, the asking plugin's stream (below)                                                                                                                                                                                                                                                                                                                                             |
| idle, error, `turn_ended:true`     | `agent_end`; a provider failure is an assistant message with `stopReason: "error"`, not `success: false`                                                                                                                                                                                                                                                                                                                                                                                                                          |
| "stopped by you"                   | `run_stopped` (before or after `agent_end`), and only that: an abort without it reads "aborted" (a main session), or ends as `error` (the error says timeout); a subagent's timeout is left to `subagent_ended`                                                                                                                                                                                                                                                                                                                   |
| done                               | `session_end` with reason `deleted`; one-shot subagents at the end of their turn; `subagent_ended`                                                                                                                                                                                                                                                                                                                                                                                                                                |
| model / effort changes             | `model_call_started`, `llm_output.reasoningEffort`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| subagents                          | `subagent_spawned`: the child is a run owned by the parent session                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `CLAUDASH_OWNER` per exec          | `resolve_exec_env`: `CLAUDASH_OWNER=<run>` and `""` for `CLAUDE_CODE_SESSION_ID`, `PI_SESSION_ID`, `CLAUDECODE` (claudash treats `""` as unset)                                                                                                                                                                                                                                                                                                                                                                                   |
| archived                           | the internal hook `session:patch` (`api.registerHook`) when you archive a chat; also at the gateway's start and every 10 min, for OpenClaw's 7-day auto-archive. The plugin archives the runs of sessions with an `archivedAt` with `claudash relay dismiss --archive`. One way, once per archive (`<state dir>/claudash/archived.json`): restoring a chat doesn't restore its run, but its next prompt does, and a run you unarchive on the dashboard stays. Archives made while the gateway or dashboard was down are caught up |
| goal                               | the agent runs `claudash relay describe`; the plugin sees it in `before_tool_call`, and keeps the keys of sessions with a goal in `<state dir>/claudash/goals.json`, so a reload or restart doesn't make the gate ask them again                                                                                                                                                                                                                                                                                                  |

The goal gate in `before_tool_call` only ever blocks (`{block, blockReason}`);
it never returns `params`, since rewriting exec belongs to enclave-exec. It
sees the model's own command even when enclave-exec rewrites it: OpenClaw
gives each handler its own copy of the event.

The prompt line is the same every turn, by necessity: OpenClaw keeps a
session's plugin system context from its first turn (a changed text never
reaches the model), and `appendContext` would be saved into each user
message. So it always asks for a goal, and the gate enforces it once.

### "Open in OpenClaw"

In a browser on a Mac, the dashboard's button opens the session in the
OpenClaw Mac app. The app has no link to a session (openclaw/openclaw#204020),
only `openclaw://dashboard`, which brings it to the front. So the button also
POSTs to `/claudash/open` on the gateway (`src/open.ts`; the URL is signed per
session), and `dist/control-ui/index.js` (hand-written; OpenClaw only serves UI code from `dist/`), running in the app's Control UI, opens the
session. It does nothing in browser tabs. A closed app has 60 s to start and
take the request. Needs `sessionUrlBase`, its host on the dashboard's link
allowlist, and the app's web view (not its native chat windows). Once OpenClaw
has a session link, `app_url` can be that and the rest can go.

### Plugin approvals

An approval raised by a plugin (`requireApproval` from `before_tool_call`,
as enclave-exec does for ssh/sudo) reaches no agent-event stream on its own,
so this plugin can't see it. The plugin that asks should publish it on its
own stream (non-bundled plugins may emit only on streams named after their
id):

```ts
api.agent.events.emitAgentEvent({
  runId,
  sessionKey,
  stream: "enclave-exec",
  data: { phase: "approval-requested", toolCallId, command },
});
// and from requireApproval.onResolution(decision):
api.agent.events.emitAgentEvent({
  runId,
  sessionKey,
  stream: "enclave-exec",
  data: { phase: "approval-resolved", toolCallId, decision },
});
```

`test/approval-helper/` does exactly this. List the stream in
`approvalStreams` if it isn't `enclave-exec`.

## Nudges

The plugin listens on `127.0.0.1` (port `inboxPort`, default 18769, a random
one if that is taken; opened at `gateway_start`, not before: until then no listener and no registrations) with a bearer token kept in
`<gateway state dir>/claudash/inbox-token`, and registers each run with the daemon:
`POST /inbox {run, adapter: "http-inbox", address: {url: "http://127.0.0.1:<port>/nudge/<urlencoded sessionKey>", token}}`,
again after every turn (the daemon drops an inbox after 3 failed deliveries), and
`address: null` when the run is done (deleted sessions, ended
subagents). One run's calls go out in order. A nudge (`{"text": "..."}`)
steers a running turn (`steerActiveRun`) or, when the session is idle, starts
one (`enqueueSessionEvent`; just after a gateway start it retries while the agent
database is still preparing). The whole answer has one deadline taken on arrival
(4 s, inside the daemon's 5 s): a hung `steerActiveRun` is given 2 s, then the
session event takes over. Answers: 204
delivered, 400 bad body, 403 bad token, 404 unknown session, 503 not delivered.

A run that has finished (deleted, ended, one-shot done) stays finished: a late
`agent_end`, `session_end`, approval event or exec env doesn't bring it back;
only a prompt, a tool call or `session_start` does. A `deleted` session the
adapter holds no state for (after a restart) only has its inbox unregistered:
its run's last state may already be done or an error. While the gateway stops,
registrations are held back, but unregisters for finished runs still go out
(best effort: the process may exit first).

**Gateway restarts.** Port and token stay the same and `gateway_stop` does not
unregister anything, so the address the daemon holds keeps working once the
gateway is back (the daemon re-registering the same address changes nothing,
`since` included: `nudge::register`). A nudge for a session the restarted
gateway hasn't seen yet is delivered too (the key names the agent). Nudges
that arrive while the gateway is loading (about 15 s here) are refused; after 3
in a row the daemon forgets the inbox, and the session registers it again with
its next turn. Idle sessions are dropped from memory after 6 h (a sweep every
10 min) and come back with their next hook.

## Testing

```bash
npm install --prefix adapters/openclaw         # once: types for the editor and the typecheck
npm run --prefix adapters/openclaw typecheck
bun test adapters/openclaw/test/unit.test.ts
```

The live test runs a throwaway gateway (port 18703, state in
`~/.openclaw-w3`, never `~/.openclaw`) with a scripted mock model (no real
model is called) and a fake relay daemon that records NDJSON:

```bash
claudash relay run --service --title "openclaw adapter live gateway" --goal "..." -- bash adapters/openclaw/test/stack.sh
claudash relay run --title "openclaw adapter live scenarios" --goal "..." -- bash adapters/openclaw/test/live.sh
```

`live.sh` prints the NDJSON of each scenario: session start and prompt, the
goal gate, a tool call with the session's env, a failing turn, a plugin
approval and an exec approval (turns sent with `chat.send`, approved by
`test/approval-client.mjs` after 5 s), a cron run, nudges to an idle and a
running session, a stopped turn, a deleted session, a memory flush (an
internal session), a compaction and a sub-agent that times out.
`test/live-restart.sh` kills the gateway, starts it again and nudges the old
inbox address (run it detached: `nohup bash live-restart.sh > out 2>&1 < /dev/null &`).
`test/drive.sh` runs single steps. Plugin approvals need an approval-capable client connected:
CLI turns (`openclaw agent`) have none and fail them at once.

## Not done

- Adopting jobs on a fork: OpenClaw's session hooks name no previous session
  key, so there's nothing to adopt from.
- Questions to the user other than approvals (no hook for them yet).
- Background-call tracking ("waiting" while the agent waits on a job), todo
  progress, goal age reminders: Claude Code only.
- Subagent live coverage is one case (a spawn that times out); the other
  subagent paths are unit-tested only.
