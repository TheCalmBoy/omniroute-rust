# Overnight — OmniRoute Rust catch-up

2026-12-10, tick 58 (cron). Branch `catchup/main`, HEAD `240bcf0`.

## Done this tick

| Change | Commit | What landed |
|---|---|---|
| Gap 2 schema (wave-xlate) | `76614f1` | The 7 functions the closing spec called for, in `src/translate/schema_guard.rs`: `inject_optional_enum_omission_sentinel` / `_for_tools`, `inject_optional_string_omission_sentinel` / `_for_tools`, `sanitize_tool_descriptions`, `sanitize_tool_id`, `inject_empty_reasoning_content_for_tool_calls`, plus the `requiresReasoningReplay` port and `normalize_request_for_wire_in_place`. Wired at `src/core/chat_core.rs:2883` with `ProvFormat`. 8 new fixtures in `src/translate/schema_guard_tests.rs`. |
| Durable log reads | `bd4d36d`, `640673c` | `HistoryRecord::to_entry`; `/v1/logs/export` reads `$DATA_DIR/history` when asked (`durable=1`) or when the ring is empty; `/v1/history` applies provider/combo/model/errors before limiting; dashboard log views use `readLogs()` with a ring fallback. |
| Spec closed | `240bcf0` | `catchup/wave-xlate/TASK.md` now records all five original gaps as closed (3 shipped, 1 superseded, 2 upstream-gap blockers). |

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
