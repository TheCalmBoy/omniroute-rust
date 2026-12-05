# Routes feature-parity ledger seed

Mechanical diff of upstream route families (Next.js `src/app/**/route.ts` at edge `e5853e4`,
850 route files → 117 top-level `api/<area>` families) against the fork's 93 registered axum
routes in `src/server/mod.rs`. Extracted deterministically (grep), cross-checked against
`catchup/codemap/FORK-CODEMAP.md` §3.

- **Upstream:** 850 route files, 117 families. Biggest: `api/v1` (124), `api/settings` (94),
  `api/services` (77), `api/providers` (62).
- **Fork:** 93 `.route()` registrations → 85 unique paths, all under `/v1/*`, `/dashboard/*`,
  `/api/health*`, `/healthz`, `/readyz`, `/livez`.
- **Verdict:** the fork is a **chat-gateway core**, not a dashboard OS. It covers the model
  inference surface (`/v1/chat/completions`, `/v1/messages`, `/v1/responses`, embeddings,
  rerank, moderations, images, audio, video, ocr, files, batches) and a provider/key/combo/quota
  admin core, but lacks the wide long-tail of dashboard sub-systems upstream exposes.

## Family comparison

`fork?` = a matching route-token exists among the fork's registered paths (heuristic; a few
`no` rows may exist in the fork under a different name — spot-check before acting).

