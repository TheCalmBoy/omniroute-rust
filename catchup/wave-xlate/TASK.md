# TASK: close the 5 MISSING translator gaps (Phase 4) — SPEC, NOT IMPLEMENTED

Repo: `omniroute-rust`, branch `catchup/main`. Upstream pin: EDGE
`e5853e435d2c3f613ef20f7d983e14bf0c318ac8` (see `catchup/UPSTREAM_PIN.json`).
This is the worker spec — do NOT implement in this tick.

Translator surface today: `src/translate/{mod.rs, openai_claude.rs, gemini.rs,
responses.rs, stream.rs}` = 3201 LOC. Covers `openai ⇄ claude`, `openai ⇄ gemini`,
`openai ⇄ responses` core + SSE. Missing: media parts, maxTokens/schema coercion
helpers, deepseek web tool binding, post-translation compression, audio.

Worker: Pi on DPSK-B (`localhost/pi-sandbox:4`) OR Codex. Highest-value gap first.
Each gap ships **fixtures first, implementation second** (Phase-4 format).

## Hard rules (apply to every gap)

- NO new crates in `Cargo.toml`. NO `unsafe`. NO `build.rs`. NO `.github/` edits.
- NO dependency bumps. Keep `Cargo.toml` untouched.
- `serde_json` is the only JSON library; `fancy-regex` is available for regex-heavy work.
- Upstream reads: `~/work/upstream/open-sse/translator/**` at EDGE `e5853e43…` (read-only).
- Reference shard: `catchup/shards2/xlate-codex/out/shard.json` (94 entries) already
  catalogs `mediaContentParts.ts`, `maxTokensHelper.ts`, `schemaCoercion.ts`,
  `deepseekWebTools.ts`, `deepseekWebToolBinding.ts` — use those entries as the
  authoritative upstream_ref per gap.
- Each gap = one new private module under `src/translate/`, registered in
  `src/translate/mod.rs`.
- **Tests go in separate `*_tests.rs` files, not inline.** The existing fork
  convention is inline `#[cfg(test)] mod tests` (`openai_claude.rs` 15 `#[test]`s,
  gemini 14, responses 17, stream 5), but this wave adds ~77 fixtures — inline
  would bury the impl. So: `src/translate/helpers_tests.rs`,
  `src/translate/deepseek_tests.rs`, `src/translate/audio_tests.rs`.
  - Register each in `src/translate/mod.rs` as:
    ```rust
    #[cfg(test)]
    mod helpers_tests;
    #[cfg(test)]
    mod deepseek_tests;
    ```
    The `#[cfg(test)]` attribute is required — without it the file compiles into
    release builds and `cargo build --release` fails on unused code.
  - Do **not** also add inline `mod tests` blocks for the same fixtures; one home
    each. Inline is still fine for anything the impl file already has.
  - Both new `_tests.rs` files hold fixtures for more than one gap
    (`helpers_tests.rs` carries Gap 1, Gap 2, and Gap 4). Split them into
    `mod max_tokens { … }`, `mod schema_coercion { … }`,
    `mod post_tx_compression { … }` sub-modules so `cargo test --lib
    translate::helpers_tests::max_tokens` still filters cleanly.
- Public fns use `pub(crate)` if only chat_core consumes them; `pub` otherwise.
- Acceptance for each gap: `cargo test --lib translate::<mod>` green,
  **no new** clippy warnings, `cargo build --release` succeeds.
  - **Do NOT use `cargo clippy --all-targets -- -D warnings` as a gate.** The tree
    has pre-existing warnings, so `-D warnings` fails on a clean checkout
    (`AGENTS.md`). Judge "no new warnings" by reading the diff against the
    pre-existing set.
  - **Do NOT run cargo/clippy locally.** The host runs no local cargo (Actions
    only). Acceptance is the CI `cargo test --locked --all-features` run on the
    pushed branch. Local gates that a worker must run are `git diff --check` and
    `rustfmt --check` on touched files only (never `cargo fmt --all`).
  - `validate` filters are substring matches: `translate::helpers` matches
    `translate::helpers_tests::*`, `translate::deepseek` matches
    `translate::deepseek_tests::*`. Both need a `#[cfg(test)] mod` line in
    `src/translate/mod.rs` or the filter finds nothing and "passes" vacuously.

## Upstream refs (path@SHA)

| # | Gap | Upstream path | Upstream sha | Shard entry |
|---|---|---|---|---|
| 1 | media parts | `open-sse/translator/helpers/mediaContentParts.ts` | `e5853e43…`¹ | `helpers/mediaContentParts.ts` |
| 2 | maxTokens / schema | `open-sse/translator/helpers/maxTokensHelper.ts`, `helpers/schemaCoercion.ts` | `e5853e43…`¹ | same two paths |
| 3 | deepseek web tools | `open-sse/translator/deepseekWebTools.ts`, `deepseekWebToolBinding.ts` | `e5853e43…`¹ | both paths |
| 4 | post-translation compression | `open-sse/handlers/chatCore/postTranslationCompression.ts` | `e5853e43…`¹ | (chatCore row in `translators.seed.md`) |
| 5 | audio translation | `open-sse/handlers/audioTranslation.ts` | `e5853e43…`¹ | (audio row in `translators.seed.md`) |

