//! Roxy cycle 5 R30-D source guards.
const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");
const INDEX_HTML: &str = include_str!("../src/server/dashboard_assets/index.html");
const SHELL_JS: &str = include_str!("../src/server/dashboard_assets/pages/shell.js");
const QUOTA_JS: &str = include_str!("../src/server/dashboard_assets/pages/quota.js");
const OBS_JS: &str = include_str!("../src/server/dashboard_assets/pages/observability.js");

#[test]
fn quick_nav_is_real_button_and_health_has_text() {
    assert!(INDEX_HTML.contains("<button") && INDEX_HTML.contains("quick-nav"));
    assert!(INDEX_HTML.contains("health-text"));
    assert!(!SHELL_JS.contains("openLang"));
}

#[test]
fn no_dead_zh_ui() {
    assert!(!APP_JS.contains("detectLocale"));
    assert!(!APP_JS.contains("languages.json"));
    assert!(!APP_JS.contains("Asia/Shanghai"));
}

#[test]
fn quota_disabled_not_healthy() {
    assert!(QUOTA_JS.contains("learned-cooling"));
    assert!(QUOTA_JS.contains("disabled / no credential"));
}

#[test]
fn usage_enabled_keys_not_period() {
    assert!(OBS_JS.contains("API keys enabled now"));
    assert!(OBS_JS.contains("Current setup"));
}

const PROVIDERS_JS: &str = include_str!("../src/server/dashboard_assets/pages/providers.js");
const COMBOS_JS: &str = include_str!("../src/server/dashboard_assets/pages/combos.js");

#[test]
fn b_seam_fields_consumed_defensively() {
    // Unique counts are period usage now; enabled is current state.
    // No cross-fallback inventing one from the other.
    assert!(OBS_JS.contains("API keys used"));
    assert!(OBS_JS.contains("Accounts used"));
    assert!(OBS_JS.contains("unattributedRequests"));
    assert!(OBS_JS.contains("failedEstimatedPromptTokens"));
    assert!(!OBS_JS.contains("s.uniqueProviders : s.uniqueAccounts"));
    assert!(OBS_JS.contains("routableProviders"));
    assert!(OBS_JS.contains("providerModelPairs"));
    // Severity disabled/unavailable authoritative; shared balance once.
    assert!(QUOTA_JS.contains("row.severity === 'unavailable'"));
    assert!(QUOTA_JS.contains("balanceScope === 'provider'"));
    assert!(QUOTA_JS.contains("sharedAccountCount"));
    assert!(QUOTA_JS.contains("cooldownReason"));
    assert!(PROVIDERS_JS.contains("comboUsage"));
    assert!(PROVIDERS_JS.contains("coolingAccounts"));
    // Unknown context is null: falsy-safe, never invented.
    assert!(COMBOS_JS.contains("sel.contextLength ?"));
}

#[test]
fn g30_ui_rows_are_pinned() {
    let home = include_str!("../src/server/dashboard_assets/pages/home.js");
    assert!(
        home.contains("intervalScope === 'provider-model'"),
        "G4-01 pooled ceiling suppressed"
    );
    assert!(home.contains("own ceiling unknown"));
    let obs = include_str!("../src/server/dashboard_assets/pages/observability.js");
    assert!(obs.contains("max-width: 42vw"), "G4-05 logs model width");
    let kit = include_str!("../src/server/dashboard_assets/ui/kit.js");
    assert!(kit.contains("<h1>${title}</h1>"), "G4-06 single h1");
    let shell = include_str!("../src/server/dashboard_assets/pages/shell.js");
    assert!(shell.contains("quick-nav"), "G4-04 palette focus fallback");
    let langs = include_str!("../src/server/dashboard_assets/languages.json");
    assert!(!langs.contains("zh-CN"), "SUP-ZH-1 languages en only");
    assert!(!std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/server/dashboard_assets/locales/zh-CN.json")
        .exists());
}
