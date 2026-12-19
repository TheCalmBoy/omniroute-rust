# Heavy-load perf gate (Pedro mandate, 2026-12-19)

Pedro: "actually test things, every feature you add everything, test
them before releasing, test them under load, a heavy load so it never
even flinches in normal situations, use subagents, i dont want to see
lags like this ever again" + "pass with breeze barely resources,
optimize until prove cannot optimize anymore."

## Harness

`tools/load_perf.py` seeds a throwaway data dir above Pedro scale
(250 accounts vs his 174, 10k models, 400k history rows vs his 283k),
boots the real release binary, logs in, warms up, then hammers every
dashboard surface concurrently (16 workers x 3 rounds x 14 endpoints
= 672 requests) and fails on any p95 budget breach or error.

CI: `perf_gate` job in `.github/workflows/ci.yml` runs it on every
push/PR and uploads `perf-report.json`. Budgets live in the harness;
tighten as fixes land, never loosen to pass.

Surfaces gated: healthz, dashboard shell, home stats, models,
providers, provider-connections, provider-catalog, account-quotas,
quotas, usage analytics (30d), stats/providers, logs, combos,
settings.

## Findings / fixes

1. **Usage analytics dedupe serialised every durable row to JSON.**
   `analytics_entries` built a `HashMap<String, usize>` by
   `serde_json::to_string` on each of up to 283k entries just to
   dedupe the <=500-entry ring. Replaced with a field hash
   (`twin_key`, no allocation). Same count-matching semantics.

## Evidence

Measured numbers are recorded here after each gate run that changes
budgets or fixes a surface. Local VM is 1.5 shared CPUs with several
parallel cargo builds, so local absolutes are pessimistic; CI runner
numbers are the gate of record.
