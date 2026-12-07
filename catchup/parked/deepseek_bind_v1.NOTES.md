# DeepSeek web-tool binding catch-up

## Ported

- `deepseekWebToolBinding.ts:15-59`: OpenAI tool definition shape and permissive schema handling are represented by serde_json values; nonce is attached as a required string `const` property.
- `deepseekWebTools.ts:50-118`: Ported the request contract serializer only: OpenAI `tools[]` catalogue descriptions/schemas become a system instruction for canonical `<tool>{...}</tool>` output, with a per-request binding.
- `deepseekWebTools.ts:141-198` and `deepseekWebToolBinding.ts:62-150`: not ported; these handle tool conversation replay, response parsing, validation, and malformed-output detection, outside this request-side binding gap.
- The catalogue is caller-supplied `tools[]`; no static catalogue entries are required for this binding subset.

## Call site

The caller should invoke `bind_deepseek_web_tools` in `execute_candidate`, immediately after `translate_request_body` at `src/core/chat_core.rs:2792` (current line), before output clamping and request sanitizers. The patch uses the resolved `cand.model`; the function itself gates on DeepSeek model names. The existing registry has native DeepSeek provider/model entries (`src/registry.rs:655-656`) and other routed DeepSeek model ids (for example lines 401, 420, 441, 457, 480, 508, 547, 655, 678); it has no distinct web-provider marker.

## Behavior pinned

- Non-DeepSeek requests and `enabled == false` are unchanged.
- Existing DeepSeek system tool contracts are preserved as-is; this binding does not merge or overwrite them.
- The focused tests are supplied in `tests_addition.rs` and embedded in the patch under `#[cfg(test)]`.

## Limits

Nonce generation uses only the standard library because adding dependencies is prohibited. The fork has no gateway-wide DeepSeek-web toggle or explicit web-lane identity, so the call-site `enabled` value is `true`, with model-name gating. If “gateway off” means a runtime configuration switch, that switch must be defined before this can be wired faithfully; the callable function already supports that switch. The response-side parser and validation remain a follow-up.
