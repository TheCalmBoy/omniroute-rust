# Overnight — OmniRoute Rust catch-up

Updated 2026-12-10 14:16Z (tick 67, cron driver). Branch `catchup/main`.

**Caveat for this tick:** an interactive Hermes session has been editing this worktree for the last
~2h. At 14:12Z it had uncommitted WIP in `src/server/dashboard.rs` (+2),
`src/server/dashboard_assets/app.js` (+79/−12) and `sw.js` (the UI/UX port). It is live, so this
driver touched only `catchup/` docs and committed nothing under `src/`.

## Done

All 10 cards in the map are `done` on the board, and every implementation was re-verified by grep in
the tree at `ede6e44` this tick:

| card | evidence in the tree |
|---|---|
| pi-audio | `73e0d7a` — native model rewrite, `file` Blob check, 5 tests |
| pi-maxtokens | `helpers.rs` policy/coercion, wired `chat_core.rs:2851/2861`, `openai_claude.rs:31/412`, `gemini.rs:252` |
| pi-plain-content | `requires_plain_string_content` — 10 files incl. `chat_core.rs`, `registry.rs`, `executor.rs`, `tests/compat_plain_string_content.rs` |
| pi-schema | `sanitize_tool_id` in `schema_guard.rs`, used from `stream.rs`, `openai_claude.rs`, `schema_guard_tests.rs` |
| xlate-media | `openai_image_to_gemini_part` in `translate/gemini.rs` |
| or-model-failures | `passthrough_models` (`registry.rs`, `chat_core.rs`, `executor.rs`) + `is_openrouter_capability_404` |
| restore-lost-tests | both tests at `tests/integration.rs:4106`/`:4196` |
| wire-egress | `9b5505a` + `8a552f7` |
| settings-patch-ui | `fb9eaf6` |
| opencode-forensics | read-only audit card, closed; no code owed |

## Remaining

- Nothing in the card map; the board has no task in `todo`/`ready`/`review`/`running`/`blocked`.
- `catchup/wave-routing/TASK.md` (v3.8.55 per-target schedule + OpenRouter routing policy) is
  dispatchable **from `ede6e44`** but is an owner-review brief — not implemented, not dispatched.
- Live UI/UX port to upstream OmegaRoute layout: in progress in the interactive session, uncommitted.
- `wave-sqlite`, `wave-xlate` briefs wait on dispatch.
- Blocked upstream, not buildable here: `deepseek-web` tool binding, post-translation compression,
  `candidateBudget.ts` (needs a real USD pricing table).

## Commits

- `c94a856` docs(catchup): tick 67 — correct the `candidate.hidden` reader claim in the wave-routing brief
- `7e44f63` docs(catchup): tick 66 — re-anchor wave-routing on `ede6e44`
- `ede6e44` catchup(combos): per-target weight, label, hidden and quota-only steps plus reserved names

## Blockers

- **No agent can be dispatched.** `/run/user/1000/or-agent.sock` still does not exist, so
  `run-task.sh` aborts in seconds. No relaunch was attempted; nothing queued needs an agent anyway.
- Local `cargo` is not run by this driver (project rule: build/test on GitHub Actions) — **CI must verify**.
  This tick changed markdown only, so no build claim is owed.
- Correction to the tick 66 ledger line: `candidate.hidden` **does** have a reader —
  `visible_combo_candidates` at `models.rs:22` (added in `ede6e44`) filters hidden members out of the
  `/models` listing. It is still never read at dispatch; `resolve_candidates_with` prunes only via
  `state.model_is_hidden(..)` at `combo.rs:466`. The brief's conclusion stands, its evidence did not.
