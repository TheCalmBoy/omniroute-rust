# UPSTREAM-RANK — v3.8.55 capability delta, ranked by value/cost

Pins: upstream `~/work/upstream` @ `07315b10ac3293c54187b125a8041b097937bd19` (`v3.8.55`, present and verified).
Fork: `catchup/main` @ `669bbf6` (2026-12-11). Authoring was read-only on the repo.

Read this file top-down: §3 is the ranked list, §4 is the port recipe for the ten
cheapest wins, §5 accounts for **every** upstream API family (107 of 107), §6 for the
non-route engine surface. §7 lists what is already landed so nobody ports it twice.

---

## 1. Surface census (mechanical, reproducible)

Upstream, at the pinned SHA:

| Surface | Count | Command |
|---|---|---|
| HTTP endpoints (`route.ts`) | **839** in **107** families, 89,179 LOC of handlers | `find src/app/api -name route.ts \| wc -l` |
| Engine (`open-sse/**`) | **2,598** files — services 947, config 434, executors 371, handlers 314, utils 297, translator 94, mcp-server 81, vendor 49 | `find open-sse -type f \| wc -l` |
| Dashboard pages | **126** `page.tsx` under `src/app/(dashboard)` | `find 'src/app/(dashboard)' -name page.tsx \| wc -l` |
| Persistence | **561** files under `src/lib/db` (268 migrations) | `find src/lib/db -type f \| wc -l` |
| Contracts | **42** files under `src/shared/validation` | `find src/shared/validation -type f \| wc -l` |

Fork, at `669bbf6`:

| Surface | Count |
|---|---|
| Routes | 104 `route()` declarations in 3 router files (`mod.rs` 96, `backup_admin.rs` 6, `providers_admin.rs` 2), all under `/v1` |
| Source | 64 `.rs` files, 50,412 LOC |
| Dashboard | 37 pages (`dashboard_assets/app.js`, 5,291 LOC) |
| Tests | 577 `cargo test --lib` |

So: **107 upstream route families: 8 at parity (`health`, `batches`, `discovery`,
`free-tier`, `free-models`, `provider-stats`, `restart`, `shutdown`), 28 partial, 64
with no counterpart at all, 7 not applicable to a gateway.**

## 2. Ordering rule

1. Anything the operator has already named — **quota/limits emulation, proxies, combo
   schedules, client presets, decision router** — takes the top of the list regardless
   of ratio. Combo schedules are already landed (§7), so four of the five occupy rows 1–5.
2. Everything else is sorted strictly by value ÷ cost.
3. A row that touches the chat request path is flagged in the risk column; those are
   the ones that need a test before they need a feature flag.

Costs are for a **parity slice** — the behaviour the operator can use — not a product
port. They are derived from the fork's observed rate: ~3–4 h per upstream CRUD route,
8–12 h per behavioural module of 200–600 LOC, plus the local test the fork's CI expects.

## 3. Top 20

