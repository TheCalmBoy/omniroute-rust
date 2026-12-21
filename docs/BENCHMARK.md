# Memory & Concurrency Benchmark: omniroute-rust vs the original (TypeScript)

> Subjects: the original [diegosouzapw/OmniRoute](https://github.com/diegosouzapw/OmniRoute)
> v3.8.50 (published npm package, Next.js standalone production build) vs this
> Rust rewrite **v1.1.7** (release build). 中文版见 [docs/zh/BENCHMARK.md](zh/BENCHMARK.md)；
> results summary also in [README.md](../README.md#benchmarks-and-memory--with-the-conditions-attached)。
>
> **Historical, not current.** These numbers were measured 2026-10-29
> against v1.1.7 and have not been re-run for the current release. The
> chat-throughput rows compare against the original's flat 64 rps
> in-memory limiter ceiling (see the note under the tables), not its
> engine throughput, and the load generator used at the time measured
> response headers in wave barriers — it has since been rewritten
> closed-loop with body draining and warmup, so new runs are not
> directly comparable to the tables below. Current idle/warm RSS for a
> real deployment is far above the fresh-boot 14 MB below (see README).

## 1. Methodology

| Item | Detail |
|---|---|
| Machine | One machine (22 logical CPUs / 16 GB, WSL2, Linux 6.18.54, Ubuntu 20.04, glibc 2.31); both gateways run serially, not concurrently |
| Upstream | Both gateways point at the **same** high-performance mock upstream (`examples/mock_upstream.rs`, axum; instant JSON / 6-chunk SSE), eliminating upstream variance |
| Endpoints under test | ① `GET /healthz` (pure gateway overhead, no upstream) ② `POST /v1/chat/completions` JSON non-streaming ③ same endpoint, SSE streaming |
| Load tool | `examples/loadgen.rs` (tokio + reqwest), concurrency 16 / 64, 5–6 s per scenario. As run in 2026-10 it spawned request waves, stopped at response headers, and divided by the nominal duration; the current version is closed-loop with warmup, body draining/validation, per-request timeout, and rps over actual elapsed time |
| Memory metric | Sum of process-tree RSS (CLI launcher + child processes); sampled mid-load per scenario, idle = mean of 3 samples |
| Rate limits | Raised **identically** on both sides (original via `PATCH /api/resilience` → 100,000 RPM / 0 ms interval / 128 concurrent; Rust via the same values through env vars) so the benchmark measures the engine, not the quota queue |
| Fairness | Same mock upstream, same logical model (`mock-model`; provider prefixes are implementation-specific), same load client |

## 2. Results

> Re-run **2026-10-29** on the current build — omniroute-rust **v1.1.7** (commit
> `f9502e0`) vs the same original npm v3.8.50 — with dedicated bench instances;
> the live service port (20129) is never used. Both sides were booted **fresh**
> (new data dir, no prior load) right before their own run, so RSS starts from
> the real idle baseline. Raw artefacts: `/tmp/omni-bench-results6/`
> (`*.rss` = per-scenario RSS samples, `*_f.json` = loadgen output).

### Memory (RSS, process-tree total)

| State | omniroute-rust | Original (TS) | Ratio |
|---|---|---|---|
| Idle (after boot) | **14 MB** | 794 MB | **~57×** |
| `/healthz` 16 concurrent | 14 MB | 987 MB | ~71× |
| chat JSON 16 concurrent | 22 MB | 1.06 GB | ~48× |
| chat JSON 64 concurrent | 32 MB | 1.22 GB | ~38× |
| SSE 16 concurrent | 23 MB | 1.07 GB | ~47× |
| SSE 64 concurrent | 33 MB | 1.22 GB | ~37× |

Peak measured: **33 MB** (Rust) vs **1.22 GB** (original). The original does not
return memory after load — after the 64-concurrency tests it stayed at ~1.26 GB
idle.

### Concurrency throughput (same mock upstream, zero errors on both sides)

| Scenario | Concurrency | omniroute-rust | Original | Ratio |
|---|---|---|---|---|
| `GET /healthz` (pure gateway) | 16 | **27,208 rps** | 1,205 rps | ~23× |
| `GET /healthz` (pure gateway) | 64 | **50,293 rps** | 1,397 rps | ~36× |
| chat JSON (proxy) | 16 | **8,688 rps** | 56 rps | ~155× |
| chat JSON (proxy) | 64 | **14,293 rps** | 64 rps | ~223× |
| chat SSE streaming | 16 | **333 rps** | 56 rps | ~6.0× |
| chat SSE streaming | 64 | **1,280 rps** | 64 rps | ~20× |

### Latency (p50 / p99, ms)

| Scenario | omniroute-rust p50/p99 | Original p50/p99 |
|---|---|---|
| healthz c16 | 0 / 0 | 7 / 18 |
| healthz c64 | 0 / 1 | 22 / 49 |
| JSON proxy c16 | 1 / 2 | 231 / 431 |
| JSON proxy c64 | 3 / 4 | 835 / 1,070 |
| SSE c16 | 47 / 50 | 227 / 314 |
| SSE c64 | 48 / 51 | 878 / 1,176 |

> Note: in SSE mode both sides are bounded by the mock's 6-chunk sequence (6
> events per request); rps counts complete SSE transactions, not single chunks.
> Error counts were **0** for every Rust scenario and every original scenario —
> the throughput gap is not a "sheds load faster" artefact.
>
> The original's chat path is now gated at 64 rps (and ~56 rps at 16 concurrent,
> where its in-memory limiter is the binding constraint): 384 requests per 6 s
> at both concurrencies, i.e. a flat ceiling, not a queue. Ordering was ruled
> out by running the original first on a fresh instance and re-running it after
> the Rust side — both gave the same numbers. One earlier 64-concurrency SSE run
> on a long-lived instance collapsed to 10.7 rps (p50 ≈ 24 s) and did not
> reproduce in four immediate re-runs (56 / 53.3 / 64 / 64 rps), so it is
> excluded as an outlier.

