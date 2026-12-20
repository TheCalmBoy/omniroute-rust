# OmniRoute-Rust

**A full Rust rewrite of the OmniRoute AI gateway** (reference: [diegosouzapw/OmniRoute](https://github.com/diegosouzapw/OmniRoute) v3.8.x, originally TypeScript/Next.js). One endpoint, multi-provider routing, quota-aware automatic fallback, SSE streaming format translation.

> 📖 中文文档：[README_zh.md](README_zh.md) ｜ Docs: [docs/BENCHMARK.md](docs/BENCHMARK.md) · [docs/PARITY.md](docs/PARITY.md) · [docs/PAGES.md](docs/PAGES.md) · [docs/ORIGINAL-SPEC.md](docs/ORIGINAL-SPEC.md) · [docs/LRC.md](docs/LRC.md) · [docs/free-provider-catalog.md](docs/free-provider-catalog.md) · [docs/upstream-quota.md](docs/upstream-quota.md) · [docs/search-oauth.md](docs/search-oauth.md) · [docs/aa-quality.md](docs/aa-quality.md) · [docs/provider-prefixes.md](docs/provider-prefixes.md) · [docs/subscription-providers.md](docs/subscription-providers.md) ｜ 中文文档见 [README_zh.md](README_zh.md) 与 [docs/zh/](docs/zh/)。

## Benchmark summary (vs the original production stack, same machine + same mock upstream)

| Metric | omniroute-rust | Original (TS) | Improvement |
|---|---|---|---|
| Idle memory (process-tree RSS) | **14 MB** | 794 MB | ~57× |
| Peak memory (SSE, 64 concurrent) | **33 MB** | 1.22 GB | ~37× |
| `/healthz` throughput (64 concurrent) | **50,293 rps** | 1,397 rps | ~36× |
| JSON proxy throughput (64 concurrent) | **14,293 rps** | 64 rps | ~223× |
| Proxy latency p50/p99 (64 concurrent) | **3 / 4 ms** | 835 / 1,070 ms | — |
| SSE streaming throughput (64 concurrent) | **1,280 rps** | 64 rps | ~20× |

Zero errors on both sides in every scenario. Re-run on 2026-10-29 on omniroute-rust
**v1.1.7** (commit `f9502e0`) vs the original npm v3.8.50, with identical limits
(100,000 RPM / 0 ms / 128 concurrent) and the same master key on both gateways, each
booted fresh; the bench instance never shares the live service port.

Methodology and full data: [docs/BENCHMARK.md](docs/BENCHMARK.md).

## Features

> **Subscription adapter warning:** optional Codex/Antigravity adapters impersonate
> vendor clients and use personal subscriptions as API capacity, which is likely
> contrary to OpenAI's/Google's terms and may lead to account restrictions.
> They require operator-owned, authorized OAuth clients configured through the
> environment; no client credentials are bundled. See
> [setup, eligibility limits and risks](docs/subscription-providers.md).

- **OpenAI-compatible API**: `/v1/chat/completions`, `/v1/completions` (legacy), `/v1/responses`, `/v1/models`, `/v1/embeddings|rerank|moderations`
- **Multimodal**: image input in chat across all three upstream formats (`image_url` verbatim for openai-format, claude base64/url blocks, gemini inlineData/fileData); generation surfaces via single-provider passthrough — `/v1/images/{generations,edits,upscale}`, `/v1/audio/{transcriptions,translations,speech}` (multipart raw passthrough), `/v1/videos`, `/v1/videos/generations`, `/v1/music/generations`, `/v1/speech-to-text`, `/v1/text-to-speech`, `/v1/ocr`, `/v1/files`, `/v1/batches` (+ `GET /v1/batches`, `GET /v1/batches/{id}`) (provider via `provider/model` prefix, multipart `model` field, or `x-omniroute-provider` header)
- **Anthropic-native API**: `/v1/messages`, `/v1/messages/count_tokens` (claude wire format in/out, auto-translated to the target provider)
- **Health endpoints**: `/healthz`, `/readyz`, `/livez`, `/api/health(/ping)`; unknown paths return an OpenAI-shaped JSON 404 (never HTML)
- **MCP server (read-only)**: `POST /mcp` (streamable-HTTP style JSON-RPC 2.0, stateless) plus `omniroute mcp` over stdio, sharing one handler. Tools: `list_models`, `list_combos`, `usage_summary`, `health`, `selection_stats`, `quota_learned` — all read-only, no credential material in any output, every `tools/call` audit-logged. HTTP access is management-gated (dashboard session, `admin`-role API key, or the static master key as `Authorization: Bearer …`); an ordinary inference key is not enough. Point an MCP client at `http://<gateway-host>:20129/mcp` with that header, or spawn `omniroute mcp` locally (snapshot view of the local data dir; HTTP is the live one)
- **Multi-provider**: 151 built-in providers by default (25 hand-written + 122 bulk-extracted plain-HTTP API-key entries in openai/openai-responses/claude/gemini formats + the `codex`/`antigravity` subscription OAuth executors + 4 search providers `tavily`/`exa`/`brave`/`serper`); `ollama`/`lmstudio` local lanes register only with `OMNIROUTE_ENABLE_LOCAL_AI=1` (153 total), plus dynamic `openai-compatible-*` / `anthropic-compatible-*` / `anthropic-compatible-cc-*` families (see [docs/PARITY.md §2](docs/PARITY.md))
- **Combo routing strategies**: priority (failover)/round-robin/fill-first/weighted/random/least-used/p2c/cost-optimized/context-optimized/lkgp/auto/smart/decision (13 canonical; aliases incl. `cache-optimized`/`quota-weighted`/`reset-aware`/`reset-window` → `smart`, `context` → `context-optimized`). `smart` is the cache-aware account selection (session/prefix-hash cache affinity + quota headroom + load + latency, hard filters first); `decision` is a deterministic, no-extra-model-call scorer over request features (capabilities, context, cost, load, free/paid) that fails open to `smart` ordering, with an opt-in Artificial Analysis quality term (`OMNIROUTE_ARTIFICIAL_ANALYSIS_API_KEY`, unset = off; see [docs/aa-quality.md](docs/aa-quality.md)); `MAX_GLOBAL_ATTEMPTS=30`, `MAX_COMBO_DEPTH=3`, 10-minute combo loop safety timeout. A combo **step** may be a `provider`, a `provider/model` (both with an optional `=weight`), **another combo by name**, or an **`auto/*` virtual combo** (e.g. `coding-free → auto/free`): nested steps expand in place at request time, bounded by `MAX_COMBO_DEPTH` and cycle-checked; `POST /v1/combos/managed` echoes the expanded list as `resolved`, and the dashboard combo builder offers auto virtual combos and existing combos in the step picker
- **Search + generic OAuth refresh**: normalized `POST /v1/search` (`search/auto` failover, combo targets, or `tavily/search`/`exa/search`/`brave/search`/`serper/search`; see [docs/search-oauth.md](docs/search-oauth.md)); OAuth provider connections auto-refresh expired access tokens from a stored refresh token (no login flows in the gateway)
- **Free-provider catalog + one-click onboarding**: embedded baseline catalog (123 providers / 781 models) merged at read time with an opt-in sync overlay and local overrides/tombstones (`GET /v1/free-catalog`, `/meta`, `/providers/{id}`); onboarding preview/add (`POST /v1/free-catalog/providers/{id}/onboarding/preview|add`) discovers models with the operator's key, probes within a budget cap, and applies quota defaults with rollback — the catalog is a hint, probing is truth (see [docs/free-provider-catalog.md](docs/free-provider-catalog.md))
- **Quota pools, units + upstream quota**: shared-budget pools (`GET|POST /v1/quota/pools`, `GET|PATCH|DELETE /v1/quota/pools/{id}`) and unit metadata (`tokens|requests|neurons|usd`) on limit sets; upstream quota fetching asks the provider itself (Cloudflare Workers AI neurons: analytics anchor + local-burn delta, `GET /v1/quota/upstream`, `POST /v1/quota/upstream/refresh`; see [docs/upstream-quota.md](docs/upstream-quota.md)). Provider model-id prefixes (`cf/…`, `glm/…`) are operator-remappable via `GET|PUT /v1/provider-prefixes` (see [docs/provider-prefixes.md](docs/provider-prefixes.md)); backup/restore snapshots live under `/v1/backup`
- **Circuit health**: error-class cooldowns (401/402/404→2min, 5xx→2s, network→5s), exponential backoff (1s base, 2min cap, 15 levels), provider-level breakers (oauth/apikey/local profiles); rate limiting **queues and waits** (`RATE_LIMIT_MAX_WAIT_MS=30000`, matching the original's request-queue semantics)
- **SSE streaming**: stateful chunk-by-chunk openai↔claude↔gemini translation; `forceStream` providers (kimi) fold upstream SSE back to JSON when the client asked for non-streaming; keepalive heartbeats (15s)
- **Web dashboard + PWA (upstream-parity UI)**: embedded single-page dashboard at `/dashboard` mirroring the original's sidebar **1:1** (`sections.ts`: 10 sections, 8 groups, 94 items in original order with `labelFallback`/`subtitleFallback` and deterministic per-item icon accents) and rendering **76 pages**: 34 data-backed pages (Home with quick-start + provider topology + recent requests, Endpoints, API Manager, Providers, Combos, Provider Quota, Compression + all context engines, Playground, Combos Studio, Translator, Batch, Traffic inspector, Usage, Combo Health, Utilization, Cache Health, Route tracing, Compression analytics, Provider Stats, Free tiers, Activity, Logs, Log export, Audit log, Health, Runtime, Resilience, Settings·General/Appearance/Sidebar/Resilience/Security) plus 42 honest stub pages for upstream-only modules (agent fleets, gamification, MCP/A2A/plugin runtimes, costs accounting, …) that state the gap instead of mocking data; every page fills the content width like the original (no 1120px cap); self-hosted Material Symbols font, upstream dark **and** light colour tokens, graph-paper wallpaper, collapsible sections, Ctrl+K quick navigation, 66 upstream locale packs with browser-language auto-detection (manual switch persisted, `en` fallback); installable as a PWA (full page audit: [docs/PAGES.md](docs/PAGES.md))
- **Account + multi-key management**: first-install admin password `CHANGEME` (upstream default) persisted as a PBKDF2-HMAC-SHA256 record (600k iterations; legacy salted-SHA-256 records upgrade on login) in `$DATA_DIR/dashboard-auth.json` (mode 600, re-read per check), `POST /v1/auth/login|logout|change-password`, `GET /v1/auth/me`, forced-change banner, and `omniroute reset-password [--password X | --password-stdin]` recovery; client keys via `GET/POST /v1/api-keys`, `PATCH/DELETE /v1/api-keys/{id}` (roles default/admin, `sk-or-*`, secret shown once); provider connections via `GET/POST /v1/provider-connections`, `PATCH/DELETE /{id}` and `POST /{id}/test` with runtime registry registration
- **Operations surface**: `GET /v1/stats/providers` (per-provider requests/errors/success/latency/tokens + live cooldown), `GET /v1/combo-health`, filtered `GET /v1/logs` (`provider`/`model`/`status`/`class`/`errors`/`stream`), `GET /v1/logs/export?format=csv\|json`, `GET /v1/audit` (management-action ring), `POST /v1/admin/service/restart\|stop` (systemd-friendly)
- **Electron desktop shell** (`electron/`): spawns the gateway, waits for `/healthz`, loads the dashboard; system tray (open/restart/quit), crash-restart, close-hides-to-tray
- **Token compression** (core RTK / Caveman modes, opt-in): modes `off | standard | rtk | lrc` (legacy `lite`/`aggressive`/`ultra` names map to `rtk`/`lrc:aggressive`/`lrc:extreme`; engines removed 2026-12-18, see catchup/COMPRESSION-REVIEW.md) selected via the `x-omniroute-compression` request header or `[compression]` toml / `OMNIROUTE_COMPRESSION` env; `GET /v1/compression` shows the effective config; responses carry `x-omniroute-compression: <mode>; source=<src>; tokens=<orig>-><comp>` plus bounded rule counts when applicable (see [docs/PARITY.md §6](docs/PARITY.md)). Stacked preset pipelines execute in written order: header `x-omniroute-compression: rtk+lrc:balanced+standard` (max 8 stages), or `[compression] pipeline` / `auto_trigger_pipeline`, env `OMNIROUTE_COMPRESSION_PIPELINE`, dashboard `POST /v1/compression` `pipeline` list; per-stage revert-if-grew and a hash idempotence guard prevent double application, pipeline bytes are frozen against the post-translation pass, and the response header reports `pipeline=<set>; source=<src>; tokens=<orig>-><comp>; stages=<stage>:<o>-><c>,...`
- **LRC — Layered Reversible Compression** (`lrc`, opt-in): bucket-aware, fail-open pipeline (protect → lossless → lossy-reversible → gate → ledger) that targets the parts of an agent payload the text-level engines never touch — historical reasoning, `tool_calls[].function.arguments`, tool results, and `tools` JSON schema — while keeping 100% protected-fragment fidelity and tool_call↔tool_result pairing; profiles `conservative | balanced | aggressive | extreme`; see [docs/LRC.md](docs/LRC.md) for the design and [docs/reports/lrc-benchmark-2026-10-22.md](docs/reports/lrc-benchmark-2026-10-22.md) for measured savings
- **Reasoning policy**: OpenAI-compatible `reasoning_effort`, `reasoning`, `max_completion_tokens`, Claude thinking, and Gemini thinking budgets; `[thinking]` or `OMNIROUTE_THINKING_MODE` supports `passthrough` (default), `auto`/`adaptive` (strip client reasoning for provider defaults), and `custom` with `OMNIROUTE_THINKING_BUDGET`. Use `auto` with `OMNIROUTE_COMPRESSION=rtk` for small-context clients.

Clients with their own model registry do not infer selectable reasoning levels
from a generic `/v1/models` discovery response. Declare them in the client
profile with `reasoningEfforts` and the matching wire compatibility:

```yaml
api: openai-responses
models:
  - id: custom-model
    contextWindow: 1000000
    maxTokens: 131072
    input: [text, image]
    reasoningEfforts:
      off:
      low: low
      medium: medium
      high: high
```

Use `api: openai-responses` for reasoning-capable clients. The
`supportsReasoningEffort`/`thinkingFormat: openai` compat block is only for
clients deliberately using `/v1/chat/completions`.
- **Rate limiting**: defaults 60 RPM / 350ms min interval / 6 concurrent per connection (DEFAULT_API_LIMITS; applies to api-key providers only, local providers exempt), all overridable via environment variables
- **OpenCode Zen free lane (zero config, auto-discovered)**: the `opencode` / `opencode-zen` providers are routable with the literal `public` credential, so the anonymous free tier needs no registration. The roster is the live directory (`GET https://opencode.ai/zen/v1/models`, refreshed every 12h by default, cached at `$DATA_DIR/opencode-free.json`) intersected with the models.dev zero-cost verdict, minus locally blocklisted ids and ids this gateway has learned are region-blocked, delisted or rate-limited. Free-lane credential selection is a per-request decision: `auto` (default) round-robins the managed `opencode` / `opencode-zen` accounts and sends each one's own key, falling back to the literal `public` credential when the pool is empty, exhausted or cooling (`key` also allows the env/config key, `public` forces anonymous; `OMNIROUTE_OPENCODE_FREE_USE_KEY` stays as a legacy alias). A keyed Zen free call is gated by the workspace's "Allow free endpoints" privacy setting and answers 400 until the operator opts in; a refused keyed call parks the lane on `public` for 6h. A local UTC-day budget (`$DATA_DIR/opencode-free-budget.json`, 200 requests per account and for `public`, persisted across restarts) skips spent credentials without an upstream request, records the ceiling observed from a daily `429 FreeUsageLimitError` (`learned_limit`, conservative, kept across the UTC rollover and re-raised 20% per period after 7 stale days), cools the credential to its `Retry-After` (a short one is treated as a burst limit and cools only briefly), and — when two credentials of the same model answer a daily 429 within 60s — learns that the budget is egress-scoped and parks the lane for the rest of the window instead of probing accounts. `GET /v1/opencode-free` exposes the mode, the learned scope and the per-credential counters. Conversation sessions are memoised in `$DATA_DIR/opencode-free-sessions.json` (seed digests only), so a restart keeps reusing the `ses_*` ids the upstream already accepted instead of minting a fresh one per conversation; the same file keeps the last eight upstream-accepted (warm) sessions and the session-admission state. Dashboard probes use one shared session per provider rather than one per model. `OMNIROUTE_OPENCODE_FREE_SESSION_FALLBACK=true` additionally retries a request once on a warm session when a fresh session is refused with a long `Retry-After` (a session-admission refusal, not quota); it is off by default until the upstream behaviour is fully validated. Independently of that flag, a daily-class 429 that arrives after fewer than `OMNIROUTE_OPENCODE_FREE_LEARNED_MIN_SAMPLES` (default 10) accepted requests is treated as a **suspected session-admission refusal** rather than a dead quota: it only backs off for `OMNIROUTE_OPENCODE_FREE_SHORT_QUOTA_COOLDOWN_SECS` (default 60), writes no learned ceiling, does not park the window and teaches no egress scope; three such refusals in one UTC window upgrade to the normal daily-quota handling, so a genuinely tiny quota account is still honoured. `GET /v1/opencode-free` exposes `sessionAdmissionSuspected` and `shortQuotaRefusals`. The upstream's agent-shape gate is satisfied automatically: forced streaming, the official `read` gate tool appended to the client's own tools (`tool_choice: "none"` when the client sent none), and a canonical conversation-stable `ses_*` session id. `/v1/models` marks free ids with `"free": true`; `GET /v1/opencode-free` reports the roster, its provenance and every learned denial; `POST /v1/opencode-free/refresh` re-reads the directory now. A single-provider `opencode/...` call never fans out to other providers, so a lane failure is reported fast instead of chaining through unrelated providers
- **OpenCode subscription quota (auto-discovered)**: `GET https://opencode.ai/zen/go/v1/usage` (Bearer key) is polled in the background and parsed into rolling/weekly/monthly `{status, percent, resetsAt}` windows. A fresh reading of an exhausted window soft-skips the provider's **paid** models in the combo chain — with the reason in the error body — while the half-open probe still allows recovery; a stale reading never gates. Free models on the same Go tier (`-free` ids or a catalog zero-cost verdict, e.g. `beam-free`, `step-5-preview-free`) do not consume the subscription, so they keep dispatching when the paid window is spent. `GET /v1/opencode-usage` shows the reading, `POST /v1/opencode-usage/refresh` re-reads it, and `/v1/quotas` embeds both lanes
- **Free-lane egress proxies (per-IP quota scaling)**: the free budget is counted **per egress IP**, so one address can be exhausted while another still answers. The anonymous lane can spread its traffic over a proxy pool — `OMNIROUTE_OPENCODE_FREE_PROXY_POOL` (comma-separated) or `[opencode_free] proxy_pool = [...]` in `omniroute.toml` — with `http://[user:pass@]host:port` (HTTP CONNECT; the userinfo becomes `Proxy-Authorization: Basic …`), `socks5://…` (the proxy resolves the hostname) or `socks5h://…` (the gateway resolves it locally). Selection is **sticky per conversation** (the session seed hashes to a stable pool index); a 429 or a tunnel failure rotates to the next exit, and one request tries at most `min(pool size, OMNIROUTE_OPENCODE_FREE_MAX_PROXY_EXITS)` exits (default 4). A managed account can instead carry its own `proxyUrl` in `provider-connections.json`: that egress applies only to that account, and an account without one keeps dialling directly. Budget counters gain an egress dimension, so every exit has its own learned ceiling/cooldown; a daily 429 parks only that exit's buckets and an egress-scoped lesson parks only that exit. A refused/unreachable proxy cools that exit for `OMNIROUTE_OPENCODE_FREE_PROXY_COOLDOWN_SECS` (default 30 s), refunds the reservation and rotates, so a request that never reached the upstream is not billed. `GET /v1/opencode-free` exposes `egress.exits` (masked `host:port`, mode, used/limit/in-flight/cooldown, healthy) and proxy credentials never appear in logs or status. `https://` proxy URLs are parsed but rejected (this transport does not speak TLS to the proxy), and the SOCKS scheme contract is the inverse of curl's: `socks5://` resolves at the proxy, `socks5h://` locally. When `omniroute.toml`/`.env` carries proxy credentials, keep it mode `0600`.
- **Zero-cost routing strategy**: `auto/free` (alias `auto/best-free`, which previously routed to whatever model each provider listed first) resolves to the discovered free roster only — the OpenCode Zen anonymous lane first, then any other provider's free ids — so a newly published free model joins the chain with no combo edit. The chain order is a **live composite score**, recomputed on every resolve from the discovered roster: **newness** (0.40 — how recently the id first appeared in this gateway's directory; the upstream publishes no release date), **context window** (0.30, normalised against 1M), **multimodal input** (0.20 — 0.5 for image, 0.5 for pdf), and a **recent-success** nudge (0.10, decaying over 24h). The three published criteria dominate, so a model this gateway just answered with never outranks a strictly newer and larger one — it only breaks near-ties toward something known to work. Equal totals fall back to alphabetical order so a re-resolve is stable. `GET /v1/opencode-free` reports each id's `score` breakdown (`newness`/`context`/`modalities`/`verified`/`total`/`contextWindow`), `scoreReason` and `firstSeenMs`; first-seen stamps are persisted so a restart does not make the whole roster look new. The directory itself is re-read every 12h (`OMNIROUTE_OPENCODE_FREE_TTL_SECONDS`, default 43200) — availability is learned per request and the score is recomputed at read time, so a shorter cadence buys nothing.


## Quick start

```bash
# Build
cargo build --release

# Configure providers (env vars or credentials file)
export OPENAI_API_KEY=sk-...
export ANTHROPIC_API_KEY=sk-ant-...

# Start (default port 20129)
./target/release/omniroute serve

# Or with a custom port
./target/release/omniroute serve --port 3000

# Use (OpenAI clients)
curl http://127.0.0.1:20129/v1/chat/completions \
  -d '{"model":"openai/gpt-4o","messages":[{"role":"user","content":"hi"}]}'

# Anthropic clients
curl http://127.0.0.1:20129/v1/messages \
  -d '{"model":"anthropic/claude-sonnet-4-5","max_tokens":100,"messages":[{"role":"user","content":"hi"}]}'
```

Model strings support three shapes: `provider/model` (e.g. `openai/gpt-4o`), bare model aliases (`claude-sonnet-4-5` resolves to anthropic, `gpt-4o` to openai), and the `[1m]` suffix marking 1M context. `/v1/models` reports model-aware `contextWindow`/`maxTokens` (plus legacy `contextLength`); combo ids advertise the largest candidate window and filter smaller candidates at dispatch, so homogeneous 1M coding chains expose 1M instead of the old 128K fallback.

## Podman (container)

A multi-stage `Containerfile` (Rust build → small Debian runtime, non-root,
`/healthz` healthcheck) and a `compose.yaml` for Podman Compose are included.
State lives in the `omniroute-data` named volume mounted at `/data`; the port
is published on `127.0.0.1:20129` only, so the dashboard is not LAN-exposed.

```bash
# Build + start (from the repo root)
podman compose up -d --build

# Dashboard: http://127.0.0.1:20129/dashboard
# First login password is CHANGEME — change it immediately, or set
# OMNIROUTE_ADMIN_PASSWORD (and optionally OMNIROUTE_API_KEY) in your shell
# or a .env file next to compose.yaml before the first start.
curl -fsS http://127.0.0.1:20129/healthz

podman compose logs -f     # follow logs
podman compose ps          # status incl. health
podman compose down        # stop; the data volume is kept

# Update: pull new code, rebuild, recreate (data volume untouched)
git pull
podman compose up -d --build
```

Without Compose:

```bash
podman build -t omniroute-rust .
podman run -d --name omniroute --restart unless-stopped \
  -p 127.0.0.1:20129:20129 -v omniroute-data:/data omniroute-rust
# update: podman build -t omniroute-rust . && podman rm -f omniroute, then re-run
```

Notes: provider keys can be passed as environment variables (e.g.
`-e OPENAI_API_KEY=...`) or entered in the dashboard, which stores them in
the volume. To use a host directory instead of the named volume, mount
`-v ./data:/data:Z` (rootless Podman may also need `:U` so the container's
non-root user owns it). Other subcommands work through the entrypoint, e.g.
`podman run --rm -v omniroute-data:/data omniroute-rust doctor`.

## Configuration

The data dir defaults to `~/.omniroute-rust` (override with `$OMNIROUTE_DATA_DIR`/`$DATA_DIR`); layering is first-wins per key, same as the original `loadEnvFile`:

| Source | Contents |
|---|---|
| `$DATA_DIR/provider-credentials.json` | provider credentials (`{"providers": {"openai": {"apiKey": "...", "baseUrl": "..."}}}` or flat `{"openai": {"api_key": "..."}}`); compatible with the original's camelCase fields |
| `$DATA_DIR/omniroute.toml` | port/host, `[providers.*]` tuning, `[[combos]]` |
| `.env` files | `$DATA_DIR/.env` → `~/.omniroute-rust/.env` → `cwd/.env`; `<ID>_API_KEY` auto-mapping (e.g. `ZAI_API_KEY` → provider `zai`) |
| Process environment | `OMNIROUTE_API_KEY` (gateway auth key), `PORT`, timeout/circuit/rate-limit overrides |

Example `omniroute.toml` (full example: [examples/omniroute.toml](examples/omniroute.toml)):

```toml
[server]
port = 20129

[[combos]]
name = "coding"
strategy = "priority"          # failover is an accepted alias
providers = ["anthropic/claude-sonnet-4-5", "openai/gpt-4o", "groq=2"]  # "=2" is a weighted weight
models = ["claude-sonnet-4-5"] # optional: only route these models through the combo

# Anonymous free-lane egress pool (optional): every entry is a separate
# upstream IP quota. Userinfo is masked in logs and the status endpoint.
[opencode_free]
# proxy_pool = [
#   "http://user:pass@proxy.example:3128",    # HTTP CONNECT
#   "socks5h://user:pass@socks.example:1080", # SOCKS5 with local DNS
# ]
# max_proxy_exits = 4       # exit attempts per request (default 4)
# proxy_cooldown_secs = 30  # short cooldown of a failed exit (default 30)
```

## CLI

```bash
omniroute serve [--port N] [--host ADDR] [--no-open]  # start the gateway (default subcommand; --no-open accepted for supervisors, gateway never auto-opens a browser)
omniroute status [--port N]                # pid + /healthz probe (default port 20129)
omniroute stop                             # stop via pidfile
omniroute models [--port N]                # GET /v1/models
omniroute providers [--port N]             # GET /v1/providers (connection health)
omniroute combos                           # locally configured combos
omniroute mcp                              # read-only MCP server over stdio
omniroute doctor                           # config/credentials checkup
omniroute reset-password [--password X | --password-stdin]  # reset dashboard admin password
# Global flags (any subcommand): --output json|table, --api-key, --base-url; --port is per-subcommand, not global
```

## Benchmark tooling

```bash
cargo build --release --example mock_upstream --example loadgen
./target/release/examples/mock_upstream 9900 &            # high-performance mock upstream
./target/release/examples/loadgen --url http://127.0.0.1:20129/v1/chat/completions \
  --mode json|sse|get --concurrency 64 --duration 6 --model "openai-compatible-bench/mock-model"
# Output: requests / rps / p50 / p95 / p99 / errors
```

## Testing

```bash
cargo test          # unit + integration/probe suites (full chain via mock upstream; counts grow — trust cargo output)
cargo test --test integration
cargo clippy --all-targets   # exits 0; pre-existing warnings remain (not -D warnings clean)
```

## Environment variables (same names/defaults as the original)

| Variable | Default | Meaning |
|---|---|---|
| `PORT` | 20129 | Main port (`--port` > `PORT` > `[server] port` in toml > 20129) |
| `HOST` | 127.0.0.1 | Bind address (`--host` > `HOST` > `[server] host`) |
| `OMNIROUTE_MAX_BODY_BYTES` | 33554432 (32 MiB) | Request body cap for the whole router (`[server] max_body_bytes` in toml is the fallback) |
| `OMNIROUTE_ADMIN_PASSWORD` | unset | Pins the dashboard admin password on every boot (otherwise first-install default `CHANGEME` until changed) |
| `OMNIROUTE_ALLOWED_HOSTS` | unset | Extra `Host` header names accepted by the DNS-rebinding guard (comma-separated, `*.example.com` for subdomains). Loopback/private IPs, the bind host, and CORS-origin hosts always pass; Bearer-authenticated requests skip the guard. The `CHANGEME` default password only logs in from loopback, and startup warns loudly when inference is open (no API key configured) |
| `OMNIROUTE_ENABLE_LOCAL_AI` | false | Register the `ollama`/`lmstudio` local lanes (default-off) |
| `OMNIROUTE_BACKUP_KEEP` | 10 | Backup snapshots kept under `/v1/backup` (0 disables pruning) |
| `RUST_LOG` / `OMNIROUTE_LOG` | info | Log filter (tracing env-filter syntax) for `serve`; `RUST_LOG` wins, `OMNIROUTE_LOG` also reads from the `.env` layers |
| `OMNIROUTE_API_KEY` | unset | When set, /v1/* requires a Bearer key |
| `OMNIROUTE_REDACTION_VAULT_PASSPHRASE` | unset | Optional passphrase for the persistent encrypted secret-redaction vault (storage `encrypted` in the security panel). Normally set in the dashboard settings instead, where it is held in memory only and re-entered after a restart; this env var unlocks at startup. Never stored; entries are unrecoverable if it is lost or changed |
| `OMNIROUTE_REDACTION_VAULT_KEY` | unset | Alternative to the passphrase: base64/hex 32-byte vault key. Set only one of the two |
| `REQUEST_TIMEOUT_MS` | 600000 | Upstream total timeout |
| `FETCH_CONNECT_TIMEOUT_MS` | 30000 | Connect timeout |
| `STREAM_IDLE_TIMEOUT_MS` | 600000 | Stream idle timeout |
| `STREAM_READINESS_TIMEOUT_MS` | 80000 | Silence window before the first usable stream output (empty frames restart it, up to the ceiling) |
| `STREAM_READINESS_MAX_TIMEOUT_MS` | 180000 | Ceiling on the total first-output wait, however many empty frames arrive |
| `STREAM_DISCONNECT_GRACE_PERIOD_MS` | 10000 | How long a downstream send may block on a stalled client before the pump treats it as gone (0 = unbounded) |
| `SSE_HEARTBEAT_INTERVAL_MS` | 15000 | Heartbeat keepalive |
| `RATE_LIMIT_MAX_WAIT_MS` | 30000 | Max queue wait on the rate gate (same name as the original) |
| `OMNIROUTE_REQUESTS_PER_MINUTE` | 60 | Rate limit RPM |
| `OMNIROUTE_MIN_TIME_BETWEEN_REQUESTS_MS` | 350 | Rate limit min interval |
| `OMNIROUTE_CONCURRENT_REQUESTS` | 6 | Per-connection concurrency cap |
| `RATE_LIMIT_AUTO_ENABLE_API_KEY` | true | Auto-enable the rate limiter for api-key providers |
| `OMNIROUTE_CIRCUIT_BREAKER_{OAUTH,API_KEY,LOCAL}_THRESHOLD` / `_RESET_MS` | per profile | Circuit-breaker threshold/reset overrides per auth profile |
| `OMNIROUTE_COMPRESSION` | unset (off) | Global compression mode/pipeline (`off\|standard\|rtk\|lrc[:profile]`, legacy `lite`/`aggressive`/`ultra` map to `rtk`/`lrc:aggressive`/`lrc:extreme`, or a `a+b` pipeline) |
| `OMNIROUTE_COMPRESSION_PIPELINE` / `OMNIROUTE_COMPRESSION_AUTO_TRIGGER_PIPELINE` | unset | Stacked preset pipeline (max 8 stages) / auto-trigger pipeline |
| `OMNIROUTE_COMPRESSION_AUTO_TRIGGER_TOKENS` | 0 (off) | Estimated-token threshold that engages the auto-trigger mode/pipeline |
| `OMNIROUTE_COMPRESSION_LRC_PROFILE` / `_LRC_SCHEMA` / `_LRC_REASONING` / `_LRC_FILTER` | balanced / preset | LRC profile and bucket overrides |
| `OMNIROUTE_COMPRESSION_LRC_DUMP` / `OMNIROUTE_COMPRESSION_DUMP_DIR` | true / unset | Elided LRC text is written to disk only when a dump dir is set (reversibility) |
| `OMNIROUTE_STRIP_HISTORICAL_REASONING` | true | Drop historical `reasoning_content` before dispatch (signed thinking blocks are kept) |
| `OMNIROUTE_THINKING_MODE` | passthrough | Reasoning policy: passthrough, auto, adaptive, custom |
| `OMNIROUTE_THINKING_BUDGET` | unset | Fixed reasoning budget used by custom mode |
| `OMNIROUTE_MODEL_CATALOG_AUTOUPDATE` | true | Background refresh of the model-capability catalog |
| `OMNIROUTE_MODEL_CATALOG_TTL_HOURS` | 24 | Refresh the catalog when older than this |
| `OMNIROUTE_MODEL_CATALOG_URL` | https://models.dev/api.json | Upstream capability catalog |
| `OMNIROUTE_ARTIFICIAL_ANALYSIS_API_KEY` | unset | Opt-in Artificial Analysis quality term for the `decision` strategy (operator's own key; unset = off, see `docs/aa-quality.md`) |
| `OMNIROUTE_ARTIFICIAL_ANALYSIS_AUTOUPDATE` | true | Daily background revalidation of the Artificial Analysis snapshot (max 5 requests/day) |
| `OMNIROUTE_OPENCODE_FREE_AUTOUPDATE` | true | Discover the anonymous OpenCode Zen free roster from the live directory |
| `OMNIROUTE_OPENCODE_FREE_TTL_SECONDS` | 43200 | Live-directory refresh cadence (12h) |
| `OMNIROUTE_OPENCODE_FREE_URL` | https://opencode.ai/zen | Zen base used by the free-lane discovery |
| `OMNIROUTE_OPENCODE_FREE_CREDENTIAL_MODE` | auto | Free-lane credential mode: `auto` rotates the managed account keys and falls back to `public`, `key` also uses the env/config key, `public` forces the anonymous credential |
| `OMNIROUTE_OPENCODE_FREE_DAILY_LIMIT_PER_ACCOUNT` | 200 | Local UTC-day request ceiling per managed account (tightened per window by the learned ceiling) |
| `OMNIROUTE_OPENCODE_FREE_DAILY_LIMIT_PUBLIC` | 200 | Local UTC-day request ceiling of the anonymous `public` credential |
| `OMNIROUTE_OPENCODE_FREE_LEARNED_LIMIT` | true | Learn the real ceiling from daily `429 FreeUsageLimitError` answers (`learned = min(learned, used_at_429)`, persisted across days) |
| `OMNIROUTE_OPENCODE_FREE_LEARNED_LIMIT_TTL_DAYS` | 7 | Raise a stale learned ceiling by 20% per elapsed period after this many days without a fresh 429 (0 disables) |
| `OMNIROUTE_OPENCODE_FREE_MAX_IN_FLIGHT_PER_ACCOUNT` | 2 | In-flight requests one credential may have before the request rotates to a sibling (0 = unlimited) |
| `OMNIROUTE_OPENCODE_FREE_SESSION_FALLBACK` | false | Retry once on a warm (already accepted) session when a fresh session is refused with a long `Retry-After`, before treating it as quota exhaustion (off until validated against the live upstream) |
| `OMNIROUTE_OPENCODE_FREE_SESSION_MEMO_FILE` | opencode-free-sessions.json | File (in the data dir) holding the conversation-session memo, the warm-session set and the admission state |
| `OMNIROUTE_OPENCODE_FREE_LEARNED_MIN_SAMPLES` | 10 | Daily-class 429s observed after fewer accepted requests than this are treated as suspected session admission (short cooldown only, no learned ceiling, no window park); three such refusals per window upgrade to normal daily handling. 0 = old behaviour |
| `OMNIROUTE_OPENCODE_FREE_SHORT_QUOTA_COOLDOWN_SECS` | 60 | Cooldown of one suspected low-usage refusal (capped at the upstream `Retry-After` when one is given) |
| `OMNIROUTE_OPENCODE_FREE_PROXY_POOL` | unset | Anonymous free-lane egress pool, comma-separated `http(s)://[user:pass@]host:port`, `socks5://…` or `socks5h://…` entries; unset keeps the direct dial |
| `OMNIROUTE_OPENCODE_FREE_MAX_PROXY_EXITS` | 4 | Max proxy exits one free-lane request may try (also bounded by the pool size) |
| `OMNIROUTE_OPENCODE_FREE_PROXY_COOLDOWN_SECS` | 30 | Cooldown of a proxy exit whose tunnel failed (unreachable proxy, refused CONNECT, SOCKS negotiation failure) |
| `OMNIROUTE_OPENCODE_FREE_USE_KEY` | — | Legacy alias: `true` maps to `CREDENTIAL_MODE=key`, `false` to `public` |
| `OMNIROUTE_OPENCODE_QUOTA_AUTOUPDATE` | true | Discover OpenCode Go rolling/weekly/monthly subscription usage |
| `OMNIROUTE_OPENCODE_QUOTA_TTL_SECONDS` | 300 | Subscription-usage refresh cadence |
| `OMNIROUTE_PROVIDER_SYNC_AUTOUPDATE` | true | Refresh provider-connection models from each upstream `/models` |
| `OMNIROUTE_PROVIDER_SYNC_TTL_SECONDS` | 14400 | Provider-model sync cadence in seconds (default 4h; sub-hour values work for smoke tests) |
| `OMNIROUTE_PROVIDER_SYNC_TTL_HOURS` | — | Coarse fallback cadence used only when the seconds variable is unset |
| `OMNIROUTE_DATA_DIR`/`DATA_DIR` | ~/.omniroute-rust | Data dir |

Model capabilities (context window, max output, input modalities, reasoning)
come from a runtime catalog snapshot cached at `$DATA_DIR/model-catalog.json`
and refreshed from `models.dev`, since most providers only return model ids.
`GET /v1/model-catalog` reports the cache state, `POST /v1/model-catalog/refresh`
forces a refresh.

Provider connections can refresh `/models` with `POST /v1/provider-connections/{id}/sync-models`.
Manually added models can be removed with `DELETE /v1/provider-connections/{id}/models/{model}`.
The gateway persists non-secret context, output, input-modality, vision/PDF, and
reasoning-level metadata returned by that endpoint and prefers it over inferred
model defaults on the next catalog request. Duplicate synced and registry models
are shown once as synced entries.
The connection's `api_type` controls the outbound wire protocol; set it to
`openai-responses` when the upstream must receive `/v1/responses`.
OpenRouter remains an OpenAI Chat provider; reasoning-capable OpenRouter models
use the `thinkingFormat: openrouter` compatibility mapping instead of switching
the whole provider to Responses.

## License

MIT (same as the original project).
