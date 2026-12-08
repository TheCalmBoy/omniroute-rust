# TASK: close the 5 MISSING translator gaps (Phase 4) — SPEC, NOT IMPLEMENTED

Repo: `omniroute-rust`, branch `catchup/main`. Upstream pin: EDGE
`e5853e435d2c3f613ef20f7d983e14bf0c318ac8` (see `catchup/UPSTREAM_PIN.json`).
This is the worker spec — do NOT implement in this tick.

**Status at 2026-12-08T03:05+0330 — 3 of the 5 gaps are SHIPPED or SUPERSEDED.**

Open surface = **Gap 3 (22, largest) + Gap 4 (8) + Gap 2 schema (6) = 36 fixtures**.
Do not re-open a shipped gap because it still appears further down.

- **Gap 1 (media parts) → SHIPPED, `956f14a`.** `src/translate/helpers.rs:196-387`
  exports `media_data`, `gemini_media_to_open_ai`, `video_part_to_gemini`, `audio_part_to_gemini`,
  `audio_url_part_to_gemini`, `gemini_inline_passthrough`, `claude_source_to_inline`,
  `raw_data_string_to_inline`; wired at `src/translate/gemini.rs:170,175,328`.
  **Do not write Gap 1 fixtures. Do not port `mediaContentParts.ts`.** Its 17 fixtures were
  the xlate-media worker's and are already green. Verified this tick: all eight fns
  exist at those lines; `gemini.rs:170/175/229/328` and
  `openai_claude.rs:91/601` are the wiring sites; `helpers.rs` is 688 lines / 19 `#[test]`
  (unchanged since the header was written).
- **Gap 5 (audio) → SUPERSEDED by `catchup/queue/audio-routing/TASK.md`.** Routing is done
  in `73e0d7a` (`src/server/chat.rs:451-471` rewrites the multipart `model` part to the
  native id, boundary preserved). This section must NOT be implemented.
- **Gap 2's maxTokens half → SHIPPED.** `helpers.rs:67` `adjust_max_tokens(body, MaxTokensOptions) -> i64`,
  `fit_thinking_to_max_tokens` (:91), `coerce_output_tokens` (:133), `requested_output_tokens` (:54),
  19 `#[test]`s total in `helpers.rs` (:390-530 maxTokens/rounding/ceiling block, plus one
  `coercion_fixtures_match_exact_expected_schemas` at `:678`). The schema half is **not**
  done: 7 exports are present (`schema_guard.rs:283/388/423/525/545/605` + the private
  `chat_core.rs:329`) and the open set is **7 functions** — the four
  `inject_optional_*`, `sanitize_tool_id`, `sanitize_tool_descriptions`,
  `inject_empty_reasoning_content_for_tool_calls` — with **7 fixtures**, plus 1 optional
  row-16 placeholder test. See the §2-precision pass at the bottom of this file for the
  full read-verified table; the tick-40 "6" undercounted by one (`sanitize_tool_id`).

**Open surface = Gap 3 (22, largest) + Gap 4 (8) + Gap 2 schema (7 functions, 7 fixtures
  + 1 optional) = 36–38 fixtures.** The "(13)" number in the Gap 2 section is the stale
  list of upstream export *names*, not a fixture budget. Rows 1-8 and 17 are already in
  the tree or are a rename/const; only row 16 has a 20-line behavioural gap inside an
  existing function.

