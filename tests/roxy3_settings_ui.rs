//! Roxy3 slice C (rows 6 + 9): language selector keyboard path and
//! settings roundtrip honesty. Static contract checks over the embedded
//! dashboard assets; rendered behaviour is gated separately in a browser
//! (whole-page screenshots, hit-tests, keyboard, console, overflow).

const INDEX_HTML: &str = include_str!("../src/server/dashboard_assets/index.html");
const SETTINGS_JS: &str = include_str!("../src/server/dashboard_assets/pages/settings.js");
const SHELL_JS: &str = include_str!("../src/server/dashboard_assets/pages/shell.js");

#[test]
fn language_trigger_is_a_real_button_and_never_hidden_by_width() {
    assert!(INDEX_HTML.contains("<button type=\"button\" id=\"lang-selector\""));
    assert!(INDEX_HTML.contains("aria-haspopup=\"dialog\""));
    assert!(INDEX_HTML.contains("aria-expanded=\"false\""));
    assert!(!INDEX_HTML.contains("<div id=\"lang-selector\""));
    // Mobile/tablet keep the path: compact, never display:none.
    assert!(!SHELL_JS.contains("#lang-selector { display: none"));
}

#[test]
fn language_dialog_traps_and_returns_focus_without_legacy_modal() {
    assert!(SHELL_JS.contains("id=\"shell-lang-dialog\" role=\"dialog\" aria-modal=\"true\""));
    assert!(SHELL_JS.contains("shell-lang-opt"));
    assert!(SHELL_JS.contains("aria-current"));
    assert!(SHELL_JS.contains("trapTab(e, scrim)"));
    assert!(SHELL_JS.contains("closeLang"));
    // Capture-phase interception replaces app.js's legacy #modal rows.
    assert!(SHELL_JS.contains("t.closest('#lang-selector')"));
    assert!(!SHELL_JS.contains("$('modal')"));
    assert!(!SHELL_JS.contains("getElementById('modal')"));
}

#[test]
fn stranded_settings_fields_are_exposed_per_backend_contract() {
    // preserve_system_prompt stays Compression-only (duplicate rule).
    assert!(!SETTINGS_JS.contains("preserve_system_prompt"));
    for path in [
        "sticky_session_window_seconds",
        "egress_proxy_url",
    ] {
        assert!(SETTINGS_JS.contains(path), "missing stranded field {path}");
    }
    // Maps have no scalar control: read-only counts, named edit path.
    assert!(SETTINGS_JS.contains("Cache groups"));
    assert!(SETTINGS_JS.contains("Provider selection overrides"));
    assert!(SETTINGS_JS.contains("accounts grouped") || SETTINGS_JS.contains("account"));
    assert!(SETTINGS_JS.contains("Edited via the settings API"));
}

#[test]
fn live_groups_badge_and_unfreeze_use_backend_contract() {
    assert!(SETTINGS_JS.contains("live_groups"));
    assert!(SETTINGS_JS.contains("Saved here"));
    assert!(SETTINGS_JS.contains("Inherited"));
    assert!(SETTINGS_JS.contains("Use gateway config again"));
    assert!(SETTINGS_JS.contains("unfreeze_groups: [group]"));
    for group in [
        "compression_defaults",
        "prompt_cache",
        "proxy_defaults",
        "provider_defaults",
        "log_retention",
        "runtime_limits",
    ] {
        assert!(SETTINGS_JS.contains(group), "missing live group {group}");
    }
}

#[test]
fn dirty_guard_and_focus_preserving_repaint_exist() {
    assert!(SETTINGS_JS.contains("beforeunload"));
    assert!(SETTINGS_JS.contains("__omniSettingsDirty"));
    assert!(SETTINGS_JS.contains("__omniSecurityDirty"));
    assert!(SHELL_JS.contains("__omniConfirmLeave"));
    assert!(SETTINGS_JS.contains("captureFocus"));
    assert!(SETTINGS_JS.contains("restoreFocus"));
    // Sticky save bar on the long settings page.
    assert!(SETTINGS_JS.contains("#st-toolbar { position: sticky"));
}

#[test]
fn validation_is_field_level_and_never_silently_rounds() {
    assert!(SETTINGS_JS.contains("aria-invalid"));
    assert!(SETTINGS_JS.contains("must be a whole number"));
    assert!(!SETTINGS_JS.contains("Math.round(n)"));
    assert!(SETTINGS_JS.contains("does not match any combo"));
}

#[test]
fn secondary_failures_are_named_not_empty() {
    for label in [
        "Account cooldowns",
        "Model cooldowns",
        "Gateway stats",
        "Gateway settings",
        "Secret-redaction settings",
        "Settings document (allowed origins)",
    ] {
        assert!(SETTINGS_JS.contains(label), "missing secondary label {label}");
    }
    assert!(SETTINGS_JS.contains("failed to load"));
    assert!(SETTINGS_JS.contains("does not mean none are cooling down"));
    // The named secondary paths no longer fold failures into null.
    assert!(!SETTINGS_JS.contains("api('/v1/resilience/cooldowns').catch(() => null)"));
    assert!(!SETTINGS_JS.contains("api('/v1/stats').catch(() => null)"));
    assert!(!SETTINGS_JS.contains("api('/v1/security/secret-redaction').catch(() => null)"));
}

#[test]
fn default_combo_matches_combo_names_not_managed_ids() {
    // Config combos arrive from /v1/combos/managed as
    // {id: "config:<name>", name: "<name>"}; the playground matches
    // default_combo against plain model ids (the name), so the
    // datalist and save validation must prefer name over id.
    assert!(SETTINGS_JS.contains("(c.name || c.id)"));
    assert!(!SETTINGS_JS.contains("(c.id || c.name)"));
}
