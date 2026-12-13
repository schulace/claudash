#!/usr/bin/env bash
# Live check for "nudges survive a gateway restart": takes the address the
# fake daemon holds for agent:main:main, kills the gateway (hard: no
# gateway_stop hook runs, the harshest case), starts it again with the same
# state dir, and POSTs a nudge to the OLD address (what the real daemon would
# do). The plugin must listen on the same port with the same token and answer
# 204; the nudge then reaches the model. Needs stack.sh (STACK=services plus
# the gateway) up and live.sh already run (main must have a registered inbox).
#   bash live-restart.sh
set -uo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
state="$HOME/.openclaw-w3"; live="$state/live"
dport=$(cat "$live/daemon.port")
listener() { netstat -ano | grep "127.0.0.1:$1 .*LISTENING" | awk '{print $5}' | sort -u | head -1; }
reg=$(curl -s "http://127.0.0.1:$dport/inboxes")
read -r url token < <(bun -e 'const r=JSON.parse(process.argv[1])["openclaw/main/main"]; console.log(r.address.url+" "+r.address.token)' "$reg")
echo "address held by the daemon: $url token ${token:0:8}…"
nulls_before=$(grep -c '"run":"openclaw/main/main".*"address":null' "$live/inbox.ndjson")
nudges_before=$(grep -c 'restart nudge' "$live/mock.jsonl")

pid=$(listener 18703); echo "stopping the gateway (pid $pid)"
taskkill //F //PID "$pid" > /dev/null
for _ in $(seq 40); do [ -z "$(listener 18703)$(listener 18779)" ] && break; sleep 0.5; done
echo "ports free: gateway '$(listener 18703)' inbox '$(listener 18779)'"
code=$(curl -s -o /dev/null -w "%{http_code}" --max-time 2 -X POST -H "authorization: Bearer $token" --data '{"text":"x"}' "$url"); echo "nudge while the gateway is down -> HTTP $code (000 = refused)"

start=$(date +%s.%N)
(cd "$here/../../.." && nohup claudash relay run --service --title "openclaw adapter live gateway (restarted)" --goal "throwaway gateway w3 (port 18703), restarted by live-restart.sh" -- env STACK=gateway bash adapters/openclaw/test/stack.sh >/tmp/w3/gw2.log 2>&1 &)
body=$(bun -e 'console.log(JSON.stringify({text:"[claudash, automated] restart nudge: job train/z went silent"}))')
for i in $(seq 240); do
  code=$(curl -s -o /dev/null -w "%{http_code}" --max-time 6 -X POST -H "authorization: Bearer $token" --data-binary "$body" "$url")
  [ "$code" != 000 ] && break
  sleep 0.5
done
echo "first answer from the old address after the restart: HTTP $code, $(bun -e 'console.log(((Date.now()/1000 - Number(process.argv[1]))).toFixed(1))' "$start") s after the relaunch"
sleep 6
echo "model saw the nudge: $(( $(grep -c 'restart nudge' "$live/mock.jsonl") - nudges_before )) request(s) with it"
echo "unregistrations of main during the restart: $(( $(grep -c '"run":"openclaw/main/main".*"address":null' "$live/inbox.ndjson") - nulls_before )) (must be 0)"
reg2=$(curl -s "http://127.0.0.1:$dport/inboxes")
read -r url2 token2 < <(bun -e 'const r=JSON.parse(process.argv[1])["openclaw/main/main"]; console.log(r.address.url+" "+r.address.token)' "$reg2")
echo "registration after the nudge turn: $([ "$url2 $token2" = "$url $token" ] && echo "same url and token" || echo "CHANGED $url2")"
echo "listener on 18779: pid $(listener 18779) (gateway pid $(listener 18703))"
