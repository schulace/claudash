# Decisions

High-level decisions for claudash, newest last. Details in `docs/design.md`.

- **2026-11-22: Build from scratch.** We looked at the existing tools (disler's
  observability, Claude-Code-Agent-Monitor, agents-observe, agent-deck,
  claude-squad, vibe-kanban). None takes arbitrary program stats as long-term
  time series and also alerts on agent state or silence.
- **2026-11-22: Rust server** (tokio + axum).
- **2026-11-22: React frontend** (Vite + TS, uPlot), built into the binary.
- **2026-11-22: JSON-first / schemaless storage.** No joins are needed, and a
  schema where every field is optional adds nothing. Plan: fjall KV behind a
  `Store` trait; fixed binary keys only for the fast metric-point path.
- **2026-11-22: One binary** (`claudash serve` + `claudash relay …`), with shared types
  in a `claudash-proto` crate. `claudash serve` refuses to start if another instance
  holds the data dir or answers on the port.
- **2026-11-23: OTLP is optional input, not the core protocol** (reverses the
  earlier "OTEL all the way"). OTEL is built for large-volume, pre-combined
  service telemetry. claudash needs every metric sample, per-run state and
  human-facing alerts. Our own simple JSON protocol is the core; OTLP/HTTP
  ingest is mapped into it at the edge (milestone M5).
- **2026-11-23: Attributes on runs, not series.** No per-point labels, so
  there is no cardinality blow-up. A series is `(source, run, metric name)`.
- **2026-11-23: No Windows-specific APIs**; must run unchanged in Docker.
- **2026-11-23: Wire types are defined in Rust** (`crates/claudash-proto`), not
  markdown. The design doc summarizes them and must follow the code.
- **2026-11-23: Stay on JSON, but strictly typed for time.** Timestamps are
  RFC 3339 strings with an offset, durations are strings with units, and
  numbers are rejected for both. No unit guessing. RON was rejected: it has
  no date or duration type either, and little outside Rust can write it.
- **2026-11-23: Implicit step.** A metric with no `step` uses `n`, the count
  of metric messages received for that run.
- **2026-11-23: Every message carries `owner`**, decided by the relay when
  it starts (flag > `CLAUDASH_OWNER` env > config). The first owner seen becomes
  the run's parent. Claude Code sessions pass it on through `CLAUDE_ENV_FILE`.
- **2026-11-23: WebSocket live API** (`/api/v1/ws`) replaces SSE:
  subscriptions can change on one connection, and it is the channel the
  relay will later use for streaming ingest and control.
- **2026-11-23: Progress bars with ETA** as a first-class message kind, plus
  detection in loose mode (`X`/`X_total`, tqdm).
- **2026-11-23: Secondary indexes are extra fjall keyspaces** written in the
  same atomic batch (`runs_by_owner`, `runs_by_source`).
- **2026-11-23: Alert rules in TOML for v1; idle alerts on by default; no
  Python client.**

Revisions (design v0.3):

- **2026-11-23: SQLite with JSONB documents and expression indexes
  replaces fjall** (fjall needed every index hand-written). Only features
  with a Postgres equivalent are used, so a Postgres backend can come later
  (see design §11.1). Document changes happen in Rust, never in SQL JSON
  functions.
- **2026-11-23: Field meaning is decided at the dashboard, in two layers.**
  Ingest rules: server-side, forward-only. Views: client-side, retroactive,
  display only. Raw lines are not stored, and stored data isn't
  reinterpreted in v1 (a migrate feature may come later). The relay only
  parses structure.
- **2026-11-23: No progress message kind.** Progress bars are views over
  ordinary series, computed in the browser (fraction, rate, ETA).
- **2026-11-23: One API, two transports.** Our own `Request` =
  `Query | Command` enums. Each query is implemented once
  (`run` + `watch`); HTTP `/rpc`, WebSocket `/ws` and NDJSON `/ingest` are
  thin adapters. GraphQL rejected as a poor fit; jsonrpsee was the
  runner-up. TS types generated with ts-rs.
- **2026-11-23: `level` is required on every message**, set by the relay
  (plain stdout → trace, plain stderr → warn, structured → info, explicit
  wins).
- **2026-11-23: logfmt is the hand-written format**; raw unix timestamps are
  allowed in record fields and interpreted by rules or views.
