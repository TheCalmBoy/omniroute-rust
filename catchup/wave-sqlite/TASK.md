# TASK: SQLite persistence spike (catchup/wave-sqlite) — SPEC ONLY

Status: **spec**. Do not implement in the tick that writes this file. Implementation is
a separate worker run (Pi on DPSK-B, or Codex) gated by Section 6.

> **APPROVED-EXCEPTION — `Cargo.toml` edit.** This spike is the ONE time a worker may
> add a dependency without the normal crates.io review: `sqlx` with the `sqlite` +
> `runtime-tokio` + `migrate` + `macros` features goes into `sqlx` in the `Cargo.toml` block in
> §4.1. **`tls-rustls` is NOT a feature the TICKER needs to add.** Verified 2026-12-09 against
> the crates.io API for sqlx 0.9.1 (id 3861184, published 2026-11-18, `rust_version` 1.94.0,
> license MIT OR Apache-2.0): `"tls-rustls": ["tls-rustls-ring"]` still exists as a feature
> name, and `"sqlite": ["sqlite-bundled","sqlite-deserialize","sqlite-load-extension",
> "sqlite-unlock-notify"]` — so `sqlite` already implies bundled.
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

² **Re-checked 2026-12-08 against `3a3e817a`** (and earlier at `2d2ca257`): `001`–`020` are
byte-identical, so port them verbatim from `e5853e43`. **Do not re-pin**
(`catchup/UPSTREAM_PIN.json` is `"frozen": true`). Upstream applies files in timestamp
order, so `001`–`241` run before the date-named ones. Runner + column anchors: §11.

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
- `src/state.rs` (1571 lines) — `AppState` holds `provider_connections` at `:245`
  (`ProviderConnectionStore`, constructed at `:276`) and gains a `SqlitePool` handle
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
`JSONB`) live in migrations **056** and **078**, which are out of scope. Re-verified
2026-12-08 21:3x against head `3a3e817a` (`001`–`020` byte-identical; head has 269
files, the extra being the date-named `20261130222148_call_logs_quota_metadata.sql`
outside `001`–`020`) — the classification is unchanged, so no `# fork-note:` edits
are needed. So "port to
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

`001` (226 L / 6420 B) creates, all `CREATE TABLE IF NOT EXISTS`, timestamps `TEXT`,
booleans `INTEGER DEFAULT`: **`provider_connections`** (the big one; OAuth token,
health/backoff and `consecutive_use_count`/`rate_limit_protection` columns; indexes
`idx_pc_provider`, `idx_pc_active`, `idx_pc_provider_priority`), **`provider_nodes`**,
**`key_value`** (`(namespace,key)` PK), **`combos`** (`data` JSON blob), **`api_keys`**
(`key UNIQUE` = sha256), **`db_meta`**, **`usage_history`**, **`call_logs`**,
**`proxy_logs`**, the five `domain_*` tables, and **`semantic_cache`**.

### 3.2 What 008 adds

Three tables (`registered_keys` etc. — 008 is 65 lines / 3433 B): `registered_keys`
(auto-provisioned API keys with quota metadata;
`key` column stores the **sha256 of the key material**, `key_prefix` is the
first 8 chars for display), `provider_key_limits`, `account_key_limits`.
All TEXT PK / TEXT ISO timestamps / `INTEGER NOT NULL DEFAULT` booleans.

### 3.3 Migrations 007 / 009 / 018 are **idempotency-skipped** upstream — `sqlx::migrate!` will fail on them

This is the most important finding in this spec. `001` already declares every column that
007/009/018 `ADD` — `request_type` `:131`, `requested_model` `:120`, the three
`tokens_*` `:127-129` (exact map: §11 block **A**) — so on a *fresh* database those
three emit `duplicate column name: <col>`.

Upstream does not use `IF NOT EXISTS`; it **pre-checks and skips**:
`migrationRunner.ts:1300` calls `isSchemaAlreadyApplied` (`:506`), whose cases are
`hasColumn(call_logs, request_type)` for 007, `requested_model` for 009, and all three
token columns for 018. On a true `duplicate column name` it falls back to
`applyMigrationSkippingExistingColumns` + `assertAddedColumnsPresent` (`:1331-1340`).
Applied versions go to `_omniroute_migrations`.

