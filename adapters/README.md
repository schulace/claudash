# Connecting another coding agent

claudash's server, web UI and MCP server know nothing about any particular
agent. An agent shows up as an *agent session* when its runs carry a few
attrs, and its states come from whatever events the agent offers (hooks,
a notify program, a log). Claude Code is the reference integration; this
page is what a second one (OpenAI Codex, Gemini CLI, Aider, your own) needs.

## Where things live

| Path | What |
|---|---|
| `core/` | Agent-neutral: `crates/claudash-proto` (the wire protocol; `api::attrs` lists the attrs below), `crates/claudash-server`, `crates/claudash-mcp`, `crates/claudash-relay`, the `crates/claudash` binary, and `web/`. Nothing in `core/` names an agent. |
| `core/crates/claudash-relay/src/agents/mod.rs` | What adapters share: the `Adapter` trait, per-session state files, quick delivery from a short-lived hook process (`deliver_quick`), goal reminders, first-prompt titles. |
| `adapters/claude-code/` | The reference adapter, a crate (`claudash-claude-code`): hook payloads → messages (`hook.rs`, `events.rs`), subagents, session links, Claude app archive sync, `install-hooks`, its tests, and `plugin/` (hooks, skill, MCP config). [Its README](claude-code/README.md) is the Claude Code setup guide. |

A new adapter is a crate in `adapters/<agent>/` (the workspace picks up
`adapters/*`) that depends on `claudash-relay`, plus:

1. an `impl claudash_relay::agents::Adapter`: how to find the session a
   shell runs in from its environment, and optionally background launches,
   app titles, what to do after `relay describe`, and `name` + `deliver`
   to receive nudges about the session's jobs (its hooks then register the
   session's inbox with `claudash_relay::nudge::register`; see
   `claude-code/src/inbox.rs`);
2. a `clap::Subcommand` enum of its relay commands (e.g. `claudash relay
   codex-notify`) and an `execute` for them;
3. two lines in `core/crates/claudash/src/main.rs`: the adapter in
   `ADAPTERS`, and its commands flattened into `RelayCmd`.

`adapters/claude-code/src/lib.rs` shows all three. You don't have to write
Rust to start: anything that can POST JSON lines works (see the end).

## What an adapter sends

One run per session, named `<source>/<session id>` (e.g. `codex/0199…`).
Subagents, if the agent has them, are runs owned by the session
(`owner: "<source>/<session id>"`). Messages are the protocol's JSON lines
(`crates/claudash-proto/src/ingest.rs`):

```json
{"kind":"run","run":"codex/s1","level":"info","title":"Fix the login bug",
 "attrs":{"agent":"gpt-6-codex","effort":"high","cwd":"/home/me/app",
          "session_url":"https://chatgpt.com/codex/tasks/task_abc",
          "resume":"codex resume s1"}}
{"kind":"state","run":"codex/s1","level":"info","state":"running"}
{"kind":"event","run":"codex/s1","level":"info","name":"tool_use","msg":"shell: cargo test","attrs":{"tool":"shell"}}
{"kind":"run","run":"codex/s1","level":"info","attrs":{"turn_ended":true}}
{"kind":"state","run":"codex/s1","level":"info","state":"idle"}
```

### Attrs

