# Overnight — OmniRoute Rust catch-up

Updated 2026-12-10 15:44Z (tick 68, cron driver). Branch `catchup/main`, HEAD `ce18002`.

**Caveat for this tick:** an interactive Hermes session is still editing this worktree. At 15:42Z it
was writing the wave-schedule router: `src/router/schedule.rs` (new, 421 lines), `src/router/mod.rs`
(`+pub mod schedule;`), `src/server/combos_admin.rs` (+7). By the end of this tick it had also
touched `src/core/chat_core.rs` and `src/router/combo.rs`. It is live, so this driver touched only
`catchup/` docs and committed nothing under `src/`.

## Done

All 10 cards in the map are `done` on the board (23 `done`, 0 in any other status — read straight
from `kanban.db` this tick). Each implementation was re-verified **by reading the code**, not by
board status:

| card | evidence in the tree (re-verified tick 68) |
|---|---|
| pi-audio | `src/server/chat.rs:456-465` — `model is required`, `file is required`, native `parse_model` rewrite |
| pi-maxtokens | `translate/helpers.rs` (`adjust_max_tokens`, `coerce_output_tokens`, `provider_max_tokens`, `endpoint_max_output_cap`); wired `chat_core.rs:1776/2885`, `openai_claude.rs:45/431`, `gemini.rs:252` |
| pi-plain-content | `requires_plain_string_content` across 15 sites; collapse gate at `responses.rs:277`, 1-arg legacy path forced to `false` |
| pi-schema | `schema_guard::sanitize_tool_id` used from `stream.rs:142`; `schema_guard_tests.rs` present |
| xlate-media | `openai_image_to_gemini_part` in `translate/gemini.rs:10`, called `:158` |
| or-model-failures | `is_openrouter_capability_404` (`chat_core.rs:1383`) + `passthrough_models` (`registry.rs:237/833/2886`) |
| restore-lost-tests | `tests/integration.rs:4106` (`compatible_custom_chat_path_override`), `:4196` (`an_unsupported_attachment_is_not_reported_as_a_missing_model`) |
| wire-egress | `9b5505a` + `8a552f7` |
| settings-patch-ui | `fb9eaf6` |
| opencode-forensics | read-only audit card, closed; no code owed |

## Remaining

- Nothing in the card map; the board has no task in `todo`/`ready`/`review`/`running`/`blocked`.
- `catchup/wave-routing/TASK.md` (v3.8.55 per-target schedule) is being implemented right now by the
  interactive session (`src/router/schedule.rs`), not by this driver.
- `wave-sqlite`, `wave-xlate` briefs wait on dispatch.
- Blocked upstream, not buildable here: `deepseek-web` tool binding, post-translation compression,
  `candidateBudget.ts` (needs a real USD pricing table).

## Commits

- this tick: docs-only (`catchup/STATE.md`, `catchup/OVERNIGHT.md`) — see `git log -1`
- `c94a856` docs(catchup): tick 67 — correct the `candidate.hidden` reader claim
- `ce18002` catchup(combos): per-step weight, label, hidden and quota-only controls (steps.ts@v3.8.55)
- `ede6e44` catchup(combos): per-target weight, label, hidden and quota-only steps plus reserved names

## Blockers

- **No agent can be dispatched.** `/run/user/1000/or-agent.sock` still does not exist, so
  `run-task.sh` aborts in seconds. Every `or3-*` container exited 3–4 days ago. No relaunch
  attempted; nothing queued needs one.
- Local `cargo` is not run by this driver (project rule: build/test on GitHub Actions) — **CI must
  verify**. This tick changed markdown only, so no build claim is owed.
- **Live session WIP in `src/` is uncommitted and must not be committed blind** — it is an
  in-flight feature, not reviewable this tick.