| # | Upstream export | In `src/`? | Where |
|---|---|---|---|
| 1 | `coerce_schema_numeric_fields` | yes | `schema_guard.rs:283` |
| 2 | `strip_invalid_regex_patterns` | private | `chat_core.rs:329` |
| 3 | `strip_unsupported_regex_patterns` | private-ish | needs `hasUnsupportedRegexSyntax` (lookbehind, `\p{Script=…}`) — the invalid-syntax half is `is_malformed_regex` `:315` + `:329` |
| 4 | `sanitize_tool_description` | yes | `schema_guard.rs:388` |
| 5 | `coerce_tool_schemas` | yes | `schema_guard.rs:423` |
| 6 | `has_root_level_schema_union` | yes | `schema_guard.rs:525` |
| 7 | `normalize_claude_tool_input_schema` | yes | `schema_guard.rs:545` |
| 8 | `sanitize_claude_tool_schemas` | yes | `schema_guard.rs:605` |
| 9 | `inject_optional_enum_omission_sentinel` | **no** | grep 0 hits |
| 10 | `inject_optional_enum_omission_for_tools` | **no** | grep 0 hits |
| 11 | `inject_optional_string_omission_sentinel` | **no** | grep 0 hits |
| 12 | `inject_optional_string_omission_for_tools` | **no** | grep 0 hits |
| 13 | `sanitize_tool_id` | **no** | grep 0 hits |
| 14 | `sanitize_tool_descriptions` | **no** | grep 0 hits |
| 15 | `inject_empty_reasoning_content_for_tool_calls` | **no** | grep 0 hits |
| 16 | `strip_invalid_schema_constructs` | **60% shipped, not absent** — `coerce_schema_numeric_fields` `:283-366` implements the body upstream `:616-705` does (`default` strip `:290`, lookbehind/`\p{` drop `:292-298`, numeric coercion `:300-313`, `keep_opaque_object_schemas_open` `:361`). Missing is only the placeholder→`{}` coercion and indexed-object→array coercion (`coerceIndexedObjectToArray`, upstream `:601-610`) | new 20-line helper, not a new export |
| 17 | `SCHEMA_SIZE_LIMIT_FIELDS` | **no** as a name — but `SIZE_LIMIT_FIELDS` at `schema_guard.rs:46` is the identical 6-element set (`:30-39`). Rename, do not port | rename `SIZE_LIMIT_FIELDS` → the upstream name, or export an alias |
| 18 | `sanitize_claude_tool_schema` (singular) | **not a task — does not exist upstream.** The 18th export is the plural `sanitizeClaudeToolSchemas` `:814`, fork `:605` | delete this row; it is phantom |

18 upstream names, 17 fork-candidate names. Re-verified by **read** at 2026-12-08T07:35
(the grep-only claim was wrong on two of them):

- **Verified absent by grep, rows 9-15 and 17 as a *name*** — but 17 is not absent:
  `SIZE_LIMIT_FIELDS` at `schema_guard.rs:46` is the identical 6-element set. **9
  confirmed-absent functions** (rows 9-15) + row 17 = 10 names.
- **Verified present by grep, rows 1, 2, 4, 5, 6, 7, 8** — 7 names, 7 exports.
- **Row 3 is a private implementation detail already covered** (`is_malformed_regex`
  `chat_core.rs:315` + `:329`; the blacklist half is the real port).
- **Row 16 is NOT unverified any more** — read confirms 60% shipped: see the table.
- **Row 18 is phantom** — the 18th upstream export is the *plural*.

**Final work list — 7 functions, 7 fixtures, not 13 and not 9.** The 13 was a list of
upstream *export names* (18 exports, 12 of which the fork has or folds into an existing
function). The 9 double-counted the four `inject_optional_*` pairs.

- 6 × `inject_optional_{enum,string}_omission_{sentinel,for_tools}` — four functions,
  one fixture each.
- 1 × `sanitize_tool_id` — confirmed real this session: no `sanitize_tool_id`, no
  `/[^a-zA-Z0-9_-]/` class anywhere under `src/`.
- 1 × `sanitize_tool_descriptions` — a 1-line bulk wrapper over the existing
  single-tool function; the behaviour is already covered by
  `whole_body_pass_chains_both_steps`.
- 1 × `inject_empty_reasoning_content_for_tool_calls` — three-arg signature mandatory.

Plus 1 optional row-16 helper test if written separately. Rows 1-8 need no new code,
and row 17 is a rename of the existing `SIZE_LIMIT_FIELDS` const.

The earlier `9 new exports / 10 if row 16 is confirmed` phrasing is **retracted**: row
16 is confirmed by read, and it is not a new export. It is a behavioural gap inside
an existing function. The tick-40 "6" was right about the count of *fixtures* and
wrong about *which* names produced them (it had dropped rows 13-16 from the grep
list, then under-corrected).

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

