# WAVE-UIPRUNE — Sidebar prune + palette switch (no Rust logic, no Cargo, CI-gated)

**Status:** ready for Hermes review → dispatch.
**Wave owner:** one worker agent (frontend assets only).
**Constraints inherited from the plan and `AGENTS.md`:** no `Cargo.toml` edits, no new
crates, no `unsafe`, no `build.rs`, no `.github/` edits, no `cargo` locally, no push
to `origin`, no push to `main`. Only `src/server/dashboard_assets/app.js`,
`src/server/dashboard_assets/app.css`, and the dashboard-shell test block in
`tests/integration.rs` may change.

**Reference upstream:** `cheaper-inference/omniroute`, branch `release/v3.8.55`,
tip `3a3e817a`; local clone `~/work/upstream` (checkout pin `e5853e43`). The palette
files cited below are byte-identical at both commits. Fork branch `catchup/main`,
HEAD `79cb1f2`.

---

## Context — measured, not estimated

The user's product-direction note (`catchup/PRODUCT-DIRECTION-2026-12-06.md`) asks for
three UI things:

1. Remove things that are not implemented from the sidebar.
2. The **v3.8.54 UI/UX** with the **v3.8.53 color palette**.
3. A sidebar that only lists what works.

Measured this tick against the working tree:

- `src/server/dashboard_assets/app.js` — 4,610 lines / 306,201 B.
- `src/server/dashboard_assets/app.css` — 954 lines / 43,069 B.
- `src/server/dashboard_assets/index.html` — 88 lines, static shell.
- `NAV` (`app.js:117`) declares **94 entries**; **92** carry a `p:` page id, mapping
  onto **76 distinct page ids**.
- `PAGES` has exactly **34** hand-written renderers and **42**
  `upstreamPlaceholder()` registrations (`app.js:4283` builds it;
  `app.js:4306-4312` registers 42 ids). 34 + 42 = 76. **There are zero nav entries
  with no renderer** — my earlier note that 42 entries were "dead links" was wrong;
  they are pages that render one info-strip: *"Part of the upstream OmniRoute
  feature set — this subsystem is not ported to the Rust gateway yet."*
- Every one of the 42 placeholder pages has **no backend** in this fork. The 34 real
  pages are: `home, endpoints, apikeys, providers, combos, combostudio, quota,
  quotashare, compression, usage, logs, health, runtime, combohealth, utilization,
  compressionstats, providerstats, freetiers, audit, logexport, playground,
  translator, batch, batchfiles, appearance, sidebarsettings, resilience, security,
  embeddedservices, routingtrace, cachehealth, clicode, changelog, settings`.
