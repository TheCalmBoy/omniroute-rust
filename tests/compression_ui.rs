const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");

#[test]
fn rtk_addon_is_a_real_switch_with_visible_state() {
    assert!(
        APP_JS.contains(
            "<label class=\"ui-switch cp-switch\" style=\"margin-top:10px\"><input type=\"checkbox\" id=\"cp-addon-rtk\">"
        ),
        "tool-output add-on must render as a switch, not a bare checkbox"
    );
    assert!(APP_JS.contains("id=\"cp-addon-state\""));
    assert!(APP_JS.contains("st.textContent = addonBox.checked ? 'On' : 'Off'"));
    assert!(APP_JS.contains("Also trim long tool output"));
    for label in [
        "Filler words (Caveman)",
        "Tool output (RTK)",
        "Old history (LRC)",
    ] {
        assert!(APP_JS.contains(label), "engine missing plain label {label}");
    }
}
