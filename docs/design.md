# dash — design

A self-hosted dashboard for coding agents and the programs they spawn. Agents
and processes push small JSON messages (stats, state changes, logs). dash
stores them, graphs every metric over time, tracks each run's state, and
alerts a human when something needs attention: an agent waiting for input, a
run that went silent, a training loss that turned NaN.

Status: draft v0.2, 2026-11-23. Wire types: `crates/dash-proto` (source of truth).

---

## 1. Goals and non-goals

**Goals**
- One binary, one Docker image, runnable anywhere. No OS-specific APIs. The
  same binary runs natively on Windows, macOS and Linux.
- A **simple, strictly typed JSON protocol**, defined in Rust
  (`crates/dash-proto`), that a bash one-liner can still speak. Every metric
  sample is kept, not aggregated away. Times are never ambiguous numbers.
- **Runs and state come first**: each agent session or job is a run with a
  state (running, idle, needs_input, error, done), and the server works out
  silent and lost runs.
- Graphs over time *or* over step, live updates over WebSocket, comparing
  runs, **progress bars with projected finish times**.
- Every run knows its **owner** (the agent or job that launched it), and
  "everything spawned by X" is an indexed query.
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
| **run** | One instance of a source: an agent session, a training run, a process invocation. Identified by `(source, run)`. Has a state, schemaless `attrs` (a JSON object, merged on update), optional `owner` (parent) run, timestamps and an expected heartbeat interval. |
| **series** | One metric within one run: `(source, run, name)`, for example `train-seg / seg-2026-11-23a / loss.train`. Points are `(ts, n, step, f64)`, where `n` is the run's metric-message counter (§3.4). |
| **event** | A timestamped JSON document attached to a run: a log line, a tool call, a state change, an alert. Schemaless. |
| **state** | The run's current lifecycle state (§6). |
| **progress** | A named bar in a run (`epoch 15/30`), with a server-estimated rate and ETA (§6a). |
| **rule / alert** | A rule matches runs and a condition. An alert is one rule firing for one run (§7). |

**Deliberate choice: attributes attach to runs and events, not to series.**
There are no per-point labels. A series is just a metric name inside a run.
This sidesteps the cardinality problem completely (no exploding label sets)
and matches how runs are looked at: "this run's loss", compared across runs
that share attrs such as `lr=3e-4`. Per-point labels can come later if a real
need shows up.

---

## 3. Wire protocol v1

**The source of truth is Rust code: [`crates/dash-proto`](../crates/dash-proto/src/lib.rs).**
`ingest.rs` defines what producers send, `live.rs` the WebSocket API,
`names.rs` and `time.rs` the identifiers and time types. This section is a
readable summary and must follow the code. A JSON Schema can be generated
from the types later for people writing producers in other languages.

Encoding is JSON. RON was considered for its type system, but it has **no
built-in date or duration type either**, and almost nothing outside Rust can
write it, which would rule out `echo`/`printf` from bash. JSON with strict
types for time solves the actual problem:

- **Timestamps are always RFC 3339 strings with an offset**:
  `"2026-11-23T10:00:00.123Z"`. Numbers and strings with no offset are
  rejected. No guessing of seconds vs milliseconds, ever. Missing → the time
  the server received the message.
- **Durations are always strings with units**: `"250ms"`, `"30s"`,
  `"1h 30m"`. Bare numbers are rejected.
- Unknown fields are rejected (typos fail loudly). Unknown `kind`s are
  rejected.
- NaN and infinities, which JSON can't carry, are the strings `"NaN"`,
  `"Inf"`, `"-Inf"`.

### 3.1 Message

```jsonc
{
  "kind": "metric",                // metric | state | event | heartbeat | run | progress
  "run": "train-seg/seg-2026-11-23a", // "source/run"; source is [A-Za-z0-9._-]{1,64}
  "owner": "claude-code/8c1e…",    // the run that launched this producer (see 3.3); null/missing = a person
  "ts": "2026-11-23T10:00:00.123Z",  // optional
  "seq": 1042,                     // optional; set by the relay, used to drop duplicates
  // ...fields for the kind
}
```

