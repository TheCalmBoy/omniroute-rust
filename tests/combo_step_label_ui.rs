const COMBOS_JS: &str = include_str!("../src/server/dashboard_assets/pages/combos.js");

#[test]
fn combo_steps_show_short_target_with_full_target_in_tooltip() {
    assert!(COMBOS_JS.contains("function shortTarget(target)"));
    assert!(COMBOS_JS.contains("const stepTitle = (t)"));
    assert!(COMBOS_JS.contains(
        "<code class=\"cb-target\" title=${t.target}>${stepTitle(t)}</code>"
    ));
    assert!(COMBOS_JS.contains(
        "<span class=\"cb-step-target\" title=\"${esc(t.target)}\">${esc(stepTitle(t))}</span>"
    ));
    assert!(!COMBOS_JS.contains("${t.label ? `${t.label} · ` : ''}${t.target}"));
}
