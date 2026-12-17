# UI overhaul — 10-hour plan (7 workers)

Status: ready to dispatch. Lane 0 must land before lanes 1–6 start.

## Destination

Every dashboard page is rebuilt in the fork's own stack — vanilla JS + CSS, embedded with
`include_dir`, **no framework, no build step, no new runtime dependency** — with one
owner-approved exception (Pedro, 2026-12-17): the home page (`pages/home.js`) keeps its
Preact + htm implementation on `ui/kit.js`, vendored ESM builds resolved by the import map
in `index.html`, still no build step. No other page may adopt a framework without a new
owner decision. Carrying OmniRoute's
*box composition and information hierarchy* in the fork's charcoal/copper palette. A page counts as
done when it renders from the preview harness with realistic fixture data, at 1440×1000 and 390×844,
with no console errors and no more than one toolbar row.

## Ground truth, measured 2026-12-12

| Fact | Value |
|---|---|
| `src/server/dashboard_assets/app.js` | 360,143 B |
| `src/server/dashboard_assets/app.css` | 48,614 B |
| `index.html` | 4,804 B |
| `providers.json` (catalogue) | 121,595 B |
| sidebar entries (`a[data-page]`) | 49, of which 13 are duplicate `compression` rows |
| distinct `/v1/*` endpoints the pages call | 27 |
| preview harness | `tools/ui-preview/serve.py` → `http://127.0.0.1:2031N/dashboard` |

Audit of the current Providers page (screenshot `~/bench/ui/current-providers.png`): 17+ filter
pills in one band ("filter soup"), the *Provider Onboarding Wizard* CTA rendered twice, density
whiplash between a huge empty state and a cramped toolbar, flat type hierarchy, decorative grid
background competing with content, and a second empty section with no card boundary.

## Architecture: one file per lane, zero shared-file edits

The 360 KB `app.js` cannot take six parallel editors. So:

- **Lane 0 (me) owns every shared file**: `index.html`, `app.css`, `ui/ui.css`, `ui/boot.js`,
  `src/server/dashboard.rs` (the asset list), and `tools/ui-preview/*`.
- **Each lane owns exactly one new file**: `src/server/dashboard_assets/pages/<lane>.js`.
- A lane **must not** edit `app.js`, `index.html`, `app.css`, `ui/ui.css`, `dashboard.rs`, or
  another lane's file. A lane that needs a shared change asks Lane 0 in its final report.

Registration contract — no edit to `app.js`, no registry object:

```js
// pages/providers.js   (loaded after app.js, before ui/boot.js)
PAGES.providers = {
  title: 'Providers',
  body() { return `<div class="ui-page">…</div>`; },   // synchronous HTML string
  async after() { /* fetch, then patch the DOM you just rendered */ },
};
```

`PAGES`, `CURRENT_PAGE`, `api()`, `esc()`, `toast()`, `$()` are classic-script top-level bindings in
`app.js`, shared with every later script — use them directly. `PAGES.<id>` assignment overrides the
legacy renderer, so an un-migrated page keeps working.

Page-specific CSS ships from the lane's own JS via the helper in `ui/boot.js` (no extra Rust
include, no shared stylesheet edit):

```js
uiStyle('providers', `#pv-group { display:grid; gap:var(--sp-4); }`);
```

If a page needs a *new primitive* (not a page tweak), ask Lane 0 to add it to `ui/ui.css`.


## Design contract (identical for all six lanes)

- **Spacing** `--sp-1..6` = 4, 8, 12, 16, 24, 32 px. Nothing in between.
- **Radii** `--r-1` 6 px (control), `--r-2` 10 px (card), `--r-3` 14 px (modal).
- **Type** 11 / 12 / 12.5 / 13.5 / 15 / 18 / 22 / 28 px; weights 400 / 550 / 650; headings
  `letter-spacing:-.01em`. Numerals in tables use `font-variant-numeric: tabular-nums`.
- **Palette (unchanged, do not invent colours)** `--color-bg` `#0b0e14`, `--color-bg-alt` /
  `--color-bg-subtle` `#111520`, `--color-surface` / `--color-card` `#161b22`, sidebar `#10141e`,
  border `rgba(255,255,255,.08)`, ink `#e6e6ef`, muted `#a1a1aa`, copper `--color-primary` `#e5ac82`
  (hover `#f0bd97`, ink-on-accent `#1a1208`), ok `#22c55e`, warn `#f59e0b`, err `#ef4444`.
  These already exist in `app.css`; `ui/ui.css` aliases them and adds only spacing/type/state vars.
  **One accent only.**
- **Elevation** borders, not shadows. Shadow only on modal/drawer.
- **Card anatomy** header: title (13.5/650) + optional chip + actions right-aligned → body padding
  14 px. No nested card inside card; a card's first row is never a heavy separator.
