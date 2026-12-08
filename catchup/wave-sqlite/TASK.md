# TASK: SQLite persistence spike (catchup/wave-sqlite) — SPEC ONLY

Status: **spec**. Do not implement in the tick that writes this file. Implementation is
a separate worker run (Pi on DPSK-B, or Codex) gated by Section 6.

> **APPROVED-EXCEPTION — `Cargo.toml` edit.** This spike is the ONE time a worker may
> add a dependency without the normal crates.io review: `sqlx` with the `sqlite` +
> `runtime-tokio` + `tls-rustls` + `migrate` + `macros` features goes into
> `[dependencies]` (exact block in §4.1). Constraint: `Cargo.toml` and `Cargo.lock` land in the
> **same commit**, no version outside the `sqlx = "0.9"` block in §4.1, no transitive crate name invented by
> hand. Any diff that touches `Cargo.toml` for a crate other than `sqlx`, or edits
> `Cargo.lock` alone, is rejected by the reviewer. This exception does NOT extend to normal
> waves — for all other tasks the "no new crates" rule stands.
>
> **Re-checked against the crates.io API 2026-12-08** (`sqlx`, `sqlx-sqlite`,
> `sqlx-core`, `sqlx-macros`, `sqlx-macros-core`): newest = `max_version` =
> **0.9.1** on all five, then `0.9.0` / `0.9.0-alpha.1`. In the 0.8 line only
> **`0.8.4` is yanked**; `0.8.6` and `0.8.5` are live. So 0.8 is **not**
> abandoned — the `Migrator` API difference in §4.1 is the only thing forbidding
> it. `sqlx = "0.9"` is the pin; the measured lock resolves to `0.9.1`.

Target branch: `catchup/main` on `omniroute-rust`. Upstream reference: full clone at
`~/work/upstream` (EDGE commit `e5853e43`).

² **Re-checked 2026-12-08 20:5x against `3a3e817aa971ae1cd31da1bd128c82badec5d1c9`** — see the
**tick 47 addendum** at the end of this file for the 001/007/009/018 line-column
correction and the write-path alias correction. Migrations `001`–`020` are
byte-identical; `migrationRunner.ts` gained only a
`case "20261130222148"` guard for the date-named migration outside `001`–`020`,
so `isSchemaAlreadyApplied` is still `:506` (call site `:1300`→`:1308`) and the
`003/005/007/009/012/018/020` cases this task relies on are unchanged. An
earlier check at `2d2ca257` reached the same conclusion (+202 commits, no change
to `001`–`020`). Head has 269 migration files vs 268 in this clone. Port from
`e5853e43` verbatim; **do not re-pin** (`catchup/UPSTREAM_PIN.json` is
`"frozen": true`). Upstream applies files in timestamp order, so `001`–`241`
run before date-named ones.

Prior pin check (2026-12-05T19:25+03:30): `release/v3.8.55` had moved to
`2d2ca257…` (+202 commits / +734 files), `release/v3.8.56` was that same commit,
still no tag; `001`–`020` were byte-identical, head had 269 files not 268 — see
² for the full record.

---

## 1. Why this task exists

The Rust fork has **no SQL persistence**. Durable state lives in JSON files written
by two atomic persist sites — `fn persist`
  (`src/server/providers_admin.rs:569-574`, connections) and
  `fn persist_extras` (`:576-586`, the extras sidecar, which writes
  `provider-connection-extras.json`) — and aggregate state
  lives in-memory on `AppState`. Upstream (TypeScript, `better-sqlite3`) has **268 SQL
migrations** under `~/work/upstream/src/lib/db/migrations/`. `catchup/DELTA.md:18`
records this as *structural divergence — needs user decision*. `catchup/REPORT.md:53`
records the chosen direction: **port via sqlx + SQLite**, not a JSON re-map.

This task is the first spike of that port. Scope: **first 20 upstream migrations
(`001`–`020`)**, mapped to fork ownership, and a thin sqlx spine to run them.

Out of scope for this spike (do not touch):
- Migrations `021`–`268`.
- The dashboard (`src/server/dashboard_assets/` is embedded; no UI work here).
- The OpenCode Zen free lane — **removed** in `a68673d` (`refactor: remove the
  opencode free lane`). `src/opencode_free.rs` / `src/opencode_quota.rs` are gone,
  as are all 18 `opencode_free_*` / `opencode_quota_*` Config fields and the
  `opencode_free_lane_*` integration tests. Do not reintroduce them here; see
  `catchup/wave-opcode/TASK.md` for the removal checklist if it must return.
- Config layering (`src/config.rs` + `catchup/ledger/config-db.seed.md`).
- Cargo version bump, tags, release notes.

## 2. Fork-side touch points (verified)

- `Cargo.toml` — the only place a new dependency is added. `[dependencies]` block is
  at the top of the file; `[profile.release]` uses `opt-level=2`, `lto=false`,
  `strip=true`.
- `src/state.rs` (1540 lines) — `AppState` holds `provider_connections` at `:242`
  (`ProviderConnectionStore`, constructed at `:273`) and gains a `SqlitePool` handle
  here. **No write site lives in this file** — its `provider-connections.json`
  references at `:854/:881/:974` are `mod tests` fixtures.
- `src/config.rs` (1151 lines) — `Config` loading; NOT modified. SQLite owns durable
  *state*, TOML/JSON still own *configuration*. First-wins layering unchanged.
- `src/router/{circuit.rs,combo.rs,rate.rs}` — in-memory circuit/combo/rate state;
  read-only for this spike. Migration `020` (combo sort order) lands as a column
  but is not yet wired into `combo.rs`.
- `.github/workflows/ci.yml` — runs `cargo test --locked --all-features`. No
  `apt-get install libsqlite3-dev` step today; sqlx's bundled `sqlite` feature must
  build without a system libsqlite3.
- `AGENTS.md` — build/verify/resource-gate rules. Do not run `cargo fmt --all`.
  Conventional Commits, English, imperative. Never commit `$DATA_DIR` contents.

## 3. Upstream migrations 001–020 (verified inventory)

