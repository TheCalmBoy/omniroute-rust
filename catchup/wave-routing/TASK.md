# TASK: port the v3.8.55 combo/routing controls — per-target schedule + OpenRouter routing policy

Owner: catchup/main (fork of `liuasheng/omniroute-rust`). Worktree: `/fork`. TS upstream:
`/upstream` (`cheaper-inference/omniroute`, read-only clone). This file is a **worker brief**,
not a merge request: the owner reviews and commits.

**Why this wave.** The operator asked for *more control over combo providers and more routing
options* (voice note 2026-12-06, recorded in `catchup/PRODUCT-DIRECTION-2026-12-06.md`; UI
explicitly parked). Everything below was diffed out of the release delta
`v3.8.54-hotfix.1..v3.8.55` (142 commits) and read at the pinned SHA — not summarised from
release notes.

**Pin.** `cheaper-inference/omniroute` tag `v3.8.55` = commit
`07315b10ac3293c54187b125a8041b097937bd19` (2026-12-06T02:44:37-03:00). Every `upstream_ref`
below is `path@07315b1`. Re-read with:

```
cd /home/pedi/work/upstream
git show 07315b1:open-sse/services/combo/targetSchedule.ts
```

---

## Scope contract

Allowed: `src/router/schedule.rs` (new), `src/router/mod.rs` (one `pub mod` line),
`src/router/combo.rs`, `src/server/combos_admin.rs`, `src/server/dashboard.rs` (upsert
validation only), `src/upstream/openrouter_routing.rs` (new), `src/upstream/executor.rs`,
`src/config.rs`, `tests/combo_target_schedule.rs` (new), `tests/openrouter_routing.rs` (new),
`catchup/ledger/translators.seed.md` (status rows).

Forbidden: `Cargo.toml`, `Cargo.lock`, `.github/`, `build.rs`, `unsafe`, any new crate, any
`src/translate/*` rewrite, `src/opencode_free.rs`, `docs/research/`, `docs/superpowers/`, the
live instance on `127.0.0.1:20128`, `git push` (origin is on HOLD).

The fork has **no date/time crate**. `chrono`, `time`, `jiff`, `chrono-tz` are all absent from
`Cargo.toml`. Design around that; do not add one.

---

## Already covered upstream — do NOT port these

Checked file by file this tick. Recording them here so nobody re-litigates them next wave.

| upstream file@07315b1 | fork evidence | verdict |
|---|---|---|
| `open-sse/services/combo/outputLimitPolicy.ts` (166 L) | `src/core/chat_core.rs:2851` clamps the request to `provider_max_tokens(...)` per candidate; `grep -n max_tokens src/router/combo.rs` → 0 hits, so no candidate is ever dropped from the pool on an output ceiling | the fork already implements the *behaviour* the upstream advisory flag exists to produce (clamp, keep the target). Do not add an `outputLimitAdvisory` flag. |
| `src/lib/combos/hiddenComboMembers.ts` (214 L), `hiddenComboMemberMark.ts` (33 L) | `src/router/combo.rs:452-455` retains only `!state.model_is_hidden(...)` at dispatch; test `combo_skips_hidden_fallback_models` at `combo.rs:1521` | dispatch side already done. The 3.8.55 delta is a *read-time dashboard mark* (`HiddenComboMemberRef`) — UI, parked by the operator. |
| `open-sse/services/combo/candidateBudget.ts` (54 L) | needs `costPer1MTokens` in USD per candidate; the fork's only price signal is `provider_cost()` at `combo.rs:213`, a relative unit table, not USD | **blocked**: porting it on relative units would emit fake money and a fake `402`. Needs a real pricing table first — next wave, not this one. |

---

## Reconciliation with `1a10924` (landed by the live lane at 16:41 +0330)

A sibling commit landed while this brief was being written and changes the shape it must target:

- `src/server/combos_admin.rs:23` now has `ComboTarget { target, weight, label, hidden,
  fallback_only_on_quota_exhaustion, enabled }`, and `ManagedCombo` (`:46`) carries
  `targets: Vec<ComboTarget>` (`:63`) with `member_specs()` at `:82` falling back to the legacy
  strings.
- **`member_specs()` has zero callers** — `grep -rn member_specs src/` returns only its
  definition, so `targets` is landed *shape*, not wired behaviour. Do **not** wire it into
  dispatch in this wave; that is its own change with its own regression surface.
- Consequence for D1: attach the schedule to `ComboTarget` (per target is what upstream means —
  `comboTargetScheduleSchema`), and filter by matching each expanded candidate's
  `provider`/`model` against `ComboTarget.target` (`"provider"` or `"provider/model"`). That
  works against today's dispatch path and stays correct once `member_specs()` is wired.
- `catchup/PORT-3855-ROUTING.md` (same commit) defers this exact feature as row 5 because
  "`chrono-tz` is not in the offline registry cache". The UTC-or-`±HH:MM` adaptation below is the
  way to un-defer it without that crate; the owner flips that row after review — the worker does
  not edit that file.

---

# DELIVERABLE 1 — per-target schedule (`targetSchedule.ts`)

`upstream_ref: open-sse/services/combo/targetSchedule.ts@07315b1` (86 L)

Today a combo member is tried whenever the combo runs. Upstream 3.8.55 lets an operator say "this
provider is only eligible Mon–Fri 09:00–17:00 in Europe/Berlin". That is the single most direct
answer to "more control over combo providers".

## Upstream semantics, as read

- `COMBO_SCHEDULE_DAYS = ["Sun","Mon","Tue","Wed","Thu","Fri","Sat"]`, `MAX_COMBO_SCHEDULE_WINDOWS = 32`.
- clock regex `^(?:[01][0-9]|2[0-3]):[0-5][0-9]$`; `end` additionally accepts the literal `24:00`.
- a window is `{days: 1..7 entries, start, end}` with `start !== end`; a schedule is
  `{timezone: 1..80 chars, mode?: "allow_only", windows: 1..32}`; both objects are **strict**
  (unknown keys are a validation error).
- matching is allow-only: a target is eligible iff the wall-clock instant falls inside at least
  one window. The matcher is built once per request (`createComboScheduleMatcher(now)`) and
  reuses one clock read per timezone.

## Rust design

New `src/router/schedule.rs`, pure functions, `serde` + `std::time` only:

```rust
pub enum ScheduleDay { Sun, Mon, Tue, Wed, Thu, Fri, Sat }      // serde: "Sun" … "Sat"
pub struct ScheduleWindow { pub days: Vec<ScheduleDay>, pub start: String, pub end: String }
pub enum ScheduleMode { AllowOnly }                            // serde: "allow_only"
pub struct ComboTargetSchedule {
    pub timezone: String,
    #[serde(default)] pub mode: Option<ScheduleMode>,
    pub windows: Vec<ScheduleWindow>,
}
pub enum ScheduleError { BadClock(&'static str), EmptyDays, TooManyDays,
                         StartEqualsEnd, TooManyWindows, BadTimezone(String), UnsupportedTimezone(String) }
impl ComboTargetSchedule {
    pub fn validate(&self) -> Result<(), ScheduleError>;       // mirrors the zod rules exactly
    pub fn is_open_at(&self, now: std::time::SystemTime) -> bool;
}
```

`#[serde(deny_unknown_fields)]` on both structs — that is the zod `.strict()` equivalent.

Matching rules to implement and test:

1. `start < end` → the window covers `[start, end)` on each listed day.
2. `start > end` → it **wraps midnight** and belongs to the day it starts: `Fri 22:00–02:00`
   covers Fri 22:00–24:00 and Sat 00:00–02:00. Implement as two ranges, not "any time".
