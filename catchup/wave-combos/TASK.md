# TASK: combos pagination + sort select — a standalone spec for a worker

Owner: catchup/main (fork of liuasheng/omniroute-rust). Worktree: `/fork`. TS upstream:
`/upstream` (read-only, `cheaper-inference/omniroute`). This TASK is a **worker
brief**, not a merge request. The owner reviews and commits.

**Scope:** `src/server/dashboard_assets/app.js` only. Frontend-only. No Rust, no
`Cargo.toml`, no `Cargo.lock`, no `.github/`, no `build.rs`, no new crates, no
`unsafe`. Network only to the existing dashboard's own API surface. Do not modify
other pages, the settings page, or the locales beyond the one key-insertion rule
below.

---

## 1. Why this exists

Upstream 3.8.54 ships a **paginated combo list** and a **Sort by** control with
four methods. The fork's single `PAGES.combos` renders every combo in one list
with a `Manual` sort that is a no-op. Users with many combos get an
untenantable scroll.

Reference: upstream `dashboard/combos` at `v3.8.54-hotfix.1`
(`/upstream`), files `ComboListControls` / `ComboSortSelect` /
`comboPagination` (see §2). The fork's page is `PAGES.combos` in
`src/server/dashboard_assets/app.js`.

### What the fork already has (do not rebuild)

- The page is `PAGES.combos` (`:1974`), `draw()` at `:2268`, events at `:2791`.
- `const filter = 'all'; let sortMethod = 'manual';` at `:2108-2109`.
- `DETERMINISTIC = ['priority','failover','round-robin','fill-first','weighted']`;
  `isIntelligent = s => s==='auto' || s==='lkgp'`.
- `STRATEGY_FALLBACK` has 14 entries ending `'context-relay','p2c'`.
- `sort` comparator exists and orders by `name` or by `providers[0]`, else
  returns `0`. There is **no pagination block and no drag-reorder** anywhere in
  the file.
- `cb-auto-toggle`, `cb-hide`, `cb-never`, `cb-guide-show` exist (`:2796-2811`) and
  must not be disturbed.
- `filter` buttons already exist and set `filter = b.dataset.c` (`:2776-2781`).

## 2. Upstream reference (cite, don't copy blindly)

Read, in `/upstream`, the v3.8.54-hotfix.1 tree:

- `dashboard/combos/...` — `ComboListControls`, `ComboSortSelect`, `comboPagination`.
- The i18n strings for pagination and sort.

`upstream_ref`: `cheaper-inference/omniroute@v3.8.54-hotfix.1` (68013fa76eb4cc610b635fbc5cbc8d13b4c50b4a).

**MUST reconcile before writing code:** the fork has **no** `ComboStepTestButton`
/`/api/free-provider-rankings`-style scoring endpoint and **no** `providerRank`
or `CANONICAL_PROVIDER_ORDER`. Confirm that on `/upstream` too; if the Score
method depends on a route the fork lacks, see §4 — do not invent an endpoint.

## 3. Behaviour to implement

### 3.1 Pagination

- Page size **24** combos per page (make it a named const `COMBOS_PER_PAGE = 24`
  at module scope so it is greppable and overridable).
- Add a pager control with ids: `cb-prev`, `cb-page-num`, `cb-page-next`, plus an
  aria-label container. These ids are chosen deliberately: **`cb-next` is
  already the builder wizard's Continue button** (`:2529`) and must not be
  reused.
- Reset `page = 1` whenever `filter` changes or `sortMethod` changes.
- Clamp `page` when the combo set shrinks below it (after reload/refetch).
- The pager must render inside the **list container**, after the rows, and must
  not render on the empty states. `draw()` has two early returns (~`:2258-2285`,
  empty combos and filter-empty) that return before rows render — put the pager
  outside that early-return path, or it will silently disappear. Verify by reading
  the current `draw()` and confirming where the pager markup is inserted.
- Preserve scroll to top when the page changes.

### 3.2 Sort select

- A `<select>` with ids `cb-sort-label` (aria/label) and `cb-sort`, options:
  `manual`, `provider`, `score`, `name`.
- `sortMethod` changes on `change`. `manual` means **stable source order**
  (no reorder — the fork has no drag-reorder; do not add one in this wave).
- Add an explicit **original-index tiebreak** to the comparator. V8's sort is
  stable so today's behaviour is equivalent, but the port should not rely on it:
  capture `idx` per row before sorting and use `(a.idx - b.idx)` as the final
  tiebreak. This matches `comboSort.ts` upstream (`:44-57` and `:73-84`).
- Existing comparator (`:2249-2253`) returns `0` for `manual`/`score`. Keep that
  semantic for the non-scoring methods; add the tiebreak only if the comparator
  is restructured.
- If a `Score` option is added, it must degrade to `manual` ordering when no
  score is available — never throw and never reorder the list to an arbitrary
  order.

