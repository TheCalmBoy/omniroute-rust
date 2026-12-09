# TASK: close the remaining translator gaps (Phase 4) — SPEC, NOT IMPLEMENTED

Repo: `omniroute-rust`, branch `catchup/main`. Upstream pin: EDGE
`e5853e435d2c3f613ef20f7d983e14bf0c318ac8` (`catchup/UPSTREAM_PIN.json`, frozen).
This is the worker spec — do NOT implement in this tick.

## Status at 2026-12-08T08:20+0330 — the wave is now ONE task

Of the original 5 gaps, 2 are shipped, 1 is superseded, 1 is blocked on a missing
provider lane, 1 is blocked on a transform that does not exist — and the genuinely
open work is **7 functions and 7 fixtures** (Gap 2 schema). Do not dispatch a
multi-gap monolith; an agent handed five gaps does the cheapest one and rationalises
skipping four.

| # | Gap | Status | Evidence |
|---|---|---|---|
| 1 | media parts | **SHIPPED** | `956f14a`; `src/translate/helpers.rs:196-387` |
| 2 maxTokens | | **SHIPPED** | `helpers.rs:54-188`, 19 `#[test]`s in `helpers.rs` |
| 2 schema | **OPEN — this task** | 7 fns, 7 fixtures absent | see §1 |
| 3 deepseek web | **BLOCKED** — no `deepseek-web` lane | `catchup/parked/README.md` | see §2 |
| 4 post-tx compression | **BLOCKED** — transform absent | §3 | |
| 5 audio | **SUPERSEDED** | `73e0d7a` (`src/server/chat.rs:451-471`) | |

Do not re-open a shipped/superseded gap because it appears further down.

---

## Hard rules (apply to every gap)

- NO new crates in `Cargo.toml`. NO `unsafe`. NO `build.rs`. NO `.github/` edits.
- NO dependency bumps. Keep `Cargo.toml` untouched.
- `serde_json` is the only JSON library; `fancy-regex` is available.
- Upstream reads: `~/work/upstream/open-sse/translator/**` at EDGE `e5853e43…` (read-only).
- Reference shard: `catchup/shards2/xlate-codex/out/shard.json` (94 entries).
- Each gap = one new private module under `src/translate/`, registered in `src/translate/mod.rs`.
- **Tests go in separate `*_tests.rs` files, not inline.** `#[cfg(test)] mod x;` must be
  registered in `mod.rs` or `cargo test --lib translate::x` matches nothing and passes vacuously.
  Without the `#[cfg(test)]` attribute the file compiles into release and `--release` fails on unused code.
- `pub(crate)` if only `chat_core` consumes it; `pub` otherwise.
- **Do NOT run cargo/clippy locally** — the host runs no local cargo (Actions only). Local
  gates: `git diff --check` and `rustfmt --check` on touched files only (never `cargo fmt --all`).
- **Do NOT gate on `cargo clippy --all-targets -- -D warnings`** — the tree has pre-existing
  warnings, so it fails on a clean checkout. Judge "no new warnings" by diffing against the pre-existing set.

---

## §1 Gap 2 — schema coercion (THE OPEN WORK)

Upstream: `open-sse/translator/helpers/schemaCoercion.ts` @ `e5853e43` — **820 lines, 18 `export` items**.
Fork's `src/translate/schema_guard.rs` (673 lines) mirrors 8 of them.

### Provider contract — the citation a prior worker demanded (read before refusing)

`catchup/queue/schema-coerce/out/REPORT.md` declined regex removal, nullable-omission
sentinels and placeholder repair on the grounds that "no provider-specific validation
contract establishes which forms are safe to convert." That reasoning is correct in general
and does **not** apply to these seven functions. The contract is written in upstream's own
comments and error strings; every item below is a provider rejection, not a style preference:

| Behaviour | Contract source | The rejection it prevents |
|---|---|---|
| drop `pattern` with lookaround `(?=`, `(?!`, `(?<=`, `(?<!` | `schemaCoercion.ts:32-38`, fix 9router#1556 | OpenAI/Codex Responses API: `"Invalid JSON schema: regex lookaround is not supported."` IDE/SDK harnesses emit `^(?=.*@).+$` routinely |
| drop `pattern` with `\p{…}` / `\P{…}` | `schemaCoercion.ts:40-45`, fix 9router#3922 | Codex backend: `"'^\\p{Cc}$' is not a 'regex'."` |
| numeric-string → number (`minimum: "5"`) | `:626-633`, comment: "Anthropic rejects the string form" | Anthropic 400 on a valid-to-everyone-else schema |
| nullable-union sentinel on optional enum / plain string | `:388-403` (#7023), `:426-448`; response-side counterpart `response/openai-responses/pureHelpers.ts:85-116` (`hasOmissionSentinel`, `isDroppableNullEntry`) | Responses strict mode forces every optional property into `required`, so a model that wants to omit must emit a concrete value (e.g. `Agent.isolation:"remote"`). Widening to `null` + dropping it response-side is OpenAI's own documented idiom for this limitation |
| `stripInvalidSchemaConstructs` placeholder repair (`"[MaxDepth]"` → `{}`), indexed-object→array | `:601-611`, `:612-614`, `:616-705` | `SCHEMA_PLACEHOLDER_PATTERN` `^\[(?:MaxDepth\|Truncated\|Circular\|Object\|Array)\]$` is a serializer's lossy marker; calling it a schema makes the upstream 400. `enum: "[MaxDepth]"` is a string where an array is required |
| id sanitisation | `:522-526`; consumers `claudeHelper.ts:765/772`, `openai-to-claude.ts:781/806` | Anthropic `tool_use.id` accepts `[a-zA-Z0-9_-]` only |
| empty `reasoning_content` for tool calls | `:528-549` + `reasoningCache.ts:88-126` | DeepSeek/Kimi reject a replayed assistant tool-call turn with no reasoning field; **`deepseek-reasoner`/`deepseek-r1` are the inverse and must not be injected** |

**Scope gate the fork must reproduce:** upstream applies the two omission-sentinel injections
only when `targetFormat === FORMATS.OPENAI_RESPONSES` (`translator/index.ts:827-833`), and the
reasoning injection only when `targetFormat === FORMATS.OPENAI` and
`!requiresExplicitReasoningReplay` (`:837-843`). These are **not** whole-request passes. A
port that runs them unconditionally rewrites every provider's body. The fork's target format
is `ProvFormat` (`crate::registry::Format`, imported `chat_core.rs:10`); gate on
`ProvFormat::OpenAIResponses` / `ProvFormat::OpenAI` at the same seam where
`normalize_request_tool_schemas_in_place` is called (`chat_core.rs:2883`).

**This is the answer to the prior refusal, so do not re-derive it:** the contract is a set of
documented provider rejections with issue numbers and verbatim error text, not a guess about
what "should" be safe. Port the functions; do not add provider-specific pruning beyond them.


### Already present — do not port, do not write fixtures for

| # | Upstream export | Fork location |
|---|---|---|
| 1 | `coerceSchemaNumericFields` | `schema_guard.rs:283` (`coerce_schema_numeric_fields`, `:283-366`) |
| 2 | `stripInvalidRegexPatterns` | private `core/chat_core.rs:329` (`fn strip_invalid_regex_patterns`, called at `:334` and `:361`) — re-export/wrap, never re-implement. Its invalid-syntax half is `is_malformed_regex` at `:311` |
| 4 | `sanitizeToolDescription` | `schema_guard.rs:388` |
| 5 | `coerceToolSchemas` | `schema_guard.rs:423` |
| 6 | `hasRootLevelSchemaUnion` | `schema_guard.rs:525` (anyOf **and** oneOf **and** allOf) |
| 7 | `normalizeClaudeToolInputSchema` | `schema_guard.rs:545` |
| 8 | `sanitizeClaudeToolSchemas` (plural) | `schema_guard.rs:605`; maps `tools[*].input_schema`, not `parameters`; tools without it pass through unchanged (`:814`) |

Plus `helpers.rs:540 coerce_tool_schema` (recursive over `properties`/`patternProperties`/`definitions`/
`$defs`/`items`/`anyOf`/`oneOf`/`allOf`), wired at `gemini.rs:229` and `openai_claude.rs:91/601`.
And `is_malformed_regex` (`core/chat_core.rs:311`) — the invalid-syntax half of the regex rows.

Already-green tests that cover them: `schema_guard_tests.rs` (418 L, registered `mod.rs:17`,
24 `#[test]`s — I checked, it is 24, not 14) + `helpers.rs` (19 `#[test]`s, of which 17 are the
maxTokens block at `:389-533` and the rest the `coerce_tool_schema` fixture row plus media) = **43
schema/maxTokens/media tests across the two files**.

### Two non-rows

- **Row 16 `stripInvalidSchemaConstructs` is NOT a new export.** `coerce_schema_numeric_fields` `:283-366`
  already implements upstream `:616-705`'s body: `default` strip (`:290`), lookbehind/`\p{` drop
  (`:292-298`), numeric coercion (`:300-313`), opaque-object opening (`:361`, `keep_opaque_object_schemas_open`
  `:61-74`). The fork body is **84 lines against upstream's 90**, so the gap is a behaviour, not a
  fraction of the file: indexed-object→array. Upstream's helper is named **`coerceIndexedObjectToArray`**
  (`schemaCoercion.ts:601-611`, private `function`, not exported; called at `:635` inside
  `stripInvalidSchemaConstructs`' `ARRAY_SCHEMA_KEYS` branch) — there is **no**
  `coerceObjectToArray` anywhere in the upstream tree (grep: 0 hits). The fork has **no**
  equivalent anywhere under `src/` (verified 2026-12-08, 0 hits) and nothing in `:283-366`
  reorders an object into an array. That is the whole port — `default` strip and numeric
  coercion are already there. **Add the ~20-line helper inside that function, plus one fixture.**
  Do not create a new export for it.
  **Two prior drafts of this block are superseded by this tick's measurement:** (a) the symbol is
  `coerceIndexedObjectToArray` at `:601-611` — the earlier text said `coerceObjectToArray` at
  `:526-590`, which does not exist; the line was never read, so this block is the corrected
  version. Re-read the file before quoting any other range. (b) "The missing
  40%" contradicted the line counts (84 vs 90); the gap is one behaviour.
- **Row 17 `SCHEMA_SIZE_LIMIT_FIELDS` is a rename, not a port.** Upstream `:14-21` is the 6-element set
  `minLength, maxLength, minItems, maxItems, minProperties, maxProperties`. `SIZE_LIMIT_FIELDS` at
  `schema_guard.rs:39` is that identical set (`:39-44`, same six names, same order) — **verified by
  reading the array**, not inferred. Rename or alias, 2 lines. It is cosmetic: nothing in the codebase
  depends on the identifier, so a rename cannot regress behaviour.

**Row 18 is not a gap.** `sanitizeClaudeToolSchema` (singular) **does** exist upstream at
`:802` — it is the root-union flattener. The fork has the plural at `schema_guard.rs:605` and the
flattening at `:545` (`normalize_claude_tool_input_schema`), so the work is composing the two, which the
file already does. Treat it as a rename/confirm, not a port. It is not counted in the 7.

**Anchor corrections, all measured 2026-12-08 against `~/work/upstream` and this tree**
(the first two kill two wrong numbers that were already in the file):

1. `001_initial_schema.sql` declares **all six** columns at `:127-131`
   (`tokens_cache_read` 127, `tokens_cache_creation` 128, `tokens_reasoning` 129,
   `cache_source` 130, `request_type` 131). `requested_model` is at **`:120`**, *outside* that
   range. So `:127-131` is the exact set of columns that 007 and 018 re-add — but **001
   declares them**, so the range is *not* "absent from the file"; it is the set of columns that
   the three migrations would re-`ADD` on a schema where they already exist. (007 is 4 lines:
   header, one `ADD COLUMN`, one `CREATE INDEX`; 018 is 6 lines: header, three `ADD COLUMN` lines, blank.)
   The practical consequence is the §3.3 duplicate-column problem, not a schema gap.
2. `001:120` is correct for 009 — that is the column `009` adds and the only column in it.
3. The wire-in anchor in this spec (`schema_guard.rs:631` / `:657`) is **wrong as an ordering claim**
   and must not be used as a position map. Measured on 2026-12-08:
   `normalize_request_tool_schemas_in_place` is at **`:657`** and
   `normalize_claude_request_tool_schemas_in_place` is at **`:631`**, directly after
   `sanitize_claude_tool_schemas` at `:605`. Each individual line number is right; what is wrong is
   any text that treats "both sit below `:627`, one after the other, both directly after
   `normalize_request_tool_schemas(body) -> Value`" as a verified layout. **Re-grep all four
   definitions** (`sanitize_claude_tool_schemas`, the two `_in_place` functions,
   `normalize_request_tool_schemas`) before applying any patch, and match on the function names rather
   than on line numbers. The stable shape is: both `pub fn … _in_place(body: &mut Value) -> bool`,
   both after `:605`, both taking `&mut Value`.

**Row 16 is a real but self-contained item** — see below.

### The 7 functions to write (verified absent — 0 hits under `src/`, not just `src/translate/`)

1. `inject_optional_enum_omission_sentinel(schema: &Value) -> Value` — `:449`.
2. `inject_optional_enum_omission_for_tools(tools: &Value) -> Value` — `:466`.
3. `inject_optional_string_omission_sentinel(schema: &Value) -> Value` — `:480`.
4. `inject_optional_string_omission_for_tools(tools: &Value) -> Value` — `:497`.
5. `sanitize_tool_id(id: Option<&str>) -> String` — upstream `:522-526`: an empty/absent id, *or a
   sanitised id that came out empty*, returns
   `tool_<uuid4 with dashes→underscores>`; otherwise `id.replace(/[^a-zA-Z0-9_-]/g, "_")`. **There is no
   `slice(0, 64)` truncation** and there is no `call_` fallback. (The `call_` hits at
   `chat_core.rs:2026/2540/4057` are `format!("call_{index}")` fallbacks for *synthesising* ids, not
   sanitising incoming ones — they do not belong to this function.) 5 lines. Cheapest real win in the gap.
   If uuid4 is not in `Cargo.toml` yet, use any 128-bit random hex with dashes→underscores: only the
   shape is load-bearing, not the UUID library — but do not invent a determinism.
6. `sanitize_tool_descriptions(tools: &Value) -> Value` — bulk wrapper over the existing
   `sanitize_tool_description` (`:388`); 1 line plus a 2-line test. Behaviour already covered by
   `whole_body_pass_chains_both_steps` / `bodies_without_tools_are_returned_untouched`.
7. `inject_empty_reasoning_content_for_tool_calls(messages: &Value, provider: &str, model: &str) -> Value`
   — `:528-549`. **Three args are mandatory**, upstream `:528-549`. Port `requiresReasoningReplay`
   (`open-sse/services/reasoningCache.ts:88-126`) — it is a real predicate, not a heuristic to invent:
   interleaved `reasoning_content`→true, `reasoning_details`→false; then
   `K3_REASONING_REPLAY_MODEL_PATTERN`; then moonshot/kimi + native K2 pattern; **then
   `/deepseek-reasoner|/deepseek-r1/` → `false`** (DeepSeek's inverse contract — a blanket replay gate
   would corrupt exactly the free lane this fork runs); then `isDeepSeekReasoningModel`; then legacy
   fallback. A one-arg `fn(content)` or a blanket `true` injects empty `reasoning_content` into every
   provider's messages and silently breaks reasoning replay.

**Total: 7 functions, 7 fixtures.** The old "13" was a list of upstream *export names* (18 exports, 12 of
which the fork has or folds in); the old "9" double-counted the four `inject_optional_*` pairs.
**Re-measure before dispatch:** the 7 are 4 of the `inject_optional_*` names + `sanitize_tool_id` +
`sanitize_tool_descriptions` + `inject_empty_reasoning_content_for_tool_calls`. If a worker greps for
`inject_optional_emoji` or a differently-named pair and finds nothing, that is expected — the names
above are the verified set.

### Fixtures — write these FIRST, then the implementation

One `#[test]` per function. **All seven go in `src/translate/schema_guard_tests.rs`**, the file that
already exists and is registered at `src/translate/mod.rs:17`. Do not create a new file, do not
inline a `mod` inside `schema_guard.rs`, and **do not add a `mod` to `mod.rs`** — the file already
exists and is registered. That file holds `schema_guard_tests.rs:418` lines and 24 `#[test]`s today;
it is the one fixture file for this task. Name after the behaviour:

1. `enum_omission_sentinel_added_to_optional_enum_property`
2. `enum_omission_for_tools_maps_each_tool_schema`
3. `string_omission_sentinel_added_to_optional_string_property`
4. `string_omission_for_tools_maps_each_tool_schema`
5. `tool_id_replaces_illegal_chars_and_keeps_them_all`
6. `tool_id_falls_back_to_tool_uuid_when_empty`
7. `empty_reasoning_content_injected_only_when_replay_is_required`
8. *(optional)* `placeholder_and_indexed_object_converted_to_array` — only if the row-16 helper is written
   as a separate function rather than folded in. **8 at most, still not 13.**

Use `fancy-regex` for the id character class (`Regex::replace_all`) or plain `chars().map()` — either is fine;
no new dependency.

### Implementation

**- Put the six exports in `schema_guard.rs` next to the existing `sanitize_*`/`normalize_*` pair.**
  One file is enough; do not split, and do not duplicate `coerce_tool_schema`.
- **Wire-in: no `chat_core.rs` edit is needed.** The schema half is already wired at both seams —
  `normalize_request_tool_schemas_in_place` (`schema_guard.rs:657`) and
  `normalize_claude_request_tool_schemas_in_place` (`:631`), called from `chat_core.rs` (re-grep for
  the call sites before quoting them; the `:2863`/`:2869` pair is from the spec, not re-measured this
  tick). What is missing is only that the seven functions above are never reached from the
  tool-emitting translation paths. Do not change existing observable behaviour unless a fixture
  demands it.
  Re-grep the four definitions before applying any patch, and match on function names, not line
  numbers: `sanitize_claude_tool_schemas` at `:605`, the two `_in_place` functions at `:631`/`:657`,
  then the public wrappers (`normalize_request_tool_schemas`, etc.) — their order above the
  `_in_place` pair is what the earlier text got wrong, not their position below `:605`. Both
  `_in_place` functions are `pub fn … _in_place(body: &mut Value) -> bool`.
- `requiresReasoningReplay` lives upstream in `open-sse/services/reasoningCache.ts:88-141` (NOT
   `open-sse/config/`) — port the predicate, do not stub `true`.
- Row 17: rename `SIZE_LIMIT_FIELDS` → the upstream name (or export a `pub use` alias). Nothing else changes.

**Acceptance:** 7 (or 8) new `#[test]`s green in `src/translate/schema_guard_tests.rs`
(`cargo test --lib translate::schema_guard` then covers them — re-confirm the module path after the
patch, since a module registered in `mod.rs` is `translate::schema_guard_tests`);
existing `schema_guard_tests.rs` + `helpers.rs` tests still pass; `git diff --check` clean; no new clippy warnings.
Do **not** use `cargo clippy --all-targets -- -D warnings` as a gate.

**Ledger:** flip the schema row in `catchup/ledger/translators.seed.md` from `missing` to `partial` with these
fork file paths. The other four gap rows are already `partial`/`parity` per the table above.

**DoD:** 7 fixtures + 7 functions committed on `catchup/main` (not while a writer is mid-edit on `src/`) ·
schema half wired, no `chat_core.rs` diff · 0 new clippy warnings · `Cargo.toml` untouched · a paragraph in
`catchup/STATE.md`.

---

## §2 Gap 3 — deepseek web tool binding (BLOCKED, do not dispatch as written)

Upstream: `deepseekWebTools.ts` (serializer + parser: `serializeDeepSeekToolPrompt`,
`buildToolConversationPrompt`, `parseDeepSeekToolCalls`, private `extractCall`/`parseDsmlBlocks`) and
`deepseekWebToolBinding.ts` (Ajv draft 2020-12 validator: `validateToolArguments`, `finalizeBoundCalls`,
`finalizeParsedToolCalls`, `hasMalformedDeepSeekToolMarkup`, `hasMalformedDeepSeekToolIntent`, `asRecord`).
Binding imports `./webTools.ts` — read that too (`getRequestedToolNames`, `getToolNonce`,
`parseLooseJsonObject`, `resolveRequestedToolName`).

**Why this is blocked, not merely unstarted.** The binding gates on the `deepseek-web` *executor*
(`open-sse/executors/deepseek-web.ts:10`, provider `deepseek-web`). **This fork has no `deepseek-web`
provider or executor** (`grep -n 'deepseek-web' src/registry.rs` → 0 hits). A worker that wires on
`model.contains("deepseek")` — the only cheap gate available — fires on *any* routed DeepSeek model and
rewrites its tool schemas and prepends a `<tool>` protocol system prompt, changing the request shape of
working lanes. That is exactly what `catchup/parked/README.md` rejected (`deepseek_bind_v1.rs`), for three
reasons: wrong gate, hand-fabricated instruction prose instead of a port from `deepseekWebTools.ts:50-118`,
and no response-side parser, so injected tool calls would be undecodable.

**Prerequisite before any worker runs here:** add the `deepseek-web` provider/executor lane. That is its own
task. Until it exists, the deliverable is the module, not a wiring line.

If and when the lane lands, the 22 fixtures (write first, in `src/translate/deepseek_tests.rs`):

1-4 serializer: `serialize_empty_tools_yields_empty_prompt`, `serialize_single_tool_includes_name_description_parameters`,
`serialize_multi_tool_blocks_delimited`, `serialize_omits_missing_description_gracefully`.
5 prompt: `conversation_prompt_includes_history_and_tools`.
6-10 parser: `parses_canonical_tool_envelope`, `parses_nameless_tool_envelope`, `parses_dsml_blocks`
(fullwidth `｜DSML｜` and ASCII `|DSML|`), `parses_loose_json_object`, `unparsable_input_returns_null`.
11-20 binding: `validate_tool_arguments_missing_definition_false`, `…_no_parameters_true`,
`…_schema_match_true`, `…_schema_mismatch_false`, `…_uncompilable_schema_false`,
`finalize_parsed_tool_calls_strips_nonce_and_validates`, `…_nonce_mismatch_returns_raw`,
`…_schema_fail_returns_raw`, `finalize_bound_calls_passthrough_when_no_nonce`,
`finalize_bound_calls_enforces_full_contract_when_nonce_present`.
21-22 malformed: `malformed_markup_detected` (`</tool>`, `<tool_call:`, `<｜DSML｜invoke`, `<tool:`, `<tool >`,
plus plain-prose and empty/whitespace false cases), `malformed_intent_detected`.

Implementation notes if dispatched: `extract_call`/`parse_dsml_blocks` are **private** upstream (`function`,
not `export function`) and `parseDsmlBlocks` takes `(text, requested: String[])` — expose `pub(crate)` with
the `requested` param. JSON-Schema validation must be **draft 2020-12**, not a hand-picked keyword subset
(Ajv `Ajv2020({strict:false, allErrors:false, validateFormats:false})`); document any keyword the
hand-rolled validator does not support. Thread parser cursor state explicitly — no `static mut`. The
fullwidth-pipe regex must be a byte-exact `&'static str` pattern. Wire-in stays out of scope (comment only).

---

## §3 Gap 4 — post-translation compression (BLOCKED on a missing transform)

Upstream runs OmniGlyph compression AFTER translation so each provider sees its own wire shape. The fork
compresses pre-dispatch only (`chat_core.rs:644`).

**The blocker, measured.** `applyPostTranslationCompression` upstream delegates to an injected
`runPostTranslationCompression` that upstream itself never defines; the fork has no OmniGlyph transform.
The existing `select_post_translation_compression_body` symbol **does not exist** — grep of `src/` returns 0
hits for it and for any `post_translation` symbol (`:175` of `helpers.rs` is `request_output_tokens`, `:185`
closes `fit_thinking_to_max_tokens`). So this gap is a spec gap, not a code task: a spec must define the
transform first. Do not have a worker emit an uncompilable wiring line.

The 8 fixtures below are still the useful skeleton once a transform is chosen. `CompressionResult` is
`{ body, compressed, stats }` (`open-sse/services/compression/types.ts:390`) — **not**
`{ tokens_saved, annotation }`. Saved tokens are *computed* (`stats.originalTokens - stats.compressedTokens`,
clamped 0) and *accumulated* (`+=`). Everything is gated on `if (result.compressed)`.

1. `state_defaults` — `tokens_compressed: None`, `compression_response_meta: None`, analytics write: None.
2. `tool_name_ledgers_survive_compression` — the `_namespaceToolIdentityMap` side channel survives.
3. `map_valued_private_keys_stripped_before_compress` — `_`-prefixed map-valued keys removed from the
   compressor input and re-attached after (carry them in the caller's `HashMap<String,String>`, never serialise).
4. `compression_success_updates_tokens_and_meta` — stub returns `{ body, compressed: true, stats: {originalTokens:100, compressedTokens:58} }`;
   assert `tokens_compressed == 42`, assert **accumulation across two calls**, and that `compressed: false`
   leaves body and counter untouched.
5. `compression_failure_is_fail_open` — `Err(_)` → `Ok(())`, body unchanged, counter unchanged, `warn` logged.
6. `gate_disabled_is_noop` — flag off → body untouched.
7. `partial_state_preserved_on_mid_stage_error` — analytics-write failure after the counter is set keeps it set.
8. `anthropic_image_blocks_not_embedded_in_openai_request` — a translated `openai` body never carries
   Claude `{"type":"image","source":{…}}` blocks after compression (the reason the stage runs post-translation).

Types mirror `types.ts:318,390` verbatim — do not invent fields. Wire-in: one call site in `chat_core.rs`
immediately after the translation step, behind a config flag default-OFF, leaving the pre-dispatch stage intact.

---

## §4 Gaps 1 and 5 — do not touch

- **Gap 1 media parts → SHIPPED `956f14a`.** `helpers.rs:196-387` exports `media_data`, `gemini_media_to_open_ai`,
  `video_part_to_gemini`, `audio_part_to_gemini`, `audio_url_part_to_gemini`, `gemini_inline_passthrough`,
  `claude_source_to_inline`, `raw_data_string_to_inline`; wired at `gemini.rs:170/175/328`. Its 17 upstream
  fixtures are green. **Do not write Gap 1 fixtures and do not create `helpers_tests.rs`** — it does not exist
  and the shipped 19 tests are inline in `helpers.rs` (`#[cfg(test)] mod tests` `:389`→`:533`, the
  `coercion_fixtures_match_exact_expected_schemas` row at `:678`).
- **Gap 5 audio → SUPERSEDED by `73e0d7a`**, which rewrites the multipart `model` part to the native model
  at `src/server/chat.rs:451-471` (`rewrite_multipart_field` at `:214`) with the boundary byte-identical,
  adds the `file` part check and upstream's `model is required` text. Do not implement this section.

---

## Upstream refs (path@SHA)

| # | Gap | Upstream path | Shard entry |
|---|---|---|---|
| 2 | schema coercion | `open-sse/translator/helpers/schemaCoercion.ts` | `helpers/schemaCoercion.ts` |
| 3 | deepseek web | `open-sse/translator/deepseekWebTools.ts`, `deepseekWebToolBinding.ts` (+ `webTools.ts`) | both paths |
| 4 | post-tx compression | `open-sse/handlers/chatCore/postTranslationCompression.ts` | `chatCore` row in `translators.seed.md` |

All SHAs = `e5853e435d2c3f613ef20f7d983e14bf0c318ac8`.

¹ Pin re-verified 2026-12-05T19:25+03:30: all cited paths byte-identical between `e5853e43` and head
`2d2ca257f9044b407f9c29e63023498a7dfae50a` (`git diff --stat` → 0 files). **Do not re-pin** — the SHA is
fixed on purpose in `catchup/UPSTREAM_PIN.json` (`"frozen": true`).
² Re-checked 2026-12-06 against `2d2ca257…` and `3a3e817aa971ae1cd31da1bd128c82badec5d1c9` (release/v3.8.55):
11 of 12 cited paths unchanged; only `open-sse/services/compression/strategySelector.ts` moved (+19/−2, a
`projectGeminiToolOutputs` Gemini shim — **not** Gap 4's target). Gap 4's target is byte-identical.
**No text changes. Do not re-pin.**

## Constants to reuse (do NOT re-derive)

Upstream `open-sse/config/constants.ts:188`/`:191`: `DEFAULT_MAX_TOKENS = 64000`, `DEFAULT_MIN_TOKENS = 32000`.
The fork has no constant file — add both to the maxTokens module if referenced (already shipped there).

---

## Execution order

1. §1 (7 fns, 7 fixtures) — the only open work. Write fixtures first, then implement, then green.
2. §2 (deepseek web) — only after the `deepseek-web` provider/executor lane exists; that lane is its own task.
3. §3 (post-tx compression) — only after a transform is defined; that is its own spec.

## Definition of done — status

- [x] Gap 1 (17 fixtures) — shipped `956f14a`.
- [x] Gap 2 maxTokens (9 fixtures) — shipped in `helpers.rs:67-188`; 19 `#[test]`s total.
- [x] Gap 2 schema fixtures 1-5, 10-ish, 11-13 + the whole-body pass — already in `schema_guard_tests.rs`.
- [ ] Gap 2 schema — 7 functions + 7 fixtures (§1). Open. The working list is the 7
      `inject_optional_enum_omission_*` / `inject_optional_string_omission_*` names
      (`*_sentinel` `:449`/`:480`, `*_for_tools` `:466`/`:497`), `sanitize_tool_id`
      (`:522-526`), `sanitize_tool_descriptions` (`:517-520`) and
      `inject_empty_reasoning_content_for_tool_calls` (`:528-549`).
      Row 16 is a ~20-line helper inside `coerce_schema_numeric_fields`; row 17 is the
      `SIZE_LIMIT_FIELDS` rename. **Do not write `strip_invalid_schema_constructs` as a named
      export.** (A prior draft said "9 absent names" and then listed 7 — the count was wrong,
      the list was right.)
- [ ] Gap 3 (22 fixtures) — BLOCKED on the `deepseek-web` lane (§2).
- [ ] Gap 4 (8 fixtures) — BLOCKED on a transform that does not exist in upstream either (§3).
- [ ] `cargo build --release` succeeds; binary ≤ +1 MB vs baseline.
- [ ] No new clippy warnings (not a `-D warnings` gate).
- [ ] No new crates. No `unsafe`. No `build.rs`. No `.github/` edits. `Cargo.toml` untouched.
- [ ] Idle RSS at `OMNIROUTE_DATA_DIR=$(mktemp -d) ./target/release/omniroute serve --port 20129` ≤ 150 MB.
- [ ] `catchup/ledger/translators.seed.md` updated; `catchup/STATE.md` given a one-paragraph tick entry.

Reply `XLATE_DONE catchup/wave-xlate/TASK.md <bytes>` when this SPEC is written; the implementing worker
replies with the same token plus fixture/impl paths.
