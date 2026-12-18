# Artificial Analysis quality term (decision router)

Opt-in benchmark quality for the `decision` combo strategy, fed by the
operator's own [Artificial Analysis](https://artificialanalysis.ai) API
key. With no key configured there is no fetch and no scoring change.

## Attribution (required)

Free-tier Artificial Analysis data requires visible attribution wherever
it is displayed. Any dashboard surface showing an index, score, or
ranking derived from this snapshot **must** render:

> Benchmark data from Artificial Analysis

linked to `https://artificialanalysis.ai`. The status API carries this
as `attribution: { required: true, text, url }` — render `text`/`url`
from the payload rather than hard-coding, so the wording stays correct
if it ever changes. Redistribution of the data needs a separate
agreement with Artificial Analysis; keep use internal to routing and
attributed display.

## Operator configuration

One of (first wins):

- `OMNIROUTE_ARTIFICIAL_ANALYSIS_API_KEY` (also
  `ARTIFICIAL_ANALYSIS_API_KEY`, `OMNIROUTE_AA_API_KEY`) in the process
  environment or a `.env` layer;
- `[artificial_analysis] api_key = "..."` in `$DATA_DIR/omniroute.toml`.

`OMNIROUTE_ARTIFICIAL_ANALYSIS_AUTOUPDATE=false` (or
`[artificial_analysis] auto_update = false`) keeps the cached snapshot
but stops background revalidation. Placeholder values count as unset.

The key is only sent to `artificialanalysis.ai` in the `x-api-key`
header (redirects refused). It is never logged, persisted, or returned
by any endpoint — the status API exposes only `configured: bool`.

## Fetch, cache, budget

- Endpoint: `GET https://artificialanalysis.ai/api/v2/language/models/free?page=N`
  (the plain sibling is Pro-only), page size 200.
- A refresh fetches all pages, at most 5. The gateway caps itself at
  **5 requests per UTC day** (free tier allows 100/day), enforced by a
  persisted counter (`$DATA_DIR/aa-quality-budget.json`) incremented
  before each request, so restarts/failures cannot overspend. A failed
  refresh is therefore not retried until the next UTC day.
- The snapshot (`$DATA_DIR/aa-quality.json`) persists models with their
  intelligence/coding/agentic indices (each nullable), capability
  indices, pricing, `performance_v3`, plus `intelligence_index_version`,
  `tier`, and `fetched_at_ms`.
- Stale-while-revalidate, fail-soft: the previous snapshot keeps scoring
  during and after a failed refresh; routing never depends on the feed.
- If the catalog outgrows 5 pages the snapshot is marked `truncated`
  in the status API instead of spending more requests.

## Matching and scoring

Gateway model ids are normalised (provider prefix dropped; `-free` /
`:free`, date, and quantisation suffixes stripped; `.`/`_`/space become
`-`) and matched against each model's slug and name, exact keys before
looser ones (effort-variant names like `GPT-5 (high)` also answer to
the family key, averaged across variants). **Unmatched or unmeasured
models score exactly neutral — never penalised.**

In `decision` scoring the quality term is
`clamp(round((index - 30) * 0.8), -20, +30)`, so it orders models
against each other without outranking the +50 free term or eligibility
gates. Index choice by request:

| Request | Index |
| --- | --- |
| code | coding |
| tools | agentic |
| code + tools | mean(coding, agentic) |
| general | intelligence |

Each falls back to the other indices when the preferred one is null.
The verdict reason recorded in the request log gains `aa-quality`
(positive/neutral matched) or `aa-quality-low` (negative). With quality
data active, a `decision` combo also engages on plain requests with no
content signal (general intelligence + cost); without it, no-signal
traffic keeps failing open to `smart` ordering.

## Status API (dashboard contract)

`GET /v1/aa-quality/status` — management-gated, read-only, never hits
the network. Optional `?model=<gateway-model-id>` adds a match preview.

```jsonc
{
  "schemaVersion": 1,
  "configured": true,          // a key is set (the key itself is never returned)
  "autoUpdate": true,
  "active": true,              // configured && snapshot loaded
  "attribution": { "required": true, "text": "Benchmark data from Artificial Analysis", "url": "https://artificialanalysis.ai" },
  "snapshot": {
    "present": true,
    "fetchedAtMs": 0, "ageSeconds": 0, "stale": false,
    "modelCount": 941,
    "intelligenceIndexVersion": "5.1",
    "tier": "free",
    "totalPages": 5,
    "truncated": false
  },
  "budget": {
    "requestsToday": 5, "dailyRequestCap": 5,
    "lastAttemptAtMs": 0, "lastError": null
  },
  "scoring": {
    "strategy": "decision",
    "indexByRequest": { "code": "coding", "tools": "agentic", "codeAndTools": "mean(coding, agentic)", "general": "intelligence" },
    "neutralIndex": 30, "pointsPerIndexPoint": 0.8, "scoreRange": [-20, 30],
    "unmatched": "neutral (never penalised)",
    "reasonTokens": ["aa-quality", "aa-quality-low"]
  },
  "match": {                   // null without ?model=
    "model": "glm-4.7-free", "matched": true, "matchedKey": "glm-4-7",
    "names": ["GLM-4.7"], "slugs": ["glm-4-7"],
    "intelligence": 42.5, "coding": 55.0, "agentic": null
  }
}
```

Dashboard guidance: show the attribution text wherever `match` indices
or quality-derived ordering are displayed; show `snapshot.stale` /
`budget.lastError` as a muted warning, not an error state (stale data
still routes); an unmatched model is neutral, so render it as "no
benchmark data", never as a low score.