- Fork `app.css:39-40` hardcodes `--color-primary: #e54d5e` /
  `--color-primary-hover: #c93d4e`. That red is **v3.8.50's** palette, killed
  upstream at `0afbbcb5` ("bridge the OmniRoute tokens to the CI UI Kit … drop the
  grid wallpaper"). The same red is hardcoded in three gradient rules
  (`app.css:118`, `app.css:683`, `app.css:786`) and twice inline in `app.js`
  (`app.js:390`, `app.js:2044`).
- Upstream **v3.8.53 and v3.8.54 use the same base accent**
  (`--ci-color-accent: var(--ci-lime-400)`, `ci-tokens.css:76`). The "Editions"
  copper the user associates with 3.8.53 is an *appearance overlay*
  (`packages/ui-kit/src/ci-editions.css:41` → `#e5ac82`, line 43 →
  `--ci-color-accent-active: #99562f`), present in both versions.
  `git diff v3.8.53 v3.8.54-hotfix.1 -- src/app/globals.css` is **3 added lines**,
  all `--text-color-fd-primary` (a docs-site token, irrelevant here).
- `tests/integration.rs` (`dashboard shell` block, ~line 3455-3517) requires
  `app.css` to keep: `Material Symbols Outlined`, `--fd-sidebar-width: 220px`,
  the literal `#10141e`, `[data-theme="light"]`, `.qs-step`, `.grp-toggle`. It also
  requires `app.js` to keep `buildSidebar(` ≥ 2 occurrences, `function showLogin`,
  `async function api`, `iconAccent`, `dataset.theme`, and a list of chrome ids in
  `index.html`. **None of those depend on nav entries.** The prune is test-safe.

---

## Deliverable 1 — remove all 42 placeholder pages

### D1.1 — the removal list (fixed here, worker applies it)

Remove these **42 page ids** from `NAV`, and remove the same ids from the
`upstreamPlaceholder` registration array (`app.js:4306-4312`):

```
a2a              acpagents        agentbridge      agentskills
analyticsevals   analyticssearch  apiendpoints     audita2a
auditmcp         chaos            cliagents        cloudagents
conductor        conversations    costs            costsbudget
costspricing     discovery        freeproviderrankings
gamificationadmin leaderboard     logsconsole      logsproxy
logstimeline     mcp              media            memory
omniskills       orchestration    plugins          profile
proxy            searchtools      settingsaccesstokens
settingsadvanced settingsai       settingscache    settingsfeatureflags
settingsmodalitybridge settingsrouting tokens      webhooks
```

Rationale per group (so review is one glance, not 42 judgements):

| group | ids | why |
|---|---|---|
| pricing / gamification | `costs`, `costspricing`, `costsbudget`, `freeproviderrankings`, `leaderboard`, `profile`, `tokens`, `gamificationadmin` | user: "I don't really care about pricing… I only really care about the in-built free providers" |
| agent frameworks not ported | `a2a`, `mcp`, `plugins`, `chaos`, `memory`, `agentskills`, `omniskills`, `orchestration`, `conductor`, `cliagents`, `acpagents`, `cloudagents`, `agentbridge` | no backend module in `src/` |
| settings slices with no handler | `settingsai`, `settingsmodalitybridge`, `settingsrouting`, `settingsadvanced`, `settingsaccesstokens`, `settingsfeatureflags`, `settingscache` | `/v1/settings` exposes none of these; see `src/server/models.rs:1268` |
| logging/observability with no endpoint | `logsproxy`, `logsconsole`, `logstimeline`, `conversations`, `auditmcp`, `audita2a` | only `/v1/logs` and `/v1/audit`-equivalent exist |
| integration stubs | `webhooks`, `apiendpoints`, `searchtools`, `analyticssearch`, `analyticsevals`, `discovery`, `media`, `proxy` | no routes in `src/server/mod.rs` |

Keep all 34 real pages and their nav entries untouched. Nav entries that *share* a
page id with an implemented page stay (e.g. `activity`→`logs`, `traffic-inspector`→
`logs`, `context-*`→`compression`, `radar`→`routingtrace`, `settings-resilience`→
`resilience`, `settings-security`→`security`, `costs-free-tiers`→`freetiers`).

### D1.2 — after the prune, delete the placeholder machinery

Once no page id needs it:

1. Delete the `upstreamPlaceholder(p)` function (`app.js:4283-4303`).
2. Delete its registration array + `.forEach` (`app.js:4306-4312`).
3. Delete the `T('common.upstreamPlaceholder')` info-strip that lives inline in
   another page body at `app.js:2432` **only if** that page is itself removed;
   otherwise leave it.

### D1.3 — clean up dangling references

1. Orphan group captions: if a `{ title: '…', grp: true }` item is left with zero
   siblings after removal, delete it. Expected: delete the `Gamification` caption
   (`app.js:211`) and the whole `Other Features` section (`app.js:210-216`) — every
   item in it is on the removal list.
2. Remove the whole `Agentic Features` section (`app.js:201-209`) — all seven of its
   items are on the removal list.
3. **Keep the `Costs` section** (`app.js:171-178`): `costs-free-tiers` → `freetiers`
   survives (there is a real `/v1/free-tiers` handler, `src/server/mod.rs:92`). The
   other four items in that section go; the section keeps exactly one entry.
4. `data-goto="<removed page>"` cross-links: after the edit,
   `grep -n 'data-goto' src/server/dashboard_assets/app.js` must contain no id from
   the removal list. Exactly one such link exists today: the **`data-goto="costs"`
   quick-link button in the Combos page body** (`app.js:2426`). Delete that button.
   Home's quick-start cards (`app.js:380-400`) link to `providers`, `combos`,
   `playground`, `logs` — all implemented, leave them.
5. Locale files (`src/server/dashboard_assets/locales/*.json`): **do not edit**.
   Orphan `sidebar.*` keys are harmless and removing them risks i18n regressions.

### D1.4 — do not use the hide-toggle as the fix

`app.js:244-254` implements `omniroute_hidden_nav` (a localStorage per-user hide
list). Pre-populating it is **not** an acceptable implementation — hiding is a user
preference; removal is the code change that makes the nav match the binary.

### D1.5 — test that locks the prune

Append to the existing dashboard-shell test in `tests/integration.rs` (the block
that already fetched `js` from `/dashboard/app.js`):

```rust
// sidebar prune: unimplemented subsystems must not appear as nav entries.
// Each id below pointed at an upstreamPlaceholder() page with no backend.
for gone in [
    "a2a", "acpagents", "agentbridge", "agentskills", "analyticsevals",
    "analyticssearch", "apiendpoints", "audita2a", "auditmcp", "chaos",
    "cliagents", "cloudagents", "conductor", "conversations", "costs",
    "costsbudget", "costspricing", "discovery", "freeproviderrankings",
    "gamificationadmin", "leaderboard", "logsconsole", "logsproxy",
    "logstimeline", "mcp", "media", "memory", "omniskills", "orchestration",
    "plugins", "profile", "proxy", "searchtools", "settingsaccesstokens",
    "settingsadvanced", "settingsai", "settingscache", "settingsfeatureflags",
    "settingsmodalitybridge", "settingsrouting", "tokens", "webhooks",
] {
    assert!(
        !js.contains(&format!("p: '{gone}'")),
        "pruned page still listed in NAV: {gone}"
    );
}
assert!(
    !js.contains("upstreamPlaceholder"),
    "placeholder page machinery removed with the last placeholder page"
);
```

The worker cannot run cargo; CI runs it. `node --check` covers syntax locally.

---

## Deliverable 2 — palette: Editions copper, one source of truth

### D2.1 — tokens in `app.css` `:root`

Current (`app.css:39-42`):
```
--color-primary: #e54d5e;
--color-primary-hover: #c93d4e;
--color-accent: #6366f1;
--color-accent-hover: #8b5cf6;
```

Replace with:
```
/* Editions copper — packages/ui-kit/src/ci-editions.css:41,43 @ v3.8.54-hotfix.1 */
--color-primary: #e5ac82;
--color-primary-hover: #99562f;
--color-primary-ink: #2a1a10;   /* dark ink on copper ≈ 6.9:1 */
--color-accent: #6366f1;
--color-accent-hover: #8b5cf6;
```

Keep `--color-accent` indigo and `--color-accent-light: #a855f7` — the user asked
only about primary/brand color.

### D2.2 — kill the four hardcoded copies of the red

- `app.css:118` `linear-gradient(135deg, #e54d5e, #c93d4e)`
  → `linear-gradient(135deg, var(--color-primary), var(--color-primary-hover))`
- `app.css:683` `linear-gradient(135deg, #e54d5e, #a855f7)`
  → `linear-gradient(135deg, var(--color-primary), var(--color-accent-light))`
- `app.css:786` `linear-gradient(180deg, #e54d5e, #a855f7)`
  → `linear-gradient(180deg, var(--color-primary), var(--color-accent-light))`
- `app.js:390` inline `'#e54d5e'` in a quick-start `step(…)` call — this value is
  injected into a `style="…"` attribute: use `'var(--color-primary)'`.
- `app.js:2044` the palette array `['#f472b6', '#ef4444', '#22c55e', '#e54d5e']` —
  replace just the last element with `'#e5ac82'`.

### D2.3 — light theme

Inside the existing `html[data-theme="light"] { … }` block (`app.css:418+`) add:
```
--color-primary: #99562f;
--color-primary-hover: #7a4426;
--color-primary-ink: #fdfaf6;
```
Upstream ships the analogous light-mode contrast fix as
`--ci-button-danger-ghost-fg: #a43e3b` (`ci-editions.css:76`).

### D2.4 — what this wave does NOT do

"UI/UX of 3.8.54" = the ui-kit component delta between 3.8.53 and 3.8.54:
18 files, +797/−83 in `packages/ui-kit/src` (`notification-card.tsx` +61 new,
`notification-feed.tsx` +92 new, `progress.tsx` +148, `table.tsx` +106,
`sticky-region.tsx` +95 new, `number-ticker.tsx` +65, `ci-ui.css` +218, plus
`button/slider/stat/table-loading/data-table/onboarding-patterns/brand-loader`).
Porting those into the fork's single-file `app.js` is a **separate multi-day
wave** (`wave-uiux`, not written yet). This wave ships the palette only. Do not
start the component port here.

---

## Deliverable 3 — verification (worker must run and paste output)

1. `node --check src/server/dashboard_assets/app.js` → exit 0.
2. `grep -c "{ id: '" src/server/dashboard_assets/app.js` → record the number
   (expected **52**; 94 − 42, because each of the 42 removal ids has exactly one
   nav entry today).
3. `grep -n 'e54d5e\|c93d4e' src/server/dashboard_assets/app.{css,js}` → **0 hits**.
4. `grep -c 'upstreamPlaceholder' src/server/dashboard_assets/app.js` → **0**.
5. For each of the six mandated CSS literals, `grep -c` in `app.css` → ≥1:
   `Material Symbols Outlined`, `--fd-sidebar-width: 220px`, `#10141e`,
   `[data-theme="light"]`, `.qs-step`, `.grp-toggle`.
6. `grep -n 'data-goto' src/server/dashboard_assets/app.js` → no removed page id.
7. `git status --porcelain` → only `app.js`, `app.css`, `tests/integration.rs`.
8. **Do not commit.** Hermes reviews, runs `git diff --check`, and commits
   `feat(dashboard): prune placeholder pages and adopt the Editions copper accent`.

---

## Out of scope

- Any `src/*.rs` file. Any route or handler.
- `Cargo.toml` / `Cargo.lock`.
- Locale JSON.
- `src/opencode_free_assets/` (that lane is scheduled for deletion in the provider
  prune wave; touching it here would create a conflict).
- The ui-kit component port (D2.4).
- Any push. DECISION 2 (HOLD) stands.

---

## Upstream citations

| what | path @ ref |
|---|---|
| Editions copper accent | `packages/ui-kit/src/ci-editions.css:41` @ `v3.8.54-hotfix.1` (`#e5ac82`) |
| active/hover tone | same file `:43` (`#99562f`) |
| base accent (both versions) | `packages/ui-kit/src/ci-tokens.css:76` (`var(--ci-lime-400)`) |
| light-mode contrast fix pattern | `packages/ui-kit/src/ci-editions.css:76` (`#a43e3b`) |
| 3.8.53→3.8.54 globals.css delta | 3 added lines, `--text-color-fd-primary` only |
| UI-kit component delta | `git diff --stat v3.8.53 v3.8.54-hotfix.1 -- packages/ui-kit/src` → 18 files, 797+/83− |
| old red retired upstream | `0afbbcb5` in `src/app/globals.css` |
| upstream nav vocabulary | `src/app/(dashboard)/dashboard/**` @ `v3.8.54-hotfix.1` |

---

## Effort

- D1 (42 ids + 3 sections + placeholder machinery + test): **~50 min**, mechanical.
- D2 (5 token/gradient edits + light block): **~20 min**.
- D3 verification: **~10 min**.

About **1 h 20 min** of worker time. No Rust logic, no cargo, no new crates.

## Stop conditions

- `node --check` fails → stop, return the failing line. Do not fix unrelated JS.
- Any mandated CSS literal disappears → stop, return; the edit landed in the wrong
  block.
- Nav entry count does not land on 36 → stop and return the actual count plus the
  list of `{ id: '" lines, before committing anything.
