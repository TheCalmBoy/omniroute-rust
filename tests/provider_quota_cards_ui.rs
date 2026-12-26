const PROVIDERS_JS: &str =
    include_str!("../src/server/dashboard_assets/pages/providers.js");

#[test]
fn compact_key_quota_and_provider_total() {
    for needle in [
        "api('/v1/quota/usage')",
        "const quotaSection = (c, reserve)",
        "pv2-keyquota",
        "${quotaSection(c, true)}",
        "const summarySection = ()",
        "Total quota",
        "${summarySection()}",
        "seenCred",
        "percent-only",
    ] {
        assert!(PROVIDERS_JS.contains(needle), "missing {needle}");
    }
    assert!(
        !PROVIDERS_JS.contains("quotaChip"),
        "single worst-window chip replaced by compact quota section"
    );
    // Settled provider-detail order: Details, Routing, then upstream
    // quota sum and Accounts, then models. Upstream/accounts at the
    // very top was the Option A mock order, rejected on sight.
    let details = PROVIDERS_JS.find("<${Card} title=\"Details\"").unwrap();
    let routing = PROVIDERS_JS.find("<${Card} title=\"Routing\"").unwrap();
    let total = PROVIDERS_JS.find("${summarySection()}").unwrap();
    let accounts = PROVIDERS_JS.find("title=${'Accounts ' + g.conns.length}").unwrap();
    let models = PROVIDERS_JS.find("title=${'Available models '").unwrap();
    assert!(
        details < routing && routing < total && total < accounts && accounts < models,
        "provider detail order: details < routing < upstream sum < accounts < models"
    );
}

const QUOTA_JS: &str = include_str!("../src/server/dashboard_assets/pages/quota.js");
const DASHBOARD_RS: &str = include_str!("../src/server/dashboard.rs");

#[test]
fn cutoff_is_per_account_in_copy_and_math() {
    // Each account gets its own cutoff. The UI
    // must not sell it as whole-provider, and provider totals must sum
    // eligible accounts (cutoff x accounts), not compare combined hits
    // against one account's cap.
    assert!(!QUOTA_JS.contains("whole provider"), "quota page copy");
    for needle in [
        "Cutoff (requests in the last minute, per account)",
        "Each account gets its own cutoff",
        "g.hits += Number(a.windowHits) || 0;",
        "g.cutoff += cap;",
        "g.cutoffAccounts++",
        "'/account'",
    ] {
        assert!(QUOTA_JS.contains(needle), "quota.js missing {needle}");
    }
    for needle in [
        "q.windowHits += num(a.windowHits); q.cutoff += cap;",
        "q.cutoffAccounts++",
        "${quota.cutoffPerAccount}/account",
    ] {
        assert!(PROVIDERS_JS.contains(needle), "providers.js missing {needle}");
    }
    // Backend severity/hits read the same per-account tracker counter
    // admission enforces, and the payload names the scope.
    for needle in [
        "\"usageScope\": \"account\"",
        "\"cutoffScope\": \"account\"",
        ".used(\n                &connection.provider,",
    ] {
        assert!(DASHBOARD_RS.contains(needle), "dashboard.rs missing {needle}");
    }
}

#[test]
fn cloudflare_upstream_quota_surfaces_on_quota_page() {
    // CF readings live on /v1/quota/upstream, which the quota page
    // never fetched — Cloudflare landed in "No quota reported".
    for needle in [
        "grab('upstream quota readings', '/v1/quota/upstream')",
        "d.upstreamQuota.readings",
        "estimatedRemainingToday",
        "no trusted reading (anchor over 6h old)",
    ] {
        assert!(QUOTA_JS.contains(needle), "quota.js missing {needle}");
    }
}

const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");
const SETTINGS_JS: &str = include_str!("../src/server/dashboard_assets/pages/settings.js");
const SHELL_JS: &str = include_str!("../src/server/dashboard_assets/pages/shell.js");

#[test]
fn only_appearance_and_session_stay_browser_local() {
    // Backend-owned: presets, hidden/pinned nav, dashboard prefs.
    for needle in [
        "window.__backendUi",
        "mutateList('compression_presets'",
        "mutateList('hidden_nav'",
        "Saved on the gateway",
    ] {
        assert!(APP_JS.contains(needle), "app.js missing {needle}");
    }
    assert!(!APP_JS.contains("Stored in this browser only"));
    assert!(!SETTINGS_JS.contains("omniroute_ui_prefs"));
    assert!(SHELL_JS.contains("mutateList('shell_pins'"));
    // Migration reads then removes the old local copies.
    assert!(APP_JS.contains("storeRemove(k)"));
}

