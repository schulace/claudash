# Connecting Claude Code to claudash

What you get: each Claude Code session shows up on the dashboard as a run
under its **project** (the git repo it's working in). Its status updates
live (running, needs input, idle), its task list becomes a progress bar,
and you get a ping when it waits on you. Anything the agent starts through
`claudash relay run` nests under the session.

How it works: Claude Code runs a **hook** at every lifecycle event
(session start, tool use, permission prompt, stop…). The hook calls
`claudash relay hook <Event>`, which turns the event into claudash messages and
sends them to the server. The relay works out the project from the
session's working directory, so there's nothing to configure per project.

---

## 0. On Windows: the server as a logon task

```bash
scripts/windows-service.sh install   # from WSL or Git Bash
```

This builds a release binary and installs it as
`%USERPROFILE%\.cargo\bin\claudash.exe` (on PATH; the hooks use it too). It
writes `%APPDATA%\claudash\claudash.toml`, creates a logon task named
`claudash` that runs the server with no window, and starts it. After the
first start it writes `%APPDATA%\claudash\relay.toml` with the ingest
token, which covers step 2 on this machine.

| | |
|---|---|
| data | `%LOCALAPPDATA%\claudash\data` (`tokens.toml`: log in with its `ui = …` line) |
| log | `%LOCALAPPDATA%\claudash\server.log` (`scripts/windows-service.sh logs`) |
| after changing the code | `scripts/windows-service.sh update` (swaps the binary while hooks run, restarts) |
| also | `start`, `stop`, `restart`, `status`, `uninstall` (keeps the data) |

Other devices on your network reach it at `http://<this PC>:7700` once
Windows Firewall allows `claudash.exe` inbound on port 7700. Elsewhere, the
Docker image (`docker compose up -d`) is the portable way to run the server.

## 1. Install the `claudash` binary somewhere stable

The hook entries in Claude Code's settings point at the binary's full path,
so use an installed copy, not `target/debug` (which changes on every
rebuild). On Windows, step 0 already did this.

```bash
cd ~/prog/personal/claudash
cargo install --path core/crates/claudash      # → ~/.cargo/bin/claudash(.exe), on PATH
claudash --version
```

Do this on every machine where Claude Code runs. That includes **WSL**, if
you also run Claude Code there: build it inside WSL so you get a Linux
binary.

## 2. Point the relay at your server

Create the relay config:
- Windows: `%APPDATA%\claudash\relay.toml`
- Linux / WSL: `~/.config/claudash/relay.toml`
- macOS: `~/Library/Application Support/claudash/relay.toml`

```toml
server = "http://127.0.0.1:7700"   # or http://192.168.1.16:7700 from another machine
token  = "claudash_in_..."             # an ingest token (see below)
```

`server` can also be a bare host or `host:port`, e.g. a Tailscale name:
`server = "enclave.mahi-morpho.ts.net"` means
`http://enclave.mahi-morpho.ts.net:7700`. `CLAUDASH_URL` or `--server`
override it for one shell or one command. On the Windows server machine,
`scripts/windows-service.sh relay-url <url>` rewrites the line for you, and
`CLAUDASH_URL=<url> scripts/windows-service.sh install` writes it on first
install. Restart a running `claudash relay daemon` after changing it. The
plugin's MCP server also reads `CLAUDASH_URL` but needs a full URL there
(`http://host:7700`).

**The ingest token** is the `token = …` line under `[[ingest]]` in the
server's `<data_dir>/tokens.toml`. The server prints it on first start.
With the Docker image, read the file from the volume:
`docker run --rm -v claudash_claudash-data:/v:ro alpine cat /v/tokens.toml`
(the volume name follows the folder you ran `docker compose` in).
It's a different token from the UI login token. Because the token sits in
plain text in `relay.toml`, keep the file readable only by you. If you'd
rather not store it there, use `token = "env:CLAUDASH_TOKEN"` and set
`CLAUDASH_TOKEN` in the environment Claude Code starts from.

**From WSL to a server on Windows:** the server must listen beyond
loopback (`bind = "0.0.0.0:7700"` in its `claudash.toml`), and port 7700 must
be allowed in Windows Firewall. Use the Windows machine's LAN address as
`server` (with WSL's mirrored networking, `127.0.0.1` also works).

Check it:

```bash
claudash relay send --run test/hello msg="hello from $(hostname)"
```

A run `test/hello` should appear on the dashboard.

## 3. Install the claudash plugin (recommended)

The plugin in `adapters/claude-code/plugin/` bundles everything Claude Code needs:

- **hooks** for every lifecycle event (they call `claudash relay hook <Event>`,
  so `claudash` must be on PATH);
- a **`claudash` skill**: how to run long jobs (`relay run --title --goal`),
  take the GPU, mark services, print progress, and set the session's goal;
- the **MCP server** (`claudash`), reached at `$CLAUDASH_URL`
  (default `http://127.0.0.1:7700`) with the agent token in
  `$CLAUDASH_AGENT_TOKEN` (the `[[agent]]` line of `tokens.toml`). Without
  that variable it just fails to connect.

Install it from the folder, which is its own one-plugin marketplace:

```bash
claude plugin marketplace add ~/prog/dash/adapters/claude-code/plugin
claude plugin install claudash@claudash
```

If you installed hooks into `settings.json` earlier, take those out, or
every event is reported twice:

```bash
claudash relay install-hooks --user --remove          # shows the change
claudash relay install-hooks --user --remove --yes    # writes it (keeps a .bak)
```

**Restart your Claude Code sessions**: plugins and hooks are read when a
session starts.

### Without the plugin

`claudash relay install-hooks --user --yes` writes the same hooks into
`~/.claude/settings.json` (with this binary's full path), and
`--project <repo>` into one project's `.claude/settings.json`. Your other
hooks are kept, and re-running it only replaces its own entries.

## 4. Check the project it will use

```bash
cd ~/prog/personal/adfucker
claudash relay project
#  id:       github.com/schulace/adfucker
#  name:     adfucker
#  root:     C:\Users\schulace\prog\personal\adfucker
#  location: desktop-a2321d7:c:/users/schulace/prog/personal/adfucker
```

The id is the repo's `origin` remote, normalized, so the same repo checked
out on Windows, in WSL and on another machine is **one project**. A repo
with no remote is identified by its location (this machine and its root
folder). A session started **outside git** uses the folder it was started
in, except your home folder. A session that runs `cd` into another repo is
picked up at its next hook.

**New projects keep their history.** Start a session in an empty folder and
it gets a project right away. Later, `git init` and `git remote add origin …`
change the id to the remote's, and renaming the remote changes it again. In
each case the server sees the same location report a new id, so the
existing project carries on under the new id. Its runs, priority and label
come along, and links to the old id still work. Each move is logged as a
`project_moved` event. Nothing to do on your side, and the order doesn't
matter.

On the dashboard, give each project a priority (pinned, high, normal, low
or hidden) from its chip. Priorities order "Needs you".

## 5. Let the agent's own jobs nest under the session

At session start the hook appends `export CLAUDASH_OWNER=claude-code/<session>`
to the file Claude Code gives it (`CLAUDE_ENV_FILE`). Claude Code then sets
that variable for the Bash commands it runs. Anything started through the
relay picks it up and shows up **under the session** on the dashboard, in
the same project.

Tell the agent to use the relay. Add something like this to the repo's
`CLAUDE.md` (or `~/.claude/CLAUDE.md` for all projects):

```markdown
## Reporting to claudash
- Run long jobs (training, benchmarks, builds over a minute) through the relay so
  they show on the dashboard: `claudash relay run -- <command>`.
- Print progress as logfmt lines, e.g. `echo "epoch=$e epoch_total=30 loss=$loss"`;
  tqdm bars are picked up automatically.
- For exclusive GPU access (benchmarks, timing): `claudash relay lock gpu0 --exclusive -- <command>`.
  It waits its turn, and releases the lock when the command exits.
```

## 6. Optional: run the relay daemon

Hooks work without it: each one tries a direct send, waiting at most
25 ms. If the server isn't reachable, the hook queues to disk, and the
queue is sent first by the next hook that gets through. With the daemon
running, hooks only drop a file and return, and the daemon also watches
files and takes UDP and HTTP input:

```bash
claudash relay daemon
```

Run it in a terminal you leave open, or as a login task on Windows (Task
Scheduler, "At log on": `claudash relay daemon`). Only one daemon can run per
machine; a second one refuses to start.

---

## What each Claude Code event does

| Claude Code event | On the dashboard |
|---|---|
| SessionStart | nothing yet: a session nobody has prompted isn't shown, and one that ends unused never is. Its first prompt brings the run `claude-code/<session id>` (`agent` = its model, cwd, project). A resumed session shows at once, **idle**. Asks the agent to report a title and goal (`claudash relay describe --title … --goal …`) |
| UserPromptSubmit, PreToolUse | **running**; the first prompt is the title until the agent describes itself |
| PostToolUse | a `tool_use` event, `tools.calls` metric |
| Task list changes (TaskCreate/TaskUpdate/TodoWrite) | `todo.done` / `todo.total` / `todo.current` → a progress bar "step 3 of 7: …" |
| PermissionRequest, Elicitation | **needs input** (on the run that asked); the next tool hook clears it, so a long command you approved shows needs input until it finishes |
| Stop, Notification (idle) | **idle** |
| SubagentStart / SubagentStop | a child run under the session, titled by its description; its goal is the `Goal: …` line of its task (else the first line), read once Claude Code has written its files |
| SessionEnd | **done** |

## Troubleshooting

- **Nothing shows up.** Run `claudash relay send --run test/x msg=hi`. If that
  fails, check `server`/`token` in `relay.toml`, the firewall, and that the
  server is running (`claudash health --url http://<server>:7700`).
- **Sessions appear, but under "No project".** Run `claudash relay project` in
  the session's directory: it must be inside a git checkout.
- **Hook errors** are never shown to Claude Code (hooks always exit 0).
  They go to the relay's state dir: `hook-errors.log` in
  `%LOCALAPPDATA%\claudash\relay\` (Windows) or `~/.local/share/claudash/relay/`
  (Linux).
- **The agent's scripts don't nest under the session.** Check `echo
  $CLAUDASH_OWNER` inside the session. If it's empty, the session started before
  the hooks were installed: restart it.
- **Moved or rebuilt the binary?** Run `install-hooks` again so the hook
  entries point at the new path.