| # | Area | Upstream ref @`07315b10` | Fork status | Value | Cost h | V/C | Risk |
|---|---|---|---|---|---|---|---|
| 1 | **Limits emulation**: per-key windows, wire-visible limit headers, 429 shaping | `open-sse/services/rateLimitManager/{headers,requestCap,bodyRetryPause,autoProtection,errors}.ts` (125/102/134/44/94 L) + `src/app/api/keys/[id]/usage-limits/route.ts` + `src/app/api/rate-limits/route.ts` | partial — `src/router/rate.rs` (147 L) has 60 rpm / 350 ms / 6 concurrent and nothing else: no header parse, no header emit, no ceiling from a 429 body | 5 | 16 | 0.31 | **yes** — response mutation on every call |
| 2 | **Quota pools / plans / groups / preview** | `src/app/api/quota/**` (11 routes; `pools/route.ts` 79 L, `plans/route.ts` 66 L, `pools/[id]/usage/route.ts`) | missing — only flat `provider_quotas` override CRUD (`dashboard.rs:1690`, `:1786`) backed by `QuotaStore` (`combos_admin.rs:300`) | 4 | 22 | 0.18 | no |
| 3 | **Proxies**: active probe, refusal memory, management routes | `open-sse/services/proxyAutoSelector.ts` (58 L), `open-sse/utils/{proxyRefusalMemory,proxyFamilyResolve,proxyFallback,proxyDirectBypass}.ts`, `src/app/api/{proxy-fallback,upstream-proxy}/route.ts` | partial — pool landed (`egress.rs`, 1,579 L: 5 strategies, socks5/socks5h, reactive health at `:819`/`:839`, masking, URL validation) | 4 | 8 | 0.50 | yes — exit choice per request |
| 4 | **Client presets** (`cursor`, `claude`) | `src/app/api/combos/presets/route.ts` (113 L) | partial — `/v1/combo-presets` (`dashboard.rs:1611`) is the `auto/*` template catalogue, a different feature; no client presets; registry has no `cursor` provider (`registry.rs:1003` is a comment) | 4 | 6 | 0.67 | no |
| 5 | **Decision router** | `open-sse/services/decision/*` (13 files, ≥1,315 L) + `autoCombo/decisionStrategy.ts` (159 L) + `decision/comboModelDecider.ts` (180 L) | missing — 0 decision/critic symbols in `src/` | 5 | 30 | 0.17 | **yes** — candidate ordering |
| 6 | Model capability overrides | `src/app/api/model-capability-overrides/route.ts` | missing — capabilities are static in `registry.rs` | 3 | 3 | **1.00** | no |
| 7 | Resilience control surface (cooldowns, per-model, reset) | `src/app/api/resilience/{route,connections,cooldowns,model-cooldowns,reset}` (5 routes) | partial — state exists in `circuit.rs` (769 L), nothing reads or resets it over HTTP | 3 | 3 | **1.00** | no |
| 8 | Prompt-injection guard | `src/middleware/promptInjectionGuard.ts` + `withInjectionGuard` in `src/app/api/v1/messages/route.ts` | missing | 3 | 4 | 0.75 | yes — request body |
| 9 | Webhooks | `src/app/api/webhooks/route.ts` (117 L) + dispatcher | missing | 3 | 5 | 0.60 | no |
| 10 | OpenRouter provider-routing passthrough | `open-sse/services/openRouterRouting.ts` (138 L) + `open-sse/config/openRouterRouting.ts` (38 L) | missing — no `allow_fallbacks` / `provider.order` anywhere in `src/` | 3 | 5 | 0.60 | yes — request body |
| 11 | Translator control surface | `src/app/api/translator/{detect,history,send,translate,transform-stream}` (5 routes) | partial — the translator exists in-process, zero endpoints | 3 | 6 | 0.50 | no |
| 12 | Compression lab endpoints | `src/app/api/compression/{preview,retrieve,compare,compare/verify,engines,rules,language-packs}` (7 routes) | partial — config only (`models.rs:598`, `:702`) | 3 | 8 | 0.38 | no |
| 13 | Routing events + quality feedback | `open-sse/services/routing/{events,quality,otel,index}.ts` (133 L +) | missing — `/v1/routing/trace` is a static snapshot, nothing accumulates | 3 | 8 | 0.38 | no |
| 14 | Pricing table + cost rollups | `src/app/api/pricing/**` (5 routes) | partial — prices baked into `model_catalog.rs` and history cost | 3 | 8 | 0.38 | no |
| 15 | Combo management parity | `src/app/api/combos/{duplicate,export,import,reorder,metrics,builder/options,decision-preview}` (7 of 12) | partial — CRUD, studio, test, trace only | 3 | 8 | 0.38 | no |
| 16 | Key groups + per-key limits + templates | `src/app/api/keys/{groups,groups/[id]/permissions,[id]/usage-limits,[id]/template-policy,import}` + `key-templates` | missing — `admin.rs:230`/`:350` is flat key CRUD | 4 | 12 | 0.33 | no |
| 17 | Call logs + budgets | `src/app/api/usage/{call-logs,call-logs/filters,budget,budget/bulk,key-quota,provider-window-costs}` | partial — `/v1/logs` is a 500-entry ring, `/v1/history` is JSONL days | 4 | 12 | 0.33 | no |
| 18 | Admission queue + adaptation | `open-sse/services/admission/*` (9 files, 2,642 L) | missing — no `Semaphore` anywhere in `src/` | 4 | 18 | 0.22 | **yes** — pre-dispatch gate |
| 19 | Guardrails / policies | `src/app/api/guardrails/**` (2), `policies`, `compliance` | missing | 3 | 14 | 0.21 | **yes** — pre-dispatch |
| 20 | Token refresh for OAuth providers | `open-sse/services/tokenRefresh/*` (8 files + `providers/`) | missing — 0 `refresh_token` hits | 4 | 20 | 0.20 | **yes** — auth path |

Top-20 total: **216 h**. Rows 1–5 are 82 h of that and cover everything the operator
asked for by name.

**First five below the line** (§5 has all of them): session pools (3 / 16 h), usage
call-logs depth (row 17), search handlers (3 / 16 h), auto-combo engine (4 / 24 h),
semantic cache (4 / 26 h).