² **Re-checked 2026-12-06 against newer heads** `2d2ca257…` and
`3a3e817aa971ae1cd31da1bd128c82badec5d1c9` (`release/v3.8.55`, +? commits).
11 of the 12 cited paths are byte-identical. Only `open-sse/services/compression/
strategySelector.ts` (Gap 4) moved: a `projectGeminiToolOutputs` wrapper around
`applyCompression` (+19/−2) — a Gemini-specific tool-output shim, not part of the
deferred-stage contract Gap 4 ports. Gap 4's target, `postTranslationCompression.ts`,
is unchanged. **No text here changes. Do not re-pin** (`catchup/UPSTREAM_PIN.json` is
`"frozen": true`).

## Constants to reuse (do NOT re-derive)

From upstream `open-sse/config/constants.ts:188` and `:191`:
`DEFAULT_MAX_TOKENS = 64000`, `DEFAULT_MIN_TOKENS = 32000`. The fork has no
equivalent constant file — add `pub const DEFAULT_MAX_TOKENS: u32 = 64000;` and
`pub const DEFAULT_MIN_TOKENS: u32 = 32000;` in the maxTokens module.

---

## Gap 1 (highest value) — image / video part translation (media parts)

Upstream: `mediaContentParts.ts` — pure, stateless, two exports:
`geminiMediaToOpenAI(part)` and `videoPartToGemini(part)`.

### Fixtures (check, do not create — see the stale block below)

> **STALE — do not write these. Gap 1 shipped `956f14a`.** `mediaData` is already
> exported from `src/translate/helpers.rs:196-387` (verified by read: 9 fns,
> `gemini_media_to_open_ai` `:196`, `video_part_to_gemini` `:247`,
> `audio_part_to_gemini` `:300`, `audio_url_part_to_gemini` `:340`,
> `gemini_inline_passthrough` `:360`, `claude_source_to_inline` `:372`,
> `raw_data_string_to_inline` `:379`, `media_data` `:387`), wired at
> `gemini.rs:170/175/328`, and the 17 upstream fixtures are green. `helpers.rs` is
> **688 lines with 19 `#[test]`s** (`#[cfg(test)] mod tests` `:389` → `:688`).
> Read `helpers.rs` and confirm each bullet below is covered by one of those 19
> tests. If one is genuinely absent, that is the only work in this section.
> **Do not create `src/translate/helpers_tests.rs`.** It does not exist and should not:
> the shipped tests are inline in `helpers.rs`, and adding a sibling module would
> duplicate the 19 `#[test]`s. The `mod.rs` currently registers only
> `mod schema_guard_tests` (line 17) — that file is correct.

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

**The fixture list below is a checklist, not work.** Every row is either
already green in the shipped `#[test]`s or superseded. Rewrite the file with this
header before editing:

> **This spec is stale. Do not implement.** Status: Gap 1 shipped `956f14a`,
> Gap 2 maxTokens shipped (19 `#[test]`s in `helpers.rs`, incl. all 9 A-items),
> Gap 5 superseded `73e0d7a`, Gap 2 schema mostly shipped
> (`schema_guard_tests.rs`, 418 L). See the status table at the top and the
> DoD block at the bottom — the open surface is 6 schema exports + 3 more
> (Gap 3, Gap 4).

- New file `src/translate/helpers_tests.rs` (`#[cfg(test)]` only, registered in
  `mod.rs`): **WRONG — the file does not exist and should not be created.**
  `helpers_tests.rs` is referenced in the task history but absent from
  `src/translate/`. The shipped tests are **inline in `helpers.rs`** (`#[cfg(test)]
  mod tests` at `:389`, 19 `#[test]`s through `:688`). A new
  `helpers_tests.rs` would duplicate them and, more importantly, a module
  declaration at `:17` would be the only registration point — check
  `grep -n 'mod .*_tests' src/translate/mod.rs` before creating anything.
- New file `src/translate/helpers.rs` (`pub mod helpers;` in `mod.rs`):
  **wrong — the file already exists at 688 lines and holds `adjust_max_tokens`
  and friends.**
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
   gain an empty `reasoning_content` field. (Covered by the
   `inject_empty_reasoning_content_for_tool_calls` test; the single-fixture split
   below is the budget.)
