# Rust prior art — three questions, answered

Repo: `omniroute-rust` @ `cabdf90` (catchup/main). Analysis only; no source touched.
Prior-art trees: `/tmp/tz2` (tensorzero `62eb8f6`, shallow, 875 `.rs`, 110 MB) and
`/tmp/hg2` (Helicone/ai-gateway `9649b27`, 195 `.rs`).

Bottom line: **one borrowable idea, worth ~4 h; swap nothing.** Everything TensorZero
does better than us is better *because* it has Postgres/Valkey, which the fork will
never have. The one thing it does that is DB-independent is pre-reserving an
estimated cost against the bucket before the request starts — that closes a real gap
in our quota ring (see §2.4).

---

## 1. `governor` — not a candidate. Closed.

```
$ ls ~/.cargo/registry/cache/*/ | grep -ci governor   → 0
$ ls ~/.cargo/registry/src/*/   | grep -ci governor   → 0
$ ls ~/.cargo/registry/src/*/   | wc -l                → 1137
```

Zero hits in 1137 crates. The fork builds with `cargo --offline`; a crate that is not
in the local registry cannot be added. `governor` (0.8.1) is exactly what Helicone's
Rust gateway uses for its in-process limiter (`/tmp/hg2` `Cargo.toml:79`), so the
temptation is real — but it is not fetchable here. Not a candidate. Nothing else to say.

---

## 2. TensorZero (`github.com/tensorzero/tensorzero` @ `62eb8f6`)

### 2.1 What its rate limiter actually is

A classic **token bucket**, persisted in a database, keyed by a JSON-serialised scope key:

- `crates/tensorzero-core/src/rate_limiting/mod.rs:548` — `RateLimit { resource, interval, capacity, refill_rate }`.
- `.../rate_limiting/mod.rs:601` — `RateLimitInterval` = `Second | Minute | Hour | Day | Week | Month`, each mapped to a `PgInterval` (`:611`).
- `crates/tensorzero-types/src/rate_limiting_types.rs:17` — `RateLimitResource` = `ModelInference | Token | Cost`. Three resources, not two: **cost in nano-dollars is a first-class bucket**.
- `.../rate_limiting/mod.rs:516` — `RateLimitingConfigRule { limits, scope, priority }`; `priority` is `Priority(usize) | Always` (`crates/tensorzero-types/src/rate_limiting_types.rs:124`), and scopes are a *sorted* vector, so one rule can key on provider+model+tag+api-key at once.
- Refill is computed on read, atomically, in SQL: `_calculate_refilled_state` (`crates/tensorzero-core/src/db/postgres/migrations/20250909185348_rate-limiting.sql:18`) — `intervals_passed = floor((now - balance_as_of) / refill_interval)`, `available = least(current + intervals*refill, capacity)`. No background timer, no in-process state.
- Consumption is **all-or-nothing across buckets**: `consume_multiple_resource_tickets` (`...sql:99`), wrapped by `crates/tensorzero-core/src/db/postgres/rate_limiting.rs:25`. If any bucket fails, none is charged.
- Second backend: `crates/tensorzero-core/src/db/valkey/rate_limiting.rs` + Lua scripts, same semantics. `RateLimitingBackend::Auto` picks Valkey, else Postgres
  (`.../rate_limiting/mod.rs:69`).

**Cost: Postgres or Valkey, mandatory.** `RateLimitingManager::new(config, client: Arc<dyn RateLimitQueries>)` (`.../rate_limiting/rate_limiting_manager.rs:48`) has no in-memory implementation, and `enabled && rules defined` with no backend is a startup error. Per the blunt rule: **not applicable as a component**, whatever its quality.

### 2.2 The one idea the database is not doing

Estimate → consume → reconcile:

- `.../rate_limiting/mod.rs:556` — `RateLimitResourceUsage::Exact { model_inferences, tokens, nano_cost }` vs `UnderEstimate { .. }`.
- `.../rate_limiting/rate_limiting_manager.rs:143` `consume_tickets` charges a *conservative estimate* before dispatch; `:195` `return_tickets` (`mod.rs:820`) settles the difference afterwards: over-estimate → refund tickets, under-estimate → consume more.
- The `UnderEstimate` variant is the interesting half: when the stream errored or the provider reported no usage, **no refund is issued**, because the missing chunks might have spent the budget (`.../rate_limiting/mod.rs:565-569`).
- Their estimator is crude: `get_estimated_tokens` = 2 characters per token (`.../rate_limiting/mod.rs:845`). Ours (`chat_core.rs:1933` `conservative_prompt_tokens`, max of `compression::estimate_body_tokens` and `request_prompt_tokens`) is better.

Having a number *before* you dispatch is only possible because the bucket lives in a DB that can hand tickets back. In-process you get the same guarantee far cheaper — see §2.4.

### 2.3 What it does *not* have

- **No circuit breaker.** `grep -i breaker` over `crates/*/src` returns only SQL `tie-breaker` comments. Failure handling is `crates/tensorzero-core/src/utils/retries.rs:58` (`retry`, `retry_collecting_errors`) plus provider fallthrough — per-request retry, no per-connection health state, no cooldown, no ban escalation. Our `circuit.rs` is strictly more capable.
- **No egress/proxy pool.** `crates/tensorzero-http/src/lib.rs:783` reads `HTTP_PROXY`-style env vars into `reqwest::Proxy` and nothing more. No rotation, no per-egress throttling, no health.
- **No fixed/calendar-anchored windows.** A token bucket refills smoothly; it cannot express "resets Monday 09:00 UTC" or "monthly on the 1st", which several providers actually do. Our `WindowMode::Fixed` with an anchor minute and weekday (`quota.rs:90-113`) covers that; TZ cannot.

### 2.4 Comparison against `src/router/quota.rs`

Ours: 12 limiters (6 window sizes × requests/tokens — rps…rp_month/tp_month, `quota.rs:119-158`), each a **fixed-capacity bucket ring** of 1/7/24/60 slots (`quota.rs:746`), fixed or rolling mode, exact `retry_after_ms` derived from which bucket must age out (`quota.rs:862`), `Verdict::{Allowed,Exhausted,Busy}`, RAII `Permit` whose `Drop` returns the in-flight slot with zero tokens so a cancelled request cannot wedge an account (`quota.rs:309`), limits in `quota-limits.json`.

Where TZ is genuinely better:

1. **Reserve-then-reconcile.** We charge 1 request at `acquire` (`quota.rs:414-421`) and tokens only at `release` (`quota.rs:296-302`). The pre-flight check only asks "is `used` already over the limit?" (`quota.rs:382`). So N concurrent requests can each pass the check and then collectively overshoot the token budget by (N−1) requests' worth. `IN_FLIGHT_CAP = 1` (`quota.rs:580`) bounds that — but only when a *per-second* limiter exists (`is_capped`, `quota.rs:582`, checks `Window::Second`). A tpm/rpd-only account is unbounded.
2. **Cost as a third resource.** Nano-dollar buckets would let a "spend at most $X/day per account" rule exist without a DB. We have pricing in the model catalog; the ring would take it as-is.
3. **Sorted, multi-dimensional scope keys** (`rate_limiting_types.rs:130`) — provider+model+tag rules. Our key is `provider␟account` (`quota.rs:590`); per-model quotas are not expressible.

Where we are better and should not move: rolling windows with exact retry-after, calendar anchoring, weekdays, month anchoring, 1-per-account in-flight cap without reservations, zero-dependency JSON store, ~KiB per account, drop-safe permits. A token bucket converts a provider's fixed-window allowance into a smoother, *stricter* throughput curve — swapping would under-admit against real provider quotas.

**Verdict: borrow later — the reservation pattern only. 4 h, no dependency, no DB.** Do not port the limiter, the priority/scopes model, or the DB.