## 3. Where the differences come from

1. **Per-request framework cost**: in the original every request traverses the
   Next.js middleware/authz pipeline (`src/proxy.ts` matcher covers all
   paths) — even `/healthz` pays the full chain (~7–22 ms fixed overhead per
   request → ~0.9–1.2 s of queueing at 64 concurrency). In the Rust version,
   axum dispatches straight to the handler.
2. **Per-request database writes**: the original writes every request to its
   SQLite history (request/response/routing diagnostics) plus its in-memory
   rate-limit accounting — a major factor in the flat 56–64 rps ceiling. At
   benchmark time (v1.1.7) the Rust core kept history in memory only; the
   current release persists request history/audit to SQLite too, so this
   factor no longer applies as written and is one more reason the tables
   are historical.
3. **Memory baseline**: the intrinsic cost of Next.js + Node V8 heap +
   instrumentation + catalog caches; Rust has no GC and a static registry.
4. **SSE transactions**: the original pushes every stream frame through PII
   sanitization / compression echo / statistics pipelines; the Rust version
   translates frames with direct conversions.

## 4. Conclusion (historical, v1.1.7 vs original v3.8.50)

Against the original production stack — same upstream, same load tool, same
machine, run serially — the Rust rewrite achieved, in that 2026-10-29 run:

- Memory: idle **~57× lower** (14 MB vs 794 MB), under load **~37–71× lower**
  (14–33 MB vs 987 MB–1.22 GB)
- Throughput: JSON proxy **~155–223×** and SSE streaming **~6.0–20×**
  *against the original's 64 rps limiter ceiling*, pure gateway path
  (`/healthz`) **~23–36×**
- Latency: JSON proxy p50 is 1–3 ms vs 231–835 ms; at 64 concurrent,
  tail latency (p99) is 4 ms vs 1,070 ms (JSON) and 51 ms vs 1,176 ms (SSE)

## 5. How to reproduce

Bench-only instances on bench-only ports with throwaway data dirs — never
the live service port (20129) or a real data dir. Background auto-updaters
are disabled so network refreshes cannot pollute the run, and the load
generator authenticates with the bench key.