## 4. How to port the top 10

**1 — Limits emulation.** Read `open-sse/services/rateLimitManager/headers.ts` (125 L,
the `STANDARD_HEADERS` vocabulary) and `requestCap.ts` (102 L, the ceiling parsed out of
a 429 *prose* body, e.g. "Maximum 5 requests within 1 minutes"). Land a `LimitWindow`
(rpm, tpm, reset-at, scope) next to the existing `RateLimiter` (`rate.rs:12`), emit the
header set where `chat_core.rs` builds the response, and shape 429s from `errors.ts`.
Copy `autoProtection.ts` (44 L) so an *emulated* window only exists when the operator
configured one — inventing a limit the fork cannot enforce is worse than none.

**2 — Quota pools/plans.** Read `src/app/api/quota/pools/route.ts` (79 L),
`plans/route.ts` (66 L), `pools/[id]/usage/route.ts`. Extend the `QuotaStore` that
already persists `quotas.json` (`combos_admin.rs:300`, `RwLock<Vec<QuotaOverride>>`)
into pool → member connections and plan → rpm/tpm/cost window; handlers beside the
existing `/v1/provider-quotas` in `dashboard.rs`. Enforce in exactly one place — the
budget read already inside `try_candidate` (`chat_core.rs:2863`) — and make
`quota/preview` call that same function, or the preview will disagree with dispatch.

**3 — Proxies.** Read `open-sse/services/proxyAutoSelector.ts` (58 L),
`open-sse/utils/proxyRefusalMemory.ts`, `open-sse/utils/proxyFamilyResolve.ts`. The pool in `egress.rs` only learns health reactively
(`note_success` `:819`, `note_failure` `:839`); add an off-path `probe()` that CONNECTs
to a known host and sets `Health::Ok`/`Failing` (fields at `:357`), plus a
`refused: DashMap<(family, exit), Instant>` consulted in `resolve` (`:699`). Serve
`/v1/proxy-fallback` and `/v1/upstream-proxy` from `providers_admin.rs`, which already
owns `egress_for` (`:296`) and `validate_proxy_url` (`:438`). Never dial before
`resolve` on the request path — a probe timeout must not become a chat latency.

**4 — Client presets.** Read `src/app/api/combos/presets/route.ts` (113 L): two presets of
`{baseUrl, apiKeyEnv, models[]}`, models resolved from the provider catalogue plus
`getClaudeCodeDefaultModels()`. Add `/v1/combos/presets` in `combos_admin.rs` and keep
`/v1/combo-presets` untouched (the SPA calls it, and it means something else). Settle the
blocker first: the fork has no `cursor` provider, so that preset's model list would be
empty — `claude` is achievable today via `registry.rs:3133`; the 6 h assumes 2 h of
preset-shaped registry aliases.

**5 — Decision router.** Read `open-sse/services/decision/types.ts` and its siblings
(`{schema,menu,factory,transport,wires}.ts`) for the contract, then `httpDecider.ts` (93 L),
`comboModelDecider.ts` (180 L), `systemOneDecider.ts` (77 L) for the three
implementations, and `autoCombo/decisionStrategy.ts` (159 L) for how a combo wires
decider + rules. Land `src/router/decision.rs` with `async fn decide(req, menu) ->
Target`, called from `order_candidates` (`combo.rs:245`) before strategy ordering, and
record the verdict on the existing trace. The decider's own model call must go through
`try_candidate`, not a second client — that is what makes `combo-model` work, and why
upstream guards `auto`/`auto/*` against recursion. Order: `http`, then `combo-model`,
then `systemOne` last (it needs the TypeSafe client the fork does not have).

