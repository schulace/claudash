# claudash

A self-hosted dashboard for long-running jobs and coding-agent sessions. The
server (`claudash serve`, port 7700) shows runs, their logs, progress,
process stats and resource locks. The client, `claudash relay`,
wraps your commands and an agent's hooks and reports to the server. Claude
Code is supported out of the box. The core is agent-neutral, so other agents
plug in through the same attrs ([adapters/README.md](adapters/README.md)).

One binary, `claudash`, does both:

```bash
claudash serve     # the dashboard server
claudash relay …   # the client: run, send, lock, watch, hooks, daemon
claudash health    # check that a server answers
claudash backup    # snapshot the database
claudash configure relay|server   # open relay.toml / claudash.toml in $EDITOR
```

For depth: [adapters/claude-code/README.md](adapters/claude-code/README.md)
(setting up Claude Code, step by step, plus troubleshooting),
[adapters/README.md](adapters/README.md) (connecting another agent, e.g.
OpenAI Codex) and [docs/design.md](docs/design.md) (how everything works).

The repo has two halves: `core/` is the agent-neutral dashboard (the Rust
crates and the web UI), and `adapters/` has one directory per coding agent
(`adapters/claude-code/` today), each linked into the one `claudash` binary.

## Security: keep it off the internet

> [!CAUTION]
> **Do not expose claudash to the internet.** No port forwarding, no
> public reverse proxy, no `tailscale funnel`. Keep the server on
> `127.0.0.1` (the default), on a LAN you trust, or on a
> [Tailscale](https://tailscale.com) tailnet (`tailscale serve` is fine;
> `funnel` is not). claudash is built for one person's machines, and it
> isn't hardened for anything else yet.

What's missing, so you know what you're trusting:

- **No TLS.** The server speaks plain HTTP. The UI token (sent once at
  login), the session cookie, and every relay's ingest token and MCP agent
  token cross the network in the clear. On a tailnet, WireGuard encrypts the
  traffic, which is why that's the recommended way to reach it from other
  machines. On a LAN, anyone on it who can sniff the traffic gets the tokens.
- **One all-powerful UI token, no rate limit.** Anyone who has it (or a
  logged-in browser, for 30 days) can see everything and change anything:
  archive and delete runs, edit the link allowlist. Login
  attempts aren't throttled, and there are no users or roles.
- **Secrets on disk in plain text.** `tokens.toml` and `sessions.json` in
  the data dir, `claudash.toml` (if you put secrets in it), and each
  machine's `relay.toml` (its ingest token). Anyone who can read those
  files has the keys.
- **`0.0.0.0` means the whole network.** `bind = "0.0.0.0:7700"` (the
  Windows install and the Docker image use it) answers every interface,
  LAN and Wi-Fi included, not just the tailnet. To limit it to the tailnet,
  bind the machine's tailnet IP instead, or firewall the port.
- **Ingest tokens trust the sender.** An ingest token (all sources by
  default) can write any run: fake another machine's agent, set states,
  set attrs. The UI only links session URLs on allowed hosts
  and only shows producer text as text, but anything a relay says is taken
  as true. You can limit a token with `sources = ["train-*"]`.
- **The agent (MCP) token can act.** Besides reading, it can archive
  and dismiss runs.
- **The relay daemon listens locally without auth.** UDP `127.0.0.1:7701`
  and HTTP `127.0.0.1:7702` take messages from any process on that
  machine, and forward them with the machine's ingest token.
- **The relay can message your agent sessions.** Each Claude Code
  session's inbox address and token are kept in the relay's state dir
  (`inbox/`), readable by your user only as far as that folder is, and
  never sent to the server. The daemon sends only its own fixed nudge
  text, but whoever controls what the server says about a job's title and
  failure reason (any ingest token) controls part of that text. Agents
  see these as messages from another session, not from you, and they
  can't approve anything.
