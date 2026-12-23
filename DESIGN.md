# DESIGN.md — omniroute-rust dashboard

Design contract for the embedded dashboard (`src/server/dashboard_assets/`).
Format follows the 9-section DESIGN.md convention; content is our own,
derived from the shipped CSS. Source of truth for values:
`app.css` (colour tokens, themes) and `ui/ui.css` (spacing/type/layout
tokens, `ui-` primitives). If this file and the CSS disagree, the CSS
wins and this file gets fixed in the same change.

Density/structure references (borrowed principles only, no brand copy):
dense devtool lists, keyboard-first navigation, data-table-first pages,
one accent colour, status always labelled in words.

## 1. Visual Theme & Atmosphere

- Dark-first operator console. Charcoal surfaces, one copper accent.
  It should feel like an instrument panel, not a marketing page:
  dense, calm, scannable at a glance, honest about state.
- Graph-paper grid wallpaper behind everything: 1px lines at
  `rgba(255,255,255,0.06)`, 32px cells (`--grid-line`, `--grid-size`).
  Subtle texture only; never compete with data.
- Light theme exists (`html[data-theme="light"]`) with the same layout
  and a darkened copper so accent text clears contrast. Dark is the
  default and the design target; light must not break, not lead.
- Legacy red accent (`html[data-accent="red"]`, `#e54d5e`) is an
  opt-out theme only. New work designs for copper.
- Gradients and blur are functional only, never decoration. The
  shipped exceptions: the 32px logo box
  (`linear-gradient(135deg, primary, primary-hover)`), the graph-paper
  wallpaper lines, the legacy chart-bar fill (primary →
  accent-light), the skeleton shimmer, and the solid indeterminate-
  checkbox mark. Backdrop blur appears only where content scrolls
  under a sticky/overlay surface (topbar, sticky table header,
  login/modal scrims) to keep that surface legible. No glass cards,
  no glow, no decorative illustration, and no new gradient/blur
  surface without naming the functional job it does.

## 2. Color Palette & Roles

Dark theme (default, `:root` in `app.css`):

| Token | Value | Role |
|---|---|---|
| `--color-bg` | `#0b0e14` | page background (charcoal) |
| `--color-bg-alt` / `--color-bg-subtle` | `#111520` | recessed areas, secondary buttons |
| `--color-surface` / `--color-card` | `#161b22` | cards, panels |
| `--color-sidebar` | `#10141e` | sidebar surface |
| `--color-border` | `rgba(255,255,255,0.08)` | hairline borders everywhere |
| `--color-text-main` | `#e6e6ef` | primary text |
| `--color-text-muted` | `#a1a1aa` | secondary text, labels |
| `--color-primary` / `--color-accent` | `#e5ac82` | copper accent: primary actions, active nav, focus |
| `--color-primary-hover` | `#f0bd97` | accent hover |
| `--color-primary-active` | `#d2946a` | accent pressed |
| `--color-primary-ink` | `#1a1208` | text on filled copper (dark ink, contrast) |
| `--color-accent-light` | `#d9b08c` | chip/tag text |
| accent wash | `rgba(229,172,130,0.12–0.14)` | active nav, focus halo, chart fill |
| `--ok` | `#4ade80` | healthy / success |
| `--bad` | `#f87171` | error / failed |
| `--warn` | `#fbbf24` | warning / degraded |
| `--ui-info` | `#9ecbff` | informational |

Light theme (`html[data-theme="light"]`): bg `#f9f9fb`, card `#ffffff`,
sidebar `#f5f5fa`, text `#1a1a24`, muted `#5b6472`,
border `rgba(0,0,0,0.09)`, copper darkened to `#85552e`
(hover `#764a1e`, active `#5f3a16`, white ink) so accent text and
filled-button text both clear 4.5:1 — including active nav, where
`#85552e` on the 12% accent wash over the `#f5f5fa` sidebar measures
4.91:1 (the previous `#8f5d33` measured 4.37:1 there). Status: ok `#166534`,
bad `#b91c1c`, warn `#92400e`, info `#1d4ed8`.

Rules:
- One accent. Copper means "primary / active / focus". Status colours
  mean status only, never decoration.
- Never hard-code a hex in a page; use the tokens so both themes and
  the red opt-out keep working.
- Links inside running text are underlined (copper vs muted text can
  be ~1.08:1, hue alone cannot identify a link). Nav/chips/buttons
  keep the clean look.
- Status is never colour-only: dot/chip plus a word
  (Connected, Failed, Degraded…). A failed thing must not look green.

## 3. Typography Rules

- Sans: system stack (`-apple-system, BlinkMacSystemFont, "SF Pro
  Text", "SF Pro Display", system-ui, sans-serif`). No webfont for
  text; the dashboard must render offline and instantly.
- Mono: `ui-monospace, SFMono-Regular, Menlo, Consolas, monospace`
  for keys, model ids, numbers in tables/logs. Numbers that align in
  columns use tabular figures (`.ui-num`).
- Icons: Material Symbols Outlined (self-hosted woff2), 20px default,
  18px in nav (`--ui-icon-nav`), 16px inline (`--ui-icon`).
  Icon-only controls need an accessible label.