Files live at `~/work/upstream/src/lib/db/migrations/`. Sizes and statement counts
below were measured from the EDGE clone. All 20 are already **SQLite dialect** — the
upstream header of `001` reads *"Initial schema for OmniRoute SQLite database"*, and
upstream runs them through `better-sqlite3` (`src/lib/db/better-sqlite3.stub.js`). The
only PostgreSQL markers in the whole 268-file set (`RETURNING`, `ON CONFLICT`, `::text`,
`JSONB`) live in migrations **056** and **078**, which are out of scope. So "port to
SQLite dialect" here means *port into sqlx + bundled libsqlite3*, not *rewrite SQL*:
the worker copies the files verbatim and only adds `# fork-note:` comments where a
fork-specific deviation is needed.

| #  | File                                        | Lines | Bytes | SQL stmts | Fork owner | In spike? |
|----|---------------------------------------------|------:|------:|----------:|------------|-----------|
| 001 | `001_initial_schema.sql`                  |  226 | 6420 | ~35 | `src/state.rs` (`AppState`) — new core tables | **yes** |
| 002 | `002_mcp_a2a_tables.sql`                  |   95 | 3553 | ~18 | MCP/A2A routes missing in fork | no (N/A) |
| 003 | `003_provider_node_custom_paths.sql`      |    5 |  282 |   2 | `provider_nodes.chat_path` / `.models_path` (fork has none) | **yes** |
| 004 | `004_proxy_registry.sql`                  |   31 | 1080 |   6 | new `proxy_registry` + `proxy_assignments` | **yes** |
| 005 | `005_combo_agent_fields.sql`              |   19 | 1125 |   4 | `combos` agent columns (fork `/v1/combos*`, `src/router/combo.rs`) | **yes** |
| 006 | `006_detailed_request_logs.sql`           |   42 | 1780 |   6 | new `request_detail_logs` (ring-buffer, 500 rows) | **yes** |
| 007 | `007_search_request_type.sql`             |    4 |  315 |   2 | `call_logs.request_type` + idx | **yes** |
| 008 | `008_registered_keys.sql`                 |   65 | 3433 |   7 | new `registered_keys` + `provider_key_limits` + `account_key_limits` (fork `/v1/api-keys*`) | **yes** |
| 009 | `009_requested_model.sql`                 |    9 |  532 |   2 | `call_logs.requested_model` column | **yes** |
| 010 | `010_model_combo_mappings.sql`            |   19 |  929 |   3 | new `model_combo_mappings` (route missing) | **yes** |
| 011 | `011_webhooks.sql`                        |   15 |  422 |   1 | webhooks route missing | no (N/A) |
| 012 | `012_fix_token_input_cache_tokens.sql`    |   14 |  670 |   1 | amends `usage_history.tokens_input` | **yes** |
| 013 | `013_quota_snapshots.sql`                 |   19 |  840 |   4 | new `quota_snapshots` (fork `/v1/quotas` in-memory) | **yes** |
| 014 | `014_unified_log_artifacts.sql`           |   15 |  478 |   2 | migrates `key_value` settings | **yes** |
| 015 | `015_create_memories.sql`                 |   22 |  864 |   5 | memories route missing | no (N/A) |
| 016 | `016_create_skills.sql`                   |   36 | 1433 |   8 | skills route missing | no (N/A) |
| 017 | `017_version_manager_upstream_proxy.sql`  |   56 | 3780 |   6 | version-manager route missing | no (N/A) |
| 018 | `018_call_logs_detailed_tokens.sql`       |    6 |  417 |   3 | `call_logs` (fork `/v1/logs`) | **yes** |
| 019 | `019_context_handoffs.sql`                |   28 | 1215 |   4 | context-handoff route missing | no (N/A) |
| 020 | `020_combo_sort_order.sql`                |   16 |  369 |   2 | `combos.sort_order` column | **yes** |

**In-scope (14):** 001, 003, 004, 005, 006, 007, 008, 009, 010, 012, 013, 014, 018, 020.
**N/A this spike (6):** 002, 011, 015, 016, 017, 019 — record them in the mapping
table as "skipped: route missing", but do **not** run their SQL. The migration
runner must still reserve their sequence numbers so a later wave can slot them in.

> Header-comment drift (harmless, 2026-12-06): upstream
> `014_unified_log_artifacts.sql` still opens with the comment
> `-- 013_unified_log_artifacts.sql`. Copy verbatim — do not "fix" it. It matches
> the 15 lines / 478 bytes in the table above.

> Audit 2026-12-05T22:35+03:30: this block previously read "In-scope (16)" with the
> same 14/6 split — 14 is correct. Other citations say 14 and match the list.

### 3.1 What 001 actually creates (schema spine)

From the EDGE clone, `001_initial_schema.sql` (226 lines / 6420 B) declares these
tables (all `CREATE TABLE IF NOT EXISTS`, all timestamps `TEXT`, all booleans
`INTEGER DEFAULT`):

- `provider_connections` — the big one (001 is 226 lines). TEXT PK, `provider`,
  `auth_type`, OAuth token columns (`access_token`, `refresh_token`, `expires_at`,
  `token_expires_at`, `scope`, `project_id`), health/backoff columns
  (`test_status`, `error_code`, `last_error*`, `backoff_level`,
  `rate_limited_until`, `health_check_interval`, `last_health_check_at`,
  `last_tested`), and `consecutive_use_count` / `rate_limit_protection`.
  Indexes: `idx_pc_provider`, `idx_pc_active`, `idx_pc_provider_priority`.
- `provider_nodes` — TEXT PK, `type`, `name`, `prefix`, `api_type`, `base_url`.
- `key_value` — `(namespace, key)` composite PK, `value TEXT`. Generic KV.
- `combos` — TEXT PK, `name UNIQUE`, `data TEXT` (JSON blob), timestamps.
- `api_keys` — TEXT PK, `name`, `key UNIQUE` (sha256), `machine_id`.
- `db_meta` — `key TEXT PK`, `value TEXT`. Migration bookkeeping.
- `usage_history` — `INTEGER PK AUTOINCREMENT`, provider/model/tokens/latency.
- `call_logs` — TEXT PK, method/path/status/model/provider/account/tokens +
  combo fields + artifact fields + `has_*_body` flags.
- `proxy_logs` — TEXT PK, proxy host/port/type, latency, `tls_fingerprint`.
- `domain_fallback_chains`, `domain_budgets`, `domain_cost_history`,
  `domain_lockout_state`, `domain_circuit_breakers` — domain-routing state.
