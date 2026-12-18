# Optimization sweep — 2026-12-18

Base `catchup/main` fd1cfd6. Rule from Pedro: measured only, never remove
features. Every change below has a before/after number from
`examples/opt_bench.rs` (`cargo run --release --example opt_bench`) or a
live check, and an equivalence test where behaviour could drift.

Bench bodies: synthetic agent traffic — system + 20 messages + 20-tool
catalogue with nested schemas = 55.8 KB serialized ("small"), 100
messages = 278.9 KB ("large"). Best of 5 batches on a contended VM
(load 2–4 from parallel builds), so treat absolutes as ±20% and trust
the ratios. Baselines were taken on the unmodified tree plus the bench
harness commit.

## Gains

| Path | Before | After | Change |
| --- | ---: | ---: | --- |
| SSE first frame (Nagle) | ~40 ms held | TCP_NODELAY per accepted socket | stall removed |
| caveman-lite compress (small msgs) | 3.79 ms | 0.39 ms | 9.7× |
| compression apply, standard mode | 4.37 ms | 0.58 ms | 7.6× |
| compression apply, **off** (default) | 173 µs (estimate + clone) | ~0 (owned body handed back) | free |
| estimate_body_tokens 55.8 KB | 86 µs | 34 µs | 2.6× |
| estimate_body_tokens 278.9 KB | 347 µs | 113 µs | 3.1× |
| estimate official (fit check) 55.8 KB | 222 µs | 34 µs | 6.6× |
| schema normalize, OpenAI wire, 20 tools | ~1.10 ms walk | 15.5 µs walk | ~70× |
| schema normalize, Responses wire | ~1.68 ms walk | 25 µs walk | ~67× |
| quota check, all 12 limits | 11.4 µs | 1.2 µs | 9.5× |
| quota try_acquire+release, 12 limits | 12.5 µs | 2.3 µs | 5.4× |
| affinity_for_request | 43.5 µs | 40.6 µs | 1.07× |
| static_registry() rebuild | 64.8 µs | 4 ns (OnceLock) | — |
| SSE parse, 100 events | 22.8 µs | 10.9 µs | 2.1× |
| dashboard text assets, first load | 1.40 MB raw | 373 KB gzip (26.5%) | 3.8× fewer bytes |
| dashboard revalidation | full re-download (`no-cache`, no validator) | bodyless 304 via strong ETag | — |

Per-request path, compression off (the default), 55.8 KB body with 20
tools, before → after for the pieces this sweep touched: compression
apply 173 µs → ~0, body estimate (affinity + reservation + usage +
pump, was ≥3 walks) 3×86 µs → 1×34 µs, official fit estimate
222 µs → 34 µs, schema normalize ~1.10 ms → 15.5 µs, quota check
11.4 µs → 1.2 µs, affinity 43.5 µs → 40.6 µs. Roughly **1.7 ms → 0.13 ms**
of gateway-side CPU before the upstream round trip, plus the 40 ms
Nagle stall on the first streamed frame.

## What changed, in ranked order

1. **TCP_NODELAY** (`cli.rs`): `axum::serve::ListenerExt::tap_io` sets
   it on every accepted socket. Small first SSE frames no longer wait
   out the delayed-ACK timer.
2. **Caveman regexes compiled once**: `cleanup_artifacts` /
   `recapitalize_sentences` recompiled five fancy-regex patterns per
   message; the keyword prefilter rebuilt a padded copy of the message
   per rule (~30 copies); rules that didn't fire still copied the
   message. All Lazy statics / pad-once / return-None-when-unchanged.
   Output byte-identical.
3. **Token estimates without serializing**: a walker counts exactly
   what `serde_json::to_string` would emit (escapes, UTF-16 units,
   ASCII/wide classes, number spellings, binary-payload placeholders)
   with a SWAR fast path for clean ASCII words. `compression::apply`
   estimates only when the auto-trigger can read the number, reuses it
   for stats, and `apply_owned` hands the body back untouched when no
   engine runs. `ChatRequest.body_tokens` is computed once
   post-compression and reused by affinity, quota reservation, usage
   synthesis and the stream pump.
