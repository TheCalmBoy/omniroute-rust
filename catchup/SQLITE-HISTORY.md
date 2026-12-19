# SQLite history + audit (2026-12-19)

Spike first, then apply (Pedro): 200k records, normalised columns + indexes
on `(ts_ms)`, `(provider, ts_ms)` — 7-day aggregate 1466→122 ms, recent-100
2254→0.1 ms, disk 113→23 MB vs daily JSONL. A JSON blob column measured
worse than JSONL (146 MB), so columns only. `synchronous=FULL` per request
is a trap (13.5 ms/commit); NORMAL + WAL + batched writer is the same
durability class as the old buffered flush.

## What shipped

- `history.db` in the data dir: WAL, `synchronous=NORMAL`, `cache_size=-4000`
  (4 MB, RSS budget), `busy_timeout` 5 s, incremental auto-vacuum.
  Tables `history` + `audit` (normalised) + `meta` (schema version, import
  ledger). Config/providers/combos/settings/quota counters stay JSON.
- Writer thread unchanged in shape: bounded channel, drop-on-full counted,
  batch = 64 rows or 250 ms, one transaction per batch. Audit inserts are
  synchronous on a second connection (rare, worth more than queueing).
- Reads are SQL: analytics + logs export via `recent()`, `/v1/history`
  filters pushed into SQL with pre-cap total, `/v1/audit` pages the audit
  table (`source: "sqlite"`; ring fallback otherwise). Ring unchanged.
- Migration: legacy `history/*.jsonl` + `audit/*.jsonl` imported per file in
  one transaction, count-verified (inserted + already-present = parsed,
  table growth = inserted), sha256+length ledger in `meta` so a crash
  before the rename re-imports nothing and a fallback-era append imports
  only its tail. Directories renamed to `history-jsonl-backup/` /
  `audit-jsonl-backup/` and kept.
- Fallback: DB open/migrate failure at boot → daily JSONL writer + loud log,
  gateway boots; next boot retries and imports. Failed audit insert →
  JSONL append. `writer.backend` in stats says which store is live.
- Retention: `DELETE WHERE ts_ms < cutoff` + `incremental_vacuum` at boot,
  on UTC day rollover, and on settings edit. History follows the configured
  window; audit keeps its fixed 30 days.
- Backup: full exports carry a `VACUUM INTO` snapshot (base64, row counts
  checked on restore); redacted exports never carry it (requester/IPs).
  `documents=history.db` selects it explicitly. Restore stages
  `history.db.restore-pending`, applied pre-open next boot; invalid staged
  files are renamed `history.db.restore-rejected-<ms>`, live DB kept.
  Upload cap 8→96 MB for the snapshot payload.

## Known edges

- Full backup snapshots are now tens of MB at the retention window; the
  snapshot store prunes by count, not bytes.
- Audit retention is by entry timestamp now (was filename day): an ancient
  entry in a recent file expires immediately.
- `for_tests` still disables the history writer; audit appends JSONL there
  and the next `build()` imports it, which the restart tests exercise.
