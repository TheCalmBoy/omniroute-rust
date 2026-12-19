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
