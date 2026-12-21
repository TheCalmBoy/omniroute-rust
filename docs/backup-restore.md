# Backup and restore

Snapshots taken by the gateway live on the same disk as the data
directory. They protect against a bad edit or a bad restore, not
against disk loss. For real protection, copy exports off the box on
a schedule and test that they restore.

## What to back up

The whole data directory (`~/.omniroute-rust` by default, or
`OMNIROUTE_DATA_DIR`) is the state: provider connections and
credentials, API keys, combos, settings, proxies, quota anchors,
usage history (`history.db`), and the dashboard password record.
Two ways to capture it:

1. **Dashboard/API export** — `GET /v1/backup/export?full=true`
   (operator session only; API keys are deliberately refused on
   this surface) returns a JSON backup. A *full* export includes
   credentials and
   a consistent `history.db` snapshot; a *redacted* export masks
   secrets and is safe to share for debugging but cannot restore
   credentials. Treat a full export as a credential file: encrypt
   it at rest, never commit it, never send it anywhere unencrypted.
2. **Filesystem copy** — stop the gateway (or use the export above)
   and copy the data directory. Copying `history.db` from a running
   gateway without its WAL can produce a torn snapshot; the export
   endpoint exists to avoid exactly that.

`OMNIROUTE_BACKUP_KEEP` (default 10) bounds the snapshots the
gateway keeps under `/v1/backup`; set it to 0 to disable pruning.
Those snapshots are same-disk only.

## Scheduled off-box copies

The export endpoint is operator-session-only by design, so a cron
job cannot call it with an API key. Schedule a filesystem copy
instead: the JSON stores are replaced atomically, and `history.db`
gets a consistent online snapshot via SQLite's backup command
when `sqlite3` is available (without it, stop the gateway for the
copy or accept that history may lag the JSON stores).

```sh
#!/bin/sh
# omniroute-backup.sh — run from a systemd timer or cron.
set -eu
DATA="${OMNIROUTE_DATA_DIR:-$HOME/.omniroute-rust}"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
cp "$DATA"/*.json "$STAGE"/ 2>/dev/null || true
if [ -f "$DATA/history.db" ] && command -v sqlite3 >/dev/null; then
  sqlite3 "$DATA/history.db" ".backup '$STAGE/history.db'"
fi
tar -C "$STAGE" -cf - . | age -r "$AGE_RECIPIENT" \
  | rclone rcat "remote:omniroute/backup-$(date +%Y%m%d).tar.age"
```

```ini
# ~/.config/systemd/user/omniroute-backup.timer
[Unit]
Description=Daily OmniRoute backup

[Timer]
OnCalendar=daily
Persistent=true

[Install]
WantedBy=timers.target
```

`Persistent=true` runs a missed backup after sleep/resume instead
of silently skipping that day. The archive contains live
credentials: encrypt it (as above) and keep the decryption key
somewhere that is not the same disk.

## Restore drill

A backup that has never been restored is a guess. Drill it:

1. Start a throwaway gateway on a spare port with an empty data
   directory: `OMNIROUTE_DATA_DIR=$(mktemp -d) omniroute serve --port 20131`
2. Restore the export into it (`POST /v1/backup/restore`,
   operator session). For a filesystem archive, unpack it into
   the throwaway data directory before starting instead. A redacted export restores structure without
   credentials; a full export restores everything, and the history
   snapshot is staged and swapped in on the next start.
3. Restart the throwaway gateway and check `/healthz`, the
   dashboard login, provider list, and one test request per
   provider you care about.
4. Delete the throwaway data directory — it contains live
   credentials if you drilled with a full export.

CI runs the same round trip as a test
(`backup_restore_drill_roundtrip` in `src/server/backup.rs`):
export from a seeded data directory, restore into a fresh one, and
verify the restored documents match. If that test ever goes red,
backups are broken until it is green again.

## Restore safety properties

- Restore validates every document before writing anything.
- Current bytes are snapshotted first; a failed restore rolls back
  to them.
- A redacted backup never restores credentials or history, and a
  backup marked redacted that smuggles a history snapshot is
  refused.
- Restoring a redacted backup (`allow_redacted=1`) disables API keys
  whose secret is a placeholder, clears placeholder provider/proxy/
  header secrets (disabling those records), clears a redacted custom
  prompt, and leaves the dashboard password as a locked placeholder:
  login stays refused until `omniroute reset-password` or
  `OMNIROUTE_ADMIN_PASSWORD`. The restore report lists these as
  warnings. Rotate or delete placeholder keys before re-enabling them.
- A complete (unfiltered) export records which documents were absent;
  restoring it deletes those documents live. Filtered and legacy
  backups never delete absent documents. History is only replaced
  when a snapshot is present; an absent history snapshot does not
  delete live history.
- `full=1` and `redacted=1` together are a 400, never a silent
  choice of the full export.
