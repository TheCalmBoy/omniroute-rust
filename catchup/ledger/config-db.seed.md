# Config & DB feature-parity ledger seed

Compares upstream configuration surface (442 env vars, 268 SQL migrations) and background-job
registry against the fork (44 env vars, JSON-only storage, no DB, no cron registry).
Upstream evidence: `catchup/codemap/raw-upstream.json` (`env_vars`, `db_migrations`) +
`src/lib/jobRegistry/*`, `src/lib/jobs/*`, `src/lib/credentialHealth/scheduler.ts`.

## Env vars

- **Upstream:** 442. **Fork:** 44 (`OMNIROUTE_*`, `OPENCODE_*`, `OPENCODE_GO_API_KEY`, `DATA_DIR`, `HOME`, `CARGO_PKG_VERSION`).
- 435 upstream env vars are not textually present in the fork's `src/`. Categories (representative names the fork likely lacks):

| category | missing (n) | representative upstream env vars | fork_status | conf |
|---|---|---|---|---|
| auth/credentials | 52 | `API_KEY_SECRET`, `BIFROST_API_KEY`, `CONDUCTOR_HUB_TOKEN`, `AGY_TOKEN_FILE`, `ALLOW_API_KEY_REVEAL`, `CLI_TOKEN` | missing | med |
| network/host | 52 | `API_HOST`, `API_PORT`, `BASE_URL`, `ANTHROPIC_API_URL`, `BIFROST_BASE_URL`, `CLOUD_URL` | missing (fork uses `--port`/`--host`/config) | med |
| proxy/egress | 40 | `AGENTBRIDGE_UPSTREAM_CA_CERT`, `CLIPROXYAPI_HOST/PORT/MANAGEMENT_KEY`, `EMBED_WS_PROXY_HOST`, `FREE_PROXY_1PROXY_API_URL` | partial (fork has OpenCode free-lane egress pool only) | med |
| observability | 32 | `APP_LOG_LEVEL/FORMAT/TO_FILE/MAX_FILES/RETENTION_DAYS`, `OTEL_*` | missing (fork uses `OMNIROUTE_LOG` + tracing-subscriber only) | med |
| feature-flags | 30 | `BIFROST_ENABLED`, `BIFROST_STREAMING_ENABLED`, `INPUT_SANITIZER_ENABLED`, `MITM_DISABLE_TLS_VERIFY`, `MODELS_DEV_SYNC_ENABLED`, `ARENA_ELO_SYNC_ENABLED` | missing | med |
| rate-limit/quota | 14 | `DEFAULT_RATE_LIMIT_PER_DAY`, `OMNIROUTE_WARMUP_CONCURRENCY`, `OMNI_MAX_CONCURRENT_CONNECTIONS`, `PROVIDER_LIMITS_SYNC_INTERVAL_MINUTES` | partial (fork has `OMNIROUTE_CONCURRENT_REQUESTS`, `OMNIROUTE_REQUESTS_PER_MINUTE`) | med |
| database | 13 | `OMNIROUTE_REDIS_HOST/IMAGE/BIND_HOST`, `OMNIROUTE_DB_HEALTHCHECK_INTERVAL_MS`, `DISABLE_SQLITE_AUTO_BACKUP` | missing (fork is JSON-only, no Redis/SQLite) | high |
| agentic/mcp | 13 | `OMNIROUTE_A2A_HISTORY_RETENTION_DAYS`, `OMNIROUTE_MCP_ENFORCE_SCOPES`, `OMNIROUTE_PLUGINS_DIR`, `SKILLS_ALLOWED_SANDBOX_IMAGES`, `SKILLS_MAX_FILE_BYTES` | missing | med |
| background-jobs | 12 | `OMNIROUTE_BACKUP_SCHEDULE_JOB_INTERVAL_MS`, `OMNIROUTE_BUDGET_RESET_JOB_INTERVAL_MS`, `ARENA_ELO_SYNC_INTERVAL`, `MODEL_SYNC_INTERVAL_HOURS` | partial (fork has 6 in-process background loops, no configurable job intervals) | med |
| session/web-auth | 4 | `AUTH_COOKIE_SECURE`, `PASSKEY_MODE_OVERRIDE`, `OMNIROUTE_SESSION_AFFINITY_STORE`, `OMNIROUTE_VNC_MAX_SESSIONS` | missing (fork auth = salted SHA-256 password only) | high |
| provider-specific | 4 | `AWS_REGION`, `AWS_DEFAULT_REGION`, `OPENROUTER_PROVIDER_STATS_TTL_MS`, `BG_REFRESH_GOOGLE_DELAY_MS` | missing | med |
| other/config | 169 | `CHATGPT_WEB_CODEX_*`, `CLAUDE_CODE_REDIRECT_URI`, `BIFROST_TIMEOUT_MS`, `CLI_5DIVE_STATE_DIR`, `CLIENT_RETRY_AFTER_MAX_SECONDS` | missing | low |