- **Table** sticky header, row height 40 px, 12.5 px text, hover `#131720`, no zebra, actions in a
  right-aligned icon cluster that appears on hover *and* on focus-within.
- **Toolbar rule** at most **one** row: search + up to 3 segmented filters + `Filters (n)` popover
  for the rest + one primary action, right-aligned. No pill walls.
- **One primary button per view** (copper fill); everything else ghost; destructive = red text,
  no red fill.
- **Empty state** ≤ 120 px tall: icon, one sentence, one action. Never a full-height hero.
- **No decorative backgrounds**, no gradients, no grid patterns, no glow.
- **Icons** Material Symbols (already vendored) at 18 px, `font-variation-settings` unchanged.
- **Copy** sentence case; uppercase only for eyebrow labels (10 px, `letter-spacing:.1em`).
- **States are mandatory** for every list: loading skeleton, empty, error with retry, and
  populated. A lane that ships only the populated state has not finished.

## Lanes

| Lane | Owns | Deliverable |
|---|---|---|
| 0 (me) | shared files, harness | tokens/base/components CSS, registry + router wiring, fixtures merge, integration, CI |
| 1 `providers` | `pages/providers.js/.css` | provider groups as cards; connection table with per-row test/retest/toggle/edit/proxy/delete; one-row toolbar; add/edit drawer with grouped fields |
| 2 `combos` | `pages/combos.js/.css` | combos list, ordered target editor with drag-reorder and fallback labels, Combo Studio live cascade column view |
| 3 `keys` | `pages/keys.js/.css` | API keys table, scope picker modal (two scroll columns, search, count), reveal/copy, endpoints list page |
| 4 `observability` | `pages/observability.js/.css` | logs split-pane (facet filters left, request list, detail pane), usage analytics with inline-SVG charts + sparkline component, no chart library |
| 5 `shell` | `ui/shell.css`, `ui/palette.js`, sidebar/topbar renderers | sidebar dedupe (13 duplicate compression rows), collapsible groups + pins, breadcrumbs, Ctrl-K command palette, density switch, focus rings |
| 6 `qa` | `catchup/UI-QA.md` + fixes inside other lanes' files *by request only* | screenshot matrix (all pages × 2 themes × 2 widths), contrast/focus/keyboard audit, broken-state sweep, before/after deck |

## Per-lane verification (all six do exactly this)

1. `python3 tools/ui-preview/serve.py --port 2031N` (N = lane number; Lane 0 uses 20310).
2. In the browser: set `localStorage.omniroute_session='preview-token'`, open
   `/dashboard`, navigate to the owned page.
3. Add fixtures for the endpoints the page calls (`fixtures.<lane>.json`) so the page renders
   **with data**, not empty states.
4. Capture `~/bench/ui/<lane>-<page>.png` at 1440×1000 and at 390×844.
5. Report: files touched, endpoints needed, screenshot paths, console errors (must be zero),
   and anything that requires a shared-file change.
6. No pushes. Commits stay local on `catchup/main`; Lane 0 pushes and watches CI.

## Schedule

| Hours | Work |
|---|---|
| 0–1 | Lane 0: tokens/base/components, registry, router wiring, fixtures skeleton, commit; freeze contract |
| 1 | Dispatch lanes 1–6 in parallel, each with this document's design contract and its own port |
| 1–6 | Lane work; each lane commits every ~45 min; Lane 0 reviews diffs as they land |
| 6–7 | Integration: Lane 0 merges fixtures, resolves the only shared files (`index.html`, `app.css`) |
| 7–8.5 | Lane 6 sweep: screenshot matrix, contrast/keyboard audit, broken states; each lane fixes its own file |
| 8.5–9.5 | Lane 0: push `catchup/main`, watch CI, re-shoot every page |
| 9.5–10 | Report: before/after, what shipped, what is left as backlog |

## Non-goals

No React/Vue/shadcn/Tailwind, no vendored CSS framework, no chart library, no API-layer rewrite
(Preact + htm on the home page only, per the owner exception above),
no change to any Rust handler except where a page needs one field that already exists. Never touch
the live instance on `:20128`.

## Risks and their mitigation

1. **Merge collisions** — prevented by file ownership; shared files are Lane 0 only.
2. **Six agents' notions of "polished" diverge** — the design contract above is the tie-breaker;
   Lane 6 audits against it literally.
3. **Fixture drift** — each lane owns its fixtures and Lane 0 merges them once.
4. **Behaviour regression** — legacy renderer stays as fallback; a page is only switched over when
   its module is registered and its screenshot matches.
5. **Disk** — `/home` was at ~96%; screenshots go to `~/bench/ui` (< 50 files, ~5 MB) and cloned
   repos must land in `/tmp`.