3. `end == "24:00"` → end of that day (23:59 inclusive; treat minutes as `1440`).
4. day filtering uses the start day of the range, so a wrapped window's post-midnight half uses
   the *previous* day's entry — the same `yesterday` field upstream reads
   (`readLocalClock` returns `{ today, yesterday, time }`).

### Timezone — deliberate divergence, document it

Upstream resolves IANA names through `Intl.DateTimeFormat`. The fork cannot: no tz crate, no
`unsafe`, no `libc`, and the build must stay offline-installable. V1 therefore accepts:

- `"UTC"` (case-insensitive), and
- a fixed offset `+HH:MM` / `-HH:MM` in the range `±14:00` (e.g. `+03:30`).

Any other string (including a real IANA name such as `Europe/Berlin`) returns
`Err(UnsupportedTimezone(s))` at **validation** time, surfaced by the upsert handler as
`400 invalid combo: schedule timezone 'Europe/Berlin' is not supported by this build; use UTC or
+HH:MM`. Silent UTC fallback is forbidden — an operator who wrote a real timezone name must see
that it was refused. Put the divergence in the module header and name the upstream field it
corresponds to. Do **not** silently interpret an IANA name as UTC.

## Wiring, exact anchors

1. `src/server/combos_admin.rs:23` `ComboTarget` — add, after `enabled`:
   ```rust
   /// Time windows during which this member may be tried; `None` = always.
   /// `open-sse/services/combo/targetSchedule.ts@07315b1`.
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub target_schedule: Option<crate::router::schedule::ComboTargetSchedule>,
   ```
   Existing `combos.json` files load unchanged (`serde(default)`), including combos written before
   `targets` existed.
2. `src/server/dashboard.rs:1531` `combos_upsert` — after the existing `providers.is_empty()`
   guard, validate **every** `ComboTarget.target_schedule` and return
   `ApiError::new(400, format!("invalid combo: {e}"))` on the first failure. `combos_managed`
   (`dashboard.rs:1463`) needs no change: it serialises `ManagedCombo` including `targets`.
3. `src/router/combo.rs:365` `candidates_for_combo` — after expansion and before ordering,
   `retain` only the candidates whose member schedule is open. Build the lookup from the combo's
   own `targets` (`target` string → optional schedule) and apply it to the candidates that combo
   expanded; a nested combo filters with *its* `targets`, not the parent's (the `Candidate.combo`
   field at `combo.rs:89` says which combo produced the candidate). Members absent from `targets`
   — i.e. legacy `providers`/`models` entries — are always eligible.
4. Empty pool after filtering: keep the existing "no eligible target" error path — do not invent
   a status code. Add `schedule_closed` as the reason string in the existing log line so an
   operator can tell a schedule miss from a missing provider. Note the guard at `combo.rs:875`
   (all members hidden must fail, not silently widen): same rule applies here.
5. Dashboard preview reads go through the `PREVIEW` guard (`combo.rs:111-127`), so a filtered chain
   is shown without touching cursors. Keep `is_open_at` side-effect free.

## Tests first

Write these before the implementation; they must fail for the right reason, then pass.

`src/router/schedule.rs` `#[cfg(test)]`:
- rejects `"9:00"`, `"24:01"`, `"23:60"`, `start == end`, 0 days, 8 days, 33 windows, unknown key;
- accepts `end == "24:00"` and offset `+03:30` / `-09:30`;
- `Fri 22:00–02:00` at Fri 23:00 → open; Sat 01:00 → open; Sat 03:00 → closed; Thu 23:00 → closed;
- `+03:30` shifts the boundary by 210 minutes (assert against a fixed `SystemTime`, not `now()`);
- `"Europe/Berlin"` → `Err(UnsupportedTimezone)`, and the error text names the value.

