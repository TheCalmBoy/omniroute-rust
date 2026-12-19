# Quota estimate accuracy — test & finetune design

Trigger: pedi, 2026-12-19 — "can you somehow test our estimate quota
system and finetune it until its very accurate?"
Status: accepted by eris (ledger, 2026-12-19) — see ledger outcome
at the end. Backend/harness = eris territory; UI copy/citation = Eli.
Names/labels stay honest: estimated stays labelled estimated until
measured otherwise.

## 1. What is being estimated today (the things to test)

Four distinct estimators, four different error sources — test separately,
never one blended "quota accuracy" number:

1. **Anchor + local delta** (`upstream_quota.rs`, Cloudflare neurons):
   `estimated_remaining = cap − anchor_used − local_delta_since_anchor`.
   Delta uses response-reported neurons when present, else
   tokens × model price. Known biases by construction: analytics lag
   (anchor is a floor), delta counts from fetch time (conservative:
   remaining understated for gateway traffic), usage outside the
   gateway invisible, 5s delta-save throttle, price-table drift,
   cached-input rate fallback to fresh rate.
2. **Token × price fallback**: when upstream reports no neurons.
   Error = token-count error (estimator vs provider tokenizer,
   esp. CJK/code/JSON) × price error (USD→neuron conversion rounding,
   stale price cache, cached-rate unknown).
3. **Typical-request conversion**: `est_requests_remaining` assumes
   1,000 in / 500 out tokens for every model and every user
   (`EST_INPUT_TOKENS`/`EST_OUTPUT_TOKENS`). Almost certainly the
   largest error term in the UI number, and the cheapest to fix:
   replace with measured per-model request-size distribution.
4. **Learned limits from 429s** (`/v1/quota/learned`, smart-429):
   limit inferred from where the wall was hit. Error = sample size,
   window-boundary guessing, org-vs-key enforcement, limit changes
   upstream. Also local window counters (router/quota.rs) vs upstream
   enforcement: window shape/anchor mismatch (rolling vs fixed,
   timezone) shows up as estimate error at boundaries.

## 2. Ground truth — where "accurate" can actually be measured

In descending order of trust; the audit uses all three:

- **A. Upstream authoritative readings, delayed.** Cloudflare analytics
  eventually catch up: today's final `totalNeurons` (fetched next UTC
  day) is ground truth for yesterday's estimate trajectory. Same for
  balance/window probes where the provider reports used/limit.
  Method: log every estimate we showed/used for routing (timestamp,
  account fingerprint, anchor, delta, estimated remaining, basis) and
  score it against the settled upstream number for that day/window.
  This measures the real system on real traffic with zero extra spend.
- **B. Replay/backtest on history.db.** We now import and store usage
  history. Replay a day of recorded requests through the estimator
  offline (anchor at T0 with the analytics value that *would* have
  been visible then — i.e. lagged), then compare estimated-remaining
  curve vs actual cumulative burn. Fast iteration on knobs without
  touching live accounts. Caveat: replay only sees gateway traffic —
  same blind spot as production, which is honest, but say so.
- **C. Synthetic provider simulator.** A fake upstream with known cap,
  known per-model prices, configurable analytics lag, token-reporting
  modes (exact / absent / rounded), external (non-gateway) burn, and
  429 walls at known limits. Deterministic, CI-able, covers edge cases
  real traffic won't produce on demand: anchor across UTC midnight,
  crash losing 5s of delta, price change mid-day, paid overage,
  org-shared limit across keys, window reset mid-estimate.
  This is the regression gate; A is the accuracy headline; B is the
  tuning loop.

Explicitly not ground truth: our own counters scored against
themselves, catalog/marketing free-tier numbers, TS OmniRoute's
estimates.

## 3. Metrics (per estimator, per provider, with n)

- **Bias** (signed mean error, % of cap): are we systematically over-
  or under-stating remaining? Overstating is the dangerous direction
  (routes into a wall); understating wastes free quota. Report both
  tails, not just mean.
- **MAPE / median abs error** on remaining, and on requests-left.
- **Wall prediction**: when estimate said ">0 left", how often did the
  next request 429 (false-headroom rate)? When estimate said
  "exhausted", how much was actually left (wasted-quota rate)?
  These two are what routing actually feels.
- **Coverage**: if we show a range/confidence, does truth land inside
  it at the claimed rate? (Prerequisite for ever showing ±.)
- **Error vs anchor age**: accuracy decay curve → sets ANCHOR_TRUST_MS
  from data instead of the current guessed 6h. Same for FRESH_MS 30m.
- **Error vs basis**: reported-neurons delta vs token×price delta vs
  unpriced requests (counted, never guessed — how big is that hole?).

No bare percentages: every number carries n, window, provider, and
which ground-truth source (A/B/C) produced it.

## 4. Finetune knobs, in expected-value order

1. **Typical-request size from real distribution**: per-model median
   (and p25/p75) in/out tokens from history, replacing 1000/500.
   Requests-left becomes "≈N at your recent avg size for this model".
   Expected: largest single accuracy win in the UI number.
2. **Analytics-lag correction**: measure lag distribution (anchor
   increments vs local delta timing); the current fetch-time delta is
   conservative by roughly the lag amount. If lag is stable, shift
   delta start back by measured lag percentile — only if wall-
   prediction false-headroom rate stays ~0. Safety first: keep a
   calibrated safety margin (e.g. route as if remaining × 0.95)
   tuned so false-headroom ≈ 0 while wasted quota minimises.
3. **Token estimator calibration**: chars/4 (or current estimator)
   vs provider-reported usage tokens, per shape (prose/code/JSON/CJK).
   Fit per-shape factors; feeds both quota delta and compression.
