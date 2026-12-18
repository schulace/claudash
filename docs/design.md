# claudash — design

A self-hosted dashboard for coding agents and the programs they spawn. Agents
and processes push small messages (stats, state changes, logs) through a
relay. claudash stores them, graphs every metric over time, tracks each run's
state and its owner, hands out locks on shared resources such as the GPU,
and shows what needs a human: an agent waiting for input or done with
its turn, a run that went silent or failed.

Status: draft v0.3, 2026-11-23.
**Wire types: `core/crates/claudash-proto` is the source of truth.** This document
summarizes them and must follow the code.

---

## 1. Goals and non-goals

**Goals**

- One binary, one Docker image, runnable anywhere. No OS-specific APIs. The
  same binary runs natively on Windows, macOS and Linux.
- **Scripts don't need JSON.** The relay reads logfmt (`step=3 loss=0.2`),
  plain text, progress bars or JSON from files, pipes and wrapped processes.
- **Strictly typed wire**, defined in Rust: timestamps and durations are
  never ambiguous numbers, every message has a level and an owner.
- **The person at the dashboard has the final say** on what a field means:
  ingest rules (server-side, applied to new data) and views (client-side,
  applied to everything shown), with sensible defaults.
- Runs and state come first: running, idle, needs_input, error, done, plus
  `silent` and `lost` worked out by the server.
- Charts over time, step, message count or any other field; progress bars
  with ETAs computed in the browser; comparing runs.
- **Indexed queries** over runs: by owner or subtree, source, status, time
  and any attr path.
- **Locks and leases** on named resources (`gpu0`), so agents can get
  exclusive access for benchmarks.
- **One API, two transports**: the same typed requests over HTTP and
  WebSocket, with live updates on WebSocket.
- SQLite storage using only features Postgres also has, so a Postgres
  backend is possible later.
- OTLP as an optional input (milestone M5).

**Non-goals (v1)**

- Controlling agents (answering prompts). Room is left for it (§14).
- Re-interpreting data already stored at the server (a "migrate" feature
  may come later; views cover display).
- Multiple users, RBAC, SSO. Clustering and high availability.
- General-purpose observability (high-cardinality labels, tracing, PromQL).

---

## 2. Concepts

| Term                 | Meaning                                                                                                                                                                                                                                      |
| -------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **source**           | A stable name for a kind of producer: `claude-code`, `train-seg`.                                                                                                                                                                            |
| **run**              | One instance of a source, identified by `source/run`: an agent session, a training run, a process invocation. Has a status, schemaless `attrs`, an optional **owner** (the run that launched it), timestamps, and a **message counter `n`**. |
| **record**           | A bag of raw fields from one line the relay read. Interpreted by ingest rules, then discarded.                                                                                                                                               |
| **series**           | One metric in one run: `(run, name)`. Points are `(ts, n, step?, value)`. All points from one message share `n`, which lets views plot any series against any other.                                                                         |
| **event**            | A timestamped JSON document on a run: a log line, a tool call, a state change.                                                                                                                                                               |
| **ingest rule**      | Server-side, per source and field: how incoming fields are stored. Applies to new data only.                                                                                                                                                 |
| **view**             | Client-side, per source or run: how stored series are displayed (time formats, x-axis, units, progress bars). Applies to all data.                                                                                                           |
| **resource / lease** | A named lockable thing (`gpu0`) and one run's hold on it or place in its queue. Scoped to one machine by default; `--lock-global` uses the global scope, a separate lock shared by all machines.                                             |

**Attrs attach to runs and events, not to series.** No per-point labels,
so no cardinality blow-up.

---

## 3. Ingest messages

Types: [`claudash-proto/src/ingest.rs`](../core/crates/claudash-proto/src/ingest.rs).
Encoding is JSON. RON was considered for its types, but it has no date or
duration type either and almost nothing outside Rust can write it.

- **Timestamps are RFC 3339 strings with an offset** (`"2026-11-23T10:00:00.123Z"`).
  Numbers and strings without an offset are rejected. Raw unix numbers can
  still arrive as _record fields_ (§5), where an ingest rule says how to read
  them.
- **Durations are strings with units** (`"30s"`, `"1h 30m"`).
- Unknown fields and unknown `kind`s are rejected. NaN and infinities are
  the strings `"NaN"`, `"Inf"`, `"-Inf"`.

### 3.1 Message

```jsonc
{
  "kind": "record", // record | metric | state | event | heartbeat | run
  "run": "train-seg/seg-2026-11-23a", // "source/run"
  "level": "info", // required: trace | debug | info | warn | error
  "owner": "claude-code/8c1e…", // the run that launched this producer; missing = a person
  "ts": "2026-11-23T10:00:00.123Z", // optional; missing = time received
  "seq": 1042, // optional; set by the relay, used to drop duplicates
  // ...fields for the kind
}
```

Sent as `Command::Ingest(Batch)` through the API (§4), where a `Batch` is
`{"v":1, "origin":{relay, host, pid, version}, "messages":[…]}`, or as NDJSON
to `POST /api/v1/ingest`, which only decodes into the same command.

### 3.2 Kinds

| kind        | fields                                                                                                | for                                                                       |
| ----------- | ----------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------- |
| `record`    | `stream?` (stdout, stderr, file, cli, …), `msg?`, `fields: {name: number \| bool \| string \| "NaN"}` | what the relay sends for lines it reads; interpreted by ingest rules (§5) |
| `metric`    | `step?`, `values: {name: number \| bool \| "NaN"}`                                                    | producers that want exact control                                         |
| `state`     | `state: running \| idle \| needs_input \| error \| done`, `reason?`                                   | lifecycle                                                                 |
| `event`     | `name?`, `msg?`, `attrs?`                                                                             | structured events (tool calls, …)                                         |
| `heartbeat` | `expect?: duration`, `alive?: bool`                                                                   | liveness                                                                  |
| `run`       | `title?`, `attrs?` (JSON Merge Patch), `expect?`, `silent_after?`                                     | metadata                                                                  |

There is no progress kind: progress bars are views over ordinary series (§7).

### 3.3 Level

Every message has a level. The relay always sets one:

| Input                                                             | Level                                                                    |
| ----------------------------------------------------------------- | ------------------------------------------------------------------------ |
| plain text, stdout, no prefix                                     | `trace`                                                                  |
| plain text, stderr, no prefix                                     | `info` (Python logging, warnings and progress bars all use stderr)       |
| text with a level prefix (`ERROR …`, `[warn] …`, any case)        | the prefix                                                               |
| structured line (logfmt or JSON) with a `level` field             | that field; aliases `warning`, `err`, `critical`, `fatal` are normalized |
| structured line without `level`                                   | `info`                                                                   |
| relay lifecycle: heartbeat / state / `needs_input`, `error` state | `trace` / `info` / `warn`, `error`                                       |

These defaults can be set per input in the relay config, and an ingest rule
can make any field the level (`FieldUse::Level`).

### 3.4 Owner

Every message carries `owner`. **The relay decides it once, when it starts**
and stamps it on everything it sends. In priority order:

1. `--owner source/run`;
2. the `CLAUDASH_OWNER` environment variable, inherited;
3. `owner` in the relay config, or for a watched path, in that path's config;
4. otherwise none.

`claudash relay run` exports `CLAUDASH_OWNER=<its own run>` to the process it wraps,
so chains nest: agent → script → subprocess. For Claude Code, the
`SessionStart` hook appends `export CLAUDASH_OWNER=claude-code/<session_id>` to
`$CLAUDE_ENV_FILE`, which should reach every Bash command the agent runs
(to verify, §15).

The **first owner seen for a run becomes its parent**. A later, different
owner is recorded as an event and the parent stays.

### 3.5 Message counter `n` and step

Each run counts its `record` and `metric` messages: `n = 0, 1, 2, …` in the
order the server receives them. Every point stores `n`; all points from one
message share it. `step` is stored only if a message provides one (an
explicit `step`, or a field with an ingest rule `step`). Views choose the
x-axis: time, `n`, step (falling back to `n`), or any series (§7).
Messages dropped before reaching the server (relay queue full) leave no gap
in `n`; the relay reports drops as an event.

