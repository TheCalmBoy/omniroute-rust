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