All upstream shas = `e5853e435d2c3f613ef20f7d983e14bf0c318ac8`.

¹ **Pin re-verified 2026-12-05T19:25+03:30.** All seven paths above are
**byte-identical** between `e5853e43` and the new default-branch head
`2d2ca257f9044b407f9c29e63023498a7dfae50a` (`git diff --stat e5853e43 2d2ca25 --
<those 7 paths>` → 0 files changed). Port from `e5853e43` and the result is still
current. Do **not** re-pin; the SHA is fixed on purpose via
`catchup/UPSTREAM_PIN.json` (`"frozen": true`).

² **Re-checked 2026-12-06T00:2x+03:30 against a newer head**, `3a3e817aa971ae1cd31da1bd128c82badec5d1c9`
(`release/v3.8.55` advanced again, +? commits). Of the 12 paths this task cites,
**11 are unchanged**; the only one that moved is
`open-sse/services/compression/strategySelector.ts` (Gap 4), which gained a
`projectGeminiToolOutputs` projection wrapper around `applyCompression` /
`applyCompressionAsync` (+19/−2). That wrapper is a Gemini-specific
tool-output shim, **not** part of the deferred-stage contract Gap 4 ports — Gap 4's
target is `postTranslationCompression.ts`, which is unchanged. Conclusion: no text
in this task changes. Do not re-pin.

## Constants to reuse (do NOT re-derive)

From upstream `open-sse/config/constants.ts:188` and `:191`:
`DEFAULT_MAX_TOKENS = 64000`, `DEFAULT_MIN_TOKENS = 32000`. The fork has no
equivalent constant file — add `pub const DEFAULT_MAX_TOKENS: u32 = 64000;` and
`pub const DEFAULT_MIN_TOKENS: u32 = 32000;` in the maxTokens module.

---

## Gap 1 (highest value) — image / video part translation (media parts)

Upstream: `mediaContentParts.ts` — pure, stateless, two exports:
`geminiMediaToOpenAI(part)` and `videoPartToGemini(part)`.

### Fixtures (write FIRST, in `src/translate/helpers_tests.rs` — new file, `#[cfg(test)]` only)

Mirror the upstream test names. Each fixture is a `#[test]` fn. Minimum set (one
test per bullet, name it after the bullet):

1. `image_inline_data_maps_to_image_url` — Gemini
   `{"inlineData":{"mimeType":"image/png","data":"<b64>"}}` →
   `{"type":"image_url","image_url":{"url":"data:image/png;base64,<b64>"}}`.
2. `image_file_data_maps_to_image_url` — Gemini
   `{"fileData":{"mimeType":"image/jpeg","fileUri":"https://…" }}` →
   `{"type":"image_url","image_url":{"url":"https://…"}}`.
3. `video_inline_data_maps_to_video_url` — mime `video/mp4` inline → `video_url`.
4. `video_file_data_maps_to_video_url` — mime `video/webm` fileData → `video_url`.
5. `audio_inline_mpeg_maps_to_input_audio` — mime `audio/mpeg` inline →
   `{"type":"input_audio","input_audio":{"data":"<b64>","format":"mp3"}}`
   (note the `audio/mpeg → mp3` special-case in upstream).
6. `audio_inline_other_maps_to_input_audio_with_mime_sub` — mime `audio/wav` →
   format `"wav"` (upstream does `mime.slice(6)`).
7. `audio_file_data_maps_to_audio_url` — mime `audio/ogg` fileData →
   `{"type":"audio_url","audio_url":{"url":<uri>}}`.
8. `pdf_maps_to_file_attachment` — mime `application/pdf` →
   `{"type":"file","file":{"filename":"attachment.pdf","file_data":<uri>}}`.
9. `unknown_mime_falls_to_generic_attachment` — mime `application/octet-stream`
   (also the default when `mimeType` is missing) → filename `"attachment"`.
10. `missing_mime_defaults_to_octet_stream` — part with no `mimeType`/`mime_type`
    → same as (9).
11. `snake_case_aliases_accepted` — `inline_data` / `file_data` / `mime_type` /
    `file_uri` variants all resolve identically to the camelCase forms.
12. `non_object_raw_data_returns_none` — `rawData` scalar/null → `None`.
13. `video_part_to_gemini_data_url` — OpenAI `{"type":"video_url","video_url":{"url":"data:video/mp4;base64,AAA"}}` →
    `{"inlineData":{"mimeType":"video/mp4","data":"AAA"}}`.
14. `video_part_to_gemini_http_url` — `https://…/clip.webm` →
    `{"fileData":{"mimeType":"video/webm","fileUri":"https://…/clip.webm"}}`
    (upstream regex `/\.webm(?:$|[?#])/i`).
15. `video_part_to_gemini_http_url_mp4_default` — non-webm URL → mime `video/mp4`.
16. `video_part_to_gemini_rejects_wrong_type` — `type: "image_url"` → `None`.
17. `video_part_to_gemini_no_url_returns_none`.

### Implementation