- **2026-11-23: Locks/leases on named resources** (shared or exclusive,
  ttl plus renewal, released when the holder run ends or is lost, fencing
  tokens, durable). Replaces ad hoc `gpu.lock` files.
- **2026-11-23: The message counter `n` is per run**, shared by all points of
  a message, so any series can be the x-axis for another.
- **2026-11-23: Default lease ttl is 5 minutes** (renewed every ttl/3),
  not 60 s: short ttls lose GPU leases on a paused or busy machine. Crashed
  holders are still freed when their run goes `lost`.

After the first build (2026-11-23):

- **Only an explicit `state` message reopens a done/error run.** Other
  messages after the end are stored without reopening.
- **`Acquire` with a `wait` that runs out returns the queued lease**, not an
  error, so the caller can cancel it by id.
- **`lost` only applies to runs with heartbeats, `expect`, or a reported
  `running`**, so idle agent sessions don't trip "run went quiet".
- **Default relay run title = script name + args**; the full command line
  stays in attrs.
- **Read-only queries for alert rules, mutes and attr indexes**; typed
  `ViewRemoved`/`Mute`/`Unmuted` updates; `last_seen_after` run filter;
  `AlertView.browser`; event names as constants in `api::events`.
- **Docker image**: a Bun stage builds the UI, a Rust musl stage builds the
  static binary with it embedded, and the result runs on distroless/static as
  non-root with `/data` as a volume.
- **2026-11-23: Projects.** A project id is the normalized git `origin`
  remote, else the normalized root directory (shared code in
  `claudash-proto/src/project.rs`). The relay detects it by reading `.git` files
  (no `git` process). The server inherits it down the owner chain. The user
  sets priorities (pinned/high/normal/low/hidden) on the server; they order
  "Needs you" and the overview. `hidden` also stops notifications, while
  alerts are still recorded. The UI drills down by project and by owner
  subtree, with URL state.
- **2026-11-23: Archive vs delete.** Archive hides a run or project but keeps
  its data. A reopening state message, or a new run in an archived project,
  brings it back automatically. Delete removes the data, after confirmation.
- **2026-11-23: Logs page** = events across all runs (`EventQuery.run`
  optional), with filters and a live tail.
- **2026-11-23: Process metrics travel on heartbeats** (`Heartbeat.stats`).
  They're stored as series but aren't activity, so silent detection still
  works. The relay samples the process tree with `sysinfo`, plus NVML for
  the GPU when present.
