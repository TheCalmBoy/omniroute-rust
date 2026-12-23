# Feature Parity: omniroute-rust vs the original (TypeScript)

Reference: `diegosouzapw/OmniRoute` v3.8.x (shallow-clone analysis of the
`open-sse/` gateway engine + `src/server` HTTP layer + `bin/cli`). The original
project is ~14,400 files (Next.js desktop/PWA/UI, 352+ provider-specific web
executors, MCP/A2A, etc.). This repository is a **Rust rewrite of the
gateway core only** — not the whole product. Item-by-item comparison below.

## 1. Endpoints

| Endpoint | Original | Rust | Notes |
|---|---|---|---|
| `POST /v1/chat/completions` | ✅ | ✅ | JSON + SSE |
| `POST /v1/messages` (+count_tokens) | ✅ | ✅ | claude wire format in/out; count_tokens is a local estimate |
| `POST /v1/responses` | ✅ | ✅ | openai-responses ⇄ chat translation |
| `POST /v1/completions` | ✅ | ✅ | legacy prompt shape projected onto chat |
| `GET /v1/models`, `/v1` | ✅ | ✅ | `{object:"list", data:[{id,provider,contextWindow,maxTokens,contextLength,...}]}` |
| `POST /v1/embeddings|rerank|moderations` | ✅ | ✅ | single-provider passthrough via `provider/model` prefix |
| `POST /v1/images/{generations,edits,upscale}` | ✅ | ✅ | single-provider passthrough (`provider/model` prefix or `x-omniroute-provider` header); no IMAGE_PROVIDERS registry |
| `POST /v1/audio/{transcriptions,translations,speech}`, `/v1/speech-to-text`, `/v1/text-to-speech` | ✅ | ✅ | **raw passthrough**: client body + content-type forwarded verbatim (multipart supported; provider from the `model` form field or header) |
| `POST /v1/videos`, `/v1/videos/generations`, `/v1/music/generations`, `/v1/ocr`, `/v1/files` | ✅ | ✅ | passthrough (ocr/files accept multipart) |
| `POST /v1/search` | ✅ | ✅ | normalized search (7 providers: Tavily/Exa/Brave/Serper/Firecrawl/Jina/TinyFish, `search/auto` failover); see [search-oauth.md](search-oauth.md) |
| `POST /mcp`, `omniroute mcp` | ✅ | ✅ | read-only MCP (JSON-RPC over HTTP + stdio, management-gated HTTP); tools list_models/list_combos/usage_summary/health/selection_stats/quota_learned |
| `POST /v1/batches`, `GET /v1/batches`, `GET /v1/batches/{id}` | ✅ | ✅ | batches have no model field → provider via `x-omniroute-provider` header |
| `GET /healthz /readyz /livez /api/health(/ping)` | ✅ | ✅ | same shapes (`ok\n` / JSON) |
| Unknown paths | JSON 404 `unknown_route` | ✅ identical | never HTML |
| `/v1/combos(/test)`, `/v1/providers`, `/v1/quotas` | ✅ | ✅ | combos read-only + dry-run test; providers/quotas aggregated from in-memory circuit state |
| Management plane (dashboard session, CRUD, analytics) | ✅ | ✅ | Rust: session login + API keys + provider connections + analytics/audit/log-export (JSON config/state files + SQLite request history/audit). See §11 |
| Error shape | `{error:{message,type,code}}` | ✅ identical | matches `errorConfig.ts#ERROR_TYPES` |

### Multimodal image input (chat)