- `semantic_cache` — TEXT PK, `signature UNIQUE`, prompt-hash → response.

### 3.2 What 008 adds

Three tables (`registered_keys` etc. — 008 is 65 lines / 3433 B): `registered_keys`
(auto-provisioned API keys with quota metadata;
`key` column stores the **sha256 of the key material**, `key_prefix` is the
first 8 chars for display), `provider_key_limits`, `account_key_limits`.
All TEXT PK / TEXT ISO timestamps / `INTEGER NOT NULL DEFAULT` booleans.

### 3.3 Migrations 007 / 009 / 018 are **idempotency-skipped** upstream — `sqlx::migrate!` will fail on them

This is the single most important finding in this spec. Audited 2026-12-05T22:55+03:30
by extracting every `CREATE TABLE` and `ALTER TABLE … ADD COLUMN` from the 14 in-scope
files and diffing them against `001`'s column list.

**`001_initial_schema.sql` already declares the columns that 007, 009 and 018 add:**

| Migration | Column(s) it `ADD`s | Already in 001? |
|-----------|---------------------|-----------------|
| 007_search_request_type.sql | `call_logs.request_type` | **yes** (`001:131`) |
| `009_requested_model.sql` | `call_logs.requested_model` | **yes** (`001:120`) |
| `018_call_logs_detailed_tokens.sql` | `call_logs.tokens_cache_read`, `.tokens_cache_creation`, `.tokens_reasoning` | **yes** (`001:127-129`) |

That means on a *fresh* database those three emit SQLite error
`duplicate column name: <col>`.

Upstream does not tolerate this with `IF NOT EXISTS` — it **pre-checks and skips**.
`migrationRunner.ts:1300` calls `isSchemaAlreadyApplied(db, migration)`
(`migrationRunner.ts:506`), whose cases are exactly:

```ts
case "007": return hasColumn(db, "call_logs", "request_type");
case "009": return hasColumn(db, "call_logs", "requested_model");
case "018": return (hasColumn(db,"call_logs","tokens_cache_read") &&
                    hasColumn(db,"call_logs","tokens_cache_creation") &&
                    hasColumn(db,"call_logs","tokens_reasoning"));
```

and on a true `duplicate column name` it falls back to
`applyMigrationSkippingExistingColumns` + `assertAddedColumnsPresent`
(`:1331-1340`). Every applied version is recorded in `_omniroute_migrations`.

**Prerequisite fact (verified 2026-12-08; the earlier "001:120-131" is superseded):**
`001_initial_schema.sql` declares every column that 007/009/018 add: `tokens_cache_read`
/`:127`, `tokens_cache_creation`/`:128`, `tokens_reasoning`/`:129`, `cache_source`/`:130`
and `request_type`/`:131` in the `call_logs` block, and `requested_model`/`:120`. The
same three token columns also appear on `usage_history` at `:97-99` with `DEFAULT 0`,
which is why 012 exists at all. So 007/018 collide on `:127-131` and 009 collides on
`:120` — no overlap between the three migrations' own targets, and `001` carries every one.

**`sqlx::migrate!` has no equivalent.** It is a strict ordered runner: it executes each
file and aborts the whole boot on the first SQL error. So the Section 9 acceptance line
*"All 14 in-scope migrations run cleanly via `sqlx::migrate!`"* is **unsatisfiable as
written** — the worker would either fail the gate or, worse, "fix" it by editing 007/009/018
so they diverge from upstream.

**Required resolution (pick one, record the choice in the PR body):**

1. **Preferred — filter the migrator in code, mirroring upstream.** sqlx exposes a public
   constructor for exactly this: `Migrator::with_migrations(vec![...])`. Build from the
   **embedded** source (keep `include_str!` / compile-time embedding as §4.2 specifies —
   do **not** read the directory at runtime; a deployed binary has no `src/` next to it),
   drop the three colliding versions, run the rest:

   ```rust
   // Embedded Source: the same macro §4.2 uses. `SQLX_OFFLINE`-safe, no runtime fs read.
   static FULL: sqlx::migrate::Migrator = sqlx::migrate!("./src/db/migrations");

   fn migrator() -> sqlx::migrate::Migrator {
       let kept: Vec<sqlx::migrate::Migration> = FULL
           .iter()
           .filter(|m| ![7_i64, 9, 18].contains(&m.version))
           .cloned()
           .collect();
       sqlx::migrate::Migrator::with_migrations(kept)
   }
   // boot: migrator().run(&pool).await?;
   ```

   `Migrator::iter()` (`sqlx-core 0.9.1:149`) returns `slice::Iter<'_, Migration>`,
   `Migration` derives `Clone` (`migration.rs:9`), and `with_migrations`
   (`migrator.rs:89`) is `pub fn(mut migrations: Vec<Migration>) -> Self` — verified in the
   local `sqlx-core-0.9.1` source, not 0.9.0. The `.sql` files stay **verbatim** on disk,
   filenames and sequence numbers preserved, so a later wave can still diff them against
   upstream. Behaviour matches upstream on a fresh DB: upstream also skips 007/009/018
   there, because 001 has already created the columns by the time the runner reaches them.

   **Do not hand-`INSERT` into `_sqlx_migrations`.** The runner compares the stored
   `checksum` blob against SHA-384 of the file text and returns
   `MigrateError::VersionMismatch` on any difference (`migrator.rs:274`, checksum at
   `migration.rs:86` = `Sha384::digest(sql)`). The correct blob is not exposed as a public
   helper, so a hand-written row is a boot-time time bomb. `Migrator::skip` is not an
   alternative either — it stamps *every* pending version up to `target` (`migrator.rs:216`),
   so it cannot express "skip exactly 7, 9 and 18".
   **Scope guard:** upstream's `isSchemaAlreadyApplied` switch also lists 003, 005 and 020.
   Those do **not** collide on a fresh DB — verified by reading 001: `provider_nodes`
   (`001:48-57`, DDL 48-57; the `provider_connections` block ends at 43) has no
   `chat_path`/`models_path`, and `combos` (`001:66-72`) has neither the agent fields
   nor `sort_order`. Filter **only** 7, 9, 18. Removing 5 or 20 would
   silently drop real DDL.
   **Line-range correction (2026-12-08):** the "001:120-131" in the fallback stub comment
   and in the acceptance criterion is wrong. It mixes 001:120 (`requested_model`, 009's
   target) into a range for 007/018. 007/018 targets are **001:127-131**;
   009's is **001:120**. Both the stub and the criterion were corrected inline below.
