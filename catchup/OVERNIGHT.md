# Overnight — OmniRoute Rust catch-up

Updated 2026-12-11 00:23Z (tick 72, cron orchestrator). Branch `catchup/main`, HEAD `d0ea31a`, nothing
pushed (DECISION 2: HOLD). Ten kanban cards: all `done`. No agent is live and none can be dispatched.

Tick 72 was an idle sweep: nothing live (all `or3-*`/`or5-*` containers exited 3–4 days ago, no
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

- **Integration test for the post-tx stage.** The spec checkbox "both verified by an integration test" is
  only half met: the unit tests pin the gate, the meta join and the win accounting, but nothing drives a
  request through the mock upstream in `tests/integration.rs` and asserts the two-segment
  `x-omniroute-compression` header. That file already has the pieces (a `Seen` body recorder per mock
  route); this is the next dispatchable item and needs a build, so it wants a worker with CI access, not
  this driver.
- **CI must verify `1e49c2b`.** No local cargo ran (project rule). What was checked locally: `rustfmt`
  parses both files, `git diff --check` clean, exactly one new production `compression::apply` call site
  outside `src/compression/`, and every changed symbol checked by read (`estimate_body_tokens -> i64`,
  `resolve_mode -> (CompressionMode, PlanSource)`, `CompressionStats.original_tokens: i64`,
  `state.compression_config: RwLock<CompressionConfig>`, `TryResult::Responded` one match arm + five
  construction sites).
- **Gap 3 (deepseek-web)** stays blocked: catalog entry only (`providers.json:1371`), no executor or
  translator lane. Provider-lane task, not a translator task.
- **Wave SQLite** needs a human to approve the `Cargo.toml` exception (sqlx + `sqlite` feature, same
  commit as `Cargo.lock`) before dispatch.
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
- `/home` was at 96% (6.7 GB free) with no cached `CARGO_TARGET_DIR`; a cold local build was not worth the
  disk risk on a machine running the production instance on `:20128`.