**6 — Model capability overrides.** Read `src/app/api/model-capability-overrides/route.ts`.
Land the overlay in `model_catalog.rs` (consulted wherever "does this model do
tools/vision/json" is answered — today a static table in `registry.rs`) and the
GET/PUT in `models.rs`. Do not wire it into the wire-format chooser in the same change:
cheap now, hot path later.

**7 — Resilience surface.** Read `src/app/api/resilience/{cooldowns,model-cooldowns,
connections,reset}/route.ts`. Expose read + reset over the maps already inside
`circuit.rs` (769 L) from `dashboard.rs` (which already serves `combo-health` and
`cache/health`). `reset` must clear both the circuit map *and* the `rate.rs` windows, or
the dashboard will call a provider healthy while the limiter still refuses it.

**8 — Prompt-injection guard.** Read `src/middleware/promptInjectionGuard.ts` and its
single call site in `src/app/api/v1/messages/route.ts`. Land it in
`src/server/messages.rs` (`messages()` at `:16`) as a pre-dispatch scan with the same
three-way verdict (block / annotate / pass) and a settings key. Keep it off the OpenAI
lane by default — upstream only guards `/v1/messages`.

**9 — Webhooks.** Read `src/app/api/webhooks/route.ts` (117 L) and the dispatcher it
imports. `state.rs:634` `audit(action, detail, ok)` is already the single choke point
for every notable event — hang a subscriber there with a bounded queue and
fire-and-forget delivery, plus CRUD in a new `src/server/webhooks.rs`. A slow hook must
never sit in a chat response's await chain.

**10 — OpenRouter routing.** Read `open-sse/services/openRouterRouting.ts` (138 L) +
`open-sse/config/openRouterRouting.ts` (38 L). Inject `provider: {order, only, ignore,
allow_fallbacks}` in the body transform beside `normalize_request_for_wire_in_place`
(`chat_core.rs:3008`) when the target is `openrouter` and the client sent no `provider`
block of its own. Body-only, zero routing decisions, gated by a settings flag.

---

## 5. Appendix A — all 107 upstream API families (nothing dropped)

Every family from `src/app/api/*/route.ts`. `cost` is 0 for parity and `—` for n/a;
**every `missing` and `partial` row carries an hours estimate**. Sorted by value, then
cost.

| family | routes | status | value | cost h | why it is not in the top 20 |
|---|---|---|---|---|---|
| `usage` | 33 | partial | 4 | 12 | fork has /v1/stats, /v1/usage/analytics, /v1/logs, /v1/history, /v1/account-quotas. Missing call-logs (+filters, [id]), budget, budget/bulk, key-quota, provider-limits, provider-window-costs, combo-forecast, by-run, model-latency-stats. |
| `keys` | 14 | partial | 4 | 12 | fork has api-keys CRUD/rotate/reveal. Missing [id]/usage-limits, groups(+[id]/keys, permissions), devices, self-service, template-policy, import. |
| `v1` | 124 | partial | 4 | 20 | fork has the wire lanes (chat/messages/responses/embeddings/images/audio/batches/files/rerank/moderations/ocr/videos). Missing sub-lanes: agents/*, auto-combo/[channel]/candidates, classify, decisions, explain/routing, accounts/[id]/limits, antigravity, fal/jobs. |
| `quota` | 11 | missing | 4 | 22 | pools / plans / groups / keys-models / preview (11 routes). The account-pooling half of the quota ask; see row 2. |
| `providers` | 62 | partial | 4 | 26 | fork has provider-connections CRUD + test + sync-models + import. Missing [id]/login, refresh-token, refresh-cursor, cc-alias, param-filters, interception-rules, bulk, test-message, ping. |
| `cache` | 4 | missing | 4 | 26 | semantic cache: embedding client, memory + redis vector stores, manager, projection. Fork documents the gap at `dashboard.rs:2041`. |
| `oauth` | 19 | missing | 4 | 30 | interactive/import auth for subscription providers: cursor login start/poll/cancel + auto-import, kiro api-key/social/import, codex import-token, trae authorize-state, chatgpt session. |
| `discovery` | 4 | parity | 3 | 0 | fork /v1/discovery/candidates + /probe. |
| `health` | 3 | parity | 3 | 0 | fork healthz/readyz/livez/api/health(+ping). |
| `batches` | 2 | parity | 3 | 0 | fork /v1/batches (+[id]) passthrough. |
| `resilience` | 5 | partial | 3 | 3 | state exists (`src/router/circuit.rs` 769 L) with nothing exposed: cooldowns, model-cooldowns, connections, reset. |
| `model-capability-overrides` | 1 | missing | 3 | 3 | per-model vision/tools/json/reasoning override table. |
| `rate-limit` | 1 | missing | 3 | 4 | read/override the per-provider limiter at runtime. |
| `rate-limits` | 1 | missing | 3 | 4 | global limiter config CRUD. |
| `routing` | 1 | partial | 3 | 4 | fork /v1/routing/trace is a static snapshot; upstream has decisions/[requestId] explainability. |
| `upstream-proxy` | 1 | partial | 3 | 4 | fork dials upstream through egress.rs (pool landed); the management route and per-scope assignment UI are absent. |
| `webhooks` | 5 | missing | 3 | 5 | CRUD + event dispatch (request.failed, quota.exhausted, provider.down). |
| `translator` | 5 | missing | 3 | 6 | detect, history, send, translate, transform-stream over a translator that already exists in-process. |
| `analytics` | 3 | partial | 3 | 6 | fork /v1/usage/analytics covers the headline numbers; missing per-model/per-key/per-combo breakdowns. |
| `combos` | 12 | partial | 3 | 8 | fork has managed CRUD, presets(auto/*), studio, test, trace. Missing duplicate, export, import, reorder, metrics, builder/options, decision-preview. |
| `compression` | 7 | partial | 3 | 8 | fork has GET/POST /v1/compression (config). Missing preview, retrieve, compare, compare/verify, engines, language-packs, rules — the lab surface over engines that already exist. |
| `pricing` | 5 | partial | 3 | 8 | fork carries prices in model_catalog and history cost; no price table CRUD, no per-model override, no cost-per-window rollup. |
| `middleware` | 2 | missing | 3 | 8 | hooks: named pre/post dispatch hooks with config. |
| `db` | 1 | missing | 3 | 8 | database admin (stats, vacuum, integrity) — depends on the sqlite decision. |
| `policies` | 1 | missing | 3 | 8 | request policy documents (allow/deny by key/model/provider). |
| `models` | 9 | partial | 3 | 10 | fork has /v1/model-catalog, /refresh, /choices. Missing probe, test, test-all, alias, new(+acknowledge), openrouter-catalog. |
| `codex` | 1 | missing | 3 | 12 | codex account pool: wakeups, workspace, reset credit. |
| `guardrails` | 2 | missing | 3 | 14 | content policy engine + verdicts + block/redact actions on the request path. |
| `search` | 2 | missing | 3 | 16 | web-search handlers (18 files: firecrawl, jina, kimi, codex, parallel, aimlapi...) + /v1/search. |
| `session-pools` | 2 | missing | 3 | 16 | browser-session pools + fingerprint rotation per provider. |
| `provider-nodes` | 3 | missing | 3 | 20 | distributed provider nodes (remote workers holding credentials) + validate. |
| `auth` | 18 | partial | 3 | 24 | fork has login/logout/me/change-password + session cookie. Missing MFA (setup/verify/disable/status), passkey (register/login), OIDC + SSO config, CSRF token endpoint. |
| `cli-tools` | 33 | missing | 3 | 26 | writes provider+model config into 20+ CLI clients (claude-settings, codex-settings/-profiles, cline, kilo, crush, droid, letta, omp, forge, grok-build, deepseek-tui, openclaw, jcode, guide). Sibling of row 4. |
| `settings` | 94 | partial | 3 | 30 | fork has GET/POST/PATCH /v1/settings. Missing settings/database(+vacuum, integrity-check, refresh-stats), export-json, feature-flags, cache-config, compression/rules, free-proxies, checkin, cli-versions. |
| `tools` | 35 | missing | 3 | 40 | agent-bridge (MITM/tproxy, CA cert issue+download, diagnose/repair) and traffic-inspector (capture modes, HAR export, host rules). |
| `mcp` | 7 | missing | 3 | 40 | MCP server (81 files under open-sse/mcp-server) + 7 management routes + audit log. |
| `free-models` | 1 | parity | 2 | 0 | fork /v1/free-tiers. |
| `free-tier` | 1 | parity | 2 | 0 | fork /v1/free-tiers. |
| `provider-stats` | 1 | parity | 2 | 0 | fork /v1/stats/providers. |
| `restart` | 1 | parity | 2 | 0 | fork /v1/admin/service/restart. |
| `shutdown` | 1 | parity | 2 | 0 | fork /v1/admin/service/stop. |
| `admin` | 2 | partial | 2 | 2 | fork has service restart/stop; missing user admin, audit export. |
| `log-export` | 6 | partial | 2 | 3 | fork has /v1/logs/export; missing scheduled export jobs + S3/webhook sinks. |
| `logs` | 4 | partial | 2 | 3 | fork /v1/logs is a 500-entry ring; upstream has filtering, tail, level control. |
| `system` | 3 | partial | 2 | 3 | fork admin restart/stop; missing system info, disk, version. |
| `openapi` | 2 | missing | 2 | 3 | OpenAPI document + swagger UI for the gateway. |
| `provider-models` | 2 | partial | 2 | 3 | fork serves /v1/provider-connections/{id}/models; missing the standalone catalogue + edit. |
| `fallback` | 1 | partial | 2 | 3 | fallback chains config; fork expresses fallback as combo order. |
| `provider-metrics` | 1 | partial | 2 | 3 | fork /v1/stats/providers covers counters; missing latency percentiles. |
| `proxy-fallback` | 1 | missing | 2 | 3 | proxy fallback chains (on refusal, try next exit) — see row 3. |
| `sessions` | 1 | partial | 2 | 3 | fork has dashboard session cookies; missing session listing/revoke. |
| `db-backups` | 4 | partial | 2 | 4 | fork has backup.rs + backup_admin.rs (6 routes); missing restore-from-upload and schedule. |
| `monitoring` | 3 | partial | 2 | 4 | fork has /v1/stats + /v1/stats/providers; missing uptime history and alert rules. |
| `files` | 2 | partial | 2 | 4 | fork has POST /v1/files; missing GET/[id]/content/delete. |
| `key-templates` | 2 | missing | 2 | 4 | key presets (rpm/tpm/model scope) applied at create time. |
| `model-combo-mappings` | 2 | missing | 2 | 4 | alias map from a public model id to a combo. |
| `free-provider-rankings` | 1 | partial | 2 | 4 | fork has the free-tier list; missing the ranking/score explanations. |
| `network` | 1 | missing | 2 | 4 | network diagnostics (DNS, reachability) for the dashboard. |
| `synced-available-models` | 1 | missing | 2 | 4 | cached cross-provider available-model list with sync state. |
| `token-health` | 1 | missing | 2 | 4 | per-credential token expiry dashboard (pairs with tokenRefresh). |
| `headroom` | 3 | missing | 2 | 6 | context-headroom budgeting endpoints. |
| `storage` | 1 | missing | 2 | 6 | storage backend config (local/S3) for history and backups. |
| `telemetry` | 1 | missing | 2 | 6 | opt-in telemetry/OTel export. |
| `version-manager` | 6 | missing | 2 | 7 | upstream self-update / version pinning for the Node product. A Rust binary needs a different mechanism; port only if the operator wants in-app upgrade. |
| `jobs` | 5 | missing | 2 | 8 | scheduled job CRUD + run-now + runs history. |
| `conversations` | 3 | missing | 2 | 8 | stored conversation threads. |
| `compliance` | 1 | missing | 2 | 8 | compliance/retention reporting. |
| `copilot` | 1 | missing | 2 | 8 | GitHub Copilot provider lane (device flow + token). |
| `cursor-cli` | 1 | missing | 2 | 8 | cursor-cli proxy executor. |
| `context` | 14 | partial | 2 | 10 | fork has the engines (rtk.rs, caveman.rs) but no /context/* control surface: rtk discover/learn/filters/import/test, caveman config, per-combo context assignments, analytics/engine. |
| `agent-skills` | 5 | missing | 2 | 10 | skill catalogue/import for agent CLI clients. |
| `relay` | 2 | missing | 2 | 10 | relay/forward a request to another OmniRoute instance. |
| `acp` | 1 | missing | 2 | 10 | Agent Client Protocol endpoint. |
| `tunnels` | 9 | missing | 2 | 12 | cloudflared/ngrok-style public exposure for the gateway. |
| `a2a` | 5 | missing | 2 | 12 | agent-to-agent protocol endpoints + card discovery. |
| `teams` | 4 | missing | 2 | 12 | multi-user teams + roles + invitations. |
| `intelligence` | 2 | missing | 2 | 12 | model intelligence index (capability scores) feeding routing. |
| `modality-bridge` | 4 | missing | 2 | 14 | route an image request to a text model etc. (cross-modality adaptation). |
| `skills` | 11 | missing | 2 | 20 | skill registry + provider settings + install/run. Agent-product surface. |
| `plugins` | 8 | missing | 2 | 20 | plugin manifest/install/enable surface. |
| `evals` | 4 | missing | 2 | 24 | eval suites, runs, scoring. |
| `services` | 77 | missing | 2 | 40 | sidecar supervisor for 9router / bifrost / cliproxy (install, start, stop, update, rotate-key, per-service logs). Needs process control the fork has no vocabulary for. |
| `gamification` | 14 | n-a | 1 | — | levels/badges. Out of product scope for a gateway. |
| `omniroute` | 2 | n-a | 1 | — | self-referential product meta routes. |
| `vnc-session` | 2 | n-a | 1 | — | browser/VNC preview of web-session providers. |
| `[...omnirouteApiCatchAll]` | 1 | n-a | 1 | — | catch-all 404 envelope. |
| `dahl` | 1 | n-a | 1 | — | internal experiment route. |
| `internal` | 1 | n-a | 1 | — | internal-only. |
| `issue-agent` | 1 | n-a | 1 | — | issue triage agent. |
| `init` | 1 | partial | 1 | 2 | fork self-initialises config on first run; no /init handshake route. |
| `tags` | 1 | missing | 1 | 3 | free-form tags on connections/combos. |
| `v0` | 3 | missing | 1 | 4 | legacy v0 wire. |
| `docs` | 2 | missing | 1 | 4 | served docs bundle. |
| `v1beta` | 2 | missing | 1 | 4 | gemini v1beta wire compatibility. |
| `assess` | 1 | missing | 1 | 4 | request assessment/scoring preview. |
| `github-skills` | 1 | missing | 1 | 4 | skill import from a repo. |
| `launch` | 5 | missing | 1 | 6 | onboarding wizard state. |
| `cli` | 4 | missing | 1 | 6 | CLI passthrough helpers. |
| `local` | 3 | missing | 1 | 6 | local model (ollama/lmstudio) discovery. |
| `chaos` | 2 | missing | 1 | 6 | fault injection (chaosEngine.ts + /chaos routes). |
| `telegram` | 1 | missing | 1 | 6 | telegram bot bridge. |
| `playground` | 4 | missing | 1 | 8 | in-dashboard chat playground. |
| `conductor` | 5 | missing | 1 | 10 | orchestration lanes. |
| `memory` | 9 | missing | 1 | 12 | persistent agent memory store + routes. |
| `sync` | 5 | missing | 1 | 16 | cloud config sync (bundle/initialize/tokens). |
| `cloud` | 4 | missing | 1 | 20 | hosted control plane client. |
| `radar` | 18 | missing | 1 | 30 | model intel/offers/promotions/referrals/star + sync jobs. Marketing surface. |

## 6. Appendix B — engine and UI surface (no route.ts)

| Surface | Upstream @`07315b10` | Fork counterpart | Status | Value | Cost h | Gap |
|---|---|---|---|---|---|---|
| Compression engine | `open-sse/services/compression` 158 files | `src/compression/` 10 files (caveman, lite, aggressive, ultra, rtk, lrc, preserve) | partial | 4 | 12 | remaining strategy families, rules engine, language packs |
| Combo engine | `open-sse/services/combo` 113 files | `router/combo.rs` 2,054 L + `router/schedule.rs` 429 L | partial | 4 | 24 | agenticStall, budgetExhaustion, dailyResetClock, serviceTier, candidateCost, chaosHeaderBarrier |
| Auto-combo engine | `open-sse/services/autoCombo` 43 files | 17 `auto/*` templates in `dashboard.rs:1611` | partial | 4 | 24 | complexityRouter, modePacks, quality scoring, chaosEngine, advertisedLimits |
| Usage probes | `open-sse/services/usage` 68 files | `usage_probe.rs` | partial | 4 | 24 | per-provider probes and quota scrapers |
| Token refresh | `open-sse/services/tokenRefresh` 27 files | — | missing | 4 | 20 | = row 20 |
| Account fallback | `open-sse/services/accountFallback` 16 files | `router/circuit.rs` | partial | 3 | 12 | credit-exhaustion signals, shared-wallet, anti-avalanche, per-model lockout |
| Rate-limit manager | `open-sse/services/rateLimitManager` 11 files | `router/rate.rs` | partial | 5 | 12 | = row 1 residual |
| Admission | `open-sse/services/admission` 9 files | — | missing | 4 | 18 | = row 18 |
| Session pool | `open-sse/services/sessionPool` 9 files | — | missing | 3 | 16 | browser sessions, fingerprint rotation |
| Codex accounts | `open-sse/services/codexAccount` 9 files | — | missing | 3 | 12 | wakeups, workspace, reset credit |
| Semantic cache | `open-sse/services/cache` 8 files | — | missing | 4 | 26 | = family `cache` |
| Decision | `open-sse/services/decision` 13 files | — | missing | 5 | 30 | = row 5 |
| Routing quality | `open-sse/services/routing` 4 files | — | missing | 3 | 8 | = row 13 |
| Executors | `open-sse/executors` 371 files | `upstream/executor.rs` | partial | 4 | 40 | non-HTTP lanes (cursor, kiro, antigravity, codex-cli, claude-code h2), vendor 49 |
| Chat handler core | `open-sse/handlers/chatCore` 165 + root | `core/chat_core.rs` 6k L | partial | 4 | 30 | attempt-loop parity, finalize helpers, per-provider quirks |
| Media/search handlers | `handlers/{imageGeneration 41, videoGeneration 19, search 18, mediaGeneration 6}` | passthrough only | partial | 3 | 40 | real handlers vs blind forward |
| Translator | `open-sse/translator` 94 files | `src/translate/` 8 files | partial | 4 | 20 | format pairs beyond the 5 ported |
| MCP server | `open-sse/mcp-server` 81 files | — | missing | 3 | 40 | tool server + audit |
| Utils | `open-sse/utils` 297 files | inline | partial | 3 | 10 | proxy fetch/TLS family, redaction, payload metering |
| Provider config | `open-sse/config` 434 files | `registry.rs`, `model_catalog.rs` | partial | 3 | 20 | catalogue breadth, param filters, interception rules |
| Persistence | `src/lib/db` 561 files / 268 migrations | in-memory + JSON files | missing | 4 | 30 | sqlite spine — parked, `docs/sqlite-decision.md` recommends against |
| Contracts | `src/shared/validation/schemas` 42 files | hand validation in `settings.rs`/`providers_admin.rs` | partial | 3 | 12 | schemas not mirrored as Rust types |
| Dashboard | `src/app/(dashboard)` 126 pages | 37 pages in `app.js` | partial | 2 | 60 | only worth porting a page once its API row lands |

## 7. Already landed — do not port

Recorded in `catchup/PORT-3855-ROUTING.md` and `catchup/STATE.md`; excluded from every
table above.

- Combo step metadata: `weight`, `label`, `fallback_only_on_quota_exhaustion`
  (`ComboTarget`, `combos_admin.rs`), and `member_specs()` keeping the legacy strings.
- Hidden combo members, reserved combo names (`auto`, `auto/*`).
- Per-target time-window schedules: `src/router/schedule.rs` (429 L), IANA zones read
  from the TZif database, 400 on upsert, `combo_schedule_inactive` 503.
- Translator: media content parts, maxTokens/schema coercion, post-translation
  compression stage, tool_use/tool_result id sanitisation on both sides.
- Proxy pool (`egress.rs`): entries, five rotation strategies, socks5/socks5h, reactive
  health, URL validation and masking.
- Rate limiting + circuit breaking as *mechanisms* (`rate.rs`, `circuit.rs`); what is
  missing is the control surface and the emulation, not the limiter.
- Compression engines (caveman/lite/aggressive/ultra/rtk/lrc), durable history
  (`history.rs`), backups, combo health, discovery, free tiers.

## 8. Confidence

Counts are exact — they come from `find`/`grep` over the pinned trees, and the family
table in §5 sums to 839, the full route count. Status per row is backed by a symbol
search in `src/` (an empty result is why a row says `missing`), not by absence in the
route table alone. Costs are the soft number: ±50% on the behavioural modules (rows 1,
2, 5, 18, 19, 20), ±1 h on the CRUD slices. Line numbers were re-checked against
`669bbf6` at authoring time; `chat_core.rs:3008` is the current anchor for
`normalize_request_for_wire_in_place` (STATE.md's `:2926` is stale). The working tree is
**dirty** — a live session is editing `src/router/mod.rs`, `src/server/dashboard.rs` and
the dashboard assets — so anchors in those two files can shift; re-grep the symbol name
before trusting a line number there.


---

## 8. Landed since this census was authored (`669bbf6` -> `3aaadcf`)

Two rows of the ranking above were closed the same session this document was
written, so re-read them before planning work:

| Row | What landed | Commit | Evidence |
|---|---|---|---|
| 1 — limits emulation | `src/router/quota.rs` (1232 lines): ten contracted limits + RPD/TPD, each rolling or fixed-with-anchor, provider defaults with per-account overrides, bounded bucket counters, in-flight cap when RPS/TPS is set, RAII `Permit` settled with measured tokens | `8639bf8` | 14 module tests; 32 under the whole `quota` filter |
| 1 — enforcement | `admit_account()` in `src/core/chat_core.rs`: atomic `try_acquire` before dispatch, sibling walk on `Exhausted`, bounded queue slices when every sibling is `Busy`, 429 with the earliest reset and the budget named | `3aaadcf` | 7 dispatch tests (`quota_dispatch_tests`) |
| 3 — proxies | `src/server/proxies_admin.rs`: JSON store (atomic, 0600), http/socks5/cf-relay kinds, masked reads, per-provider assignment, global upstream chain, `/v1/proxies` CRUD + test + `/v1/proxies/upstream` behind `require_management`; `Egress::resolve` applies account > provider > upstream and fails closed | `3aaadcf` | full suite: lib 629/629, integration 47/47; CI run 48772177599 green |

Still open from the top of the ranking: quota pools/plans/preview (row 2),
client presets (row 4, blocked on a missing `cursor` provider id), and the
decision router (row 5). Proxies now has a backend but **no dashboard page** —
that is the `proxy-ui` card, not a gap in this list.
