#!/usr/bin/env bash
# Drives the live-test gateway started by stack.sh (port 18703, ~/.openclaw-w3).
#   bash drive.sh turn <sessionKey> <message>     one CLI turn (waits)
#   bash drive.sh chat <sessionKey> <message>     chat.send through the gateway (Control UI path)
#   bash drive.sh approve                         allow-once every pending approval
#   bash drive.sh nudge <sessionKey> <text>       POST to that session's registered inbox
#   bash drive.sh abort <sessionKey>              chat.abort
#   bash drive.sh compact <sessionKey>            sessions.compact (LLM summary)
#   bash drive.sh cron <message>                  add an isolated cron job and run it once (waits)
#   bash drive.sh show [n]                        the last n ingest lines, compact
# Never touches ~/.openclaw.
set -euo pipefail
state="$HOME/.openclaw-w3"; live="$state/live"
export OPENCLAW_STATE_DIR="$state" OPENCLAW_CONFIG_PATH="$state/openclaw.json"
export OPENCLAW_GATEWAY_TOKEN; OPENCLAW_GATEWAY_TOKEN=$(cat "$state/token")
cd "$state"
call() { openclaw gateway call "$1" --params "$2" --json "${@:3}"; }

case ${1:?command} in
  turn) openclaw agent --session-key "$2" --message "$3" --json | bun -e 'const j=await Bun.stdin.json(); console.log("turn:", j.status ?? j.result?.status ?? "", JSON.stringify(j.result?.meta?.finalAssistantMessageRawText ?? j.result?.payloads?.[0]?.text ?? j.error ?? ""))' ;;
  chat) call chat.send "$(bun -e 'console.log(JSON.stringify({sessionKey:process.argv[1],message:process.argv[2],idempotencyKey:crypto.randomUUID()}))' "$2" "$3")" --admin ;;
  approve)
    ids=$(openclaw approvals pending --json | bun -e 'const j=await Bun.stdin.json(); for (const a of j.approvals ?? []) console.log(a.id)')
    for id in $ids; do echo "resolving $id"; openclaw approvals resolve "$id" allow-once; done
    [ -n "$ids" ] || echo "no pending approvals" ;;
  nudge)
    reg=$(curl -s "http://127.0.0.1:$(cat "$live/daemon.port")/inboxes")
    run=$(bun -e 'const {runRefFor}=await import(process.argv[2]); console.log(runRefFor(process.argv[1]))' "$2" "$(cd "$(dirname "$0")/../src" && pwd -W)/naming.ts")
    url=$(bun -e 'const r=JSON.parse(process.argv[1])[process.argv[2]]; console.log(r.address.url+" "+r.address.token)' "$reg" "$run")
    set -- "$2" "$3" $url
    body=$(bun -e 'console.log(JSON.stringify({text:process.argv[1]}))' "[claudash, automated] $2")
    curl -s -o /dev/null -w "nudge -> HTTP %{http_code}\n" -X POST -H "authorization: Bearer $4" --data-binary "$body" "$3" ;;
  compact) openclaw sessions compact "$2" --json ;;
  abort) call chat.abort "{\"sessionKey\":\"$2\"}" ;;
  cron)
    id=$(openclaw cron add --cron "0 0 1 1 *" --disabled --name "w3 cron $(date +%s)" --message "$2" --session isolated --no-deliver --json | bun -e 'const j=await Bun.stdin.json(); console.log(j.id ?? j.job?.id)')
    echo "cron job $id"
    openclaw cron run "$id" --wait --wait-timeout 2m --json | bun -e 'const j=await Bun.stdin.json(); console.log("cron run:", j.status, j.completionStatus ?? "", j.runId ?? "")' ;;
  show) tail -n "${2:-20}" "$live/ingest.ndjson" | bun -e '
for (const l of (await Bun.stdin.text()).trim().split("\n")) { const m=JSON.parse(l); const {id,ts,level,owner,expect,...r}=m;
  console.log(ts.slice(11,23), JSON.stringify(r)); }' ;;
  *) echo "unknown command $1" >&2; exit 2 ;;
esac
