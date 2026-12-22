# Heavy-load perf gate (Pedro mandate, 2026-12-19)

Pedro: "actually test things, every feature you add everything, test
them before releasing, test them under load, a heavy load so it never
even flinches in normal situations, use subagents, i dont want to see
lags like this ever again" + "pass with breeze barely resources,
optimize until prove cannot optimize anymore."

## Harness

`tools/load_perf.py` seeds a throwaway data dir above Pedro scale
(250 accounts vs his 174, 10k models, 35 combos, 400k history rows
vs his 283k), boots the real release binary against a local mock
upstream, logs in, warms up, then hammers every dashboard/home
surface plus chat dispatch concurrently (16 workers x 3 rounds x
23 tasks = 1104 requests) and fails on any p95 budget breach, any
error, chat not reaching the mock, or peak RSS over 150MB
(sampled from `/proc/<pid>/status` through the hammer phase;
warm/peak/after recorded in the report's `_rss`).

Chat tasks: direct, streaming, and via `combo-0`, each a 26-message
body against the mock (zero artificial upstream latency, so the
budget is gateway overhead: resolve, translate, compress, dispatch,
history/quota writes). Rate pacing is raised in the gate env --
pacing is policy, not performance -- and background auto-updates
are off so the gate dials nothing but the mock.

CI: `perf_gate` job in `.github/workflows/ci.yml` runs it on every
push/PR and uploads `perf-report.json`. Budgets live in the harness;
tighten as fixes land, never loosen to pass.

Surfaces gated: healthz, dashboard shell, home stats,
provider-quotas, combo-health, cache/health, history (days=1,
limit=500 -- the exact home sample), opencode-usage, opencode-free,
models, providers, provider-connections, provider-catalog,
account-quotas, quotas, usage analytics (30d), stats/providers,
logs, combos, settings, chat completions x3.

## Findings / fixes

1. **Usage analytics dedupe serialised every durable row to JSON.**
   `analytics_entries` built a `HashMap<String, usize>` by
   `serde_json::to_string` on each of up to 283k entries just to
   dedupe the <=500-entry ring. Replaced with a field hash
   (`twin_key`, no allocation). Same count-matching semantics.

2. **Analytics cache stampede (found by the expanded gate, first
   CI run: RSS peak 805MB, p95s 0.5-4.2s).** `/v1/usage/analytics`
   and `/v1/stats/providers` materialised the full durable history
   (400k rows -> Vec of records -> Vec of cloned ring entries) per
   cache miss. The 5s dashboard cache hid it while the old hammer
   finished inside the TTL; the expanded hammer outlived the TTL
   and 16 concurrent requests stampeded the scan, saturating tokio
   workers so even `/healthz` queued. Fixes: analytics folds
   streaming rows straight from SQLite (borrowed `AnalyticsRow`,
   no Vec, no per-row `ts_iso`), reads use fresh WAL read-only
   connections instead of one shared mutex, and cached dashboard
   computes are single-flight on a blocking thread
   (`cached_dashboard_body`; combo-health joins the 5s cache).
   `/v1/history` SQL also moved to a blocking thread.

## Evidence

Measured numbers are recorded here after each gate run that changes
budgets or fixes a surface. Local VM is 1.5 shared CPUs with several
parallel cargo builds, so local absolutes are pessimistic; CI runner
numbers are the gate of record.

2026-12-19 budget tightening: worst p95 across the first four CI
`perf-report` artifacts (incl. catchup/main b17fdec) was healthz 40,
dashboard 41, stats 39, models 97, providers 46,
provider-connections 73, provider-catalog 56, account-quotas 43,
quotas 33, analytics 29, stats/providers 28, logs 26, combos 26,
settings 25ms. Budgets cut from 200-1000ms to 100-300ms (~3-4x
worst observed). New home/chat surfaces start at 100-250ms and get
the same treatment from their first CI artifacts.

3. **RSS: allocator arenas, not live data (peak 805 -> 113MB).**
   After the stampede fix, warm RSS was ~77MB but the hammer left
   peak/settled at 168-238MB. Live data was small (biggest
   responses: connections 271KB, history 267KB, catalog 255KB);
   the retention was mimalloc eagerly committing arenas and
   delaying purge, plus per-request Value-tree clones. Fixes:
   dashboard cache stores serialised bytes, embedded provider
   catalog parsed once, catalog/combo-health join the single-flight
   cache (keys carry connection/combo/prefix generations so edits
   show immediately), connections/history serialise borrowed rows
   on a blocking thread, SQLite read connections use a 256KB page
   cache and the analytics scan drops its ORDER BY, tokio threads
   capped (<=4 workers, 8 blocking), and mimalloc is tuned at
   startup via `mi_option_set_default` (arena_eager_commit=0,
   purge_delay=0, arena_purge_mult=1; operator MIMALLOC_* env
   still wins -- setting env in main was too late, the allocator
   reads it before main).

## Final evidence (2026-12-19, CI run 50527229331, PR #217)

All 23 tasks, 1104 requests, 0 errors, mock hits 147/147.
Worst p95 27ms (models, provider-connections); history 26ms;
chat direct/stream/combo p95 11/9/9ms; home endpoints p95
7-14ms. RSS warm 51MB, peak 113MB, settled 94MB (budget 150MB).
Budgets then tightened again to ~3x worst observed p95 across
the fix runs (most surfaces 50-80ms, history/models 150ms,
chat 60-80ms).

Known seed-realism gaps: `loadprov-*` providers are not registry
providers, so provider-quotas/account-quotas/combos/models
responses are smaller than Pedro's real ones (564B/13B/13B/32KB).
The compute paths are exercised; payload-size realism for those
four is a follow-up if they ever regress.

4. **Rebase onto newer main exposed two more (PR #227).** Logs:
   the `log_facets` fast path keyed on `clauses.is_empty()` after
   the ring-partition bound was added, so any non-empty ring
   forced a 400k-row GROUP BY per poll (p50 360ms, starving other
   surfaces); the boundary twin check paid the same grouped scan,
   and the singleflight cache key included the ever-moving bound
   so polls never hit it. Fixed: unfiltered facets read
   `log_facets` and subtract the indexed post-bound range,
   boundary check is rows-only, unfiltered cache key drops the
   bound (durable half may lag it by the 5s TTL, ring stays live).
   Cache/health: full-history aggregate ran uncached on the
   shared connection (p50 >1s at 16 workers); now single-flight
   cached and read via a WAL reader. Seed now creates the full
   production schema (boot migrations over 400k rows inflated
   warm RSS ~60MB; the gate measures steady state) and connection
   page caches are 1MB.

Final on current main (CI run 50529560939): all p95 <=35ms,
logs p95 8ms, cache/health 7ms, chat 10-12ms, RSS warm 75 /
peak 143 / settled 124MB, test suite green, PR mergeable clean.

- 2026-12-22: integration head ae17585 perf job hit 20m timeout and macos queued-cancelled; retriggering CI once to distinguish flake from regression.
- 2026-12-22 root cause: per-request INFO log (partition D) filled load_perf undrained stdout PIPE (64KB) mid-hammer; gateway threads blocked on log writes. Harness now logs to a file. Local full-scale: 1104 req/1.7s, RSS peak 101MB, import 41.8s at scale 3, PASSED.
- 2026-12-22 d68ef06 CI: perf/windows/macos/supply green, test suite red once (green on ae17585+9fded19, local cargo test all-features exit 0, 1416 lib tests). Retriggering; no actions-write on PAT for rerun-failed-jobs.