- New file `src/translate/helpers.rs` (`pub mod helpers;` in `mod.rs`).
- Public API (exact Rust signatures):
  - `pub fn media_data(part: &Value) -> (Option<&Value>, Option<&Value>)` — returns
    `(inline, raw_data)` where `raw_data = inline.or(file_data)`.
  - `pub fn gemini_media_to_open_ai(part: &Value) -> Option<Value>`.
  - `pub fn video_part_to_gemini(part: &Value) -> Option<Value>`.
- Wire the two functions into `gemini.rs::openai_request_to_gemini` (the existing
  `openai_image_to_gemini_part` / `openai_file_to_gemini_part` call sites) so a
  Gemini response body containing `video_url` / `input_audio` parts round-trips.
  Keep the existing functions as thin wrappers — do not break current tests.
- No new deps. `fancy-regex` (already in `Cargo.toml`) for the webm regex; plain
  `str::ends_with` is fine too.

**Acceptance:**17 fixtures green; `cargo test --lib translate::helpers` green;
existing `gemini.rs` tests still pass (no regression).

---

## Gap 2 — maxTokens / schema coercion helpers

Upstream: `maxTokensHelper.ts` (`adjustMaxTokens(body, options)`) and
`schemaCoercion.ts` (18 exports, pure). Both pure/stateless.

### Fixtures A — maxTokens (`src/translate/helpers_tests.rs`, group `max_tokens`)

1. `absent_max_tokens_uses_default` — `body` with no `max_tokens` /
   `max_completion_tokens` → `64000`.
2. `explicit_max_tokens_preserved` — `max_tokens: 100` → `100`.
3. `max_completion_tokens_alias` — `max_completion_tokens: 200` → `200`.
4. `tool_call_floor_applied` — `tools: [ … ]`, `max_tokens: 1`, no
   `honor_explicit_cap` → `32000`.
5. `honor_explicit_cap_keeps_small_request` — `tools: [ … ]`, `max_tokens: 1`,
   `options.honor_explicit_cap = true` → `1` (prompt-cache warm request).
6. `zero_value_falls_to_default` — `max_tokens: 0` → `64000` (upstream
   `requestedMaxTokens || DEFAULT_MAX_TOKENS`, and `0` is falsy).
7. `final_result_never_below_one` — clamp `Math.max(1, …)`. A negative value
   (`max_tokens: -5`) also lands on `1` through this clamp — that is the only
   place a negative is handled, and it returns `1`, not the default.
8. `honor_cap_ignored_without_explicit_value` — `tools: [ … ]`, **no** max field,
   `honor_explicit_cap = true` → `64000` still (the guard is
   `honorExplicitCap && hasExplicitCap`; `hasExplicitCap` is false when the field
   is absent, so the tool floor path runs and `64000 < 64000` is false).
9. `non_array_tools_skipped` — `tools: {}` (not an array) with `max_tokens: 1` →
   `1`; the floor only applies when `Array.isArray(body.tools)` and `length > 0`.

### Fixtures B — schema coercion (group `schema_coercion`, one test per upstream export)

Upstream exports (18): `SCHEMA_SIZE_LIMIT_FIELDS`, `coerceSchemaNumericFields`,
`stripUnsupportedRegexPatterns`, `stripInvalidRegexPatterns`,
`sanitizeToolDescription`, `coerceToolSchemas`,
`injectOptionalEnumOmissionSentinel`, `injectOptionalEnumOmissionForTools`,
`injectOptionalStringOmissionSentinel`, `injectOptionalStringOmissionForTools`,
`sanitizeToolDescriptions`, `sanitizeToolId`,
`injectEmptyReasoningContentForToolCalls`, `stripInvalidSchemaConstructs`,
`hasRootLevelSchemaUnion`, `normalizeClaudeToolInputSchema`,
`sanitizeClaudeToolSchema`, `sanitizeClaudeToolSchemas`.

Cover these (one test each, name after the behaviour — see upstream test file
`helpers/__tests__/schemaCoercion.test.ts` for the canonical cases):

1. `numeric_string_fields_coerced` — `{"type":"integer","minimum":"3"}` →
   `minimum: 3`. Applies to every name in `SCHEMA_SIZE_LIMIT_FIELDS`.
2. `unsupported_regex_stripped` — `pattern` with `(?<=…)` lookbehind (unsupported
   in JS V8 at the time) removed.
3. `invalid_regex_stripped` — syntactically broken `pattern` removed; the
   `stats.removed` counter increments.
4. `tool_description_sanitized` — non-string description (number / object) →
   stringified or dropped per upstream.
5. `tool_schemas_coerced_recursively` — nested `properties` / `items` all walked.
6. `optional_enum_omission_injected_for_tools` — optional enum prop gets the
   null-omission sentinel (description suffix + `type` widened with `"null"`).
7. `optional_string_omission_injected_for_tools` — same, string variant.
8. `tool_id_sanitized` — invalid chars replaced with `_`, fallback to `"call_…"`.
9. `empty_reasoning_content_injected_for_tool_calls` — Claude tool_use blocks
   gain an empty `reasoning_content` field.
10. `invalid_schema_constructs_stripped` — placeholders and indexed-object-as-array
    (`{"0":a,"1":b}`) coerced to a real array.
