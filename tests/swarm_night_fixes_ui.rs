// Night swarm UI fixes: combo editor overlap (B2), deep links (B3),
// backup export verify (D-02), save error detail (D-03),
// change-password double POST (D-05), cookie-only logout (D-06).
const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");
const COMBOS_JS: &str = include_str!("../src/server/dashboard_assets/pages/combos.js");
const SETTINGS_JS: &str = include_str!("../src/server/dashboard_assets/pages/settings.js");

#[test]
fn combo_editor_fields_cannot_overlap_their_grid_column() {
    assert!(COMBOS_JS.contains("minmax(min(240px, 100%), 1fr)"));
    assert!(COMBOS_JS.contains(".cb-form-grid > .ui-field { min-width: 0; }"));
    assert!(COMBOS_JS.contains(".cb-form-grid .ui-input { width: 100%; min-width: 0;"));
}

#[test]
fn plausible_deep_links_alias_and_unknown_paths_say_so() {
    for alias in [
        "'/dashboard/usage': 'analytics'",
        "'/dashboard/settings': 'settings-general'",
        "'/dashboard/security': 'settings-security'",
        "'/dashboard/resilience': 'resilience-connections'",
    ] {
        assert!(APP_JS.contains(alias), "missing alias {alias}");
    }
    assert!(APP_JS.contains("return 'notfound';"));
    assert!(APP_JS.contains("PAGES.notfound = {"));
    assert!(APP_JS.contains("No dashboard page at"));
    // The typed URL stays; syncPath must not rewrite it to /home.
    assert!(APP_JS.contains("if (id === 'notfound') return location.pathname"));
}

#[test]
fn backup_export_names_selected_items_that_are_not_in_the_file() {
    // present:false placeholders / history_db:null are missing, not got.
    assert!(APP_JS.contains(
        "backup.files.filter((file) => file.present).map((file) => file.name)"
    ));
    assert!(!APP_JS.contains("name === 'history.db' && !backup.history_db"));
    assert!(APP_JS.contains("not on the gateway yet and not in the file:"));
    assert!(APP_JS.contains("selected for download"));
    assert!(!APP_JS.contains("will be downloaded"));
}

#[test]
fn settings_and_compression_saves_keep_backend_detail() {
    assert!(SETTINGS_JS.contains("await apiDetailed('/v1/settings', {"));
    assert!(APP_JS.contains("await apiDetailed('/v1/compression', {"));
}

#[test]
fn change_password_posts_once_and_logout_is_cookie_only() {
    // api() retries a 401 while the session is valid: wrong current
    // password must go through direct fetch like vault/CORS.
    assert!(!SETTINGS_JS.contains("await api('/v1/auth/change-password'"));
    assert!(SETTINGS_JS.contains("await fetch('/v1/auth/change-password'"));
    // Cookie-only auth: logout sends no Bearer token (the HttpOnly
    // session cookie rides the same-origin fetch) and purges the
    // service-worker cache so shell state does not outlive the session.
    assert!(APP_JS.contains("await fetch('/v1/auth/logout', { method: 'POST' })"));
    assert!(!APP_JS.contains("headers: tok ? { authorization: 'Bearer ' + tok } : {}"));
    assert!(APP_JS.contains("k.startsWith('omniroute-dashboard-')"));
}