The request body of `POST /api/v1/ingest` is a `Batch`
(`{"v":1, "origin":{relay, host, pid, version}, "messages":[…]}`), a single
message, or NDJSON (one message per line).

### 3.2 Kinds

| kind | fields | example |
|---|---|---|
| `metric` | `step?`, `values: {name: number \| bool \| "NaN"…}` | `{"kind":"metric","run":"t/a","step":4200,"values":{"loss.train":0.31,"lr":3e-4}}` |
| `state` | `state: running \| idle \| needs_input \| error \| done`, `reason?` | `{"kind":"state","run":"claude-code/x","state":"needs_input","reason":"Permission: Bash(cargo build)"}` |
| `event` | `level?` (trace…error, default info), `name?`, `msg?`, `attrs?` (any JSON) | `{"kind":"event","run":"claude-code/x","name":"tool_use","msg":"Edit src/main.rs","attrs":{"tool":"Edit"}}` |
| `heartbeat` | `expect?: duration`, `alive?: bool` | `{"kind":"heartbeat","run":"t/a","expect":"30s","alive":true}` |
| `run` | `title?`, `attrs?` (JSON Merge Patch, `null` deletes), `expect?`, `silent_after?` | `{"kind":"run","run":"t/a","attrs":{"lr":3e-4,"git":"80090b7"}}` |
| `progress` | `name`, `current`, `total?`, `unit?`, `within?` | `{"kind":"progress","run":"t/a","name":"epoch","current":15,"total":30}` |

Metric names are dotted (`loss.train`), with segments of `[A-Za-z0-9_-]`. On
the wire, values are flat: nesting is a loose-mode convenience (§5.5).

### 3.3 Owner (parent)

Every message carries `owner`: the run that launched the producer, or
nothing if a person did. **The relay decides it once, when it starts**, and
stamps it on everything it sends. In priority order:

1. `--owner source/run` on the command line;
2. `DASH_OWNER`, inherited from the environment;
3. `owner` in the relay config, or for a watched path, in that path's config;
4. otherwise none.

`dash relay run` exports `DASH_OWNER=<its own run>` to the process it wraps,
so anything that process starts through the relay chains correctly:
agent → training script → its eval subprocess. For Claude Code, the
`SessionStart` hook appends `export DASH_OWNER=claude-code/<session_id>` to
`$CLAUDE_ENV_FILE`, which Claude Code sources before each Bash command (to
verify), so every program an agent starts knows its owner without the agent
having to do anything.

The server takes **the first owner seen for a run as its parent**. A
different owner arriving later is recorded as an event, and the parent stays.

### 3.4 Step

A metric message's `step` is the x-value for step-axis charts. **When it is
missing, the server uses `n`, the count of metric messages received for that
run so far** (0, 1, 2, …). So every point has a step, and it only ever
increases. `n` is always stored alongside an explicit step, so both axes are
available. Notes:
- `n` is counted **per run**, not per source, so each run's chart starts at 0.
- Only `metric` messages count. Events and heartbeats would otherwise make
  the step jump.
- Messages dropped before reaching the server (§5.3: queue full) leave no
  gap in `n`; the relay reports drops as an event instead.

### 3.5 Delivery

At-least-once. The relay numbers messages per relay instance (`seq`) and
sends batches in order. The server keeps a **high-water mark per
`origin.relay`** and drops any message at or below it, so relay traffic is
deduplicated exactly. Messages without `seq` are never deduplicated.

---

## 4. Server HTTP API

All under `/api/v1`. JSON responses. Auth in §10.

