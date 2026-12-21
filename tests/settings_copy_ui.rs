const SETTINGS_JS: &str = include_str!("../src/server/dashboard_assets/pages/settings.js");
const INDEX_HTML: &str = include_str!("../src/server/dashboard_assets/index.html");

#[test]
fn duplicate_settings_are_removed_not_linked() {
    for gone in [
        "Default egress proxy",
        "Preserve system prompt",
        "preserve_system_prompt",
        "Open Compression",
        "Effective modes",
        "enforced on save",
    ] {
        assert!(!SETTINGS_JS.contains(gone), "duplicate copy remains: {gone}");
    }
    // Sticky session window and egress proxy have no other UI home, so
    // Settings is their single home: exactly one field definition each.
    assert_eq!(
        SETTINGS_JS
            .matches("{ key: 'sticky_session_window_seconds'")
            .count(),
        1
    );
    assert_eq!(
        SETTINGS_JS.matches("{ key: 'egress_proxy_url'").count(),
        1
    );
    // API auth status lives on Security only.
    assert_eq!(SETTINGS_JS.matches("Inference auth").count(), 1);
    // Theme and language live in Appearance, with a system option.
    assert!(SETTINGS_JS.contains("<option value=\"system\">System</option>"));
    assert!(SETTINGS_JS.contains("omniroute_theme_pref"));
    assert!(!SETTINGS_JS.contains("{ key: 'theme'"));
    assert!(!SETTINGS_JS.contains("{ key: 'locale'"));
}

#[test]
fn redaction_defaults_and_cors_ui_match_the_backend() {
    assert!(SETTINGS_JS.contains("restore_tool_args: d.redaction.restore_tool_args !== false"));
    assert!(SETTINGS_JS.contains("value=${(cfg && cfg.label_style) || 'generic'}"));
    assert!(SETTINGS_JS.contains("Allowed browser origins"));
    assert!(SETTINGS_JS.contains("cors_allowed_origins: corsOrigins"));
    assert!(SETTINGS_JS.contains("current_password: pass"));
    assert!(SETTINGS_JS.contains("sys-cors-pass"));
}

#[test]
fn index_title_and_password_banner_are_plain() {
    assert!(INDEX_HTML.contains("<title>OmniRoute</title>"));
    assert!(!INDEX_HTML.contains("CHANGEME"));
}