### 3.3 i18n (the one allowed locale edit)

`src/server/dashboard_assets/locales/en.json` already has:

- `combo.sort.label` = "Sort by"
- `combo.sort.method.manual/provider/score/name`
- `combo.sort.scoreHint` = "Score ranking applies to free providers only; others stay in place."
- `common.previousPage` = "Previous page", `common.nextPage` = "Next page"

Missing: a **summary** string (e.g. "Showing 1–24 of 97"), a **page** label, and a
results label. Add **at most three** keys, all under `combos.`:

- `combos.pageSummary` (use `{start}`/`{end}`/`{total}` placeholders)
- `combos.pageLabel`
- `combos.pageSizeLabel`

Use `cw = (k, fb) => T('common.' + k) || fb` fallbacks in the template so a
missing key renders the English literal rather than a raw key. **Do not** reuse
`combos.sort.method` entries for the pager, and do not add a `combos.sort.*`
collision — `sort.method.manual` etc. already mean the select values.

The locales file is consumed by the dashboard server at build (`include_str!`),
so a locale change is a frontend-only deploy but **does** need the built assets.
`node --check` the JS before pushing; there is no separate dashboard build step.

## 4. The `score` problem — resolve this first, in writing, before code

`combo.sort.method.score` exists in the fork's en.json (added earlier) but is
**not reachable**: there is no `providerRank`, no `CANONICAL_PROVIDER_ORDER`, and
no `/api/free-provider-rankings` route in `src/`. The only ranking-ish data
available is:

1. `/v1/combo-health` (`src/server/dashboard.rs:376`) — returns `combo`, `strategy`,
   `members`, `models`, `resolved`, `requests`, `errors`, `success_rate`,
   `avg_latency_ms`, `by_model[]`, and per-model circuit state (`banned`,
   `cooldown`, `saturated`, `provider_down`, `unknown_provider`).
2. `/v1/free-tiers` (`src/server/dashboard.rs:968`) — tiers + models, **no scores**.

**Decision required from the owner (do not guess):**

- **(a)** Omit the `score` option entirely in this wave and ship pagination +
  provider/name sort only. Simplest, fully verifiable.
- **(b)** Ship the `score` option but map it to a *derived* key, e.g. descending
  `avg_latency_ms` from `/v1/combo-health` where available, falling back to
  source order. Must be labelled honestly in the UI (not "Score").
- **(c)** Ship the option and return `manual` ordering with a tooltip from
  `combo.sort.scoreHint`.

Recommended: **(a)** for this wave. `score` is a separate spec phase and its
data source is an owner/product decision, not a worker decision.

## 5. Acceptance criteria (must all pass)

1. `node --check src/server/dashboard_assets/app.js` exits 0.
2. Static review: no new ids collide with existing ones (`grep -o "id=\"[^\"]*\"" | sort -u` before/after — the pager ids must be new).
3. `filter = 'all'`, 97 combos → 5 pages; page 1 shows 24 rows; page 5 shows 1.
4. Changing `filter` resets to page 1 (does not silently sit on page 4 with a short list).
5. Sort by `provider` reorders the 24 visible rows and keeps the full set intact
   (total count unchanged).
6. Sort by `name` is case-insensitive-stable; `manual` preserves source order
   exactly (compare the first three row labels before/after a full reload).
7. Empty combos → no pager, no summary, page stays hidden (not "0 of 0" with
   buttons that do nothing).
8. Filter with exactly one match → single row, pager shows page 1 of 1 and
   `cb-page-next` is disabled (or hidden).
9. No console errors; no change to any other page's behaviour (spot-check
   settings, providers, quota still boot).
10. Diff review: the only non-`app.js` file changed is `locales/en.json`, and
    only keys were added (no key removed or renamed).

## 6. What to hand back

- `catchup/queue/combos-pagination/patch.diff` (unified, `git diff` against
  `catchup/main`).
- `catchup/queue/combos-pagination/tests_addition.js` — a `node`-runnable static
  harness that parses `app.js`, extracts the pager/sort ids and the
  `sortMethod` branches, and asserts the ids exist, `cb-next` is still assigned
  to the wizard (`grep 'id="cb-next"'` still shows `:2529` context), and that no
  second `id="cb-next"` exists. This is a static check, not a browser run.
- `catchup/queue/combos-pagination/REPORT.md` — what shipped, the score decision
  taken (must be one of §4a/b/c), line ranges before/after, and any i18n keys
  added with their exact JSON.
- Do **not** commit. Do **not** push. Do not touch `src/`.

## 7. Constraints carried forward

- No credentials in any file. No host paths in the public repo
  (`/fork`, `/upstream` are worker-visible and fine in TASK.md).
- Keep the free lane's secrets out of artifacts.
- If `node --check` fails, stop and report — do not "fix" by loosening the check.