//! R27 E dashboard slice: quota learned-floor honesty, canonical
//! strategies, English-only, affinity/seed/build surfaces.
const QUOTA_JS: &str = include_str!("../src/server/dashboard_assets/pages/quota.js");
const COMBOS_JS: &str = include_str!("../src/server/dashboard_assets/pages/combos.js");
const SETTINGS_JS: &str = include_str!("../src/server/dashboard_assets/pages/settings.js");
const KEYS_JS: &str = include_str!("../src/server/dashboard_assets/pages/keys.js");
const PROVIDERS_JS: &str = include_str!("../src/server/dashboard_assets/pages/providers.js");
const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");
const INDEX_HTML: &str = include_str!("../src/server/dashboard_assets/index.html");

#[test]
fn learned_floor_is_not_a_limit() {
    assert!(QUOTA_JS.contains("no ceiling known"));
    assert!(QUOTA_JS.contains("limitLower"));
    // Floor keyed by shape (limitLower + null ceiling), not learned flag.
    assert!(
        QUOTA_JS.contains("floorOnly = limitLower != null && limit == null && limitUpper == null")
    );
    assert!(QUOTA_JS.contains("floor not summed"));
    // Combined floor key carries the window kind: per-minute and
    // daily floors for one provider are separate lines, never merged.
    assert!(QUOTA_JS.contains("[bucket, 'learned-floor', w.kind, w.unit]"));
    assert!(!QUOTA_JS.contains("[bucket, 'learned-floor', w.unit]"));
    // Learned windows never mint severity.
    assert!(QUOTA_JS.contains("filter((w) => !w.learned && windowCurrent(w))"));
    assert!(QUOTA_JS.contains("balancingReason"));
    assert!(QUOTA_JS.contains("blocked by estimate"));
}

#[test]
fn strategies_are_canonical_ten() {
    assert!(!COMBOS_JS.contains("['decision', 'Decision'"));
    assert!(COMBOS_JS.contains("decision: 'smart'"));
    assert!(COMBOS_JS.contains("migratedFrom"));
    assert!(SETTINGS_JS.contains(
        "const STRATEGIES = ['priority', 'round-robin', 'weighted', 'random', 'least-used', 'p2c', 'cost-optimized', 'context-optimized', 'lkgp', 'smart'];"
    ));
}

#[test]
fn english_only_and_honest_surfaces() {
    assert!(!INDEX_HTML.contains("lang-selector"));
    assert!(APP_JS.contains("English-only"));
    assert!(KEYS_JS.contains("no priced spend recorded"));
    assert!(KEYS_JS.contains("cost not tracked for"));
    assert!(PROVIDERS_JS.contains("seedLabel"));
    assert!(SETTINGS_JS.contains("provider/model pairs"));
}