- Type scale (`ui/ui.css`, the only permitted sizes):
  `--fs-1` 12px · `--fs-2` 12px · `--fs-3` 12.5px · `--fs-4` 13.5px ·
  `--fs-5` 15px · `--fs-6` 18px · `--fs-7` 22px.
  (`--fs-1` and `--fs-2` are both 12px as shipped; `--fs-1` is the
  chip/badge/crumb size, not a smaller step.) Body text 14px/1.5.
  Page title 18px (`--fs-6`), weight 650, letter-spacing -0.01em.
  KPI number 22px (`--fs-7`, `.ui-kpi-value`; the legacy `.card .n`
  is 21px), weight 650.
- Group/eyebrow labels (canonical `ui-` dialect): 12px, weight
  600–650, uppercase, letter-spacing 0.08–0.1em, muted
  (`.ui-eyebrow`, `.ui-kpi-label`, stat-section heads, sidebar group
  heads). Legacy `app.css` heads (`h2`, `.sv-group`) still ship at
  11px; that is legacy, not a second label size to copy.
- Hierarchy by weight and muting first, size second. Dense pages stay
  readable because most text is 12–13.5px with clear muted/main split.

## 4. Component Stylings

Use the `ui-` primitives in `ui/ui.css` / `window.ui.*` helpers
(btn, badge, kpi, card, pageHead, toolbar, segmented, search, field,
switchField, tableWrap). Per-page styles are for truly page-unique
layout only. One dialect, no per-page reinvention.

- Radii: controls 9px (`--r-1` / `--radius-control`), cards 14px
  (`--r-2` / `--radius`), modals 18px (`--r-3`), pills 999px.
  (Shipped values; an older plan said 6/10/14 — do not silently
  change either side.)
- Buttons: height 32px (`--ui-btn-h`), 12.5px text (`--fs-3`).
  `.ui-btn.sm` is smaller text/padding (12px), not a shorter target:
  it keeps the same 32px height.
  Primary = filled copper, dark ink; hover/active per tokens.
  Secondary/ghost = `--color-bg-alt` fill, hairline border.
  Danger uses `--bad` semantics, never copper.
- Inputs/selects (global form redesign in `ui/ui.css`, which also
  covers legacy bare fields): bg `--color-bg-alt`, strengthened
  border, 8px radius, 12.5px text (`--fs-3`), padding 0 10px,
  min-height 34px; `.ui-search` is 32px (`--ui-control-h`).
  Focus: copper border plus 3px accent wash halo. Every field has a
  visible label; help text muted 12px; errors in words next to the
  field, not colour alone.
- Cards: `.ui-card` is `--color-surface`, hairline border, 14px
  radius, head padding 12px 16px, body 16px, foot 8px 16px.
  (Legacy `.card` in `app.css` is `--color-card` with 14px 16px
  padding; new work uses `.ui-card`.) Uniform heights in grids;
  a card's status dot, chip, and text must agree.
- Tables (`.ui-tbl`): header bg `rgba(22,27,34,0.95)` (sticky,
  functional blur), zebra `rgba(255,255,255,0.02)`, hover `0.04`,
  cell borders `0.04`, header cells 6px 12px at 12px, body cells
  0 12px at 12.5px (`--fs-3`), row height 40px (`--ui-row-h`;
  dense 36px, `--ui-row-h-dense`). Sortable headers expose
  `aria-sort`. Numbers right-aligned, tabular.
- Chips/badges: pill, 12px (`--fs-1`), min-height 24px, padding
  0 7px, status variants ok/warn/err/accent with 0.12-alpha status
  washes. A chip/badge that is a button gets a 32px min-height.
- Sidebar: 220px (`--fd-sidebar-width`), `--color-sidebar`, hairline
  right border, sticky full-height; only the nav scrolls, footer
  controls (Restart/Stop) always reachable. Nav rows 13px,
  padding 7px 14px, 9px radius; active = copper wash + copper text.
  Setup-first ordering; no hiding/merging sections without a call.
- Toolbar: min-height 44px (`--ui-toolbar-h`), search + segmented +
  actions on one line where width allows. The default `.ui-toolbar`
  is one row (nowrap); wrapping is opt-in (`.wrap`/`.standalone`
  variants) and forced at ≤720px, where it wraps instead of
  clipping its last controls.
- Dialogs/drawers: modal radius 18px, shadow
  `0 18px 40px rgba(0,0,0,0.35)`; drawer `-18px 0 40px …`.
  Toasts state the outcome in words.
- Empty/error/loading are designed states (`.ui-empty`, `.ui-error`,
  skeleton rows), never a blank area or a spinner with no text.
  Honest emptiness beats invented data: unknown shows as unknown.

## 5. Layout Principles

- Spacing scale, the only permitted steps: 4 / 8 / 12 / 16 / 24 / 32px
  (`--sp-1` … `--sp-6`). `.ui-page` padding 24px, bottom 64px
  (12px sides/bottom 48px at ≤480px); content max 1680px
  (`--ui-content-max`), full-bleed tables within it. The legacy
  shell `main#page` still pads 22px 26px 40px with no max width —
  pages render inside it, so a `.ui-page`'s own padding is in
  addition to the shell's; do not quote either as "the" page padding
  without naming which.
