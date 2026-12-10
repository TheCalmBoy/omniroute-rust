# Overnight — OmniRoute Rust catch-up

2026-12-10, tick 60 (driver). Branch `catchup/main`, HEAD `6d10509` (pushed, CI green).

## Done this tick

| Change | Commit | What landed |
|---|---|---|
| Gap 2 schema (wave-xlate) | `76614f1` | The 7 functions the closing spec called for, in `src/translate/schema_guard.rs` (`:804`–`:1059`) + `normalize_request_for_wire_in_place` (`:1107`) + `REASONING_REPLAY_PROVIDERS` (`:978`). 8 new fixtures, 32 tests in `schema_guard_tests.rs`. **NOT wired:** the commit touched only those 2 files; `chat_core.rs:2883` still calls the pre-format `normalize_request_tool_schemas_in_place`, and `sanitize_tool_id` has 0 callers. Remaining: 4 call sites, ~15 lines (see `wave-xlate/TASK.md` §1.1). |
| Durable log reads | `bd4d36d`, `640673c` | `HistoryRecord::to_entry`; `/v1/logs/export` reads `$DATA_DIR/history` when asked (`durable=1`) or when the ring is empty; `/v1/history` applies provider/combo/model/errors before limiting; dashboard log views use `readLogs()` with a ring fallback. |
| Spec reopened | `240bcf0` (corrected this tick) | `240bcf0` had recorded schema as shipped+closed. It shipped the functions but not the call site; `wave-xlate/TASK.md` now carries the real status (PARTIAL) and §1.1. |

Verification, local only: `cargo check --all-targets` clean, `cargo test --lib` 577 passed,
`rustfmt --check` clean on the touched files, `git diff --check` clean.

## Reverted (deliberate)

- `src/server/dashboard_assets/app.js` + `sw.js` + `dashboard.rs` — a repoint of the
  Settings · Storage row to `/dashboard/backup`. Upstream keeps that row at
  `/dashboard/settings/cache` (`src/shared/constants/sidebarVisibility/sections.ts:792`,
  id `settings-cache`); there is no `/dashboard/backup` page in upstream's app tree, and the
  fork's `ITEM_PATH` already matched upstream. Dropped rather than committed under a made-up URL.
- `src/server/backup_admin.rs` snapshot-prune helpers, in their first uncommitted form: two
  private functions with no call site. The card `t_38a74f8e` now has them wired into
  `create()` in the live lane's working tree, which is where they are being finished.

## Remaining

- 6 `ready` cards on the board, all built on stores this tick touched but still owned by the
  live dashboard lane: `t_03db55ff` (durable history in every view), `t_38a74f8e` (snapshot
  retention), `t_df6692d4` / `t_aa9a8d4a` (Backup & Restore page), `t_bae5da33`
  (`docs/sqlite-decision.md`, written, uncommitted), `t_74dd193f` (dead `href="#"`).
- `t_458bcfc0` (push) stays un-actioned: local commits only, no remote.
- Blocked upstream, not buildable here: `deepseek-web` tool binding (no such lane in this fork)
  and post-translation compression (no transform defined upstream either).

## State of the tree

A second Hermes session is live in this worktree (`src/history.rs` rewritten at 05:05 local),
working the three cards listed above. Its files were left untouched and uncommitted. Anyone
picking this up should let that session land before touching `dashboard.rs`, `backup_admin.rs`,
`history.rs` or `docs/sqlite-decision.md`.

## Tick 60 — 08:05 +0330 — Gap 2 schema wired

- `3097047` (live lane) moved `chat_core.rs:2889` onto `normalize_request_for_wire_in_place` and
  sanitised the two `tool_use` id sites; `6d10509` added the pairing fix and two tests.
  Pushed; Rust CI green `48471595252` on `6d10509`.
- **Correction to §1.1:** it named 2 call sites, but the contract sanitises an id *pair* —
  `claudeHelper.ts:762-775` rewrites `tool_result.tool_use_id` too. Sanitising only the tool_use
  side turns `call.abc:123` into `call_abc_123` while the result keeps the raw id, and Anthropic
  rejects the replay with `unexpected tool_use_id`. Both sides now share `claude_wire_tool_id`,
  which passes an absent/empty id through instead of minting one that names no call.
- Local: `cargo test --offline --release` → 580 lib (+2), 13 backup_http, 46 integration, 0 failed.

## Tick 60 — 04:39Z (cron driver) — harvest sweep found nothing left to build

Every one of the 10 map cards is `done`, and this tick checked the tree instead of the board:

| card | state in the tree | evidence |
|---|---|---|
| pi-audio | landed | `73e0d7a` (native model rewrite + `file` check + 5 tests) |
| pi-maxtokens | landed | `helpers.rs` policy/coercion, wired `chat_core.rs:2851/2861`, `openai_claude.rs:31/412`, `gemini.rs:252` |
| pi-plain-content | landed | `responses_request_to_chat_for`, 4/4 `compat_plain_string_content` |
| pi-schema | **closed this tick** | `3097047` wires it; `6d10509` (live lane) corrects the id sanitising to the pair |
| xlate-media | landed under other names | `openai_image_to_gemini_part` / `openai_file_to_gemini_part`, 17/17 `translate::gemini` |
| or-model-failures | landed | `passthrough_models` + `is_openrouter_capability_404`, tests green |
| restore-lost-tests | landed | both tests at `tests/integration.rs:4106`/`:4196`, 2/2 pass |
| wire-egress | landed | `9b5505a` + `8a552f7`, `chat.rs:644` |
| settings-patch-ui | landed | `fb9eaf6` |
| opencode-forensics | card done, no `out/plan.md` | the agent aborted; the deletion audit was never written |

## Blockers

- **Agent relaunch is impossible right now, not just unattractive.** `/run/user/1000/or-agent.sock`
  does not exist and no socat bridge is running, so the `--network none` sandbox has no route to the
  model. `run-task.sh` would burn a run and abort in seconds — which is exactly what the five
  `console.log`s containing "Request was aborted" already record. Fix the socket, then one
  `run-task.sh opencode-forensics opencode-forensics SUB` closes the last card.
- `opencode-forensics` also needs no code: it is a read-only audit of the four files in
  `catchup/queue/opencode-forensics/deleted-src/` (321 KB) answering whether anything still needed
  went out with `a68673d`. `src/` has no `opencode_free*`/`opencode_quota` today.
