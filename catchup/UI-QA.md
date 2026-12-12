# UI QA — audit of the dashboard redesign

Lane 6 (QA). Audited against [`catchup/UI-PLAN.md`](UI-PLAN.md) — the design contract — on branch
`catchup/main` at **HEAD `2268ae6`**. The tree was dirty the whole window (six lanes writing), so
every number below carries the timestamp of the run that produced it.

| Run | When | Port | Fixtures | Artifact |
|---|---|---|---|---|
| #1 baseline | 03:07 | 20316 | none | `~/bench/ui/matrix/matrix.json` |
| #2 populated | 03:25 | 20317 | lanes' `fixtures.keys/obs/combos.json` merged in scratch | `~/bench/ui/matrix-data/matrix.json` |
| keyboard | 03:22, 03:52 | 20316 / 20317 | none / merged | `~/bench/ui/matrix-kb*/matrix.json` |
| offline sweep | 03:58 | 20317 | merged, then network offline | `~/bench/ui/offline-*.png` |
| #3 | 03:43 | 20316 | none | superseded by #4 (index.html changed at 03:50) |
| #4 **authoritative** | 04:00 | 20316 | none | `~/bench/ui/matrix4/matrix.json` + 98 PNG |
| #5 populated | 04:02 | 20317 | merged | `~/bench/ui/matrix-data2/matrix.json` |

Screenshots: `~/bench/ui/matrix4/<page>-<item>-1440x1000.png` and `…-390x844.png` (98 files).
Assets as they stood at 04:00:

| File | mtime | bytes |
|---|---|---|
| `pages/providers.js` | 03:27:24 | 64,866 |
| `pages/combos.js` | 03:25:11 | 58,711 |
| `pages/keys.js` | 03:36:46 | 73,088 |
| `pages/observability.js` | 03:23:53 | 62,300 |
| `pages/shell.js` | 03:46:49 | 41,706 |
| `pages/home.js` | 03:39:46 | 10,278 |
| `ui/kit.js` | 03:37:17 | 11,073 |
| `ui/ui.css` | 01:58:08 | 14,479 |
| `ui/boot.js` | 03:37:17 | 1,839 |
| `index.html` | 03:50:00 | 5,678 |
| `vendor/preact.mjs` | 03:33:39 | 12,064 |
| `app.js` | 01:27:05 | 360,143 |
| `app.css` | 01:06:44 | 48,614 |

## Re-run

```bash
python3 tools/ui-preview/serve.py --port 20316 &            # required; matrix starts nothing else
python3 tools/ui-preview/matrix.py --port 20316             # 49 entries x 2 widths, ~3.5 min
python3 tools/ui-preview/matrix.py --port 20316 --keyboard  # + Tab order / focus / Esc / Ctrl-K
python3 tools/ui-preview/matrix.py --port 20316 --only providers,logs --out /tmp/m   # subset
python3 tools/ui-preview/serve.py --port 20317 --fixtures merged.json &   # populated view
python3 tools/ui-preview/matrix.py --port 20317 --out /tmp/m-populated
```

`matrix.py` launches its own headless chromium, attaches over CDP, and prints one line per page
(`bytes | toolbar rows | pills | primary | overflow@390 | console errors`). It exits 0 unless the
harness itself broke — verdicts live in the table, not the exit code.

## How each contract line is measured

| Contract line (UI-PLAN.md §Design contract) | Measurement | Pass |
|---|---|---|
| "at most **one** row" toolbar | groups of ≥2 visible controls whose vertical centres are within 8 px, above the first content block | `rows` ≤ 1 |
| "No pill walls" | elements matching `[class*=pill], [class*=chip], [class*=tag], [aria-pressed], .segmented > *`; `worst` = most in one control band | `worst` < 5 |
| "One primary button per view (copper fill)" | button-ish elements with a solid or gradient accent fill; surface/bg fills excluded | `primary` == 1 |
| "States are mandatory: loading, empty, error with retry, populated" | DOM markers + a network-offline re-render | all four reachable |
| 390×844 / 1440×1000 | `#page.scrollWidth − clientWidth` (clipped content) and `document.scrollWidth − innerWidth` | both ≤ 2 px |
| "row height 40 px" | median height of `#page table tbody tr` | 40 ± 1 |
| contrast | WCAG 2.1 on the *composited* background (gradients resolved); 4.5:1 body, 3:1 for ≥18.66 px semibold | all ≥ 4.5 |

