# TS-PARITY — OmniRoute (TypeScript) parity candidates

Base: `catchup/main` @ `fd1cfd6`. Sources: `catchup/UPSTREAM-RANK.md`
(v3.8.55 census, value/cost hours), `docs/ORIGINAL-SPEC.md` (strategy
semantics), `docs/PARITY.md`, `catchup/FEATURES.seed.md`. Hours are the
rank doc's parity-slice estimates (usable behaviour, not a product port),
re-checked against the fork state at the base above. Value is 1–5.

## Landed in this change (small, safe, high-value)

| Item | What shipped | Honest limits |
|---|---|---|
| Strategy-name parity | `cache-optimized`, `quota-weighted`, `reset-aware`, `reset-window` (+ `weekly-reset`, `reset-window-order`) alias to `smart`; `context-optimized` is a real canonical strategy (largest context window first, load tiebreak) with TS `context` alias | Alias ≠ TS engine: candidate ordering does not see per-account quota-reset times; `smart` combines cache affinity + quota headroom + load at account level, which is the closest existing scoring. True reset-window ordering needs reset timestamps in candidate ordering (see quota pools) |
| Unknown strategy | API writes reject with 400 (combo upsert, settings `default_strategy`); stored combos/settings/TOML warn at load and fall back to `priority` — boot never breaks | `fusion`, `pipeline`, `context-relay`, `strict-random`, `headroom` (as a combo strategy) are now rejected on write instead of silently becoming `priority`, until implemented or explicitly aliased |
| Advertised endpoints | `/v1/search`, `/v1/music/generations`, `/v1/videos/generations` routed to the existing single-provider passthrough (auth + model allow-list included), so the Endpoints catalogue no longer advertises 404s | Generic passthrough only: no search-provider query translation, no music/video combo fan-out (see search handlers) |
| Resilience surface | `GET /v1/resilience/cooldowns`, `GET /v1/resilience/model-cooldowns`, `POST /v1/resilience/reset` (optional `{provider, model}` scope), management-gated; reset also clears smart-429 limiter cooldowns at provider scope | No dashboard page yet (Eli's side); TS `resilience/connections` view not included |
| Search executors | Normalized `/v1/search` (`{query, max_results, …}` → `{results:[{title,url,snippet,score?}]}`) translated for Tavily/Exa/Brave/Serper; `search/auto` and combo failover across configured search connections + env keys, explicit `searchProvider` tag for custom connections, auth/allow-list/egress/circuit preserved; unknown providers and query-less bodies keep generic passthrough. See `docs/search-oauth.md` | 4 of 18 TS handlers; no web-fetch/extract, no dashboard search page yet (Eli's side) |
| Generic OAuth refresh | Any connection with a refresh token + `oauth.providerSpecificData.tokenUrl` (+ clientId/secret, scope, audience, basic/body client auth, refresh skew, extra params) refreshes before expiry and once on 401, single-flight per account, rotated tokens persisted via `update_oauth`; works on chat/search/passthrough. Codex/Antigravity unchanged | No login/import flows (cursor/kiro/trae), no browser/cookie executors; tokens are pasted by the operator |
| Model capability overrides | CRUD at `/v1/model-capability-overrides` (GET/POST/DELETE-with-body), persisted JSON, exact-provider beats `*` wildcard, applied last in `capabilities_for_model` | Wire-format choice is not overridable (deliberate: hot path, separate change) |

## Candidate table

| # | Candidate | TS reference | Fork today | Value | Effort h | Risk | Notes |
|---|---|---|---|---|---|---|---|
| 1 | Quota pools / plans / groups / preview | `src/app/api/quota/**` (11 routes) | Per-account limits + usage + reset (`quota_admin.rs`), flat provider-quota overrides; no pools/plans/preview | 4 | 22 | Med — enforcement point must be the same function dispatch uses, or preview lies | Operator-named area. Pool = member connections sharing a budget; plan = window template. Preview must call the dispatch verdict, not a copy |
| 2 | Decision router | `open-sse/services/decision/*` (13 files), `autoCombo/decisionStrategy.ts`, `decision/comboModelDecider.ts` | Implemented as opt-in combo strategy `decision`: deterministic local scoring, **no decider model call** (divergence below) | 5 | done | Med — candidate ordering only | Fail-open to `smart` with no signal; off unless a combo sets `strategy: "decision"`. Dashboard strategy picker label still needed (Eli) |
| 3 | Fusion / pipeline strategies | `combo.ts#tryFusionDispatch/tryPipelineDispatch` | Rejected on write (400) since this change; no fan-out-and-merge dispatch | 4 | 24+ | **High** — N upstream calls per request, merge/judge semantics, streaming shape | **Pedro decision needed**: fan-out width, judge model, cost ceiling. Pipeline (sequential stages) is a separate, smaller slice than fusion |
| 4 | MCP slice | `open-sse/mcp-server` (81 files) + 7 mgmt routes | Missing; dashboard stub page only | 3 | 40 full / ~12 slice | Med — new protocol surface, tool execution = credential exposure | Slice = read-only tools (models, combos, usage, health) over stdio/HTTP with audit; write tools later. Do not port all 81 files |
| 5 | Webhooks | `src/app/api/webhooks/**` (5 routes) + dispatcher | Missing; `state.audit()` is the natural choke point | 3 | 5 | Low — off request path if queued | Bounded queue + fire-and-forget; signing secret per hook; events: request.failed, quota.exhausted, provider.down. A slow hook must never sit in a chat await chain |
| 6 | Pricing table + cost rollups | `src/app/api/pricing/**` (5 routes) | Prices baked into `model_catalog.rs` + history cost; no override CRUD or window rollups | 3 | 8 | Low | Per-model price override (same store pattern as capability overrides) + cost-per-window from existing aggregates |
| 7 | Search handlers | `open-sse/handlers/search/*` (18 files) + `/v1/search` | Tavily/Exa/Brave/Serper executors + failover landed (see above); remaining handlers are web-fetch/extract and the long tail | 3 | 16 | Med — per-provider query/response translation | Start with 2–3 providers actually configured; a search combo (failover across search providers) is the valuable part, not 18 translators |
| 8 | OAuth executors / token refresh | `open-sse/services/tokenRefresh/*`, `src/app/api/oauth/**` (19 routes), web-reverse executors | Generic refresh landed (see above); no cursor/kiro/trae import/login flows, no web-reverse executors | 4 | 20 refresh / 30 import flows | **High** — auth path; a refresh bug locks accounts out | Refresh first (keeps existing OAuth accounts alive), import/login flows per provider on demand. Browser/cookie executors are the fragile tail — port only providers Pedro uses |
| 9 | A2A | `src/app/api/a2a/**` (5 routes) + agent card | Missing; stub page only | 2 | 12 | Med — new protocol surface | Only worth it if an A2A client actually needs to talk to the gateway; otherwise defer indefinitely |
| 10 | Semantic cache | `open-sse/services/cache/*` (~2,080 LOC), `src/app/api/cache/**` | Exact/dedup cache health only; `semanticCache.enabled=false` reported honestly | 4 | 26 | **High** — wrong-hit = wrong answer; embedding call per request; cache + prompt-cache interaction | Needs: embedding provider choice, similarity threshold policy, invalidation, and the compression lesson applied (never break cached prefixes). Measure hit rate on real traffic before building |
| 11 | Guardrails / policies | `src/app/api/guardrails/**`, `policies`, prompt-injection guard middleware | Missing | 3 | 14 (injection guard alone ~4) | **High** — pre-dispatch request-path mutation; false positives block real work | Split: prompt-injection guard on `/v1/messages` only (TS parity, ~4 h, settings-gated, annotate-first) before any general policy engine |
| 12 | MFA (+ passkey/OIDC) | `src/app/api/auth/**` (18 routes) | Login/logout/me/change-password + session cookie | 3 | 24 all / ~8 TOTP only | Med — auth path, lockout risk | TOTP MFA slice first (setup/verify/disable/status + recovery codes); passkey/OIDC only if a second human/IdP appears. Single-operator gateway: value is real but bounded |
| 13 | CLI presets (client presets + cli-tools) | `src/app/api/combos/presets/route.ts`, `src/app/api/cli-tools/**` (33 routes) | `/v1/combo-presets` is the `auto/*` catalogue (different feature); no client config writers | 4 | 6 presets / 26 cli-tools | Low — writes config files for other tools; must never clobber user edits | `claude` preset achievable today; `cursor` needs a cursor provider/alias first. cli-tools: port per-tool on demand (the 2–3 CLIs Pedro uses), not all 20+ |
| 14 | OTel / telemetry export | `open-sse/services/routing/otel.ts`, `src/app/api/telemetry` | Missing; logs/history/audit are local | 2 | 6 | Low if opt-in + off-path | Opt-in only, no prompt content in spans by default. Value depends on Pedro actually running a collector — ask first |

Also still open from UPSTREAM-RANK top-20 and not in the table above:
limits emulation headers/429 shaping (row 1, 16 h), proxy active probe
(row 3, 8 h), OpenRouter provider-routing passthrough (row 10, 5 h),
translator control surface (row 11, 6 h), compression lab endpoints
(row 12, 8 h), combo management parity — duplicate/export/import/reorder/
metrics (row 15, 8 h), key groups + per-key limits (row 16, 12 h),
admission queue (row 18, 18 h).

## Recommended order

1. **Webhooks** (5 h, low risk, unlocks alerting on quota/provider events).
2. **Pricing overrides + rollups** (8 h, low risk, same store pattern as
   capability overrides; makes cost numbers operator-correctable).
3. **CLI presets — `claude` first** (6 h, operator-named, no request-path risk).
4. **Prompt-injection guard slice** (~4 h, annotate-first, `/v1/messages` only).
5. **Quota pools/plans/preview** (22 h, operator-named; also unblocks true
   `reset-aware` ordering by exposing reset times to candidate ordering).
6. **OAuth token refresh** (20 h; protects existing subscription accounts).
7. **Search handlers for configured providers** (16 h, scoped down).
8. **MFA (TOTP slice)** (~8 h).
9. **MCP read-only slice** (~12 h).
10. **Decision router / fusion** — only after Pedro's call below; both spend
    extra upstream calls per request.
11. **Semantic cache** — only after measuring would-be hit rate; highest
    wrong-answer risk on the list.
12. **Guardrails policy engine, A2A, OTel** — on demonstrated need.

## Pedro decisions needed

- **Decision router** — decided and implemented: Pedro chose it with a
  mostly-free, cost-sensitive fleet, so instead of the TS extra decider
  model call per request (which would spend the quota being saved) the
  `decision` combo strategy scores candidates deterministically from
  request signals (tools, vision/PDF parts, code content, context size vs
  window, reasoning requested) and candidate capabilities (incl. overrides).
  Cost term: models.dev pricing is retained per model (input/output/cache
  per 1M, no longer collapsed to a free boolean); free dominates (+50),
  priced models score log-scale on the 75/25 cache-aware blended price
  ($0.50/1M neutral, -12 per 10x, clamped [-40, +15]), unknown pricing is
  neutral. Fail-open: no signal or no features falls back to
  `smart` ordering; hard modality/context mismatches sort last, never drop.
  Off by default; opt in per combo with `strategy: "decision"`. The chosen
  reason is recorded in history `selection_reason` as
  `decision:<signals>+<account reason>`.
- **Fusion**: fan-out width (how many models answer in parallel), who judges
  / merges (another model call), streaming behaviour (fusion answers usually
  can't stream token-by-token), and a hard cost ceiling per request.
  Recommendation: cap width at 3, judge optional, non-streaming only, opt-in
  per combo — and only if a real use case (e.g. best-of-N coding) wants it.
- **Semantic cache**: acceptable wrong-hit risk and which embedding provider
  pays per request. Recommendation: measure first, build later.
- **OTel / A2A / MCP write tools**: build only against a named consumer.
- **Strategy names `fusion`/`pipeline`/`context-relay`/`strict-random`**:
  currently 400 on write. Confirm that is preferable to aliasing them to
  something approximate (recommendation: keep rejecting — a silent
  approximation of fusion would be a lie about cost).