`tests/combo_target_schedule.rs` (mock upstream, ephemeral port, explicit `Config`/`AppState`,
`tempfile` data dir — same harness as `tests/router_dispatch_probe.rs`):
- 2-target combo, one target `allow_only` and closed → the request lands on the open target only;
- both targets closed → the existing no-eligible error, no upstream call;
- `POST /v1/combos/managed` with a bad window → 400 + `invalid combo:`; a good schedule → 201 and
  it round-trips through `GET /v1/combos/managed` inside `targets[].target_schedule`;
- a legacy combo with no `targets` and no schedule behaves exactly as today (regression guard),
  and its members are never filtered.

## Done when

- [ ] `cargo test --test combo_target_schedule` green in CI; unit tests in the module green.
- [ ] No new crate, no `unsafe`; `src/router/schedule.rs` imports only `serde`/`std`.
- [ ] An existing `combos.json` without `target_schedule` still loads (one test asserts it).
- [ ] Divergence documented in the module header with the `upstream_ref`.

---

# DELIVERABLE 2 — OpenRouter routing policy (`openRouterRouting.ts`)

`upstream_ref: open-sse/services/openRouterRouting.ts@07315b1` (138 L) +
`open-sse/config/openRouterRouting.ts@07315b1` (38 L)

Upstream lets the operator pin OpenRouter's own provider routing: require zero-data-retention,
restrict serving precision (`quantizations`), and allow media requests without ZDR. The fork's
`openrouter` provider (`src/registry.rs:817`, passthrough models asserted at `:3222`) currently
forwards `body.provider` untouched, so none of it applies.

## Upstream semantics, as read

- Policy object (strict): `{ quantizations?: [1..n of int4,int8,fp4,mxfp4,nvfp4,fp6,fp8,mxfp8,
  fp16,bf16,fp32,unknown] deduped, zdr?: bool, allowImageWithoutZdr?: bool,
  allowVideoWithoutZdr?: bool }`.
- `applyRouting(body, policy, endpoint)`:
  - caller-supplied `body.provider` is parsed loosely (`zdr`, `quantizations`) — anything else
    in it is preserved;
  - `callerRequiresZdr = body.provider.zdr === true`;
  - `image`/`video`: refuse `400` unless the caller already required ZDR or the matching
    `allow*WithoutZdr` exception is set; message: *"ZDR enforcement for dedicated OpenRouter
    image requests is unverified"* / *"OpenRouter video generation is ineligible for ZDR"*;
  - `completion`: `policy.zdr` → `provider.zdr = true`; if `policy.quantizations` and **not**
    `allModelsHaveUndisclosedPrecision(body)`, intersect with any caller list; an empty
    intersection is `400 "OpenRouter request quantizations conflict with the routing policy"`;
  - returns the body with `provider` merged in, or the body unchanged when nothing was set.
- `quantizationFamilies`: `fp4 → [fp4, mxfp4, nvfp4]`, `fp8 → [fp8, mxfp8]`. Family collapse:
  if every family member survived the intersection, drop the members and keep the family token.
- `allModelsHaveUndisclosedPrecision`: true only when `body.preset` is absent **and** every one
  of `body.model` + `body.models[]` matches one of
  `/^anthropic\/claude(?:-|$)/`, `/^openai\/(?:gpt-(?!oss(?:-|:|$))|chatgpt-|o[1-9](?:-|:|$)|text-embedding-)/`,
  `/^google\/gemini-/`, `/^x-ai\/grok-(?:[3-9](?:[.:-]|$)|build-)/`, and none contains `@preset/`.
  These families do not publish serving precision, so quantization pinning is skipped for them.
- Policy unreadable/malformed → `503 "OpenRouter routing policy is unavailable"` (fail closed).

## Rust design

New `src/upstream/openrouter_routing.rs`:

```rust
pub struct OpenRouterRouting {
    pub quantizations: Option<Vec<Quantization>>,  // deduped, min 1
    pub zdr: Option<bool>,
    #[serde(rename = "allowImageWithoutZdr", default)] pub allow_image_without_zdr: Option<bool>,
    #[serde(rename = "allowVideoWithoutZdr", default)] pub allow_video_without_zdr: Option<bool>,
}
pub enum RoutingEndpoint { Completion, Image, Video, Audio }
pub fn apply(body: &mut serde_json::Value, policy: &OpenRouterRouting, endpoint: RoutingEndpoint)
    -> Result<(), String>;   // Err carries the exact upstream message text
```

- `fancy-regex` is already a dependency (`Cargo.toml`) if you want the four precision patterns as
  regex; plain `starts_with` chains are also acceptable and cheaper — either way the four models
  above must match and `openai/gpt-oss-120b` must **not**.
- Config: mirror the existing compression pattern — `Config.compression` at `src/config.rs:198`
  is backed by a raw `Option<serde_json::Value>` (`config.rs:128-131`) parsed from
  `omniroute.toml`. Add `pub openrouter_routing: OpenRouterRouting` for the `[openrouter.routing]`
  table the same way. No new file formats, no dashboard form (UI is parked).
- Call site: `src/upstream/executor.rs` — the request body is a `&Value` at `:43`/`:105` before
  the send. Apply only when the resolved candidate provider is `openrouter`; mutate a clone under
  the existing per-candidate prepare step, immediately after `normalize_request_for_wire_in_place`
  (`src/core/chat_core.rs:2889`), so the policy sees the final wire body.