| upstream family | n | fork? | fork equivalent / note |
|---|---|---|---|
| api/v1 | 124 | YES | fork `/v1/*` chat + models surface (chat_core, models.rs) |
| api/settings | 94 | YES | fork `/v1/settings`, `/v1/settings/custom-system-prompt` (partial) |
| api/services | 77 | YES | fork `/v1/embedded-services` (partial) |
| api/providers | 62 | YES | fork `/v1/providers`, `/v1/provider-connections*`, `/v1/provider-catalog` |
| api/tools | 35 | no | missing |
| api/cli-tools | 33 | no | missing |
| api/usage | 33 | YES | fork `/v1/usage/analytics`, `/v1/opencode-usage` |
| api/oauth | 19 | no | fork has no OAuth-provider routes (only basic login) |
| api/auth | 18 | YES | fork `/v1/auth/{login,logout,me,change-password}` (partial: no mfa/passkey/oidc) |
| api/radar | 18 | no | missing |
| api/context | 14 | no | missing |
| api/gamification | 14 | no | missing |
| api/keys | 14 | YES | fork `/v1/api-keys*` (CRUD + rotate/reveal) |
| api/combos | 12 | YES | fork `/v1/combos*`, `/v1/combo-{health,presets,studio}` |
| api/quota | 11 | YES | fork `/v1/quotas`, `/v1/provider-quotas*`, `/v1/account-quotas`, `/v1/quota-share` |
| api/skills | 11 | no | missing |
| api/memory | 9 | no | missing |
| api/models | 9 | YES | fork `/v1/models`, `/v1/model-catalog*` |
| api/tunnels | 9 | no | missing |
| api/plugins | 8 | no | missing |
| api/compression | 7 | YES | fork `/v1/compression` |
| api/mcp | 7 | no | missing |
| api/log-export | 6 | no | fork `/v1/logs/export` covers export only |
| api/version-manager | 6 | no | missing |
| api/a2a | 5 | no | missing |
| api/agent-skills | 5 | no | missing |
| api/conductor | 5 | no | missing |
| api/jobs | 5 | no | missing (no cron/job registry in fork) |
| api/launch | 5 | no | missing |
| api/pricing | 5 | no | missing |
| api/resilience | 5 | no | missing |
| api/sync | 5 | YES | fork `/v1/provider-connections/{id}/sync-models` |
| api/translator | 5 | no | missing (fork translates in-process, no mgmt API) |
| api/webhooks | 5 | no | missing |
| api/cache | 4 | YES | fork `/v1/cache/health` |
| api/cli | 4 | no | fork has a CLI binary, no HTTP CLI API |
| api/cloud | 4 | no | missing |
| api/db-backups | 4 | no | missing (fork is JSON-only, no DB) |
| api/discovery | 4 | no | missing |
| api/evals | 4 | no | missing |
| api/logs | 4 | YES | fork `/v1/logs` |
| api/modality-bridge | 4 | no | missing |
| api/playground | 4 | no | missing |
| api/teams | 4 | no | missing |
| api/analytics | 3 | YES | fork `/v1/usage/analytics`, `/v1/stats/providers` (partial) |
| api/conversations | 3 | no | missing |
| api/headroom | 3 | no | missing |
| api/health | 3 | YES | fork `/api/health`, `/api/health/ping`, `/healthz` |
| api/local | 3 | no | missing |
| api/monitoring | 3 | no | missing |
| api/provider-nodes | 3 | no | fork `/v1/provider-connections` is the closest (partial) |
| api/system | 3 | YES | fork `/v1/admin/service/{restart,stop}` |
| api/v0 | 3 | no | missing |
| .well-known | 2 | no | missing (`agent.json`, `agent-card.json`) |
| api/admin | 2 | YES | fork `/v1/admin/service/*` |
| api/batches | 2 | YES | fork `/v1/batches*` |
| api/chaos | 2 | no | missing (upstream has chaosExecutor) |
| api/docs | 2 | no | missing |
| api/files | 2 | YES | fork `/v1/files` |
| api/guardrails | 2 | no | missing |
| api/intelligence | 2 | no | missing |
| api/key-templates | 2 | no | missing |
| api/middleware | 2 | no | missing |
| api/model-combo-mappings | 2 | no | missing |
| api/omniroute | 2 | no | missing |
| api/openapi | 2 | no | missing |
| api/provider-models | 2 | no | fork `/v1/provider-connections/{id}/models` (partial) |
| api/relay | 2 | no | missing |
| api/search | 2 | no | missing |
| api/session-pools | 2 | no | missing |
| api/v1beta | 2 | no | missing |
| api/vnc-session | 2 | no | missing |
| (dashboard) | 1 | YES | fork `/dashboard`, `/dashboard/{*path}` (embedded SPA) |
| a2a | 1 | no | missing |
| api/acp | 1 | no | missing |
| api/assess | 1 | no | missing |
| api/codex | 1 | no | missing |
| api/compliance | 1 | no | missing |
| api/copilot | 1 | no | missing |
| api/cursor-cli | 1 | no | missing |
| api/dahl | 1 | no | provider exists in fork registry, no route |
| api/db | 1 | no | missing (fork is JSON-only) |
| api/fallback | 1 | no | missing |
| api/free-models | 1 | no | missing |
| api/free-provider-rankings | 1 | no | missing |
| api/free-tier | 1 | YES | fork `/v1/free-tiers` |
| api/github-skills | 1 | no | missing |
| api/init | 1 | no | missing |
| api/internal | 1 | no | missing |
| api/issue-agent | 1 | no | missing |
| api/model-capability-overrides | 1 | no | missing |
| api/network | 1 | no | missing |
| api/policies | 1 | no | missing |
| api/provider-metrics | 1 | no | fork `/v1/stats/providers` (partial) |
| api/provider-stats | 1 | no | fork `/v1/stats/providers` (partial) |
| api/proxy-fallback | 1 | no | missing |
| api/rate-limit | 1 | no | missing (fork has in-process rate.rs, no API) |
| api/rate-limits | 1 | no | missing |
| api/restart | 1 | YES | fork `/v1/admin/service/restart` |
| api/routing | 1 | YES | fork `/v1/routing/trace` |
| api/sessions | 1 | no | missing |
| api/shutdown | 1 | YES | fork `/v1/admin/service/stop` |
| api/storage | 1 | no | missing |
| api/synced-available-models | 1 | no | missing |
| api/tags | 1 | no | missing |
| api/telegram | 1 | no | missing |
| api/telemetry | 1 | no | missing |
| api/token-health | 1 | no | missing |
| api/upstream-proxy | 1 | no | missing |
| authorize | 1 | no | missing |
| docs | 1 | no | missing |
| embed | 1 | YES | fork `/v1/embeddings` |
| healthz | 1 | YES | fork `/healthz` |
| livez | 1 | YES | fork `/livez` |
| metrics | 1 | no | missing (no Prometheus endpoint) |
| readyz | 1 | YES | fork `/readyz` |

## Top gaps (largest upstream areas with NO fork equivalent)

1. `api/tools` (35) + `api/cli-tools` (33) — tool/cli-tool management surface
2. `api/oauth` (19) — OAuth-provider account linking (fork only has basic admin login)
3. `api/radar` (18) — provider/token health radar
4. `api/context` (14) + `api/memory` (9) — context & memory management
5. `api/gamification` (14) — gamification/leaderboards
6. `api/skills` (11) + `api/agent-skills` (5) + `api/github-skills` (1) — skills/agent surface
7. `api/tunnels` (9) + `api/session-pools` (2) — tunneling & session pooling
8. `api/plugins` (8) + `api/mcp` (7) — plugin & MCP integration
9. `api/jobs` (5) + `api/db-backups` (4) — background-job registry & backups
10. `api/a2a` (5) + `api/acp` (1) + `.well-known` (2) — agent-to-agent / agent discovery
