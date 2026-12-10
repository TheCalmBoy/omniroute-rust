# Translators feature-parity ledger seed

Compares upstream translator files (318 total; ~213 non-CLI under `open-sse/translator/`,
`open-sse/handlers/`) against the fork's `src/translate/` (5 files, hub-and-spoke with
`openai` as the hub).

- **Fork translators** (`catchup/codemap/FORK-CODEMAP.md` §5):
  - `openai_claude.rs` (879) — `openai_request_to_claude`, `claude_response_to_openai`, `openai_response_to_claude`
  - `gemini.rs` (613) — `openai_request_to_gemini`, `gemini_response_to_openai`, `GeminiStreamState`
  - `responses.rs` (1160) — `responses_request_to_chat`, `chat_request_to_responses`, `ResponsesStreamState`
  - `stream.rs` (539) — `ClaudeToOpenaiStream`, `OpenaiToClaudeStream`
  - `mod.rs` (10) — hub

## Translator families

| family | upstream evidence (count) | fork_status | fork equivalent / note | conf |
|---|---|---|---|---|
| openai ↔ claude | `translator/helpers/claudeHelper.ts`, `claudeOutputFormat.ts`, `claudeDeferredTools.ts`, `claudeToolResultText.ts`, `claudeServerWebSearch.ts` (35 files) | partial | fork `openai_claude.rs` covers core request/response/stream; upstream adds deferred tools, server web-search, output-format variants | med |
| openai ↔ gemini | `translator/helpers/geminiHelper.ts`, `geminiFunctionParameters.ts`, `geminiToolCallIds.ts`, `geminiToolsSanitizer.ts`, `geminiTrailingModelTurn.ts`, `geminiPlaceholderArgs.ts` (29 files) | partial | fork `gemini.rs` covers core; upstream adds function-param coercion, tool-id mapping, sanitizer, trailing-model-turn | med |
| openai ↔ responses API | `open-sse/translator/formats.ts`, chatCore request/response translation | partial | fork `responses.rs` (1160) is thorough — closest to parity | high |
| streaming / SSE | `responseTranslator.ts`, `nonStreamingClientTranslate.ts`, `translatedRequestFinalize.ts` (48 files) | partial | fork `stream.rs` + `chat_core.rs` SSE pump; upstream adds non-streaming-client path & post-translation compression | med |
| post-translation compression | `open-sse/handlers/chatCore/postTranslationCompression.ts` | missing | fork compresses inbound before dispatch, not post-translation | med |
| translation failure / error | `open-sse/handlers/chatCore/translationFailure.ts`, `requestTranslationError.ts` | partial | fork folds errors into retry verdict (`TryResult::Next`), no dedicated failure translator | med |
| deepseek web tool binding | `open-sse/translator/deepseekWebTools.ts`, `deepseekWebToolBinding.ts` | missing | fork has a `deepseek` provider entry but no web tool-binding translator | high |
| tool-call helpers (generic) | `translator-helper-*` tests, tool-description coercion, displaced tool results (11 files) | partial | fork handles tool calls inline in chat_core; no generic helper layer | med |
| maxTokens / schema coercion helpers | `translator/helpers/maxTokensHelper.ts`, schema coercion tests | partial | maxTokens shipped (`helpers.rs:29-188`, 19 tests); schema coercion 8 of 18 exports + row 16's default-strip (`schema_guard.rs:283-366`); the 7 functions are **in tree and wired** as of `3097047`+`6d10509` — `chat_core.rs:2889` calls the format-aware `normalize_request_for_wire_in_place`, and `openai_claude.rs:349`/`:521`/`:550` sanitise the `tool_use`/`tool_result` id pair through `claude_wire_tool_id` (one helper for both sides, or Anthropic 400s `unexpected tool_use_id`) | med |
| audio translation | `open-sse/handlers/audioTranslation.ts`, `api/v1/audio/translations` (3) | partial | fork routes `/v1/audio/translations` (passthrough), no dedicated translator | med |
| image / video parts | `translator-ai-sdk-image-parts`, `translator-poe-image-only-user-turn` (4) | partial | **Shipped** `956f14a` — `helpers.rs:196-387`, wired at `gemini.rs:170/175/328`; 19 tests total, 17 of them in the maxTokens block | med |
| i18n / locale translation | `scripts/i18n/*` (109 "other", mostly dashboard locale scripts) | missing | fork ships pre-built dashboard locale JSON, no translation tooling | low |

## Gaps

- **No generic helper layer:** upstream factors max-tokens, schema coercion, and tool-call-id
  handling into reusable helpers; the fork inlines these in `chat_core.rs`.
- **Per-provider web translators:** `deepseek-web` tool binding and other web-session translators
  are absent (consistent with the missing web-session transport — see `executors.seed.md`).
- **Core formats are covered:** openai↔claude, openai↔gemini, openai↔responses, and streaming are
  all present — the fork translates the three main wire formats it routes.
