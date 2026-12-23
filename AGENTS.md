# AGENTS.md

## Project

- Single-crate Rust gateway: package `omniroute-rust`, binary `omniroute`, library crate `omniroute_rust` (edition 2021). OpenAI/Claude/Gemini-compatible endpoints run on axum + tokio.
- Request flow: `src/server/mod.rs` (routes) -> `src/core/chat_core.rs` (resolve, route, compress, execute, translate, stream) -> `src/upstream/executor.rs` (URL/header synthesis) -> `src/translate/` (wire formats). Providers: `src/registry.rs`; config: `src/config.rs`; shared state: `src/state.rs`; combos/rate/circuit: `src/router/`.
- Dashboard assets in `src/server/dashboard_assets/` are embedded with `include_str!` / `include_bytes!`; edit them there and rebuild. There is no separate dashboard build step. Desktop shell is Tauri in `src-tauri/` (standalone crate, own `Cargo.lock`; build with `--locked`). Only `en`/`zh-CN` locale packs exist.
- The OpenCode Zen free lane (`src/opencode_free.rs`) is fingerprint-sensitive: session-id shape, header set, forced streaming, gate tools, and the default `public` credential are load-bearing. Do not swap in UUIDs or "simplify" headers. Read `tests/integration.rs::opencode_free_lane_enforces_the_anonymous_contract_and_learns_denials` before changing this lane.
- A free-lane `429 FreeUsageLimitError` is quota exhaustion, not a fingerprint failure; `403 FreeTierError` is the request-shape rejection. Do not "fix" the fingerprint for a quota 429.

## Build and verify

- `cargo build --release` -> `target/release/omniroute`.
- `cargo test` runs unit + all integration/probe suites. Focused: `cargo test --lib`; `cargo test --test integration`; one integration test: `cargo test --test integration <name>`.
- Integration tests under `tests/` use a local mock upstream, ephemeral ports, and `tempfile` dirs; they need no real provider keys. New tests should pass explicit `Config`/`AppState` rather than mutate process env; tests run in parallel and one dashboard test sets `OMNIROUTE_DATA_DIR` globally.
- `cargo clippy --all-targets` exits 0 but prints pre-existing warnings; `cargo clippy --all-targets -- -D warnings` fails. Do not mass-fix unrelated warnings, and do not add new ones.
- Do NOT run `cargo fmt` / `cargo fmt --all`: the tree is not rustfmt-clean and repo-wide formatting creates a huge unrelated diff. Match surrounding style and format only touched code by hand.
- Git history is not a verification run: `.github/workflows/ci.yml` runs `cargo test --locked` on every push and pull request, and that workflow run on the branch is the authoritative result. There is no pre-commit hook.

## Run and configure

- Safe local run: `OMNIROUTE_DATA_DIR=$(mktemp -d) ./target/release/omniroute serve --port 20130`.
- Defaults: `127.0.0.1:20129`, data dir `~/.omniroute-rust`. Data dir override: `OMNIROUTE_DATA_DIR`, then `DATA_DIR` (first wins) — except a `DATA_DIR` pointing at the TypeScript gateway's dir (`~/.omniroute` or any dir with `storage.sqlite`) is ignored with a warning, so a TS-exported `DATA_DIR` cannot import TS providers into a fresh Rust install. Nothing seeds provider connections: a fresh data dir starts with zero. Never point a local or benchmark run at the live data dir.
- `omniroute stop` reads `$DATA_DIR/omniroute.pid`; set the same data dir as the process you intend to stop.
- Config layering (first wins): process environment, then `.env` in `$DATA_DIR` -> `~/.omniroute-rust` -> cwd (`OMNIROUTE_ADMIN_PASSWORD`/`OMNIROUTE_HISTORY_RETENTION_DAYS` are process-env only); credentials in `$DATA_DIR/provider-credentials.json`, tuning in `$DATA_DIR/omniroute.toml`. Do not create `.env` in the repo.
- `/v1/*` inference always requires an API key (`OMNIROUTE_API_KEY` or a dashboard-issued key, as `Authorization: Bearer` or Anthropic-native `x-api-key` — inference only, Bearer wins if both are sent) or an operator session — a fresh install with no key refuses inference while loopback dashboard/login still works; management endpoints use a dashboard `sess_*` session or an admin key. The first dashboard password is `CHANGEME` until changed (`OMNIROUTE_ADMIN_PASSWORD` can pin it); it only logs in from loopback, real passwords persist as PBKDF2-HMAC-SHA256, and startup warns when no API key is configured yet or `OMNIROUTE_ADMIN_PASSWORD` pins the password. Every request passes a Host allowlist (`OMNIROUTE_ALLOWED_HOSTS` for extra names; a syntactic Bearer header does not skip it) plus a cross-origin CSRF guard. Change it; never commit or echo it. One credential decides: an explicit Bearer/`x-api-key` is judged alone (an invalid or restricted key never falls back to a valid session cookie), and duplicated credential/Host/Origin headers are refused. With secret redaction enabled, model output on the success path is masked too (split-across-deltas included); the caller's own vault secrets restore, newly-appearing secrets stay labelled. A bare 403 is `permission_denied`; `insufficient_quota` is only a real quota verdict. Proxy env vars (`HTTP_PROXY` etc.) are ignored with a boot warning — configure proxies in the dashboard.

## Deploy

- `packaging/arch/README.md` documents install/service operation; unit templates `packaging/arch/omniroute-rust.service` (packaged) and `deploy/omniroute-rust.service` (WSL example), service name `omniroute-rust`.
- The repo template is a WSL user-service example; do not assume it matches the live host's unit or paths. Inspect the live unit before changing it.
- Production host/IP, SSH port, and credentials are out-of-band. Never write them into the repo, commit messages, tests, examples, or this file. Build release, install the binary, restart the service, then check `/healthz` and `/dashboard`.

## Git and privacy

- Check `git config user.name` / `user.email` before committing and use the repository owner's configured identity. Never commit with a machine-local identity such as `user@local` or `user@hostname`.
- Conventional Commits in English, imperative: `type(scope): summary` (for example `fix(opencode): ...`). Put the reason in the body. One logical change per commit; run `cargo test` first. Docs are English-only (owner decision, 2026-12-22); do not add translated copies that drift.
- Version lives in `Cargo.toml`; release tags are `vX.Y.Z`. Do not bump the version or add/move tags unless asked.
- The repository is public. Treat every commit, tag, branch, PR, issue, test fixture, and example as public.
- Never commit or paste production IPs/hostnames, SSH ports, deployment URLs, tokens, cookies, API keys, provider credentials, dashboard sessions/password hashes, `$DATA_DIR` contents, or request logs containing secrets. Use `<gateway-host>`, `<ssh-port>`, `<api-key>` placeholders.
- `.gitignore` covers `.env`, the data-dir secret stores (`provider-credentials.json`, `dashboard-auth.json`, `api-keys.json`, `provider-connections.json`, `proxies.json`, vault files, backups, sqlite/history), `target/`, `.agent/`, and `.tmp-gh/`, but it is not a guarantee. Inspect `git diff --cached` before every commit.
- Keep one-off tokens and history bundles outside the repo with mode `600`; delete or revoke them after use.
- If sensitive data was committed: assume it is compromised, rotate it, then delete/recreate the public repo (or ask GitHub Support). A force-push or amend does not purge old GitHub objects; old SHAs remain fetchable, and recreation loses stars. Get owner approval first.