| Attr | Meaning |
|---|---|
| `agent` | **Required.** `true`, or the agent's name for itself, usually its model (`gpt-6-codex`, `claude-opus-5-5`). This is what makes a run an agent session. The UI shows the name. |
| `effort` | Optional: reasoning effort (`low` … `max`), shown next to the name. |
| `turn_ended` | `true` once a turn has ended, `false` when a session starts or resumes. An idle agent only "needs you" after a turn ended; one that was just opened waits quietly. |
| `session_url` | Where the session opens in a browser. The UI links it directly only on an allowed host (below). |
| `session_title` | The session's title in the agent's own app, to find it there. |
| `resume` | A shell command that resumes the session (shown with a copy button when there's no link). |
| `goal` | One sentence: what the session is working towards. |
| `cwd`, `project`, `project_name`, `project_root`, `project_loc` | The working directory and its project (git repo). An adapter in the relay gets the project attrs from `cwd` (`project.rs`). A script sending messages itself sets them: `claudash relay project <dir>` prints them. |

Optional, for the run page and rows:

| Attr | Meaning |
|---|---|
| `surface` | Where the session runs, as a short badge label: `cloud`, `remote control`, `desktop`, `cli`, … |
| `app_url` | A deep link into the agent's desktop app (e.g. `claude://code/continue?session=…`). Shown only in a browser on the session's machine, and only if its scheme is in `[links] app_schemes` (default `["claude", "openclaw"]`). |
| `app_name`, `app_platform`, `app_open_url` | For an app that shows sessions of another machine and has no deep link to one. "Open in <`app_name`>" replaces the `session_url` link in browsers on `app_platform` (only `mac`): it follows `app_url` and POSTs to `app_open_url` (https, on an allowed host), which has the app show the session. |
| `link_hint` | How to get a `session_url` when there's none, in one sentence (Claude Code: "Turn on Remote Control for this session to get a link."). |

### States

| The agent… | Report |
|---|---|
| gets a prompt, calls a tool, gets a tool result | `running` |
| waits on a permission prompt or a question | `needs_input` (level `warn`, `reason` = what it asks) |
| ends its turn | `turn_ended: true`, then `idle` |
| starts or resumes, not yet given anything | `turn_ended: false`, then `idle` |
| the turn fails | `error` (level `error`, `reason`) |
| the session ends | `done` |

After "needs input", report `running` again as soon as you know the answer
came. Otherwise it stays "needs input" until the next event. Agent sessions
send no heartbeats. Report `running` with `expect` around 30 minutes, so a
long turn doesn't go `lost`. The README's "Run status" section has the full
transition table.

### Jobs the agent starts

The agent should run long commands through `claudash relay run …` with
`CLAUDASH_OWNER=<source>/<session id>` in their environment. They then nest
under the session, and an agent waiting on one shows as `waiting`, not
idle. The agent can describe its own session:

```bash
claudash relay describe --run codex/s1 --title "Fix login" --goal "…" --agent gpt-6-codex --effort high
```

Without `--run`, `describe` falls back to `$CLAUDASH_OWNER`.

A session that takes over another one's jobs (a fork, a handoff) runs
`claudash relay adopt <source>/<old session id>`: the old session's open
runs move under it, and runs that name the old session later go there too.

## Session links

`[links] allowed_hosts` in `claudash.toml` lists the hosts whose
`session_url` opens directly. The default is the major AI providers'
chat and agent apps (`claude.ai`, `chatgpt.com`, `gemini.google.com`,
`github.com`, … see `DEFAULT_LINK_HOSTS` in `claudash-proto`). For any
other host the UI asks first and offers "Allow <host> and open". Hosts
added that way are kept on the server and listed (and removable) in
Settings. Links must be `https://` with no user info; anything else isn't
linked at all.

## MCP

The MCP server (`/mcp`, streamable HTTP, `Authorization: Bearer
<[[agent]] token>`) works with any MCP client. Its tools answer "what needs
me", "how far along is X" and the like, for every agent.

## Nudges without a crate: the generic `http-inbox`

A harness whose plugin can listen on loopback HTTP takes nudges with no
Rust of its own: the core adapter `http-inbox`
(`core/crates/claudash-relay/src/agents/http_inbox.rs`) delivers them.
The plugin listens on `127.0.0.1` with a random port and a random bearer
token, and registers each session's inbox with the relay daemon:

```json
POST http://127.0.0.1:7702/inbox
{"run": "<source>/<session id>", "adapter": "http-inbox",
 "address": {"url": "http://127.0.0.1:<port>/<any path>", "token": "<token>"}}
```

- A nudge is `POST <url>` with `Authorization: Bearer <token>` and
  `{"text": "[claudash, automated] …"}`. The path goes out as registered
  (percent-escapes kept), so a per-session url such as
  `/nudge/<urlencoded session key>` works. Answer any 2xx (e.g. 204) once
  the text is in front of the agent.
- Only loopback `http://` urls are taken (`127.x.x.x`, `[::1]`,
  `localhost`); anything else fails delivery. The daemon's `/inbox` takes
  only requests whose `Host` is a loopback name (no DNS rebinding).
- Three failed deliveries in a row and the daemon forgets the inbox, so
  register again after each turn (cheap when unchanged). `"address": null`
  forgets it when the session ends.
- It finds no session from the environment: the harness nests its jobs by
  exporting `CLAUDASH_OWNER=<source>/<session id>` to its shells, and must
  unset other agents' session variables (`CLAUDE_CODE_SESSION_ID`,
  `PI_SESSION_ID`, `CLAUDECODE`), which `relay describe` would prefer.

pi's adapter delivers through the same code under its own name (`"pi"`).

## Without writing Rust

Any program that can POST JSON lines can report:

- to the relay daemon on the same machine: `POST http://127.0.0.1:7702/ingest`,
  no token. It spools to disk while the server is down.
- or straight to the server: `POST <server>/api/v1/ingest` with
  `Authorization: Bearer <[[ingest]] token>`.

For example, a script hooked to the agent's "turn complete" event:

```bash
printf '%s\n' \
  '{"kind":"run","run":"codex/'"$SID"'","level":"info","attrs":{"agent":true,"turn_ended":true}}' \
  '{"kind":"state","run":"codex/'"$SID"'","level":"info","state":"idle"}' |
  curl -s --data-binary @- http://127.0.0.1:7702/ingest
```

Move it into `agents/<agent>/` once it works. There it gets the shared
state files and fast delivery.

## OpenClaw: an adapter without a crate

`adapters/openclaw/` is a TypeScript plugin that runs inside the OpenClaw
gateway, which hosts every session in one process. It has no Rust crate:

- it reports through the relay daemon's ingest (`POST 127.0.0.1:7702/ingest`),
  one run per session key (`openclaw/<agentId>/<rest of key>`);
- it gives each exec call its own session's `CLAUDASH_OWNER` through
  OpenClaw's `resolve_exec_env` hook, not through `process.env`, and blanks
  `CLAUDE_CODE_SESSION_ID`, `PI_SESSION_ID` and `CLAUDECODE`, so no
  `session_from_env` is needed;
- it takes nudges through the daemon's generic `http-inbox` adapter: it
  registers `{run, adapter: "http-inbox", address: {url, token}}` and serves
  `POST /nudge/<urlencoded session key>` on 127.0.0.1.

That is the pattern for any harness that can run code in-process and post
JSON. [Its README](openclaw/README.md) has the setup, the hook mapping and
the live test.
