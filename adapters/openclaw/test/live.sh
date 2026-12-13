#!/usr/bin/env bash
# The live test: runs every scenario against the gateway from stack.sh and
# prints the NDJSON each one produced at the fake daemon.
#   bash live.sh            (stack.sh must be up, ideally on a fresh ~/.openclaw-w3)
set -uo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
state="$HOME/.openclaw-w3"; live="$state/live"; ingest="$live/ingest.ndjson"
gwlog=${GW_LOG:-/tmp/w3/gw.log}   # the gateway's output (CLAUDASH_OPENCLAW_DEBUG hook lines)
D() { bash "$here/drive.sh" "$@"; }
touch "$ingest"
mark=$(wc -l < "$ingest")
section() {
  local now; now=$(wc -l < "$ingest")
  if [ "$now" -gt "$mark" ]; then
    tail -n +"$((mark + 1))" "$ingest" | bun -e '
for (const l of (await Bun.stdin.text()).trim().split("\n")) { const {id,ts,level,owner,expect,...r}=JSON.parse(l); console.log("  " + ts.slice(11,23), JSON.stringify(r)); }'
  fi
  mark=$now
  echo; echo "=== $1"
}
wait_for() { # pattern timeout
  for _ in $(seq "$2"); do tail -n +"$((mark + 1))" "$ingest" | grep -q -- "$1" && return 0; sleep 1; done
  echo "  (timed out waiting for $1)"; return 1
}

pkg=$(cd "$(dirname "$(command -v openclaw)")/node_modules/openclaw" && pwd -W)
node "$here/approval-client.mjs" "$pkg" 18703 "$(cat "$state/token")" 5 600 > "$live/approver.log" 2>&1 &
approver=$!
trap 'kill $approver 2>/dev/null' EXIT
sleep 4

echo "=== 1. session start + first prompt (agent:main:main)"
D turn agent:main:main "Hello, first prompt of the live test"
section "2. tool call: the goal gate holds the first exec"
D turn agent:main:main "DO_TOOL show me the environment"
section "3. goal set (relay describe), then an exec with the session's env"
D turn agent:main:main "DO_GOAL set the goal"
D turn agent:main:main "DO_TOOL show me the environment again"
echo "  exec output seen by the model: $(grep -o 'OWNER=[^"]*' "$live/mock.jsonl" | tail -1)"
section "4. a failing turn (provider 400)"
D turn agent:main:main "DO_FAIL please" 2>/dev/null
section "5. plugin approval (requireApproval in before_tool_call), turn sent via chat.send, approver holds 5 s"
D turn agent:main:dashboard:approve "DO_GOAL goal first" >/dev/null
mark=$(wc -l < "$ingest")
D chat agent:main:dashboard:approve "DO_APPROVE please" >/dev/null
wait_for '"turn_ended":true' 40
section "6. OpenClaw exec approval (agent asker, tools.exec.mode ask), via chat.send"
D chat agent:asker:main "DO_GOAL goal under exec approvals" >/dev/null
wait_for '"turn_ended":true' 40
section "7. a cron run (isolated)"
D cron "DO_TOOL from cron"
wait_for '"state":"done"' 20
section "8. nudge to an idle session"
D nudge agent:main:main "job train/x went silent (test nudge, idle)"
wait_for '"turn_ended":true' 40
echo "  model saw: $(grep -o '"decision":{"text":"NUDGE RECEIVED"}' "$live/mock.jsonl" | wc -l) NUDGE RECEIVED replies so far"
section "9. nudge to a running session (steer)"
D turn agent:main:main "DO_SLOW sleep a while" > "$live/slow.out" 2>&1 &
slow=$!
wait_for 'Start-Sleep' 40
D nudge agent:main:main "job train/y failed (test nudge, running)"
wait "$slow"; cat "$live/slow.out"
section "10. stop a running turn (chat.abort)"
D turn agent:main:main "DO_SLOW sleep again" > "$live/slow2.out" 2>&1 &
slow=$!
wait_for 'Start-Sleep' 40
D abort agent:main:main >/dev/null
wait "$slow"
wait_for 'stopped by you' 20
section "11. delete a session (sessions.delete)"
openclaw_env() { OPENCLAW_STATE_DIR="$state" OPENCLAW_CONFIG_PATH="$state/openclaw.json" OPENCLAW_GATEWAY_TOKEN=$(cat "$state/token") "$@"; }
(cd "$state" && openclaw_env openclaw gateway call sessions.delete --params '{"key":"agent:main:dashboard:approve","emitLifecycleHooks":true}' --json | head -5)
wait_for '"state":"done"' 20
section "12. an internal session (memory flush) leaks no run"
big=$(head -c 4000 /dev/zero | tr '\0' x)
D turn agent:main:dashboard:flush "DO_GOAL goal first" > /dev/null
D turn agent:main:dashboard:flush "filler $big" > /dev/null
D turn agent:main:dashboard:flush "one more turn, after the flush should have run" > /dev/null
echo "  memory-flush model requests so far: $(grep -c 'Pre-compaction memory flush' "$live/mock.jsonl")"
echo "  plugin saw internal-session hooks: $(grep -c 'hook before_prompt_build key=agent:[a-z]*:internal-session-effects.*trigger=memory' "$gwlog")"
echo "  runs named internal-* at the daemon: $(grep -c 'internal-session' "$ingest")  (must be 0)"
section "13. compaction keeps the run (sessions.compact on a session with a goal)"
D turn agent:main:dashboard:compact "DO_GOAL goal before compaction" > /dev/null
D turn agent:main:dashboard:compact "DO_TOOL a tool call before compaction" > /dev/null
mark=$(wc -l < "$ingest")
D compact agent:main:dashboard:compact | tr -d '\n ' | cut -c1-200; echo
sleep 2
# OpenClaw's built-in compactor keeps the session identity and fires no session_start/session_end (only before/after_compaction)
echo "  session hooks for the compacted session in the gateway log: $(grep -c 'hook session_[a-z]* key=agent:main:dashboard:compact' "$gwlog") (1 = the original session_start only); session_end reason=compaction anywhere: $(grep -c 'hook session_end .*reason=compaction' "$gwlog")"
D turn agent:main:dashboard:compact "DO_TOOL a tool call after compaction (the goal is still set: no gate)" > /dev/null
echo "  after the compaction: goal_gate events $(tail -n +$((mark + 1)) "$ingest" | grep -c 'dashboard:compact.*goal_gate') (must be 0), run resets $(tail -n +$((mark + 1)) "$ingest" | grep -c 'dashboard:compact.*"surface"') (must be 0)"
section "14. a sub-agent that times out ends as an error under its parent"
D turn agent:main:main "DO_SPAWN please" > /dev/null
wait_for '"state":"error"' 60
sleep 3
section "end"
echo "approver log:"; cat "$live/approver.log"
echo "inbox registrations:"; cut -c1-200 "$live/inbox.ndjson" | tail -n 12
