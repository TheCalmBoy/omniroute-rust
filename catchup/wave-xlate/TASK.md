# TASK: translator gaps (Phase 4) — 4 of 5 closed and WIRED; Gap 4 re-scoped

Repo: `omniroute-rust`, branch `catchup/main`. Upstream pin: EDGE
`e5853e435d2c3f613ef20f7d983e14bf0c318ac8` (`catchup/UPSTREAM_PIN.json`, frozen).
This is the worker spec — do NOT implement in this tick.

## Status at 2026-12-10T21:25Z (line anchors re-measured at `d23be5c`)

> Call-site anchors below were re-measured again at `84c7682` (2026-12-11), because the schedule and
> board commits shifted `chat_core.rs` by ~82 lines, and every gap status was re-verified by grep at
> that SHA: `normalize_request_for_wire_in_place` has exactly one non-test call site (`:3008`),
> `compression::apply` has exactly two (`:690` pre-translation, `:2942` post), `deepseek-web` has
> zero hits under `src/`, and the media / maxTokens / audio symbols are all present. The four
> upstream files this brief cites are byte-identical between `TAG_v3.8.55` (`07315b1`) and EDGE
> (`e5853e43`), so either ref resolves the citations.
>
> Line numbers below were re-derived at `d23be5c` after the combos schedule commit shifted
> `chat_core.rs` by ~13 lines. Symbol names are authoritative — re-grep before editing; do not
> trust a number this file carries if the tree has moved again.

Four of the five original gaps are closed and in production paths. Three shipped: media parts (`956f14a`), maxTokens (`36cc20b`), audio (`73e0d7a`, superseded). The fifth — schema (`76614f1`) — landed its 7 functions and 32 tests, and **is now wired** (`3097047` + `6d10509` + tick 61): `chat_core.rs:3008` calls `normalize_request_for_wire_in_place`, and the `tool_use`/`tool_result` id pair goes through `claude_wire_tool_id` at `openai_claude.rs:535`/`:565` with the streamed id at `stream.rs:142`. The remaining real work is **Gap 4**, which this brief previously mis-scoped as "blocked upstream" — see §3.

| # | Gap | Status | Evidence |
|---|---|---|---|
| 1 | media parts | **SHIPPED** | `956f14a`; `src/translate/helpers.rs:196-387` (media_data / gemini_media_to_open_ai, 688-line file) |
| 2 | maxTokens | **SHIPPED** | `helpers.rs:29-191` (`provider_max_tokens`, `adjust_max_tokens`, `fit_thinking_to_max_tokens`), 19 inline `#[test]`s at `:441`+ |
| 2 | schema | **SHIPPED + WIRED** | `76614f1` (7 fns, `src/translate/schema_guard.rs` — 17 `pub fn`, 32 tests in `schema_guard_tests.rs` 684 L), wired by `3097047`/`6d10509`/tick 61: call site `chat_core.rs:3008`, ids `openai_claude.rs:363`/`:535`/`:565` via `claude_wire_tool_id` (`:11`), stream `stream.rs:142`. |
| 3 | deepseek web | **BLOCKED** | catalog entry only (`providers.json:1371`, `web-cookie`, `risk: true`); no Rust executor or translator lane (`grep -rn '"deepseek-web"' src/ --include=*.rs` → 0) |
| 4 | post-tx compression | **LANDED** `1e49c2b` | Landed while this brief sat in review; §3 is kept as the record and has nothing left to dispatch. The fork carries a compression engine but **not** OmniGlyph: `src/compression/` (6,676 L) implements `off/lite/standard/aggressive/ultra/rtk/lrc`, and `mod.rs:3-5` marks *"stacked pipelines and omniglyph"* out of scope. `apply()` is `mod.rs:460`, called pre-translation at `chat_core.rs:690`. What *was* missing is the **post-translation call site** (now in `try_candidate`, `1e49c2b`) and the savings accumulation, not an engine. |
| 5 | audio | **SUPERSEDED** | `73e0d7a`; `src/server/chat.rs:456-471` rewrites the multipart `model` field to the native id inside `passthrough_raw` (the shared body — `raw_passthrough_handler!` at `:475` only generates thin handlers that call it; `:488` registers `audio/translations`) |

