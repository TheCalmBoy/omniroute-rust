const PROVIDERS_JS: &str =
    include_str!("../src/server/dashboard_assets/pages/providers.js");

#[test]
fn compact_key_quota_and_provider_total() {
    for needle in [
        "api('/v1/quota/usage')",
        "const quotaSection = (c)",
        "pv2-keyquota",
        "${quotaSection(c)}",
        "const totalQuotaSection = ()",
        "Total quota",
        "${totalQuotaSection()}",
        "seenCred",
        "percent-only",
    ] {
        assert!(PROVIDERS_JS.contains(needle), "missing {needle}");
    }
    assert!(
        !PROVIDERS_JS.contains("quotaChip"),
        "single worst-window chip replaced by compact quota section"
    );
    let total = PROVIDERS_JS.find("${totalQuotaSection()}").unwrap();
    let details = PROVIDERS_JS.find("<${Card} title=\"Details\"").unwrap();
    assert!(total < details, "total quota sits at top of provider detail");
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