- **Ingest tokens can list runs under one they may write** (the daemon
  looks up a session's jobs that way), cut to the token's sources, and
  dismiss runs in their scope from "needs you" (`relay dismiss`), so an
  agent can clear its handled jobs. They can't archive anything back.
- **Dev mode serves source.** With `ui_dev` set, logged-in browsers get the
  Vite dev server (the UI's source and HMR). Leave it unset on anything you
  share. `[auth] disabled = true` is refused unless the server binds
  loopback.
- **Tokens get printed.** The server prints the MCP `claude mcp add …`
  command, agent token included, at startup (in `server.log` too), and the
  first start prints the UI token. Treat those logs as secret.

Hardening it for use on the open web is a welcome contribution 😉: TLS,
per-user accounts and scoped tokens, login rate limiting,
signed relay identities, secrets out of plain-text files. Open an issue or
a PR.

## Install

### Rust (rustup and cargo)

claudash builds with a current stable Rust, installed with
[rustup](https://rustup.rs), which brings `cargo`. The bundled SQLite is
compiled from C, so a C compiler has to be there too.

- **macOS / Linux / WSL:**

  ```bash
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
  ```

  Then open a new shell (or `. "$HOME/.cargo/env"`). A C compiler: on
  macOS `xcode-select --install`; on Debian/Ubuntu
  `sudo apt install build-essential`.

- **Windows:** `winget install Rustlang.Rustup`, or run `rustup-init.exe`
  from [rustup.rs](https://rustup.rs). It offers to install the Visual
  Studio C++ build tools it needs; say yes. Then open a new terminal.

Check with `cargo --version`. Already have Rust? `rustup update` brings it
up to date (the code uses edition 2024).

### claudash

With that, on Windows, macOS or Linux:

```bash
git clone git@github.com:schulace/claudash.git
cd claudash
cargo install --locked --path core/crates/claudash
```

This puts `claudash` in `~/.cargo/bin` (`%USERPROFILE%\.cargo\bin` on
Windows), which rustup already adds to PATH. Run the same `cargo install`
again after a `git pull` to update. In WSL, install inside WSL to get a
Linux binary.

That is all a machine that only reports (relay, hooks) needs. A machine
that also runs the **server** needs the web UI built into the binary,
which takes [bun](https://bun.sh) as well; without it the server works but
serves a placeholder page instead of the dashboard:

```bash
(cd core/web && bun install && bun run build)
cargo install --locked --path core/crates/claudash
```

On a Windows server, `scripts/windows-service.sh install` does both and
sets up the boot task (see below).

### Where the files live

|                                            | Windows                               | macOS                                               | Linux / WSL                     |
| ------------------------------------------ | ------------------------------------- | --------------------------------------------------- | ------------------------------- |
| relay config `relay.toml`                  | `%APPDATA%\claudash\relay.toml`       | `~/Library/Application Support/claudash/relay.toml` | `~/.config/claudash/relay.toml` |
| relay state (queue, spools)                | `%LOCALAPPDATA%\claudash\relay`       | `~/Library/Application Support/claudash/relay`      | `~/.local/share/claudash/relay` |
| Claude Code hooks (`install-hooks --user`) | `%USERPROFILE%\.claude\settings.json` | `~/.claude/settings.json`                           | `~/.claude/settings.json`       |

- `claudash configure relay` / `claudash configure server` opens the file
  in `$VISUAL` or `$EDITOR` (else notepad on Windows, vi elsewhere),
  creating its folder if needed. `--config <file>` edits another one.
- Linux honours `$XDG_CONFIG_HOME` and `$XDG_DATA_HOME`.
- `CLAUDASH_RELAY_CONFIG` or `--config` picks another `relay.toml`, and
  `CLAUDASH_RELAY_STATE` or `--state-dir` another state dir.
- The **server** has no per-user default location. `claudash serve` reads
  `--config <file>` (or `CLAUDASH_CONFIG`), else `./claudash.toml` in the
  directory it starts in. Its data (database, `tokens.toml`) goes in
  `data_dir`, default `./data`. The Windows boot task uses
  `%APPDATA%\claudash\claudash.toml` and `%LOCALAPPDATA%\claudash\data`;
  Docker uses the `/data` volume.

## 1. Run the server

### Docker

```bash
docker compose up -d
docker compose logs claudash    # first start prints the tokens
```

Open `http://<this machine>:7700` and log in with the UI token. Data lives
in the `claudash-data` volume, mounted at `/data`. To read the tokens later:

```bash
docker run --rm -v claudash_claudash-data:/v:ro alpine cat /v/tokens.toml
```

(The volume name follows the folder you ran `docker compose` in.)
Machine-specific settings go in `./claudash.env` (not committed), e.g.
`CLAUDASH_PUBLIC_URL=http://192.168.1.10:7700`.

### Native Windows (boot task, no Docker)

From WSL or Git Bash, in the repo (needs `bun` and `cargo`):

```bash
scripts/windows-service.sh install          # build, install, register the task, start (one UAC prompt)
scripts/windows-service.sh update           # rebuild, swap the binary, restart (keeps data)
scripts/windows-service.sh restart          # also: start, stop
scripts/windows-service.sh status
scripts/windows-service.sh logs             # follow the server log
scripts/windows-service.sh relay-url URL    # point this machine's relay at URL
scripts/windows-service.sh uninstall        # remove the task (keeps data, config, binary)
```

`install` runs the server as a scheduled task named `claudash` that starts
at boot and at logon. It also writes this machine's `relay.toml` with the
ingest token, and turns on the repo's git hooks (see Development).

|              |                                                                     |
| ------------ | ------------------------------------------------------------------- |
| binary       | `%USERPROFILE%\.cargo\bin\claudash.exe`                             |
| config       | `%APPDATA%\claudash\claudash.toml` (written once, then yours)       |
| relay config | `%APPDATA%\claudash\relay.toml`                                     |
| data         | `%LOCALAPPDATA%\claudash\data` (database, `tokens.toml`)            |
| log          | `%LOCALAPPDATA%\claudash\server.log` (previous run: `server.log.1`) |

Other machines reach it at `http://<this PC>:7700` once Windows Firewall
allows `claudash.exe` inbound on port 7700.

### Tokens

On first start the server generates `<data_dir>/tokens.toml` and prints it.
It holds three kinds of token:

| line in `tokens.toml`          | prefix         | used by                                 |
| ------------------------------ | -------------- | --------------------------------------- |
| `ui = …`                       | `claudash_ui_` | logging in to the web UI                |
| `token = …` under `[[ingest]]` | `claudash_in_` | the relay (`token` in `relay.toml`)     |
| `token = …` under `[[agent]]`  | `claudash_ag_` | the MCP server (`CLAUDASH_AGENT_TOKEN`) |

They are not interchangeable. Keep `tokens.toml` and `relay.toml` readable
only by you.

### Server config (`claudash.toml`)

`claudash serve --config <path>` (or `CLAUDASH_CONFIG`); without it the
server reads `./claudash.toml` if present. Every key can also be set as
`CLAUDASH_<KEY>` (nested keys with `__`, e.g. `CLAUDASH_AUTH__UI_TOKEN`).

```toml
bind = "0.0.0.0:7700"                     # default 127.0.0.1:7700 (this machine only)
data_dir = '/path/to/data'                # default ./data
public_url = "http://192.168.1.16:7700"   # base URL for links in MCP replies

[links]
# Agent session links on these hosts (and subdomains) open without asking.
# Default: the major AI providers (claude.ai, chatgpt.com, gemini.google.com, …).
# Hosts you allow from the UI (Settings, or "Allow and open") come on top.
allowed_hosts = ["claude.ai", "chatgpt.com", "agents.example.com"]
```

To accept relays from other machines (or from WSL to a Windows server),
`bind` must not be loopback. The Windows install writes `0.0.0.0:7700`; the
Docker image sets `CLAUDASH_BIND=0.0.0.0:7700`. Restart the server after
editing (`scripts/windows-service.sh restart`).

## 2. Point a machine's relay at the server

[Install](#install) the binary first; on the Windows server, `install`
already wrote this file. Then create `relay.toml` (paths in
[Where the files live](#where-the-files-live)):

```toml
server = "http://192.168.1.16:7700"
token  = "claudash_in_..."      # the [[ingest]] token
```

- `server` is a full URL or a bare `host[:port]`. A bare host means http
  on port 7700: `server = "enclave.mahi-morpho.ts.net"` is
  `http://enclave.mahi-morpho.ts.net:7700`.
- `token` can also be `env:NAME` or `file:PATH` instead of the token itself.
- Overrides, highest first: `--server` on the command line, then
  `CLAUDASH_URL`, then `server` in `relay.toml`, then
  `http://127.0.0.1:7700`. `CLAUDASH_TOKEN` overrides `token`.
- `--config <file>` (or `CLAUDASH_RELAY_CONFIG`) reads a different
  `relay.toml`.
- **The machine name shown on runs** is the machine's Tailscale name while
  Tailscale runs there (`enclave` for `enclave.mahi-morpho.ts.net`), else
  its OS host name. `CLAUDASH_HOST` overrides it; the server uses the same
  rule for its own name, so a browser on the server machine recognises its
  runs. The Tailscale name is looked up with `tailscale status` at most once
  an hour and cached. Project ids and the relay's own run keep the OS host
  name, so starting or stopping Tailscale doesn't split them.

Check it:

```bash
claudash health --url http://192.168.1.16:7700
claudash relay send --run test/hello msg="hello from $(hostname)"
```

A run `test/hello` should appear on the dashboard.

## 3. Connect Claude Code

(Another agent: see [adapters/README.md](adapters/README.md).)

Each session then shows up as a run under its project (the git repo it
works in), with live status, its task list as a progress bar, and a flag
in "Needs you" when it waits on you. Jobs it starts through `claudash relay run` nest under
it.

Pick **one** of these, not both (or every event is reported twice).

**The plugin (recommended):** hooks, a `claudash` skill that teaches the
agent to use the relay, and the MCP server.

```bash
claude plugin marketplace add ~/prog/dash/adapters/claude-code/plugin
claude plugin install claudash@claudash
```

**Hooks only, without the plugin:**

```bash
claudash relay install-hooks --user          # shows the diff
claudash relay install-hooks --user --yes    # writes ~/.claude/settings.json (keeps a .bak)
```

`--project <repo>` writes one project's `.claude/settings.json` instead.
Switching to the plugin later: `claudash relay install-hooks --user --remove --yes`.
Re-run `install-hooks` if you move or rebuild the binary elsewhere.

The hooks call `claudash relay hook <Event>`, so `claudash` must be on
PATH. **Restart your Claude Code sessions** afterwards: hooks and plugins
are read at session start.

**MCP server** (plugin only): it connects to `$CLAUDASH_URL/mcp` (default
`http://127.0.0.1:7700`) with `CLAUDASH_AGENT_TOKEN`, the `[[agent]]` token.
Set both in the environment Claude Code starts from. Here `CLAUDASH_URL`
must be a full URL (`http://host:7700`), not a bare host. Without the token
the MCP server fails to connect; hooks still work.

Check which project a directory maps to:

```bash
claudash relay project
```

See [adapters/claude-code/README.md](adapters/claude-code/README.md) for what each hook event
does and for troubleshooting.

## 4. The relay daemon (optional)

```bash
claudash relay daemon
```

Hooks and `relay run` work without it: they send directly and queue to
disk when the server is unreachable. The daemon adds:

- **the hook queue, drained every 250 ms.** Without it, queued events wait
  for the next hook that reaches the server.
- **leftover `relay run` spools**: output a job couldn't deliver before it
  ended (server down) is sent later instead of sitting on disk.
- **watched files** from `[[watch]]` in `relay.toml`, for programs you
  didn't start with `relay run`.
- **UDP input on `127.0.0.1:7701` and HTTP on `127.0.0.1:7702`**, for
  scripts that send JSON or `key=value` lines without calling `claudash`.
- **host stats**: CPU, memory and GPU every 30 s, as the run
  `claudash-relay/<host>`.
- **nudges to agents about their jobs.** When a job under a Claude Code
  session on this machine goes **silent**, **lost** or **fails**, the
  daemon tells that session within about 20 s. The message goes into the
  session's own inbox (Claude Code's cross-session messaging), so it
  reaches the agent between tool calls, or wakes it if it is idle. One
  message per job state, and only for trouble that started while the
  session was open (at most 3 h ago). Left out: subagents, jobs dismissed
  on the dashboard, a job inside another job that is in trouble (the
  outer one is told), and a failure the agent saw itself: a background
  task (Claude Code wakes the agent when it exits) or a job it ran in a
  foreground call it was still waiting on. Other failures wait 90 s, so an
  agent that already saw one can dismiss it first; a failing `relay run`
  in an agent's shell prints the `relay dismiss` line for that. Each nudge shows on the job's run page
  as a `nudged_agent` event. Turn it off with `nudge_agents = false` in
  `relay.toml`.

Worth running when the server is on another machine (e.g. over Tailscale),
you want per-machine stats, or you want agents nudged. One per machine; a
second one refuses to start. Restart it after changing `server` in
`relay.toml`.

On Windows, `scripts/windows-service.sh daemon install` runs it as a logon
task in your own session (no admin, no console window, log in
`%LOCALAPPDATA%\claudash\relay-daemon.log`). It has to be your logon
session, not a boot task: the session inboxes are pipes in that session.

## 5. Everyday commands

| Command                                                                                  | What it does                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| ---------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `claudash relay run --title "Train v2" --goal "Reach 0.9 val acc" -- python train.py`    | Run a command, pass its output through, report status, logs, progress and process stats (CPU, memory, GPU)                                                                                                                                                                                                                                                                                                                                           |
| `claudash relay describe --title "Fix login" --goal "Make SSO logins survive a restart"` | Set the current agent session's title and goal (also `--agent <model>`, `--effort <level>`)                                                                                                                                                                                                                                                                                                                                                          |
| `claudash relay adopt claude-code/<old id>`                                              | Take over another session's running jobs (e.g. after forking it): they move under the current session, and so do jobs it starts later                                                                                                                                                                                                                                                                                                                |
| `claudash relay dismiss [<run>…] --note "fixed, re-ran as …"`                            | An agent takes jobs it dealt with out of your "needs you" (no runs: all of its session's silent, lost or failed jobs), with the note shown on the run page as a `dismissed` event. `--archive` hides them entirely. They come back if their status changes. Also the `dismiss_run` MCP tool. A re-run with the same title under the same owner clears older attempts by itself: once it runs, lost and stuck ones; once it succeeds, failed ones too |
| `claudash relay send step=10 loss=0.3 msg="saved ckpt"`                                  | Send one record (`--run source/run`, default `$CLAUDASH_RUN`)                                                                                                                                                                                                                                                                                                                                                                                        |
| `claudash relay lock gpu0 --exclusive -- python bench.py`                                | Wait for an exclusive lease on `gpu0`, run, release. Scoped to this machine; `--lock-global` takes the separate global lock of that name instead, shared by all machines (it doesn't block, or wait for, a machine's own `gpu0`). `--timeout` (default 30m), `--fail-open` to run anyway if the server is unreachable                                                                                                                                |
| `claudash relay acquire` / `renew` / `release`                                           | The same lease as separate steps                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `claudash relay watch 'logs/*.log'`                                                      | Follow files in the foreground (globs pick up new files)                                                                                                                                                                                                                                                                                                                                                                                             |
| `claudash relay project [dir]`                                                           | Show the project detected for a directory                                                                                                                                                                                                                                                                                                                                                                                                            |
| `claudash health --url http://host:7700`                                                 | Check a server answers                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `claudash backup <dest>`                                                                 | Consistent snapshot of the database                                                                                                                                                                                                                                                                                                                                                                                                                  |

Useful `relay run` flags: `--service` for long-lived things (dev servers,
watchers), `--awaited` when a detached job blocks the agent that started
it, `--format` to force a parser, `--no-stats` to skip process metrics.

A `relay run` started inside another one (or inside a Claude Code session,
via `CLAUDASH_OWNER`) nests under it. So a script that chains steps can run
under one `relay run`, with each step its own `relay run`.

### Progress the dashboard picks up

With the default `--format auto`, each output line is parsed as:

```text
epoch=3 epoch_total=30 loss=0.21          logfmt (key=value)
{"step": 100, "loss": 0.42}               JSON
{'loss': 0.42, 'epoch': 1.0}              Python dict (HF Trainer and similar)
 45%|████▌     | 450/1000 [00:10<00:12]    tqdm bars
Epoch 3/30 - loss: 0.21                   counters and key: number (Keras and similar)
anything else                             plain text log line
```

From a shell script, `echo "epoch=$e epoch_total=30 loss=$loss"` is enough.

### Run status

A run reports `running`, `idle`, `needs_input`, `done` or `error`. The
`relay run` wrapper and the Claude Code hooks send these for you. The
server works out `silent`, `lost`, `waiting` and `queued` on top of the
report.

![claudash run status: states and the transitions between them](docs/run-status.svg)

The diagram shows the main arrows; the table has them all.

| From                                  | Happens                                                                               | To                                                        |
| ------------------------------------- | ------------------------------------------------------------------------------------- | --------------------------------------------------------- |
| (new)                                 | first message, with or without a state                                                | `running`, or the reported state                          |
| `running` / `idle` / `needs_input`    | reports `running`, `idle` or `needs_input`                                            | that state                                                |
| any open status                       | reports `done` or `error`                                                             | `done` / `error`                                          |
| `done` / `error`                      | reports `running`, `idle` or `needs_input`                                            | that state: reopened, and unarchived if you'd archived it |
| `done` / `error`                      | reports `done` or `error` again                                                       | that one; it stays finished and keeps its archive         |
| `running`                             | alive (heartbeats), but no record, metric or event for `silent_after` (default 5 min) | `silent`                                                  |
| `silent`                              | any activity                                                                          | `running`                                                 |
| `idle`                                | a child it waits on (e.g. a `relay run` it started) is still running                  | `waiting`                                                 |
| `waiting`                             | that child finishes                                                                   | `idle`                                                    |
| any open status                       | one of its leases is queued behind another holder                                     | `queued`                                                  |
| `queued`                              | the lease is granted                                                                  | what it reported                                          |
| any open status, liveness watched     | no message of any kind for 3× `expect` (default 2 min, so 6 min)                      | `lost`                                                    |
| `lost`                                | any message                                                                           | what it reported                                          |
| lock-only run (only ever held leases) | its last lease is released                                                            | `done`                                                    |
| lock-only run, finished               | asks for a new lease                                                                  | `running`                                                 |

When more than one applies, the first match wins: `done`/`error` ›
`waiting` › `lost` › `queued` › `silent` › the reported state. Liveness is
watched once a run sends heartbeats, or once it sets `expect` or reports
`running` while not waiting on you (`idle`, `needs_input`). So an agent
waiting for your answer never goes `lost`. Entering `done`, `error` or
`lost` releases the run's leases (a dead job can't hold the GPU).

## 6. Development

The server embeds `core/web/dist` at compile time, so build the UI first:

```bash
cd core/web && bun install && bun run build && cd ../..
cargo build -p claudash
cargo run -q -p claudash -- --help
```

### UI development (live reload, React DevTools, component names)

`bun run dev` in `core/web/` serves a dev build of the UI with hot reload on
`127.0.0.1:5173`, and proxies `/api` to `http://127.0.0.1:7700` (set
`CLAUDASH_API` to change it). `bun run dev:mock` runs it against a mock
server instead.

To see that dev build at the server's own address from any device (phone,
laptop over Tailscale), without a new firewall rule, set in `claudash.toml`
(`claudash configure server`) and restart the server:

```toml
ui_dev = "http://127.0.0.1:5173"
```

While `bun run dev` runs, the server forwards the UI (and Vite's HMR
socket) to it for browsers that are logged in, so edits show up live at
e.g. `http://enclave.mahi-morpho.ts.net:7700`. Stop Vite and the same URL
serves the embedded UI again. Browsers that aren't logged in always get the
embedded UI: a dev server serves your source and isn't meant to face a
network.

Tests and checks:

```bash
cargo test
cd core/web && bun test && bun run typecheck && bun run fmt:check
```

Every commit runs `scripts/check.sh` through a pre-commit hook: typecheck,
lint (`oxlint --type-aware --deny-warnings`) and formatting for every language
in the repo. Git doesn't clone hooks, so turn it on per clone:

```bash
git config core.hooksPath .githooks
```

`cargo test -p claudash-proto --features ts` regenerates the TypeScript
types in `core/web/src/gen`.

### Git hooks

`scripts/windows-service.sh install` sets `git config core.hooksPath .githooks`.
With that on:

- every commit on a branch with an upstream is pushed (`.githooks/post-commit`).
  Skip once with `CLAUDASH_NO_AUTOPUSH=1 git commit …`.
- a push of `master` redeploys the local server in the background from the
  pushed commit, built in its own worktree (`.githooks/pre-push` →
  `scripts/deploy-local.sh launch <sha>`). It shows on the dashboard as
  "deploy claudash <sha>" and logs to `%LOCALAPPDATA%\claudash\deploy.log`.
  Skip once with `CLAUDASH_NO_DEPLOY=1 git push` (or `git push --no-verify`).

`scripts/deploy-local.sh run <rev>` deploys in the foreground.
