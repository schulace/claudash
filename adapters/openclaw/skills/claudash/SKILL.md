---
name: claudash
description: How to run long jobs, take the GPU, and report goals so they show on the claudash dashboard, from OpenClaw, and how to answer "what needs me / what's idle / what needs input / what errored" and "clear the error and lost jobs". Use whenever you start anything that runs longer than a minute (training, generation, evaluation, benchmarks, big builds), start a server or watcher, need exclusive GPU access, set or change what this session is working towards, or the user asks about or wants to clear what's on the dashboard.
---

# Reporting to claudash (OpenClaw)

The user watches this session and everything it starts on the claudash
dashboard (no tmux windows or visible terminals). The claudash plugin
already reports this OpenClaw session as the run
`openclaw/<agentId>/<session>` (for example `openclaw/main/main`; the
system prompt names yours), and every exec call gets `CLAUDASH_OWNER` set to
it. Jobs you start only show up if you start them through the relay.

Write shell commands as bash: on this PC exec runs them in MSYS2 bash, with
`/c/...` paths.

## Long jobs

```bash
claudash relay run --title "<short title>" --goal "<one sentence>" -- <command>
```

The job nests under this session and shows status, logs, progress and
process stats. The user gets pinged if it fails or goes quiet.

On Windows every process exec starts is killed when the OpenClaw gateway
exits or restarts, `background: true` included. So choose by how long it
runs and whether it may die with the gateway:

- **Short enough to wait for** (a few minutes: a build, a quick eval): run
  it in the foreground, with an exec `timeout` long enough for it.
- **Long (training, generation, overnight work)**: detach it from the
  gateway with `detach` (a bash function exec provides on this PC), and mark
  it awaited if you need its result later:

  ```bash
  mkdir -p ~/logs
  detach ~/logs/<name>.log claudash relay run --awaited --title "<title>" --goal "<goal>" -- <command>
  ```

  It prints the new PID and returns at once; the job survives gateway
  restarts and still nests under this session (the environment, with
  `CLAUDASH_OWNER`, goes along). End your turn rather than waiting: the
  claudash daemon messages this session when the job fails, goes silent or
  is lost (see below), not OpenClaw. Check on it with the claudash MCP tools
  (`progress`, `run_status`, `recent_logs`) or its log, not by polling in a
  loop. Never use `nohup … &`: it dies with the gateway too.
- **Servers and watchers** that never finish (dev servers, file watchers,
  TensorBoard): add `--service`, so they never count as something you wait
  on. Detach them the same way if they must outlive a gateway restart; exec
  `background: true` is fine only for something that may die with it.
- Steps inside a job (a script running `claudash relay run` itself) nest
  under the job automatically.

## The GPU

```bash
claudash relay lock gpu0 --exclusive -- <command>
```

It waits its turn behind a running job instead of starting a second one,
and releases the GPU when the command exits. Combine it with `detach` and
`relay run` for long GPU jobs:

```bash
detach ~/logs/<name>.log claudash relay run --awaited --title "<title>" --goal "<goal>" -- claudash relay lock gpu0 --exclusive -- <command>
```

## Progress the dashboard can chart

Print one of these and it becomes a metric and a progress bar:

- `key=value` lines: `epoch=3 epoch_total=30 loss=0.21`
- tqdm bars
- usual trainer output: `{'loss': 0.42, 'epoch': 1.0}`,
  `Epoch 3/30 - loss: 0.21`

Plain lines are kept as logs. Output only written to a file isn't seen;
`claudash relay watch <file>` picks that up.

## This session's goal

As soon as you understand the task, and whenever it changes:

```bash
claudash relay describe --title "<3-6 words>" --goal "<one sentence: what you're working towards>"
```

Until it's set, the plugin holds back the session's first exec, edit or
write once and asks for it.

## Taking over another session's jobs

For another session's jobs (the user hands them to you):

```bash
claudash relay adopt openclaw/<agentId>/<old session>    # or pi/<id>, claude-code/<id>
```

## Jobs that went wrong

A job of yours that goes silent, lost or fails sits in the user's "needs
you" list. If the relay daemon runs on this machine, it also messages you
about it ("[claudash, automated] …"): it steers a running turn, or starts a
turn when the session is idle. A failure waits 90 s first, so a failure you
saw yourself can be dismissed before that. Look into it: read its log, and
fix or restart it if that's yours to do. If it needs the user's decision,
tell them. Once dealt with, clear it and say what you did:

```bash
claudash relay dismiss <source/run> --note "wrong data path; fixed and re-ran as train/x-1205-1410"
claudash relay dismiss --note "superseded by the new sweep"     # all of this session's jobs in trouble
```

Re-running a job with the same `--title` clears its older attempts by
itself. Don't dismiss what the user still has to decide.

## Cron runs

Cron (automation) sessions aren't on the dashboard, neither their runs nor
their trigger checks, so in one skip `claudash relay describe` (it fails: no
run). Jobs it starts with `claudash relay run` are top-level runs of their own;
detach long ones as above, since nobody is waiting in that session. The daemon's
nudges about them reach no one.

## Asking the dashboard

The `claudash` MCP server (`mcp.servers.claudash` in the OpenClaw config;
here its tools are `claudash__<name>`) answers in one call. For questions
about everything on the dashboard, pass neither `cwd` nor `project`; pass
`cwd` only when the user means this project.

- "What needs me?", "what's idle?", "what needs input?", "what errored a
  while ago?": `needs_attention`. It lists everything in "needs you",
  grouped by status (needs input, idle, error, lost, silent), each group
  oldest first with how long it has been like that, and names the oldest
  failure and how many are over a day old. Answer from the groups the user
  asked about; summarise long error/lost groups (count, oldest, the few
  that look real) rather than pasting every line.
- "How far along is training?": `progress`; one run in detail:
  `run_status`; "pull up the dashboard": `dashboard_url`.

### Clearing errors and lost jobs

"Clear all the error and lost jobs" (or "get rid of the failures"):
`clear_runs` with `status: ["error", "lost"]` and no `cwd`/`project`. It
archives every matching run in "needs you" in one call: gone from the
overview and "needs you", data kept. Then tell the user how many went, by
status.

- The user said to clear them: call it directly. If they're only asking
  what would go, or the request is vague ("clean up the dashboard"), call
  it with `dry_run: true` first and show the count.
- `older_than: "1d"` keeps recent failures ("clear the old errors").
- `only_needs_you: false` also takes old error/lost runs already dismissed
  from "needs you"; only when the user wants those gone too.
- Undo: the same call with `archived: false`.
- Never put `running`, `idle` or `needs_input` in `status` unless the user
  named those; idle and waiting agents are the user's conversations.
- For your own jobs that you dealt with, keep using `claudash relay
  dismiss` with a note (above); `clear_runs` is for the user's clean-ups.
