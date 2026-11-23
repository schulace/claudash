# Connecting Claude Code to dash

What you get: each Claude Code session shows up on the dashboard as a run
under its **project** (the git repo it's working in). Its status updates
live (running, needs input, idle), its task list becomes a progress bar,
and you get a ping when it waits on you. Anything the agent starts through
`dash relay run` nests under the session.

How it works: Claude Code runs a **hook** at every lifecycle event
(session start, tool use, permission prompt, stop…). The hook calls
`dash relay hook <Event>`, which turns the event into dash messages and
sends them to the server. The relay works out the project from the
session's working directory, so there's nothing to configure per project.

---

## 1. Install the `dash` binary somewhere stable

The hook entries in Claude Code's settings point at the binary's full path,
so use an installed copy, not `target/debug` (which changes on every
rebuild).

```bash
cd ~/prog/dash
cargo install --path crates/dash      # → ~/.cargo/bin/dash(.exe), on PATH
dash --version
```

**Name clash:** Debian/Ubuntu and Git for Windows ship a shell called
`dash` too (`/usr/bin/dash`). In Git Bash, which is what Claude Code's Bash
tool uses on Windows, `/usr/bin` comes before `~/.cargo/bin`, so a bare
`dash` runs that shell. Hooks aren't affected, because they use the full
path. Anywhere else, call it by its full path, `~/.cargo/bin/dash.exe`.

Do this on every machine where Claude Code runs. That includes **WSL**, if
you also run Claude Code there: build it inside WSL so you get a Linux
binary.

## 2. Point the relay at your server

Create the relay config:
- Windows: `%APPDATA%\dash\relay.toml`
- Linux / WSL: `~/.config/dash/relay.toml`
- macOS: `~/Library/Application Support/dash/relay.toml`

```toml
server = "http://127.0.0.1:7700"   # or http://192.168.1.16:7700 from another machine
token  = "dash_in_..."             # an ingest token (see below)
```

**The ingest token** is the `token = …` line under `[[ingest]]` in the
server's `<data_dir>/tokens.toml`. The server prints it on first start.
With the Docker image, read the file from the volume:
`docker run --rm -v dash_dash-data:/v:ro alpine cat /v/tokens.toml`.
It's a different token from the UI login token. Because the token sits in
plain text in `relay.toml`, keep the file readable only by you. If you'd
rather not store it there, use `token = "env:DASH_TOKEN"` and set
`DASH_TOKEN` in the environment Claude Code starts from.

**From WSL to a server on Windows:** the server must listen beyond
loopback (`bind = "0.0.0.0:7700"` in its `dash.toml`), and port 7700 must
be allowed in Windows Firewall. Use the Windows machine's LAN address as
`server` (with WSL's mirrored networking, `127.0.0.1` also works).

Check it:

```bash
dash relay send --run test/hello msg="hello from $(hostname)"
```

A run `test/hello` should appear on the dashboard.

## 3. Install the hooks

For **every project** on this machine (recommended):

```bash
dash relay install-hooks --user          # shows the change to ~/.claude/settings.json
dash relay install-hooks --user --yes    # writes it (keeps a .bak)
```

Or for **one project only** (writes `<repo>/.claude/settings.json`, which
you may not want to commit):

```bash
dash relay install-hooks --project ~/prog/adfucker --yes
```

This adds one entry per event, each like
`<path to dash> relay hook PreToolUse`. Your other hooks are kept.
Re-running it is safe: it replaces its own entries and nothing else.

**Restart your Claude Code sessions**: hooks are read when a session
starts.

## 4. Check the project it will use

```bash
cd ~/prog/adfucker
dash relay project
#  id:   github.com/schulace/adfucker
#  name: adfucker
#  root: C:/Users/schulace/prog/adfucker
```

The id is the repo's `origin` remote, normalized, so the same repo checked
out on Windows, in WSL and on another machine is **one project**. A repo
with no remote uses its root folder instead. Outside any git repo there's
no project, and the run shows under "No project". A session that runs `cd`
into another repo is picked up at its next hook.

On the dashboard, give each project a priority (pinned, high, normal, low
or hidden) from its chip. Priorities order "Needs you", and a hidden
project's alerts don't notify you.

## 5. Let the agent's own jobs nest under the session

At session start the hook appends `export DASH_OWNER=claude-code/<session>`
to the file Claude Code gives it (`CLAUDE_ENV_FILE`). Claude Code then sets
that variable for the Bash commands it runs. Anything started through the
relay picks it up and shows up **under the session** on the dashboard, in
the same project.

Tell the agent to use the relay. Add something like this to the repo's
`CLAUDE.md` (or `~/.claude/CLAUDE.md` for all projects):

```markdown
## Reporting to dash
- Run long jobs (training, benchmarks, builds over a minute) through the relay so
  they show on the dashboard: `dash relay run -- <command>`.
- Print progress as logfmt lines, e.g. `echo "epoch=$e epoch_total=30 loss=$loss"`;
  tqdm bars are picked up automatically.
- For exclusive GPU access (benchmarks, timing): `dash relay lock gpu0 --exclusive -- <command>`.
  It waits its turn, and releases the lock when the command exits.
```

## 6. Optional: run the relay daemon

Hooks work without it: each one tries a direct send, waiting at most
25 ms. If the server isn't reachable, the hook queues to disk, and the
queue is sent first by the next hook that gets through. With the daemon
running, hooks only drop a file and return, and the daemon also watches
files and takes UDP and HTTP input:

```bash
dash relay daemon
```

Run it in a terminal you leave open, or as a login task on Windows (Task
Scheduler, "At log on": `dash relay daemon`). Only one daemon can run per
machine; a second one refuses to start.

---

## What each Claude Code event does

| Claude Code event | On the dashboard |
|---|---|
| SessionStart | a run `claude-code/<session id>` (cwd, model, project), status **running** |
| UserPromptSubmit, PreToolUse | **running** |
| PostToolUse | a `tool_use` event, `tools.calls` metric |
| Task list changes (TaskCreate/TaskUpdate/TodoWrite) | `todo.done` / `todo.total` / `todo.current` → a progress bar "step 3 of 7: …" |
| PermissionRequest, Notification (permission prompt) | **needs input** + alert after 30 s |
| Stop, Notification (idle) | **idle** + alert after 30 s |
| SubagentStart / SubagentStop | a child run under the session |
| SessionEnd | **done** |

## Troubleshooting

- **Nothing shows up.** Run `dash relay send --run test/x msg=hi`. If that
  fails, check `server`/`token` in `relay.toml`, the firewall, and that the
  server is running (`dash health --url http://<server>:7700`).
- **Sessions appear, but under "No project".** Run `dash relay project` in
  the session's directory: it must be inside a git checkout.
- **Hook errors** are never shown to Claude Code (hooks always exit 0).
  They go to the relay's state dir: `hook-errors.log` in
  `%LOCALAPPDATA%\dash\relay\` (Windows) or `~/.local/share/dash/relay/`
  (Linux).
- **The agent's scripts don't nest under the session.** Check `echo
  $DASH_OWNER` inside the session. If it's empty, the session started before
  the hooks were installed: restart it.
- **Moved or rebuilt the binary?** Run `install-hooks` again so the hook
  entries point at the new path.
