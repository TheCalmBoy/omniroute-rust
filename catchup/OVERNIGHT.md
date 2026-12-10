# Overnight — OmniRoute Rust catch-up

Updated 2026-12-10 13:26Z (tick 65, cron driver). Branch `catchup/main`; tree clean at `e64233d`
plus this ledger commit. Local only — nothing pushed.

## Done

All 10 cards in the map are `done` on the board and re-verified by grep in the tree this tick:

| card | evidence in the tree |
|---|---|
| pi-audio | `73e0d7a` — native model rewrite, `file` Blob check, 5 tests |
| pi-maxtokens | `helpers.rs` policy/coercion, wired `chat_core.rs:2851/2861`, `openai_claude.rs:31/412`, `gemini.rs:252` |
| pi-plain-content | `requires_plain_string_content` on `RegistryEntry` (`chat_core.rs:118`, plumbed `:143`/`:2837`, exposed `providers_admin.rs:81`) |
| pi-schema | `schema_guard::sanitize_tool_id` (`schema_guard.rs:956`), used on stream path (`stream.rs:499` test) and both Claude id sides |
| xlate-media | `openai_image_to_gemini_part` (`gemini.rs:10`), 17/17 `translate::gemini` |
| or-model-failures | `passthrough_models` (`registry.rs:237`, `chat_core.rs:1401`) + `is_openrouter_capability_404` (`chat_core.rs:1359`) |
| restore-lost-tests | both tests at `tests/integration.rs:4106`/`:4196` |
| wire-egress | `9b5505a` + `8a552f7`, `chat.rs:644` |
| settings-patch-ui | `fb9eaf6` |
| opencode-forensics | read-only audit card, closed; no code owed (`a68673d` is the deletion audit reference) |

## Remaining

- Nothing in the map. Board is 23/23 `done`, no task in any other status.
- `catchup/wave-routing/TASK.md` (v3.8.55 per-target schedule + OpenRouter routing policy) is written
  and pinned to upstream `07315b1`, but it is an owner-review worker brief — not implemented, not
  dispatched.
- `wave-sqlite` and `wave-xlate` task briefs likewise wait on dispatch.
- Blocked upstream, not buildable in this fork: `deepseek-web` tool binding, post-translation compression,
  `candidateBudget.ts` (needs a real USD pricing table).

## Commits

- `e64233d` docs(catchup): tick 64 — map the v3.8.55 combo/routing delta, write wave-routing brief
- `1a10924` catchup(combos): structured per-target members and the v3.8.55 port ledger
- this tick: ledger only (`STATE.md`, `OVERNIGHT.md`)

## Blockers

- **No agent can be dispatched.** `/run/user/1000/or-agent.sock` does not exist and no socat bridge is
  running, so `run-task.sh` aborts in seconds ("Request was aborted" in every recent `console.log`).
  Fix the socket before any further fan-out; nothing queued needs an agent anyway.
- Local `cargo` is not run by this driver (project rule: build/test on GitHub Actions) — **CI must verify**.
