const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");
const SW_JS: &str = include_str!("../src/server/dashboard_assets/sw.js");
const PROVIDERS_JS: &str = include_str!("../src/server/dashboard_assets/pages/providers.js");
const HOME_JS: &str = include_str!("../src/server/dashboard_assets/pages/home.js");
const KIT_JS: &str = include_str!("../src/server/dashboard_assets/ui/kit.js");
const TAURI_MAIN: &str = include_str!("../src-tauri/src/main.rs");

#[test]
fn service_worker_allowlists_dashboard_only() {
    assert!(SW_JS.contains("omniroute-dashboard-v152"));
    assert!(SW_JS.contains("url.pathname === \"/dashboard\""));
    assert!(!SW_JS.contains("startsWith(\"/v1/\")"));
    assert!(SW_JS.contains("/dashboard/providers.json"));
    assert!(SW_JS.contains("/dashboard/locales/zh-CN.json"));
    assert!(!SW_JS.contains("fonts/outlined.css"));
}

#[test]
fn session_token_never_stored_in_local_storage() {
    for js in [APP_JS, PROVIDERS_JS, HOME_JS, KIT_JS] {
        assert!(!js.contains("storeSet('omniroute_session'"));
        assert!(!js.contains("localStorage.getItem('omniroute_session')"));
    }
    // Legacy copies are purged on boot.
    assert!(APP_JS.contains("storeRemove('omniroute_session')"));
}

#[test]
fn page_teardown_and_no_write_replay() {
    assert!(APP_JS.contains("__pageCleanups"));
    assert!(APP_JS.contains("runPageCleanups()"));
    assert!(HOME_JS.contains("render(null, host)"));
    assert!(APP_JS.contains("not retried, check before resending"));
}

#[test]
fn tauri_spawn_forces_loopback_and_adopted_stop_latches() {
    assert!(TAURI_MAIN.contains("\"--host\", \"127.0.0.1\""));
    assert!(TAURI_MAIN.contains("adopted_external"));
}

#[test]
fn allow_internal_checkbox_and_configured_label() {
    assert!(PROVIDERS_JS.contains("Allow internal address"));
    assert!(PROVIDERS_JS.contains("body.allowInternal = true"));
    assert!(PROVIDERS_JS.contains("label:'Configured'"));
    assert!(!PROVIDERS_JS.contains("label:'Connected'"));
}

#[test]
fn dead_locales_and_electron_are_gone() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    assert!(!root.join("electron").exists());
    let locales = root.join("src/server/dashboard_assets/locales");
    let mut names: Vec<String> = std::fs::read_dir(&locales)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect();
    names.sort();
    assert_eq!(names, vec!["en.json".to_string(), "zh-CN.json".to_string()]);
}
