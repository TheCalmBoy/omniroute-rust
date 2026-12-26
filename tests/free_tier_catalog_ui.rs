const SETTINGS_JS: &str = include_str!("../src/server/dashboard_assets/pages/settings.js");
const PROVIDERS_JS: &str = include_str!("../src/server/dashboard_assets/pages/providers.js");
const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");

#[test]
fn free_tier_catalog_hides_connected_and_onboards_in_one_click() {
    assert!(APP_JS.contains("label: 'Free Tier Catalog'"));
    assert!(SETTINGS_JS.contains("title=\"Free Tier Catalog\""));
    assert!(SETTINGS_JS.contains("tiers.filter((t) => !t.connected"));
    assert!(SETTINGS_JS.contains("/onboarding/add"));
    assert!(SETTINGS_JS.contains("height:180px;overflow-y:auto"));
    assert!(!SETTINGS_JS.contains("models.slice(0, 20)"));
}

#[test]
fn catalog_sync_preview_never_auto_applies() {
    // Checking for updates only stages a preview for review. The sole
    // apply call is the explicit Apply update confirmation handler.
    assert_eq!(
        SETTINGS_JS.matches("/v1/free-catalog/sync/apply").count(),
        1
    );
    assert!(SETTINGS_JS.contains("Nothing applies without your review."));
    assert!(!SETTINGS_JS.contains("Catalog updated —"));
}

#[test]
fn providers_search_reaches_free_catalog_and_free_tag_shows() {
    assert!(PROVIDERS_JS.contains("const term = f.q.trim() || q.trim();"));
    assert!(PROVIDERS_JS.contains("hideConnected:true"));
    // Provider-level badge says "Free tier" (paid models stay paid);
    // per-model free verdicts are asserted in provider_quota_cards_ui.
    assert!(PROVIDERS_JS.contains(">Free tier<//>"));
    assert!(PROVIDERS_JS.contains("paid models are still paid"));
}
