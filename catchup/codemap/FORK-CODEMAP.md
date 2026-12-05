# FORK CODE MAP — omniroute-rust (branch `catchup/main`)

- Repo: `/home/pedi/Documents/Codex/2026-12-04/https-github-com-liudasheng-omniroute-rust/work/omniroute-rust`
- Method: deterministic `wc -l` / `grep` / `read_file`. **cargo NOT run.**
- Rust LOC (`src/**.rs`, `wc -l`): **44222** across **57 files**.
- Note: the previous `raw-fork.json` counted the 66 dashboard locale JSON files (≈962k 'LOC') and reported `total_loc 1006641` with `rs_loc 44225` ≠ file sum 44222. This map is Rust-src only and reconciles.

## 1. Source tree (per-file LOC)

| file | loc |
|---|---|
| `src/bin/lrc_diag.rs` | 130 |
| `src/cli.rs` | 405 |
| `src/compression/aggressive.rs` | 557 |
| `src/compression/caveman.rs` | 748 |
| `src/compression/estimate.rs` | 46 |
| `src/compression/lite.rs` | 447 |
| `src/compression/lrc/filter.rs` | 1271 |
| `src/compression/lrc/gates.rs` | 605 |
| `src/compression/lrc/mod.rs` | 837 |
| `src/compression/lrc/schema.rs` | 336 |
| `src/compression/mod.rs` | 724 |
| `src/compression/preserve.rs` | 149 |
| `src/compression/rtk.rs` | 262 |
| `src/compression/ultra.rs` | 418 |
| `src/config.rs` | 1151 |
| `src/core/chat_core.rs` | 6046 |
| `src/core/mod.rs` | 3 |
| `src/errors.rs` | 544 |
| `src/format.rs` | 89 |
| `src/lib.rs` | 122 |
| `src/main.rs` | 125 |
| `src/model.rs` | 204 |
| `src/model_catalog.rs` | 790 |
| `src/opencode_free.rs` | 3407 |
| `src/opencode_free_budget.rs` | 3093 |
| `src/opencode_free_egress.rs` | 334 |
| `src/opencode_quota.rs` | 1092 |
| `src/provider_sync.rs` | 162 |
| `src/registry.rs` | 1170 |
| `src/router/circuit.rs` | 769 |
| `src/router/combo.rs` | 1688 |
| `src/router/mod.rs` | 5 |
| `src/router/rate.rs` | 147 |
| `src/server/admin.rs` | 2188 |
| `src/server/auth.rs` | 155 |
| `src/server/body.rs` | 64 |
| `src/server/chat.rs` | 483 |
| `src/server/combos_admin.rs` | 206 |
| `src/server/dashboard.rs` | 2249 |
| `src/server/health.rs` | 42 |
| `src/server/messages.rs` | 88 |
| `src/server/misc.rs` | 103 |
| `src/server/mod.rs` | 138 |
| `src/server/models.rs` | 1403 |
| `src/server/providers_admin.rs` | 292 |
| `src/server/security.rs` | 799 |
| `src/sse.rs` | 212 |
| `src/state.rs` | 1169 |
| `src/translate/gemini.rs` | 613 |
| `src/translate/mod.rs` | 10 |
| `src/translate/openai_claude.rs` | 879 |
| `src/translate/responses.rs` | 1160 |
| `src/translate/stream.rs` | 539 |
| `src/upstream/bun.rs` | 2569 |
| `src/upstream/executor.rs` | 499 |
| `src/upstream/mod.rs` | 5 |
| `src/usage_probe.rs` | 481 |
| **total src** | **44222** |

### tests / examples

| file | loc |
|---|---|
| `tests/inflight_leak_probe.rs` | 74 |
| `tests/integration.rs` | 5034 |
| `tests/lrc_pairing_probe.rs` | 131 |
| `tests/lrc_review_probe.rs` | 90 |
| `tests/opencode_free_egress_probe.rs` | 939 |
| `tests/router_algo_probe.rs` | 141 |
| `tests/router_dispatch_probe.rs` | 96 |
| `examples/loadgen.rs` | 142 |
| `examples/mock_upstream.rs` | 65 |

