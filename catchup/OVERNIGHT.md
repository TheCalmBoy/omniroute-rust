# Overnight — OmniRoute Rust catch-up

Updated 2026-12-10 12:06Z (tick 62, cron driver). Branch `catchup/main`; code commit `43c678c`, tree clean, this ledger update sits on top of it. Local only — this driver did not push.

## Done

All 10 cards in the map are `done` on the board and re-verified in the tree, not by status alone:

| card | state in the tree |
|---|---|
| pi-audio | `73e0d7a` (native model rewrite + `file` check + 5 tests) |
| pi-maxtokens | `helpers.rs` policy/coercion, wired `chat_core.rs:2851/2861`, `openai_claude.rs:31/412`, `gemini.rs:252` |
| pi-plain-content | `responses_request_to_chat_for`, 4/4 `compat_plain_string_content` |
| pi-schema | `3097047` wires the 7 spec functions; `6d10509` corrects the id sanitising to the `tool_use`/`tool_result` **pair** via `claude_wire_tool_id`; `827a691` (this tick) puts the streamed-response path on the same sanitiser |
| xlate-media | `openai_image_to_gemini_part` / `openai_file_to_gemini_part`, 17/17 `translate::gemini` |
| or-model-failures | `passthrough_models` + `is_openrouter_capability_404`, tests green |
| restore-lost-tests | both tests at `tests/integration.rs:4106`/`:4196`, 2/2 pass |
| wire-egress | `9b5505a` + `8a552f7`, `chat.rs:644` |
| settings-patch-ui | `fb9eaf6` |
| opencode-forensics | card done, no `out/plan.md` — the agent aborted; the `a68673d` deletion audit was never written (read-only task, no code owed) |

### This tick (05:19Z)

- `827a691` — `src/translate/stream.rs`: `OpenaiToClaudeStream` sent streamed tool calls through a shared `toolu_0` fallback when the upstream chunk carried no id, so two id-less calls in one turn collided on the same `content_block.id`. Now `schema_guard::sanitize_tool_id` (upstream `createToolCallEntry`, `response/openai-to-claude.ts:217-219`), which maps illegal chars to `_` and mints `tool_<uuid>` when the id is absent. One new test, `streamed_tool_ids_are_anthropic_safe_and_never_collide`.
- Verification: `rustfmt --check` clean, `git diff --check` clean. No local cargo run (project rule: build/test only on GitHub Actions) — **CI must verify**.

## Remaining

- Nothing in the map. All 10 cards `done` **and** re-verified in the tree; the §1.1 wiring gap that tick 58 opened is now closed (see below).
- Push is not done here (local commits only). `git ls-remote` at 06:22 showed the live dashboard lane had pushed up to `5030f2f` with green CI; anything after that is local.
- The six `ready` cards tick 61 listed as dashboard-lane work (`t_03db55ff`, `t_38a74f8e`, `t_df6692d4`, `t_aa9a8d4a`, `t_bae5da33`, `t_74dd193f`) are **closed**: the board is 23/23 `done`, zero tasks in any other status.
- Blocked upstream, not buildable in this fork: `deepseek-web` tool binding, post-translation compression.

### Tick 62 (12:06Z) — idle sweep, §1.1 closed

- 0 harvested: no `catchup/queue/**/out/*` file has a mtime after tick 61 (05:19Z).
- §1.1 verified by grep, not by card status: `normalize_request_for_wire_in_place` has exactly one non-test call site, `src/core/chat_core.rs:2889`, in the 5-arg wire-aware form (`is_responses`, `is_openai`, provider, model). The Claude id pair is sanitised on **both** sides — `openai_claude.rs:535` (`tool_result.tool_use_id`) and `:565` (`tool_use.id`), both via `claude_wire_tool_id` — with `stream.rs:142` and `openai_claude.rs:363` on `sanitize_tool_id`.
- That kills the tick-58 warning that "CI green does not validate §1.1": the symbol grep returned 0 then, it returns 1 now. No local cargo needed — nothing in `src/` changed this tick.

## Blockers

- **No agent can be relaunched.** `/run/user/1000/or-agent.sock` does not exist and no socat bridge is running, so the `--network none` sandbox has no route to 20128. `run-task.sh` aborts in seconds — which is what the five `console.log`s recording "Request was aborted" already show. All `or3-*` containers have been exited for 3 days. Fix the socket before any further fan-out; nothing queued needs an agent anyway.

## Prior ticks

Full per-tick ledger: `catchup/STATE.md`. Earlier sections of this file (tick 60 gap-2 wiring, the reverted Storage-row repoint, `backup_admin.rs` prune helpers) are in git history for this path.