10. `invalid_schema_constructs_stripped` — placeholders and indexed-object-as-array
    (`{"0":a,"1":b}`) coerced to a real array. **Fold this into the
    `coerce_schema_numeric_fields` implementation, not into a new export.** Row 16's
    missing 40% is exactly this behaviour; the existing
    `opaque_object_schemas_are_opened` / `defaults_are_stripped_recursively` /
    `multi_branch_unions_are_preserved` / `required_names_are_not_repaired` tests
    already cover the other 60%. The worker adds **one test** for the
    placeholder/indexed-array path, not a new fixture name.
11. `root_level_union_detected` — `hasRootLevelSchemaUnion` true when `anyOf`,
    `oneOf` **or `allOf`** present at the schema root; false otherwise (all three
    are in `CLAUDE_ROOT_UNION_KEYWORDS`).
12. `claude_tool_input_schema_normalized` — object-shaped union branches merged,
    `required` union computed.
13. `claude_tool_schemas_bulk` — `sanitizeClaudeToolSchemas(tools)` maps over
    `tools[*].input_schema` and returns the sanitized array.

### Implementation

- **Layout — do not use the plan's split.** The stale bullet said "extend `helpers.rs`
  (or a sibling file, e.g. `src/translate/schema_coercion.rs`)". `helpers.rs` is already a
  flat 688-line module holding the maxTokens functions inline, and `schema_guard.rs`
  (673 lines) already owns the six tool-schema functions. Put the **six real exports**
  in `schema_guard.rs` next to the existing `sanitize_*`/`normalize_*` pair, and add
  `pub mod schema_coercion;` only if the worker prefers a separate file — one file is
  enough for this size. Do not split files that already hold the code, and do not
  duplicate `coerce_tool_schema`.