## 2. Cargo.toml dependencies

- **31 dependencies, 1 dev-dependency.**
- Package: `omniroute-rust 1.2.0`, edition 2021, MIT, bin `omniroute`.

| name | version | features |
|---|---|---|
| axum | 0.8 | macros |
| tokio | 1 | full |
| tokio-stream | 0.1 | — |
| hyper | 1 | full |
| hyper-util | 0.1 | client-legacy, http1, tokio |
| http-body-util | 0.1 | — |
| tower | 0.5 | — |
| tower-http | 0.6 | cors, trace |
| reqwest | 0.12 | json, stream, rustls-tls, gzip, brotli |
| serde | 1 | derive |
| serde_json | 1 | preserve_order, raw_value |
| sha2 | 0.10 | — |
| toml | 0.9 | — |
| clap | 4 | derive, env |
| dashmap | 6 | — |
| rand | 0.9 | — |
| uuid | 1 | v4 |
| tracing | 0.1 | — |
| tracing-subscriber | 0.3 | env-filter |
| thiserror | 2 | — |
| anyhow | 1 | — |
| async-trait | 0.1 | — |
| futures | 0.3 | — |
| bytes | 1 | — |
| base64 | 0.22 | — |
| once_cell | 1 | — |
| fancy-regex | 0.15 | — |
| boring | 5.3 | — |
| flate2 | 1 | — |
| brotli | 9.1.1 | — |
| ruzstd | 0.9.1 | — |

dev: **tempfile 3**

## 3. HTTP route surface

- Router built in `src/server/mod.rs::build_router` (`Router::new()` line 34).
- **93 `.route()` registrations → 85 unique paths.** Fallback: `misc::not_found`.
- Layers: `DefaultBodyLimit` (from `config.max_body_bytes`, default 32 MiB), `Extension(body::MaxBodyBytes)`, CORS `Any/Any/Any`.

### Inbound model surfaces

| path | method | handler |
|---|---|---|
| `/v1/chat/completions` | post | `chat::chat_completions` |
| `/v1/completions` | post | `chat::completions` |
| `/v1/messages` | post | `messages::messages` |
| `/v1/messages/count_tokens` | post | `messages::count_tokens` |
| `/v1/responses` | post | `chat::responses` |
| `/v1/models` | get | `models::list` |
| `/v1/embeddings` | post | `chat::passthrough_embeddings` |
| `/v1/rerank` | post | `chat::passthrough_rerank` |
| `/v1/moderations` | post | `chat::passthrough_moderations` |
| `/v1/provider-connections/{id}/sync-models` | post | `admin::provider_connections_sync_models` |
| `/v1/provider-connections/{id}/models` | get | `admin::provider_connections_models` |
| `/v1/provider-connections/{id}/models/{*model}` | delete | `admin::provider_connection_model_delete` |

### Management / dashboard / multimodal

Every registered path (unique, sorted):