11. `root_level_union_detected` — `hasRootLevelSchemaUnion` true when `anyOf`,
    `oneOf` **or `allOf`** present at the schema root; false otherwise (all three
    are in `CLAUDE_ROOT_UNION_KEYWORDS`).
12. `claude_tool_input_schema_normalized` — object-shaped union branches merged,
    `required` union computed.
13. `claude_tool_schemas_bulk` — `sanitizeClaudeToolSchemas(tools)` maps over
    `tools[*].input_schema` and returns the sanitized array.

### Implementation

- Extend `src/translate/helpers.rs` with two modules (or sibling files
  `src/translate/helpers/{max_tokens.rs, schema_coercion.rs}` — pick ONE layout and
  stay consistent; recommend sub-modules under `helpers.rs` via `#[path]`).
- Public API:
  - `pub fn adjust_max_tokens(body: &Value, honor_explicit_cap: bool) -> u32`.
  - `pub const SCHEMA_SIZE_LIMIT_FIELDS: &[&str] = &[ /* mirror upstream set */ ];`.
  - `pub fn coerce_schema_numeric_fields(schema: &Value) -> Value`.
  - `pub fn strip_unsupported_regex_patterns(schema: &Value) -> Value`.
  - `pub fn strip_invalid_regex_patterns(schema: &Value, removed: &mut usize) -> Value`.
  - `pub fn sanitize_tool_description(tool: &Value) -> Value`.
  - `pub fn sanitize_tool_descriptions(tools: &Value) -> Value`.
  - `pub fn coerce_tool_schemas(tools: &Value) -> Value`.
  - `pub fn inject_optional_enum_omission_sentinel(schema: &Value) -> Value`.
  - `pub fn inject_optional_enum_omission_for_tools(tools: &Value) -> Value`.
  - `pub fn inject_optional_string_omission_sentinel(schema: &Value) -> Value`.
  - `pub fn inject_optional_string_omission_for_tools(tools: &Value) -> Value`.
  - `pub fn sanitize_tool_id(id: Option<&str>) -> String`.
  - `pub fn inject_empty_reasoning_content_for_tool_calls(content: &Value) -> Value`.
  - `pub fn strip_invalid_schema_constructs(schema: &Value) -> Value`.
  - `pub fn has_root_level_schema_union(schema: &Value) -> bool`.
  - `pub fn normalize_claude_tool_input_schema(schema: &Value) -> Value`.
  - `pub fn sanitize_claude_tool_schema(schema: &Value) -> Value`.
  - `pub fn sanitize_claude_tool_schemas(tools: &Value) -> Value` — maps over
    `tools[*].input_schema`, **not** `parameters`; tools without `input_schema`
    pass through unchanged (`schemaCoercion.ts:814`).
- **Three API corrections against the source — do not port the earlier draft:**
  1. `injectEmptyReasoningContentForToolCalls(messages, provider, model)` takes
     provider+model and **gates** on `requiresReasoningReplay({ provider, model,
     thinkingEnabled: true })`. Correct Rust signature:
     `pub fn inject_empty_reasoning_content_for_tool_calls(messages: &Value, provider: &str, model: &str) -> Value`.
     The earlier `fn(content: &Value) -> Value` would inject empty
     `reasoning_content` for every provider — wrong. `requiresReasoningReplay`
     lives in `open-sse/config/…` (grep it); port the predicate or stub it with
     the same provider/model allow-list, not a blanket `true`.
  2. `hasRootLevelSchemaUnion` is true for `anyOf`, `oneOf`, **and `allOf`**
     (`CLAUDE_ROOT_UNION_KEYWORDS = ["anyOf","oneOf","allOf"]`, line 712). The
     earlier fixture list omitted `allOf`.
  3. `stripInvalidRegexPatterns(schema, stats?)` takes an optional `stats`
     accumulator via `&mut usize` (matches the spec) — but the upstream test file
     is `open-sse/translator/helpers/__tests__/schemaCoercion.test.ts`. Read it
     for the canonical cases before writing fixtures.
- Regex validation: use `fancy-regex` (already in `Cargo.toml`). `Regex::new(...).is_ok()`
  ≈ `stripInvalidRegexPatterns`. `stripUnsupportedRegexPatterns` is a syntactic
  blacklist (lookbehind, `\p{Script=…}` etc.) — port the upstream predicate `hasUnsupportedRegexSyntax`.
- Wire-in: `adjust_max_tokens` replaces the ad-hoc clamp inside
  `src/core/chat_core.rs` (grep for the existing `max_tokens` handling) and the
  Claude path in `openai_claude.rs::openai_request_to_claude`. `coerce_tool_schemas`
  + `sanitize_claude_tool_schemas` plug into the tool-emitting translation paths.
  Do not change existing observable behaviour unless a fixture demands it.

**Acceptance:**22 fixtures green (9 maxTokens + 13 schema); chat_core/openai_claude
tests still pass.

---

## Gap 3 — deepseek web tool binding

