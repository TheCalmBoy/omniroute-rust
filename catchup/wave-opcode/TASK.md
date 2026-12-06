# WAVE-OPCODE — finish the OpenCode free-lane removal (compile-blocking, Actions-gated)

Status: **DISPATCH-READY, but the tree does not compile right now.**
This wave exists because a previous session (04:56–05:16) started the deletion and
stopped halfway. Nothing about it was committed. The four modules and the assets
are gone from the tree; **~145 call sites to those modules and 21 to `upstream::bun`
still reference them.**

Read this whole file before editing. Every number below was measured on the
working tree at 2026-12-06 06:00–06:20, not estimated.

Direction source: `~/omniroute-handoff/PROMPT.md` (user voice, 05:16) says
*"Remove the entire opencode subsystem"* — Phase A step 1 of `BUILD-PLAN.md`.

---

## 0. Current tree state (verify this yourself first)

```sh
cd /home/pedi/Documents/Codex/2026-12-04/https-github-com-liudasheng-omniroute-rust/work/omniroute-rust
git log --oneline -1          # expect d673c56
git status --short
```

Expected (measured):

```
HEAD = d673c56  perf(locale): cut to en-only, binary 83->20 MB
 M src/cli.rs                 (unstaged, 2 insertions / 53 deletions - the warm-up block)
 M src/lib.rs                 (unstaged, 4 pub mod lines removed)
D  src/opencode_free.rs               (staged, 3,407 lines)
D  src/opencode_free_budget.rs        (staged, 3,094)
D  src/opencode_free_egress.rs        (staged, 334)
D  src/opencode_quota.rs              (staged, 1,094)
D  src/opencode_free_assets/opencode_prompt_v2.txt   (staged)
D  src/opencode_free_assets/opencode_read_tool.json  (staged)
?? deploy/omniroute-launch.sh         (untracked, new - mimalloc wrapper, keep it)
```

**Still present and still needed:**
- `src/upstream/bun.rs` — 2,569 lines. **Do not delete it.** It is ~250 lines of
  `Egress` + `post`/`post_via` (the Bun-fingerprinted HTTP transport) and that
  transport is what keeps the wire fingerprint stable. Only the free-lane *callers*
  go away this wave. See §3.
- `tests/opencode_free_egress_probe.rs` — 940 lines, delete.
- `deploy/opencode-free.env.example` — delete.
- `Cargo.toml` lines 37–41: `boring`, `flate2`, `brotli`, `ruzstd` — all four are
  used **only** by `src/upstream/bun.rs` (verified: zero hits outside it), so they
  stay until bun.rs is slimmed. §4.

---

## 1. Why this is blocking everything

`src/lib.rs` no longer declares the four modules, but 12 files still call into them:

| file | refs to a deleted module | any `opencode` token |
|---|---:|---:|
| `src/config.rs` | **98** | 139 |
| `tests/integration.rs` | **78** | 148 |
| `src/core/chat_core.rs` | 35 | 125 |
| `src/state.rs` | 34 | 65 |
| `src/server/admin.rs` | 28 | 44 |
| `src/router/combo.rs` | 25 | 43 |
| `src/upstream/executor.rs` | 9 | 31 |
| `src/server/mod.rs` | 2 | 4 |
| `src/server/security.rs` | 1 | 9 |
| `tests/opencode_free_egress_probe.rs` | 38 | 43 |

`grep -rhoE "opencode_free::…|opencode_quota::…"` totals **145** symbol call sites.
No `cargo build` can pass until they are gone. So this is not a nice-to-have
cleanup; it is the only thing standing between the tree and a green build.

Remaining references by symbol (top of list, for triage):

```
18 crate::opencode_free::is_free_lane_provider
 8 crate::opencode_free::test_lock
 8 crate::opencode_free::models
 7 crate::opencode_free::is_opencode_tier
 6 crate::opencode_quota::gated
 6 crate::opencode_quota::snapshot      (+ clear, serial_test_guard)
 6 crate::opencode_free::record_verdict
 6 crate::opencode_free::install_live
 6 crate::opencode_free::apply_agent_shape
 4 crate::opencode_free::status
 4 crate::opencode_free::note_session_success
 4 crate::opencode_free::is_free_usage_limit
 4 crate::opencode_free_budget::utc_iso
 3 crate::opencode_free::session_for / decide / apply_lane_headers
 2 crate::opencode_free::warm_session_for / snapshot
```