Column map: `requested_model` `:120`, `tokens_cache_read`/`.tokens_cache_creation`/`.tokens_reasoning`/`.cache_source`/`.request_type` `:127-131` in order (exact map: §11
block **A**). The same token columns sit on `usage_history` `:97-99` with `DEFAULT 0`,
which is why 012 exists at all.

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

   `Migrator::iter()`/`with_migrations` verified in the local `sqlx-core-0.9.1` source
   (not 0.9.0). The `.sql` files stay **verbatim** on disk,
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
2. Fallback — if the filter above does not work on the pinned sqlx version, copy the 14 files
   verbatim into `src/db/migrations/` but ship 007/009/018 as
   `-- fork-note: superseded by 001; columns already present at 001:131 (007)
   or 001:127-129 (018) / 001:120 (009) -- comment-only
   stubs, preserving the filename and sequence number. Diverges from upstream file content,
   so it must be called out explicitly in the PR body.
3. Not acceptable — deleting 007/009/018 from the set. Sequence numbers must stay reserved
   (see §3 note below) so a later wave can diff cleanly against upstream.

Also note `012_fix_token_input_cache_tokens.sql` is **data-only** (`UPDATE usage_history …`). On an empty fresh DB it is a harmless no-op; but if §4.4's JSON→SQLite import runs before the ledger is stamped, it double-counts cache tokens on imported rows. Upstream guards this (`case "012"`, `migrationRunner.ts:526-535`: skip when any version > 12 is recorded). Run the import after the ledger is complete, or gate 012 the same way.


## 4. Spine design (when approved)

### 4.1 Dependency addition — **NEEDS MANUAL APPROVAL**

Runtime = `runtime-tokio`, TLS = `tls-rustls` — feature name verified 2026-12-09 on the
crates.io API for sqlx 0.9.1 (`"tls-rustls": ["tls-rustls-ring"]`, and
`"tls-rustls-ring": ["sqlx-core/_tls-rustls-ring"]`), so this block resolves as written
(the prior tick's open question about a 0.9 feature split is closed). The `reqwest` at
`Cargo.toml:17` is `default-features = false, features = [..., "rustls-tls", ...]` — one TLS impl
for the whole binary; `native-tls` would add a second. `migrate` is required for the
`Migrator` runner, `macros` for `migrate!`/`query!`. `sqlite` is the driver and already implies
bundled (see §1).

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
4. Confirm the lock gained the sqlx family. **Prediction, not a threshold** (resolved
   locally with cargo, existing pins held): `269 → 317` entries, **+48 added / 0
   removed / 0 bumps**; `sqlx` = **0.9.1**. The 48:
   `allocator-api2, atoi, autocfg, block-buffer 0.12.1, byteorder, cmov, crc,
   crc-catalog, crossbeam-queue, crypto-common 0.2.2, ctutils, digest 0.11.3,
   dotenvy, etcetera, event-listener, flume, foldhash, futures-intrusive,
   hashbrown 0.16.1, hashlink, hex, hkdf, hmac, hybrid-array, libredox,
   libsqlite3-sys 0.40.0, md-5, num-traits, objc2-core-foundation,
   objc2-system-configuration, parking, pkg-config, sha1, sha2 0.11.3, spin, sqlx,
   sqlx-core, sqlx-macros, sqlx-macros-core, sqlx-mysql, sqlx-postgres,
   sqlx-sqlite, stringprep, unicode-bidi, unicode-normalization,
   unicode-properties, vcpkg, whoami`. Five crates gain a second version beside the
   existing one — correct, **do not "fix" it**: `block-buffer` 0.10.4+0.12.1,
   `crypto-common` 0.1.7+0.2.2, `digest` 0.10.7+0.11.3,
   `hashbrown` 0.14.5+0.16.1+0.17.1, `sha2` 0.10.9+0.11.3 (the sha2-0.11 stack
   sqlx 0.9 pulls; the fork's own `sha2 = "0.10"` keeps the old one). Two earlier
   predictions were wrong: `home` does **not** appear (sqlx 0.9 uses `etcetera` +
   `whoami`), and `indexmap` is not new (`2.14.2` already in tree). `sqlx-mysql` /
   `sqlx-postgres` are optional (`?`) deps of `sqlx-macros-core`: recorded in the
   lock, **not** compiled in — do not remove them by hand.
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

> **Anchor correction (tick 44, re-verified 2026-12-09).** Earlier drafts cited
> `src/state.rs:748/:827/:854/:947` as persistence sites — **wrong**: every
> `provider-connections.json` write in `state.rs` (`:854/:881/:974`) is in
> `#[cfg(test)] mod tests`. `state.rs` only *owns* the store (`pub provider_connections`
> `:245`, constructed `:276` — live at 1571 lines). The real surface is
> **`src/server/providers_admin.rs`**:
> struct `:63`; read `:70-80` (`ProviderConnectionStore::new` → `read_to_string`);
> **write** `:569-574` `fn persist` (temp file + `rename`, mode 0600, via the file-local
> `write_private_json` at `:697`) and `:576-586` `fn persist_extras`; callers `:644 upsert`
> / `:661 remove` → `persist`, `:628 set_extras` / `:677 remove` → `persist_extras`.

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