| Method & path | Purpose |
|---|---|
| `POST /ingest` | Ingest a `Batch`, a single message, or NDJSON. Returns `{accepted, rejected:[{index, error}]}`. One bad message does not fail the batch. |
| `GET /runs?source=&state=&active=&owner=&descendants_of=` | List runs with their current state, last-seen time, attrs and progress. `owner` = direct children, `descendants_of` = the whole subtree; both use the owner index (§8.2). |
| `GET /runs/{run_id}` | One run, including children and series names. |
| `GET /runs/{run_id}/events?from=&to=&level=&name=&limit=` | Events, newest first, paged. |
| `GET /query?series=ID,ID&from=&to=&x=time\|step&points=1500` | Chart data in columns (uPlot-friendly): `{x:[], series:[{id, min:[], max:[], avg:[], last:[]}]}`. The server picks raw points or a pre-computed rollup so each series returns about `points` buckets. |
| `GET /ws` | **WebSocket live API** (types in `dash-proto/src/live.rs`). The client sends `subscribe`/`unsubscribe` with a topic: `runs` (with a filter), `run`, `series`, `alerts`. The server answers with a `snapshot`, then pushes `run`, `event`, `points` and `alert` updates, with no polling. Also `ack_alert` and `ping`. Browser auth uses the session cookie; other clients send `Authorization`. Tokens never go in the URL. |
| `GET /rules`, `GET /alerts?state=`, `POST /alerts/{id}/ack`, `POST /runs/{id}/mute` | Alerts (§7). |
| `GET /api/health` | `{app:"dash", version, instance_id, data_dir, uptime}`. Used by the single-instance check, Docker's healthcheck and the relay. No auth. |
| `POST /v1/metrics`, `POST /v1/logs` (root, not under `/api/v1`) | OTLP/HTTP ingest (milestone M5, §11). |

Internally a run is identified by a `run_id` (u64). In the API and UI the
readable `source/run` pair also works.

WebSocket rather than SSE: subscriptions change as the user navigates
(open a run, add a chart) without reconnecting, acks travel on the same
connection, and it is the channel the relay will later use for streaming
ingest and control (§13). The server sends a ping every 20 s and drops slow
clients (bounded per-connection queue; a dropped client re-subscribes and
gets a fresh snapshot).

---

## 5. Relay

`dash relay …` sits between producers and the server. Its job is that
**producers write a line to a file or a pipe and never think about the
network**.

### 5.1 Modes

