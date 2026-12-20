const OBSERVABILITY_JS: &str =
    include_str!("../src/server/dashboard_assets/pages/observability.js");
const PROVIDERS_JS: &str = include_str!("../src/server/dashboard_assets/pages/providers.js");
const SETTINGS_JS: &str = include_str!("../src/server/dashboard_assets/pages/settings.js");
const SW_JS: &str = include_str!("../src/server/dashboard_assets/sw.js");

#[test]
fn observability_uses_honest_provider_and_error_fields() {
    assert!(OBSERVABILITY_JS.contains("s.uniqueProviders"));
    assert!(OBSERVABILITY_JS.contains("s.errorCount"));
    assert!(!OBSERVABILITY_JS.contains("Failed (fallback count)"));
    assert!(!OBSERVABILITY_JS.contains("Failed rate (fallback count)"));
    assert!(OBSERVABILITY_JS.contains("label: 'Failed'"));
    assert!(OBSERVABILITY_JS.contains("label: 'Failed rate'"));
}

#[test]
fn capability_overrides_live_only_in_providers_drawer_with_scope() {
    assert!(PROVIDERS_JS.contains("id=\"pv2-me-scope\""));
    assert!(PROVIDERS_JS.contains("All providers"));
    assert!(PROVIDERS_JS.contains("scope === 'all' ? '*' : dr.provider"));
    assert!(!SETTINGS_JS.contains("Model capability overrides"));
    assert!(!SETTINGS_JS.contains("/v1/model-capability-overrides"));
}

#[test]
fn service_worker_cache_bumped_for_dashboard_changes() {
    assert!(SW_JS.contains("omniroute-dashboard-v132"));
}
