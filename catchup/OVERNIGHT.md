# Overnight — OmniRoute Rust catch-up

Updated 2026-12-10 21:15Z (tick 69, cron driver). Branch `catchup/main`, HEAD `d23be5c`, nothing
pushed (DECISION 2: HOLD).

## Done

The two assigned deliverables are **written and reviewed**, which is the stop condition. This tick was
the review, and it found real drift:

- `catchup/wave-sqlite/TASK.md` — **40,939 B** (cap 40,960; 21 B headroom). Re-verified against the
  upstream clone at `e5853e43`: 268 `.sql` under `src/lib/db/migrations/`, §3's row sizes match
  byte-for-byte (001 226 L/6,420 B; 008 65/3,433; 020 16/369), zero PostgreSQL markers in 001–020.
  Added §11-E: `isSchemaAlreadyApplied` (`migrationRunner.ts:506`, called `:1300`) guards **six**
  versions (003, 005, 007, 009, 012, 018 — not the three that collide), and `sqlx` 0.9.1 is confirmed
  on crates.io as `max_version` with `rust_version = 1.94.0` resolving against CI's `stable` pin.
- `catchup/wave-xlate/TASK.md` — **20.2 KB**. Seven line anchors re-derived at `d23be5c` after the
  combos schedule commit shifted `chat_core.rs` +13 (`2913→2926`, `2889→2926`, `2855→2868`,
  `2882→2895`, `1594→1607`, `mod.rs:375→476`, token paths `→ 769/1033/1110/1317`). Corrected the
  `deepseek-web` claim: the catalog entry exists (`providers.json:1371`, `web-cookie`, `risk: true`),
  the Rust executor does not. `postTranslationCompression.ts` is 136 L / 5,589 B (not 118 L); gate
  quoted verbatim from `chatCore.ts:1893-1906`.

## Remaining

- **Gap 4 (post-translation compression)** is the only dispatchable translator gap, but the premise
  needed correcting this tick: the fork's engine is **not** OmniGlyph (`mod.rs:3-5` marks *"stacked
  pipelines and omniglyph"* out of scope; modes are `off/lite/standard/aggressive/ultra/rtk/lrc`).
  `apply()` is `mod.rs:460`, wired pre-translation at `chat_core.rs:644`. The brief now ports the
  **mechanism** — a second `apply()` between `translate_request_body` (`:2868`) and
  `clamp_output_tokens` (`:2895`), gated on the fork's own `resolve_mode(...) != CompressionMode::Off`
  (`:395`, already `pub`) plus the format half of the upstream gate — and says to record the divergence
  rather than invent an `OmniGlyph` variant the build cannot compress with.
- **Gap 3 (deepseek-web)** stays blocked: catalog entry only, no executor or translator lane.
  It is a provider-lane task, not a translator task.
- **Wave SQLite** needs the `Cargo.toml` exception reviewed by a human before dispatch (sqlx +
  `sqlite` feature, same commit as `Cargo.lock`).
- `catchup/wave-routing/TASK.md` is being implemented by the interactive session, not by this driver.

## Commits

- this tick: docs-only (`catchup/STATE.md`, `catchup/REPORT.md`, `catchup/OVERNIGHT.md`, both
  `TASK.md` files) — see `git log -1`
- `d23be5c` catchup(combos): per-step active hours from the system TZif database (targetSchedule.ts,
  endpointCapabilities.ts@v3.8.55)
- `a4b0dfc` docs(catchup): tick 68 — idle sweep, all ten cards re-verified by read

## Blockers

- **No agent can be dispatched.** `/run/user/1000/or-agent.sock` does not exist and every `or3-*`
  container is long exited.
- Local `cargo` is not run by this driver (project rule: build/test on GitHub Actions). This tick
  changed markdown only, so no build claim is owed.
- `src/` was clean when this tick started (`git status --porcelain -- src/ tests/ Cargo.toml` empty at
  `d23be5c`). **It did not stay clean:** the interactive session began implementing Gap 4 while this
  tick ran (`M src/core/chat_core.rs`, +101/−9: a `post_translation_gate(inbound, wire)` predicate, a
  `PostTx { tokens_saved, header }` carried on `TryResult::Responded`, and a `join_compression_meta`
  that `; `-joins stage headers). That work is that session's to commit — this driver touched no
  `src/` file. Consequence: **do not dispatch a Gap 4 worker until that WIP lands or is dropped**, or
  the two will collide in the same functions. The WIP also shifted `chat_core.rs` again
  (`compression::apply` pre-tx is at `:690` in the working tree, `:644` at HEAD) — another reason the
  briefs say re-grep the symbol. By the final check the WIP had spread to `src/compression/mod.rs` as
  well — so the live session is actively closing Gap 4 in both files the brief points at.