const UI_CSS: &str = include_str!("../src/server/dashboard_assets/ui/ui.css");
const KEYS_JS: &str = include_str!("../src/server/dashboard_assets/pages/keys.js");

#[test]
fn armed_confirm_never_overlaps_row_actions() {
    // "Confirm rotate" inside a 30px icon button spilled over the
    // neighbouring actions; armed buttons grow in flow instead.
    assert!(UI_CSS.contains(".ui-armed {"));
    assert!(UI_CSS.contains("width: auto !important"));
    assert!(KEYS_JS.contains(".keys-actions .ui-armed"));
    assert!(KEYS_JS.contains("flex-wrap: wrap"));
}

#[test]
fn no_local_executors_tab_ollama_is_a_normal_provider() {
    assert!(!APP_JS.contains("Local & executors"));
    assert!(!SHELL_JS.contains("Local & executors"));
    // Old deep link lands on Providers, not a dead tab.
    assert!(APP_JS.contains("'/dashboard/providers/services': ['providers', 'main']"));
}

#[test]
fn upstream_quota_is_summary_first_and_card_bars_are_thin() {
    // Pedro 2026-12-20: six identical full upstream rows were a wall.
    // Summary first, per-account only behind an expand toggle.
    for needle in [
        "pv2-summary",
        // Track/fill were inline spans: height was ignored and the
        // fill rendered as a giant pill over the card actions.
        ".pv2-keyquota .track{display:block;height:5px;",
        ".pv2-keyquota .fill{display:block;height:100%;",
        "grid-auto-rows:1fr",
        "track unknown",
        "no reading yet",
        "pv2-dot",
        "pv2-enlabel",
    ] {
        assert!(PROVIDERS_JS.contains(needle), "missing {needle}");
    }
    assert!(
        !PROVIDERS_JS.contains("Show more readings"),
        "upstream readings are expandable, not a paginated wall"
    );
    assert!(
        !PROVIDERS_JS.contains("upstream reading${uqReadings.length"),
        "explanatory wall paragraph removed from summary"
    );
    // Pedro direct: sum only, no per-account upstream rows/expand.
    assert!(!PROVIDERS_JS.contains("Per account ("), "no per-account expand");
    assert!(!PROVIDERS_JS.contains("pv2-uq-line"), "no per-account rows");
}

#[test]
fn failed_test_turns_account_status_red_or_yellow() {
    for needle in [
        "c.last_probe_ok === false",
        "label:'Test failed'",
        "label:'Egress blocked'",
        "const effStatus = (c)",
        // One verdict per account: newest of batch test vs backend
        // probe vs last_error wins; never "test ok" and "Test failed"
        // together, and a stale last_error must not redden the dot
        // after a batch success.
        "const testVerdict = (c)",
        "c.last_probe_at_ms",
        "c.last_error_at_ms",
        "!ignoreStale && c.last_error",
        "st.k === 'ok' && !hasVerdict(c)",
    ] {
        assert!(PROVIDERS_JS.contains(needle), "missing {needle}");
    }
}

#[test]
fn key_info_quota_free_and_cap_show_once() {
    // Key-info style rows (free daily allowance + USD key cap, balance
    // = cap remaining) must show both budgets exactly once: balance
    // never doubles the cap, a capless free key gets no fake $0, an
    // exhausted allowance is 0 (not missing), and a shared credential
    // sums once in the provider header and on the quota tab.
    for needle in [
        "acctRow.freeRequests",
        "name:'free models'",
        "acctRow.limitRemaining",
        "name:'key limit'",
        "w.remaining == null) return",
        "capKey:capSlot ? capSlot.key : null",
        "already shown — adding it again would double the money",
        "seenRows.has(ev.a)",
        "'Free requests today'",
        "qNum(slot, t.rem)",
    ] {
        assert!(PROVIDERS_JS.contains(needle), "providers.js missing {needle}");
    }
    for needle in [
        "a.freeRequests",
        "a.limitRemaining",
        "row.isFreeTier = !!a.isFreeTier",
        "row.sharedBalance = a.balance",
        "balanceCredOwner",
        "rowCapCovers(r, cur)",
        "w.remaining != null && w.limit != null",
        "c.remOnlyCount",
        "'Free requests today'",
        // Balance-only providers are reporting/healthy, not unknown.
        "bal <= 0 ? 'critical' : 'healthy'",
        // Reporting count goes through acctHasRemaining, which
        // includes a shared balance (balance-only = reporting).
        "|| r.balance != null || r.sharedBalance != null;",
        "if (acctHasRemaining(r)) counts.reporting++;",
    ] {
        assert!(QUOTA_JS.contains(needle), "quota.js missing {needle}");
    }
}

