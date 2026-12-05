# Phase 1 code-map shards — FINAL (Codex failover)

Generated: 2026-12-05 05:20 +0330
Supersedes: the earlier "0 shards produced" report (DPSK-B was saturated then; work was rerouted to Codex).

## Shards produced (all verified on disk, valid JSON)

| Shard | Entries | Bytes | Source area | Provider |
|---|---|---|---|---|
| `executors-codex` | 194 | 133,738 | `~/work/upstream/open-sse/executors` (368 .ts) | Codex, 3 calls, ~99k tok |
| `services-codex` | 45 | 26,642 | `~/work/upstream/open-sse/services` (946 files, sampled ~40) | Codex, 1 call, ~58k tok |
| `xlate-codex` | 3 | 2,260 | `open-sse/translator` (3 files, full read) | Codex, 1 call, ~52k tok |

**Total: 242 file-level entries.** Each validated: exact 6-key schema
(`path, purpose, public_exports, key_functions, side_effects, statefulness`),
list fields are lists, all paths resolve on disk, no duplicates.

## What each covers

### executors (146 root modules + 48 provider helpers)
- `BaseExecutor` dispatch core; lazy alias registry (`index.ts` + `registry.ts`)
- Provider families: cloud/hosted API-key, web-session/OAuth, local runtimes, coding-agent integrations
- Cross-cutting: retries, header injection, reasoning-effort, gzip, proxy, account rotation, SSE, tool-name normalization
- Statefulness: 134 stateless / 45 module-level-cache / 15 instance-stateful

### services (18 families + 11 root files)
compression, combo, usage, autoCombo, tokenRefresh, accountFallback, decision,
rateLimitManager, codexAccount, admission, sessionPool, cache, routing, typesafe,
promptql, browserBackedChat, __tests__
- 31 entries have side effects; 30 have non-empty public_exports

### translators (3 files, fully read)
`bootstrap.ts` (30L), `formats.ts` (14L), `helpers/geminiHelper.ts` (1274L) — 16 public exports cross-checked against source grep.

## Coverage gaps (honest)

- **services sampled, not exhaustive**: 45 of 946 files; compression and combo sampled 3 files each.
- **executors**: 194 of 368 files (root modules + provider helpers; rest are per-provider variants).
- **translators**: only the 3 files in the snapshot dir; upstream has 318 translator files overall (see raw-upstream.json).

## Provider-outage note

DPSK-B (Pi sandbox) was degraded upstream during 04:29–05:20 (20–40s per
1-token request at ZERO load — provider-side, not the box). All 3 shards were
produced by Codex on separate free accounts, bypassing the outage. DPSK-B began
answering again (~23s) at 05:20. Box stayed at 2–3 load / 8 cores, 5+ GB free
throughout — never near overload.

## Operational lessons (saved to memory)

1. DPSK-B free route chokes above ~3–4 concurrent requests; the real cap is
   provider concurrency, not CPU/RAM. Orchestrator now guards on provider latency.
2. Codex `pty=true` is a Hermes terminal param, NOT a codex CLI flag.
   Correct: `proxychains4 -q codex exec --skip-git-repo-check --sandbox danger-full-access -C /home/pedi '<prompt>'`.
3. Codex per-account quota resets on a ~5h rolling window (observed 97%→3% in ~1h), so the pool is reusable across a night, not scarce.

Raw shards: `catchup/shards2/<id>/out/shard.json`; notes: `.../out/REPORT.md`.