`–` means "not measurable on this page" (no table / no muted text / no console error).
`pills/worst` = total / worst single row.

## Matrix — 49 sidebar entries at 1440×1000 and 390×844 (run #4, 04:00)

| entry (`data-item-id`) | path | #page B | toolbar rows | pills/worst | primary | clip@390 px | row h | muted ratio | contrast fails | console errors |
|---|---|---|---|---|---|---|---|---|---|---|
| `home` | `/home` | 3,489 | 1 | 5/3 | 2 | – | – | 6.75 | – | – |
| `endpoints` | `/dashboard/endpoint` | 3,816 | 0 | 3/1 | 1 | – | – | 6.75 | 1 | – |
| `api-manager` | `/dashboard/api-manager` | 2,637 | 0 | 3/3 | 1 | – | 115 | 6.75 | – | – |
| `providers` | `/dashboard/providers` | 4,389 | 1 | 3/3 | 1 | – | – | 6.75 | – | – |
| `embedded-services` | `/dashboard/providers/services` | 762 | 0 | 0 | 0 | – | – | 6.75 | – | – |
| `combos` | `/dashboard/combos` | 2,468 | 0 | 4/3 | 1 | – | – | 6.75 | – | – |
| `combos-live` | `/dashboard/combos/live` | 1,662 | 0 | 0 | 1 | – | – | 6.75 | – | – |
| `quota` | `/dashboard/quota` | 3,366 | 3 | 10/4 | 0 | – | – | 6.75 | – | – |
| `limits` | `/dashboard/limits` | 19,097 | 1 | 0 | 0 | – | – | 6.75 | – | – |
| `costs-quota-share` | `/dashboard/costs/quota-share` | 1,037 | 0 | 0 | 0 | 155 | 37 | 6.75 | – | – |
| `context-settings` | `/dashboard/context/settings` | 11,932 | 0 | 5 | 2 | – | – | 6.75 | 6 | – |
| `context-combos` | `/dashboard/context/combos` | 11,925 | 0 | 5 | 2 | – | – | 6.75 | 6 | – |
| `context-caveman` | `/dashboard/context/caveman` | 11,919 | 0 | 5 | 2 | – | – | 6.75 | 6 | – |
| `context-rtk` | `/dashboard/context/rtk` | 11,915 | 0 | 5 | 2 | – | – | 6.75 | 6 | – |
| `context-headroom` | `/dashboard/context/headroom` | 11,920 | 0 | 5 | 2 | – | – | 6.75 | 6 | – |
| `context-session-dedup` | `/dashboard/context/session-dedup` | 11,925 | 0 | 5 | 2 | – | – | 6.75 | 6 | – |
| `context-ccr` | `/dashboard/context/ccr` | 11,915 | 0 | 5 | 2 | – | – | 6.75 | 6 | – |
| `context-llmlingua` | `/dashboard/context/llmlingua` | 11,921 | 0 | 5 | 2 | – | – | 6.75 | 6 | – |
| `context-lite` | `/dashboard/context/lite` | 11,916 | 0 | 5 | 2 | – | – | 6.75 | 6 | – |
| `context-aggressive` | `/dashboard/context/aggressive` | 11,922 | 0 | 5 | 2 | – | – | 6.75 | 6 | – |
| `context-ultra` | `/dashboard/context/ultra` | 11,917 | 0 | 5 | 2 | – | – | 6.75 | 6 | – |
| `context-omniglyph` | `/dashboard/context/omniglyph` | 11,921 | 0 | 5 | 2 | – | – | 6.75 | 6 | – |
| `compression-studio` | `/dashboard/compression/studio` | 11,930 | 0 | 5 | 2 | – | – | 6.75 | 6 | – |
| `compression-exclusions` | `/dashboard/compression/exclusions` | 11,922 | 0 | 5 | 2 | – | – | 6.75 | 6 | – |
| `cli-code` | `/dashboard/cli-code` | 7,456 | 0 | 9 | 0 | – | – | 6.75 | 26 | – |
| `traffic-inspector` | `/dashboard/logs/traffic-inspector` | 5,931 | 0 | 5/5 | 0 | – | – | 6.75 | – | – |
| `log-export` | `/dashboard/log-export` | 1,162 | 2 | 0 | 1 | – | – | 6.75 | – | – |
| `analytics` | `/dashboard/analytics` | 6,577 | 1 | 8/3 | 0 | – | – | 6.75 | – | – |
| `analytics-combo-health` | `/dashboard/analytics/combo-health` | 1,135 | 0 | 0 | 0 | 134 | 37 | 6.75 | – | – |
| `analytics-utilization` | `/dashboard/analytics/utilization` | 497 | 0 | 0 | 0 | – | – | 6.75 | – | 2 |
| `cache` | `/dashboard/cache` | 784 | 0 | 0 | 0 | – | – | 6.75 | – | – |
| `analytics-compression` | `/dashboard/analytics/compression` | 953 | 0 | 0 | 0 | – | 37 | 6.75 | – | – |
| `provider-stats` | `/dashboard/provider-stats` | 481 | 0 | 0 | 0 | 231 | – | 6.75 | – | 2 |
| `activity` | `/dashboard/logs/activity` | 5,922 | 0 | 5/5 | 0 | – | – | 6.75 | – | – |
| `logs` | `/dashboard/logs` | 5,918 | 0 | 5/5 | 0 | – | – | 6.75 | – | – |
| `health` | `/dashboard/health` | 704 | 0 | 0 | 0 | – | 39 | 6.75 | – | 6 |
| `runtime` | `/dashboard/runtime` | 608 | 0 | 0 | 0 | – | 39 | 6.75 | – | – |
| `resilience-connections` | `/dashboard/resilience/connections` | 634 | 0 | 0 | 0 | – | – | 6.75 | – | 2 |
| `translator` | `/dashboard/translator` | 1,348 | 0 | 0 | 1 | 105 | 39 | 6.75 | – | – |
| `playground` | `/dashboard/playground` | 1,449 | 2 | 0 | 1 | 61 | – | 6.75 | – | – |
| `batch` | `/dashboard/batch` | 692 | 0 | 0 | 1 | – | – | 6.75 | – | – |
| `batch-files` | `/dashboard/batch/files` | 1,298 | 0 | 0 | 0 | – | – | 6.75 | – | – |
| `settings-general` | `/dashboard/settings/general` | 3,274 | 6 | 0 | 1 | – | 39 | 6.75 | – | – |
| `settings-storage` | `/dashboard/backup` | 3,723 | 0 | 0 | 4 | 4 | 39 | 6.75 | – | – |
| `settings-appearance` | `/dashboard/settings/appearance` | 3,465 | 0 | 0 | 0 | – | – | 6.75 | – | – |
| `settings-resilience` | `/dashboard/settings/resilience` | 623 | 0 | 0 | 0 | – | – | 6.75 | – | 2 |
| `settings-security` | `/dashboard/settings/security` | 1,216 | 1 | 0 | 1 | – | 39 | 6.75 | – | – |
| `settings-sidebar` | `/dashboard/settings/sidebar` | 10,810 | 9 | 0 | 0 | – | – | 7.54 | – | – |
| `changelog` | `/dashboard/changelog` | 848 | 0 | 0 | 0 | – | – | 6.75 | 2 | – |