2. Fallback — if the filter above does not work on the pinned sqlx version, copy the 14 files
   verbatim into `src/db/migrations/` but ship 007/009/018 as
   `-- fork-note: superseded by 001; columns already present at 001:127-131 (007/018)
   or 001:120 (009) -- comment-only
   stubs, preserving the filename and sequence number. Diverges from upstream file content,
   so it must be called out explicitly in the PR body.
3. Not acceptable — deleting 007/009/018 from the set. Sequence numbers must stay reserved
   (see §3 note below) so a later wave can diff cleanly against upstream.

Also note `012_fix_token_input_cache_tokens.sql` is **data-only** (`UPDATE usage_history …
 SET tokens_input = tokens_input + tokens_cache_read + tokens_cache_creation`). Against an
empty fresh DB it is a harmless no-op; but if §4.4's JSON→SQLite import runs *before* the
migration ledger is stamped, it double-counts cache tokens on imported rows. Upstream guards
this too (`case "012"`, `migrationRunner.ts:526-535`: skip when any version > 12 is recorded).
Run the import **after** the ledger is complete, or gate 012 the same way.

### 3.4 FTS5 note (informational only)

Upstream `022_add_memory_fts5.sql` and `023_fix_memory_fts_uuid.sql` (out of
scope) use **SQLite FTS5 virtual tables**. Not relevant to 001–020, but it
confirms the upstream dialect is SQLite-native. If a later wave ports FTS5, the
sqlx bundled-sqlite build must be compiled with the `sqlite` feature flag that
enables FTS5 (`libsqlite3-sys` bundles it by default with FTS5 on; verify with
`SELECT sqlite_compileoption_used('ENABLE_FTS5');` at that time, not now).

## 4. Spine design (when approved)

### 4.1 Dependency addition — **NEEDS MANUAL APPROVAL**

Runtime = `runtime-tokio`, TLS = `tls-rustls` (the `reqwest` at `Cargo.toml:17` is
`default-features = false, features = [..., "rustls-tls", ...]` — one TLS impl for
the whole binary; `native-tls` would add a second). `migrate` is required for the
`Migrator` runner, `macros` for `migrate!`/`query!`. `sqlite` is the driver.

```toml
sqlx = { version = "0.9", default-features = false, features = [
    "runtime-tokio", "tls-rustls", "sqlite", "migrate", "macros",
] }
```

**Pin must be `0.9`, not `0.8.** `with_migrations` does not exist in 0.8 — the 0.8
`Migrator` is constructible only via `Migrator::new` (file source) or `migrate!()`
(`sqlx-core-0.8.0/src/migrate/migrator.rs:74-211`), so the §3.3 filtered-vec recipe
would not compile. Verified by unpacking both crates. 0.9 declares
`rust-version = "1.94.0"`; CI pins `toolchain: stable` (1.100.1 locally), so MSRV
holds — check with `grep -m1 '^rust-version' ~/.cargo/registry/src/*/sqlx-core-0.9.1/Cargo.toml`
against `rustc --version`, never from memory. `default-features=false` keeps the
binary on one TLS impl (`native-tls` would add a second beside `reqwest`'s
`rustls-tls`). The `sqlite` feature pulls `libsqlite3-sys`, which bundles and builds
libsqlite3 from source — CI has no `libsqlite3-dev` step, so bundled is the right
call and no `ci.yml` change is needed.

**BLOCKING: `Cargo.lock` must be regenerated in the same commit.** `Cargo.lock` is
tracked and today has **no** `sqlx*` / `libsqlite3-sys` entries. CI runs
`cargo test --locked --all-features`, which hard-fails *"the lock file needs to be
updated"* the moment `Cargo.toml` gains sqlx. Sequence:

1. Add the `Cargo.toml` block.
2. In the **worker sandbox only** (which has cargo + network), run
   `cargo build --all-features` — deliberately **without** `--locked` — and let it
   rewrite `Cargo.lock`.
3. Commit `Cargo.toml` **and** `Cargo.lock` together in the same commit. A
   `Cargo.toml`-only diff is an automatic review rejection.
4. Confirm the lock gained the sqlx family. **Measured delta** (resolved
   locally with cargo, existing pins held): `269 → 317` entries, **`+48`
   added, `0` removed, `0` version bumps** — every pre-existing crate
   keeps its exact version. `sqlx` resolves to **0.9.1**, not 0.9.0.
   The full added set (48) is:
   `allocator-api2, atoi, autocfg, block-buffer 0.12.1, byteorder, cmov,
   crc, crc-catalog, crossbeam-queue, crypto-common 0.2.2, ctutils,
   digest 0.11.3, dotenvy, etcetera, event-listener, flume, foldhash,
   futures-intrusive, hashbrown 0.16.1, hashlink, hex, hkdf, hmac,
   hybrid-array, libredox, libsqlite3-sys 0.40.0, md-5, num-traits,
   objc2-core-foundation, objc2-system-configuration, parking,
   pkg-config, sha1, sha2 0.11.3, spin, sqlx, sqlx-core, sqlx-macros,
   sqlx-macros-core, sqlx-mysql, sqlx-postgres, sqlx-sqlite,
   stringprep, unicode-bidi, unicode-normalization, unicode-properties,
   vcpkg, whoami`.
   **Five crates gain a second version beside the existing one** (the
   lockfile now carries both): `block-buffer` 0.10.4 + 0.12.1,
   `crypto-common` 0.1.7 + 0.2.2, `digest` 0.10.7 + 0.11.3,
   `hashbrown` 0.14.5 + 0.16.1 + 0.17.1, `sha2` 0.10.9 + 0.11.3. This is
   the sha2-0.11 stack sqlx 0.9 pulls in; the old versions stay because
   the fork's own `sha2 = "0.10"` still needs them. **This is correct and
   expected — do not "fix" it** and do not bump the fork's own pin.
   The spec's earlier prediction was wrong on two crates: **`home` does
   not appear** (sqlx 0.9 uses `etcetera` + `whoami`), and **`indexmap`
   does not appear as new** (`2.14.2` already in the tree).
   Authoritative check: **`home` absent; `etcetera` + `whoami` present;
   `sqlx-mysql` + `sqlx-postgres` present**. The last two are optional
   (`?`) deps of `sqlx-macros-core`; `Cargo.lock` is feature-independent,
   so they are recorded even though only the `sqlite` feature is on —
   they are **not** compiled into the binary. Do not remove them from the
   lock by hand.