- `/`
- `/api/health`
- `/api/health/ping`
- `/dashboard`
- `/dashboard/{*path}`
- `/healthz`
- `/livez`
- `/readyz`
- `/v1`
- `/v1/account-quotas`
- `/v1/admin/service/restart`
- `/v1/admin/service/stop`
- `/v1/api-keys`
- `/v1/api-keys/{id}`
- `/v1/api-keys/{id}/reveal`
- `/v1/api-keys/{id}/rotate`
- `/v1/audio/speech`
- `/v1/audio/transcriptions`
- `/v1/audio/translations`
- `/v1/audit`
- `/v1/auth/change-password`
- `/v1/auth/login`
- `/v1/auth/logout`
- `/v1/auth/me`
- `/v1/batches`
- `/v1/batches/{id}`
- `/v1/cache/health`
- `/v1/chat/completions`
- `/v1/combo-health`
- `/v1/combo-presets`
- `/v1/combo-studio`
- `/v1/combos`
- `/v1/combos/managed`
- `/v1/combos/managed/{id}`
- `/v1/combos/test`
- `/v1/completions`
- `/v1/compression`
- `/v1/embedded-services`
- `/v1/embeddings`
- `/v1/endpoints`
- `/v1/files`
- `/v1/free-tiers`
- `/v1/images/edits`
- `/v1/images/generations`
- `/v1/images/upscale`
- `/v1/logs`
- `/v1/logs/export`
- `/v1/messages`
- `/v1/messages/count_tokens`
- `/v1/model-catalog`
- `/v1/model-catalog/choices`
- `/v1/model-catalog/refresh`
- `/v1/models`
- `/v1/moderations`
- `/v1/ocr`
- `/v1/opencode-free`
- `/v1/opencode-free/refresh`
- `/v1/opencode-usage`
- `/v1/opencode-usage/refresh`
- `/v1/provider-catalog`
- `/v1/provider-connections`
- `/v1/provider-connections/import`
- `/v1/provider-connections/test-all`
- `/v1/provider-connections/{id}`
- `/v1/provider-connections/{id}/models`
- `/v1/provider-connections/{id}/models/{*model}`
- `/v1/provider-connections/{id}/sync-models`
- `/v1/provider-connections/{id}/test`
- `/v1/provider-quotas`
- `/v1/provider-quotas/{provider}`
- `/v1/providers`
- `/v1/providers/test-batch`
- `/v1/quota-share`
- `/v1/quotas`
- `/v1/rerank`
- `/v1/responses`
- `/v1/routing/trace`
- `/v1/settings`
- `/v1/settings/custom-system-prompt`
- `/v1/speech-to-text`
- `/v1/stats`
- `/v1/stats/providers`
- `/v1/text-to-speech`
- `/v1/usage/analytics`
- `/v1/videos`

Handler modules: `health` (5), `chat` (20 handlers incl. all passthroughs), `messages` (2), `models` (15), `admin` (22), `dashboard` (29), `misc` (2 + fallback). `providers_admin`, `combos_admin`, `security`, `auth` are store/guard layers with no direct routes.

## 4. Executors / providers

No `trait Executor` / `trait Provider` abstraction exists. Dispatch is a concrete UpstreamClient plus a Format-driven match; providers are data (RegistryEntry), not types. The only trait is usage_probe::UsageProbe.

| file | loc | role | symbols |
|---|---|---|---|
| `src/upstream/executor.rs` | 499 | the executor: execute() (reqwest/rustls) and execute_free_lane() (Bun transport); builds url+headers from RegistryEntry + credentials | `UpstreamClient`, `UpstreamResponse`, `UpstreamError`, `build_upstream_request`, `upstream_error`, `upstream_error_with_text` |
| `src/upstream/bun.rs` | 2569 | BoringSSL/Bun-fingerprint HTTP transport for the OpenCode free lane; proxy egress pool; blocking worker at line 485 | `RawResponse`, `Egress`, `mask_proxy_url`, `mask_egress_label`, `validate_proxy_url`, `is_egress_failure`, `EGRESS_ERROR_CODE` |
| `src/registry.rs` | 1170 | provider catalog: built-in provider/model table + dynamic openai-compatible-*/anthropic-compatible-* registration; capability lookups | `Registry`, `RegistryEntry`, `Format`, `AuthType`, `AuthHeader`, `ModelMetadata`, `ModelCapabilities`, `static_registry`, `register_dynamic`, `provider_aliases`, `resolve_provider_alias` |
| `src/config.rs` | 1151 | credential + per-provider tuning source feeding the registry/executor | `ProviderTuning`, `ProviderCredentials`, `Config::effective_registry`, `providers_with_keys`, `api_key_for` |
| `src/server/providers_admin.rs` | 292 | dashboard-managed connection store (provider-connections.json) -> credentials_overlay + account_pools | `ProviderConnection`, `ProviderConnectionStore`, `mask_key` |
| `src/state.rs` | 1169 | runtime provider view + account round-robin + capability accessors used per candidate | `ProviderRuntime`, `AccountCredential`, `AppState::api_key_for`, `base_url_for`, `capabilities_for_model` |
| `src/usage_probe.rs` | 481 | per-provider quota/usage probe abstraction (the only trait in the provider path) | `UsageProbe` |

