# Status (2026-12-13, W3)

Built and tested: every spec item except rename, adopt on fork and
background-call tracking (see README "Not done"). Live test: 11/11 scenarios
pass on a throwaway gateway (port 18703).

## Review findings (1–10)

| # | Finding | Status |
|---|---|---|
| 1 | Internal sessions (`internal-session-effects:`, `dreaming-narrative-`) leak runs; gate blocks the memory flush | **Done** (`isInternalSessionKey` in `keyOf`/`target`; triggers `memory`, `manual` skip the gate; unit test). Not re-run live. |
| 2 | Compaction treated as /new (`session_end{compaction, nextSessionId}` then `session_start`) | Not done: remember `nextSessionId` on compaction; on the matching `session_start` only update `sessionId` (also when `s.active`). |
| 3 | Nudges lost across a gateway restart | Not done: fixed inbox port (config `inboxPort`, default 18769, fall back to random on EADDRINUSE), token persisted under the gateway state dir (`api.runtime.state.resolveStateDir()`/claudash/), no unregister in `gateway_stop`, keep it under 5 s. |
| 4 | Subagent owner sent before `subagent_spawned` | Not done: in `ensure`, owner `undefined` for `kind === "subagent"` without a known parent. |
| 5 | Memory growth | Not done: `lastSeen` + TTL sweep of idle sessions with nothing pending (keep their inbox). |
| 6 | Unknown sessions on `session_end` deleted / `subagent_ended` | Not done: post `done`/`error` via `runRefFor(key)` and unregister. |
| 7 | Register/unregister ordering | Not done: chain each run's inbox calls on one promise in `index.ts`. |
| 8 | Subagent timeout reads "done, stopped by you" | Not done: for subagents use only `run_stopped` for "stopped by you"; keep an ended record so `subagent_ended` can patch to `error`. |
| 9 | `projectAttrsVia` caches failures | Not done: delete the cache entry on error / empty result. |
| 10 | Skill: cron runs unregister their inbox | Not done: add one line to `skills/claudash/SKILL.md` "Cron runs". |

## Running the tests

```bash
bun test adapters/openclaw/test/unit.test.ts            # 32 tests
# live (never touches ~/.openclaw or the real daemon; state in ~/.openclaw-w3)
claudash relay run --service --title "openclaw adapter live gateway" --goal "..." -- bash adapters/openclaw/test/stack.sh
claudash relay run --title "openclaw adapter live scenarios" --goal "..." -- bash adapters/openclaw/test/live.sh
```

`live.sh` prints the NDJSON per scenario; `test/drive.sh` runs single steps.
Stop the stack afterwards and check port 18703 is free (the gateway's
launcher can outlive a killed `relay run`).