```bash
# 1) Build the mock upstream, the load generator and the gateway
cargo build --release --example mock_upstream --example loadgen
cargo build --release

# 2) Start the mock upstream (:9900)
./target/release/examples/mock_upstream 9900 &

# 3) Rust gateway on a BENCH-ONLY port (20139). Seed the bench provider
#    pointing at the mock, raise limits, disable every auto-updater.
mkdir -p /tmp/omni-bench-rs && cat > /tmp/omni-bench-rs/provider-credentials.json <<'JSON'
{"providers":{"openai-compatible-bench":{"apiKey":"bench-upstream",
  "baseUrl":"http://127.0.0.1:9900/v1","models":["mock-model"]}}}
JSON
OMNIROUTE_DATA_DIR=/tmp/omni-bench-rs \
OMNIROUTE_API_KEY=<redacted> \
OMNIROUTE_REQUESTS_PER_MINUTE=100000 OMNIROUTE_MIN_TIME_BETWEEN_REQUESTS_MS=0 \
OMNIROUTE_CONCURRENT_REQUESTS=128 \
OMNIROUTE_MODEL_CATALOG_AUTOUPDATE=false \
OMNIROUTE_OPENCODE_FREE_AUTOUPDATE=false \
OMNIROUTE_OPENCODE_QUOTA_AUTOUPDATE=false \
OMNIROUTE_PROVIDER_SYNC_AUTOUPDATE=false \
OMNIROUTE_ARTIFICIAL_ANALYSIS_AUTOUPDATE=false \
./target/release/omniroute serve --port 20139 &
RS_PID=$!

# 4) Original (npm 3.8.50) on :20140 with its own DATA_DIR (its default is
#    ~/.omniroute), raise its limits FIRST — otherwise its request queue
#    dominates the result — then register the mock as a provider node +
#    connection and issue an API key. First dashboard password is CHANGEME.
DATA_DIR=/tmp/omni-bench-ts/data omniroute serve --port 20140 --no-open --no-tray &
curl -s -c /tmp/cj.txt -X POST http://127.0.0.1:20140/api/auth/login \
  -H 'content-type: application/json' -d '{"password":"CHANGEME"}'
curl -X PATCH http://127.0.0.1:20140/api/resilience -b /tmp/cj.txt \
  -H 'content-type: application/json' \
  -d '{"requestQueue":{"requestsPerMinute":100000,"minTimeBetweenRequestsMs":0,"concurrentRequests":128}}'
#    -> {"node":{"id":"openai-compatible-chat-<uuid>",...}}
curl -X POST http://127.0.0.1:20140/api/provider-nodes -b /tmp/cj.txt \
  -H 'content-type: application/json' \
  -d '{"name":"Mock Bench","prefix":"openai-compatible-bench",
       "baseUrl":"http://127.0.0.1:9900/v1","apiType":"chat"}'
curl -X POST http://127.0.0.1:20140/api/providers -b /tmp/cj.txt \
  -H 'content-type: application/json' \
  -d '{"provider":"openai-compatible-chat-<uuid>","name":"Mock Bench","apiKey":"bench-upstream"}'
curl -X POST http://127.0.0.1:20140/api/keys -b /tmp/cj.txt \
  -H 'content-type: application/json' -d '{"name":"bench-master"}'   # -> sk-...

# 5) Load (closed-loop; 2 s warmup excluded, bodies drained and validated)
./target/release/examples/loadgen --url http://127.0.0.1:20139/v1/chat/completions \
  --mode json --concurrency 64 --duration 6 --warmup 2 \
  --model "openai-compatible-bench/mock-model" --api-key bench-master

# 6) Memory mid-load: the Rust gateway is one process; the original is a
#    supervisor + Next server + helper children, so sum its whole tree.
ps -o rss= -p "$RS_PID"                 # Rust gateway RSS (KB)
pstree -p <original-supervisor-pid>     # then sum rss= over those pids
```

The historical numbers above were collected with the earlier wave-barrier
loadgen, Rust on 20129 and the original on 20130, sampling process-tree
RSS mid-load (4 samples 1.5–5.5 s into each 6 s run; idle = mean of 3
samples of a freshly booted instance). All results are single runs; the
Rust figures repeated within ~2% across runs, and the original's flat
56–64 rps ceiling reproduced in every run. A re-run with the current
closed-loop loadgen and current release would supersede the tables; until
then they are a historical record, not a current claim.

## 6. Limitations

- The original is the complete production stack (dashboard, DB, telemetry);
  the comparison is **end-to-end gateway behavior**, not an isolated
  translation-engine microbenchmark.
- The benchmark model issues very short requests (the mock replies instantly),
  which amplifies framework-overhead differences; for real minute-long
  generations the durable difference is the **memory cost per concurrent
  connection**.
- Single runs on one contended WSL2 machine, no repetition statistics;
  treat ratios as order-of-magnitude, not precise multipliers.
- WSL2 environment, single-machine loopback; network RTT is zero, so results
  do not include cross-host latency.