- Public API (all `pub fn`, all in `schema_guard.rs` unless noted) — the `**NEW**`
  column is the authoritative work list. The stale `9 new exports` and the phantom
  `SCHEMA_SIZE_LIMIT_FIELDS` const are both superseded: row 17 is the existing
  `SIZE_LIMIT_FIELDS` const at `:46`, and row 16 is a helper, not a function.
  - `pub const SCHEMA_SIZE_LIMIT_FIELDS: &[&str] = &[ /* mirror upstream set */ ];`
  - `pub fn coerce_schema_numeric_fields(schema: &Value) -> Value` — **exists** (`:283`).
  - `pub fn sanitize_tool_description(tool: &Value) -> Value` — **exists** (`:388`).
  - `pub fn sanitize_tool_descriptions(tools: &Value) -> Value` — **NEW** (the bulk
    variant; the single-tool one exists, the array one does not).
  - `pub fn coerce_tool_schemas(tools: &Value) -> Value` — **exists** (`:423`).
  - `pub fn inject_optional_enum_omission_sentinel(schema: &Value) -> Value` — **NEW**.
  - `pub fn inject_optional_enum_omission_for_tools(tools: &Value) -> Value` — **NEW**.
  - `pub fn inject_optional_string_omission_sentinel(schema: &Value) -> Value` — **NEW**.
  - `pub fn inject_optional_string_omission_for_tools(tools: &Value) -> Value` — **NEW**.
  - `pub fn sanitize_tool_id(id: Option<&str>) -> String` — **NEW**.
  - `pub fn inject_empty_reasoning_content_for_tool_calls(messages: &Value, provider: &str, model: &str) -> Value` —
    **NEW** (three args; the draft's one-arg `fn(content)` cannot gate on
    `requiresReasoningReplay`).
  - `pub fn strip_invalid_schema_constructs(schema: &Value) -> Value` — **NEW**.
  - `pub fn has_root_level_schema_union(schema: &Value) -> bool` — **exists** (`:525`).
  - `pub fn normalize_claude_tool_input_schema(schema: &Value) -> Value` — **exists**
    (`:545`).
  - `pub fn sanitize_claude_tool_schemas(tools: &Value) -> Value` — **exists**
    (`:605`); maps over `tools[*].input_schema`, **not** `parameters`; tools without
    `input_schema` pass through unchanged (`schemaCoercion.ts:814`).
    `pub fn sanitize_claude_tool_schema(schema: &Value) -> Value` (singular) does
    **not** exist upstream in the fork's surface and is *not* a separate port — the
    upstream name is plural. If a worker greps for the singular, it will hit 0 and
    should treat that as "use the plural".
  - `pub fn strip_unsupported_regex_patterns(schema: &Value) -> Value` — **NOT STARTED**.
    The invalid-syntax half exists as `is_malformed_regex` (`core/chat_core.rs:315`) +
    `strip_invalid_regex_patterns` (`:329`, private, re-export it). The *blacklist*
    `hasUnsupportedRegexSyntax` (lookbehind, `\p{Script=…}`) has no fork equivalent:
    grep `Script=` and `unsupported` under `src/` first; if 0, this is the one genuine
    port item in this row.
  - `pub fn strip_invalid_regex_patterns(schema: &Value, removed: &mut usize) -> Value` —
    **exists** as `fn` in `core/chat_core.rs:329`; re-export/wrap, do not copy.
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
- **Precise fork gap for Gap 2 — 6 functions + 1 const must be created, not 11 + 1.**
  Verified by grep of the whole of `src/` (not just `src/translate/`) at
  `c85c434` **and again in the working tree** (same result; no src/ writer since
  `00:51`):
  *Already present:*
  `coerce_schema_numeric_fields` `schema_guard.rs:283`, `sanitize_tool_description`
  `:388`, `coerce_tool_schemas` `:423`, `has_root_level_schema_union` `:525`,
  `normalize_claude_tool_input_schema` `:545`, `sanitize_claude_tool_schemas`
  `:605`, `helpers.rs:540 coerce_tool_schema` (recursive over
  `properties`/`patternProperties`/`definitions`/`$defs`/`items`/`anyOf`/`oneOf`/
  `allOf`; wired `gemini.rs:229`, `openai_claude.rs:91/601`; 1 test hit at
  `helpers.rs:678`), **and**
  `strip_invalid_regex_patterns` at `core/chat_core.rs:329` (`fn`, private, called
  from `normalize_openrouter_tool_schema` `:382-432`; re-export or wrap, never
  re-implement the recursion).
  *Genuinely absent — this is the work:*
  `inject_optional_enum_omission_sentinel`, `inject_optional_enum_omission_for_tools`,
  `inject_optional_string_omission_sentinel`, `inject_optional_string_omission_for_tools`,
  `sanitize_tool_id`, `sanitize_tool_descriptions`, and
  `inject_empty_reasoning_content_for_tool_calls`. Plus the const
  `SCHEMA_SIZE_LIMIT_FIELDS`.
  Also absent: `strip_unsupported_regex_patterns` as a **`translate`** function.
  Its behaviour exists as `is_malformed_regex` (`core/chat_core.rs:315`) +
  `strip_invalid_regex_patterns` (`:329`); the upstream *blacklist*
  (`hasUnsupportedRegexSyntax` — lookbehind, `\p{Script=…}`) has **not** been
  ported, so that one is real new work if the worker wants full parity.
  Absent-name grep is 0 for all seven (`enum_omission` / `sentinel` /
  `size_limit_fields` → 0 hits under `src/translate/`).
  - **Fixture accounting is also stale — it is 6, not 13.** `schema_guard_tests.rs`
    (418 L, registered at `mod.rs:17`) already contains fixtures for
    numeric coercion, the regex strip, recursive coercion, `hasRootLevelSchemaUnion`
    (all three keywords), `normalizeClaudeToolInputSchema` (incl. the `allOf`-only
    `required` rule) and `sanitizeClaudeToolSchemas`, plus the whole-body
    `coerceToolSchemas`+`sanitizeToolDescriptions` pass. Only the 9 exports
    in the table rows 9-17 that are absent (13 `sanitize_tool_id`,
    14 `sanitize_tool_descriptions`, 9-12 `inject_optional_*`, 15
    `inject_empty_reasoning_content_for_tool_calls`, 16
    `strip_invalid_schema_constructs` if the read confirms, 17
    `SCHEMA_SIZE_LIMIT_FIELDS`) need fixtures.
