# Product direction measurement — user voice note (2026-12-06)

The user recorded a voice note in the crashed Hermes session `cae9dc84` asking for a
product-direction reset (editable config, palette, combos, cache, pruning obsolete
providers/UI). This file is the **measured** response: every number below is read from
the working tree or the upstream clone (`~/work/upstream`), not estimated. No `src/`
edit was made this tick — the catch-up deliverables (`wave-sqlite/TASK.md`,
`wave-xlate/TASK.md`) are unchanged and still dispatch-ready.

## What the user asked for (7 asks, ranked by measured leverage)

1. **Editable config** — today's `/v1/settings` is read-only JSON; the only writable
   runtime endpoint is `/v1/compression` (POST → `persist_compression_config`).
2. **Palette**: 3.8.54 UI/UX with 3.8.53 colors. Measured: 3.8.53→3.8.54 changes
   **no colors** — the 3.8.54 accent (lime `var(--ci-lime-400)`) and 3.8.53's
   "Editions copper" (`#e5ac82`) are *both* still live upstream, chosen by
   `data-ci-appearance`. The fork hardcodes its own `--color-primary: #e54d5e`
   (ClawHub red from 3.8.50, killed upstream at `0afbbcb5`).
3. **Remove unimplemented things from the sidebar.** Measured: **42 of 76** distinct
   nav page IDs have **no real page** — they render `upstreamPlaceholder()`, the
   same "this subsystem is not ported to the Rust gateway yet" info-strip
   (`app.js:4283`, registered for 42 IDs at `app.js:4306-4312`). The other 34 have
   hand-written renderers. No nav entry is a silent no-op: `NAV` declares 92
   entries over 76 distinct page IDs, and every ID resolves (34 explicit + 42
   placeholder).
