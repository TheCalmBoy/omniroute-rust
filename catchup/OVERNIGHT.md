# Overnight — OmniRoute Rust catch-up

2026-12-07, tick 40. Branch `catchup/main`, HEAD `9fb3b2c`.

## Done

All five live gap workers are closed and CI-verified; the queue has no open implementation work.

| Task | Card | Landed by |
|---|---|---|
| pi-audio | `t_c0609d74` | `73e0d7a` — `/v1/audio/translations` rewrites the multipart `model` part to the native id (`src/server/chat.rs:451-471`), keeps the boundary byte-identical, adds the `file` check |
| pi-maxtokens | `t_c4822b8b` | `36cc20b` + `40420b8` — `adjust_max_tokens` (:67), `fit_thinking_to_max_tokens` (:91), `coerce_output_tokens` (:133) in `src/translate/helpers.rs` |
| pi-schema | `t_1ff52838` | `40420b8` — `schemaCoercion` in `schema_guard.rs:423/545/631` |
| pi-plain-content | `t_c5fb5f8a` | in-tree `requiresPlainStringContent` gate at `src/translate/responses.rs:277` |
| pi-xlate-media | `t_d6193ae1` | `956f14a` — media parts both directions in the gemini translator |
| or-model-failures | `t_a9e1803d` | `4e84a17` — OpenRouter capability 404 no longer cools provider/model |
| restore-lost-tests | `t_1696f43f` | `a49cbcc` — restores two integration tests lost in `a68673d` |
| wire-egress | `t_5700e65a` | `8a552f7` — passthrough dispatches through the egress pool |
| settings-patch-ui | `t_c2a2bb6d` | `fb9eaf6` — `settings::patch_settings` wired at `src/server/mod.rs:110` |
| opencode-forensics | `t_fb2e0f72` | `a68673d` — free lane removal (−3,074 lines), `bun.rs` dropped in `03987d9` |

**New this tick:** `tests/compression_baseline.rs` (`daae3bd`) — goal #10's measured
compression modes against a deterministic corpus. Invariants only: no mode may grow the
token count, messages must survive, model untouched, `off` an exact no-op, and the
documented mode ordering (lite < aggressive < ultra) must hold. `--nocapture` prints
tokens / saved / savings / wire bytes / delta per mode. `cargo check --all-targets` clean.

## Blocked / not actionable

- **post-tx-compress** — `applyPostTranslationCompression` delegates to an injected
  `runPostTranslationCompression` that upstream itself never defines. There is no OmniGlyph
  transform to port. The safe half (`select_post_translation_compression_body`) is in
  `helpers.rs:175-185`; the rest is a spec gap, not a code gap.
- **deepseek-web** — deliberately withdrawn by `5a2b578`: upstream binds only inside the
  `deepseek-web` executor, which this fork does not have. Parked in `catchup/parked/`.
  Re-dispatching would reintroduce E0583.

## Not done (deliberate)

- No push beyond what tick 39 already did; DECISION 2 (origin push) was lifted at tick 39
  and catchup/main is at `9fb3b2c` with 116 commits ahead of the stale `origin/main`.
- No local cargo beyond a single `cargo check` (target dir
  `/home/pedi/.hermes/cache/targets/autopilot`). No build, no test run, no release.
- Live OmniRoute on 20128 untouched — read-only probes only.
- `catchup/launch-pi*.sh`, `catchup/sandbox/`, `catchup/parked/`, `catchup/wave-uiprune/`,
  `catchup/run-codex-gap.sh` stay untracked: host paths, Pi image tag and
  `models.json` key plumbing must not enter the public repo.
- `docs/research/` and `docs/superpowers/` untouched.