### 3.6 Delivery

At-least-once. The relay numbers messages per relay instance (`seq`) and
sends batches in order. The server keeps a high-water mark per
`origin.relay` and drops anything at or below it.

Hooks can't use `seq`: they are many short processes, sending in no fixed
order. Their quick direct send gives up after 25 ms and queues the messages,
but the server may already have taken them, so the queued copy arrives a
second time with the next hook. So every relay message carries an `id`
(random, 16 hex digits) that stays the same through the queue. The server
remembers ids for 10 minutes (at most 100 000, in memory) and counts a
repeat as a duplicate.

---

## 4. API: one request type, two transports

Types: [`claudash-proto/src/api.rs`](../core/crates/claudash-proto/src/api.rs) and
[`ws.rs`](../core/crates/claudash-proto/src/ws.rs).

```rust
enum Request { Query(Query), Command(Command) }
```

- **`Query`** (read): `runs`, `run`, `series`, `events`,
  `resources`, `lease`, `fields`, `ingest_rules`, `views`, `server`,
  `settings`, and more (see `api.rs`).
- **`Command`** (write): `ingest`, `acquire`, `renew`,
  `release`, `put_ingest_rules`, `put_view`, `delete_view`,
  `create_attr_index`, `drop_attr_index`, `delete_run`, `put_settings`, and
  more (see `api.rs`).
- Answers are a `Response`: `{"ok": Reply}` or `{"error": {code, message}}`.

**Each query is implemented exactly once** on the server, as two functions:
`run(query) -> Reply`, and `watch(query) -> stream of Update`, which starts
from the same point in the data as the `run` result, so nothing is missed in
between. The transports have no data logic:

| Transport                      | Use                                                                                                                                                                       |
| ------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `POST /api/v1/rpc`             | body `Request`, answer `Response`. Curl-friendly.                                                                                                                         |
| `GET /api/v1/ws`               | frames per `ws.rs`: `call` (a `Request` → `reply`), `watch` (a `Query` → `reply`, then `update`s), `cancel` (→ `ended`), `ping`.                                          |
| `POST /api/v1/ingest`          | NDJSON of messages, decoded into `Command::Ingest`.                                                                                                                       |
| `GET /api/health`              | `{app, version, instance_id, data_dir}`. No auth; for Docker, the single-instance check and the relay. `data_dir` only for direct loopback callers (not through a proxy). |
| `POST /v1/metrics`, `/v1/logs` | OTLP/HTTP (M5), decoded into `Command::Ingest`.                                                                                                                           |

```text
→ {"op":"watch","id":1,"query":{"q":"runs","descendants_of":"claude-code/8c1e","active":true}}
← {"type":"reply","id":1,"response":{"ok":{"reply":"runs","runs":[…]}}}
← {"type":"update","id":1,"update":{"update":"run", …}}
```

- **TypeScript types are generated from `claudash-proto` with ts-rs** (M1), so
  the React app uses exactly the same shapes, with no handwritten client
  types.
- Slow WebSocket clients: each connection has a bounded queue. When it
  fills, the server sends `update: resync` for the affected watch, and the
  client watches again to get a fresh first reply.
- Ping every 20 s. Browser auth uses the session cookie; other clients send
  `Authorization`. Tokens never go in URLs.
- Chart data comes in columns (`SeriesData::Raw` / `Buckets`), with times as
  integer microseconds in fields named `*_us`. Integers for bulk data, but
  the field name always states the unit.

Why our own enums and not jsonrpsee or GraphQL: one exhaustively matched
`Request` type, TS generated for everything from one place, no framework
error and batching conventions, and the reply-then-updates pattern isn't
built into GraphQL. jsonrpsee was the runner-up.

---

## 5. Field interpretation

### 5.1 Ingest rules (server-side, new data only)

Types: [`claudash-proto/src/rules.rs`](../core/crates/claudash-proto/src/rules.rs) (`IngestRules`).
One document per source maps field names to a use:

| use                         | effect                                                                                                               |
| --------------------------- | -------------------------------------------------------------------------------------------------------------------- |
| `default`                   | numbers and bools → metric; strings → attr; a `ts`/`time`/`timestamp` string that parses as RFC 3339 → the timestamp |
| `metric`                    | numeric series (numeric strings accepted; other strings dropped and counted)                                         |
| `attr`                      | latest value merged into run attrs; changes recorded as `attr_changed` events                                        |
| `timestamp {unit}`          | the message time: `rfc3339`, `unix_s`, `unix_ms`, `unix_us`, `unix_ns`                                               |
| `step`                      | the message step                                                                                                     |
| `level`, `message`, `state` | the message's level, text, or reported state                                                                         |
| `ignore`                    | dropped                                                                                                              |

Plus an optional `rename` to a metric name. Field names are cleaned into
metric names by default: `/` → `.`, other invalid characters → `_`.

A rule applies from the moment it's saved. Stored data stays as it was.

### 5.2 Field catalog and suggestions

The server tracks every field of every source (`Query::Fields`): kinds
seen with counts, first and last seen, a few sample values, the rule in
effect, and a **suggestion**. Example: a numeric `time` field whose values
are close to the current unix time in seconds is suggested as
`timestamp unix_s`. Suggestions are never applied automatically. The UI
shows new or unruled fields with "store as …" and "display as …" controls,
and shows defaults as guesses.

### 5.3 Views (client-side, all data)

`View` documents per source (or per run, overriding its source) are stored
on the server so they follow you between devices, but they are applied in
the browser and change nothing stored:

- **display** per series: number, timestamp (with unit), duration (with
  unit), bytes, percent; plus unit label, scale, label, hidden, log scale;
- **x-axis**: time, `n`, step, or any series, matched up by `n`;
- **progress bars** (§7);
- the **pinned** series for the overview sparkline.

So "this integer field that keeps arriving is a timestamp" works on old data
right away (a view), and an ingest rule can also make it the real message
time from now on.

**What's lost:** a field stored as an attr string can't later be charted as
a number, and server-side buckets don't know that a number was really a
time. Accepted for v1.

---

## 6. Relay

`claudash relay …`. Producers write a line; the relay handles parsing, level,
owner, batching, retries and the on-disk queue.

### 6.1 Modes

| Command                                                                                | What it does                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| -------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `claudash relay daemon`                                                                | One per machine (own lock). Watches configured paths, listens on UDP `127.0.0.1:7701` and HTTP `127.0.0.1:7702`, drains queued hook messages, sends everything to the server.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `claudash relay run [--source S] [--run R] [--owner O] [--expect 30s] -- <cmd…>`       | Wraps a process: sends `run` (command line, cwd, host, git commit if present), `state: running`, heartbeats with `alive`; on exit `done` or `error` with the exit code and the last ~50 lines of stderr. Reads stdout and stderr through loose parsing (§6.5) while passing them through to the terminal unchanged. Exports `CLAUDASH_OWNER=<this run>`, `CLAUDASH_RUN`, `CLAUDASH_RELAY` and a capture token `CLAUDASH_CAPTURE` to the child. **Nesting works without the job knowing:** a `relay run` started under another one becomes its child run and puts an invisible mark at the start of every line of its command's output (`ESC ]7700;claudash:<token>:line BEL`). The outer relay strips the marks and passes marked lines through without parsing them, so each line is recorded once, on the innermost run. Marks are per line, not a begin/end pair around the whole output, so filters (` | grep`, a buffering `tr`) and the job's own lines written in between can't leave the outer relay skipping everything after a lost `end`. A step given the job's own run name reports as `<job>/step` instead (with a warning), so its exit can't end the job. Works with or without a daemon. |
| `claudash relay watch <path…>`                                                         | Watch files in the foreground, without a daemon.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `claudash relay send [--run S/R] key=value… [words…]`                                  | One record from a shell, in logfmt: `claudash relay send step=10 loss=0.3 msg="saved ckpt"`. Bare words become the message. Picks up `CLAUDASH_OWNER`, and `CLAUDASH_RUN` as the default run.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `claudash relay lock <resource> [--exclusive] [--timeout 30m] [--fail-open] -- <cmd…>` | Acquire a lease, run the command, release (§8).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `claudash relay acquire` / `release`                                                   | The same, as separate steps, for agents.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `claudash relay hook <EventName>`                                                      | Claude Code hook entry point (§6.4). Returns in under 50 ms and never fails the hook.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `claudash relay install-hooks [--project DIR \| --user]`                               | Adds the hook entries to `settings.json`, showing a diff first.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |

