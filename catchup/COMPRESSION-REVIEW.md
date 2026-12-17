# Compression engines: review, benchmark, preset recommendations

Date: 2026-12-18. Base: `catchup/main` 282ec54. Author: eris (integrator review
requested by Pedro; dashboard presets are Eli's UI slice in PR #39/#40).

Benchmark harness: `examples/compression_bench.rs` (release build, synthetic
deterministic corpus, 6 scenarios, 77,255 estimated tokens, 37 exact-substring
canaries). Tokens are the repo estimator (UTF-16 chars/4 over compact JSON) —
relative comparisons are sound, absolute counts are approximate. Canary
preservation is a fidelity floor: it penalizes paraphrase, so it understates
semantic fidelity for prose engines and is exact for identifiers/numbers/code.

## Scores (aggregate benchmark)

| engine | reduction | canary | latency (6 bodies) | verdict |
|---|---:|---:|---:|---|
| off | 0% | 100% | 0.2ms | baseline |
| lite | 15.6% | 81% | 2.6ms | blunt: head-truncates tool results >2000 chars, breaks JSON, loses tail errors |
| standard/caveman lite (user) | 1.6% | 100% | 71ms | safe, near-useless on agent traffic, slow |
| caveman full (user+assistant) | 5.4% | 78% | 151ms | hedging/contrast removal flips meaning; 17x LRC latency |
| aggressive | 34.8% | 62% | 120ms | extractive summarizer destroys facts/code; not idempotent |
| ultra (rate .5) | 13.3% | 68% | 45ms | rate knob inert at defaults; kills fact canaries, breaks embedded JSON |
| rtk (40 lines) | 8.9% | 97% | 2.5ms | safe cheap tool-output cap; document-like reads skipped |
| lrc-conservative | 12.1% | 97% | 5.5ms | bucket-aware, fail-open gates |
| lrc-balanced | 30.1% | 97% | 9ms | best general default for agent traffic |
| lrc-aggressive | 28.2% | 100% | 9ms | best fidelity-adjusted; non-monotonic vs balanced (schema stub vs spec) |
| lrc-extreme | 29.7% | 92% | 10ms | MCP namespace prune can make tools uncallable |

Per-scenario: LRC dominates tool-logs (68.8% @100% canary) and schema-heavy
prefixes (42.5%), does 0% on long-chat/RAG prose and 5.2% on JSON data.
Aggressive/lite get 65-84% on JSON/RAG only by destroying canaries.
No pipeline beats LRC on fidelity-adjusted terms; lite->lrc-balanced is
44.4% @78% canary, aggressive->lrc 60% @60% — raw-token wins, fidelity losses.
Order matters: blunt-first (lite/ultra) destroys structure before protective
stages see it.

## Rubric (1-5, evidence-based)

| engine | savings | fidelity | safety | speed | cache impact | complexity |
|---|---:|---:|---:|---:|---:|---:|
| lite | 3 | 2 | 2 | 5 | 2 | 5 |
| caveman | 1 | 2 | 2 | 1 | 2 | 3 |
| rtk | 2 | 4 | 4 | 5 | 3 | 5 |
| aggressive | 4 | 1 | 1 | 2 | 1 | 2 |
| ultra | 3 | 1 | 1 | 3 | 1 | 3 |
| lrc | 4 | 5 | 4 | 5 | 3 | 2 |

Cache impact is poor everywhere by construction: rewriting history breaks the
exact-prefix cache at the first changed byte, and several engines render a
message differently as it ages (last-user protection, LRC recent-turns window,
auto-trigger flips). With provider cache reads at ~0.1x price, compressing
already-cached history can lose money. Compress fresh tool output before its
first cache write, deterministically and idempotently, then freeze the bytes;
or compress only after the cache breakpoint. LRC's deterministic/idempotent
design is closest to this; caveman/ultra/aggressive re-rendering is worst.

## Recommended presets (for Eli's dashboard wiring)

Backend today runs ONE mode; stacked engine sets in the UI do not execute yet.
Presets should map to these single-mode settings until stacking is live:

- **Conservative** (default-safe): `lrc` profile `conservative`. 12% @97%.
- **Balanced** (recommended default for agent/tool traffic): `lrc` profile
  `balanced`. 30% @97%, 9ms.
- **Coding**: `lrc` profile `aggressive` (100% canary in bench) — never
  caveman/ultra/aggressive on code; their code canaries were 0-3/4.
- **Chat/prose**: `standard` caveman-lite, roles user+assistant only if the
  user opts in; expect ~5% and meaning drift at full intensity. LRC does
  nothing for prose history.
- **Max savings** (explicit opt-in, lossy warning): `lrc` profile `extreme`
  or pipeline aggressive->lrc once stacking exists (60% @60% canary — label
  it destructive).
- **Tool-logs only**: `rtk` max_lines 40 (8.9% @97%, 2.5ms) when LRC is too much.
- Deprecate as presets: `lite` (blunt truncation), `ultra` (inert rate knob,
  fact destruction), `aggressive` summarizer (catastrophic on long messages).

## Bugs fixed in this PR

1. Aggressive caveman fallback compressed the system prompt despite
   `preserve_system_prompt=true` (hardcoded roles incl. system).
2. Non-array `messages` was replaced with `[]` by lite/caveman/ultra/
   aggressive/rtk; now shape-skipped like Responses bodies.
3. `lrc:<profile>` header clobbered the preset's filter with the configured
   one, so `lrc:extreme` != extreme profile.

## Known issues filed (not fixed here)

- Double application pre+post translation compounds ultra/caveman/rtk;
  only LRC/aggressive markers make it idempotent.
- Lite duplicate removal compares role+content only: identical tool results
  with different `tool_call_id`s break call/result pairing.
- LRC dump: default-on toggle, no default dir (nothing dumped); with a dir,
  writes all old tool results in plaintext pre-filter. Reversibility nominal.
- LRC schema `spec` removes `additionalProperties` (breaks OpenAI strict
  tools); `prune` drops unused `mcp__*` namespaces (uncallable later).
- LRC filter default 1500-char budget is very aggressive; knobs not exposed
  in config/dashboard. NDJSON marker not recognised by `is_marked`
  (re-compresses). `recent_turns=0` protects everything.
- Caveman preservation gaps: unfenced code/JSON/tables/relative paths;
  vacuous preservation tests (single message = protected last user).
- Ultra `developer` role unprotected; segment seams lose spacing.
- Dead dashboard Settings compression surface (`compression_defaults`
  unread by chat path) with wrong ultra help text.
- POST /v1/compression cannot set compress_roles/skip_rules/aggressive
  knobs; toml/env values unvalidated (`rtk_max_lines=0` elides everything).
- Estimator chars/4 undercounts CJK/code/JSON; drives auto-trigger and
  never-worse gate.

## Alternatives researched

- **Adopt architecture, not stack**: Headroom-style deterministic
  content-routed compression (JSON compaction, log templating/Drain,
  diff/search trimming, reversible originals, live-zone-only edits).
  LRC is already this shape; extend it: JSON minify/tabular encoding for
  uniform arrays (lossless, -30-60% on pretty JSON), Drain-lite log
  templating (60-90% on repetitive logs), exact-hash dedup across turns.
- **Provider-native**: Anthropic context editing/compaction and OpenAI
  `responses.compact()` passthrough + cache breakpoint policy beat
  reimplemented summarization. Summarization only at high watermark.
- **Reject in-process ML**: LLMLingua/LongLLMLingua/Selective Context need
  7B-class scorers; LLMLingua-2 int8 weights alone ~112-579MB break the
  150MB RSS budget and scored 54% vs 62% uncompressed on a coding-agent
  subset. Only plausible ML: OpenProvence-xsmall-class (30M, MIT) sentence
  pruner, feature-flagged, RAG/prose only, after RSS/latency validation.
- Soft-token/KV compression is closed-API incompatible. Categorically out.

Sources: llmlingua.com, arxiv.org/html/2310.06839 (LongLLMLingua),
arxiv.org/html/2310.06201 (Selective Context), arxiv.org/html/2310.04408
(RECOMP), arxiv.org/html/2601.16746v1 (SWE-Pruner), github.com/headroomlabs-ai/headroom,
platform.claude.com/docs prompt-caching + pricing,
developers.openai.com cookbook prompt_caching_201, logpare.com/docs.
