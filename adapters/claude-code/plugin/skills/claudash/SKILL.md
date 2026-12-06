---
name: claudash
description: How to run long jobs, take the GPU, and report goals so they show on the claudash dashboard. Use whenever you start anything that runs longer than a minute (training, generation, evaluation, benchmarks, big builds), start a server or watcher, need exclusive GPU access, or set or change what this session is working towards.
---

# Reporting to claudash

The user watches this session and everything it starts on the claudash
dashboard (no tmux windows or visible terminals). This session already
reports itself through the plugin's hooks. Jobs you start only show up if
you start them through the relay.

## Long jobs

```bash
claudash relay run --title "<short title>" --goal "<one sentence>" -- <command>
```

- The job nests under this session and shows status, logs, progress and
  process stats. The user gets pinged if it fails or goes quiet.
- **Run it as a background command** (`run_in_background`) when you need its
  result before you can continue. Claude Code wakes you when it exits, and
  the dashboard shows you as *waiting on that job* rather than as waiting
  for the user.
- **Detached launches** (a new terminal, `nohup`, a scheduled task) aren't
  seen as yours to wait on. Add `--awaited` if you need the result. Also
  carry `CLAUDASH_OWNER` and `CLAUDE_CODE_SESSION_ID` into the new process,
  so the job still nests under this session.
- **Servers and watchers** that never finish (dev servers, file watchers,
  TensorBoard): add `--service`, so they never count as something you wait on.
- Steps inside a job (a script running `claudash relay run` itself) nest
  under the job automatically, and their output isn't recorded twice.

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
  `Epoch 3/30 - loss: 0.21`, `Epoch [1/5], Step [100/600], Loss: 0.2154`

Plain lines are kept as logs. Output only written to a file isn't seen;
`claudash relay watch <file>` picks that up.

## This session's goal

As soon as you understand the task, and whenever it changes:

```bash
claudash relay describe --goal "<one sentence: what you're working towards>"
```

In the Claude desktop app the chat's own title is used. Elsewhere, add
`--title "<3-6 words>"`.

Subagents are titled by their description. Their goal is the line
`Goal: <one sentence>` in the task you give them, else its first line, so
start every subagent brief with one:

```text
Goal: Rewrite the alert engine's states as an explicit transition table.
```

## Taking over another session's jobs

When you continue work whose jobs another session started (you're a fork,
or the user hands you its jobs), adopt them so they show under you, and
you wait on them, instead of under the old session:

```bash
claudash relay adopt claude-code/<old session id>
```

Its open runs move under this session, and jobs it starts later do too.
The old session's id is in its `claudash relay describe` output
(`described claude-code/<id>`) or on its jobs' dashboard rows (`owner …`).

## Jobs that went wrong

A job of yours that goes silent, lost or fails sits in the user's "needs
you" list on the dashboard. If the relay daemon runs on this machine, it
also messages you about it ("[claudash, automated] …"), unless you clear
it first: a failure waits 90 s, and one you ran in the foreground (you
waited on the command) isn't messaged at all. A failing `relay run`
prints the exact `relay dismiss` line to use.
Look into it: read its log, and fix or restart it if that's yours to do.
If it needs the user's decision, tell them.

Once you've dealt with it (fixed it, re-ran it, it's no longer needed, or
it turned out fine), clear it so it stops taking the user's attention,
and say what you did:

```bash
claudash relay dismiss <source/run> --note "wrong data path; fixed and re-ran as train/x-1205-1410"
claudash relay dismiss --note "superseded by the new sweep"     # all of this session's jobs in trouble
claudash relay dismiss <source/run> --archive --note "abandoned approach"  # hide it entirely
```

A dismissed job comes back if its status changes again. Don't dismiss
what the user still has to decide.

Re-running a job with the same `--title` clears its older attempts by
itself: a restart that runs clears lost or stuck ones, and one that
succeeds clears failed ones too. So keep the title when you re-run, and
dismiss by hand only what isn't re-run.

## Asking the dashboard

If the `claudash` MCP server is connected, it answers "what needs me",
"how far along is training" and "pull up the dashboard for this project"
in one call.
