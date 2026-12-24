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
    assert!(OBSERVABILITY_JS.contains("label: 'Errors'"));
    assert!(OBSERVABILITY_JS.contains("label: 'Error rate'"));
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
    assert!(SW_JS.contains("omniroute-dashboard-v157"));
}

const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");
const KEYS_JS: &str = include_str!("../src/server/dashboard_assets/pages/keys.js");
const QUOTA_JS: &str = include_str!("../src/server/dashboard_assets/pages/quota.js");

#[test]
fn ui_audit_top_fixes_stay_fixed() {
    // English-only boot (D-13): no languages.json fetch or LANGSGLOBAL
    // global remains to throw/abort boot.
    assert!(!APP_JS.contains("LANGSGLOBAL"));
    assert!(!APP_JS.contains("languages.json"));
    // Legacy home flash: rich tags stripped, {url} substituted, and
    // boot waits briefly for the home module instead of remounting.
    assert!(APP_JS.contains("legacyHome: true"));
    assert!(APP_JS.contains("replace('{url}', base)"));
    assert!(APP_JS.contains("__homeModuleReady"));
    // Sidebar / palette no-match is a message, not a blank nav.
    assert!(APP_JS.contains("No pages match"));
    // Playground refuses an empty prompt.
    assert!(APP_JS.contains("promptBlank"));
    assert!(APP_JS.contains("Write a prompt first"));
    // Endpoints: a loopback Host is never labelled public.
    assert!(KEYS_JS.contains("pubLoopback"));
    assert!(KEYS_JS.contains("not set"));
    // Quota copy says what the numbers are.
    assert!(!QUOTA_JS.contains("unknown \u{2014} not 0"));
    assert!(QUOTA_JS.contains("no reading yet"));
}
