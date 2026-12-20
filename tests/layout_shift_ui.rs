const PROVIDERS_JS: &str = include_str!("../src/server/dashboard_assets/pages/providers.js");
const KIT_JS: &str = include_str!("../src/server/dashboard_assets/ui/kit.js");
const APP_CSS: &str = include_str!("../src/server/dashboard_assets/app.css");

#[test]
fn reload_keeps_stale_content_instead_of_skeleton() {
    assert!(PROVIDERS_JS.contains("data.loading && !data.conns.length"));
    assert!(KIT_JS.contains("loading && !(rows && rows.length)"));
    assert!(KIT_JS.contains("data: s.data, error:"));
    assert!(APP_CSS.contains("scrollbar-gutter: stable"));
}

#[test]
fn key_testing_is_sequential_with_live_results() {
    assert!(PROVIDERS_JS.contains("for (let i = 0; i < targets.length; i++)"));
    assert!(PROVIDERS_JS.contains("pending:true"));
    assert!(PROVIDERS_JS.contains(">testing…<//>"));
    assert!(!PROVIDERS_JS.contains("/v1/providers/test-batch"));
}