Specifically (re-grep before trusting any line number — the `persist*` anchors and the
`:628`/`:640`/`:655`/`:669`/`:677` call sites have moved twice across ticks 22–47; take
them from `git log -1 -- src/server/providers_admin.rs` and the diff, not this file):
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
  `crate::write_secret_file` (`src/lib.rs:78`). Those files hold upstream API
  keys in plaintext. The SQLite replacement must not regress this: create
  `omniroute.db` (and its `-wal`/`-shm` sidecars) so that the data dir does not
  become world-readable. There is an existing regression test —
  `src/server/providers_admin.rs:1457` (`secret_file_permission_tests`) — **keep it green**; it is
  the guard for this exact requirement. (`:197` was the location in an earlier draft; the test
  module moved when `ProviderConnectionStore` was inserted at `:540`.)
- **No change** to `/v1/api-keys*`, `/v1/combos*`, `/v1/quotas`, `/v1/logs`
  route handlers in this spike. Their tables exist but are not yet authoritative.

## 5. Backup and data-dir contract

`$DATA_DIR/omniroute.db` (+ `-wal`, `-shm`) is the new durable state. `omniroute.toml`,
`provider-credentials.json`, `dashboard-auth.json`, `omniroute.pid` keep their location
and format. WAL sidecars are part of the DB — a backup that copies only `omniroute.db`
loses uncommitted transactions; run `PRAGMA wal_checkpoint(TRUNCATE)` first or use
`sqlite3_backup_*`. The fork ships no backup script; if one appears in `deploy/`, update
it in the same PR. On shutdown run `pool.close().await` so WAL checkpoints cleanly. The
graceful-shutdown hook is in **`src/cli.rs`**, not `src/server/mod.rs` or `src/main.rs`:
`cli::serve` awaits `axum::serve(...).with_graceful_shutdown(shutdown_signal())`
(`src/cli.rs:62-70`, `.await?` at `:67`; `shutdown_signal()` at `:72`). Patch after
`.await?` returns, using the `AppState` the handler owns. Never `std::process::exit`
with the pool open — it leaves a `-wal` needing recovery.

## 6. Resource gate (from `AGENTS.md` + `catchup/RESOURCES.md`)

Target: idle RSS ≤ **150 MB** (process-tree `VmRSS` sum), low idle CPU. Baseline to beat (measure before adding sqlx):
```bash
OMNIROUTE_DATA_DIR=$(mktemp -d) ./target/release/omniroute serve --port 20129 &
PID=$!; sleep 10; grep VmRSS /proc/$PID/status; kill $PID
```
Record baseline `VmRSS` (idle), release-binary size, and cold-start latency before adding sqlx.

| Metric | Baseline | Post-sqlx limit |
|---|---|---|
| Idle RSS | measured | ≤ 150 MB (hard) / ≤ 160 MB (rollback) |
| Loaded RSS (5 interleaved mixed read/write runs, pool warm) | measured | ≤ 150 MB sustained |
| Release binary size delta | 0 | ≤ +5 MB |
| Cold-start to `/healthz` | measured | ≤ baseline + 200 ms, absolute < 500 ms |
| p99 latency (5 interleaved runs) | measured | no >10% regression vs the JSON baseline |
| Idle CPU | ~0 % | no measurable increase |

All three gate runs (baseline, loaded, post-sqlx) use the same `tools/resource-gate.sh` (new file; the worker creates it at that path if absent) so numbers are comparable. The "5 interleaved runs" gate is the hard one: the *worst* of the 5 warm-pool runs must satisfy the ≤10% p99 bar.

Rollback triggers (any one): idle RSS > 160 MB, loaded RSS > 150 MB across all 5 runs, binary > +5 MB, cold-start > 500 ms, p99 > 10% regression on any run, or any `cargo test --locked --all-features` regression. If rolled back, revert `Cargo.toml` first, then `src/db/`.

