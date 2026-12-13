# Status (2026-12-13, W3)

Built and tested: every spec item except rename, adopt on fork and
background-call tracking (see README "Not done"). Review items 1–10 are done,
unit-tested (53 tests) and, where OpenClaw 2026.12.10 allows, checked live on a
throwaway gateway (port 18703, state `~/.openclaw-w3`, mock model, fake daemon).

## Review findings (1–10)

| # | Finding | Status |
|---|---|---|
| 1 | Internal sessions (`internal-session-effects:`, `dreaming-narrative-`) leak runs; gate blocks the memory flush | **Done**, unit-tested, **live**: scenario 12 forces memory flushes (`forceFlushTranscriptBytes: 3kb`): the plugin saw their `before_prompt_build` (trigger `memory`, key `…:internal-session-effects:…`), the daemon got 0 runs named `internal-*`. Dreaming not driven. |
| 2 | Compaction treated as /new | **Done**, unit-tested (`session_end{compaction}` + matching `session_start`). Live: scenario 13 (`sessions.compact`, LLM summary from the mock) compacted the session and the run stayed: no reset, no goal gate afterwards. But OpenClaw's built-in compactor keeps the session identity and fires **no** `session_start`/`session_end` (only `before/after_compaction`; `session_end{compaction, nextSessionId}` comes only from a context engine that returns a successor), so the hook path itself can't be driven live without a context-engine plugin (not written). |
| 3 | Nudges lost across a gateway restart | **Done**: `inboxPort` (default 18769, random on EADDRINUSE/EACCES), token in `<stateDir>/claudash/inbox-token` (`api.runtime.state.resolveStateDir()`), no unregister in `gateway_stop`, listener opened at `gateway_start` (opening at `register` answered 503 "runtime is no longer active" while the gateway loaded), nudge delivery retries "Retry the request shortly" (agent DB still preparing) inside 4 s of the daemon's 5 s. The daemon keeps `since` when the same address is registered again (`nudge::register`, read, not changed). **Live**: `test/live-restart.sh` (gateway hard-killed, so no `gateway_stop` runs, then started again): old address refused (000) while down, then 204 once up, same url and token afterwards, 0 unregistrations, the model saw the nudge. Before the retry fix 2 of 4 runs answered 503 at the first try (log: `AgentDatabaseAdmissionError … Retry the request shortly`); after it 3 of 3 answered 204 (the retry branch itself was not hit live, only in the unit test). The graceful `gateway_stop` path is unit-only: no way to stop the gateway gracefully without a service manager. |
| 4 | Subagent owner sent before `subagent_spawned` | **Done**, unit-tested, **live** (scenario 14): every message of the child run carries `owner=openclaw/main/main`, none without. |
| 5 | Memory growth | **Done**: `index.ts` runs `Adapter.sweep()` every 10 min on an unref'd interval started at `gateway_start`, cleared at `gateway_stop` (unit-tested with a fake `setInterval`). Not live (6 h TTL). |
| 6 | Unknown sessions on `session_end deleted` / `subagent_ended` | **Done**, unit-tested. Live check found `sessions.delete` fires `session_end` twice: the second used to post a second `done`; now ignored (`finished` set, unit test). `finishUnknown` takes the hook's agentId. |
| 7 | Register/unregister ordering | **Done**: `src/serial.ts`, one chain per run; a waiting job is replaced by a newer one (unit tests incl. through the plugin with a slow fake daemon; fails without the chain). |
| 8 | Subagent timeout reads "done, stopped by you" | **Done**, unit-tested; **live** (scenario 14): a spawn with `runTimeoutSeconds: 3` over a 25 s exec ends `error "the turn failed"` under its parent. The "abort read as done, then `subagent_ended` corrects to error" path is unit-only (live went straight to error; the reason text is generic). |
| 9 | `projectAttrsVia` caches failures | **Done** (`src/project.ts`: failures and empty answers are asked again), unit-tested. |
| 10 | Skill: cron runs unregister their inbox | **Done** (`skills/claudash/SKILL.md`, "Cron runs"). Live: the cron run registers, then `address: null` at its end. |

## Running the tests

```bash
bun test adapters/openclaw/test/unit.test.ts            # 53 tests
# live (never touches ~/.openclaw or the real daemon; state in ~/.openclaw-w3)
nohup claudash relay run --service --title "openclaw adapter mock+fake daemon" --goal "..." -- env STACK=services bash adapters/openclaw/test/stack.sh >/tmp/w3/services.log 2>&1 &
nohup claudash relay run --service --title "openclaw adapter live gateway" --goal "..." -- env STACK=gateway bash adapters/openclaw/test/stack.sh >/tmp/w3/gw.log 2>&1 &
# wait for http://127.0.0.1:18703/, then (GW_LOG = the gateway's output, for the hook lines)
GW_LOG=/tmp/w3/gw.log claudash relay run --title "openclaw adapter live scenarios" --goal "..." -- bash adapters/openclaw/test/live.sh
nohup bash adapters/openclaw/test/live-restart.sh > /tmp/w3/restart.out 2>&1 < /dev/null &   # kills + restarts the gateway; ~100 s
```

`STACK=` unset runs mock, fake daemon and gateway in one job (the original
way); `services` and `gateway` split them so the gateway can restart alone.
`live-restart.sh` starts the new gateway as a `--service` job writing
`/tmp/w3/gw2.log`; run it detached (under `relay run` it never returns, the
new gateway keeps its pipe), and `claudash relay dismiss --note ...` the failed
job of the gateway it killed. `live.sh` prints the NDJSON per scenario;
`test/drive.sh` runs single steps. Stop by listener pid
(`netstat -ano | grep 127.0.0.1:18703`, `taskkill //F //PID`) and check ports
18703/18779 are free: the gateway's launcher can outlive a killed `relay run`.

Live scenarios: 1–11 as before, 12 memory flush (internal session), 13
compaction, 14 sub-agent timeout. The restart check is separate.