## DB migrations

- **Upstream:** 268 SQL migrations (`src/lib/db/migrations/`). **Fork: no database at all** —
  JSON stores only (`provider-connections.json`, `api-keys.json`, `combos.json`, `quotas.json`,
  `model-catalog.json`, `opencode-free*.json`, `dashboard-auth.json`, `provider-credentials.json`)
  + `omniroute.toml`. No rusqlite/sqlx/diesel/sea-orm/sled/redb/`CREATE TABLE` in `src/`.
- The fork therefore lacks the entire relational schema. The ~15 most significant upstream schema
  areas implied by migration filenames:

| schema area | example migration(s) | fork_status | implies | conf |
|---|---|---|---|---|
| initial schema | `001_initial_schema.sql` | missing | relational core (users/keys/logs) | high |
| mcp + a2a tables | `002_mcp_a2a_tables.sql` | missing | MCP/A2A agent registry | high |
| provider node custom paths | `003_provider_node_custom_paths.sql` | missing | per-node endpoint overrides | med |
| proxy registry | `004_proxy_registry.sql` | missing | multi-proxy pool config | med |
| combo agent fields | `005_combo_agent_fields.sql` | missing | combo→agent binding | med |
| detailed request logs | `006_detailed_request_logs.sql`, `014_unified_log_artifacts.sql` (36 log migrations) | missing | durable request/usage log store (fork keeps in-memory VecDeque) | high |
| registered keys | `008_registered_keys.sql` (24 key/auth migrations) | missing | API-key persistence + scoping (fork has api-keys.json) | high |
| model combo mappings | `010_model_combo_mappings.sql` (12 combo migrations) | missing | model↔combo mapping tables | med |
| webhooks | `011_webhooks.sql` | missing | outbound webhook subscriptions | med |
| quota snapshots | `013_quota_snapshots.sql` (13 quota migrations) | missing | historical quota snapshots (fork has quotas.json) | med |
| memories | `015_create_memories.sql` (6 memory migrations) | missing | memory subsystem | med |
| provider nodes | `003_*`, provider migrations (22) | missing | provider catalog/nodes in DB | med |
| cache | (15 cache migrations) | missing | semantic/response cache tables | med |
| teams/orgs | (2 team migrations) | missing | multi-tenant orgs | med |
| analytics / usage | (8 usage + 3 analytics) | missing | analytics rollups | med |

## Background jobs

- **Upstream:** a `jobRegistry` (`src/lib/jobRegistry/{core,registry,index}.ts`) with HTTP
  management routes (`api/jobs`, `api/jobs/[id]/{enable,disable,run-now,runs}`) + `setInterval`
  (250 sites), `every(` (130), `bull` queues (4). Named jobs: `backupScheduleJob`,
  `budgetResetJob`, `logExportJob`, `semanticCachePrune*`, `credentialHealth/scheduler`,
  `freeProxyProviders/scheduler`. Schedules via `cronMatch.ts`.
- **Fork:** 6 in-process `spawn_background` loops + `tokio::spawn` pumps, **no cron parser, no
  job registry, no HTTP job API**:

| fork background loop | file:line | cadence | upstream job equivalent | conf |
|---|---|---|---|---|
| `model_catalog::spawn_background` | `model_catalog.rs:533` | 3600s, 300s backoff | `MODEL_SYNC_INTERVAL_HOURS` / models.dev sync | high |
| `opencode_free::spawn_background` (roster) | `opencode_free.rs:2234` | ttl | free-provider refresh | med |
| `opencode_free::spawn_session_saver` | `opencode_free.rs:1011` | 2s | session persistence | med |
| `opencode_free_budget::spawn_background` | `opencode_free_budget.rs:1970` | `SAVE_INTERVAL_MS` | `budgetResetJob` (partial — saves counters, no reset schedule) | med |
| `opencode_quota::spawn_background` | `opencode_quota.rs:472` | ttl | quota recovery (partial) | med |
| `provider_sync::spawn_background` | `provider_sync.rs:13` | ttl per-connection `/models` | provider `/models` sync | high |
| chat stream pump / admission poll | `chat_core.rs:3584,1444,1656` | per-request | — (no upstream equivalent needed) | high |

**Missing jobs in fork:** backup scheduling, budget *reset* scheduling, log export, semantic-cache
pruning, credential-health checks, free-proxy-provider refresh, arena-ELO sync.