4. **Schema normalize single-pass in place**: the wire pass cloned the
   tool catalogue twice, then coerce/sanitize/both omission sentinels
   deep-cloned it again, then deep-compared. Coerce now walks entries
   once dispatching on the key (was ~35 hash probes per schema node);
   sentinels and reasoning-replay injection are in-place; the
   reasoning gate has a substring prefilter instead of eleven regex
   scans. Equivalence with composing the copying passes is pinned by
   test on all three wire flavours.
5. **Quota running totals**: `Counter::used` re-summed up to 601
   buckets × 12 limits under the global lock per check. Totals are
   maintained incrementally and rolled forward as buckets expire/enter;
   big jumps and backwards time recompute from the ring (still the
   persistence/retry-after source of truth). A 2000-step deterministic
   walk pins the total against a brute-force ring sum.
6. **Affinity hash**: components append to one pre-sized buffer via
   `to_writer` instead of a String each plus a copy; last-message size
   via counting writer; session id borrowed; hex via table. Hash
   values unchanged, existing pins stay valid.
7. **Static registry OnceLock**: built once, shared as
   `Arc<RegistryEntry>`; `known_provider_ids` caches instead of
   rebuilding the registry and `Box::leak`-ing every id per call.
8. **Dashboard gzip + ETag** (server-side only, asset contents
   untouched): per-asset precompressed form (level 6, ≥1 KB, only when
   smaller) and strong SHA-256 ETag computed once per process;
   `If-None-Match` → 304, `Accept-Encoding: gzip` (q=0 honoured) →
   compressed body, `Vary: Accept-Encoding`. Verified live: app.js
   190,762 → 50,766 bytes, revalidation 304. The woff2 font keeps its
   immutable raw serving.
9. **SSE parse fast path**: whole lines inside a chunk decode in place
   instead of copy-to-buffer + String alloc per line; split-line path
   keeps its buffer allocation; frame builders pre-size; keepalive is
   `Bytes::from_static`.

## Tried and rejected (measured)

- **Streaming affinity hash through a `Write` sink into SHA-256**:
  67 µs vs 43.5 µs baseline — serde_json's writer emits many small
  fragments. Replaced by the single-buffer append (40.6 µs).
- **Naive per-byte estimate walker**: 102 µs vs 86 µs for serializing —
  a branch-per-byte loop loses to serde_json's scanner. The SWAR word
  check is what makes the walker win (34 µs).
- **Release profile fat LTO + codegen-units=1**: measured, not adopted.
  Bench gains were real but modest (estimate 33.6→25.7 µs, body clone
  99→82 µs, SSE 11.0→9.8 µs/100 events, affinity 39.8→38.7 µs, schema
  walk and quota flat; example binary 3.81→2.74 MB). Against that, a
  clean build took 5m06s at -j2 and every incremental lib rebuild
  becomes single-codegen-unit + fat-LTO link. Saving ~20 µs on a
  request path that is now ~0.13 ms of gateway CPU against upstream
  latency measured in seconds is not worth the build-time tax on
  every deploy. Revisit if the gateway ever becomes CPU-bound.

## Provably negligible — left alone

Measured in the baseline sweep at 37327b4 and not worth touching:
provider alias lookup 23 ns, `parse_model` 100 ns, registry lookup
62 ns, `/healthz` ~26k rps, startup ~16 ms (61 ms to first healthz
including process spawn + poll granularity in this sweep's live check),
idle RSS 24.2 MB against the 150 MB budget (31.8 MB observed here after
serving dashboard assets, which caches their gzip forms).

## Remaining known costs (bounded, deliberate)

- Affinity still serializes + SHA-256s the stable prefix (~41 µs at
  55.8 KB): hashing less would change conversation identity semantics.
- Estimate walk is a full tree walk (~34 µs at 55.8 KB) — but now once
  per request, not ≥3 times.
- Caveman-lite when enabled is regex work over message text
  (~0.39 ms); that's the engine doing its job, opt-in.
- Responses-wire schema pass (25 µs) scans properties for both
  omission sentinels; only on that wire.
- Body clones remain where ownership requires them (translation,
  post-translation compression probe on a borrowed body).
