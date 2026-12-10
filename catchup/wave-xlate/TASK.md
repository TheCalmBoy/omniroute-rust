# TASK: close the remaining translator gaps (Phase 4) — SPEC, NOT IMPLEMENTED

Repo: `omniroute-rust`, branch `catchup/main`. Upstream pin: EDGE
`e5853e435d2c3f613ef20f7d983e14bf0c318ac8` (`catchup/UPSTREAM_PIN.json`, frozen).
This is the worker spec — do NOT implement in this tick.

## Status at 2026-12-10T01:50+0330

Of the original 5 gaps, 2 are shipped, 1 is superseded, 1 is blocked on a missing provider lane, 1 is blocked on a transform that does not exist — and the genuinely open work is **7 functions and 7 fixtures** (Gap 2 schema).

| # | Gap | Status | Evidence |
|---|---|---|---|
| 1 | media parts | **SHIPPED** | `956f14a`; `src/translate/helpers.rs:196-387` (media_data / gemini_media_to_open_ai, 688-line file) |
| 2 | maxTokens | **SHIPPED** | `helpers.rs:29-191` (`provider_max_tokens`, `adjust_max_tokens`, `fit_thinking_to_max_tokens`), 19 inline `#[test]`s at `:441`+ |
| 2 | schema | **OPEN — this task** | 7 fns, 7 fixtures absent; `src/translate/schema_guard.rs` (673 L) already exports 9 different-named fns (`coerce_schema_numeric_fields`, `sanitize_tool_description`, `coerce_tool_schemas`, `has_root_level_schema_union`, `normalize_claude_tool_input_schema`, `sanitize_claude_tool_schemas`, `normalize_claude_request_tool_schemas_in_place`, `normalize_request_tool_schemas`, `normalize_request_tool_schemas_in_place`) — lookaround/`\p{…}` dropping and numeric-string coercion are already there; the 7 below are not |
| 3 | deepseek web | **BLOCKED** | no `deepseek-web` lane |
| 4 | post-tx compression | **BLOCKED** | transform absent (`open-sse/services/compression/*` only; no fork transform) |
| 5 | audio | **SUPERSEDED** | `73e0d7a`; `src/server/chat.rs:451-471` (`passthrough_audio_translations` rewrites `model` to the native id; passthrough macros at `:483-493`) |

Do not re-open a shipped/superseded gap. `wave-xlate/TASK.md` has no size cap; it is the *closing* spec for Gap 2 schema only, rewritten after correcting the scope gate and the sha of the audio shipping commit.

Note: the 7 fixtures go in `src/translate/schema_guard_tests.rs`, which exists (418 L, `#[cfg(test)] mod schema_guard_tests` at `mod.rs:16`) — the worker appends to it, it does not create it.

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

## §1 Gap 2 — schema coercion (THE OPEN WORK)

Upstream: `open-sse/translator/helpers/schemaCoercion.ts` @ `e5853e43` — **820 lines, 18 `export` items**.
Fork's `src/translate/schema_guard.rs` (673 lines) mirrors 8 of them.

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

**Scope gate + order (load-bearing):** `open-sse/translator/index.ts:824-843` fixes the
sequence: string-sentinels run **before** `coerceToolSchemas`, enum-sentinels **after**
`sanitizeToolDescriptions`, and both only when `targetFormat === OPENAI_RESPONSES`; the
empty-reasoning injection runs only when `targetFormat === OPENAI` **and**
`!requiresExplicitReasoningReplay`. The fork invokes
`schema_guard::normalize_request_tool_schemas_in_place` at `src/core/chat_core.rs:2883`
(the same pre-serialisation pass), but that function takes no format argument and fuses
coerce+sanitize. Add a format-aware entry point (or split the in-place fn) and call it from
`:2883` with `wire_format` (`ProvFormat`) so the three gates and the string→coerce→enum
order match upstream. `requiresReasoningReplay` is defined in
`open-sse/services/reasoningCache.ts` (`REASONING_REPLAY_PROVIDERS` +
`REASONING_REPLAY_MODEL_PATTERNS`); the fork has no equivalent — port that predicate behind
function #7 instead of guessing providers.

### The 7 functions to write (verified absent)

1. `inject_optional_enum_omission_sentinel(schema: &Value) -> Value` — `:449`.
2. `inject_optional_enum_omission_for_tools(tools: &Value) -> Value` — `:466`.
3. `inject_optional_string_omission_sentinel(schema: &Value) -> Value` — `:480`.
4. `inject_optional_string_omission_for_tools(tools: &Value) -> Value` — `:497`.
5. `sanitize_tool_id(id: Option<&str>) -> String` — upstream `:522-526`.
6. `sanitize_tool_descriptions(tools: &Value) -> Value` — map the fork's per-tool `sanitize_tool_description` (`schema_guard.rs:388`) over the array.
7. `inject_empty_reasoning_content_for_tool_calls(messages: &Value, provider: &str, model: &str) -> Value` — `:528-549`; predicate per `open-sse/services/reasoningCache.ts`.

### Fixtures — write these FIRST in `src/translate/schema_guard_tests.rs`

1. `enum_omission_sentinel_added_to_optional_enum_property`
2. `enum_omission_for_tools_maps_each_tool_schema`
3. `string_omission_sentinel_added_to_optional_string_property`
4. `string_omission_for_tools_maps_each_tool_schema`
5. `tool_id_replaces_illegal_chars_and_keeps_them_all`
6. `tool_id_falls_back_to_tool_uuid_when_empty`
7. `empty_reasoning_content_injected_only_when_replay_is_required`

### Implementation
- Put exports in `src/translate/schema_guard.rs`.
- `sanitize_tool_id`: `uuid` v4 is already a dependency — `format!("tool_{}", Uuid::new_v4().to_string().replace('-', "_"))` matches upstream's fallback shape.
- `chat_core.rs:2883` is the only call-site change (pass `wire_format`); all logic stays in `schema_guard.rs`.
- Do not add a second `include_str!` table or a new `mod` beyond `schema_guard_tests`.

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

- [ ] 7 fixtures exist in `src/translate/schema_guard_tests.rs` and fail before the impl.
- [ ] 7 functions are exported from `schema_guard.rs`; `mod.rs` unchanged except the existing `mod schema_guard_tests`.
- [ ] `chat_core.rs:2883` passes `wire_format`; omission injectors gate on `ProvFormat::OpenAIResponses`, reasoning on `ProvFormat::OpenAI` + the replay predicate.
- [ ] `Cargo.toml`/`Cargo.lock` untouched; no `unsafe`; no `.github/` edit. CI green is the verification (no local cargo).

## Execution order

1. **§1 (Gap 2 schema)** — Highest value.
2. **§2 (Gap 3 deepseek)** — After `deepseek-web` lane lands.
3. **§3 (Gap 4 compression)** — After transform spec lands.