---

## 2. Scope boundary — read before you delete anything

**In scope (delete/edit):** the four modules, their assets, `tests/opencode_free_egress_probe.rs`,
`deploy/opencode-free.env.example`, and every reference that exists *only* to feed them.

**Explicitly OUT of scope — do not touch in this wave:**

1. **The three registry entries.** `src/registry.rs` has `opencode`, `opencode-zen`,
   `opencode-go` as ordinary keyed providers (lines ~667–676, each a 30-model list).
   `model_catalog.rs` has 11 rows referencing them (`"opencode"` ×6, `"opencode-go"` ×5,
   176 total `opencode` tokens — mostly model ids). **Leave all of it.** These are
   paid/free keyed providers a user may hold a real subscription to; removing them
   is a separate product decision and would break `registry.rs` model-sync tests,
   `compat_api_type.rs`, `inflight_leak_probe.rs`. The free *lane* is the anonymous,
   account-rotating, fingerprint-spoofing path — that is what dies here.
2. **`src/upstream/bun.rs`.** See §3.
3. **`src/model_catalog.rs`** — provider-agnostic capability data. Untouched.
4. **`src/usage_probe.rs`** — its `OpencodeProbe` (lines 364–380, plus the
   `&OpencodeProbe` registration at 583 and the alias test at 677) covers all three
   *provider* tiers via `/v1/account-quotas`. **Keep the probe.** Delete nothing here
   this wave. (It was listed for deletion in the earlier manifest's §9 step 16 as
   *"move `parse_balance` out of opencode_quota.rs"* — but `parse_balance` is only
   needed by the deleted quota module, so there is nothing to move. If
   `opencode_quota::parse_balance` fails to resolve anywhere in `usage_probe.rs`,
   that is a 1-line import to drop, nothing more.)
5. **Routing-obfuscation knobs and the OpenCode *client* setup guide** in `app.js` /
   `en.json` — third-party client docs and anti-classifier features, not the lane.

---

## 3. `src/upstream/bun.rs` — slim, do not delete

2,569 lines, 106 KB. Layered as:

| line range | what it is | fate |
|---|---|---|
| 1–~420 | `Egress` enum + `from_proxy_url` / `label` / `masked_label` / `validate_proxy_url` / `mask_proxy_url` / `mask_egress_label` + `ProxyUrl`/`ProxyScheme` parsing + `EGRESS_ERROR_CODE` + `is_egress_failure` | **KEEP** |
| ~424–2,569 | `post` / `post_via` and the whole blocking Bun-fingerprint HTTP/1.1 transport (TLS via `boring`, body framing, the blocking-reader worker) | **KEEP** |

Only `boring`, `flate2`, `brotli`, `ruzstd` and the JA3/JA4 constants are inside the
transport half. External users of the module are 21 call sites across 7 files, all
of them `Egress`-typed or the tiny helper fns:

```
13  crate::upstream::bun::Egress          (chat_core 2, admin 8, providers_admin 1, state 1, executor 1)
 3  crate::upstream::bun::EGRESS_ERROR_CODE  (chat_core, in free-lane error branches → go away with §6)
 1  crate::upstream::bun::validate_proxy_url  (config.rs:298, proxy-pool validation — KEEP)
 1  crate::upstream::bun::post_via            (executor.rs:184, execute_free_lane → go away with §5.6)
 1  crate::upstream::bun::mask_proxy_url      (admin.rs:451, proxy view masking — KEEP)
 1  crate::upstream::bun::mask_egress_label   (chat_core.rs:3260, free-lane error → go away with §6)
 1  crate::upstream::bun::is_egress_failure   (executor.rs:193, execute_free_lane → go away with §5.6)
```