Upstream: `deepseekWebTools.ts` (48KB — serializer + parser: `serializeDeepSeekToolPrompt`,
`buildToolConversationPrompt`, `parseDeepSeekToolCalls`, `extractCall`, `parseDsmlBlocks`)
and `deepseekWebToolBinding.ts` (nonce + JSON-Schema validation: `validateToolArguments`,
`finalizeBoundCalls`, `finalizeParsedToolCalls`, `hasMalformedDeepSeekToolMarkup`,
`hasMalformedDeepSeekToolIntent`, `asRecord`). Upstream splits parser/binding to stay
under a size cap — in Rust one file is fine.

NOTE upstream binding imports `./webTools.ts` (`getRequestedToolNames`, `getToolNonce`,
`parseLooseJsonObject`, `resolveRequestedToolName`, type `OpenAIToolCall`) — read
`~/work/upstream/open-sse/translator/webTools.ts` too.

### Fixtures (write FIRST, in `src/translate/deepseek_tests.rs`)

Serializer:
1. `serialize_empty_tools_yields_empty_prompt`.
2. `serialize_single_tool_includes_name_description_parameters`.
3. `serialize_multi_tool_blocks_delimited`.
4. `serialize_omits_missing_description_gracefully`.

Prompt builder:
5. `conversation_prompt_includes_history_and_tools`.

Parser (text/tag/DSML):
6. `parses_canonical_tool_envelope` — `<tool>{"name":…,"arguments":…}</tool>`.
7. `parses_nameless_tool_envelope` — upstream's `<tool><parameter>…</parameter></tool>`
   shape (the one `finalizeBoundCalls` deliberately does NOT schema-validate).
8. `parses_dsml_blocks` — `<｜DSML｜invoke>…` / `<|DSML|invoke>` (fullwidth and ASCII
   pipe variants).
9. `parses_loose_json_object` — trailing commas / single quotes tolerated.
10. `unparsable_input_returns_null`.

Binding:
11. `validate_tool_arguments_missing_definition_false`.
12. `validate_tool_arguments_no_parameters_true` — `schema === undefined` → true.
13. `validate_tool_arguments_schema_match_true` — happy path.
14. `validate_tool_arguments_schema_mismatch_false`.
15. `validate_tool_arguments_uncompilable_schema_false` — broken schema (Ajv
    `compile` throws → `validate=null` → false).
16. `finalize_parsed_tool_calls_strips_nonce_and_validates` — happy path.
17. `finalize_parsed_tool_calls_nonce_mismatch_returns_raw` — returns
    `{ content: rawText, toolCalls: null }`.
18. `finalize_parsed_tool_calls_schema_fail_returns_raw`.
19. `finalize_bound_calls_passthrough_when_no_nonce` — the deliberate
    contract-bypass for nameless envelopes.
20. `finalize_bound_calls_enforces_full_contract_when_nonce_present`.

Malformed detection:
21. `malformed_markup_detected` — `</tool>`, `<tool_call:`, `<｜DSML｜invoke`,
 `<tool:`, `<tool >` all return true from `has_malformed_deepseek_tool_markup`;
 plain prose returns false; empty/whitespace returns false.
22. `malformed_intent_detected` — a JSON blob with `arguments` and a `name` that
 matches a requested tool → true; unknown name → false.

### Implementation
- New file `src/translate/deepseek.rs` (`pub mod deepseek;` in `mod.rs`). Single file is
  fine — upstream split only to stay under a TS size cap.
- Types: `pub struct OpenAiToolDef` and `pub struct OpenAiToolCall` (both `Serialize` /
  `Deserialize`, shape mirrors `deepseekWebToolBinding.ts::OpenAIToolDef` and
  `webTools.ts::OpenAIToolCall`). Use `serde_json::Value` for `parameters` and `arguments`
  (string on the wire).
- Parser state: upstream uses module-level `lastIndex` on global regexes. In Rust, thread
  the state explicitly — a `struct DeepSeekParser { cursor: usize }` or split at a `&str`
  cursor passed by value. Do NOT use `static mut`.