**Scoreboard.** 7 of 49 entries pass every automated check (`endpoints`, `api-manager`, `providers`,
`combos`, `combos-live`, `batch`, `settings-security`). 33 distinct page ids ship as 49 entries: the
compression page alone appears **14 times**, byte-identical (11,915–11,932 B).

### Populated state (run #5, merged fixtures)

The empty-gateway view above is honest, but the exit criterion asks for pages that "render **with
data**". Same pages, fixtures merged:

| entry | #page B (empty) | #page B (populated) | growth |
|---|---|---|---|
| `home` | 3,489 | 128,554 | ×37 |
| `traffic-inspector` | 5,931 | 129,727 | ×22 |
| `analytics` | 6,577 | 19,544 | ×3 |
| `endpoints` | 3,816 | 19,109 | ×5 |
| `api-manager` | 2,637 | 15,426 | ×6 |
| `combos` | 2,468 | 17,325 | ×7 |
| `providers` | 4,389 | 4,410 | ×1 |

### What the lanes changed during this window (baseline #1 → #4)

| entry | rows | rows | pills | pills | primary | primary | console errors |
|---|---|---|---|---|---|---|---|
| `providers` | 6 | 1 | 26 | 3 | 2 | 1 | 0 → 0 |
| `combos` | 1 | 0 | 4 | 4 | 3 | 1 | 0 → 0 |
| `home` | 2 | 1 | 0 | 5 | 0 | 2 | 0 → 0 |
| `api-manager` | 0 | 0 | 3 | 3 | 1 | 1 | 0 → 0 |
| `logs` | 0 | 0 | 5 | 5 | 0 | 0 | 0 → 0 |
| `settings-general` | 6 | 6 | 0 | 0 | 1 | 1 | 0 → 0 |
| `quota` | 3 | 3 | 10 | 10 | 0 | 0 | 0 → 0 |