- Shell: fixed sidebar + scrolling main. Page = header (title,
  subtitle, actions right), then stacked sections with 16px gaps.
- Density is a feature: an operator should see providers, quota, and
  health without scrolling past decoration. Compact first; whitespace
  separates groups, it does not pad them out.
- Grids collapse by column count, cards keep uniform height; long
  names/ids truncate with ellipsis and stay available in full
  (title/tooltip/detail), never break the layout.
- Settings: one home per setting, no duplicate sections, not even
  links to the same control elsewhere. Only appearance is
  browser-local; everything else is backend-owned and shared between
  web and GUI. Generic product copy; no personal explanations.
- Charts: max three series (copper, muted, err), accent-wash fill,
  labelled axes/units, honest scales. A chart that cannot be read
  truthfully is replaced by numbers.

## 6. Depth & Elevation

- Flat by default. Separation comes from surface steps
  (bg → sidebar/alt → card) and hairline borders, not shadows.
- Shadows only where something truly floats: dialogs, drawers,
  dropdown menus (`0 16px 40px rgba(0,0,0,0.45)`), logo box
  (`0 1px 2px rgba(0,0,0,0.35)`).
- Focus is elevation's sibling: one keyboard ring everywhere,
  2px copper outline, 2px offset (inside segmented controls).
  Skip-link appears on focus. Nothing interactive is keyboard-invisible.
- Motion: minimal, functional (state change, drawer/modal entry),
  ~0.12–0.25s ease where present. `prefers-reduced-motion` collapses all
  animation/transition to ~0. No decorative motion, ever.

## 7. Do's and Don'ts

Do:
- Design dark-first, verify light; check both before calling it done.
- Keep one accent; let copper mean primary/active/focus only.
- Label every status in words; make failed/disabled/hidden visibly
  different (greyed, chip, text) — never "Connected" on a failure.
- Show real numbers with their window/unit (quota per day vs per
  minute is part of the number). Unknown stays labelled unknown.
- Reuse `ui-` primitives; add a primitive instead of a one-off style.
- Render and click through at desktop and narrow widths before
  shipping UI; fixture-only checks do not count as tested.

Don't:
- No new hex values, font sizes, or spacing steps outside the tokens.
- No decorative gradients/glass/glow/illustration (functional
  exceptions are listed in §1); no marketing hero patterns.
- No colour-only meaning (status, links in text, chart series).
- No duplicate settings, no settings growth beyond what was agreed.
- No invented figures, quota, or "healthy" labels without a source.
- No hiding primary actions behind hover-only or icon-only mystery
  controls; destructive actions are labelled and confirmable.
- Don't copy another product's brand identity; density/structure
  lessons only.

## 8. Responsive Behavior

- Breakpoints in shipped CSS: 1250 / 900 / 860 / 760 / 720 / 700 /
  560 / 480 / 420px. Grids step down columns (e.g. model grid
  4 → 2 → 1); toolbars wrap; tables scroll horizontally inside
  their wrap instead of crushing columns.
- Narrow (~390px): single column, sidebar collapses, page padding
  shrinks, actions stay reachable and tappable; primary action never
  pushed off-screen. Verify at 1440×1000 and 390×844.
- Touch targets: fine pointers get a 32px floor for row actions,
  segmented/chip buttons, search, custom-select items and checkbox
  label rows, and nothing interactive under 24px. Coarse pointers
  (`@media (pointer: coarse)` in `ui/ui.css`) raise buttons,
  icon buttons, tabs, chips, switches, checkbox/radio label rows
  and search to ≥40px min-height (40px min-width where square),
  enlarge switch tracks/checkboxes, keep row actions visible
  without hover, and set field text to 16px so iOS does not
  focus-zoom; desktop density is unchanged. Tappable list rows
  aim ≥40px (`--ui-row-h`). On narrow screens give primary actions
  full-width/wrapped room (see the 560px rule making action
  buttons flex and centre).
- Text truncates, layout doesn't: `min-width: 0` on flex children,
  ellipsis on names/ids, mono ids wrap by character only where safe.
- The GUI (Tauri) and web dashboard share this contract; a layout
  that only works in one is a bug in the other.

## 9. Agent Prompt Guide

When building or reviewing dashboard UI, an agent should:

1. Read this file plus `app.css` / `ui/ui.css` tokens before writing
   CSS. State which tokens/primitives the change uses.
2. Build with `ui-` primitives first; justify any new primitive or
   per-page style in the PR.
3. Check: one accent, status in words, labelled controls, visible
   focus, contrast in both themes, honest numbers with units/windows,
   no duplicate settings, generic copy.
4. Render the real page (not a fixture alone) at 1440×1000 and
   390×844, click the primary flows, screenshot, and report what was
   actually seen — including anything that looks wrong.
5. If a design question needs a product call (new section, merged
   nav, changed default), stop and ask with a concrete example;
   do not silently restructure.
6. Update this file in the same change whenever tokens, primitives,
   or layout rules change. Stale design docs are how drift starts.