Only trait declared: `usage_probe::UsageProbe`. (`object` match in `opencode_quota.rs` is a serde helper, not a trait.)

## 5. Translators (`src/translate/`)

Hub-and-spoke, `openai` is the hub (see `src/translate/mod.rs`).

| file | loc | request | response | stream state |
|---|---|---|---|---|
| `src/translate/openai_claude.rs` | 879 | `openai_request_to_claude` | `claude_response_to_openai`, `openai_response_to_claude` | — |
| `src/translate/gemini.rs` | 613 | `openai_request_to_gemini` | `gemini_response_to_openai` | `GeminiStreamState` |
| `src/translate/responses.rs` | 1160 | `responses_request_to_chat`, `chat_request_to_responses` | `responses_response_to_chat`, `chat_response_to_responses` | `ResponsesStreamState`, `ResponsesToOpenaiStream` |
| `src/translate/stream.rs` | 539 | — | — | `ClaudeToOpenaiStream`, `OpenaiToClaudeStream` |
| `src/translate/mod.rs` | 10 | — | — | — |

Hub helpers in `chat_core.rs`: `UpstreamSource` (3469, wire→openai), `InboundSink` (3501/3508, openai→inbound incl. `Completions` DONE), `translate_json_response` (251), `ProvFormat` match at ~121.

## 6. Env vars (`env::var` / `env::var_os` / `env!`) — exact-name hits

| var | file:line |
|---|---|
| `CARGO_PKG_VERSION` | src/lib.rs:36 |
| `DATA_DIR` | src/config.rs:473 |
| `HOME` | src/config.rs:476, src/config.rs:559 |
| `OMNIROUTE_ADMIN_PASSWORD` | src/state.rs:299 |
| `OMNIROUTE_API_KEY` | src/cli.rs:217, src/cli.rs:249 |
| `OMNIROUTE_DATA_DIR` | src/config.rs:470 |
| `OPENCODE_GO_API_KEY` | src/opencode_quota.rs:564 |

All other `OMNIROUTE_*` / `OPENCODE_*` knobs are read indirectly through `Config::load`'s env layers (see §8) — `grep` finds ~80 names: `OMNIROUTE_COMPRESSION*`, `OMNIROUTE_THINKING_*`, `OMNIROUTE_PROVIDER_SYNC_*`, `OMNIROUTE_MODEL_CATALOG_*`, `OMNIROUTE_OPENCODE_FREE_*`, `OMNIROUTE_OPENCODE_QUOTA_*`, `OMNIROUTE_MAX_BODY_BYTES`, `OMNIROUTE_MIN_TIME_BETWEEN_REQUESTS_MS`, `OMNIROUTE_CONCURRENT_REQUESTS`, `OMNIROUTE_REQUESTS_PER_MINUTE`, `OMNIROUTE_STRIP_HISTORICAL_REASONING`, `OMNIROUTE_LOG`, `OMNIROUTE_CIRCUIT_BREAKER_*`, plus bare `OPENCODE_FREE_*` aliases.

## 7. CLI flags (clap 4 derive, `src/main.rs` + `src/cli.rs`)

- Global: `--output <table|json>`, `--api-key <KEY>` (env `OMNIROUTE_API_KEY`), `--base-url <URL>`.
- Subcommands: `serve` (default) `--port --host`; `status` `--port`; `stop`; `models` `--port`; `providers` `--port`; `combos`; `doctor`; `reset-password` `--password --password-stdin`.

## 8. Config — where it is read