- `apply` must never panic on a non-object `body.provider` (upstream returns 400 "Invalid
  OpenRouter provider preferences"; do the same).

## Tests first

`tests/openrouter_routing.rs` (unit-style, no network):
- policy `{zdr:true}` on a completion body → `provider.zdr == true`, other body keys untouched;
- caller `provider.zdr:false` + policy zdr → policy wins (true);
- policy `quantizations:["fp8"]` + caller `["fp8","mxfp8"]` → family kept (`["fp8"]`), not two tokens;
- policy `["fp4"]` + caller `["fp8"]` → `Err("OpenRouter request quantizations conflict with the routing policy")`;
- `model: "anthropic/claude-sonnet-4"` + policy quantizations → no `quantizations` key added;
- `model: "openai/gpt-oss-120b"` + policy quantizations → key added (the `-oss` negative lookahead
  is load-bearing — this is the regression that broke upstream once);
- image endpoint + policy zdr + no exception → `Err` with the image message; with
  `allowImageWithoutZdr:true` → `Ok`, body otherwise unchanged;
- a non-openrouter provider never gets `provider` injected (assert through the executor, not just
  the unit function).

## Done when

- [ ] Both test files green in CI; `cargo test --lib` still green.
- [ ] No new crate; no `unsafe`; no change to non-openrouter request bodies (asserted).
- [ ] `catchup/ledger/translators.seed.md` gains the two rows with `upstream_ref` + status.

---

## Order of work, commits, and reporting

1. `tests/` + module tests for D1, run them against the stub (they fail) — commit A
   `test(combo): pin the per-target schedule contract`.
2. D1 implementation + wiring — commit B `feat(combo): per-target schedule windows`.
3. D2 tests — commit C; D2 implementation — commit D `feat(upstream): OpenRouter routing policy`.
4. Update `catchup/ledger/translators.seed.md` in commit D.

Verification is CI, not local: `cargo build`/`cargo test`/`clippy` are **not** run in this
worktree (project rule). Locally allowed: `git diff --check`, `grep`, `rustfmt --check <file>`
on the two new files only, and reading the diff. Do not run `cargo fmt`.

Report back with: files touched, `git log --oneline -4`, the exact test names added, and a
one-line answer for each "Done when" box. If an upstream rule could not be reproduced without a
new crate, say which rule and what you did instead — do not silently drop it.

## Next wave, with refs (not this tick)

- **`decision` strategy** — `open-sse/services/autoCombo/decisionStrategy.ts` (159 L) +
  `open-sse/services/decision/comboModelDecider.ts` (180 L), flagged
  `COMBO_DECISION_ROUTER_ENABLED` (default off): a decider picks the model, the `rules` fallback
  picks the connection; every failure path returns the fallback decision. This is the biggest
  routing capability in the release and needs a provider call, so it gets its own wave.
- **Candidate budget** — `candidateBudget.ts` (54 L): blocked on a USD price table, see above.
- **Resilience cluster** — `reasoningHoldback.ts`, `reasoningHoldbackAttempt.ts`,
  `streamCheckpointAttempt.ts`, `streamCheckpointFrames.ts`, `streamCheckpointRecovery.ts`,
  `reasoningCheckpoint.ts` (flags `COMBO_REASONING_HOLDBACK_ENABLED`,
  `COMBO_STREAM_CHECKPOINT_ENABLED`). Touches `src/translate/stream.rs` heavily; separate wave.
- **`jevInstructions`** — 5 L, a `max 4000` trimmed string; fold into whichever combo-config wave
  lands next.
- **`deprecationPeek.ts`** (502 L) + `runtimeUnitOutcomes.ts` (195 L) — needs the model catalog's
  deprecation metadata, which the fork does not carry; re-measure before scheduling.

---

## Dispatch precondition — tick 66 (2026-12-10), checked against `ede6e44`

**Status: the collision cleared mid-tick — the sibling work landed as `ede6e44`** ("per-target
weight, label, hidden and quota-only steps plus reserved names", `+402/−10`: `combo.rs` +132,
`combos_admin.rs` +152, `chat_core.rs` +24, `dashboard.rs` +7, `models.rs` +1,
`tests/router_algo_probe.rs` +6). The wave is dispatchable again, but only from a branch cut at
`ede6e44`, and every line number in this brief moved with that commit.

Anchors at `ede6e44` — re-grep before editing, they will drift again:

- `provider_cost` `combo.rs:222` (was 213)
- `candidates_for_combo` `:374` (was 365)
- hidden exclusion `cands.retain(|c| !state.model_is_hidden(..))` `:466` (was 455)
- per-target metadata lookup `targets.iter().find(|t| t.target == spec_name)` `:571`
- `combo_skips_hidden_fallback_models` `:1586` (was 1523)
- `clamp_output_tokens` body `chat_core.rs:1788`, dispatch call `:2882` (this brief's `:2851` is
  the `ceiling` array immediately above it)

**`candidate.hidden` is read in exactly one place, and it is not dispatch.** `grep -rn
'candidate.hidden' src/` finds three sites: the two writes in `expand_specs` (`combo.rs:591`,
`:625`, plus the literal at `:646`) and one read — `visible_combo_candidates` (`models.rs:22`, added
in `ede6e44`) filters hidden members out of the `/models` listing, reached from `models.rs:173` and
`:271`. Dispatch never looks at the field: `resolve_candidates_with` (`combo.rs:852`, entered from
`chat_core.rs:674`) still prunes only via `state.model_is_hidden(..)` at `:466`. Do not report
hidden-member pruning as done, and do not wire it in this wave.

**Where the schedule filter belongs now.** `expand_specs` resolves per-target metadata once at
`:571` and stamps `hidden`/`quota_only`/`label` onto the candidate. Put the schedule accept/reject
in that same block (keyed on `t.schedule`) instead of scanning `targets` a second time inside
`candidates_for_combo`; a post-filter there would also have to run before the `:466` retain to keep
the "hidden means never dispatched" invariant. Add the `schedule` field to `ComboTarget` in the
same commit as the filter, so no `ComboTarget { .. }` literal in the test tree is edited twice.

**Read `combos_admin.rs` before adding the 400 rule.** It gained `is_reserved_combo_name` (`:50`)
and 152 lines of upsert validation in `ede6e44`; the bad-schedule rejection must sit alongside that
validation, not in a second pass that re-parses the same body.