### 6.2 File watching

The `notify` crate, plus a polling fallback for network filesystems and
Docker bind mounts. For each file it keeps a cursor (file identity plus a
hash of the first 256 bytes, a byte offset, and a partial-line buffer),
saved atomically after each accepted batch. Detects rotation and
truncation. Settings per path in §6.5.

### 6.3 Spool and shipping

An on-disk queue of append-only segments, flushed per batch. Sent in batches
of up to 1000 messages or 256 KB every 250 ms, with exponential backoff and
jitter up to 30 s. A segment is deleted when the server has accepted all of
it. The queue size is capped (default 512 MB); when full, the oldest
`record`/`metric` segments are dropped first and state messages are kept.
Drops are reported later. The relay reports its own stats as the run
`claudash-relay/<host>`.

### 6.4 Claude Code hooks

| Hook event                                                      | Messages                                                                                                                                                                                                                                                                                                                                                                                           |
| --------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `SessionStart`                                                  | `run` (source `claude-code`, run = `session_id`, attrs: `agent` = the model (else `true`), cwd, transcript path), `state: idle`; for a new session both are kept in the hook's state file and sent with its first prompt, so one nobody used never shows. Writes `CLAUDASH_OWNER` to `$CLAUDE_ENV_FILE`. The session's own owner is `CLAUDASH_OWNER` if Claude Code was started under another run. |
| `UserPromptSubmit`                                              | `state: running`                                                                                                                                                                                                                                                                                                                                                                                   |
| `PreToolUse` / `PostToolUse`                                    | `event` `tool_use` (tool name, a short input summary, duration); a record with `tools.calls`; `state: running`                                                                                                                                                                                                                                                                                     |
| **Task list updates** (`PostToolUse` for the todo or task tool) | record with `todo.total`, `todo.done`, `todo.in_progress`, and `todo.current` (the active item's text → attr). The default `claude-code` view turns this into a progress bar: "step 3 of 7: Write the migration" (§7)                                                                                                                                                                              |
| `PermissionRequest`, `Elicitation`                              | `state: needs_input`, reason = the tool or message, level `warn` (the permission `Notification` is only an event: it names no subagent and can arrive after the answer)                                                                                                                                                                                                                            |
| `Notification` (idle), `Stop`                                   | `state: idle`                                                                                                                                                                                                                                                                                                                                                                                      |
| `SubagentStart` / `SubagentStop`                                | a child run (owner = the session; no project of its own, so the session's), `running` → `done`                                                                                                                                                                                                                                                                                                     |
| `SessionEnd`                                                    | `state: done`                                                                                                                                                                                                                                                                                                                                                                                      |

**Links back to the session** (`api::attrs::CLAUDE_*`). On every hook the
relay reads an **allowlist** of environment variables and never anything
else (the environment also holds the user's email, account ids and
tokens):

- `CLAUDE_CODE_REMOTE_SESSION_ID` (cloud; `cse_` becomes `session_`) and
  `CLAUDE_CODE_BRIDGE_SESSION_ID` (Remote Control, only while connected)
  give `session_url = https://claude.ai/code/session_…`. Both are documented.
- `CLAUDE_CODE_ENTRYPOINT` is undocumented and read best-effort only for
  `claude_surface`.
- `session_title` from the SessionStart payload gives `session_title`.
- `resume = claude --resume <session_id>` is always set.
- Desktop sessions with Remote Control on don't get
  `CLAUDE_CODE_BRIDGE_SESSION_ID`. The CLI's live registry entry
  `~/.claude/sessions/$CLAUDE_PID.json` (undocumented, about 700 bytes, read on
  every hook in about 0.1 ms) has `bridgeSessionId` (`session_…`, `null` while
  disconnected). The relay reads only that field and `sessionId`, which must
  match the hook's session; if the pid's entry doesn't match it scans
  `sessions/*.json`, never the `*.key` files. The id must match
  `(session_|cse_)[A-Za-z0-9_]{1,64}`. It gives the same `session_url`, which
  opens from any device signed into the account.
- `CLAUDE_CODE_HOST_SESSION_ID` (undocumented, set by the desktop app:
  `local_…`) gives `claude_app_url = claude://code/continue?session=local_…`,
  the app's own deep link to the session. It opens only on the machine
  running the app. The app accepts `local_[A-Za-z0-9-]+`, and so does the relay.

A session with neither link (a plain CLI with Remote Control off) gets the
resume command in the UI.

**Archive follows the Claude app (one way).** The desktop app keeps its
Code sessions in `<data>/claude-code-sessions/<account>/<org>/`
(undocumented): `archived-sessions.idx` lists archived sessions by the
app's `local_…` id, and each `local_<id>.json` has `cliSessionId`. On every
hook the relay stats the index. When it changed, the relay reads it and,
for sessions not yet mirrored, their `cliSessionId` (only that field), and
sends `archive_run` for `claude-code/<cliSessionId>`: at most 5 per hook,
stopping at the first failure, and remembered in `<state>/app-archive.json`.
An ingest token may archive (never unarchive) runs in its scope for this.
Unarchiving in the app isn't mirrored, and a session that sends a state
again reopens and unarchives its run as usual. A run archived while still
open (idle or needing input) is unarchived when it reports `running` again
(a resumed session's next prompt), so the jobs it starts nest under it
instead of showing up as orphans. Archives made while no session
runs are picked up by the next hook of any session.

OpenClaw's adapter does the same, one way too, for chats archived there,
on its `session:patch` hook (`adapters/openclaw/src/archive-sync.ts`).

**Subagents.** Claude Code doesn't send SubagentStart/SubagentStop for an
agent spawned by another agent. The relay reads each agent's
`<session>/subagents/agent-<id>.meta.json` (undocumented) the first time it
sees the agent, using only `agentType`, `description`, `parentAgentId` and
`finished`. The parent agent becomes its owner and the description its title.
At every SubagentStop, Stop and SessionEnd, agents still open whose meta says
`finished` are marked `done`.

**Owner without `CLAUDASH_OWNER`.** A session started before the hooks were
installed never got `CLAUDASH_OWNER`, so the relay falls back to
`CLAUDE_CODE_SESSION_ID`: what runs in that session's shell is owned by it.
Jobs launched into a fresh terminal (for example `wt.exe new-tab`) inherit
neither, and their launcher has to carry `CLAUDASH_OWNER` and
`CLAUDE_CODE_SESSION_ID` through.

**Title and goal.** A desktop session's title is the Claude app's own title
for the chat: its generated one, or your rename in the app. The relay finds
the chat's `local_<id>.json` in the app's session store once
(`CLAUDE_CODE_HOST_SESSION_ID`), re-reads only its `title` when the file's
mtime changes, and sends it when it changes. Precedence: your rename on the
dashboard (`set_run_title`), then the app's title, then the agent's
`relay describe --title` (which `describe` drops when the app has a title),
then the first prompt. For sessions without the app (CLI, cloud), the agent
reports its own title.

Goals: the session's comes from `relay describe --goal`. Until the session
has run it (also sessions started before the hooks were installed, which
never got the SessionStart request), every UserPromptSubmit adds a one-line
reminder as `additionalContext`. After that, every UserPromptSubmit shows the
agent its current goal (kept in the hook's session state) with "if this
changes what you're working towards, update it". SessionStart does the same
on resume and after a compaction. A new message is when the task tends to
change, and seeing the stale sentence makes the mismatch plain. It costs
about 40 tokens per prompt. A subagent's goal is the first line of the
task it was given (its transcript's first record), and its title its
description, with no effort from the agent. Jobs take `relay run --title …
--goal …`. SessionStart prints `additionalContext` asking it to run
`claudash relay describe --title … --goal …` once it understands the
task, and again when the task changes. `describe` targets the session
from `$CLAUDE_CODE_SESSION_ID` and sets the run's title and `attrs.goal`.
Until the agent does, the session's first prompt (first line, 60 chars) is
its title, and `describe` marks the session so later prompts don't replace it.

Event names, the Notification `type` values, the todo or task tool's name
and input shape, and `CLAUDE_ENV_FILE` behaviour need checking against the
current Claude Code version when implementing.

### 6.5 Loose parsing

The relay **only parses structure and sets the level**. All decisions about
what a field means are ingest rules on the server (§5). Settings per input:

```toml
[[relay.watch]]
path     = "~/prog/personal/adfucker/runs/*/metrics.log"   # glob; new files are picked up
source   = "train-seg"
run      = "{parent_dir}"     # template: {stem} {file} {parent_dir} {date} {host}
format   = "auto"             # logfmt | json | pydict | colon | text | tqdm | auto
level    = { plain = "trace", structured = "info" }   # optional overrides
allow_override = false        # let lines set "source"/"run" themselves (one file, many runs)

[[relay.watch.extract]]       # optional, for text lines: named groups become fields
regex = 'Epoch (?P<epoch>\d+)/(?P<epoch_total>\d+)'
```

| format                                     | a line looks like                                                                                    | parsed into                                                                                                                                                                                                                                          |
| ------------------------------------------ | ---------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `logfmt` (**the format to write by hand**) | `step=10 loss=0.31 phase=warmup msg="saved ckpt"`                                                    | fields; values that parse as numbers or `true`/`false` become numbers or bools; `msg` and `level` taken out                                                                                                                                          |
| `json`                                     | `{"step":10,"loss":{"train":0.31}}`                                                                  | fields with JSON types kept; nesting flattened with `.`; arrays of up to 16 numbers → `name.0`…; `null` ignored                                                                                                                                      |
| `text`                                     | `ERROR cuda out of memory`                                                                           | `msg` = the line, level from a prefix (§3.3); `extract` regexes add fields                                                                                                                                                                           |
| `tqdm`                                     | `train:  45%\|████▌ \| 450/1000 [00:10<00:12, 42.1it/s]`                                             | fields `train.n = 450`, `train.total = 1000`, `train.rate = 42.1`; level `trace`                                                                                                                                                                     |
| `pydict`                                   | `{'loss': 0.42, 'epoch': 1.0}` (Hugging Face Trainer)                                                | like `json`, with single quotes, `True`/`False`/`None`, `nan`/`inf`, and `np.float64(0.42)`-style calls read as their number                                                                                                                         |
| `colon`                                    | `Epoch 3/30 - 313/313 [====] - 2s 5ms/step - loss: 0.21 - accuracy: 0.91` (Keras, PyTorch tutorials) | `key: <number>` pairs; `epoch`/`step`/`iter`/`batch N/M` → `epoch = 3`, `epoch_total = 30`; bars, counts and timings skipped. Conservative: any piece it can't read (`Error: file not found`, `cuda:0`, a URL, a time) leaves the whole line as text |
| `auto` (default)                           | any                                                                                                  | per line: `{` → json, else pydict; tqdm shape → tqdm; all `key=value` pairs → logfmt; colon; otherwise text                                                                                                                                          |

- On stderr, `\r` also ends a line (progress bars that redraw in place). For
  those, only the last update in each 250 ms window is sent.
- Raw unix timestamps are fine: a `time=1795428000` field arrives as a
  number, and the dashboard decides what it means (§5).
- Errors (lines that can't be parsed, lines over 1 MiB) are counted per
  input and reported, with up to 3 sample lines per minute, as `warn` events
  on `claudash-relay/<host>`. A bad line never stops the input.

Writing from bash:

```bash
echo "step=$i loss=$loss phase=warmup"           # stdout under `claudash relay run`, or a watched file
claudash relay send epoch=$e epoch_total=30          # or one record at a time
```

---

## 7. Progress bars (computed in the browser)

A progress bar is a `ProgressDef` in a view: `current` (a series), `total`
(a series or a constant), optionally `within` another bar, and
`zero_based`. **Defaults suggested by the UI:** a series `X` alongside
`X_total` or `total_X`; tqdm fields `X.n` / `X.total`; `todo.done` /
`todo.total` for Claude Code.

The browser computes everything from series it already has:

- **fraction** = current / total, with nested bars refining their outer
  bar: `(epoch − 1 + batch / batches) / epochs` (1-based) or
  `(epoch + batch / batches) / epochs` (0-based);
- **rate**: a weighted linear fit over recent `(time, fraction)` points
  (the last 10 minutes or 20 points, whichever covers more, recent points
  weighted more);
- **ETA** = now + (1 − fraction) / rate, with a ± spread from the fit's
  residuals. No ETA with fewer than 3 points or a rate ≤ 0. If `current`
  goes down on an outer bar, history restarts.

UI: overview cards show the main bar (`epoch 15/30 · 52% · ~42 min (±5) ·
done ≈ 14:20`). On the run page each bar gets a chart with a dashed
projection to 100% and a band for the spread. Metric charts can show the
projected finish time as a vertical marker. `RunSummary.latest` carries the
latest value of every series, so overview bars need no extra query.

---

## 7a. Projects, drill-down and priorities

The user unblocks work in the order _they_ care about, so the dashboard
can be narrowed and sorted by project and by owner.

**Project identity** ([`claudash-proto/src/project.rs`](../core/crates/claudash-proto/src/project.rs)):
the checkout's git remote `origin`, normalized
(`git@github.com:You/Claudash.git` → `github.com/you/claudash`), so the same repo in
WSL, on Windows and on another machine is one project. Without a remote it's
the project's **location**: host plus normalized root directory
(`my-pc:c:/users/you/prog/x`; `/mnt/c/...` ≡ `C:\...` → `c:/...`, and WSL
shares the Windows host name). Display name = the repo or folder name.

- **The relay sets it.** For `relay run` (its cwd) and Claude Code hooks (the
  payload's `cwd`), it walks up to the git root by reading files (`.git`
  dir or worktree file, then `config` for `[remote "origin"]`), without
  starting `git`, which would blow the hook's 50 ms budget. It sets the run
  attrs `project`, `project_name`, `project_root` and `project_loc`
  (`api::attrs`). The answer is cached per directory. A Claude Code session
  outside any checkout uses the folder it was started in
  (`CLAUDE_PROJECT_DIR`) as its project, except the home folder and
  filesystem roots. A subagent sends its `cwd` but no project of its own:
  it inherits its session's, so it stays nested under the session (in an
  isolated worktree, another repo or a plain folder alike). A linked
  worktree belongs to its main checkout's project (with or without a
  remote; `gitdir: /c/...` written by MSYS2's git is read as `C:/...`).
  `relay run` and file watches outside git set no project
  and inherit their owner's.
- **Projects continue when their id changes**
  ([`project_map.rs`](../core/crates/claudash-server/src/project_map.rs)). The server
  maps each location to one project. When a location reports a different
  id, because the folder got `git init` and a remote or the remote was
  renamed, the old project is **merged** into the new one:
  - its runs follow;
  - its settings carry over, unless the new id has settings of its own;
  - its id becomes an alias that queries resolve, so old links work.

  Each merge is recorded as a `project_moved` event on `claudash/server`.
  Aliases are kept flat, so going back to an old remote doesn't split the
  project again. Other checkouts still on the old remote join the same
  project. Deleting a project forgets its locations and aliases. The map is
  the `project_map` meta doc. The relay reports locations; the server alone
  decides what they mean, so there's no "moved" message to lose. Known
  limit: a different repo cloned into a folder that held another one is
  merged into it.

- **The server inherits it.** A run without its own `attrs.project` gets the
  nearest owner's project. Its own attr always wins. If an owner's project
  changes, children that inherited it follow. `RunSummary.project` carries
  the result, and `runs.project` is an indexed column.
- **Settings** (`Command::PutProject`: priority `pinned | high | normal |
low | hidden`, optional label) are stored on the server, so every device
  sees the same order. `Query::Projects` lists projects with `runs`,
  `active` (not archived, not final) and `needs_you` (runs with the
  `needs_you` flag, §10) counts, in display order, and is watched live.
  These counts are the only ones: the chips, the group headers, the
  project header, "hide inactive projects" and MCP all show them.

**Drill-down** in the UI, all reflected in the URL so views can be
bookmarked (`/?project=github.com/you/claudash&under=claude-code/8c1e…`):

- project chips across the top of the overview with "needs you" counts;
  selecting one filters everything (`RunFilter.project`);
- **focus** on any run: only its subtree (`RunFilter.descendants_of`), with
  breadcrumbs up the owner chain;
- an optional grouping by project, in priority order, with hidden projects
  folded away.

**Priorities:** "Needs you" is sorted by project priority, then by how long
each item has waited; overview groups follow the same order.

---

## 7b. Archive and delete, logs, process metrics

**Archive** (`Command::ArchiveRun`, `ArchiveProject`): hides a run, or all
runs of a project, from the overview, "Needs you", project chips and default
queries (`RunFilter.archived` / `EventQuery.archived` default to `exclude`).
The data is kept and it can be undone. Archived items come back by
themselves when something you'd want to see happens: a `running`, `idle`
or `needs_input` state that reopens a finished run unarchives it (a
repeated `done` or `error` doesn't), and a new run arriving in an
archived project unarchives the project. Both record an `archived` event.

**Chart choice:** right-click a run's chart on the overview (or "chart…"
where it has none) to pick the series it shows, from its numeric series.
Past 8 series the list gets a search box. The choice is the view's `pinned`
series, saved for "this run" or for "all <source>", so it's shared across
devices. The run's own choice wins over its source's, which wins over the
guess, and clearing a choice falls back one step.

**Dismiss** (`Command::DismissRun`, the overview card's right-click menu,
long-press or ⋯): takes one run out of "Needs you" without hiding it. The
project chip and nav stop counting it, so the counts
still agree. It lasts until the run's status changes (`RunDoc.dismissed` is
cleared whenever the status does), so the next time it waits on you it shows
again. `dismissed: false` undoes it; the overview offers that right after.

**Delete**: `DeleteRun` (one run) and `DeleteProject` (all its runs, with
own or inherited project, plus series, events and settings; it returns
`Reply::Deleted { runs }`). Deletes run in small batches so they're gentle
on the disk, and the UI always asks first and shows the count.

**Logs page**: `EventQuery` without `run` spans all runs, filtered by
project, source glob, run (optionally with descendants), minimum level,
name, and a case-insensitive text match (portable `LOWER(…) LIKE LOWER(?)`).
It is watched live. The UI is a virtualized table (time, level, project,
run, name, message) that follows new events until you scroll up.

**Process metrics** (relay `run`/`lock`, via `sysinfo`): every `--sample`
(default 10 s; `--no-stats` turns it off) the relay sends a heartbeat whose
`stats` carry the `ingest::stats` series:

- memory (RSS and its peak so far);
- CPU in cores;
- disk read and write bytes per second;
- the process count, summed over the wrapped process and its descendants;
- GPU device utilization and memory through NVML when the NVIDIA driver
  library is present, and per-process GPU memory where the driver reports
  it (often not on Windows).

The daemon reports `host.*` on its own run. Stats are stored as series but
don't count as activity, so a hung process that still reports memory goes
`silent`. Views display `*_bytes` as bytes and `*_cores` with the
unit "cores" by default.

---

## 8. Resources and locks

Agents and scripts ask claudash for **leases** on named resources, so that, for
example, a benchmark gets the GPU to itself.

- **Resources** (`gpu0`, `bench`, `disk-heavy`) are declared in config with a
  capacity, or created on first use with capacity 1.
- **Scope:** each lease contends within a lock scope — by default one
  **machine** (the requesting relay's host), with `--lock-global` on
  `relay lock`/`acquire` for the **global** scope, shared by all machines (a
  NAS, one external service). Global is a scope of its own, not a lock on
  every machine: a global `gpu0` and a machine's `gpu0` are different locks
  and never wait for each other. Resources are keyed by name + scope, so two machines hold
  their own `gpu0` without queueing behind each other. A resource declared
  in config is global (as before scopes existed) and machine requests to it
  are **promoted** to global, so existing `[resources.X]` entries keep
  coordinating everyone. An older client that sends no scope is global.
  Details: `docs/lock-scope.md`.
- **Modes:** `shared` (counts 1 against capacity) or `exclusive` (needs no
  other holders).
- **Queue:** higher `priority` first, then first come, first served. An
  exclusive request waiting at the front blocks later shared ones, so
  exclusive requests can't be starved.
- **Leases expire** unless renewed: default ttl **5 minutes**
  (`DEFAULT_LEASE_TTL`), settable per request. The relay renews every
  ttl/3 (about every 100 s), so two missed renewals in a row still don't
  lose the lease. A lease is also released when its holder run finishes,
  errors or goes `lost`, so a crashed agent can't hold the GPU forever.
- **Lock-only runs end on release.** `relay acquire` first sends the holder
  run's metadata (cwd, host, project, `$CLAUDASH_OWNER`). A run that has
  only ever sent metadata and lease requests (`RunDoc.lease_only`) is a lock
  holder and nothing else, so releasing its last open lease makes it `done`
  ("lease released"), and its next acquire reopens it. An expired lease
  doesn't end it: renewals stopped, so its job died, and it goes `lost`.
- **Fencing:** every grant of a resource gets an increasing `fence` number,
  so a holder that lost its lease (for example after a long pause) can tell.
- **API:** `Command::Acquire` returns a lease that is either granted or
  queued with its position. Over HTTP, `wait` blocks up to that long for a
  grant; if it runs out, the reply is the lease **still queued** (not an
  error), so the caller has its id and can cancel it with `Release`. Over
  WebSocket, the client watches `Query::Lease` and is pushed the grant.
  `Renew`, `Release`, and `Query::Resources` for the UI.
- **Relay:** `claudash relay lock gpu0 --exclusive --timeout 30m -- cargo bench`
  acquires (holder = this run, scope = this machine; add `--lock-global` to
  use the global scope), renews while the command runs, and releases on exit.
  If claudash can't be reached it fails with a clear error, unless
  `--fail-open` is given.
- **Durable:** leases and queues are stored, so a server restart doesn't
  drop them. On restart, expiry clocks continue from the stored times.
- **UI:** a Resources page shows holders, the queue, and wait times.
- **Limits:** only programs that ask for the lock are coordinated.
- Later, other "resources" could use the same mechanism: handing out free
  ports for dev servers, or a scratch directory per agent.

---

## 9. Run state machine

Reported: `running`, `idle`, `needs_input`, `error`, `done`. Worked out by
the server:

- `queued`: waiting in a lock's queue (one of its leases is queued). It
  replaces `running`, `silent` and `idle`: a job stuck behind the GPU is
  neither quiet nor finished, so it isn't flagged as either and isn't in
  "Needs you" (only `lost` still wins). `RunSummary.lock` gives the lock it
  waits for, with its place in line, or else the one it holds; the overview
  shows it next to the status ("🔒 waiting for gpu0 · next in line",
  "🔒 holds gpu0"). Getting the lock counts as activity, so `silent` counts
  from the grant, not from before the wait.
- `waiting`: an idle agent with an awaited child (`attrs.awaited = true`)
  that is still busy: `running`, `silent` (alive, just quiet), `queued`
  behind a lock, or itself `waiting` on its own job. It isn't in "Needs
  you". It shows "waiting on <child>"
  (`RunSummary.waiting_on`), and is back to `idle`, and so needing you,
  when the child ends. A silent child is flagged on its own, so its
  agent keeps waiting. Lost children don't count (the job died), nor do
  `idle`, `needs_input` or `error`.
  **Awaited** is decided when the job starts: `relay run` / `relay lock` set
  it when the Claude Code session whose shell runs them recorded a
  background command (`run_in_background`, seen by PreToolUse) mentioning
  `relay run`, `relay lock` or the job's name in the last minute. Claude Code
  wakes the agent when such a command exits. `--awaited` forces it (for
  detached launches), and `--service` rules it out (servers, watchers).
  Steps inside another relay run never are.
- `silent`: running and alive (relay heartbeat `alive: true`), but no record,
  metric, event or state message for `silent_after` (default 5 min). Alive
  but stuck. A child run's activity counts for its owners too (each owner
  updated at most every 10 s), so a job whose nested step is busy isn't
  silent.
- `lost`: nothing at all, not even a heartbeat, for 3× `expect` (default
  2 min). A run waiting on a person (`idle`, `needs_input`) is only watched
  if it sends heartbeats: an agent session waiting for you is quiet by
  nature. Agent sessions and subagents set `expect` to 30 min, since a long
  turn can go minutes without a hook, so they're lost only after 90 min of
  silence mid-turn. At SessionStart the relay reports `idle`, not `running`
  (`waiting for your first prompt`, sent only once that prompt comes, or `resumed`; nothing at `compact`). The process or the relay is gone. Only for runs that have sent a
  heartbeat, set `expect`, or reported `running`; a Claude session sitting
  `idle` or `needs_input` has no heartbeats and must not go `lost`. Runs
  known only as an owner or lease holder get no derived states.

`done` and `error` are final, but **an explicit `running`, `idle` or
`needs_input` state** reopens the run and records a `reopened` event,
because people resume sessions. A `done` or `error` arriving for a run that
has already ended (a job reporting its end twice, or failing afterwards)
updates its status but doesn't reopen it, and an archived run stays
archived.
Records, metrics, events, heartbeats and run metadata that arrive after the
end are stored on the run but don't reopen it (a note added afterwards
mustn't revive a failed run). A timer wheel
re-checks open runs about every second. Every status change is stored as an
event, which gives the UI its state timeline.

**Precedence.** When several apply, the first wins: final (`done`,
`error`) → implicit (reported state, or `queued`) → `waiting` → `lost` →
`queued` → `silent` → the reported state. In code this is
`runstate::PRECEDENCE`, a table of rules over facts worked out once
(`runstate::Facts`). Everything that changes those inputs (a message
arriving, a reported state, heartbeat and metadata timing, a lease asked
for or the last one released, the lock held or waited for, the awaited
child, dismiss and archive) is a `runstate::RunEvent` applied in one
transition function (`runstate::apply`), and entering a status (which ends
a dismissal and, for `done`, `error` and `lost`, the run's leases) is
`runstate::enter`. The engine only keeps its books around them.

Other lifecycles are tables in the same way: leases (`locks::lease_step`,
§8), the hook event → reported
state map (`hook::state_report`, §6.4), how a wrapped command's ending is
reported (`wrap::Ending`), and the web client's connection state
(`nextConnState` in `core/web/src/api/ws.ts`).

---

## 10. Needs you

There is no alerting: no rules, no notification channels, no Alerts page.
It was built (TOML rules, a pending → firing → resolved lifecycle, ack and
mute, ntfy and webhook channels, browser notifications) and removed on
2026-12-06 because nothing used it; "Needs you" covers what mattered. A
rebuild would be a new design, not a restore. An `alerts` table from older
databases is dropped by migration 7.

**"Needs you" is one flag, worked out once on the server.** The engine
decides it for every run ([`needs.rs`](../core/crates/claudash-server/src/needs.rs))
and keeps it on the run (`RunSummary.needs_you`, a `runs` column). A run
needs you when it isn't archived, dismissed or implicit, and either its
status wants a person (`needs_input`; `idle` for an agent whose turn ended;
`silent`; `error` or `lost` for `needs_you_for`, default 3 h). The engine re-decides it for the runs each
commit touches (status, archive, dismiss) and for every run
on the timer and when the setting changes, so a failure ages out on its own.

Everything else counts that flag and nothing else: `ProjectInfo.needs_you`
(the chips, group and project headers, project order), `RunFilter.needs_you`
(the UI's app-wide list behind the nav badge, the "All" and "No project"
chips and the strip; MCP's `needs_attention`). Only the app-wide list leaves
hidden projects out; a project's own count includes them. So no two places
can disagree.

`needs_you_for` is a server setting (`ServerSettings`, `Query::Settings`,
`Command::PutSettings`, stored as `meta.settings`, edited on the Settings
page; 1 min to 48 h, the overview's window of finished runs), so every
device and agent uses the same one. The web mock has a copy of the rule for
UI development; it and the server are checked against the same cases
(`core/crates/claudash-server/tests/needs_cases.json`). The web's table of
final statuses is checked against `core/web/src/gen/status_facts.json`,
which the proto crate writes from `RunStatus::is_final`.

**Leaving "needs you" without the user.** A dismissed run is out of it
until its status changes. Besides the user's own
dismiss in the UI:

- **The agent that ran the job** dismisses it once dealt with, with a
  note (`claudash relay dismiss`, the `dismiss_run` MCP tool; ingest tokens
  may dismiss runs in their scope).
- **A re-run supersedes older attempts** (`settle_superseded`): siblings
  with the same owner, source and title, the overview's repeats. A newer
  attempt that ended `done` dismisses older `error`, `lost` and `silent`
  ones; one that is `running` only `lost` and `silent` ones (a restart; a
  failure waits for a success). Each gets a `dismissed` event naming the
  newer run.

---

## 11. Storage

### 11.1 Engine and portability

**SQLite** (WAL mode) through `sqlx`, behind a `Store` trait, with all SQL
inside the store module. **Only features with a Postgres equivalent are
used**, so a Postgres backend is a second `Dialect` plus the same tests:

| Allowed                                                     | Notes                                                                                                      |
| ----------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------- |
| `doc -> 'a' ->> 'b'`                                        | Single key names, chained. SQLite made these operators Postgres-compatible on purpose. No `'$.a.b'` paths. |
| `doc -> 'k' IS NOT NULL`                                    | Checking that a field exists.                                                                              |
| Expression indexes on `doc ->> 'k'`                         | The dialect adds the double parentheses Postgres needs.                                                    |
| `CAST(x AS <float>)`                                        | The dialect picks `REAL` (SQLite) or `double precision` (Postgres's `REAL` is 32-bit).                     |
| `INSERT … ON CONFLICT … DO UPDATE`, `RETURNING`             | Never `INSERT OR REPLACE`.                                                                                 |
| `WITH RECURSIVE`                                            | Owner subtrees.                                                                                            |
| Documents: SQLite `jsonb(?)` into a BLOB / Postgres `jsonb` | DDL and binding only.                                                                                      |
| Integers and timestamps as i64 microseconds                 | No native date types.                                                                                      |

**Not allowed:** `json_set`, `json_remove`, `json_patch`, `json_each` /
`json_tree`, containment operators such as `@>`, `INSERT OR REPLACE`, and
SQLite date functions. **Changes to a document's contents happen in Rust**
and the whole document is written back. The database stores, extracts
and indexes.

**Non-finite values:** SQLite stores NaN as NULL, so points carry a small
`kind` column (finite, NaN, +Inf, −Inf) next to `value`.

### 11.2 Tables

| Table       | Key / columns                                                                                                            | Notes                                                                                                                                                                                                                                   |
| ----------- | ------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `meta`      | `key` → `doc`                                                                                                            | schema version, instance_id, created attr indexes                                                                                                                                                                                       |
| `runs`      | `id`, `source`, `name`, `owner_id`, `status`, `first_seen_us`, `last_seen_us`, `project`, `archived`, `needs_you`, `doc` | unique `(source, name)`; indexes on `owner_id`, `(source, first_seen_us)`, `status`, `project`, `archived`, `needs_you`; **attr indexes added on request** (`Command::CreateAttrIndex` → an expression index on `doc -> 'attrs' ->> …`) |
| `series`    | `id`, `run_id`, `name`, `doc`                                                                                            | unique `(run_id, name)`                                                                                                                                                                                                                 |
| `points`    | PK `(series_id, ts_us, n)`, `step`, `value`, `kind`                                                                      | `WITHOUT ROWID` on SQLite (DDL only)                                                                                                                                                                                                    |
| `buckets`   | PK `(series_id, width_s, start_us)`, `count`, `sum`, `min`, `max`, `last`, `last_n`, `nonfinite`                         | pre-computed 10 s, 1 min and 1 h buckets                                                                                                                                                                                                |
| `events`    | `id`, `run_id`, `ts_us`, `level`, `name`, `doc`                                                                          | indexes `(run_id, ts_us)`, `(level, ts_us)`                                                                                                                                                                                             |
| `fields`    | PK `(source, field)`, `doc`                                                                                              | field catalog (§5.2)                                                                                                                                                                                                                    |
| `rules`     | PK `(kind, scope)`, `doc`                                                                                                | ingest rules and views                                                                                                                                                                                                                  |
| `resources` | PK `name`, `doc`                                                                                                         |                                                                                                                                                                                                                                         |
| `leases`    | `id`, `resource`, `holder_run_id`, `state`, `fence`, `requested_us`, `expires_us`, `doc`                                 | index `(resource, state, priority, requested_us)`                                                                                                                                                                                       |
| `relay_hwm` | PK `relay`, `seq`                                                                                                        |                                                                                                                                                                                                                                         |

"All runs spawned by X" uses `owner_id`, and the subtree under X is a
**recursive CTE** (`WITH RECURSIVE`, the same in both databases). Attr
filters use an expression index if one exists, otherwise they check attrs
on rows already narrowed by the other conditions. Open runs are also held in
memory (state machine, timers), so the overview never waits on disk.

### 11.3 Writes, buckets, retention

- **Writes:** one writer task with batched transactions; readers use a
  pool. Ingest gets the writer's acknowledgement before the relay's batch
  is confirmed, so an accepted message is on disk.
- **Buckets** are updated as points are written: the currently open bucket
  per series and width is kept in memory and flushed when it closes or every
  5 s, then rebuilt from points on startup. A series query picks the
  coarsest width that still gives at least `max_points` buckets.
  Step-axis and series-axis views use raw points; step-based buckets are a
  later optimization if that's slow (measured with criterion).
- **Retention:** raw points 30 days, 10 s buckets 30 days, 1 min buckets
  180 days, 1 h buckets and events kept, runs kept until deleted. A
  background task deletes in small batches, gently on disk.
- **Backup:** `claudash backup <dest>` uses `VACUUM INTO` (SQLite; `pg_dump` for
  Postgres).

---

## 12. Single instance, config, auth

- **Single instance:** `claudash serve` takes an exclusive OS lock (`fs4`) on
  `<data_dir>/claudash.lock` and writes `{pid, port, started, version,
instance_id}` into it. If the lock is held, it exits with
  `claudash is already running on this data dir (pid 1234, port 7700, since …)`.
  Before binding the port it checks `/api/health` there, to catch a claudash
  using a different data directory on the same port. The relay daemon does
  the same with `relay.lock`.
- **Config:** `claudash.toml` plus `CLAUDASH_<SECTION>__<KEY>` environment
  variables (figment). Secrets as `env:` or `file:`.
- **Auth:** ingest tokens (can be limited to source globs) and a UI token
  that a login page swaps for an HttpOnly cookie. With `auth.disabled =
true`, no auth on loopback only; on any other bind, including Docker,
  auth is mandatory, and tokens are generated and printed on first start if
  missing. No built-in TLS: use a reverse proxy or Tailscale. The session
  cookie gets `Secure` when the proxy sends `X-Forwarded-Proto: https` (or
  `Forwarded: proto=https`) or `public_url` is `https://`. Sessions expire on
  the server after 30 days, not just in the browser. Tokens set in config
  must be at least 24 characters.

---

## 13. OTLP input (M5, optional)

`POST /v1/metrics` and `/v1/logs` (OTLP/HTTP, protobuf and JSON), decoded
into `Command::Ingest`; gRPC behind a cargo feature flag. Resource
attributes give the run (`service.name` → source; `session.id` or
`service.instance.id` → run). Gauges become points. Cumulative sums become
increases with reset detection. Histograms become count, sum and estimated
percentiles. Data-point attributes become `name{k=v}`, capped per run. Log
records become events, with severity → level. Claude Code's built-in
`claude_code.*` telemetry joins its hook-created run through `session.id`.

---

## 14. UI and future control

React + Vite + TypeScript, TanStack Query, uPlot, Tailwind, built into the
binary with `rust-embed`. All live data comes over one WebSocket using the
same queries as HTTP. Works on a phone.

- **Overview:** a "Needs you" strip at the top (the runs the server flags,
  §10), then active runs nested under their owner: status,
  time in that status, progress bar with ETA, a sparkline.
- **Run page:** attrs, state timeline, owner chain and children, progress
  charts with projections, a grid of series charts (choice of x-axis,
  smoothing, log scale, linked crosshairs, finish-time marker), events by
  level, held and waiting leases.
- **Fields page (per source):** the field catalog with suggestions and the
  "store as" (ingest rule) and "display as" (view) controls.
- **Compare**, **Resources**, **Settings** (tokens, relay stats,
  attr indexes).

**Nudges (the first dashboard → agent channel).** The relay daemon tells
an agent session when one of its jobs goes `silent`, `lost` or `error`
(`claudash-relay/src/nudge.rs`):

- **Inbox registry, per machine.** An adapter's hooks register the
  session's inbox in `<state>/inbox/<session>.json`: `{run, adapter,
address, since}`, the address being the adapter's own (Claude Code:
  `$CLAUDE_CODE_MESSAGING_SOCKET` and its token). SessionEnd removes it;
  three failed deliveries in a row drop it too. Addresses and tokens stay
  on the machine.
- **Pull, not push.** Every 20 s the daemon asks the server for
  `Runs { descendants_of: <session>, status: [silent, lost, error] }` with
  its ingest token (allowed for a run in the token's scope; the reply is
  cut to that scope; no watch). No new server state and no server →
  relay connection.
- **Which jobs** (`nudge::pick`): trouble since the inbox was registered
  and at most 3 h old, not dismissed, not archived, not agents, not inside
  another job in trouble, and not a failed background task (`wakes_agent`
  attr: the agent's own runtime wakes it on exit, or the job ran in a
  foreground call the agent was still waiting on when it failed — the
  hooks keep a session's open foreground calls, and `relay run` asks the
  adapter, `Adapter::watching`). Failures wait 90 s before a nudge, so an
  agent that saw one can dismiss it first. Told once per
  `(run, status, status_since)`, remembered a day in `<state>/nudges.json`.
- **Delivery** is the adapter's (`Adapter::deliver`), one message per
  session per pass, and each told job gets a `nudged_agent` event.
- **Registering from outside a hook**: an adapter whose code runs inside
  the agent (the pi extension) posts its inbox to the daemon's HTTP
  listener, `POST /inbox {run, adapter, address}` (`address: null`
  forgets it).
- **Nearest session only**: a job is told to the nearest session above it
  with an inbox (pi started from a Claude Code shell: pi's jobs go to pi).
  The daemon also lists the agent runs under each inbox's session for this.
- **pi**: the extension's own `127.0.0.1` listener (port and token in the
  address); it hands the text to `pi.sendMessage` (steer, or start a turn).
- **Claude Code**: JSON lines on the session's pipe/socket, an `auth` line
  then a `user` message. It lands between tool calls or starts a turn when
  idle; the agent sees it as a message from another session. The daemon
  must run in the user's logon session (the pipes are session-local).

Other vendors' push channels (Codex app-server `turn/start`, Kimi's KAP,
pi extensions) would be further `deliver` implementations.

**Control later:** the relay daemon keeps a WebSocket to the server (also
usable for streaming ingest) and receives commands for runs it sends for
(`origin.relay`). New `Command` variants; no v1 changes needed.

---

## 14a. MCP server (for agents)

Agents ask claudash directly ("pull up the dashboard for this project", "what
needs input?", "how far along is training?") through MCP. **One tool call
answers one question**: tools return a short readable answer plus
structured content, not raw data.

- **Transport:** MCP Streamable HTTP at `/mcp` on the claudash server. To add
  it: `claude mcp add --transport http claudash http://<host>:7700/mcp --header
"Authorization: Bearer <agent token>"`.
- **Code:** the `claudash-mcp` crate. Its `router()` is mounted by claudash-server.
  Tools go through the same `Request` dispatcher as `/rpc` (behind a small
  `ApiHandle` trait), so there is no second data path.
- **Auth:** a new **agent token** (generated into `tokens.toml` as
  `[[agent]]`). It allows every `Query`, plus the commands
  `ArchiveRun` and `DismissRun`. Nothing else: no deletes, locks,
  priorities, rules or ingest.
- **"This project":** tools take the agent's `cwd`. The server matches it
  against the checkout roots it has seen (`ProjectInfo.roots`, longest
  prefix, paths normalized with `project::id_from_path`). An explicit
  `project` (id or name) also works. Tool descriptions tell agents to
  always pass `cwd`.
- **Progress and ETA** are computed in Rust in claudash-mcp: a port of
  `core/web/src/lib/progress.ts`, including the view rules and suggested
  defaults. Both are checked against shared golden cases
  (`tools/progress-fixtures.ts` writes `core/crates/claudash-mcp/tests/progress_cases.json`
  from the TS implementation), so the dashboard and agents agree.
- **"Needs you"** is the server's flag (§10): `needs_attention` asks for
  `RunFilter.needs_you`, and counts are `ProjectInfo`'s. MCP has no rule
  of its own.
- **Links** use `public_url` from config, else the request's `Host`.

| Tool                                                                                     | Answers                                                                                                                                                                                                                                                   |
| ---------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `dashboard_url {cwd?, project?, run?, page?}`                                            | a link to the project overview, a run, logs, or resources                                                                                                                                                                                                 |
| `needs_attention {cwd?, project?}`                                                       | everything waiting on the user, grouped by status (needs input, idle, error, lost, silent), each group oldest first: why, for how long, the oldest failure called out; links and chats for agents waiting on the user                                     |
| `project_status {cwd?, project?}`                                                        | counts, then one line per active run: status, progress, ETA                                                                                                                                                                                               |
| `progress {cwd?, project?, run?}`                                                        | progress bars with ETA across active runs ("how far along is training")                                                                                                                                                                                   |
| `run_status {run? or search?, cwd?, project?}`                                           | a run (fuzzy match on title or ref): status, owners, progress, key metrics with trend, resources, leases, recent warnings, a link                                                                                                                         |
| `recent_logs {run?, cwd?, project?, min_level?, text?, limit?}`                          | the last N log lines                                                                                                                                                                                                                                      |
| `metric_history {run, names, window?}`                                                   | first/last/min/max/trend, optionally ≤ 50 downsampled points                                                                                                                                                                                              |
| `locks {}`                                                                               | resources, holders, queues                                                                                                                                                                                                                                |
| `archive_run {run, archived}`, `dismiss_run {run, note?, dismissed?}`                    | the safe actions (dismiss: an agent clears a job it dealt with from "needs you")                                                                                                                                                                          |
| `clear_runs {status, older_than?, only_needs_you?, dry_run?, archived?, cwd?, project?}` | archive every run with those statuses in one go ("clear the error and lost jobs"), by default only what's in "needs you"; `dry_run` lists them, `archived: false` undoes. One `archive_run` command per run, so it needs nothing new from the agent token |

---

## 15. Open questions

1. Check `$CLAUDE_ENV_FILE` from a `SessionStart` hook: does it reach every
   Bash command (subagents, resumed sessions)? Also the Notification type
   values and the todo/task tool's name and input shape. Fallback: the hook
   writes `cwd → session` to a file the relay looks up.
   Settled: no Python client; our own API enums; two-layer interpretation; `n` counted per run;
   lease ttl 5 min by default, renewed every ttl/3.

---

## 16. Code layout and build

```
claudash/
  Cargo.toml                 # workspace: core/crates/*, adapters/*
  core/                      # agent-neutral
    crates/
      claudash-proto/        # SOURCE OF TRUTH: ingest.rs, api.rs, ws.rs, rules.rs, names.rs, time.rs
      claudash-server/       # axum transports, engine (run state, locks), store, MCP mount
      claudash-relay/        # run, watch, send, lock, daemon, spool, shipper; agents/ = what adapters share
      claudash-mcp/          # the MCP tools
      claudash/              # the binary (clap): links the adapters in and adds their commands
    web/                     # React app; src/gen/ = TS types generated from claudash-proto (ts-rs)
  adapters/                  # one per coding agent (see adapters/README.md)
    claude-code/             # hooks → messages, session links, app archive sync, install-hooks, plugin/
  docs/
  Dockerfile
  docker-compose.yml         # claudash
  decisions.md
```

Crates: tokio, axum (ws), tower-http, serde, serde_json, jiff, humantime,
regex, sqlx (sqlite; postgres later), clap, figment, fs4, notify, reqwest
(rustls), tracing, rust-embed, ts-rs, thiserror/anyhow; criterion for
benchmarks.

Docker: a Node stage builds `core/web/`, a Rust stage builds a static musl
binary with the UI built in, and the final image is distroless/static,
running as a non-root user. `VOLUME /data`, `EXPOSE 7700`, a healthcheck,
amd64 and arm64.

---

## 17. Milestones

| #      | Scope                                                                                                                                                                                                                                                                       | Done when                                                                                                                                                                         |
| ------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **M0** | Workspace, `claudash serve` with the lock and health check, config and auth skeleton, placeholder UI built in, Dockerfile and compose, CI                                                                                                                                   | `docker compose up` serves the page; a second `claudash serve` refuses with a clear message                                                                                       |
| **M1** | Store (SQLite with the portable subset, all tables), ingest with default interpretation, run state (silent/lost), the request API over `/rpc` and `/ws` with watch, ts-rs types, UI overview and run page with live charts, views (x-axis, display, progress bars with ETA) | `curl` records in; a chart updates live; a numeric `time` field displayed as a time via a view; a progress bar with ETA; a killed producer goes `lost`                            |
| **M2** | Relay: send, run, watch, daemon, parsers (logfmt, json, text, tqdm), level rules, owner propagation, spool, cursors, dedupe; Claude Code hooks (including the todo list) + install-hooks; field catalog, suggestions, ingest rules editable in the UI                       | A bash script writing logfmt and a Claude Code session both show up, the script nested under the session; the agent's task list is a progress bar; a server restart loses nothing |
| **M3** | Locks: resources, leases, queue, fencing, expiry, `relay lock`; (alerting, built here, was later removed)                                                                                                                                                                   | Two agents run `relay lock gpu0 --exclusive` and take turns                                                                                                                       |
| **M4** | Buckets, retention, compare view, smoothing, attr indexes from the UI, criterion benchmarks                                                                                                                                                                                 | A month-long chart loads in < 200 ms; an attr filter uses its index                                                                                                               |
| **M5** | OTLP/HTTP ingest                                                                                                                                                                                                                                                            | Claude Code's native token and cost metrics appear on its run                                                                                                                     |
| Later  | Postgres dialect, migrate (reinterpret stored data), rules editable in the UI, Web Push, control channel, OTLP export                                                                                                                                                       | —                                                                                                                                                                                 |
