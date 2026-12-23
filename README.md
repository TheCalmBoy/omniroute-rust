# OmniRoute-Rust

A Rust rewrite of the **gateway core** of [OmniRoute](https://github.com/diegosouzapw/OmniRoute)
(the TypeScript/Next.js original, v3.8.x): one local endpoint that routes
OpenAI- and Anthropic-shaped requests (routed to OpenAI-, Anthropic- and
Gemini-speaking upstreams; there is no Gemini-native inbound route) across
many providers, with
quota-aware fallback, streaming format translation, and an embedded web
dashboard. No Node.js runtime is needed to run it.

It is **not** a port of the whole original product. The original is ~14,400
files including hundreds of web-reverse executors, agent fleets, gamification
and cost accounting; those are out of scope here, and the dashboard
simply has no pages for them instead of faking data. See
[Parity, honestly](#parity-honestly) and [docs/PARITY.md](docs/PARITY.md) for
the item-by-item comparison.

> Docs:
> [PARITY](docs/PARITY.md) · [PAGES](docs/PAGES.md) ·
> [BENCHMARK](docs/BENCHMARK.md) · [free-provider catalog](docs/free-provider-catalog.md) ·
> [upstream quota](docs/upstream-quota.md) · [search & OAuth](docs/search-oauth.md) ·
> [subscription providers](docs/subscription-providers.md) ·
> [provider prefixes](docs/provider-prefixes.md) · [LRC compression](docs/LRC.md)

## Quick start

### Prerequisites

Pick one install path:

- **From source:** a stable Rust toolchain (`rustup` default) and a C
  compiler (`build-essential` / `gcc`) — two dependencies (`ring`, `mimalloc`)
  compile C code. No Node, no OpenSSL (TLS is rustls with bundled roots).
- **Podman/Docker:** just Podman (or Docker) with Compose; the image build
  does the Rust compile for you.
- **Arch Linux:** the prebuilt gateway package (and
  `omniroute-rust-gui` for the desktop shell) from the project's binary
  repo or releases; see [packaging/arch/README.md](packaging/arch/README.md)
  for the end-to-end install path.
- **Windows/macOS:** not shipped. CI compile-checks the gateway on both,
  but there is no installer, signing, or service integration; use WSL2 /
  a container, or build from source at your own risk. The Linux release
  tarball is built on Ubuntu 24.04 and needs glibc ≥ 2.39.

You also need at least one provider credential (an API key from a provider
you have an account with), unless you only use the anonymous OpenCode Zen
free lane described below.

### Build and run

```bash
git clone -b catchup/main https://github.com/TheCalmBoy/omniroute-rust.git
cd omniroute-rust
cargo build --release --locked

export OPENAI_API_KEY=sk-...        # or add keys later in the dashboard
# Inference requires a gateway API key of your own (not the provider key
# above). Generate one; clients send it as a Bearer token. Keep the value:
# you need the same one in the terminal you run `curl` from.
export OMNIROUTE_API_KEY="$(openssl rand -hex 24)"
./target/release/omniroute serve    # http://127.0.0.1:20129
```

`serve` runs in the foreground and holds that terminal; run the `curl`
examples below from a second terminal, with `OMNIROUTE_API_KEY` exported
there to the same value (or background it with `&` and stop
it later with `./target/release/omniroute stop`). `<PROVIDER>_API_KEY`
environment variables (above: `OPENAI_API_KEY`) are read at boot, so set a
real key before starting — or add the connection in the dashboard instead.
State lives in `~/.omniroute-rust` by default.

Run `./target/release/omniroute doctor` as a post-install checkup
(config, credentials, exposed files) before relying on it. The desktop
shell reads `OMNIROUTE_BINARY` (gateway binary override) and
`OMNIROUTE_PORT`/`PORT`; see [src-tauri/README.md](src-tauri/README.md).

Then open <http://127.0.0.1:20129/dashboard>. **The first-login dashboard
password is `CHANGEME`** (inherited from the original); change it immediately,
or set `OMNIROUTE_ADMIN_PASSWORD` before first start. See
[Security defaults](#security-defaults--read-before-exposing-it).

Make a request (OpenAI-shaped):

```bash
curl http://127.0.0.1:20129/v1/chat/completions \
  -H "authorization: Bearer $OMNIROUTE_API_KEY" \
  -H 'content-type: application/json' \
  -d '{"model":"openai/gpt-4o","messages":[{"role":"user","content":"hi"}]}'
```

Anthropic-shaped clients use `/v1/messages` with e.g.
`"model":"anthropic/claude-sonnet-4-5"`. Model strings accept
`provider/model`, bare aliases (`gpt-4o`, `claude-sonnet-4-5`), combo names,
and a `[1m]` suffix for 1M-context variants. `GET /v1/models` lists what is
actually routable with the providers you have connected.

### Podman

```bash
podman compose up -d --build        # dashboard on http://127.0.0.1:20129
curl -fsS http://127.0.0.1:20129/healthz
podman compose logs -f
podman compose down                 # data volume is kept
```

State lives in the `omniroute-data` volume (`/data` in the container); the
port is published on `127.0.0.1` only. Without Compose:
`podman build -t omniroute-rust .` then
`podman run -d --name omniroute -p 127.0.0.1:20129:20129 -v omniroute-data:/data omniroute-rust`.
Provider keys can be passed as environment variables or entered in the
dashboard (stored in the volume).

## Security defaults — read before exposing it

This is a personal, single-operator gateway. Its defaults assume it runs on
your own machine, reachable only by you:

- **Binds `127.0.0.1:20129` by default.** Changing `HOST`/`--host` to
  `0.0.0.0` exposes it to your network; do that only behind the protections
  below.
- **Inference requires an API key.** With neither `OMNIROUTE_API_KEY` nor a
  dashboard-issued API key, inference (including `/v1/models` and the free
  lane) is refused with a clear error; the loopback dashboard/login still
  works so you can create the first key on the API keys page. Placeholder
  master keys (`sk-...`, `xxx`, repeated characters, under 16 chars) are
  treated as unset with a loud warning. Send the key as
  `Authorization: Bearer <key>` or Anthropic-native `x-api-key: <key>`
  (inference only — `x-api-key` never grants management access; if both
  headers are sent, the Bearer decides). An operator dashboard session can
  still call inference (the Playground).
- **Per-key provider access:** a dashboard API key can carry an
  `allowedProviders` list (API keys page / `POST|PATCH /v1/api-keys`).
  Empty means every provider; a non-empty list is deny-by-default —
  explicit `provider/model` calls, combo/auto fallback, search and
  passthrough surfaces, and `/v1/models` all stay inside the list
  (403 `provider_not_allowed` otherwise). It is independent of the
  model allow list; with both set, both must admit.
- **Dashboard password starts as `CHANGEME`** until changed (a banner nags
  until then), and the default only logs in from loopback — remote
  default-password login is refused. Real passwords persist as
  PBKDF2-HMAC-SHA256 (600k iterations; legacy records upgrade on login).
  Management endpoints require a dashboard session, an `admin`-role API
  key, or the static master key.
- **DNS-rebinding / CSRF guard:** every request must carry an
  allowlisted `Host` (loopback — 127.0.0.0/8, `::1`, or the
  IPv4-mapped spelling — the bind host, an explicitly
  CORS-allowlisted origin's host, `OMNIROUTE_ALLOWED_HOSTS`, or a
  private/link-local IP literal on a non-loopback bind).
  Cross-origin state-changing requests are refused unless the
  origin is explicitly allowlisted, or it is a loopback dev origin
  carrying an explicit API credential (never the session cookie
  alone). A mutation attested `Sec-Fetch-Site: cross-site` without
  an `Origin` is refused too.
- **Provider base URLs are public-only by default.** Internal/loopback/LAN
  endpoints need the per-connection *Allow internal address* opt-in (operator
  session or master key only; admin API keys cannot arm one, modify or
  delete an already-opted-in internal connection, and the opt-in
  never spreads to sibling accounts or legacy records). At dial time a
  public hostname resolving to an internal address is refused (DNS
  rebinding), so a public DDNS name pointing at your LAN will not work even
  with the opt-in — use the LAN IP or an internal hostname.
- **No TLS termination.** The gateway speaks plain HTTP. For anything beyond
  loopback, put it behind a TLS-terminating reverse proxy (Caddy, nginx,
  Tailscale, …) and keep the gateway itself on loopback. Session cookies and
  API keys otherwise cross the network in clear text.
- **CORS is restrictive by default:** same-origin always works;
  loopback dev origins (e.g. `http://localhost:5173`) may read and
  may call with an explicit API key, but may not ride the dashboard
  session cookie — allow-list a dev origin explicitly if it must.
  Other browser origins must be allow-listed
  (`OMNIROUTE_CORS_ALLOWED_ORIGINS` or dashboard settings). There
  is no allow-any mode, and preflight never grants more than the
  actual request would be allowed to do.
- Provider credentials are stored in the data dir (`~/.omniroute-rust` by
  default). Keep that directory private (on Unix, mode `0600` on files
  holding keys; on Windows use a user-only ACL — Unix modes do not apply
  there — especially if you put proxy credentials in
  `omniroute.toml`/`.env`).
- **Platforms:** Linux (Arch package / container / systemd user unit) is
  the supported deployment. Native Windows/macOS builds are not packaged
  or signed; a source build may run, `omniroute stop` uses the
  token-authenticated loopback endpoint from the pidfile and refuses to
  signal a pid it cannot verify, and the data-dir lock is `flock` on Unix
  / exclusive share-mode open on Windows.
- **Subscription adapters (Codex/Antigravity)** impersonate vendor clients
  and use personal subscriptions as API capacity, which is likely contrary
  to OpenAI's/Google's terms and may lead to account restrictions. They are
  off unless you configure your own authorized OAuth client credentials via
  the environment; none are bundled. See
  [docs/subscription-providers.md](docs/subscription-providers.md).

## Parity, honestly

Implemented (gateway core):

- OpenAI-compatible `/v1/chat/completions`, `/v1/completions`,
  `/v1/responses`, `/v1/models`, embeddings/rerank/moderations; Anthropic
  `/v1/messages` (+ `count_tokens`, a local estimate); image/audio/video/
  music/OCR/files/batches as single-provider passthrough; `/v1/search`.
  Anthropic message batches (`requests[]`) forward to `/messages/batches`;
  Gemini embeddings map to `embedContent`/`batchEmbedContents`.
  Streaming SSE with stateful OpenAI↔Claude↔Gemini chunk translation;
  stream usage chunks are opt-in (`stream_options.include_usage`, spec
  default off), and a stream that ends without a finish reason is
  reported as truncated, not as a clean completion.
- Combo routing with fallback, circuit breakers, rate-limit queueing,
  quota tracking (local counters, learned limits, shared pools, and
  upstream quota probes where the provider exposes them). Served
  responses name the serving provider and whether it was a fallback
  (`routing_info` body field / `x-omniroute-*` headers; log rows carry
  `is_fallback`) — see [docs/routing-info.md](docs/routing-info.md).
- Dashboard, API-key and provider-connection management, usage/logs/audit,
  backup/restore, import of an original OmniRoute backup/SQLite database.
- Read-only MCP server, token compression, free-provider catalog with
  one-click onboarding.

Not implemented (deliberate gaps; the dashboard has no pages for these):

- Web-reverse / cookie / IDE-keychain executors (chatgpt-web, grok-web,
  cursor, …) — the gateway executes API-key, compatible-endpoint, local and
  the two subscription-OAuth lanes only. OAuth sign-in
  (authorization-code + PKCE, loopback callback) is built in for
  connections carrying OAuth metadata; generic OAuth connections can
  also refresh from a stored refresh token you supply.
- A2A, agent fleets/cloud agents, gamification, webhooks delivery,
  semantic cache, cost-accounting pages, eval/search analytics.
- Several original combo strategies (`fusion`, `pipeline`, `quota-share`,
  `context-relay`, …) — see below. The original CLI has ~88 subcommands;
  this one has 9 (the core ones).
- Compression engines `lite`/`aggressive`/`ultra` were removed after
  measuring poor fidelity; the names still parse and map to the nearest
  surviving preset so old configs don't break.

Full matrix: [docs/PARITY.md](docs/PARITY.md); page-by-page audit:
[docs/PAGES.md](docs/PAGES.md).

## Providers and routing

**171 providers are statically registered**: 122 bulk-extracted plain-HTTP
API-key entries (OpenAI/OpenAI-Responses/Claude/Gemini wire formats) plus
hand-written entries, the `ollama`/`lmstudio` local lanes and 14
operator-supplied providers (12 local gateways such as `9router`,
`vllm`, `llama-cpp`, plus `snowflake` and `databricks` — base URL
required upfront, no guessed target; normal providers that serve once
you add a connection pointing at your server), the
`codex`/`antigravity` subscription OAuth executors, and 7 search providers
(`tavily`, `exa`, `brave`, `serper`, `firecrawl`, `jina`, `tinyfish`).
Dynamic `openai-compatible-*` / `anthropic-compatible-*` families cover
arbitrary compatible endpoints. A registered provider does nothing until you
give it a credential; the dashboard's 364-entry catalog is a directory of
what *could* be connected, not 364 working integrations. Every
registered provider id appears in it under its canonical id
(`canonicalId` names the registry id for alias rows). Providers with no
seeded models are labelled as such (`seedClassification: "probeable-hint"`,
or `"operator-supplied"` for local gateways, in `/v1/provider-catalog` and
`/v1/providers`): add a key and probe/sync discovers the real roster —
seed lists are never padded with discontinued or guessed models.

**Combos** chain providers/models (steps may also be other combos or
`auto/*` virtual combos — exactly two, `auto/best` and `auto/free`;
legacy suffix ids migrate to them — depth- and cycle-checked) under one
of **10 canonical strategies**: `priority`, `round-robin`, `weighted`,
`random`, `least-used`, `p2c`, `cost-optimized`, `context-optimized`,
`lkgp`, `smart`. `smart` is cache-aware account selection
(session/prefix cache affinity, soft-capped so one account cannot take
100%, + quota headroom + load + latency, hard filters first). Legacy
names that promised distinct semantics (`cache-optimized`,
`quota-share`, `quota-weighted`, `reset-aware`, `decision`,
`fill-first`, `auto`, …) collapsed onto what they actually did
(`smart` or `priority`): saved combos keep routing through that
migration and keep their stored spelling, new writes must use the
canonical name, and an unknown strategy is an explicit error, never
silent `priority`. Rate limiting defaults to 60 RPM / 200 ms min interval / 6
concurrent per connection (API-key providers; local lanes exempt) and
**queues** requests up to `RATE_LIMIT_MAX_WAIT_MS` instead of failing fast.
A bare model name is only ever served by that model (a combo declaring it
cannot substitute a sibling; name the combo for its full chain), and
`GET /v1/combos` lists managed and config combos alike. Connection tests
never probe a guessed model: providers with no known model are asked for
their models listing first, and an inconclusive test says "not proven"
instead of reporting a healthy key as broken. A spend-capped key refuses
unpriced models rather than treating unknown price as free; free-named
and local models carry explicit zero pricing in the bundled snapshot, so
they work offline, and the refusal names the fix (refresh the catalog or
remove the limit).

**Free-provider catalog:** an embedded baseline (123 providers / 782 models
at last generation, of which 95 providers / 460 models are active and the
rest are discontinued rows kept for provenance) merged with an opt-in sync
overlay and your local
overrides. It is a hint, not a promise: onboarding discovers models with
*your* key and probes them before trusting catalog claims, and free-tier
terms change without notice. See
[docs/free-provider-catalog.md](docs/free-provider-catalog.md).

**Search:** normalized `POST /v1/search` with `search/auto` failover across
the configured search providers. **OAuth:** Codex/Antigravity use built-in
endpoints with operator-supplied client credentials; any other connection
can carry a refresh token + token-endpoint metadata and is auto-refreshed.
See [docs/search-oauth.md](docs/search-oauth.md).

**OpenCode Zen free lane (built-in, opt-in):** the `opencode`/`opencode-zen`
providers can route with the literal `public` credential, so the anonymous
free tier needs no registration — but this is a provider you never added, so
the gateway does not contact opencode.ai at boot, for discovery, for a test
message, or for `auto/free` routing until you opt in (dashboard settings
`free_lane.enabled`, or `OMNIROUTE_OPENCODE_FREE_ENABLED=true`). Installs
that already used the lane before opt-in existed stay enabled
(grandfathered); everyone else starts off. Paid models on an OpenCode
connection you added yourself are unaffected. The roster is discovered from the live directory and
intersected with a zero-cost verdict; budgets are learned from real `429`
answers, counted per credential and per egress IP, with optional proxy-pool
egress. This lane depends entirely on an undocumented upstream behaviour
and can break or be withdrawn at any time; `GET /v1/opencode-free` reports
the roster, provenance and learned denials. `auto/free` resolves to the
discovered free roster only.

**Compression** (opt-in): modes `off | standard | rtk | lrc[:profile]`,
selectable per request (`x-omniroute-compression` header), in config, or as
a stacked pipeline (`rtk+lrc:balanced+standard`, max 8 stages). It trades
tokens for fidelity — measure on your own traffic before enabling globally.
See [docs/PARITY.md §6](docs/PARITY.md) and [docs/LRC.md](docs/LRC.md).

## Dashboard and desktop

The dashboard is an embedded single-page app at `/dashboard` (Preact, no
build step, installable as a PWA). Its sidebar is a reduced gateway-focused
navigation — **24 entries (23 visible; Radar is registered but hidden as
not-yet-implemented, and 3 entries are external links)** — over **38
registered pages**, all of them data-backed or functional; there are no
stub pages. Upstream modules that were not ported (agent fleets,
gamification, webhooks, plugin runtime, …) simply have no page, and their
routes answer not-found instead of showing mock data. See
[docs/PAGES.md](docs/PAGES.md) for the page-by-page audit.

Two locale packs are served: **English (`en`) and Simplified Chinese
(`zh-CN`)**, with browser-language detection and English fallback. The
other 64 packs inherited from the original were never served and were
deleted in 2026-12. Measured against `en` (13,309 keys), zh-CN
(13,293 keys) is missing 16 keys, which render in English; 469 values
are byte-identical to English (many legitimately: names and numbers),
and the pack carries no untranslated marker, so no larger
untranslated count is claimed. There is no RTL layout.

The desktop shell is **Tauri** (`src-tauri/`, OS webview — WebKitGTK on
Linux): window + tray + gateway supervisor + autostart; it reuses an
already-running gateway instead of killing it. The legacy Electron shell
was deleted in 2026-12. See [src-tauri/README.md](src-tauri/README.md).

## MCP and CLI

**MCP (read-only):** `POST /mcp` (streamable-HTTP style JSON-RPC) and
`omniroute mcp` over stdio share one handler with six tools —
`list_models`, `list_combos`, `usage_summary`, `health`,
`selection_stats`, `quota_learned`. No credential material in any output;
every `tools/call` is audit-logged. HTTP access is management-gated
(dashboard session, `admin` API key, or master key); an ordinary inference
key is not enough.

**CLI (9 subcommands):**

```bash
omniroute serve [--port N] [--host ADDR] [--no-open]  # default subcommand
omniroute status | stop | models | providers | combos
omniroute mcp                 # read-only MCP over stdio
omniroute doctor [--host ADDR]  # config/credentials checkup
omniroute reset-password [--password X | --password-stdin]
# Global flags: --output json|table, --api-key, --base-url
# (--base-url: status/models/providers only; a flag a command does not
# consume is refused with exit 2 instead of silently ignored)
```

`status`/`models`/`providers` find the running gateway by `--base-url`
(when given), else `--port`, then the pidfile's recorded port, then
`PORT`, then 20129. `status` reports the gateway build
(`gatewayBuild`, including `.pkgrelN` on packaged builds) so
GUI/gateway skew is visible without pacman. `providers` needs
management auth: set `OMNIROUTE_API_KEY` to the master key (or pass an
admin key); a dashboard login session cannot be used from the CLI.
`doctor` exits non-zero on real problems — including a non-loopback bind
still on the default `CHANGEME` password, group/world-readable secret
files, an invalid `PORT`, and stored credentials for unknown providers
or with empty keys. It judges the running gateway's recorded bind host
(from its pidfile) when one is running, else config/env; pass
`doctor --host <addr>` to judge a specific `serve --host` bind.
`serve --host localhost` binds both `127.0.0.1` and `::1`.

## Configuration

Data dir defaults to `~/.omniroute-rust` (`OMNIROUTE_DATA_DIR`/`DATA_DIR`
override). Environment layering is first-wins per key, in this order:
**process environment → `$DATA_DIR/.env` → `~/.omniroute-rust/.env` →
`cwd/.env`**. A variable exported in your shell (or set by systemd)
therefore beats every `.env` file. Two variables are process-env only and
are ignored in `.env` files: `OMNIROUTE_ADMIN_PASSWORD` and
`OMNIROUTE_HISTORY_RETENTION_DAYS`.
Provider credentials live in `$DATA_DIR/provider-credentials.json`
(original-compatible schema) or `<PROVIDER>_API_KEY` environment variables;
`$DATA_DIR/omniroute.toml` holds server settings, provider tuning and
combos (full example: [examples/omniroute.toml](examples/omniroute.toml)).

```toml
[server]
port = 20129

[[combos]]
name = "coding"
strategy = "priority"
providers = ["anthropic/claude-sonnet-4-5", "openai/gpt-4o", "groq=2"]
```

## Logs, health, retention

One correlation id per request: an inbound `x-request-id` in a
conservative shape is honoured, otherwise the gateway mints
`req_<uuid>`. The same value appears in the `x-request-id` response
header, error bodies (`error.request_id`), the access log line, the
request-history row and audit rows, so a client report can be joined
to gateway records. Access lines log at `info` (method, path, status,
latency; dashboard/health polling GETs stay at `debug`). Process logs
go to stderr (plain text when piped, ANSI only on a terminal);
retention/rotation of that stream is journald's or your container
runtime's job. There is no `/metrics` endpoint by design: alert on
`/readyz` and journal greps, and read counters from the
management-gated `/v1/stats` (boot-scoped, labelled as such).

Health: `/healthz` and `/livez` are liveness (process up, identity
headers); `/readyz`, `/api/health` and `/api/health/ping` share one
readiness verdict (history writer, data-dir writability, auth/key
store load errors) and return 503 when not ready. Health responses
are `Cache-Control: no-store`.

Retention: the settings log-retention knob (1-365 days) governs
request history; audit rows keep at least 30 days and follow the knob
when it is longer. `OMNIROUTE_HISTORY_RETENTION_DAYS` overrides the
history window (clamped to 3650). Rows imported from a TypeScript
backup are exempt from pruning so a restore cannot vanish at the
next boot; delete them explicitly if you do not want them kept.
`history.db` also has a size backstop independent of the time window
(default 4 GiB, `OMNIROUTE_HISTORY_MAX_MB` to change, `0` for
unlimited): oldest native rows are pruned when it is exceeded,
imported and audit rows never are, and current size vs cap is
reported in the history writer stats.
Audit writes are synchronous with a JSONL fallback, but a failed
audit write does not block the action (fail-open; this is a personal
gateway, not a compliance trail). Legacy `history-jsonl-backup/` /
`audit-jsonl-backup/` directories from the JSONL migration are kept
until you delete them.

## Benchmarks and memory — with the conditions attached

The numbers below are **historical**: measured 2026-10-29 on omniroute-rust
**v1.1.7** (commit `f9502e0`) against the original npm v3.8.50, and **not
re-run for the current release**. Both gateways were booted fresh with an
empty data dir on one WSL2 machine (22 logical CPUs / 16 GB), pointed at the
same instant mock upstream, with rate limits raised identically
(100,000 RPM / 0 ms / 128 concurrent). Full methodology:
[docs/BENCHMARK.md](docs/BENCHMARK.md).

| Metric (64 concurrent unless noted) | omniroute-rust v1.1.7 | Original v3.8.50 |
|---|---|---|
| Idle memory (process-tree RSS, fresh empty data dir) | 14 MB | 794 MB |
| Peak memory (SSE, mid-load sample) | 33 MB | 1.22 GB |
| `/healthz` throughput | 50,293 rps | 1,397 rps |
| JSON proxy throughput | 14,293 rps | 64 rps |
| SSE streaming throughput | 1,280 rps | 64 rps |

Read the chat rows with care: **the original's chat path was capped at a
flat 64 rps by its own in-memory limiter** (384 requests per 6 s at both 16
and 64 concurrency) even after its configured limits were raised, so those
rows compare this gateway against a limiter ceiling, not against the
original's engine throughput. The `/healthz` row (no upstream, no limiter)
is the cleaner engine comparison. Zero errors on both sides in every
scenario.

Memory conditions matter just as much: 14 MB idle is a **fresh boot with no
providers, catalogs, history or connections loaded**, sampled as process-tree
RSS. A real deployment — model catalog cached, provider connections, usage
history, dashboard in use — sits higher, and grows with data. Current
measured figures (2026-12-20, release build): ~70 MB warm, ~116 MB peak
under load, ~97 MB settled after load. The embedded Material Symbols icon
font is subset to the 381 ligatures the dashboard uses (3.98 MB → 45.6 KB,
binary ~3.97 MB smaller, RSS ~5–8 MB lower after dashboard use). The
gateway's own idle budget is ≤150 MB; check your instance's actual RSS
via `GET /v1/stats` rather than trusting the table.

Reproducing the *shape* of the measurement (not the historical numbers)
needs a bench-only gateway instance — never the live port or data dir —
with a mock provider seeded, background auto-updaters off, and the load
generator authenticated. The full recipe is in
[docs/BENCHMARK.md §5](docs/BENCHMARK.md#5-how-to-reproduce); the load
generator is closed-loop (fixed workers, bodies drained and validated,
rps over actual elapsed time, warmup excluded).

## Environment variables

Same names/defaults as the original where a counterpart exists. Only
variables the code actually reads are listed.

| Variable | Default | Meaning |
|---|---|---|
| `PORT` | 20129 | Main port (`--port` > `PORT` > `[server] port` in toml > 20129) |
| `HOST` | 127.0.0.1 | Bind address (`--host` > `HOST` > `[server] host`) |
| `OMNIROUTE_MAX_BODY_BYTES` | 33554432 (32 MiB) | Request body cap for the whole router (`[server] max_body_bytes` in toml is the fallback) |
| `OMNIROUTE_ADMIN_PASSWORD` | unset | Pins the dashboard admin password on every boot (otherwise first-install default `CHANGEME` until changed; the default only logs in from loopback) |
| `OMNIROUTE_ALLOWED_HOSTS` | unset | Extra `Host` header names accepted by the DNS-rebinding guard (comma-separated, `*.example.com` for subdomains). Loopback/private IPs, the bind host, and CORS-origin hosts always pass; the guard applies to Bearer-authenticated requests too |
| `OMNIROUTE_TRUSTED_PROXIES` | unset | Reverse-proxy peer IPs/CIDRs whose `X-Forwarded-*` headers may be trusted (comma-separated). Loopback peers are always trusted; any other peer's forwarded headers are ignored unless listed here |
| `OMNIROUTE_BACKUP_KEEP` | 10 | Backup snapshots kept under `/v1/backup` (0 disables pruning) |
| `RUST_LOG` / `OMNIROUTE_LOG` | info | Log filter (tracing env-filter syntax) for `serve`; `RUST_LOG` wins, `OMNIROUTE_LOG` also reads from the `.env` layers. Prefer `info,omniroute_rust=debug` over bare `debug`, which also enables dependency internals that may log upstream request detail |
| `OMNIROUTE_API_KEY` | unset | Static master gateway key clients send as `Authorization: Bearer <key>` on /v1/* (inference always requires this or a dashboard-issued key; placeholders under 16 chars count as unset) |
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
| `OMNIROUTE_MIN_TIME_BETWEEN_REQUESTS_MS` | 200 | Rate limit min interval |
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
| `OMNIROUTE_MODEL_CATALOG_AUTOUPDATE` | false | Background refresh of the model-capability catalog (opt-in: unsigned third-party metadata) |
| `OMNIROUTE_EXTRA_CA_CERT` | unset | PEM bundle of extra root CA(s) for providers behind a private CA (added to the bundled roots on dispatch clients) |
| `OMNIROUTE_MODEL_CATALOG_TTL_HOURS` | 24 | Refresh the catalog when older than this |
| `OMNIROUTE_MODEL_CATALOG_URL` | https://models.dev/api.json | Upstream capability catalog |
| `OMNIROUTE_FREE_CATALOG_SYNC_URL` | mnfst `data.json` on GitHub raw | Free-catalog sync source override (self-hosted mirror); setting it alone never enables sync — the persisted dashboard opt-in does |
| `OMNIROUTE_ARTIFICIAL_ANALYSIS_API_KEY` | unset | Opt-in Artificial Analysis quality term for the `decision` strategy (operator's own key; unset = off, see `docs/aa-quality.md`). Aliases, in precedence order after this name: `ARTIFICIAL_ANALYSIS_API_KEY`, then `OMNIROUTE_AA_API_KEY` |
| `OMNIROUTE_ARTIFICIAL_ANALYSIS_AUTOUPDATE` | true | Daily background revalidation of the Artificial Analysis snapshot (max 5 requests/day). Alias: `OMNIROUTE_AA_QUALITY_AUTOUPDATE` |
| `OMNIROUTE_OPENCODE_FREE_ENABLED` | unset | Built-in free-lane opt-in pin: `true` enables egress to opencode.ai, `false` disables it; unset leaves the choice to the dashboard setting (`free_lane.enabled`), then grandfathered prior use, else off |
| `OMNIROUTE_OPENCODE_FREE_AUTOUPDATE` | true | Discover the anonymous OpenCode Zen free roster from the live directory (only while the lane is opted in) |
| `OMNIROUTE_OPENCODE_FREE_TTL_SECONDS` | 43200 | Live-directory refresh cadence (12h) |
| `OMNIROUTE_OPENCODE_FREE_URL` | https://opencode.ai/zen | Zen base used by free-lane discovery and free-lane chat (a connection's own base URL still wins) |
| `OMNIROUTE_OPENCODE_FREE_CREDENTIAL_MODE` | auto | Free-lane credential mode: `auto` rotates the managed account keys and falls back to `public`, `key` also uses the env/config key, `public` forces the anonymous credential |
| `OMNIROUTE_OPENCODE_FREE_DAILY_LIMIT_PER_ACCOUNT` | 200 | Local UTC-day request ceiling per managed account — a self-imposed local cap, not an upstream quota (OpenCode publishes none); tightened per window by the learned ceiling |
| `OMNIROUTE_OPENCODE_FREE_DAILY_LIMIT_PUBLIC` | 200 | Local UTC-day request ceiling of the anonymous `public` credential (local cap, not an upstream quota) |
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
| `OMNIROUTE_CORS_ALLOWED_ORIGINS` | unset | Browser origins explicitly allowed cross-origin (reads and state-changing requests, including on the session cookie), comma-separated `scheme://host[:port]`; loopback dev origins may read and use an explicit API key without listing, but need listing to ride the session cookie; no allow-any. Alias: `ALLOWED_ORIGINS` |
| `OMNIROUTE_HISTORY_RETENTION_DAYS` | 30 | Request-history retention window in days (process environment only; clamped 1-3650) |
| `OMNIROUTE_HISTORY_MAX_MB` | 4096 | Size backstop for `history.db` in MiB (0 = unlimited; imported history is exempt from size pruning) |
| `OPENCODE_GO_API_KEY` | unset | Fallback OpenCode Go credential for subscription-usage discovery when no managed connection exists |
| `CODEX_CLIENT_VERSION` / `ANTIGRAVITY_CLIENT_VERSION` / `ANTIGRAVITY_CLI_VERSION` | bundled | Client-version strings sent by the subscription adapters: Codex, Antigravity IDE profile, and Antigravity CLI profile respectively (the two Antigravity vars are distinct; each profile reads only its own) |
| `OMNIROUTE_SHUTDOWN_GRACE_SECONDS` | 10 | Grace period for in-flight requests on shutdown (0–60) |
| `CODEX_OAUTH_CLIENT_ID` | unset | Operator-supplied OAuth client for the Codex subscription adapter (required only if that adapter is enabled; none bundled) |
| `ANTIGRAVITY_OAUTH_CLIENT_ID` / `ANTIGRAVITY_OAUTH_CLIENT_SECRET` | unset | Operator-supplied OAuth client for the Antigravity subscription adapter (required only if enabled; none bundled) |
| `OMNIROUTE_DATA_DIR`/`DATA_DIR` | ~/.omniroute-rust | Data dir |

Model capabilities (context window, max output, input modalities, reasoning)
come from a runtime catalog snapshot cached at `$DATA_DIR/model-catalog.json`
and refreshed from `models.dev`, since most providers only return model ids.
`GET /v1/model-catalog` reports the cache state; `POST /v1/model-catalog/refresh`
forces a refresh.

## Development

```bash
cargo test                    # unit + integration/probe suites (mock upstream, no real keys)
cargo clippy --all-targets    # exits 0; pre-existing warnings remain (not -D warnings clean)
```

CI (`.github/workflows/ci.yml`) runs `cargo test --locked` on
every push and pull request; that run is the authoritative result.
Test count is not coverage evidence: there is currently no coverage,
fuzz, or mutation gate, and many dashboard tests assert on source
strings rather than rendered behaviour — treat a green suite as
regression evidence for what it exercises, not proof of the rest.
User-facing changes are recorded in [CHANGELOG.md](CHANGELOG.md).

## SBOM and build provenance

Each release ships a CycloneDX SBOM per binary
(`omniroute-rust-<version>.cdx.json`,
`omniroute-gui-<version>.cdx.json`), generated deterministically
from the committed `Cargo.lock` files by
`tools/generate_sbom.py` (Python standard library only) and
installed by the Arch packages under
`/usr/share/doc/<package>/`. Honest scope: a lockfile records the
full resolved dependency set, including dev-dependencies and
packages for other platforms, so the SBOM is a superset of what is
linked into the binary; and a lockfile carries no license data, so
the SBOM invents none — see `THIRD-PARTY-NOTICES.md` for licenses.
The gateway SBOM also carries the vendored dashboard JS
(preact/hooks/htm, hash-verified from the vendor `SHA256SUMS`) and
the embedded Material Symbols subset font as a hash-pinned
component (its upstream version is not recorded, so none is
invented). System libraries — the full `depends=()` list from
each Arch recipe, derived from the recipe at generation time —
and native code inside crates (SQLite, ring, mimalloc) are
disclosed in the SBOM's scope properties, not listed as
components with invented versions. CI checks SBOM *content*
(root, vendored JS, font, system-lib scope), not mere existence,
on every PR and again at publish. The root `pkg:cargo/...` purl is an identity only: the
root package is not published on crates.io. `cargo-deny`/`cargo-vet`
are deliberately not part of this yet (SBOM + SHA-pinned actions
first).

CI also creates GitHub artifact attestations for the built Arch
packages, the Linux tarball, the SBOMs, the `.sha256` checksum
files, and the `PKGBUILD`/`.SRCINFO`/`.install` assets (build
provenance, plus an SBOM attestation binding each package to its
SBOM). Verify a downloaded asset with the GitHub CLI, naming the
signer workflow and source ref — repo-only verification accepts
any workflow in the repo at any ref:

```bash
gh attestation verify omniroute-rust-bin-<version>-<pkgrel>-x86_64.pkg.tar.zst \
  --repo TheCalmBoy/omniroute-rust \
  --signer-workflow TheCalmBoy/omniroute-rust/.github/workflows/ci.yml \
  --source-ref refs/tags/v<version> \
  --deny-self-hosted-runners
# SBOM predicate for the same package (default is SLSA provenance):
gh attestation verify omniroute-rust-bin-<version>-<pkgrel>-x86_64.pkg.tar.zst \
  --repo TheCalmBoy/omniroute-rust \
  --signer-workflow TheCalmBoy/omniroute-rust/.github/workflows/ci.yml \
  --source-ref refs/tags/v<version> \
  --predicate-type https://cyclonedx.org/bom \
  --deny-self-hosted-runners
```

Attestations prove the asset was built by this repository's
workflow from the attested commit; they are not a signature by a
personal key, and the Arch binary repo's package signing is a
separate mechanism (see `packaging/arch/README.md`).

Plainly: packages rebuilt in the separate Arch binary repo are
**not** attested by this workflow — attestations cover only the
CI-built assets attached to the GitHub release. Before uploading,
the publish gate proves the exact-pin pair actually installs
(`tools/prove_package_pair_install.sh`: `pacman -U` of both
packages in an Arch container with no `-dd`, plus mismatched,
single-move and removal negatives and a pair downgrade), verifies
both SBOM contents and every checksum, and verifies every
asset's provenance and each package's SBOM predicate against
this workflow, tag and commit. That publish gate is separate
from the merge gate (tests/supply chain on every PR, including
fixture tests for the pair/SBOM gates).

## License

MIT (same as the original project).
