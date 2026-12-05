# Upstream Delta: v3.8.50 (5458026c) -> v3.8.55 edge (e5853e43)

_Recovered from raw-upstream.json (DELTA.md was lost)._

## Scale

- Upstream total LOC (sum): 4,994,407
- Upstream route files: 850 | server-registered: 0
- Executors entries: 154 | Translators: 318 | Services: 1267

## Fork (Rust) side

- Rust src LOC: 44,222 over 57 files
- Fork routes: 6 | executors: 3 | translators: 5

## Headline gap

- Upstream added 109 SQL migrations (163-241); fork has NO SQL (JSON+TOML only) -> structural divergence, needs user decision.
- Upstream added 85 executors + 74 provider ids, 37 translators, 156 route files, 864 env vars vs fork 93 routes / 7 executor modules / 4 translators.
