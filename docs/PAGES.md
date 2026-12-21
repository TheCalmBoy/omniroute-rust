# Page audit: original dashboard vs omniroute-rust

Reference: `diegosouzapw/OmniRoute` v3.8.x (nav source of truth
`src/shared/constants/sidebarVisibility/sections.ts`, ~93 entries in 10
sections). The embedded SPA (`src/server/dashboard_assets/`) does **not**
mirror that navigation: it is a reduced, gateway-focused sidebar with
**24 entries** (23 visible — Radar is registered but flagged pending and
hidden; 3 entries are external links: Docs, Issues, Changelog) over
**38 registered pages**. There are no stub pages: upstream modules that
were not ported have no page and their routes answer not-found.
中文版见 [zh/PAGES.md](zh/PAGES.md)。

An earlier version of this audit claimed 76 pages (34 data-backed + 42
honest stubs) mirroring the upstream sidebar 1:1. That described a
planned/removed IA, not the shipped dashboard, and was corrected
2026-12-21 against the registered `PAGES.*` / `registerPage` inventory.

## Registered pages (38)

| Page id | Surface |
|---|---|
| `home` | Gateway status, quick start, connected-provider topology, recent requests |
| `endpoints` | Served endpoints, local server, per-endpoint model counts, custom system prompt, CLI-code tab |
| `apikeys` | API Manager: client key CRUD + rotate, filters, usage columns |
| `providers` | Provider connections + 352-entry catalog, batch test, detail view, model sync |
| `proxies` | Egress proxy pool |
| `combos`, `combostudio` | Combo builder and live routing view |
| `compression` | Compression modes/engines/settings (upstream context routes alias here) |
| `quota`, `limits`, `quotashare` | Provider quota, limits, quota sharing (tabs of the Quota page) |
| `freetiers` | Free Tier Catalog: free providers to add |
| `usage` | Usage analytics (providers/combos/cache sections) |
| `combohealth`, `utilization`, `cachehealth`, `compressionstats`, `providerstats` | Analytics sections hosted under Usage |
| `logs`, `logexport` | Request log ring, row detail, CSV/JSON export |
| `audit` | Management-action audit log |
| `routingtrace` | Route tracing (Radar; registered, hidden from nav as pending) |
| `health`, `runtime`, `resilience` | Probes, process/RSS, cooldowns and breaker profiles |
| `playground`, `translator` | Send a real request; format-conversion probe (tab) |
| `batch`, `batchfiles` | Batch jobs and files via `provider/model` routing |
| `settings`, `sidebarsettings`, `appearance` | General settings, sidebar visibility, appearance/language |
| `security` | Dashboard password and auth settings |
| `storage`, `backup` | Backup & Restore (snapshots, export, restore) |
| `embeddedservices` | Embedded/local services status (reported unavailable, never faked) |
| `clicode` | Static upstream CLI-tool catalog (hosted as an Endpoints tab) |
| `notfound` | Not-found page for unregistered routes |

Old upstream-style paths alias to the canonical page where a counterpart
exists (e.g. `/dashboard/context/caveman` → Compression,
`/dashboard/costs/quota-share` → Quota, `/dashboard/translator` →
Playground, `/dashboard/cli-code` → Endpoints); the alias table is
`PATH_ALIAS` in `app.js`.

## Upstream surfaces with no Rust page

These upstream modules were not ported and have **no page** (not a stub):
agent fleets / cloud agents / conductor / orchestration, gamification /
leaderboard / tokens, MCP/A2A/plugin/skill runtimes and their audit
pages, webhooks editor and delivery, cost accounting / pricing / budget
pages, media-provider pipelines, memory, chaos mode, search/evals
analytics, free-provider rankings, discovery scan, API-endpoints
OpenAPI console, system proxy (mitm) and its logs, console/timeline
logs, conversations, and the extra settings tabs (AI, modality bridge,
routing, advanced, access tokens, feature flags, cache). Read-only MCP
itself exists as an API (`POST /mcp`, 6 tools) without a dashboard page;
webhook delivery does not exist at all.

Locales: only `en` and `zh-CN` packs are served; see README.