- JSON-Schema validation: hand-roll a minimal validator over the subset upstream relies on
  (`type`, `properties`, `required`, `enum`, `items`, `additionalProperties`,
  `minimum`/`maximum`, `format` ignored — matches Ajv's `validateFormats:false`). Cache
  compiled validators keyed on the tools array. Since Rust has no `WeakMap<Value>`, expose
  `pub struct ValidatorCache(HashMap<u64, Option<Compiled>>)` and let the caller hold it
  for the request lifetime; key = `DefaultHasher` hash of the serialized schema. NO new crate.
- Public API (snake_case of upstream names). **Two corrections:** upstream keeps
  `extractCall` and `parseDsmlBlocks` **private** to `deepseekWebTools.ts` (they
  are `function`, not `export function`) — expose them `pub(crate)` in Rust so
  only tests and the module surface can reach them, not the crate boundary.
  - `pub(crate) fn extract_call(block: &str) -> Option<Value>`
  - `pub(crate) fn parse_dsml_blocks(text: &str, requested: &[String]) -> Vec<Value>`
    — upstream signature is `parseDsmlBlocks(text, requested: RequestedToolName[])`,
    it takes the requested-tool list. The earlier `fn parse_dsml_blocks(text)` would
    not compile against the source.
  - `pub fn serialize_deepseek_tool_prompt(tools: &Value) -> String` (exported)
  - `pub fn build_tool_conversation_prompt(history: &Value, tools: &Value) -> String` (exported)
  - `pub fn parse_deepseek_tool_calls(raw: &str) -> Option<(String, Vec<OpenAiToolCall>)>` (exported)
  - `pub fn get_requested_tool_names(tools: &Value) -> Vec<String>` (from `webTools.ts`)
  - `pub fn resolve_requested_tool_name(name: &str, requested: &[String]) -> Option<String>` (from `webTools.ts`)
  - `pub fn get_tool_nonce(tools: &Value) -> String` (from `webTools.ts`)
  - `pub fn parse_loose_json_object(raw: &str) -> Option<Value>` (from `webTools.ts`)
  - `pub fn validate_tool_arguments(tools: &Value, cache: &mut ValidatorCache, name: &str, args: &Value) -> bool` (binding)
  - `pub fn finalize_bound_calls(raw: &str, parsed: (String, Option<Vec<OpenAiToolCall>>), tools: &Value, cache: &mut ValidatorCache) -> (String, Option<Vec<OpenAiToolCall>>)` (binding)
  - `pub fn finalize_parsed_tool_calls(raw: &str, parsed: (String, Option<Vec<OpenAiToolCall>>), tools: &Value, cache: &mut ValidatorCache) -> (String, Option<Vec<OpenAiToolCall>>)` (binding)
  - `pub fn has_malformed_deepseek_tool_markup(text: &str) -> bool` (binding)
  - `pub fn has_malformed_deepseek_tool_intent(text: &str, tools: &Value) -> bool` (binding)
  - `pub fn as_record(value: &Value) -> Option<&Map<String, Value>>` (binding)
- JSON-Schema validation must be **draft 2020-12**, not an arbitrary subset:
  upstream is `new Ajv2020({ strict:false, allErrors:false, validateFormats:false })`
  (`deepseekWebToolBinding.ts:5,20`). Note at minimum: draft-2020-12 dropped
  `definitions`, treats `boolean` schemas as valid, honours `unevaluatedProperties`
  (optional — skip it if unsupported), and rejects unknown keywords only when
  `strict`. Validate against the same keyword set Ajv would, and document any
  keyword the hand-rolled validator does not support as a comment so the gap is
  visible. Cache key = hash of the serialized `parameters` schema.
- The fullwidth-pipe regex in `hasMalformedDeepSeekToolMarkup` (`｜｜` / `｜`) must be
  reproduced byte-for-byte as a `&'static str` pattern.
- Wire-in is OUT OF SCOPE for this task: the deepseek *web-session transport* is missing
  (`executors.seed.md`). Expose the pure functions and mark the call site TODO in
  `src/core/chat_core.rs` as a comment only — no behaviour change there.

**Acceptance:**22 fixtures pass; `cargo test --lib translate::deepseek` green;
no new clippy warnings (see top-of-file rule: `-D warnings` is not a gate, and
cargo does not run locally); no new crates.

---

## Gap 4 — post-translation compression

Upstream runs OmniGlyph compression AFTER translation so each provider sees its own wire
shape. The fork compresses pre-dispatch only (see `translators.seed.md`, family
`post-translation compression` — `missing`).

### Fixtures (`src/translate/helpers_tests.rs`, group `post_tx_compression`)

Mirror the deferred-stage contract: a state object with four mutable request-scope fields
updated in place; a failure mid-stage leaves the same partial state the inline block would
have left; compression is fail-open (never 500s).

1. `state_defaults` — a fresh `PostTranslationCompressionState` has
   `tokens_compressed: None`, `compression_response_meta: None`,
   `compression_analytics_write: None`.
2. `tool_name_ledgers_survive_compression` — a `_namespaceToolIdentityMap` /
   `_toolNameMap`-style side channel (in the fork: a `HashMap<String,String>` carried
   alongside the body, NOT embedded in the JSON) is still present after
   `apply_post_translation_compression`.
3. `map_valued_private_keys_stripped_before_compress` — any `_`-prefixed key whose value
   is a Rust-side map is removed from the compressor input and re-attached after
   (upstream deletes them from `postInput` and restores them post-transform).
4. `compression_success_updates_tokens_and_meta` — a stub
   `run_post_translation_compression` closure returning
   `CompressionResult { body: <compressed body>, compressed: true, stats: Some(CompressionStats { original_tokens: 100, compressed_tokens: 58, .. }) }`
   sets `tokens_compressed = Some(42)` and `compression_response_meta` to the
   annotation derived from stats. **The earlier draft's `CompressionResult
   { tokens_saved: 42, annotation: Some("x-glyph") }` does not exist upstream** —
   `open-sse/services/compression/types.ts:390` is
   `{ body, compressed, stats }`, and the saved-token count is *computed* in the
   stage as `stats.originalTokens - stats.compressedTokens` (clamped at 0), then
   **accumulated** (`tokensCompressed += …`), not assigned. Fixture must assert
   accumulation across two calls, and must assert `compressed: false` leaves the
   body and `tokens_compressed` untouched (upstream gates everything on
   `if (postResult.compressed)`).
5. `compression_failure_is_fail_open` — the closure returns `Err(_)`; the stage catches
   it (upstream wraps the whole body in `try/catch` with a `log.warn`), returns `Ok(())`,
   leaves `tokens_compressed` at its prior value, and the translated body is unchanged.
6. `gate_disabled_is_noop` — `run_post_translation_compression = false` → body untouched.
7. `partial_state_preserved_on_mid_stage_error` — if the analytics write path fails after
   `tokens_compressed` is set, `tokens_compressed` stays set (matches the inline block
   upstream extracted).
8. `anthropic_image_blocks_not_embedded_in_openai_request` — a translated body targeting
   `target_format = "openai"` never carries Claude `{"type":"image","source":{…}}` blocks
   after compression (this is the reason the stage runs post-translation).

### Implementation

- New file `src/translate/post_tx_compression.rs` (`pub mod post_tx_compression;`).
- Types (mirror `open-sse/services/compression/types.ts:318,390` verbatim — do not invent fields):
  - `pub struct CompressionStats { pub original_tokens: i64, pub compressed_tokens: i64,
    pub savings_percent: f64, pub techniques_used: Vec<String>, pub mode: String,
    pub timestamp: i64, /* remaining upstream fields optional */ }`
  - `pub struct CompressionResult { pub body: Value, pub compressed: bool,
    pub stats: Option<CompressionStats> }`
  - `pub struct PostTranslationCompressionState<'a> { pub translated_body: &'a mut Value,
    pub tokens_compressed: Option<i64>, pub compression_response_meta: Option<String>,
    pub compression_analytics_write_promise: Option<()> }`
    — the fourth upstream field is a *promise* (`compressionAnalyticsWritePromise`),
    not an analytics record; in sync Rust it is the awaited `Option<()>` marker.
  - `pub struct PostTranslationCompressionCtx<'a> { pub run_enabled: bool,
    pub provider: Option<&'a str>, pub effective_model: Option<&'a str>,
    pub effective_service_tier: Option<&'a str>, pub combo_name: Option<&'a str>,
    pub skill_request_id: &'a str, pub source_format: &'a str, pub target_format: &'a str }`
