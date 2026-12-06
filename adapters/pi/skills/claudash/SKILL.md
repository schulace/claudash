---
name: claudash
description: How to run long jobs, take the GPU, and report goals so they show on the claudash dashboard, from pi. Use whenever you start anything that runs longer than a minute (training, generation, evaluation, benchmarks, big builds), start a server or watcher, need exclusive GPU access, or set or change what this session is working towards.
---

# Reporting to claudash (pi)

The user watches this session and everything it starts on the claudash
dashboard (no tmux windows or visible terminals). This pi session already
reports itself as the run `pi/<session id>` through the claudash extension,
and `CLAUDASH_OWNER` is set in your shell. Jobs you start only show up if
you start them through the relay.

## Long jobs

```bash
claudash relay run --title "<short title>" --goal "<one sentence>" -- <command>
```

The job nests under this session and shows status, logs, progress and
process stats. The user gets pinged if it fails or goes quiet.

pi's bash tool waits for the command and has no background mode. Choose:

- **Short enough to wait for** (a few minutes, a build, a quick eval): run
  it in the foreground. Give the bash call a `timeout` long enough for it.
- **Long (training, generation, overnight work)**: start it detached so the
  turn can end, and mark it awaited if you need its result later:

  ```bash
  nohup claudash relay run --awaited --title "<title>" --goal "<goal>" -- <command> >/dev/null 2>&1 &
  ```

  `CLAUDASH_OWNER` is already exported, so the job still nests under this
  session. Check on it later with the claudash MCP tools (`progress`,
  `run_status`, `recent_logs`) or its log, not by polling in a loop.
- **Servers and watchers** that never finish (dev servers, file watchers,
  TensorBoard): add `--service`, so they never count as something you wait
  on.
- Steps inside a job (a script running `claudash relay run` itself) nest
  under the job automatically.

## The GPU

```bash
claudash relay lock gpu0 --exclusive -- <command>
```

It waits its turn behind a running job instead of starting a second one,
and releases the GPU when the command exits.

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

## Taking over another session's jobs

`/fork` does this by itself. For another session's jobs (the user hands
them to you):

```bash
claudash relay adopt pi/<old session id>      # or claude-code/<id>
```

## Jobs that went wrong

A job of yours that goes silent, lost or fails sits in the user's "needs
you" list. If the relay daemon runs on this machine, it also messages you
about it ("[claudash, automated] …"); a failure waits 90 s first, so a
failure you saw yourself can be dismissed before that. Look into it: read its log, and fix or restart it if that's
yours to do. If it needs the user's decision, tell them. Once dealt with,
clear it and say what you did:

```bash
claudash relay dismiss <source/run> --note "wrong data path; fixed and re-ran as train/x-1205-1410"
claudash relay dismiss --note "superseded by the new sweep"     # all of this session's jobs in trouble
```

Re-running a job with the same `--title` clears its older attempts by
itself. Don't dismiss what the user still has to decide.

## Asking the dashboard

The `claudash` MCP server (configured in `~/.pi/agent/mcp.json`) answers
"what needs me", "how far along is training" and "pull up the dashboard
for this project" in one call.
