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

#[test]
fn test_routing_rows_grow_with_long_skip_reasons() {
    // Fixed-height chain rows let a wrapping skip reason spill over the
    // next candidate (Pedro screenshot, 26 pinned steps). Rows must size
    // to their content and long ids must wrap inside the row.
    assert!(COMBOS_JS.contains(".cs-node { display: grid;"));
    assert!(COMBOS_JS.contains("min-height: 40px; padding: var(--sp-2);"));
    assert!(!COMBOS_JS.contains("gap: var(--sp-2); height: 40px;"));
    assert!(COMBOS_JS.contains(".cs-tmain .ui-small { overflow-wrap: anywhere; }"));
}