5. Do **not** run `cargo update -p <anything else>` — that churns unrelated pins.
   Only new crates may appear; existing versions must stay byte-identical.
   **Verification pitfall:** `cargo generate-lockfile` re-resolves the
   whole graph and rewrites unrelated pins (136 changed lines when tried).
   Use `cargo build`/`cargo metadata` on the *existing* lock instead, and
   compare with a `[[package]]`-aware diff (name+version pairs) — a
   name-keyed diff hides the dual-version crates above and will make a
   correct lock look like it "bumped" sha2.
   **Last correction to the spec's own wording:** "+`48` added, `0` removed,
   `0` version bumps" must not be used as an acceptance threshold. The acceptance
   test is *pre-existing `[[package]]` name+version pairs are identical and the
   new names are all in the sqlx family* — not a raw entry count.

- The `chrono` feature is **omitted** on purpose: upstream timestamps are
  ISO-8601 `TEXT` and the fork already formats them as `String` via
  `serde_json`. Adding chrono would pull an extra crate for no gain; request it
  separately if a real parse is ever needed.

`rusqlite` + hand-written migrations was considered and **rejected**: sqlx's
compile-time checking and the `migrate!` macro give the runner for free, and the
~2–4 MB binary cost fits inside the Section 6 gate.

### 4.2 Module layout (proposed)

```
src/db/
  mod.rs          // pub use pool::Db; re-export Migrator
  pool.rs         // SqlitePool bootstrap + WAL pragmas
  migrations/     // 001..020, fork-renamed, embedded via include_str!
  import.rs       // one-shot JSON → SQLite import on first boot
  tests.rs        // #[cfg(test)] round-trip helpers
```

Naming: keep upstream numeric prefixes (`001_...sql` … `020_...sql`) so the
`_sqlx_migrations` table stays aligned with upstream's `db_meta` bookkeeping.
**Do not** rename migration files; only the internal
`-- Migration NNN: ...` header comment may gain a `# fork-note:` line.

### 4.3 Pool bootstrap

```rust
// src/db/pool.rs (sketch — do not commit until Section 6 gate passes)
let opts = SqliteConnectOptions::new()
    .filename(data_dir.join("omniroute.db"))
    .journal_mode(SqliteJournalMode::Wal)
    .synchronous(SqliteSynchronous::Normal)
    .busy_timeout(Duration::from_secs(5))
    .foreign_keys(true)
    .create_if_missing(true);
let pool = SqlitePoolOptions::new()
    .max_connections(4)           // 1 writer + 3 readers; WAL allows concurrent reads
    .acquire_timeout(Duration::from_secs(5))
    .connect_with(opts).await?;
// NOT `sqlx::migrate!(...).run(&pool)` — the raw migrator aborts on 007/009/018.
// Use the filtered migrator from §3.3 (embedded, minus the three colliding versions).
super::migrator().run(&pool).await?;
```

- WAL mode produces `-wal` and `-shm` sidecar files next to `omniroute.db`.
  The `$DATA_DIR` backup story must include those sidecars; see Section 5.
- `synchronous=NORMAL` is the standard WAL trade-off: fsync on checkpoint,
  not on every commit. Upstream uses the default; if the worker cannot verify
  upstream's `PRAGMA synchronous` setting, default to `NORMAL` and note the
  choice in the PR body.
- Do not enable `PRAGMA foreign_keys=ON` per-connection via raw SQL — set it
  on `SqliteConnectOptions` so every pooled connection inherits it.

### 4.4 JSON → SQLite import

> **Anchor correction (driver, tick 44).** The `:665` / `:671` figures used in
> earlier drafts were wrong; measured with `grep -n` on `providers_admin.rs`:
> upsert `:644` → `persist` `:655`, remove `:661` → `persist` `:669`,
> `set_extras` `:628` → `persist_extras` `:640`, and `:677` → `persist_extras`.
> The block below then corrects four earlier drafts of this section, which
> cited `src/state.rs:748`, `:827`, `:854`, `:947` as persistence sites. **Those
> were wrong.** The compat chain rewrote `state.rs` and every
> `provider-connections.json` write inside it (854 / 881 / 974) sits in
> `#[cfg(test)] mod tests` — test fixtures, not production code. `state.rs`
> only *owns* the store: `pub provider_connections: ProviderConnectionStore`
> at **`src/state.rs:242`**, constructed at **`:273`**. The real read/write
> surface is **`src/server/providers_admin.rs`**:
>
> | Role | Location |
> |---|---|
> | Struct | `src/server/providers_admin.rs:63` `ProviderConnectionStore` |
> | **Read (boot)** | `:70-80` `ProviderConnectionStore::new` → `std::fs::read_to_string(path)` |
> | **Write**: `:569-574` `fn persist` → temp file + `rename` (atomic, mode 0600) via the
  helper at `src/server/providers_admin.rs:697` (the `src/lib.rs:80` citation in this
  file is the other function with the same contract — `write_secret_file` is at
  `src/lib.rs:77`, `set_file_mode_600` at `src/lib.rs:57` — and either one satisfies the
  requirement; `providers_admin` uses its own local `write_private_json`).
> | Mutators that call `persist` | `:644 upsert`, `:661 remove` |
> | Secret-write helper (already exists) | `src/lib.rs:77 write_secret_file`, `src/lib.rs:57 set_file_mode_600` |

The first boot after this change finds `$DATA_DIR/provider-connections.json`
on disk (read today by `ProviderConnectionStore::new`,
`src/server/providers_admin.rs:71`). Import once:

1. On `AppState::new`, check `db_meta` for key `imported_from_json_v1`.
2. If absent **and** the JSON file exists and is non-empty, parse it with the
   existing `serde_json` structs and `INSERT ... ON CONFLICT(id) DO UPDATE`
   each row into `provider_connections` (and any other table that has a JSON
   predecessor).
3. Set `db_meta.imported_from_json_v1 = timestamp` in the **same** sqlx
   transaction as the inserts.
4. Do **not** delete the JSON file. Keep it as a fallback read-only for one
   release cycle. A later wave removes the reader.

If the import fails (malformed JSON, disk full, locked DB), log the error via
`tracing::error!` and **fall back to the JSON path**. Do not panic, do not
refuse to start. The fork must remain bootable with a corrupted DB.

### 4.5 Read/write surface

In this spike, only **`provider_connections`** is wired end-to-end (read on
`AppState::new`, write on the dashboard CRUD that currently calls
`std::fs::write`). The other in-scope tables exist in the schema and are
queryable, but no fork route reads or writes them yet — they are staged for
later waves. This keeps the diff reviewable and makes rollback a one-line
revert of the pool handle.

Specifically (all paths verified against this tree at `a1ea7fc`; re-grep before trusting any
line number — the two `persist*` anchors and the two `:628`/`:640`/`:655`/`:669`/`:677` call
sites have moved twice already across ticks 22-47):
- **Read path**: replace the `std::fs::read_to_string(&path)` in
  `ProviderConnectionStore::new` (`src/server/providers_admin.rs:71-74`) with a
  `SELECT * FROM provider_connections` on boot. Keep the JSON reader as a
  fallback if the DB has 0 rows and the JSON file exists (Section 4.4 case 2).
- **Write path**: replace the body of `fn persist` (upserts into
  `provider_connections`) **and** `fn persist_extras` (upserts into the extras
  table, or a second JSON sidecar if you keep that one on disk) — there are two
  write sites, `src/server/providers_admin.rs:569-574` and `:576-586`.
  `upsert` (`:644`) and `remove` (`:661`) both funnel through `persist`;
  `set_extras` (`:628`) and `remove` (`:677`) funnel through `persist_extras`.
  Use a single transaction per persistence call; do not open a fresh connection per write.
- **Preserve the 0600 contract.** `persist` today writes a temp file at mode
  `0o600` and `rename`s over the target, falling back to
  `crate::write_secret_file` (`src/lib.rs:77`). Those files hold upstream API
  keys in plaintext. The SQLite replacement must not regress this: create
  `omniroute.db` (and its `-wal`/`-shm` sidecars) so that the data dir does not
  become world-readable. There is an existing regression test —
  `src/server/providers_admin.rs:1457` (`secret_file_permission_tests`) — **keep it green**; it is
  the guard for this exact requirement. (`:197` was the location in an earlier draft; the test
  module moved when `ProviderConnectionStore` was inserted at `:540`.)
- **No change** to `/v1/api-keys*`, `/v1/combos*`, `/v1/quotas`, `/v1/logs`
  route handlers in this spike. Their tables exist but are not yet authoritative.

## 5. Backup and data-dir contract

- `$DATA_DIR/omniroute.db` (+ `-wal`, `-shm`) is the new durable state.
- `omniroute.toml`, `provider-credentials.json`, `dashboard-auth.json`,
  `omniroute.pid` are **unchanged** in location and format.
- WAL sidecars are part of the database. Any backup script that copies only
  `omniroute.db` will lose uncommitted transactions. Either (a) run
  `PRAGMA wal_checkpoint(TRUNCATE)` before backup, or (b) use the
  `sqlite3_backup_*` API. The fork does not ship a backup script; if one
  appears in `deploy/`, update it in the same PR.
- `omniroute stop` reads `$DATA_DIR/omniroute.pid`. On shutdown, run
  `pool.close().await` so WAL checkpoints cleanly. The axum graceful-shutdown
  hook lives in **`src/cli.rs`**, not in `src/server/mod.rs` or `src/main.rs`:
  `cli::serve` awaits `axum::serve(...).with_graceful_shutdown(shutdown_signal())`
  (`src/cli.rs:62-70`, `.await?` at `:67`) and `shutdown_signal()` sits right below it
  (`src/cli.rs:72`). Patch the `cli::serve` body *after* `.await?` returns and
  before the process exits — the state it needs is the `AppState` the handler
  already owns. Do not `std::process::exit` without closing the pool; it leaves
  the `-wal` file in a state that requires recovery.

## 6. Resource gate (from `AGENTS.md` + `catchup/RESOURCES.md`)

Target: idle RSS ≤ **150 MB** (process-tree `VmRSS` sum), low idle CPU.

Baseline to beat (measure **before** adding sqlx):

```bash
OMNIROUTE_DATA_DIR=$(mktemp -d) ./target/release/omniroute serve --port 20129 &
PID=$!
sleep 10
grep VmRSS /proc/$PID/status
kill $PID
```

Record the baseline `VmRSS` (idle), release-binary size, and cold-start latency
before adding sqlx. Then re-measure. `idle RSS ≤ 150 MB` is the hard cap; the
table's other rows carry their own limits.

| Metric                    | Baseline | Post-sqlx limit         |
|---------------------------|----------|-------------------------|
| Idle RSS                  | measured | ≤ 150 MB (hard) / ≤ 160 MB (rollback trigger) |
| Loaded RSS (5 interleaved mixed read/write request runs, pool warm) | measured | ≤ 150 MB sustained |
| Release binary size delta | 0        | ≤ +5 MB                 |
| Cold-start to `/healthz`  | measured | ≤ baseline + 200 ms, absolute < 500 ms |
| p99 request latency (5 interleaved runs) | measured | no >10% regression vs the JSON baseline |
| Idle CPU                  | ~0 %     | no measurable increase  |

All three gate runs (baseline, loaded, post-sqlx) use the **same**
`tools/resource-gate.sh` script (new file) so numbers are comparable. The
"5 interleaved runs" gate is the hard one: 5 back-to-back mixed read/write
runs against a warm pool, p99 per run, and the *worst* run must satisfy the
≤10% regression bar before sqlx can merge.