- Regex validation: use `fancy-regex` (already in `Cargo.toml`). `Regex::new(...).is_ok()`
  ≈ `stripInvalidRegexPatterns`. `stripUnsupportedRegexPatterns` is a syntactic
  blacklist (lookbehind, `\p{Script=…}` etc.) — port the upstream predicate `hasUnsupportedRegexSyntax`.
- Wire-in: the port is **not** a `chat_core.rs` replacement. `adjust_max_tokens` is
  already wired at `src/translate/gemini.rs:252` and
  `src/translate/openai_claude.rs:31/:412`, with `provider_max_tokens` at
  `src/core/chat_core.rs:2812`. Port the missing behaviour into `MaxTokensOptions`
  and leave those three call sites live. The schema half is **already wired at both
  seams** — verified by read this tick: `normalize_request_tool_schemas_in_place` is at
  `schema_guard.rs:657` and `normalize_claude_request_tool_schemas_in_place` at
  `:631`, and both are called from `src/core/chat_core.rs:2863` and `:2869`. (The
  earlier `:2844`/`:2850` and `:657`/`:631` citations were taken from the file while
  it was being edited; **re-grep both before applying any patch.** The shape is stable:
  both seams are in `schema_guard.rs` below `:627`, both are `pub fn … _in_place(body: &mut Value) -> bool`,
  and both sit directly after `normalize_request_tool_schemas(body) -> Value`.)
  So **no `chat_core.rs` edit is needed for the schema half at all** — only the 9
  exports have to be reached from the tool-emitting translation paths. Do not change
  existing observable behaviour unless a fixture demands it.

**Acceptance:7 new schema fixtures (one per function in the §2-precision work list) + the
  9 maxTokens fixtures already green; `schema_guard_tests.rs` and `helpers.rs` tests
  still pass. The worker writes only what a new function does not have yet — expect
  **7 new `#[test]`s, not 13** — and writes them BEFORE the implementation. Rows 1-8
  need a confirmation read only; row 16 is one extra helper test if written separately;
  row 17 is a rename.

## Gap 2-precision pass (2026-12-08T07:30+0330) — supersedes the "9 vs 10" question

Read (not grep) `open-sse/translator/helpers/schemaCoercion.ts` @`e5853e43`: it is **820
lines with 18 `export` items** — `SCHEMA_SIZE_LIMIT_FIELDS` `:14`, `coerceSchemaNumericFields`
`:116`, `stripUnsupportedRegexPatterns` `:224`, `stripInvalidRegexPatterns` `:252`,
`sanitizeToolDescription` `:299`, `coerceToolSchemas` `:329`, `injectOptionalEnumOmissionSentinel`
`:449`, `injectOptionalEnumOmissionForTools` `:466`, `injectOptionalStringOmissionSentinel`
`:480`, `injectOptionalStringOmissionForTools` `:497`, `sanitizeToolDescriptions`
`:517`, `sanitizeToolId` `:522`, `injectEmptyReasoningContentForToolCalls` `:528`,
`stripInvalidSchemaConstructs` `:616`, `hasRootLevelSchemaUnion` `:739`,
`normalizeClaudeToolInputSchema` `:767`, `sanitizeClaudeToolSchema` `:802`,
`sanitizeClaudeToolSchemas` `:814`. The fork's `schema_guard.rs` (`:283`+ `:673`
lines) mirrors 8 of them. Corrections to the table above:

- **Row 16 is present and verified by read, not grep.** `strip_invalid_schema_constructs`
  is NOT in `schema_guard.rs` (grep 0), but `coerce_schema_numeric_fields` at
  `:283-366` already implements its body upstream calls `:616-705`: it strips
  `default` (`:290`), drops lookbehind/`\p{` patterns via `has_unsupported_regex_syntax`
  (`:292-298`), coerces numeric constraints (`:300-313`), and opens opaque object
  schemas (`:361`, `keep_opaque_object_schemas_open` `:61-74`). What is **not**
  ported is the placeholder (`"[MaxDepth]"`) → `{}` coercion and the
  indexed-object→array coercion (`coerceIndexedObjectToArray`, `:601-610`). So row 16
  is **60% shipped; the missing 40% is a new 20-line helper**, not a new export.
  The spec's "unverified" and DoD's "row 16 needs a read" are now closed: read
  confirms the fork is missing the *placeholder/indexed-array* semantics only.
