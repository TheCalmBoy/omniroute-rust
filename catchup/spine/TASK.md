# TASK: SQLite persistence spine (Phase 4) — SPIKE SPEC, NOT IMPLEMENTED

Status: **spec only**. Do not implement in this tick. Cargo.toml change needs manual approval (flagged below).

Goal: replace the fork's ad-hoc JSON file persistence (`provider-connections.json`,
`system_prompt.json`, usage aggregates held in `AppState` with `std::fs::write` flushes)
with a SQLite-backed durable store, mapping the first ~20 upstream migrations.

Upstream reference: `catchup/codemap/raw-upstream.json` lists 268 SQL migrations under
`db_migrations`; `catchup/ledger/orphans.json` clusters them into 106 families (top:
call 24, proxy 22, api 17, provider 14, quota 14). The 12 `db-migrations` seed rows in
`catchup/FEATURES.seed.json` cover the semantic groups; this task maps the first 20 files.

## 1. Dependency addition (NEEDS MANUAL APPROVAL)

Add to `[dependencies]` in `Cargo.toml`:

```toml
sqlx = { version = "0.8", default-features = false, features = [
    "runtime-tokio", "tls-rustls", "sqlite", "migrate", "macros", "chrono",
] }
```

- `default-features=false` avoids pulling `native-tls`; we already use rustls (see `reqwest`).
- `sqlite` feature bundles libsqlite3 via `libsqlite3-sys` — adds a C build step.
  Confirm CI (`ci.yml`) installs nothing extra; sqlx bundles sqlite by default.
- **Resource gate** (AGENTS.md target: ≤150 MB idle RSS): sqlx adds ~2–4 MB to the
  release binary. Verify idle RSS stays under budget after the spike; rollback if it
  exceeds 160 MB.
- Alternative if `sqlx` is too heavy: `rusqlite` + hand-written migrations. Decide after
  measuring binary size and compile time on CI.

## 2. First ~20 migrations to map

Map upstream `001`–`020` (from `raw-upstream.json.db_migrations`) to fork tables.
Read each `.sql` at `~/work/upstream` (EDGE `e5853e43`) before writing the fork schema.

| # | Upstream file | Fork table / owner module |
|---|---|---|
| 001 | initial_schema.sql | `providers`, `provider_connections` (currently `src/state.rs:220` in-memory) |
| 002 | mcp_a2a_tables.sql | N/A this spike (mcp/a2a routes are `missing`) |
| 003 | provider_node_custom_paths.sql | `provider_connections.custom_paths` column |
| 004 | proxy_registry.sql | `proxy_registry` (fork: no equivalent yet — new) |
| 005 | combo_agent_fields.sql | `combos` (fork `/v1/combos*`) |
| 006 | detailed_request_logs.sql | `request_logs` (fork has no durable log today) |
| 007 | search_request_type.sql | `request_logs.request_type` enum |
| 008 | registered_keys.sql | `api_keys` (fork `/v1/api-keys*`, currently JSON) |
| 009 | requested_model.sql | `request_logs.requested_model` |
| 010 | model_combo_mappings.sql | `model_combo_mappings` (fork `/v1/model-combo-mappings` is missing) |
| 011 | webhooks.sql | N/A (webhooks route missing) |
| 012 | fix_token_input_cache_tokens.sql | amend `request_logs.token_*` |
| 013 | quota_snapshots.sql | `quota_snapshots` (fork `/v1/quotas` is in-memory) |
| 014 | unified_log_artifacts.sql | `log_artifacts` |
| 015 | create_memories.sql | N/A (memories route missing) |
| 016 | create_skills.sql | N/A (skills route missing) |
| 017 | version_manager_upstream_proxy.sql | N/A |
| 018 | call_logs_detailed_tokens.sql | `call_logs` (fork `/v1/logs`) |
| 019 | context_handoffs.sql | N/A |
| 020 | combo_sort_order.sql | `combos.sort_order` |

**In-scope for the spike:** 001, 003, 004, 005, 008, 013, 018, 020 (the 8 whose fork
surface already exists). The rest are N/A until their routes land.

## 3. Implementation steps (when approved)

1. `sqlx::SqlitePool` bootstrapped in `src/state.rs::AppState`; pool sized 1 writer +
   N readers via WAL mode (`PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000`).
2. Migrations embedded with `sqlx::migrate!("./migrations")`; put the 8 mapped
   upstream files under `migrations/` with fork-appropriate renames.
3. Swap `std::fs::write(...provider-connections.json...)` (src/state.rs:765, :827)
   for `INSERT .. ON CONFLICT` upserts; keep a one-shot JSON import on first boot.
4. Config layering is untouched: `$DATA_DIR/omniroute.toml` still wins for config;
   SQLite only owns durable *state* (connections, keys, quotas, logs).
5. Tests: `tests/integration.rs` gains a `sqlite_persistence_roundtrip` case using
   `tempfile::TempDir` as `$DATA_DIR`. No real provider keys.

## 4. Resource gate (from AGENTS.md)

- Release binary size: baseline vs +sqlx. Block if > +5 MB.
- Idle RSS at `OMNIROUTE_DATA_DIR=$(mktemp -d) ./target/release/omniroute serve --port 20129`:
  must stay ≤150 MB. Block if >160 MB.
- Cold-start latency to first `/healthz` 200: must stay < 500 ms.

## 5. Approval needed before any code lands

- [ ] Add `sqlx` to Cargo.toml (Section 1) — manual sign-off (dependency addition).
- [ ] Confirm CI installs libsqlite3 build deps OR sqlx bundled feature works on runner.
- [ ] Confirm WAL side-file layout is compatible with `$DATA_DIR` backup story.

Do NOT bump `Cargo.toml` version. Do NOT implement without those three boxes checked.