Rollback triggers (any one is enough):
- Idle RSS > 160 MB, or loaded RSS > 150 MB sustained across all 5 runs.
- Binary grows more than +5 MB.
- Cold-start exceeds 500 ms.
- p99 latency regresses >10% vs the pre-sqlx JSON baseline on any of the 5 runs.
- Any existing test in `cargo test --locked --all-features` regresses.

If rolled back: revert the `Cargo.toml` change first, then the new `src/db/` module.

## 7. Worker runbook (when this task is dispatched)

A dispatched worker (Pi on DPSK-B, or Codex) does these steps in order. Do
not skip the gate check at step 0.

0. **Pre-flight**: confirm `git status --porcelain` is empty on `catchup/main`, then check whether a
   writer owns `src/`. If `git status` is clean AND no live session is mid-edit, proceed. If the
   tree is dirty, **stop and hand off** — the spike swaps two functions in
   `providers_admin.rs` and the spec must not be dispatched against a working tree someone else is
   editing. Then confirm the Section 6 baseline is recorded in Section 8 (fill it in now if not).
   If the baseline is missing, **stop and measure it first** — the gate depends on it.
   `git status --porcelain` empty is necessary but not sufficient: it says nobody has *committed* or
   *staged*; it cannot see a writer holding the index. Check `ls .git/index.lock` (absent) and
   `git diff --quiet -- src/` (clean) before proceeding, and re-run both immediately before
   `cargo build` — a second `providers_admin.rs` edit during the 2–5 min sqlx build is the failure
   mode that costs the most here.
1. **Branch**: `git checkout -b catchup/wave-sqlite` from `catchup/main`.
2. **Read before writing**: read the 14 in-scope files listed in Section 3 from
   `~/work/upstream/src/lib/db/migrations/` (the 6 N/A ones are recorded as
   skipped, not copied). Do not guess at column names. Copy verbatim into
   `src/db/migrations/` and only add a `# fork-note:` line if you deviate.
3. **Cargo.toml + Cargo.lock**: add the sqlx block from Section 4.1. Run
   `cargo build --all-features` **without `--locked`** so Cargo.lock picks up the
   sqlx family — expect 2–5 min for the first build (libsqlite3 from source). Then re-run `cargo build --locked --all-features` to confirm the
   lock is now self-consistent (this second run should be instant). Commit
   `Cargo.toml` and `Cargo.lock` together — see the BLOCKING note in 4.1.
4. **`src/db/` module**: `mod.rs`, `pool.rs`, `import.rs`, `tests.rs` per
   Section 4.2–4.5. Wire the pool into `AppState`.
5. **Swap the write sites** (there are two, see §4.5): `fn persist` at
   `src/server/providers_admin.rs:569-574` (upsert `:644` → `persist` `:655`;
   remove `:661` → `persist` `:669`) **and** `fn persist_extras` at `:576-586`
   (called from `:640` in `set_extras` and `:677` in `remove`). A swap that touches only
   `persist` leaves the extras sidecar on JSON and can report the read/write
   path migrated while half of it is untouched. Use a single transaction per
   persistence call; do not open a fresh connection per write.
   Do **not** touch `src/state.rs` — the line numbers an earlier draft quoted there
   are `mod tests` fixtures, not production code.
   Re-grep `provider-connections.json` after your edit to confirm nothing else
   writes that path, **and** re-grep `provider-connections.extras` (or the
   `extras_path` assignment) to confirm the sidecar is covered.
6. **Tests**:
   - New: `tests/sqlite_persistence.rs` with `tempfile::TempDir` as
     `$DATA_DIR`. Cover: (a) empty DB boots and migrates, (b) JSON import
     path, (c) round-trip a provider connection, (d) corrupted-JSON fallback
     still boots, (e) migration idempotence (run `migrate!` twice).
   - **Do NOT mutate the process env to point at a temp dir.** `tests/` run in
     parallel, and `tests/integration.rs` already sets `OMNIROUTE_DATA_DIR`
     globally (`std::env::set_var` at four sites) — a fifth writer races it and
     produces flaky cross-test contamination. Construct the pool from an
     explicit `PathBuf`/`&Path` instead: `pool::open(tempdir.path().join("db.sqlite"))`.
     Pass the path into the state constructor; never read the env var inside the
     new code path's tests.
   - Existing: `cargo test --locked --all-features` must stay green (CI; not run
     on the driver host). Do not reintroduce the removed OpenCode free lane (§1).
7. **Resource gate**: run the Section 6 measurements. Fill in Section 8.
8. **Commit**: Conventional Commits, English, imperative. Suggested split:
   - `feat(db): add sqlx sqlite spine and migrations 001-020`
   - `feat(state): persist provider connections to sqlite`
   - `test(db): add sqlite persistence round-trip and fallback tests`
   - `docs(catchup): record wave-sqlite resource gate results`
   Run `cargo test` before each commit. Do not run `cargo fmt --all`.
9. **PR body**: link this file, paste the Section 8 gate table, and list
   which of the 14 in-scope migrations are wired vs staged-only.

Stop and ask the user (do not guess) if:
- Any of the 14 in-scope migrations fails to parse with sqlx (sqlx's parser
  is stricter than `better-sqlite3` on some SQLite syntax).
- You cannot resolve the 007/009/018 duplicate-column conflict with §3.3
  option 1 or 2 without editing upstream SQL. **Do not "fix" the SQL files to
  make the gate green** — that silently forks the migration history.
- The bundled libsqlite3 fails to build on CI.
- Existing integration tests deadlock on the shared `$DATA_DIR`.
- The resource gate trips any rollback trigger.

## 8. Resource-gate results (fill in during the worker run)

| Metric                     | Baseline (pre-sqlx) | Post-sqlx | Verdict |
|----------------------------|--------------------:|----------:|---------|
| Idle `VmRSS` (MB)          | _not measured_      | _pending_ | pending |
| Release binary size (MB)   | _not measured_      | _pending_ | pending |
| Cold-start to `/healthz` (ms) | _not measured_   | _pending_ | pending |
| Idle CPU                   | _not measured_      | _pending_ | pending |
| `cargo test --locked --all-features` | green     | _pending_ | pending |
| `wasm32-unknown-unknown` build | n/a     | _pending_ | n/a unless the spike is also meant for the WASM lane — if it is, `sqlx`'s sqlite driver has no wasm target and this row must be answered explicitly before dispatch, not discovered in CI |

