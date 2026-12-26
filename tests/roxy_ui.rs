const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");
const SW_JS: &str = include_str!("../src/server/dashboard_assets/sw.js");
const PROVIDERS_JS: &str = include_str!("../src/server/dashboard_assets/pages/providers.js");
const HOME_JS: &str = include_str!("../src/server/dashboard_assets/pages/home.js");
const KIT_JS: &str = include_str!("../src/server/dashboard_assets/ui/kit.js");
const TAURI_MAIN: &str = include_str!("../src-tauri/src/main.rs");

#[test]
fn service_worker_allowlists_dashboard_only() {
    assert!(SW_JS.contains("omniroute-dashboard-v163"));
    assert!(SW_JS.contains("url.pathname === \"/dashboard\""));
    assert!(!SW_JS.contains("startsWith(\"/v1/\")"));
    assert!(SW_JS.contains("/dashboard/providers.json"));
    // English-only: the zh pack is no longer precached (backend pack
    // removal is the integration ledger half).
    assert!(!SW_JS.contains("/dashboard/locales/zh-CN.json"));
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
    assert!(PROVIDERS_JS.contains("if (f.allowInternal) body.allowInternal = true"));
    // A donor/setup account's consent never spreads to a new account:
    // blank-base copy takes base/models only, tick is explicit per account.
    assert!(!PROVIDERS_JS.contains("donor.allowInternal"));
    assert!(!PROVIDERS_JS.contains("donor.allow_internal"));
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
    assert_eq!(names, vec!["en.json".to_string()]);
}

const SETTINGS_JS: &str = include_str!("../src/server/dashboard_assets/pages/settings.js");
const QUOTA_JS: &str = include_str!("../src/server/dashboard_assets/pages/quota.js");

#[test]
fn contract_items_2_to_7_ui() {
    // 2 freeLaneAccount toggle, default off, sent only as the contract name.
    assert!(PROVIDERS_JS.contains("Free-lane account"));
    assert!(PROVIDERS_JS.contains("body.freeLaneAccount = f.freeLaneAccount"));
    assert!(PROVIDERS_JS.contains("if (f.freeLaneAccount) body.freeLaneAccount = true"));
    // 3 reset-all sends exactly {all:true}; counts surfaced, never fake 0.
    assert!(SETTINGS_JS.contains("reset({ all: true }"));
    assert!(SETTINGS_JS.contains("gateway returned no count"));
    assert!(QUOTA_JS.contains("gateway returned no count"));
    // 4 snapshot/export flags: redacted default, full only with secrets.
    assert!(APP_JS.contains("&redacted=1"));
    assert!(APP_JS.contains("?redacted=1"));
    assert!(APP_JS.contains("?full=1"));
    // 5 strict-DTO field name kept verbatim beside the message.
    assert!(APP_JS.contains("Check the ${plainField} field and try again."));
    // 6 login lockout 429 disables submit with a countdown.
    assert!(APP_JS.contains("r.status === 429"));
    assert!(APP_JS.contains("loginLockUntil"));
    assert!(APP_JS.contains("Too many failed attempts"));
    // 7 audit actor/ip columns, empty stays an em-dash.
    assert!(SETTINGS_JS.contains("{ key: 'actor', label: 'Actor' }"));
    assert!(SETTINGS_JS.contains("{ key: 'ip', label: 'IP' }"));
    assert!(SETTINGS_JS.contains("r.actor || '—'"));
    assert!(!SETTINGS_JS.contains("Actor/IP are not recorded"));
}

const COMBOS_JS: &str = include_str!("../src/server/dashboard_assets/pages/combos.js");

#[test]
fn roxy3_pct_port_and_strategy_honesty() {
    // success_rate is already 0-100 percent: 1 must render "1%", not "100%".
    assert!(APP_JS.contains("const pctLabel = (v) => { const n = Number(v) || 0; return n.toFixed(1)"));
    assert!(!APP_JS.contains("n <= 1 ? n * 100"));
    // No invented local-gateway example port.
    assert!(!PROVIDERS_JS.contains("127.0.0.1:20128"));
    assert!(PROVIDERS_JS.contains("127.0.0.1:<port>/v1"));
    // Legacy spellings are rejected on write: editor/remap open on the
    // canonical name with a migratedFrom notice, never a silent rewrite.
    assert!(COMBOS_JS.contains("strategy: canonicalStrategy(existing && existing.strategy)"));
    assert!(COMBOS_JS.contains("strategy: canonicalStrategy(parent.strategy)"));
    assert!(COMBOS_JS.contains("migratedFrom"));
    assert!(!COMBOS_JS.contains("['decision', 'Decision'"));
}
