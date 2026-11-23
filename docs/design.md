# dash — design

A self-hosted dashboard for coding agents and the programs they spawn. Agents
and processes push small JSON messages (stats, state changes, logs). dash
stores them, graphs every metric over time, tracks each run's state, and
alerts a human when something needs attention: an agent waiting for input, a
run that went silent, a training loss that turned NaN.

Status: draft v0.1, 2026-11-23.

---

## 1. Goals and non-goals

**Goals**
- One binary, one Docker image, runnable anywhere. No OS-specific APIs. The
  same binary runs natively on Windows, macOS and Linux.
- A **simple JSON protocol** that a bash one-liner can speak. Every metric
  sample is kept, not aggregated away.
- **Runs and state come first**: each agent session or job is a run with a
  state (running, idle, needs_input, error, done), and the server works out
  silent and lost runs.
- Graphs over time *or* over step, live updates, comparing runs.
- Alerts to a phone (ntfy), webhooks and the browser, with debounce, dedupe
  and acknowledgement.
- A **relay** (same binary) between scripts and the server. It watches files,
  reads stdin and UDP, wraps processes, and handles Claude Code hooks.
  Batching, retries and an on-disk queue live there, so scripts never touch
  the network.
- **OTLP as an optional input** (a later milestone), mapped into our model at
  the edge.

**Non-goals (v1)**
- Controlling agents (answering prompts, sending messages). The design leaves
  room for it (§13).
- Multiple users or tenants, RBAC, SSO.
- General-purpose observability: high-cardinality labels, distributed
  tracing, PromQL.
- Clustering and high availability. One server process owns one data
  directory.

---

## 2. Concepts

| Term | Meaning |
|---|---|
| **source** | A stable name for a kind of producer: `claude-code`, `train-seg`, `render-farm`. |
| **run** | One instance of a source: an agent session, a training run, a process invocation. Identified by `(source, run)`. Has a state, schemaless `attrs` (a JSON object, merged on update), optional `parent` run, timestamps and an expected heartbeat interval. |
| **series** | One metric within one run: `(source, run, name)`, for example `train-seg / seg-2026-11-23a / loss.train`. Points are `(ts, optional step, f64)`. |
| **event** | A timestamped JSON document attached to a run: a log line, a tool call, a state change, an alert. Schemaless. |
| **state** | The run's current lifecycle state (§6). |
| **rule / alert** | A rule matches runs and a condition. An alert is one rule firing for one run (§7). |

**Deliberate choice: attributes attach to runs and events, not to series.**
There are no per-point labels. A series is just a metric name inside a run.
This sidesteps the cardinality problem completely (no exploding label sets)
and matches how runs are looked at: "this run's loss", compared across runs
that share attrs such as `lr=3e-4`. Per-point labels can come later if a real
need shows up.

---

## 3. Wire protocol v1

JSON over HTTP. A message is one JSON object. The server's ingest endpoint
accepts a single object, a JSON array, or NDJSON (newline-delimited JSON).

### 3.1 Envelope

```jsonc
{
  "v": 1,                        // optional, defaults to 1
  "id": "r-7f3a:1042",           // optional; the relay sets "<relay_id>:<seq>" so duplicates can be dropped
  "ts": 1764000000.123,          // optional; defaults to the time it was received
  "source": "train-seg",         // required (the relay can fill in a default)
  "run": "seg-2026-11-23a",      // required (the relay can fill in a default)
  "kind": "metric",              // metric | state | event | heartbeat | run
  // ...fields for the kind, below
}
```

**Timestamps.** Either an RFC 3339 string or a number. A number is read as
seconds if < 1e11, milliseconds if < 1e14, otherwise microseconds. Stored as
i64 microseconds UTC. The server also records **when it received** each
message, and staleness checks use that time, so a producer's clock being off
doesn't trigger false silent or lost alerts.

### 3.2 Kinds

**metric**: one or more samples at one timestamp.
```json
{"source":"train-seg","run":"a","kind":"metric","step":4200,
 "metrics":{"loss":{"train":0.31,"val":0.42},"lr":3e-4,"gpu_mem_gb":7.1}}
```
- Nested objects are flattened with `.`, so the series above are `loss.train`,
  `loss.val`, `lr` and `gpu_mem_gb`.
- Values must be numbers or booleans (stored as 0/1). `NaN`, `Infinity` and
  `-Infinity` are accepted as strings (`"NaN"`) because JSON can't carry them,
  and are stored as-is so the NaN alert rule can see them.