The baseline row is **required before implementation starts** (Section 7 step 0).

## 9. Acceptance criteria

This spike is done when **all** of the following are true:

- [ ] `src/db/` module exists with the layout from Section 4.2.
- [ ] `Cargo.toml` has the sqlx block from Section 4.1 and **no other**
      dependency changes; version is **not** bumped.
- [ ] All 14 in-scope migrations from Section 3 are represented in
      `src/db/migrations/` verbatim (content, filename, sequence number).
- [ ] The 007/009/018 duplicate-column problem is handled per §3.3 (option 1 or
      2). Against a fresh `TempDir`, the migrator must boot to completion with
      every in-scope migration except 7/9/18 applied, and no `VersionMismatch`
      or `duplicate column name` error. Include the ledger dump
      (`SELECT version, success FROM _sqlx_migrations ORDER BY version`) in the PR.
- [ ] The 6 N/A migrations (002, 011, 015, 016, 017, 019 — see the Section 3
      table) are documented as skipped in a `fork-note` or a `SKIPPED.md`
      under `src/db/migrations/`.
- [ ] `provider_connections` round-trips through SQLite; **both** write sites
      `fn persist` (`:569-574`) and `fn persist_extras` (`:576-586`) are
      replaced (or those lines have moved — re-grep, and re-grep the
      `extras_path` assignment too). `src/state.rs` is unchanged.
- [ ] New tests in `tests/sqlite_persistence.rs` pass.
- [ ] `cargo test --locked --all-features` is green (on CI; not run locally).
- [ ] `Cargo.lock` updated in the same commit as `Cargo.toml`, and the diff
      satisfies the **pre-existing-pair test**, not an entry count: every
      `[[package]]` (name+version) already in the old lock is byte-identical in
      the new one, and every new package name is one of the 48 sqlx-family
      entries under §4.1 step 4. Expect ~+48 added / 0 removed / 0 bumps as the
      *prediction*; `home` absent, `etcetera` + `whoami` present, no
      `openssl-sys`/`native-tls`. A count match alone is NOT the gate — a
      name-keyed diff hides the dual-version crates.
- [ ] Clippy adds **no new** warnings. Do **not** gate on
      `cargo clippy --all-targets -- -D warnings` — the tree has pre-existing
      warnings and `-D warnings` fails on a clean checkout (`AGENTS.md`).
- [ ] Section 8 gate table is filled in and every row is within its limit.
- [ ] No `.env`, no `$DATA_DIR` contents, no credentials in the diff. Run
      `git diff --cached` before every `git commit`.

## 10. Non-goals (explicit)

- Not porting migrations 021–268.
- Not wiring `call_logs`, `usage_history`, `quota_snapshots`,
  `registered_keys`, `model_combo_mappings`, `proxy_registry`,
  `log_artifacts`, or `semantic_cache` to any fork route in this spike.
- Not replacing `src/config.rs` TOML loading, touching the OpenCode Zen free
  lane, or changing the dashboard (already excluded in §1–§2).
- Not introducing `chrono`, `time`, or any other date/time crate.
- Not adding a migration-runner CLI subcommand. `sqlx::migrate!` at boot is
  sufficient; a manual `omniroute db migrate` command is a later decision.

---

## 11. Tick-47 addendum — four anchor corrections, all measured 2026-12-08

Supersedes conflicting numbers above; where a block above still shows an old
figure, this addendum wins. (Kept here rather than folded into §3.3 because the
rest of §3.3 is being read before the worker touches code.)

**A. 001 column anchors.** One range does not cover all three migrations:

| Migration target | 001 line | Verified column |
|---|---|---|
| 007 `request_type` | **131** | `request_type TEXT,` |
| 018 `tokens_cache_read` / `.tokens_cache_creation` / `.tokens_reasoning` | **127 / 128 / 129** | those three in order |
| 009 `requested_model` | **120** | `requested_model TEXT,` |

`001:125` is `tokens_in`, `:126` `tokens_out`. Any "001:120-131" phrasing mixes the
009 target into the 007/018 range — use the table. (Still holds at
`3a3e817aa971ae1cd31da1bd128c82badec5d1c9`; migrations 001–020 are byte-identical.)

**B. 001 table positions — verified, not corrected.** `provider_connections` ends 43,
`idx_pc_priority` 46, `provider_nodes` **48–57**, `key_value` 59–65, `combos`
**66–72**, `api_keys` 74+. The earlier in-file note that "48 is a header comment" was
wrong; 48 is the `CREATE TABLE` line.

**C. The 0600 helper.** `ProviderConnectionStore::persist` calls the **file-local**
`write_private_json` at `src/server/providers_admin.rs:697` (call sites `:570`/`:582`);
it does **not** call `crate::write_secret_file`. `write_secret_file` is `src/lib.rs:77`,
`set_file_mode_600` `src/lib.rs:57` (the spec's `:80`/`:60` were off by 3 each). Both
keep the 0600 contract, so either citation is acceptable, but a worker editing
`providers_admin.rs` must not assume `write_secret_file` is in scope there. The
regression test is **`src/server/providers_admin.rs:1457`** in
`mod secret_file_permission_tests` (`credentials_are_written_without_world_read`) —
**not** `:197`, which is a header block. That module is the only place the 0600
invariant is asserted.

**D. Already-correct, now verified — do not "correct" these next tick.** 007 = 4 L/315 B;
009 = 9 L/532 (10 non-empty lines; `wc -l` gives 9 because of the two-part index
statement); 018 = 6 L/417 B; 012 = 14 L/670 B, **no trailing newline** (`tail -c1` is
`3b`), so a byte copy adds nothing; 014 = 15 L/478 B and opens with the mislabelled
`-- 013_unified_log_artifacts.sql` header (copy verbatim); 001 = 226 L/6420 B.

**Acceptance delta:** the §9 `Cargo.lock` row above no longer carries the raw
count as a gate — it names the **pre-existing-pair test** (every
`[[package]]` name+version already in the old lock is byte-identical; every new
name is in the 48-entry sqlx set) and quotes the +48 figure only as a
prediction. The §4.1 step-5 wording is unchanged and is the operative gate: do
not fail a worker for the count differing.
