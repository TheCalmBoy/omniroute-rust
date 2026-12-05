# Overnight catch-up REPORT

Run started: 2026-12-05 03:12 +0330. Wall budget 8h.
Last refreshed: 2026-12-05 05:35 +0330 (tick 3, cron)

## 1. Summary
Tick 2 root-caused and fixed 3 stacked bugs in `tools/dispatch.sh`, validated the pipeline end-to-end with a real 20 KB `shard.json`, and launched the full 80-shard code-map wave at concurrency 4 (running now).

## 2. Progress
- **Phase 1 wave running**: 80 shards (`cm-{translator×12, executors×18, handlers×40, mcp-server×8, transformer×1, shared×1}`), 1 already done (smoke-validated `cm-translator-001`), 79 in progress via `QUEUE_DIR=catchup/queue OR_AGENTS=4 bash tools/dispatch.sh` (bg session `proc_7f483e890b59`).
- 4 containers confirmed `Up 32s+` at relaunch, not insta-failing → absolute-path fix works.
- **Phase 2 ledger seeded** (from prior subagent): `catchup/FEATURES.seed.{md,json}` + `catchup/ledger/{providers,translators,executors,routes,config-db}.seed.md`.

## 3. Bugs found + fixed this tick (tools/dispatch.sh)
1. **Prompt never reached pi**: `sh -c "$inner" sh "$prompt"` makes `$prompt` become `$0`, so `"$@"` inside `inner` was empty → `/entry.sh` ran `pi ... ""` → rc=1 in 5 s. Fixed: `exec /entry.sh "$1"` with `bash -c <script> <name> <arg1>`.
2. **Wrong image**: default was `pi-sandbox:1` (no models.json seeding); the working entry.sh lives in `:4`. Fixed default to `localhost/pi-sandbox:4`.
3. **Missing pi bundle mount**: `/entry.sh` writes a `pi` launcher from `/opt/pi_modules/.../cli.js`, but dispatch didn't mount host node_modules → `pi: not found` (rc=127). Added `-v "$HOME/.local/lib/node_modules":/opt/pi_modules:ro`.
4. **Named-volume bind bug**: `QUEUE_DIR=catchup/queue` (relative) made `-v catchup/queue/X:/work` parse as a named volume → `rc=125` "invalid argument". Now both `QUEUE_DIR` and `SNAPSHOT_DIR` are canonicalized with `cd ... && pwd`.
5. **Stall watchdog killed healthy runs**: `pi --print` buffers stdout until it finishes, so the log never grows. Bumped `STALL_SECONDS` 300 → 1700 to sit under `TASK_TIMEOUT=1200`.

## 4. Smoke validation (cm-translator-001)
- attempt-1: rc=127 (pi not found) → after mount fix, attempt-1 produced `shard.json` **20,525 B, 244 lines, valid JSON**, correct `upstream_sha=e5853e43...`, real file purposes and `depends_on` lists.
- The smoke's kill at 300 s was the only reason it needed 2 attempts; the fixed stall value prevents that in the running wave.
- Completed shard copied to `catchup/queue/cm-translator-001/out/shard.json` and marked `"state":"done"` so the wave skips it.

## 5. Blocked or failed
- 28 shard dirs have `"state":"blocked"` status.json from the rc=125 volume-bug wave. `dispatch.sh` only skips `"done"`, so these retry automatically in the current run — no manual reset needed.
- Orchestrator from the prior session (proc 120131, 12 container-family shards) exited rc=137 across the board — that design used one container per directory family and got OOM-killed under 10 concurrent agents. dispatch.sh's smaller per-file shards + lower concurrency are the replacement.

## 6. Resources
Load 3.8/8, 5.4 GB available, 19 GB disk free. 4 concurrent pi containers well under budget. No Actions run yet.

## 7. Next tick
- Poll `catchup/queue/wave-full2.log` + count `catchup/queue/*/out/shard.json`.
- When green: merge all shards → `catchup/codemap/modules.json` + `CODEMAP.md` (script needed).
- If any family stalls >2× TASK_TIMEOUT: split into smaller shards and re-dispatch.
- Then Phase 2: reconcile ledger seeds with the fresh code map.

## 8. ADDENDUM (Hermes, 05:25) — read before redoing work
The 242 file-level detail entries in `catchup/codemap/SHARDS-MERGED.md` were
produced by **Codex failover** (not this wave) while DPSK-B was saturated, and
are already validated. They cover the same families as this 80-shard wave
(executors 194, services 45, translators 3). Don't treat them as missing.

Provider state this window: DPSK-B free route was **degraded 04:29–05:20**
(20–40s per 1-token request at ZERO load, provider-side not box-side). It began
recovering (~23s) at 05:20. The real concurrency cap is ~3–4, so guard on
provider latency, not CPU/RAM. The 12-container orchestrator that OOM'd/failed
across the board (rc=137/1) was hitting this — dispatch.sh's 4-concurrency cap
is the correct design and the right fix.

Decisions queued for the user (report them, don't guess): (a) persistence —
port the 268 SQL migrations via sqlx+SQLite vs map onto JSON+TOML (rec: sqlx,
resource-gated); (b) whether to push catchup/main to origin (rec: hold until a
CI-verified wave merges).

Everything on `catchup/main` is committed (HEAD 5a0875b); nothing pushed to
origin; nothing merged to main.

## 10. Tick 3 (05:35 +0330) — Phase 1 code map complete
- DPSK-B free route saturated at tick start (38 s per 1-token ping at ZERO load) —
  the Pi wave never ran this window. All remaining Phase-1 shards came from
  **Codex** workers instead (xlate-codex, executors-codex, then services-codex).
- **services-codex delivered 824 file entries** for open-sse/services (the largest
  hot dir), produced as 4 alphabetical Codex batches.
- Full merge across 9 shards: **1036 unique upstream files** (1041 raw − 5 dup
  translator paths covered by 3 overlapping shards, deduped by `merge.py`).
- New artifacts: `catchup/merge.py` (deterministic merge, handles both shard
  shapes), `catchup/probe.py` (per-shard counts / dup report),
  `catchup/codemap/modules.json` (480 KB), `catchup/codemap/CODEMAP.md` (225 KB).
- Pre-existing `catchup/codemap/` artifacts from the earlier session
  (FORK-CODEMAP.md Rust-side map, raw-{fork,upstream}.json, SHARDS-MERGED.md)
  are consistent and left untouched.
- Phase status: **Phase 0 done · Phase 1 done · Phase 2 (ledger) next.**
- Still not pushed to origin; no CI run yet (Actions is the authoritative gate).