- Public API:
  - `pub async fn apply_post_translation_compression<F, Fut>(state: &mut PostTranslationCompressionState<'_>, ctx: PostTranslationCompressionCtx<'_>, run: F) -> Result<(), anyhow::Error> where F: FnOnce(Value) -> Fut, Fut: Future<Output = Result<CompressionResult, anyhow::Error>>`
- Semantics that must be ported exactly (all from `postTranslationCompression.ts`):
  - Everything sits inside `if ctx.run_enabled` **and** inside `if result.compressed`.
    A `compressed: false` result must not touch `translated_body` or the counters.
  - `translated_body` = `result.body` **plus** the restored private-key map fields;
    the map-valued side channels are collected *before* compression and re-attached
    *after* (non-enumerable upstream — in Rust, keep them out of the JSON and carry
    them in the caller's `HashMap<String,String>`; do not serialize them).
  - `tokens_compressed = tokens_compressed.unwrap_or(0) + max(0, original - compressed)`.
  - `compression_response_meta` **appends** with `"; "` when already set, never overwrites.
  - Any error from the closure → `Ok(())`, body untouched, `warn` log.
- The OmniGlyph transform itself lives in `services/compression/strategySelector.ts`
  upstream and is NOT in scope — the stage consumes a closure. The fork already has a
  compression service (pre-dispatch); reuse it via the closure. Do NOT port
  `strategySelector.ts` in this task.
- Wire-in: add ONE call site in `src/core/chat_core.rs` immediately after the existing
  translation step, gated by a config flag default-OFF (`compression.post_translation =
  false` in `omniroute.toml`) so behaviour is opt-in until the compression service exposes
  a provider-shaped transform. Do not remove the existing pre-dispatch stage.

**Acceptance:**8 fixtures pass; default-OFF flag keeps existing behaviour bit-identical;
`cargo test --lib translate::` green.

---

## Gap 5 — audio translation

Upstream: `open-sse/handlers/audioTranslation.ts` exports `handleAudioTranslation` and
backs `/v1/audio/translations`. The fork routes the endpoint as passthrough (see
`translators.seed.md` family `audio translation` — `partial`).

### Fixtures (`src/translate/audio_tests.rs`, `mod tests`)

Upstream contract, read from `open-sse/handlers/audioTranslation.ts:38-120`:
the multipart field is **`file`**, not `audio`; `language` is **not** forwarded
(Whisper translate-to-English has no source-language param — only `prompt`,
`response_format`, `temperature` are copied); and there is **no** request-side
`temperature` validation at all. Fixtures below match that, not a guess.

1. `multipart_file_field_extracted` — a `multipart/form-data` body with `file`
   (mp3 bytes), `model`, `prompt`, `response_format`, `temperature` extracts to a
   typed struct with the right fields. (The upstream field is `file`; a fixture
   written against `audio` will fail against the real endpoint.)
2. `required_fields_enforced` — missing `file` or `model` → 400 with
   `"file is required"` / `"model is required"`, no upstream call.
3. `response_format_json_parsed` — upstream returns a JSON object with `text` →
   forwarded as-is with the upstream `content-type`.
4. `response_format_verbose_json_parsed` — `verbose_json` shape (with `segments`)
   is forwarded, not flattened. The fork does not parse it — it relays bytes plus
   `content-type: application/json`, exactly as upstream does.
5. `response_format_text_passed_through` — plain-text body forwarded with the
   upstream `content-type` echoed (`audioTranslation.ts:` `res.headers.get(
   "content-type") || "application/json"`), not hardcoded `text/plain`.
6. `prompt_and_response_format_forwarded` — `prompt="…"`, `response_format="json"`
   appear in the rebuilt multipart body; `temperature` is stringified via
   `String(val)` like every other extra field.
7. `language_dropped_not_forwarded` — a multipart body carrying `language="en"`
   produces an upstream body with **no** `language` field. This is the upstream
   behaviour (`extraFields` loop only covers prompt/response_format/temperature);
   forwarding `language` would be a silent divergence.
8. `non_multipart_content_type_rejected` — a non-`multipart/form-data` content
   type → 4xx, not a 500 and not a passthrough.

### Implementation

- New file `src/translate/audio.rs` (`pub mod audio;`).
- Public API:
  - `pub struct AudioTranslationRequest { pub file: Vec<u8>,
    pub file_filename: String, pub file_mime: String, pub model: String,
    pub prompt: Option<String>, pub response_format: Option<String>,
    pub temperature: Option<String> }` — `temperature` stays a `String` because
    upstream never parses it (`String(val)`), and `response_format` likewise
    (`None` = upstream default). Do **not** add a `language` field.
  - `pub fn parse_audio_translation_multipart(content_type: &str, body: &[u8]) -> Result<AudioTranslationRequest, AudioTranslateError>`
  - `pub fn build_upstream_multipart(req: &AudioTranslationRequest) -> Result<(Vec<u8>, String), AudioTranslateError>`
    — returns `(body, content_type)`. The fork has no JSON body to build here;
    every `response_format` upstream accepts is still a multipart *request*, only
    the *response* varies. `AudioResponseFormat`/`build_upstream_body(-> Value)`
    from the earlier draft was wrong on both counts.
- Multipart parsing: hand-rolled from the `multipart/form-data` boundary — NO new crate
  (axum's `Multipart` extractor is available; prefer that at the handler layer and keep
  `parse_audio_translation_multipart` as the pure, testable core).
- Wire-in: `src/server/chat.rs:365` is a `raw_passthrough_handler!` macro invocation
  (`raw_passthrough_handler!(passthrough_audio_translations, "audio/translations")`),
  not a hand-written handler — there is no function body to "swap". Remove that
  one macro invocation and write a real `async fn passthrough_audio_translations`
  above it that calls `parse_audio_translation_multipart` →
  `build_upstream_multipart` → the existing `forward_single_provider` path. Keep the
  route in `src/server/mod.rs:59` unchanged. If that is more surface than the gap
  is worth, leave the passthrough and mark the gap `partial` — do NOT half-wire it.
- Do NOT port `audioSpeech.ts` / `audioTranscription.ts` — out of scope.

**Acceptance:**8 fixtures pass; `curl -F file=@x.mp3 -F model=whisper-1
http://127.0.0.1:<port>/v1/audio/translations` against a stub upstream returns the same
body the stub produced (manual smoke, document in the PR).

---

## Execution order

1. `src/translate/helpers.rs` + `helpers_tests.rs` — Gap 1 fixtures → impl → green.
2. Gap 2 fixtures → `adjust_max_tokens` → schema coercion → green.
3. Gap 4 fixtures → `post_tx_compression.rs` → wire-in behind default-OFF flag → green.
4. Gap 5 fixtures → `audio.rs` → swap the passthrough handler → green.
5. Gap 3 fixtures → `deepseek.rs` serialize/parse → binding/validators → green (largest
   chunk; do it last so the smaller gaps land first).

## Definition of done

- [ ] All 77 fixtures above written and passing (`cargo test --lib translate::`):
      Gap 1 = 17, Gap 2 = 22 (9 maxTokens + 13 schema), Gap 3 = 22,
      Gap 4 = 8, Gap 5 = 8.
- [ ] `cargo build --release` succeeds; binary ≤ +1 MB vs baseline.
- [ ] No new clippy warnings introduced (do **not** gate on
      `cargo clippy --all-targets -- -D warnings` — pre-existing warnings make it
      fail on a clean checkout).
- [ ] No new crates in `Cargo.toml`. No `unsafe`. No `build.rs`. No `.github/` edits.
- [ ] Idle RSS at `OMNIROUTE_DATA_DIR=$(mktemp -d) ./target/release/omniroute serve
      --port 20129` ≤ 150 MB (AGENTS.md budget).
- [ ] Update `catchup/ledger/translators.seed.md`: flip the 5 gap rows from `missing` to
      `partial`/`parity` with the fork file paths.
- [ ] Update `catchup/STATE.md` with a one-paragraph tick entry.

Reply `XLATE_DONE catchup/wave-xlate/TASK.md <bytes>` when this SPEC is written; the worker
that implements it replies with the same token plus the fixture/impl paths.