`providers` went from 6 control rows / 26 pills / 2 identical "Onboarding Wizard" CTAs to 1 row /
3 pills / 1 primary. `home` stopped throwing. `logs` stayed at 1 row and now renders 129 KB of real
data. The un-migrated pages (`quota`, `settings-*`, `cli-code`) are unchanged.

## Top 10 defects, ranked by user impact

### D1 — A vendored Preact + htm runtime is now in the shipping path
*Owner: `shared` (Lane 0 arbitrates — `pages/home.js` has no lane).* Severity: **critical**.

- Contract: "rebuilt in the fork's own stack — vanilla JS + CSS, embedded with `include_dir`,
  **no framework, no build step, no new runtime dependency**" and Non-goals: "No React/Vue/shadcn/
  Tailwind, no vendored CSS framework" (§Destination, §Non-goals).
- Actual: `vendor/preact.mjs` (12,064 B), `vendor/hooks.mjs` (3,540 B), `vendor/htm.mjs` (1,207 B) —
  untracked. `pages/home.js:1` says *"rebuilt in Preact + htm"*, and as of 03:50 `index.html` ships
  `<script type="importmap">` + `<script type="module" src="/dashboard/pages/home.js">`.
- Consequence: Home renders clean (3,489 B empty, 128,554 B populated, 0 console errors) but is the
  only page that does not use the documented `PAGES.x = {body, after}` classic-script contract; it
  builds its own DOM and its own state, so Lane 0's registry, `uiStyle()` and the re-dispatch in
  `ui/boot.js` do not apply to it. Every future shared change has to be made twice.
- Fix: decide, then do one of — (a) revert `home.js` to a classic script on the contract and delete
  `vendor/`; (b) amend UI-PLAN.md §Non-goals to allow Preact and add the missing 16 KB to the
  reviewed surface. Do not ship it as-is: the fork would carry a React-compatible runtime against an
  explicit non-goal.

