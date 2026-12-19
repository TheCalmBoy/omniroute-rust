# Importing a TypeScript OmniRoute database (`storage.sqlite`)

Migrating from the TypeScript gateway does not mean re-entering every
provider key. Upload its `~/.omniroute/storage.sqlite` and this gateway
imports provider connections **with their credentials**, provider nodes
(custom endpoints, prefixes, custom headers), combos, gateway API keys
whose raw secret is stored, and the settings subset that has an equivalent
here.

## How

Dashboard: the backup/settings area has an "Import from TypeScript
OmniRoute" card — pick `storage.sqlite`, preview, choose merge or replace,
apply. A restart is required after applying, exactly like a JSON backup
restore.

API (operator session only; API keys are not accepted):

```text
POST /v1/backup/import-sqlite?dry_run=1&mode=merge|replace
Content-Type: application/octet-stream
<body: storage.sqlite bytes>
```

`dry_run=1` writes nothing and returns counts, credential tallies
(`encrypted_fields` / `decrypted_fields` / `plaintext_fields` /
`undecryptable_fields`), skipped rows with reasons, and warnings.
`mode=merge` upserts by id/name and keeps everything else; `mode=replace`
replaces each imported category wholesale. Applying is all-or-nothing:
documents are validated before any write and rolled back on failure.

## Credentials and `STORAGE_ENCRYPTION_KEY`

The TS gateway encrypts credential fields at rest as
`enc:v1:<iv>:<ciphertext>:<tag>` (AES-256-GCM, key derived with scrypt
from `STORAGE_ENCRYPTION_KEY`). That key is **not** in the database — it
lives in `server.env` / `.env` next to it. Supply it per request, either
way:

- `X-Omniroute-Storage-Key: <value>` — the key itself, or
- `X-Omniroute-Storage-Env: <base64 of server.env/.env>` — the server
  extracts `STORAGE_ENCRYPTION_KEY` from the file.

The key is used in memory for that request only: never logged, never
stored. Plaintext credential fields (passthrough mode / older installs)
import as-is. The pre-v3.7.9 legacy key derivation is also tried, so
older databases decrypt with the same key.

If any credential field cannot be decrypted — no key, wrong key, or an
unrecognised legacy envelope — the import **blocks by default**: the
preview says `blocked: true` and applying returns `409`. It only proceeds
without those credentials when the operator explicitly passes
`allow_without_credentials=1` (the dashboard checkbox). Credentials are
never silently dropped.

Gateway API keys: rows whose raw secret is stored (plaintext or encrypted)
import and keep working. Hash-only rows cannot be recovered — a SHA-256
fingerprint cannot be turned back into a key — so they are skipped and
listed in the report.

## Notes

- Stop the TS gateway (or checkpoint) before copying `storage.sqlite`:
  in WAL mode the newest rows may live in `storage.sqlite-wal`. The
  preview warns when the upload is a WAL database.
- `key_value` namespaces with an equivalent here import:
  `modelAliases` (into `model-aliases.json`; `GET|PUT /v1/model-aliases`
  manages them, and an alias name routes exactly like the model it names),
  `customModels` and `modelCompatOverrides` (model list, hidden flags,
  and capability hints on the provider's connections),
  `syncedAvailableModels` (seeds each connection's synced model list),
  `compression` (the settings this gateway has equivalents for, into
  `omniroute.toml`), and legacy `proxyConfig` global/provider entries
  where the proxy registry assigned nothing.
- Runtime caches (`providerLimitsCache`, `lkgp`, discovery state, thought
  signatures, …) are reported as not imported: they rebuild from live
  traffic, and a stale quota snapshot must not become a hard limit. Host
  identity and secret namespaces (`secrets`, `chatgpt`, `proxyTraffic`)
  are never imported. Everything else with no equivalent is counted and
  named in the report, not silently dropped.
- An account-scope Cloudflare relay assignment pins that one connection
  to the relay by proxy id (`account_proxies` in `proxies.json`,
  `GET|PUT /v1/proxies/account/{connection_id}`); it outranks the
  provider assignment, and a hand-set `proxy_url` on the connection
  outranks the pin.
- There is no upload size cap; the database streams to a temp file and
  is read read-only from disk.

## Selective import

Preview (`POST /v1/backup/inspect`) returns `categories`: every
selectable slice with its would-import count and `selected` flag —
`accounts`, `combos`, `api_keys`, `usage`, `proxies`, `settings`,
`aliases`, `models`, `compression`. Apply accepts
`?categories=accounts,aliases,...` on inspect/restore; only selected
categories import, block on undecryptable credentials, or delete in
replace mode. Absent parameter imports everything.

## Progress

`GET /v1/backup/import-progress` (operator session) reports the live
import: `active`, `dry_run`, `phase`
(`reading|mapping_usage|writing_config|writing_usage|done`), `done`,
`total`, `started_at_ms`. Poll it while an inspect/restore request is
in flight.

Usage rows land in one transaction with secondary indexes and the
log-facet trigger deferred and rebuilt before commit, in multi-row
batches — at 283k rows this is roughly 4x faster than per-row
maintained indexes (profiled 2026-12-20). The heavy-load perf gate
(`tools/load_perf.py`) budgets preview+apply of 283,166 usage rows.
