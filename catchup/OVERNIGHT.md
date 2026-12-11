# Overnight — OmniRoute Rust catch-up

Updated 2026-12-11 01:11Z (tick 84, cron orchestrator). Branch `catchup/main`, HEAD `84c7682`,
23 unpushed commits, nothing pushed (DECISION 2: HOLD). Board: the ten mapped cards are all `done`,
and there are 0 running / 0 blocked / 0 review rows. No agent is live and none can be launched: every
`or3-*` pod exited 4 days ago, `/run/user/1000/or-agent.sock` is absent, no socat.

**New this tick:** the second cron writer (`a244e7bb6802`) queued a fresh wave at 04:22–04:27 local —
4 `ready` cards (`t_6bddd0a1` quota-core, `t_32d2d68e` ui-cleanup, `t_fb57ae8f` proxy-core,
`t_33264dfd` upstream-rank), each with a `todo` child (quota-enforce, quota-ui, proxy-ui,
upstream-next). Every body is a "GOAL (50 turns)" brief, so these are goal-mode agent jobs, not
one-tick edits. None is dispatchable yet: `run-task.sh` needs `$SOCK=/run/user/1000/or-agent.sock`
and that socket does not exist, so the wave is blocked on the pi bridge, not on spec gaps.

Tick 84 added no source. Queue `out/` newest artifact is still 2026-12-07 06:22, tree clean, 23 ahead.
Open items: push-vs-halt (HOLD), the duplicate cron writer (`a244e7bb6802` vs `1719f2ec44e2`, both
editing this worktree — pause one), and the missing agent bridge.

Tick 77 landed one source commit: `a70c0be`, rustfmt-only. Every earlier tick had skipped `rustfmt
--check`, so this was the first formatting audit of the 15 unpushed commits. It is not a CI gate — the
baseline `@{u}` is itself unformatted (`tests/integration.rs` 230 diffs, `compression/mod.rs` 17,
`chat_core.rs` 3) — but one of my lines was the one deviation above baseline: the post-translation
`crate::compression::apply` call at `chat_core.rs:2938`, hand-wrapped across four lines. Collapsed to
rustfmt's two-line form; `chat_core.rs` is back to the baseline's 3 pre-existing diffs, and
`tests/integration.rs` stayed 230→230 and `mod.rs` 17→17, so no other added line needs touching.
`git diff --check` clean. Still idles: no `or-agent.sock`, so no agent can start.

Tick 75 changed no source and closed nothing new — it re-derived the tick-72 "all ten done" claim from
the artefacts instead of the card states, by grepping each spec-only report's proposed identifiers
against `src/`+`tests/`. Three looked open on the first pass (`rewrite_multipart_model`,
`normalize_audio_mime_type`, `collapse_messages_to_plain_string`) and all three are false negatives: the
code landed under different names — `rewrite_multipart_field` (`chat.rs:707`), `gemini_media_to_open_ai`
(`translate/helpers.rs:217`), `requires_plain_string_content` (`chat_core.rs:164`). `pi-schema` went into
`translate/helpers.rs` as `schema_coercion_tests` rather than the `schema_coercion.rs` module its spec
asked for. Nothing to harvest.

Tick 73 changed no source. Its one finding is a correction: wave-sqlite was described in ticks 69–72 as
"waiting on the manual `Cargo.toml` approval", but `catchup/wave-sqlite/TASK.md:6` already carries that
approval in-brief. The real gate is the missing worker runtime (`/run/user/1000/or-agent.sock`), so the
unblock is restarting the pi bridge — not a dependency decision. Details under Blockers.

**Nothing dispatchable remains.** The one open item from ticks 69–71 — the integration test asserting the
two-segment `x-omniroute-compression` header — landed mid-sweep as `c3e9bd6` (00:35Z): +68 lines in
`tests/integration.rs`, `post_translation_compression_reports_both_stages_in_the_header`, driving a
request through the mock upstream. Every spec checkbox on the wave-xlate lane is now code. **CI owes a
build to `1e49c2b` and `c3e9bd6`.**

Tick 72 itself was an idle sweep: nothing live (all `or3-*`/`or5-*` containers exited 3–4 days ago, no
`/run/user/1000/or-agent.sock`), all ten map cards' code verified present in-tree, no `src/` edit, no
source commit. One new finding is recorded below under Blockers: the `deepseek-web` and `schema-coerce`
queue reports claim a port but their patches are 0 bytes and their symbols are absent from the tree, so
that code is lost rather than harvestable.

## Done

**Gap 4 — post-translation compression: LANDED** (`1e49c2b`). The last dispatchable translator gap is
closed in production code, not just spec'd.

- Call site: a second `crate::compression::apply` between `translate_request_body` and
  `clamp_output_tokens` in `try_candidate` (`chat_core.rs:2941`), so the clamp still sees the final body.
