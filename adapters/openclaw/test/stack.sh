#!/usr/bin/env bash
# A throwaway OpenClaw gateway with the claudash plugin, for the live test.
# Same approach as openclaw_config/scripts/test-gateway.sh, but self-contained:
# the model is a scripted mock (never Strata) and the claudash daemon is a
# fake that records NDJSON. Foreground; run it as a service:
#   claudash relay run --service --title "openclaw adapter live gateway" \
#     --goal "..." -- bash adapters/openclaw/test/stack.sh
# STACK=services runs only the mock and the fake daemon, STACK=gateway only the
# gateway (reusing their ports): restart the gateway alone to test that nudges
# survive it. The default runs all three.
# State: ~/.openclaw-w3 (never ~/.openclaw). Port 18703 on 127.0.0.1.
# Outputs in ~/.openclaw-w3/live/: ingest.ndjson, inbox.ndjson, mock.jsonl,
# and the ports of the mock and the fake daemon.
set -euo pipefail
port=${1:-18703}
mode=${STACK:-all}
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
win() { (cd "$1" && pwd -W 2>/dev/null || pwd); }
adapter=$(win "$here/..")
helper=$(win "$here/approval-helper")
state="$HOME/.openclaw-w3"
live="$state/live"
mkdir -p "$state/workspace" "$live"
[ "$mode" = gateway ] || rm -f "$live"/*.port
[ -s "$state/token" ] || head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n' > "$state/token"

pids=()
cleanup() { for p in "${pids[@]}"; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT INT TERM

if [ "$mode" != gateway ]; then
  bun run "$here/fake-daemon.ts" "$(win "$live")/ingest.ndjson" "$(win "$live")/inbox.ndjson" "$(win "$live")/daemon.port" & pids+=($!)
  bun run "$here/mock-openai.ts" "$(win "$live")/mock.jsonl" "$(win "$live")/mock.port" & pids+=($!)
fi
for f in daemon.port mock.port; do
  for _ in $(seq 50); do [ -s "$live/$f" ] && break; sleep 0.1; done
  [ -s "$live/$f" ] || { echo "no $f" >&2; exit 1; }
done
dport=$(cat "$live/daemon.port"); mport=$(cat "$live/mock.port")
if [ "$mode" = services ]; then echo "mock :$mport, fake daemon :$dport" >&2; wait; exit; fi

cat > "$state/openclaw.json" <<JSON
{
  gateway: { mode: "local", bind: "loopback", port: $port },
  models: {
    mode: "merge",
    providers: {
      mock: {
        baseUrl: "http://127.0.0.1:$mport/v1",
        api: "openai-completions",
        auth: "none",
        timeoutSeconds: 60,
        models: [{ id: "mock-1", name: "Mock", reasoning: false, input: ["text"], contextWindow: 131072, maxTokens: 4096,
                   cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } }],
      },
    },
  },
  tools: { alsoAllow: ["sessions_spawn"] },
  agents: {
    defaults: {
      model: { primary: "mock/mock-1" }, workspace: "$(win "$state")/workspace",
      // small, so a session with a few KB of history gets a memory flush (an internal session) before its next turn
      compaction: { memoryFlush: { forceFlushTranscriptBytes: "3kb" } },
    },
    // "asker": OpenClaw's own exec approvals (ask on every command), for the needs_input test
    entries: { main: { default: true }, asker: { tools: { exec: { mode: "ask" } } } },
  },
  plugins: {
    load: { paths: ["$adapter", "$helper"] },
    entries: {
      claudash: {
        enabled: true,
        hooks: { allowConversationAccess: true, allowPromptModification: true },
        config: {
          ingestUrl: "http://127.0.0.1:$dport/ingest",
          inboxPort: 18779,
          sessionUrlBase: "https://enclave.example.test",
          approvalStreams: ["enclave-exec", "claudash-test-approval"],
        },
      },
      "claudash-test-approval": { enabled: true },
    },
  },
}
JSON
export OPENCLAW_STATE_DIR="$state" OPENCLAW_CONFIG_PATH="$state/openclaw.json" CLAUDASH_OPENCLAW_DEBUG=1
echo "gateway w3 on 127.0.0.1:$port, mock :$mport, fake daemon :$dport, state $state" >&2
openclaw gateway run --port "$port" --bind loopback --auth token --token "$(cat "$state/token")"
