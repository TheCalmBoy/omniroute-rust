//! Roxy cycle 4 slice D (a11y / backup / errors) source guards.
//! Behavioural proof is the rendered gate; these pin the contracts the
//! audit measured so they cannot silently regress.

const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");
const APP_CSS: &str = include_str!("../src/server/dashboard_assets/app.css");
const UI_CSS: &str = include_str!("../src/server/dashboard_assets/ui/ui.css");
const BOOT_JS: &str = include_str!("../src/server/dashboard_assets/ui/boot.js");
const KEYS_JS: &str = include_str!("../src/server/dashboard_assets/pages/keys.js");
const SETTINGS_JS: &str = include_str!("../src/server/dashboard_assets/pages/settings.js");
const INDEX_HTML: &str = include_str!("../src/server/dashboard_assets/index.html");

#[test]
fn corrupt_backup_restore_is_a_visible_named_error() {
    // Client-side JSON validation + in-place alert, never silence.
    assert!(APP_JS.contains("isn't valid JSON"));
    assert!(APP_JS.contains("Nothing was written."));
    assert!(APP_JS.contains("onRestoreFile().catch("));
    assert!(APP_JS.contains("fileEl.setAttribute('aria-invalid', 'true')"));
}

#[test]
fn restore_confirm_names_snapshot_not_raw_js() {
    // `label` in the click handler resolved to the global i18n helper and
    // stringified its source into the dialog. The name rides the row.
    assert!(APP_JS.contains("data-label=\"${esc(label)}\""));
    assert!(APP_JS.contains("Restore snapshot ${tr.dataset.label || id}"));
    assert!(!APP_JS.contains("Restore snapshot ${label}"));
}

#[test]
fn errors_are_plain_deduped_and_free_of_internals() {
    assert!(APP_JS.contains("Enter your password"));
    assert!(APP_JS.contains("That password didn't match"));
    assert!(APP_JS.contains("Allow local/private addresses"));
    // No HTTP-code suffix appended to a human sentence, no raw JSON body
    // or duplicate toast in the playground error path.
    assert!(!APP_JS.contains("${clean}${named} (HTTP ${status})"));
    assert!(!APP_JS.contains("prim.toast(`HTTP ${r.status}`, false)"));
    assert!(!APP_JS.contains("JSON.stringify(j, null, 2) : rawText"));
    // Identical toasts refresh instead of re-announcing.
    assert!(APP_JS.contains("t.__lastText === text"));
}

#[test]
fn revoke_rotate_and_service_use_verb_dialogs() {
    assert!(KEYS_JS.contains("'Rotate secret'"));
    assert!(KEYS_JS.contains("'Delete key'"));
    assert!(!KEYS_JS.contains("uiArmConfirm(btn, 'Confirm rotate"));
    assert!(!KEYS_JS.contains("uiArmConfirm(btn, 'Confirm delete"));
    assert!(APP_JS.contains("uiConfirmDialog(verb + '?', consequence, verb)"));
    // Safe default: the shared dialog focuses Cancel first.
    assert!(BOOT_JS.contains("initialFocus: '[data-confirm=\"cancel\"]'"));
}

#[test]
fn targets_and_type_meet_the_floor() {
    assert!(UI_CSS.contains("--fs-1: 12px"));
    assert!(UI_CSS.contains(".ui-iconbtn {\n  display: inline-flex;\n  align-items: center;\n  justify-content: center;\n  width: 32px;\n  height: 32px;"));
    assert!(UI_CSS.contains(".ui-btn.sm { height: 32px;"));
    assert!(KEYS_JS.contains(".keys-actions .ui-iconbtn { width: 32px; height: 32px;"));
}

#[test]
fn icon_ligatures_hidden_and_content_tabs_before_service_actions() {
    assert!(BOOT_JS.contains("hideIconLigatures"));
    assert!(BOOT_JS.contains("'.material-symbols-outlined:not([aria-hidden])'"));
    let main = INDEX_HTML.find("id=\"main\"").expect("main");
    let restart = INDEX_HTML.find("id=\"svc-restart\"").expect("restart");
    assert!(main < restart, "content must precede Restart/Stop in DOM");
    assert!(APP_CSS.contains("#app > .sb-actions"));
}

#[test]
fn form_errors_wire_aria_and_focus() {
    assert!(KEYS_JS.contains("aria-describedby=\"kc-name-error\""));
    assert!(KEYS_JS.contains("nameEl.setAttribute('aria-invalid', 'true')"));
    assert!(SETTINGS_JS.contains("el.setAttribute('aria-invalid', 'true')"));
    assert!(SETTINGS_JS.contains("described.add(errId)"));
    assert!(BOOT_JS.contains("aria-invalid=\"true\""));
    assert!(INDEX_HTML.contains("aria-describedby=\"login-hint login-error\""));
}

#[test]
fn settings_dirty_guard_covers_back_reload_and_leaving_clicks() {
    assert!(SETTINGS_JS.contains("window.addEventListener('beforeunload'"));
    assert!(SETTINGS_JS.contains("[data-goto]"));
    // Back/Forward guard lives in app.js popstate handling.
    assert!(APP_JS.contains("Back/Forward must not bypass the unsaved-changes guard."));
}