---

## 3. Helicone Rust / Martian — checked, nothing new

- **Helicone/ai-gateway** (`9649b27`, Rust, 195 `.rs`): limiter is `tower_governor` + `governor 0.8.1` in-process (`ai-gateway/Cargo.toml:79`, `src/middleware/rate_limit/service.rs:8-30`) with a Redis backend for shared state (`src/middleware/rate_limit/redis_service.rs`, `redis 0.32`). GCRA in memory, Redis for the cluster. Governor is unavailable offline (§1); Redis is not applicable. Their design adds nothing over our ring — GCRA is a subset of what rolling buckets already give us.
- **Martian router**: `withmartian/router` and `withmartian/martian-router` both 404 on the GitHub API — repo gone/renamed. Nothing to read.

Stopped there, as instructed.

---

| fork subsystem | our approach | prior art that beats it | migration cost hours | worth it? |
|---|---|---|---|---|
| **quota ring** `src/router/quota.rs` | 12 limiters × 6 window sizes, fixed/rolling with calendar anchors, fixed-cap ring (1/7/24/60), RAII permit, in-flight cap **only when rps/tps set** | TensorZero reserve-then-reconcile (`rate_limiting/mod.rs:556,820`; `.../rate_limiting_manager.rs:143,195`): estimate cost up-front, settle at release, no refund on truncation. Also nano-dollar cost buckets, sorted multi-dim scope keys. Their actual bucket (SQL token bucket) is weaker than our ring. | 4 (reservation + settle + no-refund-on-error, inside existing `acquire`/`release`); 0 for the rest | **Yes, 4 h — reservation only.** No swap: their limiter needs Postgres/Valkey and cannot express Monday-09:00 resets. |
| **circuit breaker** `src/router/circuit.rs` | per-connection health in a `DashMap`: cooldown, exponential backoff (1 s→120 s, level 15), 5-step model ban, breaker threshold/window per auth type, in-flight guard | **None.** TensorZero has per-request retries only (`utils/retries.rs:58`), no breaker, no health state; Helicone has none either. | 0 | **No** — we are ahead; nothing to take. |
| **egress pool** `src/upstream/egress.rs` | `ProxyPool` with 5 rotation strategies (round-robin, random, session/sticky, latency, rendezvous), health + failing/cooldown, per-egress rolling 60 s rpm and 350 ms min spacing (`egress.rs:464-522`), tunnel/worker/relay hops | **None.** TensorZero reads `HTTP_PROXY` env into `reqwest::Proxy` (`tensorzero-http/src/lib.rs:783`) and stops there; Helicone has no egress pool. | 0 | **No** — nothing to borrow; our per-egress limiter already duplicates their concept with better expiry. |
| **request-usage accounting** `src/core/chat_core.rs` | upstream `usage` recorded verbatim (`chat_core.rs:579`), `conservative_prompt_tokens` estimate for pre-flight and for errors (`:718`, `:1933`), `synthesized_usage` when a folded stream reports none (`:3594`), settled via `permit.release(usage.prompt, usage.completion)` (`:1134`) | TensorZero `Exact`/`UnderEstimate` split (`rate_limiting/mod.rs:556-576`) + cost reconciliation; its own token estimate (2 chars/token, `:845`) is cruder than ours | 3 (cost-in-nano-dollars as a third resource, only if a "spend cap" rule is wanted) | **Later, maybe.** The `UnderEstimate` discipline (never refund when the stream was cut) is worth copying into the reservation patch for free; the cost bucket is only worth it if someone asks for dollar budgets. |

---

**Single most valuable borrowable idea:** reserve a conservative token estimate against
the token ring at `acquire` and settle the delta at `release`, issuing no refund when
the response was truncated — it closes the concurrent-burst overshoot that our
`IN_FLIGHT_CAP` only covers for per-second limits, in ~40 lines, in the existing
rings, with no new crate, no database, and no change to the JSON store.
