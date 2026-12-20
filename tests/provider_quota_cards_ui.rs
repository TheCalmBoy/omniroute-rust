const PROVIDERS_JS: &str =
    include_str!("../src/server/dashboard_assets/pages/providers.js");

#[test]
fn compact_key_quota_and_provider_total() {
    for needle in [
        "api('/v1/quota/usage')",
        "const quotaSection = (c)",
        "pv2-keyquota",
        "${quotaSection(c)}",
        "const summarySection = ()",
        "Upstream quota",
        "${summarySection()}",
        "Sum only",
        "seenCred",
        "percent-only",
    ] {
        assert!(PROVIDERS_JS.contains(needle), "missing {needle}");
    }
    assert!(
        !PROVIDERS_JS.contains("quotaChip"),
        "single worst-window chip replaced by compact quota section"
    );
    let total = PROVIDERS_JS.find("${summarySection()}").unwrap();
    let accounts = PROVIDERS_JS.find("<${Card} title=${'Accounts '").unwrap();
    let details = PROVIDERS_JS.find("<${Card} title=\"Details\"").unwrap();
    assert!(total < accounts && accounts < details,
        "sum summary, then accounts, then details (Option A order)");
    // Sum only: no per-account upstream rows or expand anywhere.
    for gone in ["UpstreamReading", "UpstreamFailures", "Per account", "Show more readings"] {
        assert!(!PROVIDERS_JS.contains(gone), "per-account upstream UI gone: {gone}");
    }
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
