# TASK: translator gaps (Phase 4) — 4 of 5 closed, Gap 2 schema landed but UNWIRED

Repo: `omniroute-rust`, branch `catchup/main`. Upstream pin: EDGE
`e5853e435d2c3f613ef20f7d983e14bf0c318ac8` (`catchup/UPSTREAM_PIN.json`, frozen).
This is the worker spec — do NOT implement in this tick.

## Status at 2026-12-10T04:55+0330

Four of the five original gaps are closed. Three shipped: media parts (`956f14a`), maxTokens (`36cc20b`), audio (`73e0d7a`, superseded). Two blocked upstream, not fork work: deepseek web (no lane in this fork) and post-translation compression (no transform upstream either). The fifth — schema (`76614f1`) — has all 7 functions and 32 tests in the tree but **is not reached by any production path**; the remaining work is §1.1 (4 call sites, ~15 lines).

| # | Gap | Status | Evidence |
|---|---|---|---|
| 1 | media parts | **SHIPPED** | `956f14a`; `src/translate/helpers.rs:196-387` (media_data / gemini_media_to_open_ai, 688-line file) |
| 2 | maxTokens | **SHIPPED** | `helpers.rs:29-191` (`provider_max_tokens`, `adjust_max_tokens`, `fit_thinking_to_max_tokens`), 19 inline `#[test]`s at `:441`+ |
| 2 | schema | **PARTIAL** | `76614f1` landed the 7 fns in `src/translate/schema_guard.rs` + 8 fixtures (`schema_guard_tests.rs`, 684 L / 32 tests). **Not wired:** `76614f1` touched only those 2 files; `src/core/chat_core.rs:2883` still calls the pre-format `normalize_request_tool_schemas_in_place`, so `normalize_request_for_wire_in_place` has **0 production callers** (tests only: `schema_guard_tests.rs:64x`). `sanitize_tool_id` likewise has **0 callers anywhere** — `openai_claude.rs:346` and `:544` still emit raw `tc.get("id")`. See §1.1. |
| 3 | deepseek web | **BLOCKED** | no `deepseek-web` lane |
| 4 | post-tx compression | **BLOCKED** | transform absent (`open-sse/services/compression/*` only; no fork transform) |
| 5 | audio | **SUPERSEDED** | `73e0d7a`; `src/server/chat.rs:451-471` (`passthrough_audio_translations` rewrites `model` to the native id; passthrough macros at `:483-493`) |

Do not re-open a shipped gap. `wave-xlate/TASK.md` has no size cap; it is the closing spec for Gap 2 schema, rewritten after correcting the scope gate and the sha of the audio shipping commit. Schema is the one gap with work left (§1.1).

Note: the 7 fixtures go in `src/translate/schema_guard_tests.rs`, which exists (684 L, registered as `mod schema_guard_tests;` at `mod.rs:17`) — the worker appends to it, it does not create it.

---

## Hard rules (apply to every gap)

- NO new crates in `Cargo.toml`. NO `unsafe`. NO `build.rs`. NO `.github/` edits.
- NO dependency bumps. Keep `Cargo.toml` untouched.
- `serde_json` is the only JSON library; `fancy-regex` is available.
- Upstream reads: `~/work/upstream/open-sse/translator/**` at EDGE `e5853e43` (read-only).
- Reference shard: `catchup/shards2/xlate-codex/out/shard.json` (94 entries).
- Schema gap (this task) extends the **existing** `schema_guard` module — it is already
  registered in `src/translate/mod.rs`; it adds no new module. A later gap (compression)
  would add a new private module + `#[cfg(test)] mod x_tests;` in `mod.rs`.
- **Tests go in separate `*_tests.rs` files, not inline.** `#[cfg(test)] mod x;` must be
  registered in `mod.rs`. For this task the target file is the existing
  `src/translate/schema_guard_tests.rs` (already registered at `mod.rs:16`) — append, do
  not duplicate the mod.
- `pub(crate)` if only `chat_core` consumes it; `pub` otherwise.
- **Do NOT run cargo/clippy locally.**
- **Do NOT gate on `cargo clippy --all-targets -- -D warnings`** (pre-existing warnings exist).

---

## §1 Gap 2 — schema coercion (functions landed, WIRING OPEN)

Upstream: `open-sse/translator/helpers/schemaCoercion.ts` @ `e5853e43` — **820 lines, 18 `export` items**.
Fork's `src/translate/schema_guard.rs` (1,140 lines) mirrors 8 of them.

### Provider contract

