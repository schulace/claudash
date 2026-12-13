# Status (2026-12-13, W3)

Work stopped mid-review on the coordinator's instruction; the last commit is WIP (items 2, 4, 6, 8 done and unit-tested, 5 half done, 3, 7, 9, 10 open; none of 2–10 re-checked live).

Built and tested: every spec item except rename, adopt on fork and
background-call tracking (see README "Not done"). Live test: 11/11 scenarios
pass on a throwaway gateway (port 18703).

## Review findings (1–10)

| # | Finding | Status |
|---|---|---|
| 1 | Internal sessions (`internal-session-effects:`, `dreaming-narrative-`) leak runs; gate blocks the memory flush | **Done** (`isInternalSessionKey` in `keyOf`/`target`; triggers `memory`, `manual` skip the gate; unit test). Not re-run live. |
| 2 | Compaction treated as /new | **Done (WIP, unit-tested, not live)**: `session_end{compaction}` remembers `nextSessionId` (or a flag); the matching `session_start`, or any while a turn is active, only updates `sessionId`. |
| 3 | Nudges lost across a gateway restart | Not done: fixed inbox port (config `inboxPort`, default 18769, fall back to random on EADDRINUSE), token persisted under the gateway state dir (`api.runtime.state.resolveStateDir()`/claudash/), no unregister in `gateway_stop`, keep it under 5 s. |
| 4 | Subagent owner sent before `subagent_spawned` | **Done (WIP, unit-tested, not live)**: no owner for `kind === "subagent"` until the parent is known. |
| 5 | Memory growth | **Half done (WIP)**: `Adapter.sweep()` drops idle sessions with nothing pending after `idleTtlMs` (default 6 h), keeps their inbox; unit-tested. Not wired yet: `index.ts` must call `adapter.sweep()` on an unref'd interval (e.g. every 10 min). |
| 6 | Unknown sessions on `session_end` deleted / `subagent_ended` | **Done (WIP, unit-tested)**: `finishUnknown` posts done/error via `runRefFor(key)` and unregisters. |
| 7 | Register/unregister ordering | Not done: chain each run's inbox calls on one promise in `index.ts`. |
| 8 | Subagent timeout reads "done, stopped by you" | **Done (WIP, unit-tested)**: for subagents only `run_stopped` means "stopped by you"; an abort/timeout ends as plain `done`, and an ended record lets `subagent_ended` correct it to `error`. |
| 9 | `projectAttrsVia` caches failures | Not done: delete the cache entry on error / empty result. |
| 10 | Skill: cron runs unregister their inbox | Not done: add one line to `skills/claudash/SKILL.md` "Cron runs". |

## Running the tests

```bash
bun test adapters/openclaw/test/unit.test.ts            # 37 tests
# live (never touches ~/.openclaw or the real daemon; state in ~/.openclaw-w3)
claudash relay run --service --title "openclaw adapter live gateway" --goal "..." -- bash adapters/openclaw/test/stack.sh
claudash relay run --title "openclaw adapter live scenarios" --goal "..." -- bash adapters/openclaw/test/live.sh
```

`live.sh` prints the NDJSON per scenario; `test/drive.sh` runs single steps.
Stop the stack afterwards and check port 18703 is free (the gateway's
launcher can outlive a killed `relay run`).
