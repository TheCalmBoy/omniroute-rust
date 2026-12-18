# Upstream quota fetching

Ask the provider itself how much quota is left, instead of only
estimating locally from learned 429s and user-set limits. Balance and
window probes (OpenRouter, DeepSeek, OpenCode, …) already exist via
`src/usage_probe.rs` + `/v1/account-quotas`; this surface covers
metered-unit providers with per-model pricing, starting with
**Cloudflare Workers AI (neurons)**.

## Setup (Cloudflare)

1. Create a Cloudflare API token with **Workers AI Read** (model
   pricing) and **Account Analytics Read** (neuron usage). A token
   with only Workers AI permissions can run models but cannot read
   remaining quota.
2. Add a provider connection: provider `cloudflare-workers-ai` (or any
   compatible-family connection whose base URL host is
   `api.cloudflare.com`), `apiKey` = the token, and either
   `accountId` = your Cloudflare account id or a base URL shaped
   `https://api.cloudflare.com/client/v4/accounts/<account-id>/ai/v1`
   (the id is parsed from the URL).
3. Readings refresh in the background every 15 minutes and on demand.
   Fetches honor the connection's egress pin and fail closed if the
   pin cannot be resolved; the token is never logged or returned.

## API contract (dashboard)

All endpoints are management-gated (dashboard session or admin key).

### `GET /v1/quota/upstream` (`?refresh=1` fetches first)
### `POST /v1/quota/upstream/refresh`
### `GET /v1/quota/upstream/{connection_id}` (provider-details page; 404 = unsupported / no reading yet)

```jsonc
{
  "generatedMs": 1797591600000,
  "fetchers": [{
    "id": "cloudflare-workers-ai",
    "unit": "neurons",
    "requiredPermissions": "Workers AI Read (model pricing) + Account Analytics Read (neuron usage)"
  }],
  "readings": [{
    "fetcher": "cloudflare-workers-ai",
    "provider": "cloudflare-workers-ai",
    "connectionId": "conn-…",
    "connectionName": "cf-main",
    "credential": "0123456789abcdef",      // fingerprint, never the token
    "accountIdMasked": "…beef",
    "unit": "neurons",
    "allocationPerDay": 10000,
    "usedToday": 4622.3,                    // upstream anchor used
    "remainingToday": 5377.7,               // upstream-only remaining
    "upstreamUsedToday": 4622.3,            // alias of usedToday
    "upstreamRemainingToday": 5377.7,       // alias of remainingToday
    "anchorFetchedAtMs": 1797591600000,     // when the anchor was fetched
    // "dataAsOfMs": absent — Cloudflare analytics expose no as-of time
    "localDeltaNeurons": 812.4,             // burned via this gateway since anchor
    "lagCoveredNeurons": 812.4,             // alias of localDeltaNeurons
    "localDeltaRequests": 37,
    "localDeltaEstimatedRequests": 12,      // token×price, not reported neurons
    "localUnpricedRequests": 0,             // neither reported nor priced; not guessed
    "lastLocalUsageAtMs": 1797592200000,
    "estimatedUsedToday": 5434.7,           // anchor + local delta
    "estimatedRemainingToday": 4565.3,      // cap − estimated used
    "estimatedHeadroom": 0.4565,            // 0..1, what selection consumes
    "headroom": 0.4565,                     // alias of estimatedHeadroom
    "resetsAtMs": 1797638400000,            // next 00:00 UTC
    "fetchedAtMs": 1797591600000,
    "pricesFetchedAtMs": 1797591600000,
    "stale": false,
    "fresh": true,                          // upstream reading <30m old
    "estimatedFresh": true,                 // anchor same-day, <6h: estimate trusted
    // "error": "…" only when the last refresh failed; last good
    // numbers are kept and "stale" is true in that case.
    "perModelUsage": [{ "model": "@cf/openai/gpt-oss-20b", "neurons": 2592.97 }],
    "perModelLocalDelta": [{ "model": "@cf/openai/gpt-oss-20b", "neurons": 812.4 }],
    "estRequestShape": { "inputTokens": 1000, "outputTokens": 500 },
    "modelPrices": [{
      "model": "@cf/meta/llama-3.1-8b-instruct-fp8-fast",
      "neuronsPerMInputTokens": 4091,
      "neuronsPerMCachedInputTokens": 545,   // only when CF lists it
      "neuronsPerMOutputTokens": 34909,
      "usdPerMInputTokens": 0.045,
      "usdPerMOutputTokens": 0.384,
      "estNeuronsPerRequest": 21.55,         // at estRequestShape
      "estRequestsRemaining": 211            // vs estimatedRemaining; null = unpriced
    }],
    "note": "Cloudflare analytics lag real usage by hours; …"
  }]
}
```

UI guidance for the provider-details section: headline the
*estimated* remaining (`estimatedRemainingToday`) with a headroom bar,
and show the split underneath — upstream anchor used, plus
`lagCoveredNeurons` burned locally since `anchorFetchedAtMs` — so the
analytics lag is visible instead of hidden. Also reset time,
`stale`/`error` state, per-model usage today, and a pricing table
(model, neurons per M input/output, est. requests remaining at the
documented typical shape). Models priced in non-token units (image,
audio) arrive with price fields absent — render "—", never 0.

## Semantics and limits

- **Analytics lag, covered locally (anchor + delta)**: Cloudflare's
  analytics trail real usage by hours, so the upstream reading alone
  is a floor. The upstream fetch therefore only *anchors* remaining
  quota; from then on each served response adds its burn to a local
  delta — response-reported `usage.neurons` when present, otherwise
  tokens × the model's neuron price (cached input at the cached
  rate). Estimated remaining = cap − anchor used − local delta. On
  the next fetch the anchor moves and the delta keeps only what
  analytics has not caught up with
  (`max(0, old anchor + old delta − new anchor)`), so usage never
  double-counts and estimated used never drops below either known
  lower bound. Cloudflare exposes no data-as-of time, so the delta
  counts from fetch time: conservative (remaining understated, never
  overstated, for gateway traffic). Usage *outside* this gateway is
  invisible to the delta and only appears at the next anchor, which
  is why selection trusts an anchor for at most 6h
  (`estimatedFresh`). Anchor + delta persist across restarts in
  `<data_dir>/upstream-quota-anchors.json` (credential-fingerprint
  keyed, no secrets; delta saves throttled to 5s).
- **Free vs paid**: 10,000 neurons/day is the free allocation on both
  Workers Free and Paid; Paid bills overage ($0.011/1,000 neurons)
  instead of stopping. Exhaustion therefore only *lowers* smart
  selection headroom (`min(local, upstream)`), never hard-blocks
  dispatch and never raises a user limit. Selection consumes
  `estimatedHeadroom` while `estimatedFresh`; a failed refresh does
  not invalidate a same-day anchor, but an anchor from a previous UTC
  day is ignored entirely.
- **Pricing source**: `GET /accounts/{id}/ai/models/search` `price`
  property (USD per M tokens), converted at $0.011/1,000 neurons —
  the same conversion as Cloudflare's pricing page neuron column
  (rounding may differ by a few neurons from the page). Cached 6h;
  usage cached until the next refresh.
- Adding another metered provider = one entry in
  `upstream_quota::fetchers()` plus its fetch/parse functions; the
  dashboard contract above is provider-agnostic (`unit` varies).