const HOME_JS: &str = include_str!("../src/server/dashboard_assets/pages/home.js");

#[test]
fn disabled_or_keyless_rows_do_not_paint_or_sum_quota() {
    // Disabled/keyless accounts cannot spend: their stale windows
    // and balance must not paint health or inflate provider sums.
    // A shared credential still sums once through an eligible
    // sibling, balance ownership included.
    for needle in [
        "const rowEligible = (row) => !acctExcluded(row);",
        "if (!rowEligible(row) || row.severity === 'disabled') {\n      row.worst = null;",
        "if (!rowEligible(row)) continue;\n        for (const w of row.windows.filter(windowCurrent)) {",
        "if (!rowEligible(r)) continue;\n      if (r.balance == null",
        "const owner = rows.find(rowEligible) || rows[0];",
        "prevOwner.sharedBalance = prevOwner.balance;",
        "balanceCredOwner.set(a.credential, row);",
        "g.rows.filter((r) => !r.synthetic && rowEligible(r))",
        "const unknownBal = g.rows.filter((r) => rowEligible(r)",
        // Exclusion reads both verdict spellings, disabled rows
        // sort after healthy, and tier/manual-balance lines come
        // from an eligible row only.
        "['disabled', 'no-credential', 'not-connected'].includes(r.providerVerdict)",
        "['disabled', 'no-credential', 'not-connected'].includes(r.verdict)",
        "const SEV_ORDER = { critical: 0, warning: 1, unavailable: 2, unknown: 3, healthy: 4, disabled: 5 };",
        "const tier = (g.rows.find((r) => rowEligible(r)",
        "const manualRow = g.rows.find((r) => rowEligible(r)",
    ] {
        assert!(QUOTA_JS.contains(needle), "quota.js missing {needle}");
    }
}

#[test]
fn expired_windows_do_not_drive_current_quota() {
    // A window whose reset instant already passed is history, not a
    // current reading: it must not drive the provider tile's
    // tightest quota, home's lowest-remaining badge, or the quota
    // page's row health/sums. No reset reported = unknown expiry,
    // stays eligible. Learned windows still never mint health.
    for needle in [
        "const rawReset = w && (w.resetsAtMs ?? w.resetAtMs);",
        "reset > 0 && reset <= Date.now()) return;",
    ] {
        assert!(PROVIDERS_JS.contains(needle), "providers.js missing {needle}");
    }
    for needle in [
        "const windowCurrent = (w) => { const raw = w && (w.resetsAtMs ?? w.resetAtMs);",
        "return !(reset != null && reset > 0 && reset <= Date.now()); };",
        ".filter(windowCurrent)\n    .map((w) => windowDisplay(w).left)",
        "x.windows.filter(windowCurrent).map((w) => {",
        "windows=${a.windows.filter(windowCurrent)}",
        "subWindows.filter((w) => !(w.resets > 0 && w.resets <= Date.now()))",
        // windowDisplay reads the same reset alias, so a
        // resetAtMs-only window still shows its reset time.
        "const resets = w.resetsAtMs ?? w.resetAtMs;",
    ] {
        assert!(HOME_JS.contains(needle), "home.js missing {needle}");
    }
    for needle in [
        "const windowCurrent = (w) => !(w.resetsAtMs > 0 && w.resetsAtMs <= Date.now());",
        "row.windows.filter((w) => !w.learned && windowCurrent(w))",
        "if (sev === 'healthy' && !row.windows.some(windowCurrent)",
        "for (const w of row.windows.filter(windowCurrent)) {",
        "const lines = r.windows.filter(windowCurrent).map(acctLine);",
        "r.windows.some((w) => windowCurrent(w) && isMoneyUnit(w.unit, w.name)",
        // Reporting/learned-only buckets also ignore expired
        // windows, and a money cap only covers the balance
        // while its window is current.
        "const acctHasRemaining = (r) => r.windows.some((w) => windowCurrent(w)",
        "const acctLearnedOnly = (r) => !acctHasRemaining(r)\n    && r.windows.some(windowCurrent);",
        "const capRem = r.windows.find((w) => windowCurrent(w) && isMoneyUnit(w.unit, w.name)",
    ] {
        assert!(QUOTA_JS.contains(needle), "quota.js missing {needle}");
    }
}