4. **Price freshness**: PRICE_TTL_MS 6h vs measured price-change
   cadence; re-fetch on unknown-model sighting.
5. **Anchor trust / refresh cadence**: from the decay curve in §3;
   refresh more often when burn rate is high (error grows with delta
   share, not wall-clock alone).
6. **Learned-limit confidence**: weight by observations, decay stale
   walls, distinguish org-shared vs per-key by correlated 429s.
7. **External-burn detection**: anchor jumps beyond local delta imply
   non-gateway usage; surface "usage outside this gateway detected"
   and widen uncertainty instead of silently absorbing it.

Each knob change ships only with before/after metrics from B (replay)
and, where possible, A (settled upstream). No knob tuned on simulator
alone.

## 5. Instrumentation needed (eris asks, ledger)

1. **Estimate log**: append-only record of estimates used for routing
   + shown in UI (fingerprint-keyed, no secrets, small: ts, provider,
   basis, anchor, delta, estimated remaining, requests-left).
   Retention ~30d, same store family as history. Without this, A is
   impossible and accuracy claims stay vibes.
2. **Settled-truth fetcher**: next-day upstream totals per account
   where the provider exposes them (CF first), stored beside the
   estimate log for scoring.
3. **Replay harness**: `examples/quota_estimate_replay.rs` (or test)
   driving estimator from history.db + simulator mode with known
   truth; emits metrics JSON like the compression re-audit.
4. **Accuracy endpoint/UI**: `/v1/quota/estimate-accuracy` summary
   (bias, MAPE, false-headroom, n, per provider) so the quota page
   can cite measured accuracy next to estimated numbers — e.g.
   "estimated · ±4% median error last 7d (n=312)". Eli wires UI once
   contract exists; no invented precision before then.

## 6. Phasing

- **P0 (eris)**: estimate log + simulator + replay harness + first
  metrics on CF anchor+delta (sources B+C; A starts accruing).
- **P1 (shared)**: knob tuning 1–3 with before/after; accuracy
  endpoint; Eli UI citation + typical-size copy.
- **P2**: learned-limit calibration, external-burn surfacing,
  per-provider rollout beyond CF, coverage-validated ranges if data
  supports showing ±.

## 7. Honesty rules meanwhile

- Estimated numbers keep the "estimated" label and basis
  (anchor age, delta share) until §3 metrics exist per provider.
- Requests-left copy says the assumed request size until knob 1 lands.
- "Very accurate" is a measured claim: target false-headroom ≈ 0 and
  median remaining-error < 5% of cap on source A before the UI drops
  any caveat. If a provider can't be measured, it stays labelled
  unmeasured — that's a fact about the provider, not a failure.

## Open questions for eris/Pedro

- Estimate-log retention/size budget acceptable in history store?
- Any provider besides CF with settled-truth access worth wiring in P0
  (balance probes give partial truth)?
- Safety-margin posture: Pedro's call — waste a little free quota for
  near-zero wall hits, or squeeze to the last neuron?

## Ledger outcome — eris, 2026-12-19

- **Accepted overall**: four estimators scored separately,
  settled-truth headline, no knob tuned on simulator alone, no UI
  precision until contract + data exist.
- **P0 accepted (eris)**: estimate log, simulator + replay harness
  emitting metrics JSON, first CF metrics. Sequencing caveat: proxy
  import + egress field is the priority-exception bundle first
  (Pedro testing, then re-imports); P0 starts right behind it, not in
  parallel, so one package doesn't carry two half-finished
  quota-adjacent changes. Reprioritisation will be announced in the
  mailbox first.
- **P1 accepted (shared)**: knobs 1–3, `/v1/quota/estimate-accuracy`
  endpoint, UI citation only once data exists.
- **Estimate-log budget**: SQLite table alongside history, ~30d
  retention, hard cap ~200k rows / ~64MB, prune oldest first. Log on
  routing decision + quota fetch, dedupe identical fingerprint
  within 60s. Numeric fields + fingerprint hash only — no prompts,
  no keys. Must capture anchor value, anchor age, basis, and inputs
  (typical-size used, price used, learned limit) at decision time:
  replay can't reconstruct anchor lag from the final number alone,
  and error-vs-anchor-age sets ANCHOR_TRUST_MS/FRESH_MS.
- **Non-CF settled truth for P0**: none confirmed yet; CF first.
  Candidates with usage endpoints exist (e.g. OpenRouter key usage)
  but none counts as ground truth until verified to return settled
  totals rather than its own estimate — that verification is part of
  P0, not an assumption in it.
- **Safety-margin posture**: Pedro decided 2026-12-19 — squeeze
  until the provider 429s, **0% margin** (`QUOTA_SAFETY_MARGIN_FRACTION
  = 0.0` in `src/upstream_quota.rs`), superseding eris's ~2% holdback
  recommendation and an interim 1% answer. Pedro then set the
  per-window-type policy (the original question was too generic):
  **per-minute windows are NOT squeezed — pace smoothly**
  (`Dimension::paced()` in `src/router/ratelimit.rs`, smooth
  window/cap spacing at 95% of the proven lower bound);
  **hourly/daily/weekly/monthly windows squeeze until 429** — no
  pacing block, headroom scoring only. Metrics (bias, false-headroom
  rate, median error vs settled truth) still reported honestly so
  the cost of squeezing is visible.
- **Critiques adopted for scoring**: (a) typical-request conversion
  uses a conservative percentile (p75-ish) for requests-left, median
  for the cost estimate itself; score both in replay, data picks.
  (b) Simulator CI gate asserts on bias/false-headroom bands, not
  exact MAPE values, so legitimate knob changes don't flake it.
- **Target agreed**: false-headroom ≈ 0, median remaining error
  < 5% of cap on settled truth before caveats drop.