- **2026-11-23: MCP server for agents**, as Streamable HTTP at `/mcp` on
  the claudash server (the user's choice over local stdio). Read access plus
  safe actions (ack and mute alerts, archive runs) with a new agent token.
  "This project" is matched from the agent's `cwd` against known checkout
  roots. Progress/ETA is ported to Rust with golden cases generated from the
  TS implementation.
- **2026-11-23: First real deployment**: the Docker image runs in WSL's
  Docker (`docker compose up -d`, volume `claudash_claudash-data`), starting from an
  empty database. The dev data stays in the scratch directory. Settings
  specific to one machine (`CLAUDASH_PUBLIC_URL`) go in an uncommitted
  `claudash.env`. The image ships `/data` owned by `nonroot`, so a new volume is
  writable. Relays on Windows use `~/.cargo/bin/claudash.exe`.
- **2026-11-23: Renamed to claudash**: the binary, the crates
  (`claudash-*`), env vars (`CLAUDASH_*`), config folders, token prefixes,
  the cookie and the UI. It matches the repo, and `dash` clashed with the
  Almquist shell, which Git for Windows puts on PATH ahead of `~/.cargo/bin`.
- **2026-11-23: On Windows the server is a logon task, not Docker in WSL**:
  `scripts/windows-service.sh install`. Docker in WSL needed `hostAddressLoopback`
  for the PC to reach its own LAN address, needed WSL kept alive, and kept
  the data inside the vhdx. Natively it's one binary
  (`~/.cargo/bin/claudash.exe`, shared with the hooks), run by `conhost
--headless` with no window, restarted on failure. `update` renames the
  running exe to swap it. Docker stays the portable path for other machines.
- **2026-11-23: Projects continue when their id changes** (the user's
  design): the relay reports a location (`<host>:<root>`) with every
  project, and the server keeps a location → project map. A location
  reporting a new id (git init, a remote added, a remote renamed) merges
  the old project into the new one, and the old id becomes an alias. The
  relay reports facts and the server decides, so there's no "moved" message to
  lose. Projects without a remote are identified by location (host
  included, so equal paths on two machines stay apart). Claude Code
  sessions outside git use their start folder (`CLAUDE_PROJECT_DIR`), never
  home or `/`.
- **2026-11-23: A run that only holds locks ends when its last lease is
  released** (the user's call). Scripts that only `relay acquire` and
  `release` (adfucker's `with_gpu_lock`) otherwise left runs "running"
  forever, and once `acquire` described the holder they'd have gone `lost`
  and alerted. Expiry still leads to `lost`, because a job that stops renewing died.
- **2026-11-23: `relay run` is a drop-in for `sh`**. Jobs shouldn't need
  to know a relay runs them. Three changes:
  - A nested `relay run` brackets its command's output with invisible
    markers carrying the outer relay's `CLAUDASH_CAPTURE` token, so the
    outer one passes those lines through unparsed and each line lands once,
    on the innermost run. A child's activity also counts for its owners
    (throttled to once every 10 s), so a busy step keeps its job from going
    `silent`.
  - Plain stderr defaults to `info`, not `warn`: Python logging, warnings
    and progress bars all use stderr.
  - Auto parsing reads Python dict lines (HF Trainer), conservative
    `key: value` lines (Keras, PyTorch tutorials) and `epoch N/M` counters.
- **2026-11-23: Titles are editable; archive has a time; alerts follow
  archive; one "needs you" list.**
  - `set_run_title` stores the user's own title, which wins over
    `relay describe` and first-prompt titles; clearing it brings theirs back.
  - Runs record `archived_at`, and `/archived` lists archived runs newest
    first, to undo a mistake.
  - Archiving resolves a run's alerts and keeps new ones from opening.
  - The nav badge now counts the same "needs you" list as the overview,
    not raw alerts.
  - "Open in Claude app" shows only when the browser is on the session's
    machine: loopback means the server's machine, otherwise the browser's
    machine is set in Settings.
  - A waiting `acquire` renews its queued request every 30 s, so a job
    waiting for the GPU no longer goes `lost` and loses its place.
- **2026-11-23: View options stay out of the URL**: the overview's grouping
  and archived toggle, and the Logs filters, live in React state (a
  provider at the root) for the life of the tab. The URL keeps only what
  you're looking at (project, subtree, run), so links stay short (the user's
  call).
- **2026-11-23: More from Claude Code's local files** (undocumented, read
  field by field):
  - `sessions/<pid>.json` `bridgeSessionId` gives a claude.ai link for
    desktop sessions with Remote Control.
  - `subagents/agent-<id>.meta.json` gives a subagent's parent, description
    and `finished`, since nested agents get no stop hook.
  - The owner falls back to `CLAUDE_CODE_SESSION_ID`.
- **2026-11-23: Archiving a chat in the Claude app archives its run** (one
  way, the user's request). The relay reads the app's
  `archived-sessions.idx` and the archived sessions' `cliSessionId`, from
  hooks, gated on the index's mtime. Ingest tokens may now archive runs in
  their scope, but never unarchive.
- **2026-11-23: Run titles come from the Claude app's chat titles** where
  there is one (the user's original ask). The relay reads `title` from the
  chat's app file, gated on its mtime. Your dashboard rename still wins;
  `relay describe` sets only the goal there.
- **2026-11-23: Goals for everything, without relying on the agent
  remembering.**
  - Subagents get their task's first line as goal automatically.
  - `relay run` takes `--title`/`--goal`.
  - Sessions without a goal get a one-line reminder on each prompt until
    they run `relay describe --goal`.
  - The user's global CLAUDE.md asks for both.
- **2026-11-23: Agent sessions aren't "lost" for waiting.**
  - SessionStart reports idle (waiting for the first prompt, or resumed),
    not running.
  - Runs waiting on a person are only liveness-checked if they heartbeat.
  - Agents expect a message at least every 30 min (90 min of silence
    mid-turn before lost).
  - A session that hasn't finished a turn (`claude_turn_ended` false) waits
    quietly: it isn't in Needs you and doesn't alert.
- **2026-11-23: An agent waiting on its own job is `waiting`, not
  needing you.**
  - Awaited is detected when the job starts: the agent started it as a
    Claude Code background task, which wakes it when the job ends.
    `--awaited` covers detached launches, and `--service` covers servers
    and watchers.
  - While an awaited child runs, the idle agent is `waiting`: not in
    Needs you, no alert. When the child ends, the agent needs you again.
- **2026-11-23: claudash ships as a Claude Code plugin** (`plugin/`):
  hooks, a skill with the job instructions, and the MCP server (token
  from `$CLAUDASH_AGENT_TOKEN`). `install-hooks --remove` cleans up the
  older settings.json hooks.
- **2026-11-23: Messages carry an id, and the server drops repeats.** Hook
  events were sometimes recorded 2 to 5 times: the hook's 25 ms direct send
  timed out after the server took the batch, and the queued copy was sent
  again. Hooks can't use `seq` ordering, so each message gets a random id
  that survives the queue, and the server remembers ids for 10 min.
- **2026-11-23: Dismiss takes a run out of "Needs you" until its status
  changes.** It's not archive, which hides the run everywhere. It's not a
  per-alert ack either, because "needs you" isn't only alerts. It's stored on
  the server, so other devices see it too. A dismissal ends when the status
  changes, so a new wait is never missed.
- **2026-11-23: Every prompt shows the agent its current goal.** Agents set
  a goal once and never updated it. They were asked only at session start
  and until the first goal. Now each user message comes with the current goal
  and a one-line "update it if this changes what you're working towards", as
  does SessionStart after a compaction. Other options considered: reminding
  only when the goal looks stale (N prompts or an hour old), which times
  pivots badly; and generating the goal with a cheap model from the user's
  prompts, which needs no cooperation but makes a second model call per
  prompt. That one is still open if goals stay stale.
- **2026-11-24: Nested output is marked per line, not bracketed.** A job
  ran `relay lock … 2>&1 | tr -d '\r' | grep …` and printed its own
  `video=` lines in between. The lock step's `begin` marker reached the
  outer relay late (`tr` buffers), and `grep` dropped its `end`. From then
  on the outer relay treated everything as the step's output and recorded
  nothing more for the job. Now the inner relay marks each line, and the
  outer relay's state lasts only to the end of that line. A filtered mark
  costs at most one line recorded twice, never the rest of the stream. An
  older relay's `begin` marks only its own line, and its `end` is ignored.
  Also, a step whose run name equals its job's (`CLAUDASH_RUN`) now reports
  as `<job>/step`: the same script had named its GPU step after the minute,
  as the job was, so the step's exit marked the job done.
- **2026-11-24: A run waiting for a lock is `queued`.** Jobs stalled
  behind the GPU looked silent (and alerted as quiet), and an idle agent
  whose lock request waited looked like it needed the user. Waiting in a
  lock's queue is now its own derived status, which replaces `running`,
  `silent` and `idle`. Each run's summary carries the lock it waits for or
  holds, and the overview shows it.
- **2026-11-24: No debug info in dev and test builds.** `target/` had grown
  to 30 GB and filled C:. Measured from clean (`scripts/measure-target.sh`):
  full debug info 5.3 GB, 82 s, 9 s rebuild; without it 2.0 GB, 41 s, 4 s.
  Turning incremental off as well gave 1.4 GB but an 8 s rebuild, so
  incremental stays.
- **2026-11-24: An agent waits on a job that's queued or waiting too.** Its
  awaited job counted only while `running`, so a job queued behind the GPU
  left the agent idle and needing the user. Locks are now settled before
  `waiting` in each pass, so a job a lock change ends is seen at once.
- **2026-11-24: State machines are explicit tables.** The run status, the
  leases, alerts, the hook → state mapping and the web client's connection
  had grown one transition at a time, as flags and `if` chains spread over
  several functions. Each now has its states and events as enums (closed
  unions in TS) and one transition function with an exhaustive match, or a
  precedence table for the run status, with a unit test per table. A new
  state or event doesn't compile until it's handled. Behaviour and the
  stored and wire shapes are unchanged; the flags stay as they're stored
  and the machines read them. Suspect transitions were marked `NOTE:`
  instead of being changed: a repeated final `state` "reopens" and
  unarchives a run (still open), and an awaited child that is `queued`
  didn't make its agent `waiting` (fixed the same day, above).
- **2026-11-24: A repeated `done` doesn't reopen a run.** Any `state`
  message reopened a finished run, so a job reporting `done` twice (or
  `error` after `done`) got a `reopened` event and lost the user's archive.
  Now only `running`, `idle` or `needs_input` reopens. A late `done` or
  `error` updates the status and leaves the run finished and archived.
- **2026-11-25: An agent keeps waiting on a job that goes silent.** A
  quiet job (alive, no output for 5 min) dropped its agent back to `idle`,
  as if the agent needed the user, though the job was still going. A silent
  child now counts as busy. The child alerts as quiet on its own, so
  nothing is missed. A `lost` child (no heartbeat: the job died) still ends
  the wait.
- **2026-11-27: The core is agent-neutral; Claude Code is one adapter.**
  So another agent (OpenAI Codex first) can plug in without changes to the
  server, UI or MCP:
  - A run is an agent session because its `agent` attr is `true` or names
    the agent (its model), not because its source is `claude-code`.
    `effort` is optional. Alert rules match with `agent = true`.
  - `claude_url`, `claude_title`, `claude_resume` and `claude_turn_ended`
    became `session_url`, `session_title`, `resume` and `turn_ended`.
    Schema migration 5 renames them in stored runs and marks old
    `claude-code` runs `agent = true`. `claude_surface` and
    `claude_app_url` stay: they're Claude-only.
  - Session links were claude.ai only. Now they're allowed on the hosts in
    `[links] allowed_hosts` (default: the major providers) plus hosts
    added from the UI, which are kept in `meta.link_hosts`. Any other https
    host asks first, with "Allow and open".
  - Claude Code's attrs for the run page became generic too: `app_url`
    (a desktop-app deep link, scheme allowed by `[links] app_schemes`),
    `surface` (the badge label, worked out by the adapter) and `link_hint`.
    So the web UI has no Claude code at all.
  - The repo is split in two: `core/` (proto, server, relay, MCP, the
    binary, web) names no agent; `adapters/claude-code/` is a crate
    (hooks, links, app sync, install-hooks, tests, the plugin) that the
    `claudash` binary links in. The relay asks adapters for what only they
    know through `agents::Adapter` (the session a shell runs in, background
    launches, app titles, `describe`). The CLI names (`relay hook`,
    `install-hooks`) stayed, since they're written into settings.json on
    every machine. Guide: `adapters/README.md`.
- **2026-12-05: Nudges go through the relay daemon into the agent's own
  inbox.** The daemon on each machine polls the server for a session's
  jobs gone silent, lost or failed, and the adapter delivers one message
  into the session (Claude Code: its cross-session messaging pipe). It
  reaches idle agents and busy ones (between tool calls). Rejected: an
  `asyncRewake` Stop hook (no daemon, but only reaches idle agents, needs
  a long-lived hook per turn, and timeout limits aren't documented); hooks
  injecting context (only at checkpoints, can't wake an idle agent); the
  server pushing to the relay over a WebSocket (more moving parts; polling
  every 20 s is enough). Nudges need the daemon running in the user's
  logon session.
- **2026-12-05: Agents clear their own jobs from "needs you", and re-runs
  supersede.** An agent dismisses a job it dealt with (`relay dismiss`,
  `dismiss_run`), with a note kept as an event; this reuses the UI's
  dismiss (back on the next status change), so nothing is hidden for
  good. A newer attempt (same owner, source and title) dismisses older
  ones in trouble by itself: lost or silent ones once it runs, failed ones
  only once it succeeds. Archive stays the stronger, explicit option.
- **2026-12-05: "Needs you" is decided once, on the server.** The rule
  had four copies that disagreed: the server's project count (no age
  limit, no alerts), the browser's strip and badge (an age limit set per
  browser, default 3 h, plus open alerts), the group headers (their own
  call, without alerts) and MCP (24 h). So a project header said "0
  active" while its chip still counted old failures. Now the engine works
  it out for every run and stores it (`RunSummary.needs_you`, a `runs`
  column), re-deciding on every change and on the timer so failures age
  out by themselves. Project counts, chips, group headers, the strip, the
  nav badge and MCP all count that flag; `RunFilter.needs_you` asks for
  those runs. The age limit moved to a server setting (`needs_you_for`,
  default 3 h, Settings page), so every device and agent uses one value.
  Group headers and "hide inactive projects" use the server's project
  counts too. Visible changes: a hidden project's chip shows its own count
  (the app-wide total still leaves hidden projects out), a group header's
  "runs" is the project's total, and an age limit set in a browser before
  this is replaced by the server's (default 3 h). Rejected: keeping a
  client-side copy kept honest by tests (the per-browser setting and the
  alert inputs would still differ between places). Where a copy has to
  stay, it is checked against the server: the web mock's rule against
  `needs_cases.json`, the web's final statuses against `status_facts.json`.
- **2026-12-06: Alerting removed.** The rules (TOML), alert lifecycle, ack and
  mute, ntfy/webhook/browser channels, the Alerts page, the MCP tools `alerts`,
  `ack_alert` and `mute`, and `[alerts]`/`[channels]` config are gone: nothing
  used them, and "Needs you" already covers what mattered. "Needs you" no
  longer has an alert input (an open alert used to flag a running job). The
  nav badge moved to the Overview link. Migration 7 drops the `alerts` table
  and the stored mutes. Slack/Discord messages for failures may come back as
  a new design. Earlier entries above describe the removed system.
- **2026-12-09: Locks are machine-scoped by default.** `gpu0` should queue
  behind `gpu0` on the same machine, not on every machine that runs
  claudash. A lease now carries a `LockScope`: `Machine { host }` (the
  requesting relay's hostname — an identity claim, not verified) or
  `Global`. The server keys resources by (name, scope), so expiry,
  fencing, capacity and queue order work unchanged per instance; the
  resources table is rebuilt in migration 9, which wipes locks from before
  scopes instead of converting them (resources come back on first use; a
  job still holding an old lock is stopped at its next renewal), so old
  global leases never sit beside new machine ones. The relay sends its machine scope by default and
  `--lock-global` asks for the global one, a scope of its own that doesn't
  block machine locks of the same name; `PROTOCOL_VERSION` is 2.
  A resource declared in `[resources.X]` stays global — its capacity entry
  meant "one global gpu0" before scopes existed — and a machine request to
  it is promoted to global, so config never silently splits the namespace.
  An older client sending no scope is global. Rejected: client-side name
  mangling (`gpu0@enclave` as the resource name) — it leaks hostnames into
  names, notes and fences and forks a resource when a host is renamed; and
  inferring the host from the connection — `Command::Acquire` carries no
  origin, and the relay naming itself is honest. The daemon's own single-
  instance lock was already machine-scoped and is untouched. Details:
  `docs/lock-scope.md`.
- **2026-12-13: A generic `http-inbox` nudge adapter in core.** A harness
  whose plugin lives in another language (OpenClaw, in TypeScript) gets
  nudges by registering a loopback HTTP inbox with `adapter: "http-inbox"`
  (`{url, token}`; `POST <url>` with a bearer token and `{"text"}`), with
  no crate of its own. It is pi's wire, so pi's `deliver` now calls it and
  pi keeps its `"pi"` name (the extension is unchanged). It lives in
  `claudash-relay` because it names no agent. Delivery only goes to
  loopback `http://` urls: an inbox registered at the daemon must not make
  it post to other hosts. Rejected: one crate per harness (~60 lines each
  of the same code); letting the inbox pick any url (the token and text
  could leave the machine).
- **2026-12-16: Only what has something in it gets a row (the user's rule).**
  - Cron sessions (OpenClaw automations) are never reported. A trigger script
    makes tool calls without a turn, so its run could never end and went
    `lost`; the runs themselves are short, and OpenClaw reports their
    failures. Jobs and subagents they start are top-level runs.
  - A session without a prompt isn't shown. Remote Control and the desktop
    app start such sessions by themselves. Claude Code's hooks keep the
    start's messages in the session's state file until the first prompt;
    OpenClaw's adapter creates the run at the first prompt.
  - Rejected: hiding empty rows in the UI or on the server. Every client and
    `needs_attention` would need the same filter, and the adapter knows.
- **2026-12-16: Archiving a chat in OpenClaw archives its run** (one way,
  like the Claude app's; the user's request). The internal hook `session:patch`
  says when; the plugin then compares the sessions' `archivedAt` with what it
  mirrored, and again every 10 min, as auto-archives may not fire it. It archives through `relay dismiss --archive`.
  Rejected: an archive message on the ingest wire (a protocol change for one
  caller).