4. **Custom OpenAI-compatible provider** — richer than the current form.
5. **Remove obsolete providers** (the `opencode_free*` lane in particular).
6. **Combos UX** — port from 3.8.54 (32 dashboard/combos source files upstream vs
   the fork's single `router/combo.rs` + one dashboard page).
7. **Cache** — semantic cache upstream is ~2,080 LOC (services/cache 1,559 +
   handlers/chatCore/cache* 521). Fork `/v1/cache/health` returns a hard-coded
   `"semanticCache":{"enabled":false,"reason":"not part of the Rust build"}`.

## Ask 1 — editable config (highest leverage)

- `src/server/mod.rs:106` → `.route("/v1/settings", get(models::settings))` only.
- `models::settings` (`src/server/models.rs:1268`) is a read-only
  `serde_json::json!` projection of `AppState.config` (48 `pub` fields).
- The write path already exists for one slice: `persist_compression_config`
  (`src/config.rs:497`) — parses `omniroute.toml`, replaces the `compression`
  table, atomic temp+rename. Server-side hot-apply is via
  `state.compression_config` (`RwLock`).
- Shape of the fix (3 layers, same as the compression write):
  1. `persist_runtime_settings` in `config.rs` — same read-modify-write over
     `omniroute.toml` for `[server]`, `[thinking]`, `[rate]` sections.
  2. `POST /v1/settings` handler → validate → write toml → update the matching
     `AppState` field under its lock.
  3. Dashboard form replacing the read-only table.

## Ask 2 — palette (3.8.54 UX / 3.8.53 colors)

- 3.8.54 `ci-tokens.css` accent: `--ci-color-accent: var(--ci-lime-400)`.
- 3.8.53 `ci-editions.css` "Editions" accent: `--ci-color-accent: #e5ac82`
  (copper), `--ci-color-accent-active: #99562f`.
- The 3.8.54 "UX" the user means = `packages/ui-kit/src/ci-ui.css` (+218 lines),
  `notification-card/feed`, `number-ticker`, `progress`, `table`, `sticky-region`
  (797 insertions / 83 deletions across 18 files).
- **Correction to the user's framing:** 3.8.53 and 3.8.54 are the *same* palette
  family; the fork's red is from 3.8.50. The ask reduces to: port the 3.8.54
  ui-kit components and pick the Editions copper accent (or lime) as the
  dashboard theme, dropping the hardcoded `#e54d5e`.

## Ask 3 — sidebar cleanup (42 placeholder pages, zero dead links)

Measured `PAGES` composition in `app.js`:

- **34** explicit renderers: `home, endpoints, apikeys, providers, combos, quota,
  combostudio, quotashare, compression, usage, logs, health, runtime, combohealth,
  utilization, compressionstats, providerstats, freetiers, audit, logexport,
  playground, translator, batch, batchfiles, appearance, sidebarsettings,
  resilience, security, embeddedservices, routingtrace, cachehealth, clicode,
  changelog, settings`.
- **42** `upstreamPlaceholder()` registrations (`app.js:4306-4312`), each rendering
  the identical "not ported to the Rust gateway yet" info-strip:
  `a2a, acpagents, agentbridge, agentskills, analyticsevals, analyticssearch,
  apiendpoints, audita2a, auditmcp, chaos, cliagents, cloudagents, conductor,
  conversations, costs, costsbudget, costspricing, discovery,
  freeproviderrankings, gamificationadmin, leaderboard, logsconsole, logsproxy,
  logstimeline, mcp, media, memory, omniskills, orchestration, plugins, profile,
  proxy, searchtools, settingsaccesstokens, settingsadvanced, settingsai,
  settingscache, settingsfeatureflags, settingsmodalitybridge, settingsrouting,
  tokens, webhooks`.
- **0** nav entries with no renderer at all. The sidebar has no dead links; it has
  42 pages that only say "not implemented".

Removal list per the user's own priorities lives in
`catchup/wave-uiprune/TASK.md` §D1.1–D1.2 (15 placeholder pages + the 8 pricing/
gamification items + 6 unimplemented agent shells). Keep placeholders for the log
family and `proxy`; those have backends the fork actually serves.

## Ask 4 — richer custom OpenAI-compatible provider

Today: `/v1/provider-connections` POST/PATCH/DELETE +
`provider_connections_sync_models` / `_test` + dynamic registration through
`Registry::register_dynamic_compatible` (`src/registry.rs:1216`). Gaps vs the
old omniroute: no per-connection extra headers, no auth-style choice beyond
Bearer, no model→capability overrides in the form.

## Ask 5 — obsolete provider pruning (opencode lane)

Measured opencode surface (`grep -c opencode`) across `src/` + `tests/`:

| File | Total lines | lines containing `opencode` |
|---|---|---|
| `src/opencode_free.rs` | 3,407 | (defining) |
| `src/opencode_free_budget.rs` | 3,094 | (defining) |
| `src/opencode_quota.rs` | 1,094 | 1 |
| `src/core/chat_core.rs` | 6,407 | 183 |
| `src/config.rs` | 1,190 | 93 |
| `src/server/models.rs` | 1,403 | 94 |
| `src/server/admin.rs` | 2,366 | 43 |
| `src/state.rs` | 1,299 | 62 |
| `src/router/combo.rs` | 1,690 | 36 |
| `tests/integration.rs` | — | 66 |
| `tests/opencode_free_egress_probe.rs` | — | 36 |

Total ~7.6k LOC of lane + ~430 call sites, including a dedicated dashboard page,
an integration test and an egress-probe test. This is a **removal project**, not
a flag flip: it needs its own gated wave with an ordering plan (config keys →
routes → state fields → registry entries → dashboard page → tests), and it
cannot be bundled with the UI/palette work. AGENTS.md marks
`src/opencode_free.rs` as fingerprint-sensitive — removal is a public-facing
contract change and should be its own PR.

## Ask 6 — combos port (3.8.54)

Upstream dashboard/combos at `v3.8.54-hotfix.1`: **32 source files** (Builder
intelligent step, AutoComboCatalog, RR legibility, QuotaOnlyFallback,
ReasoningTokenBuffer, ResponseValidation, WeightTotalBar, StaleModelBadge,
pagination…). Fork: one `PAGES.combos` block in `app.js` +
`src/router/combo.rs` (1,690 LOC, backend already supports combos).
Port order: `comboPagination`, `ComboSortSelect`, `ComboListControls`,
`ComboStepTestButton` (all frontend-only) first — they require **no** backend
change; the RR/quota-only/reasoning-buffer toggles second (they need new fields
in the combo schema + `combos_upsert` validation).

## Ask 7 — semantic cache

Upstream (`v3.8.54-hotfix.1`): `open-sse/services/cache/*` = 1,559 LOC over
8 files (semanticCacheManager 569, vectorStore 124, memory/redis stores,
embeddingClient/Endpoint, semanticProjection) + `handlers/chatCore/semanticCache`
251 + comboContextCache + streamingSemanticCacheStore. Fork: `/v1/cache/health`
hardcodes `enabled:false` (`src/server/dashboard.rs:1946`).
Minimum useful slice: embedding client + in-memory vector store +
`semanticCacheManager` lookup around `chat_core::execute`, gated on an env
var, with the same resource gate used for the SQLite spike (≤150 MB idle RSS).

## Allocator note (from the same voice note: "anything better than mimalloc?")

mimalloc was adopted in `0c76387` with a measured win (VmRSS 107,992 → 43,308 kB,
-60%). The realistic alternatives are `jemallocator` (similar wins, larger binary,
weaker on many-small-alloc patterns) and `snmalloc-rs` (sometimes better
multi-thread tail latency, less mature Rust binding). Switching costs a
`Cargo.toml` APPROVED-EXCEPTION review and would invalidate the resource-gate
baseline recorded for the SQLite spike. Recommendation: **keep mimalloc** until a
measured regression appears; re-measure after the semantic-cache wave.

## Cross-cutting ordering proposal (next 5 ticks)

1. **Tick now** — this file + STATE/REPORT update (done this run).
2. **Sidebar prune** (Ask 3) — pure `app.js` edit, no backend, no Cargo. Highest
   visible win per line changed. Independent of everything else.
3. **Palette** (Ask 2) — `app.css` token swap + Editions accent. Also pure asset.
4. **Editable settings** (Ask 1) — new `persist_runtime_settings` + `POST
   /v1/settings` + form; no new crates.
5. **Combos UX** (Ask 6) — frontend-only subset first.
6. **Semantic cache** (Ask 7) — backend, gated; competes with the SQLite spike
   for the resource gate and for the single DPSK-B worker lane.
7. **Provider pruning** (Ask 5) — its own wave, last, because it touches ~430
   sites and 2 test files.

Items 2–5 fit the existing no-cargo/no-build constraints (asset or single-file
Rust edits). Items 6–7 need CI to verify, so they should not start while the
SQLite spike or translator wave is in flight.

## Constraints respected this tick

- No `src/` edit, no `Cargo.toml` edit, no `.github/` edit, no cargo build/test.
- No push (DECISION 2 HOLD stands). No credentials, no live-service writes
  (20128 untouched).
- Both catch-up TASK.md files left byte-identical.