### D2 — Preview fixtures are missing, so 5 pages still throw on `{}`
*Owner: `shared`.* Severity: **critical** (blocks every lane's "renders with data" verification).

- `serve.py` prints `fixtures: …/fixtures.json (0 keys)` — that file does not exist. Lanes wrote
  `fixtures.keys.json`, `fixtures.obs.json`, `fixtures.combos.json`; `--fixtures` takes **one** path,
  so no lane can load another lane's data and Lane 0 never merged them.
- `$TMPDIR/ui-preview-missing.log` shows **25 distinct `/v1/*` paths** answered with `{}`:
  `/v1/history` ×180, `/v1/logs` ×180, `/v1/providers` ×170, `/api/health` ×86 …
- Uncaught `TypeError` from `{}` (run #4, both widths):
  `analytics-utilization` @ `app.js:4710` (`.map`), `provider-stats` @ `app.js:4761` (`.length`),
  `resilience-connections` and `settings-resilience` @ `app.js:5116` (`.map`).
  (`home` had the same failure at `app.js:598` until the Preact rewrite; it is fixed.)
- Fix (Lane 0): merge the three JSON files into `fixtures.json`, or let `--fixtures` take a glob;
  then make every `after()` treat a non-array payload as the error state instead of `.map`-ing it.

### D3 — 14 of 49 sidebar entries are the same compression page
*Owner: `shell`.* Severity: high.

- Contract: "sidebar dedupe (13 duplicate compression rows)" (§Lanes 5).
- Actual: `context-settings`, `context-combos`, `context-caveman`, `context-rtk`, `context-headroom`,
  `context-session-dedup`, `context-ccr`, `context-llmlingua`, `context-lite`, `context-aggressive`,
  `context-ultra`, `context-omniglyph`, `compression-studio`, `compression-exclusions` — 14 entries,
  all page id `compression`, 11,915–11,932 B, identical 2 primaries and 6 contrast failures.
- Fix: one `Compression` entry; the 14 ids become a segmented control or sections inside it.

### D4 — Keyboard: 83 focus stops in the sidebar before the page, and no skip link
*Owner: `shell`.* Severity: high.

- Focusable counts: `#sidebar` **83**, `#topbar` 6, `#page` 34 — 49 nav links + **49 pin buttons**
  + 7 group toggles + search + 2 service buttons.
- Matrix keyboard pass (45 Tab presses per page with real CDP key events) on `apikeys`, `providers`,
  `logs`: **45/45 stops still inside `#sidebar`**; region trail `SSSS…`. A keyboard user needs ~89
  presses to reach the page's first control.
- Fix: one tab stop per nav row (pin button on hover / `:focus-within` only), a visually-hidden
  "Skip to content" link as the first focusable, and `tabindex="-1"` + focus on `#page` after nav.

### D5 — Six pages clip content at 390 px with no scroll
*Owner: `shared` for `provider-stats`, `costs-quota-share`, `analytics-combo-health`, `translator`,
`playground`, `settings-storage` (`provider-stats` → `observability`).* Severity: high.

- `#page.scrollWidth − clientWidth` = **231 px** (`provider-stats`), 155 (`costs-quota-share`),
  134 (`analytics-combo-health`), 105 (`translator`), 61 (`playground`), 4 (`settings-storage`),
  while `document.scrollWidth == innerWidth` — clipped by `overflow-x: hidden`, unreachable.
- Visual check (`providers-providers-390x844.png`, run #2): "Import from file" truncates to
  "Import from fi"; `Web Fetch 0/0` / `Audio 0/0` chips lose their right edge.
- Fix: `flex-wrap: wrap` on the toolbar and an `overflow-x: auto` wrapper around wide tables.

### D6 — Toolbar rows and pill walls survive on the un-migrated pages
*Owner: `shared` (`quota`, `log-export`, `playground`, `settings-general`), `shell`
(`settings-sidebar`).* Severity: high.

| entry | toolbar rows | chip/pill controls (worst single row) |
|---|---|---|
| `settings-sidebar` | **9** | 0 |
| `settings-general` | **6** | 0 |
| `quota` | **3** | **10** (max 4 per row: `Total`, `OAuth`, `IDE`, `Free Tier`, `No Auth`, `Upstream Proxy`, …) |
| `log-export`, `playground` | 2 | 0 |

`quota` is the case the contract was written for: 10 chip filters spread over three stacked bands
instead of "search + up to 3 segmented filters + `Filters (n)`". The only pages with 5 controls in a
single row are `logs` / `activity` / `traffic-inspector` (time-range chips + Live tail) — at the
limit, not over it.

Fix: `quota`'s stat row becomes one `Filters (n)` popover or a single chip row; the `settings-*`
pages collapse their stacked control blocks into one toolbar + form sections.

### D7 — "One primary button per view" is unmet on 38 of 49 entries
*Owner: per page — `shared` for the 14 `compression` views and `settings-storage`; the 22 "zero"
entries belong to the lane that owns the page.* Severity: medium.

- **0 primaries** on 22 entries (`limits`, `costs-quota-share`, `cli-code`, `traffic-inspector`,
  `logs`, `activity`, `analytics*`, `cache`, `provider-stats`, `health`, `runtime`, `changelog`,
  `settings-appearance`, …). A read-only page still needs exactly one action (Refresh / Export /
  Save) — not zero, and not a ghost icon.
- **>1** on 16 entries: `home` (2 — "Send a test" *and* "Add a provider"), `settings-storage` (4),
  and each of the 14 compression views (2).
- Fix: pick one copper action per view; everything else ghost; destructive stays red text.

### D8 — Contrast: 113 samples below 4.5:1 on 17 pages, plus 23 on the new home page
*Owner: `shared` (legacy accents in `app.css`, `ui-chip.err`), lanes for their own tags.*
Severity: medium.

- Worst: `rgb(239,68,68)` (`--bad`) on `rgb(48,32,38)` = **4.1:1** at 11 px — `span.ui-chip.err`
  status chips, 23 of them on the populated home page.
- Violet accent `rgb(168,85,247)` on `rgb(34,39,67)` = **3.68:1** — `span.tag` at 10.5 px and
  `span.material-symbols-outlined` at 17 px, on `cli-code` (26 samples), all 14 compression views
  (6 each), `changelog` (2). `a.mini` `rgb(99,102,241)` on `rgb(22,27,34)` = **3.87:1**.
- The muted token itself passes everywhere: `#a1a1aa` on `#161b22` = **6.75–7.54:1**. So this is not
  a token problem — it is the leftover violet/indigo accent, which also breaks "**One accent only**".
- Fix: map the legacy violet/indigo onto copper or `--color-text-muted`; lift `--bad` chips to
  `#f87171` (≈5.4:1 on `#302026`) or raise them to 12.5 px.

### D9 — Row heights: 37–39 px instead of 40, and 115 px rows on an empty `api-manager`
*Owner: `keys` (`api-manager`), `shared`/`observability` (37–39 px pages).* Severity: low.

- Medians: `costs-quota-share`, `analytics-combo-health`, `analytics-compression` **37 px**;
  `health`, `runtime`, `translator`, `settings-general`, `settings-storage`, `settings-security`
  **39 px**; `analytics`, `api-manager` (populated) 40 px ✔.
- `api-manager` measures **115 px** while empty (rows wrap to three lines) and 40 px with data —
  the empty state needs `white-space: nowrap` + a single-line clamp.
- Fix: `--ui-row-h: 40px`, `line-height: 1.2`, `white-space: nowrap` on cells.

### D10 — Preview harness gaps that cost every lane a verification cycle
*Owner: `shared` (Lane 0).* Severity: medium (developer-facing, but it invalidated lanes' screenshots).

- `/healthz` is answered by the real server but 404s in `serve.py` → `health` logs
  `Failed to load resource: 404 … /healthz`.
- Deep links 404: `/dashboard/<page>` is not rewritten to `index.html`, so opening
  `localhost:20316/dashboard/logs` returns the server's 404 body. `matrix.py` works around it by
  clicking the sidebar anchor, like a user; a lane that deep-links sees a blank page and files a
  phantom bug.
- `--fixtures` accepts one file only (see D2).
- Fix: SPA-fallback any `/dashboard/*` that is not a real asset, answer `/healthz`, accept
  `--fixtures a.json b.json`.

## Keyboard, focus and overlay pass

| Check | Result |
|---|---|
| Tab order | sidebar → topbar → page in that sequence (2 region flips on `providers`, `logs`), but 45 presses never leave the sidebar (D4). |
| `:focus-visible` visible | **pass** — 0 of ~132 sampled Tab stops lacked both outline and box-shadow (`ui.css:71`: `outline: 2px solid var(--color-primary)`; legacy controls get a 3 px outline). Programmatic `.focus()` correctly shows none. |
| Ctrl-K opens the palette | **pass** — real `Input.dispatchKeyEvent` ctrl+k opens the overlay and focuses `#shell-pal-input`. |
| Esc closes the palette | **pass** — the palette input goes 528×39 → 0×0 and focus returns to `<body>`. Measuring the wrapper's `display` instead gives a false "stays open". |
| Keyboard trap | **none found** — Tab always advances; no element held focus for 45 presses. |

## Broken-state sweep (network offline, 03:58)

API cut, page re-rendered: **error state with retry** on `endpoints` (1,801 B),
`traffic-inspector` (9,546 B), `analytics` (1,377 B), `providers` (4,258 B), `combos` (2,330 B),
`api-manager` (2,473 B). Empty states measure 96 / 115 / 119 px — inside the ≤120 px rule.

Loading skeletons: **not observed in any rendered DOM** (0/49) although the sources contain them
(`pages/keys.js` ×5, `observability.js` ×2, `providers.js` ×3, `combos.js` ×2, `ui.css` shimmer ×2).
Either they are transient (gone before the first probe) or their class names do not match the probe —
reported as unverified, not failed.

## Unverified / out of scope

- **Light theme** — only dark was shot; the plan's lane-6 line asks for "2 themes", the tool takes
  widths but has no theme switch yet.
- **Loading skeletons** and any state reached by a slow (not failed) fetch.
- **Interaction flows** — drawers, modals, drag-reorder in the combo editor, scope picker: the matrix
  measures the landing view. Esc was verified on the palette only.
- **Rust side / CI** — nothing built or tested here; this lane audits rendered output.
- Artifacts live under `~/bench/ui/` (UI-PLAN.md §Risks 5). Only `catchup/UI-QA.md` and
  `tools/ui-preview/matrix.py` were written in the repo.
