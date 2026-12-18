# Provider model-id prefixes

Every provider owns a short prefix so a caller can name one provider's
copy of a model unambiguously: `cf/glm-4.7-flash` is Cloudflare's,
`glm/glm-4.7-flash` is Zhipu's. Aggregator models keep their inner
prefix: `cf/GLM/glm-4.7-flash`.

## Defaults and routing

- The default prefix is the provider catalogue alias
  (`src/server/dashboard_assets/providers.json`, `alias` field), or the
  provider id when the catalogue has no alias. Dynamic
  `openai-compatible-*` / `anthropic-compatible-*` providers default to
  their full id.
- Resolution order for a `prefix/model` token: operator custom prefix →
  static provider alias (`claude` → `anthropic`) → catalogue provider id
  (`cloudflare-ai/model`) → catalogue default alias (`cf` →
  `cloudflare-ai`). A custom prefix replaces that provider's default
  token; the canonical provider id always routes.
- All model-string entry points resolve through the same registry:
  chat/completions/responses/messages, combos (including combo steps
  like `cf/model`), passthrough endpoints, search, and the
  `x-omniroute-provider` header (bare prefix or `prefix/model`).
- `GET /v1/models` rows carry `prefix` and `gatewayId`
  (`prefix/model`); the canonical `id` is unchanged.
  `GET /v1/provider-catalog` rows carry `prefix`, `defaultPrefix`, and
  `customPrefix`.

## Management API (management-gated)

`GET /v1/provider-prefixes`

```json
{
  "prefixes": [
    {"provider": "cloudflare-ai", "prefix": "cf",
     "defaultPrefix": "cf", "custom": false}
  ],
  "reserved": ["auto", "combo", "search", "no-think", "sonnet", "opus", "haiku"]
}
```

`PUT /v1/provider-prefixes` with `{"provider": "cloudflare-ai",
"prefix": "cloud"}` sets one prefix; `"prefix": null` (or `""`, or the
default itself) resets it. `{"prefixes": {"cloudflare-ai": "cloud",
"glm": null}}` applies a batch atomically (prefix swaps between two
providers are allowed in one batch). The response is the full GET
payload. Overrides persist in `$DATA_DIR/provider-prefixes.json` and
apply immediately, no restart.

Validation (400, nothing persisted): prefix must be 1–64 chars of
lowercase letters/digits with `.`/`_`/`-` inside; reserved names
(`auto`, `combo`, `search`, `no-think`, `sonnet`, `opus`, `haiku`) are
refused; a prefix may not collide with another provider's effective
prefix, provider id, or static alias.
