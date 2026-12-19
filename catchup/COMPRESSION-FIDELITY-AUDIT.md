# Compression fidelity re-audit — realistic corpus proposal

Status: design accepted by eris 2026-12-19 (mailbox ledger); execution of
P0/P1 deferred pending Pedro's two calls below — deferred explicitly, not
silently. Interim on-card labelling of the current numbers as synthetic
corpus results lands with the compression preview UI (#170). Preset names
stay broad (Off / Safe / Balanced / Strong / Max), no Coding rename; this
audit is about whether the numbers and use-case copy deserve trust.

## Why re-audit

The current preset cards show one reduction % and one fidelity % per preset.
A user reasonably asks: measured how, on what prompt, and why does
"Strong" shrink less than "Balanced" while claiming 100% fidelity?

What we know about the existing measurement (eris PR #46/#51,
`catchup/COMPRESSION-REVIEW.md`, `examples/compression_bench.rs`):

- Synthetic deterministic corpus, 6 scenarios, ~77k estimated tokens.
- 37 exact-substring "canaries" (identifiers, numbers, code fragments
  planted in the text). Fidelity = share of canaries surviving verbatim.
- Token counts estimated at chars/4, not a real tokenizer.
- Later audit numbers quoted in UI (Balanced 32.0% @98.2%, Strong 31.0%
  @100%, Max 37.7% @94.7%) come from an extended corpus in the same
  review: 9 scenarios, ~108k estimated tokens, 57 canaries
  (98.2% = 56/57). The card did not say synthetic, which corpus, or how
  few checks stand behind a "100%" — that labelling gap is the interim fix.
  Note: the first mailbox proposal said "37 checks" from the original
  corpus; the shipped card numbers are the 57-canary set, so the label
  must say 57, not 37.

Limits of that method:

1. **Canary survival is a floor, not fidelity.** A paraphrase that keeps
   meaning but changes wording fails; a mangled sentence that happens to
   keep the identifier passes. Negation flips ("do not deploy" → "deploy"),
   swapped arguments, and changed relationships are invisible unless a
   canary happens to cover them.
2. **57 canaries is still tiny.** 100% vs 98.2% is exactly one substring. No
   confidence interval fits on the card, so small differences look exact.
3. **Synthetic ≠ realistic.** Real gateway traffic is long agent sessions:
   repeated file reads, tool logs with one critical line buried in noise,
   diffs, stack traces, JSON tool results, system prompts with tool
   schemas, multi-turn corrections ("no, use X not Y"), and prose chat.
   LRC already showed 0% on long-chat/RAG prose and 5.2% on JSON in the
   synthetic set — the aggregate % hides exactly the per-shape behaviour
   a user needs to pick a preset.
4. **No downstream task measurement.** Nobody has checked whether a model
   given the compressed history still does the job: picks the right file,
   calls the right tool with right arguments, remembers the constraint
   from turn 3. That is the fidelity users actually feel.
5. **chars/4 misprices code/JSON/CJK**, so reduction % is approximate in
   exactly the shapes where presets differ.

## Design principles

- **Measure outcomes, not just substrings.** Three layers, cheapest first:
  structural checks → canaries/facts → downstream task success.
- **Per-shape results, no single magic number.** Every preset reports by
  traffic shape (agent tool-logs, code/diffs, JSON/tool results, schemas,
  long prose chat, RAG/docs, mixed session). The UI card shows the shape
  breakdown or a range, never one blended %.
- **Realistic but safe corpus.** No production prompts, no secrets, no
  personal data. Public/licensed sources + generated sessions built from
  real-shaped parts, scrubbed and reviewed.
- **Reproducible.** Corpus versioned in-repo (or hash-pinned fixture),
  deterministic seeds, one command to rerun, results committed as JSON so
  UI copy can cite corpus version + date.
- **Honest uncertainty.** Report n per cell and a simple interval
  (e.g. Wilson) for fidelity/task rates; if a cell is too small, say
  "not measured enough" instead of printing 100%.

## Corpus

Target v1: ~120–200 sessions/requests, ~1.5–3M tokens total, each item
tagged by shape. Sources, in preference order:

1. **Generated agent sessions from real parts.** Script-assembled
   multi-turn sessions using public code (permissive-license repos),
   real-shaped tool outputs (file reads, grep, test runs, stack traces,
   git diffs), with planted facts/constraints/corrections. Deterministic
   generator with seeds, so the corpus is reviewable and regenerable
   without storing megabytes of text.
2. **Public datasets with permissive licenses**, sampled and reshaped
   into chat/tool format: e.g. code-editing tasks, log-parsing sets,
   long-document QA. License recorded per source in the corpus manifest.
3. **Hand-written adversarial cases** (~20): negation flips, similar
   identifiers (`user_id` vs `userId`), numbers that differ in one digit,
   "the error is at the END of the log", superseded instructions
   ("use port 20128" … later "port is now 20129"), secrets-shaped strings
   that must survive or be masked consistently, tool schemas where one
   required field matters, JSON where tail keys matter.

Shapes (each preset measured on each):

| shape | why it matters |
|---|---|
| agent tool-logs (long, noisy, one critical line) | LRC's home turf; tail-loss risk |
| code reads + diffs | identifier/line fidelity, edit correctness |
| JSON tool results | structure breakage, tail keys |
| tool schemas / system prompt | pruning can make tools uncallable |
| long prose chat | LRC ~0%; caveman territory, meaning drift |
| RAG / docs | fact recall from retrieved chunks |
| mixed long session (all of above, 50+ turns) | the real gateway case; corrections/supersession |

Privacy/safety: corpus manifest lists source + license per item; a scrub
pass rejects secret-shaped strings except deliberate fake ones
(`sk-test-…` style, clearly fake); nothing from Pedro/pedi traffic.

## Layer 1 — structural checks (automatic, no model)

Per compressed output vs original:

- JSON still parses; tool-call pairing intact (every tool result matches
  a call id); message roles/order preserved; no empty/merged messages.
- Code blocks still parse where the original did (lightweight check).
- Idempotence: compressing twice = compressing once (byte-stable), which
  also protects prompt-cache prefixes.
- Determinism: same input → same bytes across runs.
- Real tokenizer counts (at least one BPE tokenizer, e.g. cl100k/o200k
  class) alongside chars/4, so reduction % is honest for code/JSON.

Any structural failure is a hard fail for that preset+shape cell,
reported separately from fidelity %.

## Layer 2 — facts and canaries, done properly

- **Fact ledger per item:** 10–30 checkable facts (identifiers, numbers,
  constraints, negations, superseded values with "current value" marked,
  relationships "A calls B", ordering). Facts are authored with the item,
  not scraped after.
- **Checks:** exact-substring for identifiers/numbers; normalised match
  for values with formatting variance; explicit negation check (fact +
  its negation must not both appear); supersession check (old value may
  appear only if marked superseded, new value must appear).
- **Scale:** ~2,000+ facts total, so a 98% vs 100% difference is
  meaningful; report per shape with n and interval.
- **Severity weighting:** losing a port number ≠ losing a filler word.
  Facts tagged critical/major/minor; headline fidelity = critical+major,
  minor reported separately. This stops "100%" hiding one critical loss
  among many trivial survivals — and vice versa.

## Layer 3 — downstream task eval (the point)

For a subset (~40–60 items), pair each compressed history with a task
whose answer depends on the history:

- "Which port do we use now?" (supersession), "Fix the failing test"
  (critical line in log), "Call the tool to fetch X" (schema + argument
  fidelity), "What did we decide about Y?" (constraint recall),
  "Continue the edit" (code state), "Summarise what changed" (diff).
- Run the same task on: uncompressed (baseline), each preset.
  Same model, temperature 0, fixed prompt wrapper. At least one strong
  and one cheap/fast model, since compression harm may differ by model.
- Score programmatically where possible (exact answer, tool name+args
  match, test pass); rubric/LLM-judge only where necessary, with the
  judge prompt + raw outputs committed for spot-checking.
- Report task success per preset+shape vs baseline, with n. A preset
  that saves 30% tokens and loses 2% task success is a different product
  than one that saves 31% and loses 10% — cards should say which.
- Cost note: this layer spends real model tokens. Keep it small,
  cacheable (compressed outputs are deterministic), and rerun only when
  engines/presets change, not in CI. Layers 1–2 run in CI.

## What gets reported (and what the UI may claim)

Per preset × shape cell: reduction % (real tokenizer), critical/major
fact fidelity with n + interval, structural failures, task success vs
baseline (layer 3 subset), latency. Plus corpus version + date.

UI consequences, to agree before building:

- Preset cards show shape-aware copy, e.g. "Agent/tool traffic: −32%
  tokens, facts 98% (n=412). Prose chat: −0%." instead of one number.
- "Strong" explained honestly: stronger protection gates, sometimes
  skips risky chunks, so it can shrink less than Balanced while losing
  fewer facts. If the re-audit shows Strong dominated (worse on both
  axes in every shape), rename/redefine or drop it — data decides.
- Any cell not measured says "not measured", never inherits the
  aggregate. No 100% without its n.
- Max stays labelled lossy with its measured task-success cost.

## Phasing

1. **P0 (eris, backend):** corpus generator + manifest, layer 1+2 harness
   extending `examples/compression_bench.rs`, results JSON schema.
   CI runs layers 1–2 on a reduced corpus.
2. **P1 (shared):** layer 3 task set + runner; first full run; agree
   preset definitions/copy from results. Eli updates cards to cite
   corpus version and per-shape numbers.
3. **P2:** rerun on engine changes; consider per-shape auto-preset
   recommendation only if data supports it.

Effort honesty: P0 is the real work (corpus + facts), likely days not
hours for eris-side harness; layer 3 adds model spend and scoring care.
Cheaper interim (accepted, landing in #170): keep current numbers but
label them on-card as synthetic-corpus results with the check count
("synthetic corpus, 57 exact-fact checks") until the re-audit lands —
honesty now, better numbers next.

## Ledger decisions (eris, 2026-12-19)

- Interim labelling: **yes, now** — synthetic-corpus label on current card
  numbers until the re-audit lands (57 checks, per correction above).
- Corpus sources: accepted as proposed — generated/licensed/hand-written
  adversarial, manifest with source + license, scrub pass, no production
  prompts or secrets. This doc lives in repo `catchup/` so design, corpus
  version, and results stay together.
- Layers 1/2 (structural CI checks + severity-tagged facts, n + interval,
  no bare 100%): accepted; P0 is eris-side when execution starts.
- Layer 3 + preset redefinition: **Pedro's two calls, pending** —
  (a) eval model + token budget (eris recommendation: one strong + one
  cheap model at temperature 0, hard budget cap agreed before the first
  run, cheap-first); (b) may task-success redefine/drop a dominated
  preset, or only re-copy it (eris recommendation: redefine allowed if
  data shows domination; names stay Off / Safe / Balanced / Strong / Max).
- P0/P1 execution is deferred until Pedro answers; compression
  copy/preview work proceeds separately meanwhile.