Do not re-open a shipped gap. `wave-xlate/TASK.md` has no size cap. **No dispatchable gap remains**:
Gap 4 landed at `1e49c2b` with its integration half at tick 72, so §1 and §3 are kept as the record of
how each landed. Do not hand this brief to a worker for Gap 4 — it would add a second call site.

Note: the 7 fixtures go in `src/translate/schema_guard_tests.rs`, which exists (684 L, registered as `mod schema_guard_tests;` at `mod.rs:17`) — the worker appends to it, it does not create it.

---

## Hard rules (apply to every gap)

- NO new crates in `Cargo.toml`. NO `unsafe`. NO `build.rs`. NO `.github/` edits.
- NO dependency bumps. Keep `Cargo.toml` untouched.
- `serde_json` is the only JSON library; `fancy-regex` is available.
- Upstream reads: `~/work/upstream/open-sse/translator/**` at EDGE `e5853e43` (read-only).
- Reference shard: `catchup/shards2/xlate-codex/out/shard.json` (94 entries).
- Schema gap (this task) extends the **existing** `schema_guard` module — it is already
  registered in `src/translate/mod.rs`; it adds no new module. The compression gap (§3) touches
  **no file under `src/translate/`** — the engine lives in `src/compression/` and the call site in
  `src/core/chat_core.rs`. Any new test module belongs beside the engine
  (`src/compression/mod.rs` `#[cfg(test)]` or a new `*_tests.rs` registered in
  `src/compression/mod.rs`), not in `src/translate/mod.rs`.
- **Tests go in separate `*_tests.rs` files, not inline.** `#[cfg(test)] mod x;` must be
  registered in `mod.rs`. For this task the target file is the existing
  `src/translate/schema_guard_tests.rs` (already registered at `mod.rs:16`) — append, do
  not duplicate the mod.
- `pub(crate)` if only `chat_core` consumes it; `pub` otherwise.
- **Do NOT run cargo/clippy locally.**
- **Do NOT gate on `cargo clippy --all-targets -- -D warnings`** (pre-existing warnings exist).

---

## §1 Gap 2 — schema coercion (LANDED + WIRED — record only, do not redo)

Upstream: `open-sse/translator/helpers/schemaCoercion.ts` @ `e5853e43` — **820 lines, 18 `export` items**.
Fork's `src/translate/schema_guard.rs` (1,140 lines) mirrors 8 of them.

### Provider contract