- `step` is optional (integer or float). Charts can use time or step as the
  x-axis.

**state**: a lifecycle change.
```json
{"source":"claude-code","run":"8c1e…","kind":"state","state":"needs_input",
 "reason":"Permission: Bash(cargo build)"}
```

**event**: a log line or structured event.
```json
{"source":"claude-code","run":"8c1e…","kind":"event","level":"info",
 "name":"tool_use","msg":"Edit src/main.rs","attrs":{"tool":"Edit","ms":120}}
```

**heartbeat**: "still alive", optionally declaring how often to expect one.
```json
{"source":"train-seg","run":"a","kind":"heartbeat","expect":30,"alive":true}
```
`alive` is set by a relay that is wrapping a process and can see whether it is
still running (§6).

**run**: create or update the run's metadata.
```json
{"source":"train-seg","run":"a","kind":"run",
 "parent":"claude-code/8c1e…","expect":60,
 "attrs":{"lr":3e-4,"cmd":"python train.py","host":"pc","git":"80090b7"}}
```
`attrs` is merged into the existing attrs using JSON Merge Patch (RFC 7386;
`null` deletes a key). A run is also created implicitly by its first message
of any kind.

### 3.3 Loose mode (relay only)

Watched files and stdin lines don't need the envelope. In loose mode the relay
interprets a bare JSON object like this:
- the `ts`, `step`, `source`, `run`, `state`, `msg` and `level` fields are
  read as their envelope meaning;
- every remaining number or boolean field (nested ones flattened) becomes a
  metric;
- `state` present → also emits a state message; `msg` present → emits an
  event;
- anything else is ignored and counted in the relay's own stats.

So `{"step":10,"loss":0.3}` is a complete, valid line. Lines that aren't JSON
are ignored, or sent as `event` messages with `--text-lines`.

### 3.4 Delivery

At-least-once. The relay numbers messages with a sequence counter per relay
instance (`id = relay_id:seq`) and sends batches in order. The server stores a
**high-water mark per relay** and drops any message whose seq is at or below
it, which gives exact duplicate removal for relay traffic. Messages without an
`id` are never deduplicated.

---

## 4. Server HTTP API

All under `/api/v1`. JSON responses. Auth in §10.

| Method & path | Purpose |
|---|---|
| `POST /ingest` | Ingest messages (object, array or NDJSON). Returns `{accepted, rejected:[{index, error}]}`. One bad message does not fail the batch. |
| `GET /runs?source=&state=&active=&q=` | List runs with their current state, last-seen time and attrs. |
| `GET /runs/{run_id}` | One run, including children and series names. |
| `GET /runs/{run_id}/events?from=&to=&level=&name=&limit=` | Events, newest first, paged. |
| `GET /query?series=ID,ID&from=&to=&x=time\|step&points=1500` | Chart data in columns (uPlot-friendly): `{x:[], series:[{id, min:[], max:[], avg:[], last:[]}]}`. The server picks raw points or a pre-computed rollup so each series returns about `points` buckets. |
| `GET /stream?runs=&series=` | SSE stream: `run` (state, attrs, last seen), `event`, `alert`, and `point` messages for subscribed series (live chart tails). |
| `GET /rules`, `GET /alerts?state=`, `POST /alerts/{id}/ack`, `POST /runs/{id}/mute` | Alerts (§7). |
| `GET /api/health` | `{app:"dash", version, instance_id, data_dir, uptime}`. Used by the single-instance check, Docker's healthcheck and the relay. No auth. |
| `POST /v1/metrics`, `POST /v1/logs` (root, not under `/api/v1`) | OTLP/HTTP ingest (milestone M5, §11). |

Internally a run is identified by a `run_id` (u64). In the API and UI the
readable `source/run` pair also works.

---

## 5. Relay

`dash relay …` sits between producers and the server. Its job is that
**producers write a line to a file or a pipe and never think about the
network**.

### 5.1 Modes

