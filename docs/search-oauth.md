# Search executors and generic OAuth refresh

## Search (`POST /v1/search`)

One normalized request shape, translated per provider (Tavily, Exa,
Brave, Serper, Firecrawl, Jina, TinyFish), one normalized response:

```json
// request
{"model": "search/auto", "query": "rust gateway", "max_results": 5,
 "country": "DE", "language": "de", "freshness": "week",
 "include_domains": ["example.com"], "exclude_domains": []}

// response
{"object": "search", "query": "rust gateway", "provider": "exa",
 "search_provider": "exa", "model": "exa/search",
 "results": [{"title": "…", "url": "https://…", "snippet": "…",
              "score": 0.87, "published_at": "2026-01-02"}],
 "answer": "… (only when the provider returns one)"}
```

`max_results` also accepts `maxResults`/`count`/`num`/`numResults`;
`freshness` accepts `day|week|month|year` (and `pd|pw|pm|py`, `qdr:*`).
Provider-specific extras go in `provider_options` and are merged into
the upstream request last. Scores are provider-native and not
comparable across providers; Brave/Serper return no score.
Filters a provider cannot honour (for example `language` on Tavily)
exclude it from failover; if no configured provider can honour them,
the request is a 400 naming the filter. Unknown fields likewise 400.
There is no fetch/extract endpoint: `/v1/search` returns snippets only.

### Routing

| `model` | Behaviour |
|---|---|
| `search/auto` (or header `x-omniroute-provider: search`) | Failover across every configured search-capable connection, then env/config-keyed search providers, in configuration order. Cooling (circuit-open) candidates are skipped while a healthy one exists. |
| `<combo name>` | Failover across the combo's search-capable targets, in combo order. |
| `tavily/search`, `exa/search`, `brave/search`, `serper/search`, `firecrawl/search`, `jina/search`, `tinyfish/search` (or any connection tagged `searchProvider`) | That provider's accounts in order. |
| anything else, or a body with no `query` | Legacy generic passthrough, unchanged. |

Auth and the per-key model allow-list apply exactly as on chat: a
restricted key only dispatches to admitted providers (`search/auto`
needs the providers admitted, or `search/auto` itself on the list).
Search traffic leaves through the same egress dispatch as chat
(account proxy pin, provider assignment, chain, relay, fail-closed).

### Configuring a search provider

Any one of these makes a provider search-capable:

1. A provider connection whose provider is `tavily`, `exa`, `brave`, `serper`,
   `firecrawl`, `jina` or `tinyfish`, with its API key (dashboard or
   `POST /v1/provider-connections`).
2. An env/config key with no connection: `TAVILY_API_KEY`,
   `EXA_API_KEY`, `BRAVE_API_KEY`, `SERPER_API_KEY`.
3. Any other connection (custom id/base URL) tagged
   `"searchProvider": "tavily" | "exa" | "brave" | "serper" | "firecrawl" | "jina" | "tinyfish"` — the tag
   selects the wire format; the connection's `baseUrl`/`apiKey` are
   used as-is. A connection pointed at a known search API host
   (`api.tavily.com`, `api.exa.ai`, `api.search.brave.com`,
   `google.serper.dev`, `api.firecrawl.dev`, `s.jina.ai`,
   `api.search.tinyfish.ai`) is also recognized without a tag.

Order connections in failover order: `search/auto` tries them in the
order they were added. Free tiers at time of writing: Tavily and Exa
have monthly free credits, Serper grants signup credits, Brave's
search plan is paid — check current terms before relying on any.

## Generic OAuth token refresh

Codex and Antigravity keep their built-in endpoints. Any other
connection can authenticate with OAuth instead of an API key: store a
refresh token plus token-endpoint metadata on the connection
(management API or `provider-connections.json`):

```json
{"provider": "openai-compatible-example",
 "baseUrl": "https://api.example.com/v1",
 "models": ["example-model"],
 "oauth": {
   "access_token": "…", "refresh_token": "…", "expires_at": 0,
   "providerSpecificData": {
     "tokenUrl": "https://auth.example.com/oauth/token",
     "clientId": "…", "clientSecret": "…",
     "scope": "…", "audience": "…",
     "tokenAuthMethod": "body",
     "refreshSkewMs": 60000,
     "refreshParams": {"resource": "…"}
   }}}
```

- `tokenUrl` is required for non-subscription providers; `clientId` /
  `clientSecret` are sent in the form body by default, or as HTTP
  Basic with `"tokenAuthMethod": "basic"`.
- The access token is refreshed before expiry (default 60s skew,
  `refreshSkewMs` to tune, clamped to 10min) and once after an
  upstream 401, on chat, search and passthrough routes. Refresh is
  single-flight per account: concurrent requests share one refresh.
- Rotated refresh tokens are persisted through the same
  `update_oauth` path as subscription accounts; a persistence failure
  is logged loudly, never reported as success.
- A refresh failure surfaces as an error for that attempt (and fails
  over to the next candidate where one exists). It does not retry in
  a loop and does not lock the account out: fix the refresh token
  (`PATCH /v1/provider-connections/{id}` with an `oauth` object,
  merged field-by-field) and the next request works.
- Token values and client secrets are never echoed by the management
  API (status only: presence, expiry, token URL, client id) and never
  logged. Backup export redacts `providerSpecificData` wholesale.

Sign-in: a generic connection can also acquire its tokens through
the built-in authorization-code + PKCE flow — set
`providerSpecificData.authorizeUrl` alongside `tokenUrl`/`clientId`,
then `POST /v1/oauth/start` (see
[subscription-providers.md](subscription-providers.md#browser-sign-in)).
Honest limits: no device-code flow, no per-provider quirks beyond
the metadata above, and providers whose refresh needs a
browser/cookie session are out of scope.