## 7. Worker runbook (when this task is dispatched)

A dispatched worker (Pi on DPSK-B, or Codex) does these steps in order. Do
not skip the gate check at step 0.

0. **Pre-flight**: `git status --porcelain` must be empty on `catchup/main` **and**
   `ls .git/index.lock` absent **and** `git diff --quiet -- src/` clean — porcelain alone
   cannot see a writer holding the index. Re-run all three immediately before `cargo build`.
   If the tree is dirty, **stop and hand off**: the spike swaps two functions in
   `providers_admin.rs`. Then confirm the §6 baseline is in §8; if missing, measure it first.
1. **Branch**: `git checkout -b catchup/wave-sqlite` from `catchup/main`.
2. **Read before writing**: copy the 11 in-scope files that add schema (the 17,406 B / 471 L set; §11D) from
   `~/work/upstream/src/lib/db/migrations/` into `src/db/migrations/`, verbatim. Do not guess at column
   names. Copy the other in-scope migrations (`007, 009, 018`) verbatim too — they are filtered at boot
   by the migrator, not deleted from the tree. Add a `# fork-note:` line only where you deviate.
3. **Cargo.toml + Cargo.lock**: add the sqlx block from Section 4.1. Run
   `cargo build --all-features` **without `--locked`** (2–5 min first build,
   libsqlite3 from source), then `cargo build --locked --all-features` to confirm
   the lock is self-consistent (instant). Commit both files together — §4.1 BLOCKING.
4. **`src/db/` module**: `mod.rs`, `pool.rs`, `import.rs`, `tests.rs` per
   Section 4.2–4.5. Wire the pool into `AppState`.
5. **Swap the write sites** (there are two, see §4.5): `fn persist` at
   `src/server/providers_admin.rs:569-574` (upsert `:644` → `persist` `:655`;
   remove `:661` → `persist` `:669`) **and** `fn persist_extras` at `:576-586`
   (called from `:640` in `set_extras` and `:677` in `remove`). A swap that touches only
   `persist` leaves the extras sidecar on JSON and can report the read/write
   path migrated while half of it is untouched. Use a single transaction per
   persistence call; do not open a fresh connection per write.
   src/state.rs gets **one** edit — the pool handle on `AppState` (§7 step 4): one
         field plus its construction in `AppState::new`/`:402` and `for_tests`/`:406`, and
         nothing else. The lines an earlier draft quoted (`:748/:827/:854/:947`) are a
         `mod tests` fixture, not persistence sites — don't "fix" them.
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
9. **PR body**: link this file, paste the Section 8 gate table, and list which of the 14 migrations are wired vs filtered-at-boot.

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
| Any target other than x86_64-unknown-linux-gnu | n/a | n/a — `ci.yml` builds x86_64 only; sqlx's sqlite driver has no wasm target |

The baseline row is **required before implementation starts** (Section 7 step 0).

## 9. Acceptance criteria

This spike is done when **all** of the following are true:

- [ ] `src/db/` module exists with the layout from Section 4.2.
- [ ] `Cargo.toml` has the sqlx block from Section 4.1 and **no other**
      dependency changes; version is **not** bumped.
- [ ] **Diff audit before the commit is called final:** `git diff --stat` on
      `Cargo.toml` + `Cargo.lock` shows only added lines in `Cargo.toml` and no
      removed `[[package]]` lines in `Cargo.lock`. If an existing version
      disappeared, the resolver re-picked a newer version of a pre-existing
      crate — stop and inspect; do not "fix" it by hand-editing `Cargo.lock`.