| Command | What it does |
|---|---|
| `dash relay daemon` | Long-running relay for one machine. Watches the paths in its config, listens on UDP `127.0.0.1:7701` and a local HTTP port `127.0.0.1:7702`, collects queued hook messages, and sends everything to the server. One per machine, protected by its own lock. |
| `dash relay run [--source S] [--run R] [--expect 30] [--parse-stdout] -- <cmd…>` | Wraps a process. Sends `run` with the command line, cwd, host and git commit if present, then `state: running`. Heartbeats with `alive` from watching the child. On exit: `done` (exit 0) or `error`, with the exit code and the last ~50 lines of stderr as an event. With `--parse-stdout`, stdout lines that are JSON are handled in loose mode (other lines pass through to the terminal untouched). Passes `DASH_SOURCE`, `DASH_RUN` and `DASH_RELAY` to the child in its environment, so nested tools and libraries know which run they belong to and use it as `parent`. Works without a daemon (it sends on its own) or through one if present. |
| `dash relay watch <path…>` | Watch files or directories of JSONL in the foreground, without a daemon. |
| `dash relay send [--metric k=v…] [--state S] [--msg …] [--step N]` | Send a single message from a shell: `dash relay send --run a --metric loss=0.3 --step 10`. |
| `dash relay hook <EventName>` | Claude Code hook entry point. Reads the hook's JSON from stdin, turns it into messages (§5.4), and **returns in under 50 ms**: it writes to the daemon's queue, or tries a direct POST with a short timeout and falls back to the queue. It never blocks the agent and never fails the hook. |
| `dash relay install-hooks [--project DIR \| --user]` | Writes the Claude Code hook entries into `settings.json`, showing a diff before it does. |

### 5.2 File watching

- Uses the `notify` crate (inotify, FSEvents, ReadDirectoryChangesW behind one
  API), plus a polling fallback for network filesystems and Docker bind mounts
  where change events don't arrive.
- For each file it remembers **a cursor**: a file identity (inode or file ID
  plus a hash of the first 256 bytes), a byte offset and a partial-line
  buffer. Cursors are saved atomically after each batch is accepted, so a
  restart neither loses nor repeats lines.
- Rotation (renamed or replaced file) and truncation are detected through the
  identity check and offset > size.
- Each path gets defaults from config: `source`, `run` (a template:
  `{stem}`, `{parent_dir}`, `{date}`), loose mode on or off.

### 5.3 Spool and shipping

- Everything read goes into an **on-disk queue**: append-only segment files in
  `<state_dir>/spool/`, flushed to disk per batch. Sending is a separate task:
  batches of up to 1000 messages or 256 KB, sent every 250 ms or sooner when a
  batch fills. Retries back off exponentially with jitter, up to 30 s. A
  segment is deleted once the server has accepted all of it.
- The queue's maximum size can be set (default 512 MB). When full, the oldest
  **metric** segments are dropped first; state messages are kept. Drops are
  reported as a relay event once the server is reachable again.
- The relay reports its own stats (queue depth, send latency, drops) as the
  run `dash-relay/<host>`.

### 5.4 Claude Code hook mapping