| Behaviour | Contract source | The rejection it prevents |
|---|---|---|
| drop `pattern` with lookaround `(?=`, `(?!`, `(?<=`, `(?<!` | `schemaCoercion.ts:32-38`, fix 9router#1556 | OpenAI/Codex Responses API: `"Invalid JSON schema: regex lookaround is not supported."` |
| drop `pattern` with `\\p{…}` / `\\P{…}` | `schemaCoercion.ts:40-45`, fix 9router#3922 | Codex backend: `"'\\p{Cc}' is not a 'regex.'"` |
| numeric-string → number (`minimum: "5"`) | `:626-633`, comment: "Anthropic rejects the string form" | Anthropic 400 on a valid-to-everyone-else schema |
| nullable-union sentinel on optional enum / plain string | `:388-403` (#7023), `:426-448`; response-side counterpart `src/translate/responses.rs:85-116` (`hasOmissionSentinel`, `isDroppableNullEntry`) | Responses strict mode forces every optional property into `required`. |
| `stripInvalidSchemaConstructs` placeholder repair (`"[MaxDepth]"` → `{}`), indexed-object→array | `:601-611`, `:612-614`, `:616-705` | `SCHEMA_PLACEHOLDER_PATTERN` `^\[(?:MaxDepth\|Truncated\|Circular\|Object\|Array)\]$` is a lossy marker. |
| id sanitisation | `:522-526`; consumers `src/translate/openai_claude.rs:765/772`, `src/translate/openai_claude.rs:781/806` | Anthropic `tool_use.id` accepts `[a-zA-Z0-9_-]` only |
| empty `reasoning_content` for tool calls | `:528-549` + `src/translate/reasoningCache.ts:88-126` | DeepSeek/Kimi reject replayed tool-call turns with no reasoning field. |

**Status of this section:** everything below was written when the 7 functions were absent. They
now exist (see §1.1) and their unit tests pass; what is missing is the call site. Read §1.1
first — it is the only remaining work in this file.

**Scope gate + order (load-bearing):** `open-sse/translator/index.ts:824-843` fixes the
sequence: string-sentinels run **before** `coerceToolSchemas`, enum-sentinels **after**
`sanitizeToolDescriptions`, and both only when `targetFormat === OPENAI_RESPONSES`; the
empty-reasoning injection runs only when `targetFormat === OPENAI` **and**
`!requiresExplicitReasoningReplay`. The fork invokes the wire-aware
`normalize_request_for_wire_in_place` at `src/core/chat_core.rs:3008` (the bare pass it replaced
took no format argument and fused coerce+sanitize), so the format flags the upstream order needs
now reach it. `requiresReasoningReplay` is defined in
`open-sse/services/reasoningCache.ts` (`REASONING_REPLAY_PROVIDERS` +
`REASONING_REPLAY_MODEL_PATTERNS`); the fork ported it as `REASONING_REPLAY_PROVIDERS` at
`schema_guard.rs:978`.

### The 7 functions — LANDED in `76614f1` (do not rewrite)

All seven exist once each in `src/translate/schema_guard.rs`; the 7 fixtures above exist in
`schema_guard_tests.rs` (684 L, 32 `#[test]`s). `schema_guard.rs` is now 1,140 L.

1. `inject_optional_enum_omission_sentinel` — `:804`. 2. `..._enum_omission_for_tools` — `:834`.
3. `inject_optional_string_omission_sentinel` — `:871`. 4. `..._string_omission_for_tools` — `:904`.
5. `sanitize_tool_descriptions` — `:945`. 6. `sanitize_tool_id` — `:956`.
7. `inject_empty_reasoning_content_for_tool_calls` — `:1059`.
Format-aware entry point: `normalize_request_for_wire_in_place` — `:1107`
(`body, responses_wire, openai_wire, provider, model`).

### §1.1 WIRED (3097047 + 6d10509 + tick 61) — all five call sites landed

`3097047`, `6d10509` and the tick-61 streaming fix closed this section. What shipped differs
from the plan in one load-bearing way, recorded here so a later pass does not "restore" the bug:

- `chat_core.rs:3008` calls `normalize_request_for_wire_in_place(&mut upstream_body,
  wire_format == ProvFormat::OpenAIResponses, wire_format == ProvFormat::OpenAI,
  &cand.provider, &cand.model)`, exactly as item 1 specified.
- `openai_claude.rs:363` (response) sanitises `tool_use.id` with `sanitize_tool_id`, which mints
  `tool_<uuid>` for an absent id — upstream does the same (`responseTranslator.ts:938-944`).
- **The pair, not just the two ids:** `openai_claude.rs:535` (`tool_result.tool_use_id`) and
  `:565` (`tool_use.id`, request path) both go through one helper, `claude_wire_tool_id` (defined
  `:11`). Upstream rewrites *both* sides (`claudeHelper.ts:762-775`); sanitising only the tool_use
  side makes `call.abc:123` become `call_abc_123` while its result keeps the raw id, and Anthropic
  rejects the history with `unexpected tool_use_id`. The helper also passes an absent/empty id
  through unchanged — minting one there would name a call that never happened.
- **The fifth site was the streaming path** — `stream.rs:142` (`content_block_start` for a streamed
  `tool_use`) still emitted the raw chunk id, or the constant `toolu_0` when the id was absent, which
  also made two id-less calls in one turn collide on one id. It now goes through `sanitize_tool_id`,
  matching upstream `createToolCallEntry` (`response/openai-to-claude.ts:217-219`).
- Tests: `replay_keeps_one_sanitised_id_for_the_call_and_its_result`,
  `response_tool_use_ids_are_anthropic_safe_even_when_absent`,
  `streamed_tool_ids_are_anthropic_safe_and_never_collide`.

Known residual (not a regression, same as upstream's simpler path): a streamed call whose id only
arrives in a *later* chunk keeps the minted id for that block — upstream's `adoptToolCallIdentity`
(`:236-246`) replaces it before the block start. The fork emits the block on first sight of the
index, so adoption would need block-start deferral; separate task.

Original plan, kept for the record:

1. `src/core/chat_core.rs:2883` — replace the 1-arg call with:
   `crate::translate::schema_guard::normalize_request_for_wire_in_place(&mut upstream_body, wire_format == ProvFormat::OpenAIResponses, wire_format == ProvFormat::OpenAI, &cand.provider, &cand.model);`
   All five inputs are already in scope in `try_candidate` (`wire_format` at `:2782`, `cand` throughout). Keep the shell-style inference: `normalize_request_tool_schemas_in_place` stays as the inner primitive; the new fn calls it.
2. `src/translate/openai_claude.rs:346` (OpenAI→Claude response) — `tc.get("id")` currently emits raw;
   wrap with `schema_guard::sanitize_tool_id(tc.get("id").and_then(|v| v.as_str()))`.
3. `src/translate/openai_claude.rs:544` (request-side tool_use blocks) — same wrap.
4. Leave `:181`/`:653` (`call_0`) alone: those are OpenAI-wire ids, upstream does not sanitise them.

Verify with `cargo test --lib` (expect 577+ passing, 32 in `schema_guard_tests`), then confirm by
grep that `normalize_request_for_wire_in_place` has exactly one call site outside `*_tests.rs`.

### Implementation notes (still valid)
- All logic stays in `schema_guard.rs`; no new module beyond `schema_guard_tests`.
- Do not add a second `include_str!` table.

---

## §2 Gap 3 — deepseek web tool binding (BLOCKED)

Upstream: `open-sse/translator/deepseekWebTools.ts`, `deepseekWebToolBinding.ts`.
**Blocker:** No `deepseek-web` provider/executor exists in this fork.
**Prerequisite:** Add `deepseek-web` lane as its own task.

---

## §3 Gap 4 — post-translation compression (LANDED at `1e49c2b`; kept as the record)

**The earlier "BLOCKED — transform absent" note was wrong, and the follow-up "the engine is here" note
was half right.** The fork carries *a* compression engine — `src/compression/` (6,676 L across
`lite.rs`, `caveman.rs`, `aggressive.rs`, `preserve.rs`, `rtk.rs`, `estimate.rs`, `lrc/`), with
`apply(body, config, header) -> Applied` at `mod.rs:460` — but not the OmniGlyph engine upstream gates
this stage on (`mod.rs:3-5` declares omniglyph and stacked pipelines out of scope). It runs **once,
pre-translation**, on the inbound body at `chat_core.rs:690` (`crate::compression::apply(&req.body, …)`),
and its result is echoed through the `x-omniroute-compression` header (`attach_compression_header`,
defined `chat_core.rs:1658`, attached at `:1170` and `:1392`).

What is missing is the **second stage upstream runs**: after `translate_request_body`
(`chat_core.rs:2919`) produces the provider wire body, upstream applies the same engine again to
that translated body (`chatCore.ts:2650` → `applyPostTranslationCompression`,
`upstream_ref: open-sse/handlers/chatCore/postTranslationCompression.ts@07315b1`, **136 L / 5,589 B**
— not the 118 L an earlier draft claimed). The reason is stated in its own header comment: the
translated body is the exact wire shape the provider receives, so a source→target conversion never
embeds Anthropic image blocks into an OpenAI request or vice versa.

### Upstream contract (read at `07315b1`)

- Gate (`chatCore.ts:1893-1906`): `omniglyphSelected` — which is

  ```ts
  mode === "omniglyph" ||
  (mode === "stacked" && (compressionConfig.stackedPipeline ?? [])
      .some(step => typeof step === "string" ? step === "omniglyph" : step.engine === "omniglyph"))
  ```

  — **and** `targetFormat ∈ {CLAUDE, OPENAI, OPENAI_RESPONSES}` **and not**
  (`sourceFormat == CLAUDE && targetFormat == CLAUDE`).

  **Neither half of `omniglyphSelected` has a fork analogue.** `src/compression/mod.rs:3-5` states
  outright that *"the original's stacked pipelines and omniglyph are out of scope; documented in
  PARITY.md"*; `CompressionMode` (`:30`) is `Off | Lite | Standard | Aggressive | Ultra | Rtk | Lrc`
  and `CompressionConfig` (`:75`) has `enabled`, `default_mode`, `auto_trigger_tokens`,
  `auto_trigger_mode` — no `mode` string, no `stackedPipeline` list. So port the **mechanism**, not
  this predicate:

  - gate on the fork's own selector, which is already `pub`:
    `crate::compression::resolve_mode(&runtime_cfg, None, crate::compression::estimate_body_tokens(&upstream_body)).0 != CompressionMode::Off`;
  - keep only the format half of the upstream gate verbatim (`targetFormat ∈ {CLAUDE, OPENAI,
    OPENAI_RESPONSES}` and not `CLAUDE→CLAUDE`), since that is what the translated-body argument is
    about;
  - record the divergence in the commit body: *"upstream gates on `omniglyphSelected`; the fork has
    no omniglyph mode, so the stage gates on its own resolved mode."* Do **not** invent an
    `OmniGlyph` variant — the engine does not exist in this tree, and a variant that never compresses
    is worse than an honestly renamed stage.
- Fail-open, always: the whole stage is wrapped in `try/catch`; any error logs
  `"post-translation OmniGlyph skipped: …"` and leaves the request untouched. A provider-shaped
  transform must never turn a valid translated request into a 500.
- On a compressed result it *accumulates* rather than replaces: `tokensCompressed +=
  max(0, original − compressed)`, and `compressionResponseMeta` is **appended** (`; `-joined) to
  whatever the pre-translation stage already produced.
- Side channels: upstream re-attaches non-enumerable `Map` fields (`_namespaceToolIdentityMap`,
  `_toolNameMap`) around the transform. Rust has no equivalent — the `Value` body carries these as
  ordinary keys or not at all, so this half of the upstream logic has **no** fork analogue and
  must not be invented.

### What the fork must actually build

1. **A call site in `try_candidate`**, immediately after `translate_request_body` returns
   (`chat_core.rs:2868`, the `let mut upstream_body = …` binding) and **before** the
   `clamp_output_tokens(&mut upstream_body, …)` line (`:2895`): run
   `crate::compression::apply(&upstream_body, &runtime_cfg, None)` guarded by the resolved-mode gate
   above, and on `stats.is_some_and(|s| s.compressed_tokens < s.original_tokens)` assign the
   compressed body back into `upstream_body`.
2. **Gate on wire shape, not on the inbound format.** `apply()` keys off `body["messages"]`
   (`mod.rs:476`) and returns the input untouched when that key is absent (`:477`, "responses/
   unknown shapes: engine no-op (documented divergence)"). A Responses *target* is therefore a
   no-op today: this call site cannot break it, but it also cannot claim parity there. Record the
   gap in the commit body — *"Responses-wire post-translation compression: no-op, the engine has no
   `input` path"* — and do not silently extend `apply()` in this task.
3. **Accumulate, do not overwrite.** `tokens_saved` is bound once from the pre-translation
   `Applied` at `chat_core.rs:646` and threaded through five response paths (`:769`, `:1033`,
   `:1110`, `:1317`, and `:3133` via `ctx.tokens_saved`); `compression_header_value` is bound at
   `:645` and attached at `:1122` and `:1341` through `attach_compression_header` (`:1607`).
   A post-translation win must be added to `tokens_saved` and appended (`; `-joined) to
   `compression_header_value`, or the dashboard under-reports savings. Both bindings are
   `let`-immutable — `try_candidate` receives them as parameters, so the accumulation has to
   happen where the response is built (`:1341`), not inside that fn. Read `:1300-1345` before
   deciding where the extra value is threaded; adding a parameter to `try_candidate` is a
   fleet-wide edit (see the `E0063` pitfall) — prefer extending the existing ctx struct
   (`:3709`, `:1863`).
4. **Do not re-run the engine on the same body twice** when the pre-translation stage already
   compressed it. `Applied.source` distinguishes "skipped" from "compressed"; if the inbound body
   was a `messages` shape and `apply()` already returned `stats.is_some()`, running again on the
   *translated* body is legitimate (different body) — but check `Applied` fields rather than
   assuming, and never run twice on the identical `Value`.

### Tests (fixtures first, implementation second)

- A new `src/compression/apply_tests.rs` (registered in `mod.rs` as `#[cfg(test)] mod apply_tests;` —
  the project rule is separate `*_tests.rs` files, never inline `mod tests`): a Claude-wire body
  (translated shape) compresses and keeps `system` untouched; a Responses-wire body is skipped without
  error; a body whose engine output is larger is left byte-identical.
- Integration (`tests/`) — **partly landed at tick 72**: `post_translation_compression_reports_both_stages_in_the_header`
  (`tests/integration.rs:2113`) drives a Claude client at an OpenAI-compatible mock provider with a
  4,800-char `tool_result` and asserts exactly two `lite; source=request-header` segments plus the
  truncated `role:"tool"` payload upstream. That lane is the only one where the *post* stage must be
  the one that wins: the pre pass truncates only `role:"tool"` string content, and the Claude→OpenAI
  translation is what creates that message — so the fixture proves the call site, not an accident of
  the OpenAI→OpenAI lane (where the second pass is idempotent and reports nothing).
- Still open: a forced engine error leaving the body byte-identical and the request succeeding
  (fail-open), and a `tokens_saved` assertion in the request log for the post-stage win.

### Hard rules for this gap

Same as the "Hard rules" section above: no new crates, no `unsafe`, no `build.rs`, no `.github/`
edits, no `Cargo.toml` change. **All of `src/compression/` already exists — this gap adds a call
site and tests, it does not port an engine.** Do not run cargo locally.

---

## Done when

- [x] 7 fixtures exist in `src/translate/schema_guard_tests.rs` (32 tests total) — `76614f1`.
- [x] 7 functions exported from `schema_guard.rs` — `76614f1`.
- [x] `chat_core.rs:3008` calls `normalize_request_for_wire_in_place` with `wire_format` — `3097047`, CI green `48471595252`.
- [x] **Gap 4:** post-translation `compression::apply` call site exists at `chat_core.rs` between
  `translate_request_body` and `clamp_output_tokens`, gated per §3 — `1e49c2b`. One new production
  call site outside `src/compression/` (grep-verified); `git diff --check` clean; rustfmt parses both
  files. No local cargo (project rule) — CI must verify the build and the 5 new tests.
- [x] **Gap 4:** a post-translation win is added to `tokens_saved` and appended to the
  `x-omniroute-compression` header — `1e49c2b`: `PostTx { tokens_saved, header }` on
  `TryResult::Responded`, added to the pre-translation count in the log, `compressed:` OR-ed, header
  `; `-joined by `join_compression_meta`. Covered by unit tests (gate truth table, meta accumulation,
  win accounting); the integration half landed at tick 72 — `tests/integration.rs:2113`
  `post_translation_compression_reports_both_stages_in_the_header` asserts the two-segment header
  through the mock upstream. Fail-open on a forced engine error is still unasserted (see §3 tests).
- [x] `sanitize_tool_id` / `claude_wire_tool_id` called at `openai_claude.rs:363`, `:535`, `:565` — `6d10509`, two pairing tests.
- [x] `stream.rs:142` sanitises the streamed `content_block_start` `tool_use.id` — tick 61, `streamed_tool_ids_are_anthropic_safe_and_never_collide`.
- [x] Local suite on the committed tree: 580 lib (+2), 13 backup_http, 46 integration, 0 failed.
- [x] `Cargo.toml`/`Cargo.lock` untouched; no `unsafe`; no `.github/` edit. CI green is the verification (no local cargo).

## Execution order

1. ~~§1 (Gap 2 schema)~~ — landed (`76614f1` + `3097047` + `6d10509` + tick 61). Record only.
2. ~~§3 (Gap 4 post-translation compression)~~ — landed `1e49c2b`; integration half at tick 72.
   **Nothing dispatchable is left in this brief.** The only residual is the fail-open integration case
   in §3's test list, which needs a source seam to force an engine error — spec it before dispatching.
3. §2 (Gap 3 deepseek) — stays blocked until a `deepseek-web` provider lane exists in Rust. Note the
   catalog *already* lists it (`providers.json:1371`, `auth: "cookie"`, `risk: true`), so the fork
   can show the provider in the dashboard while every request to it has no executor. That is a
   provider-lane task (`src/registry.rs` + `src/upstream/executor.rs` + a cookie auth path), not a
   translator task; do not fold it into this brief.

## Dispatch checklist for the worker (Gap 4) — historical, the work landed at `1e49c2b`

- [ ] Grep the symbol, not the line: `grep -n 'let mut upstream_body = translate_request_body' src/core/chat_core.rs`
- [ ] Confirm `crate::compression::apply` signature at `src/compression/mod.rs:460` still takes
      `(&Value, &CompressionConfig, Option<&str>) -> Applied`
- [ ] Add the call site + gate; thread the accumulated savings to the two response sites
      (`attach_compression_header` callers). No `Cargo.toml`, no `unsafe`, no `.github/`. *(Done: `1e49c2b`.)*
- [ ] `cargo test --lib` and `cargo test --test integration` — **on GitHub Actions**, not locally.
- [ ] Grep the diff: `git diff --check` clean; exactly one new call site of
      `compression::apply` outside `src/compression/`.