| Command | What it does |
|---|---|
| `dash relay daemon` | Long-running relay for one machine. Watches the paths in its config, listens on UDP `127.0.0.1:7701` and a local HTTP port `127.0.0.1:7702`, collects queued hook messages, and sends everything to the server. One per machine, protected by its own lock. |
| `dash relay run [--source S] [--run R] [--owner O] [--expect 30s] [--parse-stdout] -- <cmd…>` | Wraps a process. Sends `run` with the command line, cwd, host and git commit if present, then `state: running`. Heartbeats with `alive` from watching the child. On exit: `done` (exit 0) or `error`, with the exit code and the last ~50 lines of stderr as an event. With `--parse-stdout`, stdout lines are read in loose mode (§5.5) and still passed through to the terminal; stderr is always scanned for progress bars. Exports `DASH_OWNER=<this run>` and `DASH_RELAY=<relay address>` to the child, so whatever it starts through the relay gets this run as its owner (§3.3). Works without a daemon (it sends on its own) or through one if present. |
| `dash relay watch <path…>` | Watch files or directories of JSONL in the foreground, without a daemon. |
| `dash relay send [--run S/R] [--metric k=v…] [--progress name=cur/total] [--state S] [--msg …] [--step N]` | Send one message from a shell: `dash relay send --run t/a --metric loss=0.3 --step 10`. Picks up `DASH_OWNER`. |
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
- Each path gets its own settings (source, run template, owner, format):
  see §5.5.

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
| `SessionStart` | `run` (source `claude-code`, run = `session_id`, attrs: cwd, model if present, transcript path), `state: running`; appends `export DASH_OWNER=claude-code/<session_id>` to `$CLAUDE_ENV_FILE` (§3.3). Owner of the session itself = `DASH_OWNER` if Claude Code was launched under another run |
| `UserPromptSubmit` | `state: running` |
| `PreToolUse` / `PostToolUse` | `event` (name `tool_use`, the tool's name, a short summary of its input, duration if known); metric `tools.calls` (counter); `state: running` if not already |
| `PermissionRequest`, `Notification` (permission prompt) | `state: needs_input`, reason = the notification message |
| `Notification` (idle prompt) | `state: idle`, reason = message |
| `Stop` | `state: idle` (the agent finished its turn and is waiting for you) |
| `SubagentStart` / `SubagentStop` | a child run (`owner` = session), `running` → `done` |
| `SessionEnd` | `state: done` |

Exact event names, the Notification `type` values and `CLAUDE_ENV_FILE`
behaviour need checking against the current hooks reference when
implementing.

### 5.5 Loose mode

Loose mode turns lines that programs already write (JSON, `key=value`,
plain text, progress bars) into protocol messages, so most scripts need no
changes and no library. It applies to watched files, `relay run` stdout and
stderr, and stdin. Configured per input:

```toml
[[relay.watch]]
path     = "~/prog/adfucker/runs/*/metrics.jsonl"   # glob; new files are picked up
source   = "train-seg"
run      = "{parent_dir}"     # template: {stem} {file} {parent_dir} {date} {host}
owner    = "claude-code/…"    # optional; usually comes from DASH_OWNER instead (§3.3)
format   = "auto"             # json | logfmt | text | tqdm | auto
ts_field = "ts"               # default aliases: ts, time, timestamp
ts_unit  = "s"                # ONLY for files with numeric timestamps: s | ms | us | ns. No guessing.
step_field = "step"           # default aliases: step, global_step, iter, iteration
strings  = "attrs"            # what plain string fields become: attrs | event | ignore
allow_override = false        # let lines set "source"/"run" themselves (one file, many runs)

[[relay.watch.progress]]      # explicit progress pairs, on top of the automatic X / X_total rule
name = "epoch"; current = "epoch"; total = "epochs"

[[relay.watch.extract]]       # for text lines: named groups become fields
regex = 'Epoch (?P<epoch>\d+)/(?P<epochs>\d+)'
```

#### Formats

| format | a line looks like | how it is read |
|---|---|---|
| `json` | `{"step":10,"loss":0.31,"phase":"warmup"}` | one JSON object per line; types as written |
| `logfmt` | `step=10 loss=0.31 phase=warmup msg="saved ckpt"` | `key=value` pairs, quotes allowed. logfmt has no types, so values that parse as numbers or `true`/`false` become numbers or bools; everything else is a string |
| `text` | `ERROR cuda out of memory` | becomes an event with `msg` = the line. A leading `TRACE`/`DEBUG`/`INFO`/`WARN`/`WARNING`/`ERROR` word (any case, optionally in brackets) sets the level. `extract` regexes are tried; their named groups become fields, read as in logfmt |
| `tqdm` | `train:  45%\|████▌     \| 450/1000 [00:10<00:12, 42.1it/s]` | built-in parser for tqdm and similar bars: progress with name = the description before `:` (or `progress`), current 450, total 1000, unit `it` |
| `auto` (default) | any of the above | per line: starts with `{` → json; matches the tqdm shape → tqdm; is entirely `key=value` pairs → logfmt; otherwise text |

On stderr (`relay run`), `\r` also ends a line, so progress bars that redraw
in place are read on every update, and only the last update in each 250 ms
window is kept.

#### Turning fields into messages

After parsing, a line is a flat or nested set of fields. Fields are used in
this order:

1. **Reserved fields** (names configurable, defaults above): `ts`, `step`,
   `state` (+ `reason`), `msg` (+ `level`), and `source`/`run` only if
   `allow_override`. They are taken out before anything else.
2. **Timestamp**: an RFC 3339 string is used as is. A number is used only if
   `ts_unit` is set; otherwise the field is ignored, the read time is used,
   and a warning is counted. A missing timestamp means the time the line
   was read.
3. **Numbers** → metric values. **Bools** → 0/1. Strings `NaN`/`nan`/`inf`/
   `-inf` → non-finite values. In JSON, numeric-looking strings (`"0.31"`)
   stay strings, because JSON has real types; in logfmt and regex captures
   they become numbers.
4. **Nesting** is flattened with `.`: `{"loss":{"train":0.3}}` → `loss.train`.
   Arrays of numbers → `name.0` … `name.15`; longer arrays and other arrays
   are ignored (and counted). `null` is ignored.
5. **Names** are cleaned up to valid metric names: `/` → `.` (so
   TensorBoard-style `val/loss` keeps its hierarchy), other invalid
   characters → `_`, repeated dots collapsed.
6. **Strings**, per `strings`:
   - `attrs` (default): merged into the run's attrs. A value that changes
     (`phase: warmup → train`) is also recorded as an `attr_changed` event,
     so it shows on the run's timeline.
   - `event`: the line becomes an event with the strings as its attrs.
   - `ignore`: dropped (counted).
7. **Progress**: a numeric field `X` together with `X_total` or `total_X`
   becomes a progress bar `X` (`{"epoch":15,"epoch_total":30}`). So do the
   explicit `[[progress]]` pairs. Both fields are still recorded as metrics
   too.

One line produces up to five messages, all with the same `ts`, in this
order: `run` (attrs), `state`, `metric`, `progress`, `event`.

| line | messages |
|---|---|
| `{"step":10,"loss":0.31}` | metric `{step:10, values:{loss:0.31}}` |
| `step=10 loss=0.31 phase=warmup` | run `{attrs:{phase:"warmup"}}`, metric `{step:10, values:{loss:0.31}}` |
| `{"epoch":15,"epoch_total":30,"val":{"loss":0.42}}` | metric `{values:{epoch:15, epoch_total:30, val.loss:0.42}}`, progress `{name:epoch, current:15, total:30}` |
| `{"state":"error","msg":"OOM"}` | state `error` (reason `OOM`), event `{level:error, msg:"OOM"}` |
| `WARN lr schedule clipped` | event `{level:warn, msg:"WARN lr schedule clipped"}` |
| `eval: 12%\|█  \| 120/1000 [..]` | progress `{name:eval, current:120, total:1000, unit:it}` |

#### Errors

Lines that can't be parsed, ignored fields and dropped values are counted per
input. The relay reports the counts, plus up to 3 sample lines per input per
minute, as `warn` events on its own run `dash-relay/<host>`. Lines over 1 MiB
are cut off at 1 MiB and recorded as an error. A bad line never stops the
input.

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

## 6a. Progress and projected finish times

A run can have any number of named progress bars, from `progress` messages
or picked up in loose mode (`X` + `X_total` fields, `[[progress]]` pairs,
tqdm-style bars on stderr). Each bar's `current` is also stored as the
series `progress.<name>`, so it can be charted like any metric.

**Estimating the rate.** The server keeps the last ~50 `(time, current)`
updates per bar and fits a weighted linear regression over the most recent
window (the last 10 minutes or 20 updates, whichever covers more), with
more recent updates weighted more. This follows a run that speeds up or
slows down without jumping around on every update.
- `rate` = the slope (units per second).
- `eta = now + (total - current) / rate`.
- `eta_spread` comes from the residuals of the fit: the ETA is likely within
  `eta ± eta_spread`.
- No ETA while there are fewer than 3 updates, the rate is <= 0, or there is
  no `total`.

**Nested bars.** A bar with `within = "epoch"` (for example `batch`)
refines its outer bar: the outer fraction becomes
`(epoch - 1 + batch / batches) / epochs`, assuming 1-based counting; a
`zero_based` flag on the bar switches that. The inner bar resets every
epoch, so its rate is estimated per outer step, and the overall ETA comes
from the outer bar's fraction-based rate.

**Resets.** If `current` goes down on a bar that has no `within` relation,
it is treated as a new pass: history is cleared and an event is recorded.

**In the UI:**
- Overview cards show the main bar (the first one declared, or the outermost
  one): `epoch 15/30 · 52% · ~42 min (±5) · done ≈ 14:20`.
- On the run page, each bar gets a chart of `current` over time with a
  **dashed projection line to `total`** and a shaded band for `eta_spread`.
  Metric charts can show the projected finish time as a vertical marker, so
  you can see where the loss curve is heading relative to the end.
- ETAs update live over the WebSocket.

**Alerts** can use progress: `flat_for` on `progress.epoch` covers "no
progress for 10 minutes". An `eta_after` condition ("projected finish later
than 06:00") is a later addition.

---

## 7. Alerting

### 7.1 Rules

Rules live in the TOML config (`[[rules]]`), are reloaded when the file
changes, and are shown in the UI. Editing them in the UI is a later milestone.
The rules below ship as defaults, including **idle alerts for agents**.

```toml
[[rules]]
name = "agent needs me"
match = { source = "claude-code" }       # glob on source; also run = "...", attrs.key = "value"
when  = { state = ["needs_input"] }
for   = "30s"                            # debounce: answer within 30 s and no ping
notify = ["phone", "browser"]
priority = "high"

[[rules]]
name = "agent finished its turn"
match = { source = "claude-code" }
when  = { state = ["idle"] }
for   = "30s"                            # same debounce: if you reply quickly there's no ping
notify = ["phone", "browser"]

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
- Every transition is stored as an event and pushed over the WebSocket.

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
type = "browser"                   # WebSocket + the browser Notification API while a tab is open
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

**What fjall indexes.** fjall is an LSM tree: keys are kept **sorted**, so
looking up a key and scanning a key range or prefix are both efficient. The
key is, in effect, a primary index. There are **no secondary indexes**:
fjall doesn't look inside values. So we design keys for the queries we need
and keep secondary indexes as extra keyspaces, written in the **same atomic
write batch** as the main record so they can't drift. "All runs spawned by
X" is a prefix scan of `runs_by_owner` on X's ID, and "the whole subtree
under X" is a breadth-first walk of that same index. Neither reads anything
outside the answer.

### 8.2 Keyspaces

All integers are big-endian so keys sort correctly.

| Keyspace | Key | Value |
|---|---|---|
| `meta` | name | storage schema version, ID counters, instance_id |
| `runs` | `run_id u64` | JSON: source, run, title, owner, attrs, status, status_since, reason, first_seen, last_seen, last_msg_recv, expect, silent_after, metric counter `n`, progress bars |
| `run_names` | `source \0 run` | `run_id` |
| `runs_by_owner` | `owner_run_id \| first_seen \| run_id` | (empty): index for children and subtrees |
| `runs_by_source` | `source \0 first_seen \| run_id` | (empty): index for listing a source's runs newest first |
| `series` | `series_id u64` | JSON: run_id, name, first/last ts, count, last value |
| `series_names` | `run_id \| name` | `series_id` |
| `points` | `series_id \| ts i64` | `n u64`, `f64` value, explicit step `f64` if sent (16 or 24 bytes) |
| `roll_10s`, `roll_1m`, `roll_1h` | `series_id \| bucket_ts` | count, sum, min, max, first, last, first_step, last_step |
| `events` | `run_id \| ts \| seq u32` | JSON document |
| `alerts` | `alert_id` | JSON |
| `relay_hwm` | `relay_id` | last seq accepted |

Runs that aren't finished are also kept in memory (state machine, timer
wheel, progress estimates), so the overview and "Needs you" never touch
disk. Filters on attrs (`lr = 3e-4`) narrow the candidates by index first
(source, owner), then check attrs in memory. That's fine up to around 100k
runs; an attr index can be added if that's ever too slow.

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
over one WebSocket connection. Usable on a phone.

- **Overview**: a **"Needs you"** strip at the top (needs_input, error,
  silent, lost; oldest first, with how long it has been waiting). Below it,
  active runs grouped by source and nested under their owner: a state badge,
  how long in that state, last seen, the main progress bar with ETA (§6a),
  and a sparkline of one pinned metric. Finished runs are collapsed.
- **Run page**: attrs, a state timeline bar, the owner chain and child tree,
  progress bars with projection charts, a grid of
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
long-lived WebSocket to the server (also used for streaming ingest) and
receives commands for runs it owns. `relay run` would write them to the child's stdin;
Claude Code would need a hook or channel that accepts input. The protocol
already records which relay sends for a run (`origin.relay`), so nothing in
v1 needs to change.

---

## 14. Open questions

1. Check that `$CLAUDE_ENV_FILE` written by a `SessionStart` hook reaches
   every Bash command Claude Code runs (including subagents, and resumed
   sessions), and the exact `Notification` type values. Fallback if not: the
   hook writes `cwd -> session` to a file the relay looks up.
2. `n` counts metric messages **per run**. Is per run right, or did you mean
   per source (counting across runs)?
3. Is fjall acceptable given that its file format may still change between
   major versions? (We control upgrades with `dash backup` plus a schema
   version in `meta`.)
4. Should the default `idle` debounce for agents be 30 s, the same as
   `needs_input`?

Settled: rules stay in TOML for v1; no Python client (write JSONL or
logfmt, or use `dash relay send`); idle alerts are on by default.

---

## 15. Code layout

```
dash/
  Cargo.toml                 # workspace
  crates/
    dash-proto/              # SOURCE OF TRUTH for wire types: ingest.rs, live.rs (WebSocket), names.rs, time.rs
    dash/                    # the binary (clap)
      src/serve/             # axum routes, WebSocket hub, run state + timer wheel, progress/ETA, alert engine, channels
      src/store/             # Store trait, fjall implementation, rollups, retention
      src/relay/             # daemon, run, watch, send, hook, loose-mode parsers, spool, cursors, shipper
      src/otlp/              # (M5) OTLP decode + mapping
  web/                       # React app (Vite); built into the binary
  docs/
  Dockerfile
  docker-compose.yml         # dash + optional ntfy
  decisions.md
```

Main crates: tokio, axum (with ws), tower-http, serde, serde_json, jiff
(timestamps), humantime (durations), clap, figment, fjall, fs4, notify,
regex, reqwest (rustls), tracing, rust-embed, thiserror/anyhow. Later:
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
| **M1** | dash-proto (started), ingest endpoint, fjall store (runs, series, points, events, owner index), state machine with silent/lost, progress with ETA, query endpoint (raw points), WebSocket live API, UI overview and run page with live charts and progress bars | `curl` metrics in and watch a chart update live; a progress bar shows an ETA; kill a producer and see it go `lost` |
| **M2** | Relay: send, run, watch, daemon, loose mode (json, logfmt, text, tqdm), owner propagation, spool, cursors, duplicate removal; hook + install-hooks for Claude Code | A training script writing JSONL plus a Claude Code session both show up, the script nested under the session that started it; a server restart loses nothing |
| **M3** | Alert engine (state, threshold, nan, flat_for, absent), ntfy, webhook and browser channels, alerts page, ack and mute | Phone ping when an agent has waited 30 s for permission, or finished its turn |
| **M4** | Rollups, retention, compare view, smoothing, step axis at scale, criterion benchmarks | A month-long chart loads in < 200 ms |
| **M5** | OTLP/HTTP ingest of metrics and logs, mapping to Claude Code telemetry | Claude Code's native tokens and cost appear on its run page |
| Later | Rules editable in the UI, Web Push, control channel, streaming ingest over WebSocket, OTLP export, JSON Schema generated from dash-proto | — |
