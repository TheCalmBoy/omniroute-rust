// Regression: Free Tiers -> Open in Providers replaced the Free Tiers
// history entry, so Back skipped it and landed on the tab before it.
// Cross-page navigation must push; the provider search rides the new
// entry, not a mutation of the current one.
const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");
const SETTINGS_JS: &str = include_str!("../src/server/dashboard_assets/pages/settings.js");
const COMBOS_JS: &str = include_str!("../src/server/dashboard_assets/pages/combos.js");
const DASHBOARD_RS: &str = include_str!("../src/server/dashboard.rs");

#[test]
fn open_in_providers_pushes_history() {
    assert!(
        SETTINGS_JS.contains("setPage('providers', { push: true, search: provider })"),
        "Open in Providers must push a new history entry"
    );
    assert!(
        !SETTINGS_JS.contains("u.searchParams.set('search', provider)"),
        "must not mutate the current (Free Tiers) entry with ?search="
    );
    assert!(
        APP_JS.contains("search ?? new URLSearchParams(location.search).get('search')"),
        "syncPath must honour the explicit search on the pushed entry"
    );
    assert!(SETTINGS_JS.contains("setPage('providers', { push: true })"));
    assert!(COMBOS_JS.contains("setPage('combostudio', { push: true })"));
}

#[test]
fn free_tiers_models_are_free_only_and_fully_listed() {
    // Backend filters the synced (paid-included) list to free models.
    assert!(DASHBOARD_RS.contains("fn free_tier_models("));
    // Connected providers: visible models only, catalogue seed excluded
    // so hidden free models cannot leak back in.
    assert!(DASHBOARD_RS.contains(
        "if matching.is_empty() {\n                    &catalog_free\n                } else {\n                    &empty"
    ));
    // UI lists every free model in a fixed-height internally scrolling
    // grid/list instead of truncating with a dead "+N more".
    assert!(SETTINGS_JS.contains("${models.map((m) => html`<li key=${m}>${m}</li>`)}"));
    assert!(!SETTINGS_JS.contains("models.slice(0, 20)"));
    assert!(!SETTINGS_JS.contains("models.slice(0, 12)"));
    assert!(SETTINGS_JS.contains("height:180px;overflow-y:auto"));
    assert!(SETTINGS_JS.contains("overscroll-behavior:contain"));
}