- **Row 17 `SCHEMA_SIZE_LIMIT_FIELDS` is `new` and is a `const`, not a function.**
  Upstream `:14-21` is `ReadonlySet<string>` of `minLength, maxLength, minItems,
  maxItems, minProperties, maxProperties`. Fork has no such *export name* (grep 0),
  but `SIZE_LIMIT_FIELDS` at `schema_guard.rs:46` is the identical 6-element set
  (`:30-39`, exactly the six upstream names, in the same order). This is a
  rename-or-alias, not a port — 2 lines.
- **Row 18 (`sanitizeClaudeToolSchema`, singular) does NOT exist upstream** — the
  18th export is the plural `sanitizeClaudeToolSchemas` `:814`, which the fork has at
  `:605`. Row 18 was a phantom row in the earlier table; it is not a task.
- **`sanitizeToolId` is a real port, but small.** Upstream `:522` is
  `export function sanitizeToolId(id) { return id ? id.replace(/[^a-zA-Z0-9_-]/g, '_').slice(0, 64) || 'call_…' : 'call_…'; }`.
  This session grepped the whole of `src/`: there is **no** `sanitize_tool_id`, and
  **no** `/[^a-zA-Z0-9_-]/` character class anywhere (the `call_` hits at
  `chat_core.rs:2006/2520/4037` are `format!("call_{index}")` fallbacks for *synthesizing*
  ids, not sanitizing incoming ones). So the 64-char truncation and the
  non-alnum→`_` replacement are genuinely absent. It is a 15-line function, not a
  port of a 48 KB file — but it is one of the 6 real exports, and it is the cheapest
  win in the gap.

**Net — and this is the work list for the worker, in priority order:**

1. `sanitize_tool_descriptions(tools: &Value) -> Value` — bulk wrapper, 1 line over the
   existing `sanitize_tool_description`. **Dozens of fixtures already cover this path**
   (`whole_body_pass_chains_both_steps`,
   `bodies_without_tools_are_returned_untouched`); the only new unit is the bulk
   function itself, so this is a **wrapper plus a 2-line test**, not a port.
2. `sanitize_tool_id(id: Option<&str>) -> String` — replace `/[^a-zA-Z0-9_-]/g` with
   `_`, truncate to 64, fall back to `call_<n>`. This session confirmed there is no
   existing char class anywhere under `src/`, so the truncation and replacement are
   genuinely absent. One fixture. **This is the cheapest real win in the gap.**
3. `inject_optional_enum_omission_sentinel` / `…_for_tools` — one fixture each.
4. `inject_optional_string_omission_sentinel` / `…_for_tools` — one fixture each.
5. `inject_empty_reasoning_content_for_tool_calls(messages, provider, model)` — one
   fixture; the two-arg signature is mandatory (see the three corrections below).

**That is 7 functions and 7 fixtures**, not 13 and not 9. The 13 was a list of
upstream *export names* (18 exports, 12 of which the fork has or folds into an
existing function). The `9` in the earlier paragraph double-counted the four
`inject_optional_*` pairs as if they were four separate budgets. **Expect 7.**
Add the row 16 placeholder test (1 more) and, if the worker splits row 17 into an
exported alias rather than a rename, 1 more — **8 at most, still not 13.**

Write the fixtures FIRST, then settle the `sanitize_tool_id` char class against the
grep in §Implementation below (this session's grep already settled it: **no match**,
so the port is real), then size the task to what that says. **Do not write a fixture
for an export the fork already has** (rows 1-8).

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

## Execution order

1. Gap 2 fixtures → the 6 real exports + the `SIZE_LIMIT_FIELDS` rename in
  `schema_guard.rs` (`coerce_schema_numeric_fields` exists at `:283`;
  `helpers.rs:540 coerce_tool_schema` also exists and is already wired at
  `gemini.rs:229` / `openai_claude.rs:91,601` — neither is new work) → green.
2. Gap 4 fixtures → `src/translate/post_tx_compression.rs` → wire-in behind default-OFF flag →
  green. 8 fixtures, no wire-up risk; run it second so the ledger row closes while
  the big chunk is still open.