- [ ] `sqlx` migrator runs to completion: all 11 in-scope migrations that apply clean
      (`001, 003, 004, 005, 006, 008, 010, 012, 013, 014, 020`) and none of the three
      colliding ones (`007, 009, 018` — their columns are already in 001's DDL). Ledger
      dump (`SELECT version, success FROM _sqlx_migrations ORDER BY version`) must show
      all 11 successful and no error.
- [ ] The 007/009/018 duplicate-column problem is handled per §3.3 (option 1 or
      2). Against a fresh `TempDir`, the migrator must boot to completion with
      every in-scope migration except 7/9/18 applied, and no `VersionMismatch`
      or `duplicate column name` error. Include the ledger dump
      (`SELECT version, success FROM _sqlx_migrations ORDER BY version`) in the PR.
- [ ] The 6 N/A migrations (002, 011, 015, 016, 017, 019 — see the Section 3
      table) are documented as skipped in a `fork-note` or a `SKIPPED.md`
      under `src/db/migrations/`.
- [ ] `provider_connections` round-trips through SQLite; **both** write sites
      `fn persist` (`:569-574`) and `fn persist_extras` (`:576-586`) are replaced (re-grep
      first — they have moved twice across ticks 22–47) and the `extras_path` assignment
      is covered too. `src/state.rs` gains only the pool field: one field plus its
      construction in `AppState::new`/`:402` and `for_tests`/`:406`, nothing else.
      (Supersedes the older "`src/state.rs` is unchanged" phrasing.)
- [ ] New tests in `tests/sqlite_persistence.rs` pass.
- [ ] `cargo test --locked --all-features` is green (on CI; not run locally).
- [ ] `Cargo.lock` updated in the same commit as `Cargo.toml`, and the diff
      satisfies the **pre-existing-pair test**, not an entry count: every
      `[[package]]` (name+version) already in the old lock is byte-identical in
      the new one, and every new package name is one of the 48 sqlx-family
      entries under §4.1 step 4. The +48 / 0 / 0 is a *prediction* to check against, not
      a threshold: the gate is the pair test and the 48-name set. `home` absent,
      `etcetera` + `whoami` present, no `openssl-sys`/`native-tls`. A name-keyed
      diff hides the dual-version crates, so never read a version bump off it.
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
- Not adding a migration-runner CLI subcommand; boot-time `sqlx::migrate!` is enough.

---

## 11. Anchor corrections — measured 2026-12-08/09; these supersede conflicting numbers above.

**A. 001 column anchors.** One range does not cover all three migrations:

| Migration target | 001 line | Verified column |
|---|---|---|
| 007 `request_type` | **131** | `request_type TEXT,` |
| 018 `tokens_cache_read` / `.tokens_cache_creation` / `.tokens_reasoning` | **127 / 128 / 129** | those three in order |
| 009 `requested_model` | **120** | `requested_model TEXT,` |

`001:125` is `tokens_in`, `:126` `tokens_out`; any "001:120-131" phrasing mixes the 009 target into the 007/018 range — use the table.

**B. 001 table positions.** `provider_connections` ends 43, `idx_pc_priority` 46, `provider_nodes` **48–57**, `key_value` 59–65, `combos` 66–72, `api_keys` 74+. An earlier in-file note called 48 a header comment; 48 is the `CREATE TABLE` line.

**C. The 0600 helper.** `ProviderConnectionStore::persist` calls the **file-local** `write_private_json` at `src/server/providers_admin.rs:697` (call sites `:570`/`:582`). That helper is temp-file-at-0600 + `rename` (`:698`–`:719`) and on write failure falls back to `crate::write_secret_file` (`:721`, `src/lib.rs:78`); keep that fallback when rewriting the write path. The 0600 regression test is `src/server/providers_admin.rs:1457` (`secret_file_permission_tests`, fn `:1460`), not `:197`.

**D. 2026-12-09 — the filtered set, executed not read.** Each file's upstream SQL was run in order through Python `sqlite3` (no cargo here, so no `sqlx` API). The 11-file set applies **11/11 clean** (17,406 B / 471 L, verbatim — `012` has no final newline: 14 counts, 15 lines) and yields: 24 tables; `call_logs` 34 cols; `combos` 9 cols incl. `system_message`, `tool_filter_regex`, `context_cache_protection`, `sort_order`; `provider_nodes` 10 cols incl. `chat_path`, `models_path`; `key_value` 1 row (`('settings','call_log_pipeline_enabled','0')`); trigger `trg_rdl_ring_buffer` present. Full 001→020 is **17/20** — the only failures are exactly the §3.3 collisions (007 `request_type`, 009 `requested_model`, 018 `tokens_cache_read`), now reproduced rather than asserted. Two side facts: 019 appended clean (creates `context_handoffs`, 14 cols) but has no route; 002 (3,553 B) also applies clean — the §3 N/A list is a routing decision, not a SQL failure.

**E. Re-verified (2026-12-09 08:21).** HEAD `291537c`, **159** ahead of `origin/main`, nothing pushed (DECISION 2); porcelain empty and `git diff --quiet -- src/` clean; `/v1/history` fully committed (`851c33e`, `7d5207f`, `808dfaf`, `ba5211c`), so step 0's `src/` clause passes. Re-derive at dispatch — it went stale through two patches in tick 51; don't chase it.