- data dir precedence: `$OMNIROUTE_DATA_DIR` → `$DATA_DIR` → `$HOME/.omniroute-rust` → `./.omniroute-rust` → `.`
- env layers (first wins): `$DATA_DIR/.env` → `~/.omniroute-rust/.env` → `cwd/.env` → `process env`
- runtime tuning: `$DATA_DIR/omniroute.toml (serde: ProviderTuning, ComboConfig, ServerTuning, ThinkingTuning, OpenCodeFreeTuning, OpenCodeFreeSettings)`
- credentials: `$DATA_DIR/provider-credentials.json + <PROVIDER>_API_KEY env`

Files under `$DATA_DIR` the process touches:

| file | role | referenced in |
|---|---|---|
| `api-keys.json` | ApiKeyStore (per-key model scoping) | `src/server/security.rs` |
| `combos.json` | dashboard-managed combo overlay | `src/server/combos_admin.rs` |
| `dashboard-auth.json` | salted SHA-256 admin password | `src/cli.rs`, `src/server/security.rs` |
| `flat.json` | ? | `src/config.rs` |
| `languages.json` | ? | `src/server/dashboard.rs` |
| `model-catalog.json` | models.dev snapshot cache | `src/model_catalog.rs` |
| `omniroute.pid` | pidfile | `src/cli.rs` |
| `omniroute.toml` | runtime tuning (server/compression/opencode_free/thinking/providers/combos) | `src/config.rs`, `src/server/models.rs` |
| `opencode-free-budget.json` | UTC-day budget counters | `src/opencode_free_budget.rs` |
| `opencode-free-sessions.json` | ses_ memo | `src/opencode_free.rs` |
| `opencode-free.json` | free-lane roster cache | `src/opencode_free.rs` |
| `provider-connections.json` | dashboard-managed connections → credentials_overlay + account_pools | `src/server/providers_admin.rs`, `src/state.rs` |
| `provider-credentials.json` | provider credentials (serde HashMap) | `src/cli.rs`, `src/config.rs` |
| `providers.json` | ? | `src/server/dashboard.rs` |
| `quotas.json` | QuotaStore overrides | `src/server/combos_admin.rs` |
| `sess-env.json` | ? | `src/config.rs` |
| `sessions-test.json` | ? | `src/config.rs` |
| `warm.json` | ? | `src/config.rs` |

## 9. DB / storage

- **none (no sqlite/sled/redb/rusqlite/CREATE TABLE/migrations dir)**
- JSON stores: `provider-connections.json`, `provider-credentials.json`, `api-keys.json`, `dashboard-auth.json`, `combos.json`, `quotas.json`, `model-catalog.json`, `opencode-free.json`, `opencode-free-sessions.json`, `opencode-free-budget.json`
- TOML stores: `omniroute.toml`
- Secrets written via `lib::write_secret_file` (atomic 0600 create + rename).

## 10. Background jobs / timers

| file:line | call |
|---|---|
| `src/core/chat_core.rs:3584` | `tokio::spawn(async move {` |
| `src/model_catalog.rs:533` | `tokio::spawn(async move {` |
| `src/opencode_free.rs:1011` | `tokio::spawn(async move {` |
| `src/opencode_free.rs:2234` | `tokio::spawn(async move {` |
| `src/opencode_free_budget.rs:1970` | `tokio::spawn(async move {` |
| `src/opencode_quota.rs:472` | `tokio::spawn(async move {` |
| `src/provider_sync.rs:13` | `tokio::spawn(async move {` |
| `src/server/admin.rs:486` | `tokio::spawn(async move {` |
| `src/server/admin.rs:1577` | `tokio::spawn(async {` |
| `src/server/admin.rs:1601` | `tokio::spawn(async {` |
| `src/upstream/bun.rs:30` | `//! happen on a blocking worker ([`tokio::task::spawn_blocking`]) and are handed` |
| `src/upstream/bun.rs:485` | `let worker = tokio::task::spawn_blocking(move || {` |

Named loops:

- `model_catalog::spawn_background` — `model_catalog.rs:533`, 3600s cadence, 300s backoff
- `opencode_free::spawn_background` (roster) — `opencode_free.rs:2234`
- `opencode_free::spawn_session_saver` — `opencode_free.rs:1011`, 2s
- `opencode_free_budget::spawn_background` — `opencode_free_budget.rs:1970`, `SAVE_INTERVAL_MS`
- `opencode_quota::spawn_background` — `opencode_quota.rs:472`, ttl
- `provider_sync::spawn_background` — `provider_sync.rs:13`, ttl (per-connection `/models`)
- `chat_core` stream pump — `chat_core.rs:3584` (`tokio::spawn`), timers 3605/3620/3658/5437-5465
- `chat_core` admission slot poll — `chat_core.rs:1444`, 1656 (`SLOT_POLL_MS`)
- rate-limiter queue — `router/rate.rs:103`, 123
- Bun transport blocking worker — `upstream/bun.rs:485` (`spawn_blocking`)
- admin service restart/stop — `server/admin.rs:486, 1577, 1601`

## 11. Chat request data flow (10-20 lines)

1. POST /v1/chat/completions|/v1/completions|/v1/responses -> src/server/mod.rs:43-47 -> src/server/chat.rs:37/47/57
2. chat.rs::run (line 66): auth::require -> parse_body -> extract_model -> stream_flag -> build ChatRequest
3. handle_chat (src/core/chat_core.rs:338): per-key model scoping via api_keys.by_key+admits_model
4. apply_thinking_policy + optional strip_historical_reasoning (chat_core.rs:372-375)
5. compression::apply(body, runtime compression_config, x-omniroute-compression) -> compressed body + tokens_saved (381-401)
6. combo::resolve_candidates_with(state, model_str, RequestFit) -> ordered candidate chain (410, src/router/combo.rs:825)
7. candidate filters: vision/PDF capability retain, per-candidate context-window fit (412-459)
8. 'passes loop 0..2 (normal + half-open probe), MAX_GLOBAL_ATTEMPTS + COMBO_LOOP_SAFETY_TIMEOUT_MS (518-537)
9. per candidate: registry.get(provider) -> Format/AuthType; circuit+rate gates; account_cursor round-robin from account_pools (2764-2790)
10. translate inbound body to provider wire format: openai_request_to_claude / openai_request_to_gemini / responses_request_to_chat / openai passthrough (121-123)
11. build_upstream_request (src/upstream/executor.rs:225) -> url+headers; free lane re-homed to /inference/v1 + lane headers + ses_ session (2792-2848)
12. dispatch: state.upstream.execute(...) or state.upstream.execute_free_lane(...) via Bun/BoringSSL + proxy Egress (2867-2883)
13. non-2xx: record_verdict, Retry-After, classify free-quota 429 / lane gate / context-length / generic 400-size -> TryResult::Next (fallback)
14. 2xx JSON: serde parse -> translate_json_response(wire_format, inbound) -> axum JSON (3084-3100)
15. 2xx SSE + stream: stream_response_pump (3555) spawns task, mpsc ch(32), SseParser -> UpstreamSource(wire->openai) -> InboundSink(openai->inbound), heartbeat 15s / idle 600s / readiness 80s
16. 2xx SSE but stream=false: accumulate_stream_json folds SSE into one JSON then translate_json_response (3053-3081)
17. usage via state::usage_from_value; empty-output 2xx is failed over; request_log + model_aggregates updated

## 12. Where state lives

- `src/state.rs:197 AppState`
- In-memory only: `request_log (Mutex VecDeque)`, `audit_log (cap 500)`, `model_aggregates`, `request_log_total/failures atomics`, `system_prompt RwLock`, `account_cursor AtomicU64`, `circuits CircuitStore`, `rate RateLimiter`, `compression_config RwLock`
- Hydrated from disk at boot: `provider_connections (provider-connections.json)`, `api_keys (api-keys.json)`, `auth (dashboard-auth.json)`, `combos (combos.json)`, `quota_overrides (quotas.json)`, `registry (static + provider-connections.json dynamic)`
- Background-refreshed caches: `model-catalog.json`, `opencode-free.json`, `opencode-free-sessions.json`, `opencode-free-budget.json`, `provider /models sync`