So after this wave the module keeps `Egress`, the four mask/validate helpers and
nothing else calls `post_via`. **That leaves `post`/`post_via` and the transport
dead code.** Two acceptable outcomes:

- **(a) recommended, smallest diff:** keep all of bun.rs as-is this wave. Dead code
  is a warning, not an error; `cargo clippy` already prints pre-existing warnings and
  the repo does not gate `-D warnings`. Deleting the transport is a *separate*
  follow-up once the build is green again.
- **(b) optional:** after the build is green, delete `post`/`post_via` + `RawResponse`
  + the transport fns (all of lines ~424–2,569) and drop `boring`/`flate2`/`brotli`/
  `ruzstd` from Cargo.toml. That is worth ~4 crates, a C++ toolchain and
  `cmake >= 3.22` out of the build. Do it in its own commit, not this one.

**Do not do (b) in the same commit as the compile fix.** Mixing "make it build" with
"drop four crates" makes a red build impossible to bisect.

---

## 4. `Cargo.toml`

This wave: **no Cargo.toml change.** All four deps are still used by the surviving
`bun.rs`. (Change is option (b) above, gated on the build being green first.)

Note for whoever does (b): `brotli` appears **twice** in `Cargo.lock` —
`8.0.4` (pulled by `async-compression`, i.e. reqwest's brotli feature) and `9.1.1`
(ours). Dropping our `brotli = "9.1.1"` leaves 8.0.4 in place; a name-keyed lock
diff will look like "brotli survived", which is correct, not a failed edit. `flate2`
and `ruzstd` have no other dependents. `boring-sys` pulls `bindgen` + `cmake`.

---

## 5. Edit order (each step compiles independently)

The order matters: top-down so every intermediate commit has the fewest broken refs.
Do **not** run `cargo build` between steps — you have no local cargo; the CI workflow
is the gate. Run `git add -A && git commit` per step and let CI tell you.

### 5.1 `tests/` (largest single win, slowest to get right)

```sh
git rm tests/opencode_free_egress_probe.rs        # 940 lines, 43 refs
git rm deploy/opencode-free.env.example
```

Then in `tests/integration.rs` (5,341 lines, 57 `#[test]`/`#[tokio::test]` attrs over 98
fns incl. helpers, **78 refs to deleted modules, 148 `opencode` tokens**): delete the test
fns and their helpers whose names match the free lane. Measured list of fn names to remove:

```
reset_free_lane_state (297)
free_lane_pool_state (528)
free_lane_status (583)
free_lane_chat (595)
free_lane_chat_with (601)
exhausted_subscription_quota_keeps_free_opencode_go_models_dispatchable (843)   ← see caveat
free_lane_candidates_fall_back_in_the_documented_order (1225)
opencode_free_lane_enforces_the_anonymous_contract_and_learns_denials (1276)
opencode_free_lane_rotates_accounts_and_then_skips_locally (1631)
opencode_free_lane_learns_the_egress_scope_and_stops_probing (1726)
opencode_free_lane_treats_a_short_retry_after_as_a_burst_limit (1778)
opencode_free_lane_serves_a_warm_session_past_the_budget (1827)
```

**Caveat on (843):** `exhausted_subscription_quota_keeps_free_opencode_go_models_dispatchable`
tests `opencode-go` as a **keyed provider**, not the free lane. If it compiles after
the module deletions (check its body for `opencode_quota::` / `opencode_free::` calls),
**keep it** and only fix its imports. If it depends on the deleted quota module, block-
comment it with a `// REMOVED WITH FREE LANE:` reason rather than silently dropping it.

Also grep `tests/` for `opencode_free::test_lock` — the deleted module exported a
serial test guard; any test that took it needs the guard call deleted, not the test.

### 5.2 `src/server/mod.rs` (4 lines)

Delete routes 99–102:
```rust
.route("/v1/opencode-free",           get(models::opencode_free_status))
.route("/v1/opencode-free/refresh",   post(models::opencode_free_refresh))
.route("/v1/opencode-usage",          get(models::opencode_usage))
.route("/v1/opencode-usage/refresh",  post(models::opencode_usage_refresh))
```
Keep `/v1/free-tiers` (line 92) and `/v1/account-quotas` — provider-agnostic.

### 5.3 `src/server/models.rs`

Current state is better than the earlier manifest claimed: **0 refs to a deleted
module** (the 04:56 pass already removed the four handlers). What remains is 4
`free_lane`-ish tokens and the `test_lock`/`BucketView` test imports at line 904.
Confirm with:
```sh
grep -nE "opencode_free|opencode_quota|BucketView|free_lane" src/server/models.rs
```
Delete any leftover `use crate::opencode_free_budget::BucketView;` and the test that
builds `bucket_view(...)`. If `snapshot_all()` is gone from the tree, the
`/v1/models` free-lane branch already collapsed to the default map — verify and move on.

### 5.4 `src/server/admin.rs` (28 module refs, 44 tokens)

- `probe_connection_with_model` / `dispatch_probe`: delete the free-lane branch;
  keep the generic probe path.
- `:1075` `fn ... (egress: &crate::upstream::bun::Egress)` and `:1083`
  `.execute_free_lane(url, headers, payload, 15_000, egress)` — this whole fn is
  free-lane-only; delete it and its `:1110–1131` helper pair.
- `:2219/:2234` `egress`-comparison inside the proxy-pool probe — free-lane-only,
  delete with the fn.
- Keep `:451` `bun::mask_proxy_url` (the provider-connection view masks `proxyUrl`).

### 5.5 `src/config.rs` (98 module refs — the biggest single file)

Delete the `[opencode_free]` surface, in this order (line numbers from the earlier
manifest are still valid for this file since it was not edited at 04:56):

- `~115–150` `pub struct OpenCodeFreeTuning`
- `~152–183` `pub struct OpenCodeFreeSettings`
- `~185–334` `pub fn resolve_opencode_free_settings(...)`
- `~348–352` the `opencode_free: OpenCodeFreeTuning` field on `TomlFile` + doc comment
- the 18 `opencode_free_*` fields on `Config`
- the env readers and the literal initialisers
- `base_url_for` normalization branch
- **keep** `~290–305` proxy-pool parsing and its `bun::validate_proxy_url` call — only
  the `tracing::warn!` message text mentioning "opencode free lane" changes; reword to
  `"ignoring an invalid proxy pool entry"`.
- the `#[cfg(test)]` block: 93 `opencode` tokens. Delete the free-lane config tests;
  keep any test that only exercises `proxy_pool` parsing.

### 5.6 `src/upstream/executor.rs`

- delete `pub async fn execute_free_lane` (line 176) and its `bun::post_via` /
  `bun::is_egress_failure` uses (178–194)
- keep `UpstreamError::Egress(String)` (line 30) — it is the free lane's variant; with
  `execute_free_lane` gone it becomes unreachable. Either delete the variant **and**
  `chat_core.rs:3246`'s match arm, or keep both as dead but compiling. Prefer deleting
  both together; a half-done variant swap is how you get a non-exhaustive match.
- keep the `use` of `bun::Egress` **only** if the signature still needs it — it will
  not once `execute_free_lane` is gone.
- `:229` `require_compatible_base_url`, `:243` `build_upstream_request` — untouched
  (provider-agnostic).

### 5.7 `src/state.rs` (34 module refs)

- delete the ~26 free-lane test/setup initialisers
- `AppState::for_tests` (`~386–411`) — drop the free-lane fields
- **keep** `AccountCredential.proxy_url` (`:35`) and its doc comment, but reword
  `crate::upstream::bun::Egress` → still valid, the type survives. Only the sentence
  "The free lane tunnels this account's traffic through it" becomes false; rewrite to
  "Keyed-provider dispatches may tunnel through it."
- `:1292 proxy_url: None` — keep (the struct still has the field).

### 5.8 `src/core/chat_core.rs` (35 module refs, 125 tokens)

Delete, in this order:
- `try_free_lane_candidate` (the 372-line fn) and every call to it
- `free_warm_retry`
- `is_opencode_free_lane`, `subscription_gated`, `chain_has_subscription_gated`,
  `is_account_quota_refusal`, `WARM_PROBE_ATTEMPTS`
- every free-lane branch inside `try_candidate` — including the block at **986–1000**
  (`is_free_lane_provider(...) && (is_free_usage_limit(...) || err.code ==
  opencode_free_budget::QUOTA_ERROR_CODE || err.code == bun::EGRESS_ERROR_CODE)`) and
  the `EGRESS_ERROR_CODE` join at **1978**
- `lane_egress` param at `:1717` and its `Egress::from_proxy_url` at `:3219`, plus the
  `mask_egress_label` at `:3260` and `UpstreamError::Egress` arm at `:3246`

Keep: the generic candidate loop, cooldown/circuit logic, `TryResult`, translation and
streaming. This is the highest-risk file in the wave — it is 3,000+ lines and the free
lane is woven through the retry loop. Budget **the most time here**, and if the ff is
too tangled, split it: first delete the standalone fns + tests (mechanical), get green,
then unpick the `try_candidate` branches in a second commit.

### 5.9 `src/router/combo.rs` (25 module refs)

- delete the `auto/free` Zen step and its `is_free_model` free-lane arms
- replace `order_models_for`'s free-lane ordering with a catalog-driven sort
  (`model_catalog.rs` is untouched and already has the capability rows)
- 4 `free_lane` tokens at test level — delete those tests

### 5.10 `src/server/security.rs` (1 ref)

`canonical_lane(...)` is free-lane-only (it normalises `opencode`/`opencode-zen` to one
lane). Delete it and its single caller. Leave the other 8 `opencode` tokens — those are
generic route/auth strings.

### 5.11 `src/errors.rs`

Zero refs to the deleted modules already. The `free_lane_unavailable` constructor at
`123–152` and its test at `497` are still present but now never constructed — delete
both (5 `opencode` tokens total).

### 5.12 `src/cli.rs` — already done, unstaged

`git diff src/cli.rs` shows the warm-up / shutdown block already removed (−53/+2).
Nothing to do but `git add`.

### 5.13 Verification you can actually run here

No local cargo (hard constraint). What you *can* run:

```sh
grep -rnE "opencode_free|opencode_quota|OpenCodeFree" src/ tests/ --include=*.rs | wc -l   # target: 0
grep -rnE "crate::upstream::bun::" src/ --include=*.rs | wc -l                             # target: 5 (Egress×2 in admin's kept view, validate_proxy_url, mask_proxy_url, +dsl)
rustfmt --check --edition 2021 $(git diff --name-only HEAD -- '*.rs') 2>&1 | head -20       # must be clean on touched files
git diff --check                                                                           # whitespace
```

Then push the branch and let `.github/workflows/ci.yml` (`cargo test --locked
--all-features`) be the gate. **Do not run `cargo fmt`.**

---

## 6. Scale of the diff (so review is not a surprise)

```
staged already:     6 files, 8,147 deletions
remaining edits:    11 source files + 1 test file
net deletions:      ~11,000 (modules + assets + probe test)
                    ~2,500–3,000 (surviving files, mostly #[cfg(test)] blocks)
Cargo.toml:         unchanged this wave
```

This is a **large** commit series, not a one-file fix. The earlier manifest
(`~/omniroute-handoff/opencode-removal-manifest.md`, 721 lines) has the per-line
guidance for every file in §5; use it as the reference, but **correct it where it
disagrees with the measurements in §0 and §5** — it was written mid-deletion and
several of its line numbers and its "delete bun.rs" advice are wrong.

---

## 7. Stop conditions

- `grep` for the three deleted-module names returns **0** in `src/` + `tests/`.
- No `src/` file imports `crate::upstream::bun::{post, post_via, is_egress_failure}`
  except `bun.rs` itself.
- `git diff --stat` shows **no change to `registry.rs`, `model_catalog.rs`,
  `usage_probe.rs`** (out of scope, §2).
- CI (`cargo test --locked --all-features`) green on the branch.
- If `chat_core.rs` proves untangleable in one pass, report **done-partial** with the
  standalone-fn deletions committed and the `try_candidate` branches untouched, and
  say exactly which line ranges remain.