| Hook event | Messages |
|---|---|
| `SessionStart` | `run` (source `claude-code`, run = `session_id`, attrs: cwd, model if present, transcript path), `state: running` |
| `UserPromptSubmit` | `state: running` |
| `PreToolUse` / `PostToolUse` | `event` (name `tool_use`, the tool's name, a short summary of its input, duration if known); metric `tools.calls` (counter); `state: running` if not already |
| `PermissionRequest`, `Notification` (permission prompt) | `state: needs_input`, reason = the notification message |
| `Notification` (idle prompt) | `state: idle`, reason = message |
| `Stop` | `state: idle` (the agent finished its turn and is waiting for you) |
| `SubagentStart` / `SubagentStop` | a child run (`parent` = session), `running` → `done` |
| `SessionEnd` | `state: done` |

Exact event names and the Notification `type` values need checking against the
current hooks reference when implementing. Programs that agents start through
`dash relay run` pick up the parent through `DASH_RUN`, if the agent's shell
passes environment variables through (open question §14).

---

## 6. Run state machine

**States the producer reports:** `running`, `idle`, `needs_input`, `error`,
`done`.

**States the server works out** (shown in the UI, used by alerts, never sent
by producers):
- `silent`: the run is `running`, its process is known to be alive (the
  relay's heartbeat says `alive: true`), but no metric, event or state message
  has arrived for longer than `silent_after` (default 5 min, can be set per
  run or rule). Means **"alive but stuck"**.
- `lost`: nothing at all, not even a heartbeat, for `expect × 3` (or 2 min by
  default when no `expect` is declared). Means **"the process or the relay is
  gone"**: a crash, the host went to sleep, a network partition.

`done` and `error` are final. A later message reopens the run (state
`running`) and records a `reopened` event, because people resume sessions.

A timer wheel inside the server re-checks open runs (roughly every 1 s against
each run's deadline), so the derived states change within seconds of their
threshold. Every state change is stored as an event, which gives the state
timeline in the UI for free.

---

## 7. Alerting

### 7.1 Rules

Rules live in the TOML config (`[[rules]]`), are reloaded when the file
changes, and are shown in the UI. Editing them in the UI is a later milestone.

```toml
[[rules]]
name = "agent needs me"
match = { source = "claude-code" }       # glob on source; also run = "...", attrs.key = "value"
when  = { state = ["needs_input"] }
for   = "30s"                            # debounce: answer within 30 s and no ping
notify = ["phone", "browser"]
priority = "high"

[[rules]]
name = "run went quiet"
when = { state = ["silent", "lost"] }
for  = "0s"
notify = ["phone"]

[[rules]]
name = "loss blew up"
match = { source = "train-*" }
when  = { metric = "loss.*", nan = true }
notify = ["phone"]

[[rules]]
name = "training stalled"
when  = { metric = "step", flat_for = "10m" }   # no change for 10 min
notify = ["phone"]

[[rules]]
name = "vram near full"
when  = { metric = "gpu_mem_gb", op = ">", value = 23.0, for = "2m" }
notify = ["browser"]
```

Condition types: **state** (in a set, for at least a duration), **threshold**
(`op`/`value`/`for`), **nan** (any non-finite value), **flat_for** (the value
hasn't changed by more than `epsilon` in the window), **absent** (no point for
the metric in the window). Metric conditions are checked when points arrive
and by the timer wheel, against a small in-memory window per series. They
never query storage.

### 7.2 Alert lifecycle

`pending` (condition true, still inside `for`) → `firing` (notify) →
`resolved` (condition false; a resolve notice is optional per rule).
- **Dedupe:** at most one open alert per `(rule, run)`.
- **Repeat:** re-notify every `repeat` (default off; for example `30m` for
  needs_input).
- **Ack:** acknowledging stops repeats until the alert resolves.
- **Mute:** per run or per source, for a duration.
- Every transition is stored as an event and pushed over SSE.

### 7.3 Channels

```toml
[channels.phone]
type = "ntfy"
url = "https://ntfy.sh"           # or a self-hosted ntfy
topic = "dash-<random>"
token = "env:NTFY_TOKEN"          # values can point to environment variables

[channels.slack]
type = "webhook"
url = "env:SLACK_WEBHOOK_URL"
body = "slack"                     # built-in templates: json | slack | discord; or a custom template

[channels.browser]
type = "browser"                   # SSE + the browser Notification API while a tab is open
```

ntfy messages carry a title, priority, tags and a **click URL** that opens the
run's page. Sends retry (3 attempts with backoff), and failures are recorded
as events. Web Push for closed tabs is a later milestone.

---

## 8. Storage

### 8.1 Engine

**fjall** (an embedded key-value store in pure Rust, optimized for heavy
writes) behind a `Store` trait, so it can be swapped (redb, SQLite) without
touching the rest of the code. JSON documents for anything without a fixed
shape; fixed binary keys only where reads need to be fast.

### 8.2 Keyspaces

All integers are big-endian so keys sort correctly.

| Keyspace | Key | Value |
|---|---|---|
| `meta` | name | storage schema version, ID counters, instance_id |
| `runs` | `run_id u64` | JSON: source, run, parent, attrs, state, state_since, first_seen, last_seen, last_msg_recv, expect, silent_after |
| `run_names` | `source \0 run` | `run_id` |
| `series` | `series_id u64` | JSON: run_id, name, first/last ts, count, last value |
| `series_names` | `run_id \| name` | `series_id` |
| `points` | `series_id \| ts i64` | `f64` + optional step (8 or 16 bytes) |
| `roll_10s`, `roll_1m`, `roll_1h` | `series_id \| bucket_ts` | count, sum, min, max, first, last, first_step, last_step |
| `events` | `run_id \| ts \| seq u32` | JSON document |
| `alerts` | `alert_id` | JSON |
| `relay_hwm` | `relay_id` | last seq accepted |

When two points in one series share a timestamp, the later one is moved
forward 1 µs.

### 8.3 Rollups

Updated as points are written: the bucket currently being filled is kept in
memory per series and resolution, and flushed when it closes or every 5 s. On
startup the open buckets are rebuilt from raw points. A query picks the
coarsest resolution that still gives at least `points` buckets across the
requested range, so a chart covering a month reads about 720 one-hour buckets,
not millions of points.

**Step-axis queries** read raw points and bucket them by step range on the fly
(min/max/avg). That's fine up to a few million points per series. Step-indexed
rollups can be added if it becomes slow (benchmarked with criterion).

### 8.4 Retention

Settings per keyspace: raw points 30 days, 10 s rollups 30 days, 1 min
rollups 180 days, 1 h rollups and events: keep. Runs are never deleted
automatically; there's an explicit delete in the UI and API. A background task
removes expired data in small key-range batches, gently on disk.

### 8.5 Backup

`dash backup <dest>` takes a consistent snapshot while the server is running.
Copying the data directory while the server is stopped also works.

---

## 9. Single instance

On `dash serve`:
1. Take an **exclusive OS-level lock** (`fs4`) on `<data_dir>/dash.lock`. The
   OS releases it if the process dies, so there are no stale locks. Then write
   `{pid, port, started, version, instance_id}` into it.
2. If the lock is already held: read the file and exit with
   `dash is already running on this data dir (pid 1234, port 7700, since …)`.
3. Before binding the port: `GET http://<bind>:<port>/api/health`. If a dash
   answers (a different data directory, same port), exit with its
   `instance_id` and `data_dir`. If something else holds the port, report the
   bind error clearly.

`dash relay daemon` does the same with `<state_dir>/relay.lock`.

---

## 10. Config and auth

One TOML file (`dash.toml`; path from `--config` or `DASH_CONFIG`), with every
key also settable through environment variables `DASH_<SECTION>__<KEY>`
(figment). Secrets can be written as `env:NAME` or `file:/run/secrets/x`.

```toml
[server]
bind = "127.0.0.1:7700"
data_dir = "./data"
public_url = "http://pc.tailnet:7700"     # used in alert click links

[auth]
# tokens are generated on first start if missing, saved in data_dir/tokens.toml, and printed once
ingest_tokens = ["env:DASH_INGEST_TOKEN"]
ui_token = "env:DASH_UI_TOKEN"

[retention]
points_raw = "30d"
```

- **Ingest** needs `Authorization: Bearer <ingest token>`. A token can be
  limited to source globs.
- **UI and API reads**: a login page swaps the UI token for an HttpOnly
  cookie. The API also accepts the bearer token.
- If the server binds only to loopback with `auth.disabled = true`, no auth
  is needed (for local development). On any non-loopback bind, including
  inside Docker, auth is mandatory, and tokens are generated if missing.
- No TLS built in: put it behind a reverse proxy or Tailscale. Documented,
  not built.

---

## 11. OTLP input (milestone M5, optional)

`POST /v1/metrics` and `POST /v1/logs` (OTLP/HTTP, protobuf and JSON). gRPC on
4317 behind a cargo feature flag. Only the proto types from
`opentelemetry-proto` are used, not the SDK.

Mapping at the edge:
- **Run** = resource attributes. `service.name` → source. `session.id`, then
  `service.instance.id`, then a hash of the resource → run. All resource
  attributes go into run attrs.
- **Gauge** → one point per data point. **Sum**: cumulative sums are turned
  into per-interval increases with reset detection and stored as both
  `<name>` (running total) and `<name>.rate`. Delta sums are stored directly.
  **Histograms**: store `count`, `sum`, and p50/p90/p99 estimated from the
  buckets as separate series.
- **Data point attributes**: series name = `name{k=v,…}` with sorted keys,
  capped at 64 series per run per metric name. Anything over the cap is
  combined into `name{_overflow}` and a warning event is recorded.
- **Log records** → events (body → `msg`, attributes → `attrs`, severity →
  `level`). A log record with `event.name = "agent.state"` and a `state`
  attribute becomes a state message.
- **Claude Code** built-in telemetry (`claude_code.*` metrics and events) is
  matched to the hook-created run through `session.id`, so tokens and cost
  appear next to the hook-driven state.

---

## 12. UI

React + Vite + TypeScript, TanStack Query for data fetching, uPlot through a
thin wrapper, Tailwind. Built into the binary with `rust-embed`. Live updates
over one SSE connection. Usable on a phone.

- **Overview**: a **"Needs you"** strip at the top (needs_input, error,
  silent, lost; oldest first, with how long it has been waiting). Below it,
  active runs grouped by source: a state badge, how long in that state, last
  seen, and a sparkline of one pinned metric. Finished runs are collapsed.
- **Run page**: attrs, a state timeline bar, a parent/child tree, a grid of
  charts for every series (time or step axis, EMA smoothing slider, log
  scale, zoom and pan with linked crosshairs), an event log with filters, and
  alerts for this run.
- **Compare**: pick runs (filter by source and attrs) and overlay a metric.
- **Alerts**: firing, pending and history, with ack and mute.
- **Settings**: tokens (show and rotate), rules (read-only in v1), channels
  (send a test notification), relay stats.

---

## 13. Leaving room for control (not v1)

To answer prompts from the dashboard later: the relay daemon keeps a
long-lived connection to the server (SSE or a WebSocket) and receives
commands for runs it owns. `relay run` would write them to the child's stdin;
Claude Code would need a hook or channel that accepts input. The protocol
already marks which relay owns a run (`id` prefix), so nothing in v1 needs to
change.

---

## 14. Open questions

1. Does Claude Code's Bash tool pass a custom environment variable such as
   `DASH_RUN` through to the programs it starts, or do we need the hook to
   write a session file (cwd → session) that `relay run` looks up?
2. Exact Claude Code `Notification` type values (permission vs idle prompt) in
   the current version.
3. Rules in TOML only, or also editable in the UI and stored in the database?
   (v1 plan: TOML.)
4. Should `idle` (agent finished its turn) alert by default, or only after a
   longer `for`?
5. Do we want a tiny Python client (standard library only), or is "write
   JSONL, let the relay handle it" enough?
6. Is fjall acceptable given that its file format may still change between
   major versions? (We control upgrades with `dash backup` plus a schema
   version in `meta`.)

---

## 15. Code layout

```
dash/
  Cargo.toml                 # workspace
  crates/
    dash-proto/              # envelope types, loose parsing, flattening, timestamp parsing, validation (serde)
    dash/                    # the binary (clap)
      src/serve/             # axum routes, SSE hub, run state + timer wheel, alert engine, channels
      src/store/             # Store trait, fjall implementation, rollups, retention
      src/relay/             # daemon, run, watch, send, hook, spool, cursors, shipper
      src/otlp/              # (M5) OTLP decode + mapping
  web/                       # React app (Vite); built into the binary
  docs/
  Dockerfile
  docker-compose.yml         # dash + optional ntfy
  decisions.md
```

Main crates: tokio, axum, tower-http, serde, serde_json, clap, figment, fjall,
fs4, notify, reqwest (rustls), tracing, rust-embed, thiserror/anyhow. Later:
prost, opentelemetry-proto, tonic (feature-gated). Benchmarks with criterion.

**Docker:** a multi-stage build. A Node stage builds `web/`, a Rust stage
builds a static musl binary with the UI built in, and the final image is
distroless/static, running as a non-root user. `VOLUME /data`, `EXPOSE 7700`,
and `HEALTHCHECK CMD ["/dash","health"]`. Images for amd64 and arm64.

---

## 16. Milestones

| # | Scope | Done when |
|---|---|---|
| **M0** | Workspace, `dash serve` with the lock and health check, config and auth skeleton, embedded placeholder UI, Dockerfile and compose, CI build | `docker compose up` serves the page; a second `dash serve` refuses to start with a clear message |
| **M1** | dash-proto, ingest endpoint, fjall store (runs, series, points, events), state machine with silent/lost, query endpoint (raw points), SSE, UI overview and run page with live charts | `curl` metrics in and watch a chart update live; kill a producer and see it go `lost` |
| **M2** | Relay: send, run, watch, daemon, spool, cursors, duplicate removal; hook + install-hooks for Claude Code | A training script writing JSONL plus a Claude Code session both show up; a server restart loses nothing |
| **M3** | Alert engine (state, threshold, nan, flat_for, absent), ntfy, webhook and browser channels, alerts page, ack and mute | Phone ping when an agent has waited 30 s for permission |
| **M4** | Rollups, retention, compare view, smoothing, step axis at scale, criterion benchmarks | A month-long chart loads in < 200 ms |
| **M5** | OTLP/HTTP ingest of metrics and logs, mapping to Claude Code telemetry | Claude Code's native tokens and cost appear on its run page |
| Later | Rules editable in the UI, Web Push, control channel, OTLP export, Python client | — |
