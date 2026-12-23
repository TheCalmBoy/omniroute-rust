# Routing info: who actually served

Every served chat request names its serving provider and whether it was a
fallback. This is the Bifrost-style `routing_info` steal (cycle 4, Pedro
approved): combos and account pools are only trustworthy if the client and
the operator can see which lane answered.

## Definition

`is_fallback` is `true` when the serving attempt was not the chain's first
choice:

- an earlier candidate was skipped, quota-gated, cooled down, banned,
  subscription-exhausted, rate-queued out, or failed upstream;
- a sibling account of the same candidate rotated in after an earlier
  account refused (quota/auth/transient verdict);
- a free-lane credential rotated in, or a warm-session retry/probe served;
- the same candidate was retried under combo retry config, or served via
  the half-open probe pass.

It is `false` when the first candidate's first attempt served. Account
*selection* (smart/cache-affinity picking one account up front) is not a
fallback; that is what `selection_reason` in the log row describes.

## Response surface

Headers on every served response, any inbound shape, stream or not:

- `x-omniroute-serving-provider: <provider id>`
- `x-omniroute-is-fallback: true|false`

Body, where an extra field cannot break a strict wire parser:

- Non-stream JSON (OpenAI chat, Completions, Responses, Claude messages,
  Gemini shape): top-level additive field
  `"routing_info": {"provider": "...", "model": "...", "is_fallback": false}`.
  Official OpenAI/Anthropic SDKs ignore unknown top-level fields.
- OpenAI/Completions streams: one terminal chunk before `[DONE]`, the
  usage-chunk pattern — `choices: []` plus `routing_info`. Sent only on a
  cleanly served stream; failure/timeout tails keep their error frame and
  never claim a serving provider in-band.
- Claude/Responses streams: **no** extra SSE event (their event enums are
  strict and an unknown event type can fail SDK stream parsers). The
  headers above are the carrier there.

`routing_info` is gateway-written only: an upstream-supplied value is
overwritten on JSON replies and stripped from relayed stream chunks, so a
provider cannot spoof who served.

Not covered: single-provider passthrough surfaces (embeddings, images,
search, …) have no fallback chain to describe, and error responses name no
serving provider (nothing served).

## Log surface (dashboard seam)

Request-log rows (`GET /v1/logs`, JSON export, MCP usage) already carried
`provider` and `routed_model`; they now also carry:

```json
"is_fallback": true
```

- Present only when known. Absent means unknown: rows written before this
  field existed, TS-imported rows, passthrough rows, and terminal-failure
  rows where nothing served. Absent must render as unknown, never as
  `false`.
- The CSV export appends an `is_fallback` column (`true`/`false`/empty).
- Durable history persists it as a nullable `is_fallback` column
  (additive migration; old databases gain the column, old rows read back
  as unknown).
- The admin audit log is unchanged: it records operator actions, not
  per-request routing, and flooding it per request would bury both.
