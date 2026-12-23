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