- Gate (`post_translation_gate(inbound, wire)`): target ∈ {Claude, OpenAI, OpenAIResponses} and not the
  Claude→Claude identity pair. A Responses target is admitted deliberately — it lands in `apply`'s
  documented "no `messages` array" no-op (`lite; source=skipped`).
- Divergence, recorded in the commit body: upstream's `omniglyphSelected` half of the gate has no fork
  analogue (modes are `off/lite/standard/aggressive/ultra/rtk/lrc`; `mod.rs:3-5` puts omniglyph and
  stacked pipelines out of scope). The **mechanism** is ported instead, gated on the fork's own
  `resolve_mode` — which `apply` performs internally, so the mode is resolved once per attempt.
- Accounting: `PostTx { tokens_saved, header }` rides on `TryResult::Responded`; savings are **added** to
  the pre-translation count in the request log, OR-ed into `compressed:`, and the stage header is
  `; `-joined (never replaced) onto `x-omniroute-compression` by `join_compression_meta`.
- A win is swapped in only when `compressed_tokens < original_tokens`; anything else leaves the
  translated body byte-identical, which is what keeps the provider-side prompt cache warm.
- Tests: 2 in `compression::tests`, 3 in a new `core::chat_core::post_translation_tests`.
  `catchup/wave-xlate/TASK.md` §Gap 4 checkboxes are now `[x]` with the evidence inline.

Also this tick: the orphaned `src/` WIP from the session that stopped at 19:54Z was reviewed and landed.
Its own `resolve_mode(...)` probe was dropped — `apply` is its own no-op on `off`, so the probe resolved
the mode twice and admitted bodies the pre-translation stage had already measured. That resolves tick 69's
"gate is broader than upstream" flag instead of documenting it.

## Remaining

- **CI must verify `c3e9bd6` and `1e49c2b`.** No local cargo ran (project rule, 96% `/home`). What was
  checked locally on the new test: `git diff --check` clean, the file compiles-by-read against the existing
  `Seen` recorder and mock-route helpers, and the assertion targets the `; `-joined header that
  `join_compression_meta` produces.
- **Gap 3 (deepseek-web)** stays blocked: catalog entry only (`providers.json:1371`), no executor or
  translator lane. Provider-lane task, not a translator task.
- **Wave SQLite's gate is the agent runtime, not an approval.** The `sqlx` exception (`Cargo.toml` +
  `Cargo.lock`, same commit, 0.9.1) is already written into `catchup/wave-sqlite/TASK.md:6`. What stops
  the wave is that no container can start: `/run/user/1000/or-agent.sock` is absent, so `run-task.sh`
  aborts instantly. Restart the pi bridge and the wave is dispatchable as-is.
- **Wave routing** is the interactive session's, not this driver's.

## Commits

- `1e49c2b` catchup(xlate): post-translation compression stage (Gap 4, chatCore.ts:2650)
- this tick: docs-only (`catchup/STATE.md`, `catchup/OVERNIGHT.md`, `catchup/wave-xlate/TASK.md`)
- `7b0adf7` docs(catchup): tick 70 — static review of the live Gap 4 WIP, no src/ touched
- `d23be5c` catchup(combos): per-step active hours from the system TZif database

## Blockers

- **No agent can be dispatched.** `/run/user/1000/or-agent.sock` does not exist and every `or3-*`
  container is long exited (3–4 days). No relaunch is possible, and none is needed: no card has work left
  and no queue task has a usable unharvested report.
- **Two out-of-map reports claim a port that no longer exists.** `catchup/queue/deepseek-web/out/REPORT.md`
  and `catchup/queue/schema-coerce/out/REPORT.md` both open with "## Ported", but each `out/result.patch`
  is 0 bytes and `grep -rn bind_deepseek_web_tools src tests` returns nothing. The code lived only in the
  worker container. Re-doing either means reimplementing from a 2 KB summary — a fresh worker task, not a
  harvest. Parked (tick 72).
- `catchup/queue/post-tx-compress/out/REPORT.md` is a **BLOCKED** report with no code — the pi worker
  declined the task because the fork has no OmniGlyph callback to inject. It is superseded by `1e49c2b`;
  do not hand it to another worker.
- Local `cargo` is not run by this driver (project rule: build/test on GitHub Actions). This tick did
  change `src/`, so the build claim is explicitly **owed to CI**.
- `/home` was at 96% (6.2 GB free) with no cached `CARGO_TARGET_DIR`, and `/tmp` is tmpfs (5.7 GB, 4 GB
  RAM available) — a local `cargo check` would compete with the live `:20128` instance for RAM and risk
  filling `/home`. CI is the only safe verifier; the build claim is owed to `1e49c2b` and `c3e9bd6`.
- Verified at tick 74: `restore-lost-tests` is genuinely done — both collateral tests are back in
  `tests/integration.rs:4174` and `:4264`, so that card's `done` is not premature.