| Behaviour | Contract source | The rejection it prevents |
|---|---|---|
| drop `pattern` with lookaround `(?=`, `(?!`, `(?<=`, `(?<!` | `schemaCoercion.ts:32-38`, fix 9router#1556 | OpenAI/Codex Responses API: `"Invalid JSON schema: regex lookaround is not supported."` |
| drop `pattern` with `\\p{…}` / `\\P{…}` | `schemaCoercion.ts:40-45`, fix 9router#3922 | Codex backend: `"'\\p{Cc}' is not a 'regex.'"` |
| numeric-string → number (`minimum: "5"`) | `:626-633`, comment: "Anthropic rejects the string form" | Anthropic 400 on a valid-to-everyone-else schema |
| nullable-union sentinel on optional enum / plain string | `:388-403` (#7023), `:426-448`; response-side counterpart `src/translate/responses.rs:85-116` (`hasOmissionSentinel`, `isDroppableNullEntry`) | Responses strict mode forces every optional property into `required`. |
| `stripInvalidSchemaConstructs` placeholder repair (`"[MaxDepth]"` → `{}`), indexed-object→array | `:601-611`, `:612-614`, `:616-705` | `SCHEMA_PLACEHOLDER_PATTERN` `^\[(?:MaxDepth\|Truncated\|Circular\|Object\|Array)\]$` is a lossy marker. |
| id sanitisation | `:522-526`; consumers `src/translate/openai_claude.rs:765/772`, `src/translate/openai_claude.rs:781/806` | Anthropic `tool_use.id` accepts `[a-zA-Z0-9_-]` only |
| empty `reasoning_content` for tool calls | `:528-549` + `src/translate/reasoningCache.ts:88-126` | DeepSeek/Kimi reject replayed tool-call turns with no reasoning field. |

**Status of this section:** everything below was written when the 7 functions were absent. They
now exist (see §1.1) and their unit tests pass; what is missing is the call site. Read §1.1
first — it is the only remaining work in this file.

**Scope gate + order (load-bearing):** `open-sse/translator/index.ts:824-843` fixes the
sequence: string-sentinels run **before** `coerceToolSchemas`, enum-sentinels **after**
`sanitizeToolDescriptions`, and both only when `targetFormat === OPENAI_RESPONSES`; the
empty-reasoning injection runs only when `targetFormat === OPENAI` **and**
`!requiresExplicitReasoningReplay`. The fork invokes
`schema_guard::normalize_request_tool_schemas_in_place` at `src/core/chat_core.rs:2883`
(the same pre-serialisation pass), but that function takes no format argument and fuses
coerce+sanitize. The format-aware entry point `normalize_request_for_wire_in_place` now exists
(`schema_guard.rs:1107`) — it just is not called yet; §1.1 is the one-line fix. `requiresReasoningReplay` is defined in
`open-sse/services/reasoningCache.ts` (`REASONING_REPLAY_PROVIDERS` +
`REASONING_REPLAY_MODEL_PATTERNS`); the fork ported it as `REASONING_REPLAY_PROVIDERS` at
`schema_guard.rs:978`.

### The 7 functions — LANDED in `76614f1` (do not rewrite)

All seven exist once each in `src/translate/schema_guard.rs`; the 7 fixtures above exist in
`schema_guard_tests.rs` (684 L, 32 `#[test]`s). `schema_guard.rs` is now 1,140 L.

1. `inject_optional_enum_omission_sentinel` — `:804`. 2. `..._enum_omission_for_tools` — `:834`.
3. `inject_optional_string_omission_sentinel` — `:871`. 4. `..._string_omission_for_tools` — `:904`.
5. `sanitize_tool_descriptions` — `:945`. 6. `sanitize_tool_id` — `:956`.
7. `inject_empty_reasoning_content_for_tool_calls` — `:1059`.
Format-aware entry point: `normalize_request_for_wire_in_place` — `:1107`
(`body, responses_wire, openai_wire, provider, model`).

### §1.1 WIRED (3097047 + 6d10509 + tick 61) — all five call sites landed

`3097047`, `6d10509` and the tick-61 streaming fix closed this section. What shipped differs
from the plan in one load-bearing way, recorded here so a later pass does not "restore" the bug:

- `chat_core.rs:2889` calls `normalize_request_for_wire_in_place(&mut upstream_body,
  wire_format == ProvFormat::OpenAIResponses, wire_format == ProvFormat::OpenAI,
  &cand.provider, &cand.model)`, exactly as item 1 specified.
- `openai_claude.rs:363` (response) sanitises `tool_use.id` with `sanitize_tool_id`, which mints
  `tool_<uuid>` for an absent id — upstream does the same (`responseTranslator.ts:938-944`).
- **The pair, not just the two ids:** `openai_claude.rs:535` (`tool_result.tool_use_id`) and
  `:565` (`tool_use.id`, request path) both go through one helper, `claude_wire_tool_id` (defined
  `:11`). Upstream rewrites *both* sides (`claudeHelper.ts:762-775`); sanitising only the tool_use
  side makes `call.abc:123` become `call_abc_123` while its result keeps the raw id, and Anthropic
  rejects the history with `unexpected tool_use_id`. The helper also passes an absent/empty id
  through unchanged — minting one there would name a call that never happened.
- **The fifth site was the streaming path** — `stream.rs:142` (`content_block_start` for a streamed
  `tool_use`) still emitted the raw chunk id, or the constant `toolu_0` when the id was absent, which
  also made two id-less calls in one turn collide on one id. It now goes through `sanitize_tool_id`,
  matching upstream `createToolCallEntry` (`response/openai-to-claude.ts:217-219`).
- Tests: `replay_keeps_one_sanitised_id_for_the_call_and_its_result`,
  `response_tool_use_ids_are_anthropic_safe_even_when_absent`,
  `streamed_tool_ids_are_anthropic_safe_and_never_collide`.

Known residual (not a regression, same as upstream's simpler path): a streamed call whose id only
arrives in a *later* chunk keeps the minted id for that block — upstream's `adoptToolCallIdentity`
(`:236-246`) replaces it before the block start. The fork emits the block on first sight of the
index, so adoption would need block-start deferral; separate task.

Original plan, kept for the record:

1. `src/core/chat_core.rs:2883` — replace the 1-arg call with:
   `crate::translate::schema_guard::normalize_request_for_wire_in_place(&mut upstream_body, wire_format == ProvFormat::OpenAIResponses, wire_format == ProvFormat::OpenAI, &cand.provider, &cand.model);`
   All five inputs are already in scope in `try_candidate` (`wire_format` at `:2782`, `cand` throughout). Keep the shell-style inference: `normalize_request_tool_schemas_in_place` stays as the inner primitive; the new fn calls it.
2. `src/translate/openai_claude.rs:346` (OpenAI→Claude response) — `tc.get("id")` currently emits raw;
   wrap with `schema_guard::sanitize_tool_id(tc.get("id").and_then(|v| v.as_str()))`.
3. `src/translate/openai_claude.rs:544` (request-side tool_use blocks) — same wrap.
4. Leave `:181`/`:653` (`call_0`) alone: those are OpenAI-wire ids, upstream does not sanitise them.

Verify with `cargo test --lib` (expect 577+ passing, 32 in `schema_guard_tests`), then confirm by
grep that `normalize_request_for_wire_in_place` has exactly one call site outside `*_tests.rs`.

### Implementation notes (still valid)
- All logic stays in `schema_guard.rs`; no new module beyond `schema_guard_tests`.
- Do not add a second `include_str!` table.

---

## §2 Gap 3 — deepseek web tool binding (BLOCKED)

Upstream: `open-sse/translator/deepseekWebTools.ts`, `deepseekWebToolBinding.ts`.
**Blocker:** No `deepseek-web` provider/executor exists in this fork.
**Prerequisite:** Add `deepseek-web` lane as its own task.

---

## §3 Gap 4 — post-translation compression (BLOCKED)

Upstream: `open-sse/handlers/chatCore/postTranslationCompression.ts`.
**Blocker:** The transform itself is not yet defined in the fork.
**Prerequisite:** Define the OmniGlyph transform spec first.

---

## Done when

- [x] 7 fixtures exist in `src/translate/schema_guard_tests.rs` (32 tests total) — `76614f1`.
- [x] 7 functions exported from `schema_guard.rs` — `76614f1`.
- [x] `chat_core.rs:2889` calls `normalize_request_for_wire_in_place` with `wire_format` — `3097047`, CI green `48471595252`.
- [x] `sanitize_tool_id` / `claude_wire_tool_id` called at `openai_claude.rs:363`, `:535`, `:565` — `6d10509`, two pairing tests.
- [x] `stream.rs:142` sanitises the streamed `content_block_start` `tool_use.id` — tick 61, `streamed_tool_ids_are_anthropic_safe_and_never_collide`.
- [x] Local suite on the committed tree: 580 lib (+2), 13 backup_http, 46 integration, 0 failed.
- [x] `Cargo.toml`/`Cargo.lock` untouched; no `unsafe`; no `.github/` edit. CI green is the verification (no local cargo).

## Execution order

1. **§1 (Gap 2 schema)** — Highest value.
2. **§2 (Gap 3 deepseek)** — After `deepseek-web` lane lands.
3. **§3 (Gap 4 compression)** — After transform spec lands.