Image input inside chat messages is supported across all three upstream
formats (parity: the original's content-block translation):

| Direction | Mapping |
|---|---|
| openai → openai-format | `image_url` parts pass through verbatim |
| openai → claude-format | `image_url` → claude image block: `data:` URLs → `{type:"base64", media_type, data}`; http(s) → `{type:"url"}` |
| claude → openai-format | claude image block → `image_url` (base64 source → data URL; url source → url) |
| openai → gemini | `data:` URL → `inlineData {mimeType, data}`; http(s) URL → `fileData {fileUri, mimeType}` |
| openai-responses → chat | `input_image` → `image_url` |

Combo model ids are multimodal-aware: `/v1/models` exposes `supportsVision` and
`modalities` for providers and combos. When a chat request contains an image,
the combo candidate list is filtered to vision-capable candidates before
fallback, so a text-only fallback is not selected for an image request.
The catalog uses model-aware `contextWindow`/`maxTokens` (with legacy
`contextLength` retained). Combo ids advertise the largest candidate window,
then dispatch filters candidates against the actual input plus output size, so
a homogeneous 1M chain is not reduced to the old 128K combo default. Catalog
rows also expose text/image/PDF input, vision/PDF
support, and provider/model reasoning effort levels.
Managed provider connections can refresh the upstream `/models` endpoint; its
non-secret capability fields override heuristics without storing credentials.
Only connected/enabled providers and visible models are catalogued; enabled
managed combos and built-in auto routes are included only when they resolve to
at least one connected candidate.

Many providers publish new models through `/models` with **only** an id — no
context, output, modality or reasoning metadata — so those fields cannot be
synced from the provider. The gateway therefore resolves model capabilities
from a shared catalog snapshot, fetched over the network and cached on disk.

**Runtime cache** (`src/model_catalog.rs`):

- On boot the on-disk snapshot at `$DATA_DIR/model-catalog.json` is loaded; a
  compact 160-row built-in snapshot covers offline / first-boot starts.
- A background task refreshes from `https://models.dev/api.json` (also
  overridable) when the snapshot is older than the TTL, then re-checks hourly.
  Failures are logged and retried; the previous snapshot stays active.
- Writes are atomic (temp file + rename), so a crash cannot corrupt the cache.

Lookup is **model-first**: an exact `provider|model` row wins, otherwise the
same model id resolves on any provider, so a model reached through a different
gateway or a custom relay reports the same capabilities. Disagreeing rows take
the most common value with ties resolved conservatively (smaller window, fewer
modalities) so an unknown relay is never over-advertised. Resolution order:
provider `sync-models` metadata → catalog snapshot → name heuristics.

| Env var | Default | Meaning |
|---|---|---|
| `OMNIROUTE_MODEL_CATALOG_AUTOUPDATE` | false | Automatic background refresh |
| `OMNIROUTE_MODEL_CATALOG_TTL_HOURS` | 24 | Refresh when older than this |
| `OMNIROUTE_MODEL_CATALOG_URL` | `https://models.dev/api.json` | Upstream catalog |

Endpoints: `GET /v1/model-catalog` (state: model count, TTL, cache timestamp)
and `POST /v1/model-catalog/refresh` (force a refresh now).

## 2. Provider system

- Original `providerRegistry.ts` ≈ 240 providers (OAuth / web-reverse executors:
  antigravity, grok-web, deepseek-web, cursor, bedrock, vertex, ...).
- The Rust version statically registers **169 providers**: 122
  bulk-extracted plain-HTTP API-key entries (OpenAI/OpenAI-Responses/
  Claude/Gemini wire formats) plus hand-written entries, the
  `ollama`/`lmstudio` local lanes and 12 operator-supplied local gateways
  (`9router`, `vllm`, `llama-cpp`, …; base URL required upfront — there is
  no `OMNIROUTE_ENABLE_LOCAL_AI` gate), the `codex`/`antigravity`
  subscription OAuth executors, and 7 search providers (`tavily`, `exa`,
  `brave`, `serper`, `firecrawl`, `jina`, `tinyfish`). A registered
  provider does nothing until given a credential; the dashboard's
  352-entry catalog is a directory of what could be connected, not 352
  working integrations. Bulk-extracted entries use the original registry's
  base URLs, auth headers and URL suffixes (`?beta=true`) verbatim:
  - anthropic: `https://api.anthropic.com/v1/messages?beta=true` + `x-api-key` + `anthropic-version: 2023-06-01`
  - gemini: `{base}/models/{m}:streamGenerateContent?alt=sse` + `x-goog-api-key`
  - kimi: `forceStream` (upstream always streams; the gateway folds back to JSON)
- Chat-path building mirrors `normalizeOpenAIChatUrl`: full-path bases pass
  through, `.../v1` gains `/chat/completions`, anything else gains
  `/v1/chat/completions` (this also fixes double-path URLs for full-path bases
  such as glm/perplexity/doubao, whose registry bases are now stored verbatim).
- Deliberately not imported: oauth/cookie/web executors, stdio/websocket
  transports, custom key headers (oneminai/ideogram), non-HTTP formats
  (antigravity/cursor/kiro/clova/magnific-image/custom), providers without a
  base URL, and multi-URL failover (single base only).
- Dynamic families `openai-compatible-*` / `anthropic-compatible-*` /
  `anthropic-compatible-cc-*` (cc family uses `/chat_completion?beta=true` +
  an `anthropic-beta` header) — same behavior as the original
  `services/provider.ts`.
- `parseModel` (`open-sse/services/model.ts`): `provider/model`, alias
  resolution, bare-model heuristics, `[1m]`/`:1m` extended-context suffix — all
  implemented; the Rust version additionally validates the prefix against the
  live registry at routing time (more permissive than the original's
  alias-only table).

## 3. Routing / fallback (combo)

| Item | Original | Rust |
|---|---|---|
| Strategy set | 21 (incl. fusion/pipeline/quota-share/context-relay) | **10 canonical**: priority, round-robin, weighted, random, least-used, p2c, cost-optimized, context-optimized, lkgp, smart (cache-aware account selection, affinity soft-capped); legacy names (fill-first/auto→priority, cache-optimized/quota-share/quota-weighted/reset-aware/decision→smart) migrate on read for saved combos, are rejected on write with the canonical name, and unknown strategies error explicitly; auto routers collapsed to `auto/best` + `auto/free` (legacy suffix ids migrate) |
| `MAX_COMBO_DEPTH` | 3 (hard 10) | 3 / hard 10 ✅ |
| `MAX_GLOBAL_ATTEMPTS` | 30 (hard 200) | 30 / hard 200 ✅ |
| `MAX_FALLBACK_WAIT_MS` | 5000 | constant retained ✅ |
| Combo loop safety timeout | 10 min | 10 min ✅ |
| Failure classification | `checkFallbackError` / RateLimitReason | ✅ same classes (auth/payment/not_found/rate_limit/server/network/client) |
| Gemini 429 metric classification | `classifyGeminiQuotaMetricFromText` (`_per_day`/`per day` → RPD, `input_token_count`/`token_count` → TPM, `_requests` → RPM); an unrecognized metric returns undecided, and the tracker exposes no reset instant | ✅ narrower slice in `terminal_error_for_lanes` (`chat_core.rs`): a Gemini 429 naming `generativelanguage.googleapis.com` plus a daily metric keeps status/message/type and gets `code: quota_exhausted`, but only when *every* lane qualifies; RPM/TPM/unknown metrics, other providers, and non-429 or mixed lanes keep `rate_limit_exceeded` |
| Terminal-quota TEXT fallback | `hasTerminalQuotaText` in `quotaExhaustion.ts`: word-bounded, case-insensitive `billing hard limit reached`, `credits? exhausted`, `subscription quota exhausted`; consulted after the status gate (402/429/403) and after the explicit Gemini metric verdict | ✅ ported for this text-only slice: a word-bounded phrase matcher (`errors.rs`) recognizes the three phrasings; `terminal_error_for_lanes` classifies each observed lane with Gemini's daily/RPM/TPM verdict first and the text fallback second, then changes only the selected error's code to `quota_exhausted` when every lane qualifies. Unit tests cover each phrase, case variants, word boundaries, unsupported statuses, Gemini precedence, and mixed lanes |
| Structured quota codes | `TERMINAL_QUOTA_CODES` in `quotaExhaustion.ts`: `structuredError.code` OR `.type`, case-insensitive, equal to `billing_hard_limit_reached`, `credits_exhausted`, `insufficient_quota`, `quota_exhausted`, or `authz_insufficient_balance`; consulted after the status gate (402/429/403) and after the explicit Gemini metric verdict | ✅ ported for this structured-code slice: a case-insensitive code/type matcher (`errors.rs::has_terminal_quota_code`) recognizes the five codes through either `ApiError.code` or `ApiError.etype`; `terminal_error_for_lanes` classifies each observed lane with Gemini's daily/RPM/TPM verdict first, then the structured code OR the terminal text, and changes only the selected error's code to `quota_exhausted` when every lane qualifies. Unit tests cover each code through both fields, case variants, both-field near-misses, unsupported statuses, Gemini precedence, and mixed lanes |
| Broader fallback reason table | the rest of `checkFallbackError` (`RateLimitReason` subclasses, OpenAI-compatible rules, quota counters, per-reason cooldowns) | ❌ not ported; only the terminal-quota code/type slice above is recognized. OpenAI-compatible-rule matching, quota-counter and cooldown behavior remain unported |
| 400 handling | param-validation 400 = user-fixable: return immediately, no provider penalty | ✅ same semantics |
| Rate-limit queue | requests queue and wait up to `maxWaitMs` before the dispatch fails | ✅ same semantics (`RATE_LIMIT_MAX_WAIT_MS`) |
| Quota preflight | per-provider quota fetchers | ⚠️ in-memory counters + learned limits + shared quota pools/units (`/v1/quota/*`), balance/window usage probes (`/v1/account-quotas`), and upstream quota fetching for metered providers (Cloudflare neurons anchor+delta, `/v1/quota/upstream`; see [upstream-quota.md](upstream-quota.md)) |
| Credential-scoped usage probes | `open-sse/services/usage/*`: OpenCode windows, OpenRouter credits, DeepSeek / Moonshot / SiliconFlow balances | ✅ `UsageProbe` trait (`usage_probe.rs`) — one probe per family, readings grouped per credential fingerprint; balance payloads that yield no number surface as "not fetched", never `0` |
| StepFun account balance | `open-sse/services/usage/stepfun.ts`: `GET {base}/v1/accounts` (Bearer), prepaid/postpaid `balance`; no currency field, so `api.stepfun.ai` → USD else CNY; base accepts `.../v1`, `.../v1/chat/completions`, or a bare host | ✅ `StepFunProbe` (`usage_probe.rs`): same URL resolution, numeric/numeric-string balance parsed from the `object: "account"` envelope, regional currency from the configured connection base URL; a non-account payload (HTML error, schema change, missing/non-numeric balance) is an error, not a zero balance |

## 4. Circuit breaking / cooldowns / backoff

| Item | Original | Rust |
|---|---|---|
| `COOLDOWN_MS` | unauthorized/paymentRequired/notFound 2min, notFoundLocal 5s, serviceUnavailable 2s, transientInitial 5s | ✅ identical |
| `BACKOFF_CONFIG` | base 1s / max 2min / level 15 | ✅ identical |
| `BACKOFF_STEPS_MS` | [60s,120s,300s,600s,1200s] | ✅ identical (model-level ban escalation) |
| Three profiles (oauth/apikey/local) | threshold 8/12/2, reset 60s/30s/15s, provider breaker 10@15min→5min / 15@30min→10min / 2@5min→1min | ✅ identical |
| env overrides | `OMNIROUTE_CIRCUIT_BREAKER_*` | ✅ `*_THRESHOLD` / `*_RESET_MS` |
| `DEFAULT_API_LIMITS` | 60 RPM / 350ms / 6 concurrent | ⚠️ deliberate divergence (owner call 2026-12-22): min-interval default is 200ms here; sliding-window limiter + queue-like wait otherwise identical |

## 5. Streaming translation

- Original: hub-and-spoke (any format → openai → target format), stateful
  per-chunk (`translateResponse` + initState).
- Rust: same architecture — `UpstreamSource` (upstream → openai chunks:
  openai passthrough / anthropic events / gemini SSE) + `InboundSink`
  (openai chunks → inbound format: openai / claude / responses / completions).
- Timeouts: connect 30s, request 600s, first-byte readiness 80s, stream idle
  600s, heartbeat 15s — same values.
- Heartbeat frame: the original uses `OPENAI_KEEPALIVE_FRAME`; the Rust
  version uses the SSE comment `: keepalive` (equivalent and safe for every
  compliant client; recorded divergence).
- `jsonBodyToSse` (synthesize SSE when the provider ignored `stream`) ✅;
  `forceStream` folding back to JSON ✅.

## 6. Token compression (RTK / Caveman)

The Rust gateway implements the core synchronous compression modes and verifies
that each mode changes the body sent to an upstream provider. This is not yet
full parity with every original engine and plan layer:

| Engine (mode) | Original | Rust |
|---|---|---|
| `lite` (RTK minimal tier) | `collapseWhitespace`, `dedupSystemPrompt`, `compressToolResults`, `removeRedundantContent`, `replaceImageUrls` | ❌ engine removed 2026-12-18 (poor canary fidelity); the name still parses and maps to `rtk` so old configs/headers never error |
| `standard` (Caveman) | 34-rule phrase compression, lite intensity only (full/ultra removed 2026-12-18; legacy names parse to lite), role contexts (all/user/assistant), `skipRules`, `minMessageLength=50`, `compressRoles=["user"]` default, preserved-block tombstoning (fences/inline code/URLs/paths/errors/stack frames), artifact cleanup, sentence recapitalization, code-dominant skip (≥3 lines, ≥30% code-like) | ⚠️ core rule table and contexts ported; custom preserve patterns, language packs, and original validation/fallback telemetry remain out of scope |
| `aggressive` | tool-result compressors → progressive aging → rule summarizer → downgrade chain | ❌ engine removed 2026-12-18; the name maps to `lrc:aggressive` |
| `ultra` | Tier-A heuristic token pruning (keepRate 0.5, minScore 0.3); SLM tier optional | ❌ engine removed 2026-12-18; the name maps to `lrc:extreme`. Caveman `full`/`ultra` intensities were removed too — `standard` keeps the lite intensity only in effect |
| `rtk` | full filter registry per command type (npm/make/docker/custom filters), raw-output pointers, learn/verify; default `maxLinesPerResult=120` | ⚠️ simplified: ANSI strip, progress-bar line filter, consecutive-duplicate dedupe, head+tail max-lines cap (default 120), document-read guard (#4559 — unknown content without command/error markers keeps its middle); per-command filter registry remains out of scope |
| `stacked` pipeline | engine pipelines | ✅ preset pipelines (`rtk+lrc:balanced+standard`, max 8 stages) via header / `[compression] pipeline` / `OMNIROUTE_COMPRESSION_PIPELINE` / dashboard, executed in written order with per-stage revert-if-grew + idempotence guard; `omniglyph` / codex-responses remain ❌ |

Surviving modes are `off | standard | rtk | lrc` (profiles conservative/balanced/aggressive/extreme). Selection currently follows: master off → recognized request header
`x-omniroute-compression` (`off|default|standard|rtk|lrc`; legacy lite/aggressive/ultra map to rtk/lrc:aggressive/lrc:extreme;
unknown values fall through, never error) → auto-trigger at
`auto_trigger_tokens` → configured `default_mode`. The original also has
routing-combo overrides, active named profiles, engine-map derived pipelines,
and `engine:<id>`/named-combo header values; those plan layers remain out of
scope. Compression is **opt-in** (default off), configurable via the
`[compression]` toml table / `OMNIROUTE_COMPRESSION` env. Responses use
`x-omniroute-compression: <mode>; source=<src>; tokens=<orig>-><comp>` and,
when rules ran, `rules: namexN` with the original 768-byte bound.
`GET /v1/compression` returns the effective configuration.

Token estimation matches the original structured-body fallback: compact-JSON
UTF-16 length divided by four, including system prompts, tools, input fields,
and JSON structure. Provider-specific tokenizers and image-token accounting
remain unimplemented.

## 7. Thinking and client compatibility

The gateway preserves client reasoning fields by default and maps common
OpenAI-compatible fields during Claude/Gemini translation. `OMNIROUTE_THINKING_MODE`
supports `passthrough` (default), `auto`/`adaptive` (remove client reasoning
fields and historical thinking blocks), and `custom` with
`OMNIROUTE_THINKING_BUDGET`. For a small-context client, use
`OMNIROUTE_THINKING_MODE=auto OMNIROUTE_COMPRESSION=rtk`; the effective policy
is returned by `GET /v1/settings`. Reasoning metadata is published on provider
and combo model rows, including `supportsThinking`, `reasoningEfforts`, and
`thinkingLevels`.
Clients that maintain a separate model profile must map those levels locally;
the discovery protocol carries context/output metadata but does not standardize
an effort selector. For pi-ai clients, use the `openai-responses` protocol for
reasoning requests; `supportsReasoningEffort` and `thinkingFormat: openai` are
only needed on the Chat Completions compatibility path. The selected combo
provider must also declare `api_type = "openai-responses"` for Responses
outbound dispatch.
OpenRouter is intentionally kept on Chat Completions and receives the
OpenRouter-specific reasoning compatibility mapping; mixed-protocol providers
such as opencode-go select the wire format per known model.

## 8. Configuration / CLI

- Default port **20129** (`--port` > `PORT` env > toml > 20129) — one above
  the original's 20128 so both can run side by side (8317 is only the
  original's mitm subsystem port).
- Credentials file is the original's `provider-credentials.json` (camelCase
  `apiKey`/`baseUrl` compatible; flat schema also accepted).
- `.env` layering differs from the original: first-wins per key in the
  order **process environment → `$DATA_DIR/.env` →
  `~/.omniroute-rust/.env` → `cwd/.env`** (the original's `loadEnvFile`
  puts files first). `OMNIROUTE_ADMIN_PASSWORD` and
  `OMNIROUTE_HISTORY_RETENTION_DAYS` are process-env only.
- CLI: the original ships ~88 subcommands (desktop tray, MCP stdio, dashboard
  management, backup/update, ...); the Rust version implements the core
  **9**: serve (default, `--port/--host/--no-open`)/status/stop/models/
  providers/combos/mcp/doctor/reset-password, with global
  `--output json|table/--api-key/--base-url` flags (`--port` is
  per-subcommand, not global). pidfile start/stop logic mirrors the original `processSupervisor`.

## 9. Web dashboard / PWA / desktop shell

The original's dashboard is a Next.js app (`src/app/(dashboard)`) wrapped by
an Electron shell. The Rust version replaces the Next.js runtime with an
**embedded web dashboard served by the gateway itself** (no Node needed)
and the Electron shell with a **Tauri** shell (`src-tauri/`); the legacy
Electron wrapper was deleted 2026-12.

| Surface | Original | Rust |
|---|---|---|
| Dashboard UI | Next.js React app (~93 nav entries, 10 sections) | ✅ embedded single-page app at `/dashboard` (Preact, no build step): reduced gateway-focused sidebar, **24 nav entries (23 visible; Radar hidden as pending, 3 external links)** over **38 registered pages**, no stub pages; `/` redirects to `/dashboard`. See [PAGES.md](PAGES.md) |
| Locales | 66 message packs | ⚠️ 2 served (`en`, `zh-CN`); the other 64 inherited packs were never served and were deleted 2026-12. zh-CN has 94 keys still rendering in English; no RTL layout |
| PWA | installable dashboard | ✅ `manifest.webmanifest` (standalone) + service worker (`/dashboard/sw.js`, network-first, never caches `/v1/*` API) |
| Desktop shell | Electron `electron/main.js` + tray + auto-updater + login/remote mode | ✅ Tauri (`src-tauri/`): spawn gateway on loopback → `/healthz` readiness → window; tray open/restart/quit; close-hides-to-tray; crash restart; single-instance lock; reuses an already-running gateway. Divergence: no auto-updater / remote login / credential inspection |
| Request history | SQLite request-history DB | ✅ SQLite history/audit store + in-memory ring for the live log view (`GET /v1/logs`) |
| Runtime stats | dashboard analytics | ✅ `GET /v1/stats` (uptime, request/failure counters, process RSS via /proc) |
| Compression management UI | compression settings pages | ✅ runtime-editable compression config: `GET/POST /v1/compression` (validated) + dashboard editor; boot values still come from toml/env |
| Dashboard auth | dashboard JWT/session | ✅ account login: first deployment default admin password **CHANGEME** (default-password login is loopback-only); `POST /v1/auth/login|logout|change-password`, sessions 7-day + cookie; `OMNIROUTE_ADMIN_PASSWORD` process-env override; "default password active" banner until changed |

## 10. Explicitly out of scope (beyond the gateway core)

- Web-reverse executors (hundreds of `open-sse/executors/*.ts`: chatgpt-web,
  claude-web, gemini-web, cursor, antigravity, grok-web, kiro, ...)
- A2A protocol server and the WebSocket routing event stream (a read-only MCP server is implemented: `POST /mcp` + `omniroute mcp` stdio)
- Semantic/idempotency caches, server-owned tool-loop, streamRecovery,
  throughput watchdog (compression itself is implemented — see §6)
- Webhook delivery, plugin runtime, agent fleets/cloud agents,
  gamification, cost-accounting pages (no dashboard pages for these —
  see [PAGES.md](PAGES.md))
- `STORAGE_ENCRYPTION_KEY` encrypted columns (Rust state is JSON files +
  SQLite history/audit in the data dir)

## Verification

- `cargo test`: unit + integration/probe suites (mock upstream, full chain); counts grow with the fork — trust cargo/CI output, not a number pinned here.
- Binary smoke test: `omniroute serve` then `/healthz`, `/v1/models`, CLI
  status/doctor.
- Benchmarks vs the original: see [BENCHMARK.md](BENCHMARK.md).

## 11. Dashboard & management plane (Rust implementation)

The Rust dashboard is a reduced, gateway-focused SPA served by the
gateway at `/dashboard` (no Next.js). It does not mirror the upstream
sidebar information architecture.

### Auth
| Item | Rust |
|---|---|
| First-install password | **`CHANGEME`** (parity with the original's first-deployment default) |
| Storage | `$DATA_DIR/dashboard-auth.json` — PBKDF2-HMAC-SHA256, 600k iterations (legacy salted-SHA-256 records upgrade on login), mode 600, re-read per check so a reset applies without a restart |
| Env override | `OMNIROUTE_ADMIN_PASSWORD` (process env only; wins on every boot) |
| Endpoints | `POST /v1/auth/login` (7-day session + HttpOnly cookie), `/logout`, `GET /auth/me`, `POST /auth/change-password` |
| Recovery | `omniroute reset-password [--password X \| --password-stdin \| piped stdin]` (parity: `bin/reset-password.mjs`) |
| Default-password UX | `using_default_password` in `/auth/me` + forced-change banner |

### Management endpoints
| Endpoint | Purpose |
|---|---|
| `GET/POST /v1/api-keys`, `PATCH/DELETE /v1/api-keys/{id}` | multi-key management; roles default/admin; `sk-or-*`; secret shown once; model-access/usage-limit/chaos fields per `createKeySchema` |
| `GET/POST /v1/provider-connections`, `PATCH/DELETE /{id}`, `POST /{id}/test` | connection CRUD with runtime registry registration; split-button test `{mode:"key"\|"message", model?, recordVerdict?}` — `key` sends no message (curated account endpoint where wired, else models-listing differential/shape checks; `model` with `key` is a 400), `message` sends one 1-token message to the picked `model` (default: cheapest free candidate). Verdicts `proven`/`key_bad` (401/403)/`valid_quota` (429/402)/`inconclusive` (404 included, never convicts); batch/test-all are key-mode, inference-free. Responses carry picker seam `messageCandidates[{model,free,source}]` (cheapest/free first, cap 50) + `defaultMessageModel` |
| `POST /{id}/sync-models`, `GET /{id}/models`, `DELETE /{id}/models/{model}` | model sync, partitioned manual/synced/registry views with resolved context/input capabilities plus the same `messageCandidates`/`defaultMessageModel` picker seam, and explicit manual-model deletion (synced duplicates win over registry seeds) |
| `GET /v1/provider-catalog` | 352-provider catalog (freeTier/ide/serviceKinds/website re-extracted from `src/shared/constants/providers/**`, partition tags per the original's ID sets) joined with live stats (`total/connected/error/allDisabled`), registry+connection models for the model-search filter, dynamic `compatibleNodes`, and honest `expirations`/`blockedProviders`/`openRouterStats` stubs |
| `POST /v1/providers/test-batch` `{mode, providerId?, connectionIds?}` | parity with `/api/providers/test-batch`: modes all/provider/oauth/free/no-auth/apikey/compatible/web-cookie/search/audio/local/upstream-proxy/cloud-agent/ide/selected (enabled-only except `selected`); `{mode, results[], summary{total,passed,failed}, testedAt}` |
| `GET /v1/stats`, `/v1/stats/providers`, `/v1/quotas`, `/v1/combo-health` | runtime + per-provider/per-combo analytics |
| `GET /v1/logs` (+`provider`,`model`,`status`,`class`,`errors`,`stream`), `GET /v1/logs/export?format=csv\|json` | request analytics + export |
| `GET /v1/audit` | management-action audit ring (login, keys, providers, password, service) |
| `GET/POST /v1/compression`, `GET /v1/settings` | runtime compression config + limits/auth view |
| `POST /v1/admin/service/restart\|stop` | sidebar service actions (systemd-friendly: restart aborts, stop exits 0) |

### Sidebar coverage

The sidebar has **24 entries** (Home · Gateway · Quota & cost · Observe ·
System · Tools · Settings · Help; 23 visible — Radar is registered but
hidden as pending, and Docs/Issues/Changelog are external links) over
**38 registered pages**, all data-backed or functional. There are no
stub pages and no `upstreamPlaceholder` factory; unported upstream
modules have no page and answer not-found. Full inventory:
[PAGES.md](PAGES.md).

UI details: 2 served locale packs (`en`, `zh-CN`; zh-CN has 94 keys
still rendering in English, no RTL layout), Material Symbols Outlined
self-hosted subset font, dark/light themes, collapsible sidebar
sections, Ctrl+K quick navigation.

### Deliberate gaps (no Rust equivalent)

Web-reverse executors (grok-web, cursor, ...) · A2A · cloud
agents/conductor · gamification/tokens/leaderboard · media-provider
pipelines · webhook delivery/editor · plugin/skill runtimes ·
feature-flag and cache admin pages · `costs/*` cost accounting ·
`analytics/evals`, `analytics/search`. (Read-only MCP exists as an API
with 6 tools — `list_models`, `list_combos`, `usage_summary`, `health`,
`selection_stats`, `quota_learned` — over HTTP and stdio, with no
dashboard page and no SSE transport; the upstream MCP surface of ~110
tools / 3 transports is not ported. The proxy registry, pricing
retention/cost routing, and the Tauri shell do exist — see §9 and the
README.)

### Providers page parity notes
The Providers page mirrors the original's structure: first-provider hint,
summary card (provider/model search, All/Configured/Compact display modes,
onboarding wizard, file import with template, Test-all), category chips with
configured/total counts, media (service-kind) filter chips, and the original
section order (Compatible → OAuth → IDE → Web/Cookie → Free → API-key/LLM →
No-auth → Upstream-proxy → Web-fetch → Aggregators → Enterprise → Cloud-agent
→ Local → Search → Embedding → Image → Audio → Video) with per-section Test-all
and Test-results modal (`mode/results/summary`), provider cards with
connected/error/disabled status + enable toggle + 1-token test, a detail view
(connections CRUD, models, test) standing in for `/dashboard/providers/[id]`,
and `?search=&model=&mode=&cat=&media=` URL filter sync. Honest divergences:
OAuth sign-in / browser-cookie sessions / IDE keychain import / expiry tracking
/ OpenRouter popularity / risk-term copy are rendered as informational states
(the cards navigate to the detail view where a key or base URL can be stored);
the gateway executes only API-key / compatible / local connections.