3. Gap 3 fixtures → `src/translate/deepseek.rs` serialize/parse → binding/validators → green.
  22 fixtures and the largest chunk; last by choice, not by fit.

## Definition of done — status

- [x] Gap 1 (17 fixtures) — shipped `956f14a`, wired at `gemini.rs:170/175/328`.
- [x] Gap 5 (8 fixtures) — superseded by `catchup/queue/audio-routing` (`73e0d7a`).
- [x] Gap 2 maxTokens (9 fixtures) — shipped inline in `helpers.rs:67-188`,
      verified this tick: 19 `#[test]`s in the file, `:390-530` is the maxTokens/
      ceiling block, `:678` is the schema-coercion fixture runner.
- [x] **Gap 2 schema — fixtures 1-5 and 11-13 are written; fixtures 6-10 are the whole
      gap.** `src/translate/schema_guard_tests.rs` (418 L, `#[cfg(test)] mod
      schema_guard_tests` in `mod.rs:17`) already carries fixture 1
      (`numeric_strings_become_numbers`), fixture 2 (the lookaround/unicode-pattern
      family — `coerce_schema_numeric_fields` drops both), fixture 4
      (`null_description_becomes_empty_string` /
      `numeric_description_becomes_string` /
      `claude_description_is_normalized_and_strings_survive`), fixture 5
      (`coerce_tool_schemas` recursive — `gemini_function_declarations_are_coerced`,
      `coerceToolSchemas` wiring), fixture 10-ish (`opaque_object_schemas_are_opened`,
      `defaults_are_stripped_recursively`, `multi_branch_unions_are_preserved`,
      `required_names_are_not_repaired`), fixtures 11-13
      (`has_root_level_schema_union` / `normalize_claude_tool_input_schema` /
      `sanitize_claude_tool_schemas` — `claude_root_any_of_is_flattened`,
      `claude_all_of_merges_required_first_occurrence_wins`,
      `claude_flatten_skips_non_object_branches_and_nested_unions`, plus
      `claude_wire_in_is_scoped_to_tools`), plus the whole-body
      `coerceToolSchemas`+`sanitizeToolDescriptions` pass
      (`whole_body_pass_chains_both_steps`, `bodies_without_tools_are_returned_untouched`).
      Read (not just grep) confirms 14 `#[test]`s at `schema_guard_tests.rs:340-418`
      and 19 `#[test]`s in `helpers.rs` (`:389`-`:688`) = 33 schema/maxTokens tests
      already green in the file.
      **The genuinely missing set is 4 functions + 2 single-tool helpers:**
      `inject_optional_enum_omission_sentinel`, `inject_optional_enum_omission_for_tools`,
      `inject_optional_string_omission_sentinel`, `inject_optional_string_omission_for_tools`,
      `sanitize_tool_id`, `sanitize_tool_descriptions`, and
      `inject_empty_reasoning_content_for_tool_calls`. Fixtures: 9 (4
      `inject_optional_*` + `sanitize_tool_id` + `sanitize_tool_descriptions` +
      `inject_empty_reasoning_content_for_tool_calls`), **not 13**. Rows 1-8 need a
      confirmation read only; row 16 is a ~20-line helper that folds into
      `coerce_schema_numeric_fields`; row 17 is the `SIZE_LIMIT_FIELDS` rename.
      **`strip_invalid_schema_constructs` as a named export: do not write it.**
- [ ] Gap 3 (22 fixtures) — `deepseek_webBinding` / `parseDeepSeekToolCalls` /
      `finalizeBoundCalls` have no fork equivalent; `src/core/chat_core.rs` contains
      `deepseek` text but no tool binding.
- [ ] Gap 4 (8 fixtures) — `select_post_translation_compression_body` does **not**
      exist: grep of `src/` returns 0 hits for it and for any
      `post_translation` symbol, so the plan's citation is stale (it was written
      when the symbol was expected in `helpers.rs:175-185`; verified this tick:
      `:175` is `request_output_tokens`, `:185` closes `fit_thinking_to_max_tokens`).
      The deferred compression stage is still the only Gap 4 work; drop the
      existence claim and start from the 8 fixtures.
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
