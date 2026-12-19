# SQLite vs JSON: decision

> **Superseded 2026-12-19.** A benchmark spike (200k records: 7-day
> aggregate 1466 ms JSONL vs 122 ms SQLite, recent-100 2254 ms vs 0.1 ms,
> disk 113 MB vs 23 MB) fired this document's own query trigger, and
> request history + audit moved to `history.db` (WAL, synchronous=NORMAL,
> normalised columns). Configuration stays JSON, exactly as recommended
> below. See `catchup/SQLITE-HISTORY.md`. The analysis below is kept as
> the record of the earlier decision.

**Recommendation: do not adopt SQLite now. Keep JSON for configuration, keep the
JSONL day files for request history, and re-open this only if one of the
triggers below fires.**

The middle path (SQLite for the log only) is *also* declined today, because the
log is the one part that already has a working append-only implementation and it
carries none of SQLite's costs. If the log ever needs real queries, the middle
path is the one to take — it is written up below so the decision does not have to
be re-derived.

Status: proposed, awaiting the user. The question at the bottom is the only thing
that needs a human.

## What is actually on disk today

Measured on this machine (`~/.omniroute-rust`, 2026-12-10):

| store | files | bytes | notes |
|---|---:|---:|---|
| configuration JSON (`opencode-free*.json`, `dashboard-auth.json`) | 4 | 5,789 | mutated by the app, written atomically with 0600 |
| `model-catalog.json` | 1 | 1,833,772 | a fetched cache, not state |
| request history (`history/YYYY-MM-DD.jsonl`) | 1 | 3,536 | 8 rows, **442 B/row** |
| backup snapshots (`backups/*.json`) | 7 | ~28 K | point-in-time copies |

Startup, cold, three runs: **103 / 10 / 55 ms** to "listening". The whole state
is read in that window. There is no database file to migrate at boot and no
schema version to reconcile.

The fork has **no** `rusqlite`, `sqlx` or `diesel` in `Cargo.toml`. Upstream has
**268 migration files** (`src/lib/db/migrations/*.sql`, latest
`241_seen_models.sql`) — that is the shape being imported if the fork adopts
upstream's storage layer.

## Option A — keep JSON + JSONL (recommended)

What it buys:

- Boot is file reads: 10–103 ms measured, and it stays flat as long as the
  config stays small (5.8 KB today).
- No schema. A field added to `HistoryRecord` or a settings document is usable
  the moment it is serialised; there is no migration step between releases.
- The existing write discipline is already correct: `write_secret_file` writes
  a temp file, `rename`s it, and the file is `0600`. That is the same guarantee
  SQLite gives for a single-document update.
- Zero new dependencies. The binary is 19.7 MB with a ~1.4 min release build;
  bundling a C SQLite would add a build-time C toolchain dependency on every
  target.

What it costs:

- No atomic multi-document update. A settings change that touches two documents
  can be interrupted between them. Today no operation does that: each endpoint
  writes one store.
- **Two processes writing the same file lose updates** (last writer wins). Two
  processes *reading* is safe — readers see the pre-rename or post-rename file,
  never a half-written one. Since the fork is one process per port, this only
  matters if someone runs two gateways on one `DATA_DIR`.
- No query language. Aggregates for the dashboard are computed in Rust over the
  rows that were read (`usage_analytics`, `stats_providers`), which is fine at
  500–5,000 rows and would not be at 5,000,000.

## Option B — SQLite everywhere (declined)

What it buys: real transactions across every store, a query language, one file
to copy, and tooling (`sqlite3`, DB browsers) for free.

What it costs, measured on this repo:

1. **A storage-layer rewrite.** `src/state.rs` is 1,571 lines and every store
   (`combos`, `api_keys`, `quota_overrides`, `settings`, `history`, `backups`)
   is built on `write_secret_file` + read-on-start. All of it becomes queries,
   plus an async/sync bridge so SQLite calls do not block the tokio runtime.
2. **268 upstream migrations** to reconcile, or a fork-local schema that
   diverges from upstream in a new place — the fork exists to *reduce*
   divergence.
3. **It would not replace the 442 B/row log.** History is append-only and read
   in whole-day chunks; SQLite would store the same bytes plus a page overhead,
   and the writer thread would gain a transaction per flush instead of a
   `write()`.
4. **The thing it is supposed to fix does not currently break.** There is no
   multi-document transaction in the product, and one process owns the data
   directory.

Design time, estimated from the scope above and the fork's own report: 1–2 days
of design before the first line, then the rewrite. That buys convenience, not
capacity: the state is 5.8 KB.

## Option C — SQLite for the request log only (the middle path, declined for now)

Scope if adopted: `history/YYYY-MM-DD.jsonl` → one `requests` table, JSON kept
for settings/combos/quotas/keys.

Why it is the right shape *if* a log store is ever adopted: the log is the only
store that grows without bound (442 B/row → ~4.4 MB per 10,000 requests, ~132 MB
at 30-day retention under that load), and the only one where ad-hoc queries
would beat scanning whole days into memory.

Why not now: the JSONL writer already satisfies the requirements (non-blocking,
ordered, crash-truncation-tolerant, 30-day rotation in `history::prune`), and the
dashboard reads it fine — `/v1/history` and `/v1/logs/export` both serve from
disk, verified after a restart. Adopting SQLite here would add a dependency and a
second storage idiom to buy queries nothing currently asks for.

## Decision rule — what would flip this

Adopt **Option C** when any one of these is true:

1. A dashboard feature needs to filter/group the log by a field the day files
   cannot index cheaply (e.g. "p95 latency per combo per hour over 30 days") and
   the scan no longer fits the request budget.
2. History volume passes roughly **1 GB** on a real deployment (≈2.3 M rows at
   442 B/row), where whole-day reads become visible in page load time.
3. A second process must *write* the same data directory (multi-instance
   deployment behind one volume).

Adopt **Option B** only if the product grows multi-document transactions (e.g.
"save a combo and its budget and its keys as one unit and roll back on failure").
Nothing in the fork does that today.

Re-open with **no action** if none of these fire; the current design is not
accruing debt while it stays this small.

## The one question for the user

Do you expect a real deployment of this fork to exceed ~1 GB of request history,
or to run two gateway processes against one data directory?

- No to both → JSON + JSONL stays, and this document is the record of why.
- Yes to either → approve Option C (SQLite for the request log only), and the
  spike in `catchup/wave-sqlite/TASK.md` gets re-scoped to that one table instead
  of the 001–020 migration range.

## Appendix — how the current design achieves the properties SQLite would be bought for

- *Atomic single-document write*: `write_secret_file` → temp file in the same
  directory, `rename()` over the target, `0600` on the temp before the rename.
- *Crash tolerance*: `read_recent` skips unparsable lines, so a truncated tail
  costs one row, not the day.
- *Non-blocking writes*: one dedicated OS thread, bounded `mpsc`, `try_send`
  drops (and counts) rather than stalling a request.
- *Rotation*: `history::prune` deletes by the date in the filename, so a restored
  file expires on its real age.
