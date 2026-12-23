//! GAP6 populated-dashboard honesty: no-op writes, scoped counts,
//! earned green, key attribution, provider identity, and plain copy.

const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");
const APP_CSS: &str = include_str!("../src/server/dashboard_assets/app.css");
const COMBOS_JS: &str = include_str!("../src/server/dashboard_assets/pages/combos.js");
const KEYS_JS: &str = include_str!("../src/server/dashboard_assets/pages/keys.js");
const OBS_JS: &str =
    include_str!("../src/server/dashboard_assets/pages/observability.js");
const PROVIDERS_JS: &str =
    include_str!("../src/server/dashboard_assets/pages/providers.js");
const QUOTA_JS: &str = include_str!("../src/server/dashboard_assets/pages/quota.js");
const SETTINGS_JS: &str =
    include_str!("../src/server/dashboard_assets/pages/settings.js");

#[test]
fn locale_migration_does_not_repatch_the_current_value() {
    // The boot cache is kept forever; migrating 'en' onto a gateway
    // already at 'en' PATCHed (and audited) on every page load.
    assert!(APP_JS.contains("want !== (ui.locale || 'en')"));
    assert!(APP_JS.contains("Never PATCH a value the gateway already holds"));
    // Scalar patches suppress no-ops against the cache too.
    assert!(APP_JS.contains("if (!Object.keys(changed).length) return cache;"));
}

#[test]
fn combo_green_is_earned_not_merely_reachable() {
    assert!(!COMBOS_JS.contains("label: 'Healthy'"));
    assert!(COMBOS_JS.contains("Reachable · failing"));
    assert!(COMBOS_JS.contains("rate < 90"));
}

#[test]
fn provider_title_is_the_slug_not_the_first_account() {
    assert!(PROVIDERS_JS.contains("never whichever"));
    assert!(PROVIDERS_JS.contains("nodes.flatMap"));
    // Tile title button must ellipsize inside the card, not overflow it.
    assert!(PROVIDERS_JS.contains(".pv2-tiletitle{display:block;max-width:100%"));
    // Counts name their scope.
    assert!(PROVIDERS_JS.contains("configured providers"));
    assert!(PROVIDERS_JS.contains("in free catalog"));
}

#[test]
fn quota_cards_are_distinguishable_and_unknown_is_compact() {
    assert!(QUOTA_JS.contains("built-in lane — not a configured provider"));
    assert!(QUOTA_JS.contains("pq-unknown-row"));
    assert!(QUOTA_JS.contains("no quota reading reported"));
    assert!(!QUOTA_JS.contains("font-size: 7.5px"));
}

#[test]
fn key_attribution_absence_is_named_not_dashed() {
    assert!(OBS_JS.contains("no key recorded"));
    assert!(OBS_JS.contains("table scrolls sideways for more columns"));
    assert!(KEYS_JS.contains("not recorded"));
}

#[test]
fn playground_default_avoids_mock_models() {
    assert!(APP_JS.contains("mockish"));
    assert!(APP_JS.contains("'default: ' + pick.id"));
}

#[test]
fn security_posture_is_plain_language() {
    assert!(!SETTINGS_JS.contains("'Login required'"));
    assert!(SETTINGS_JS.contains("Inference is refused: no API key is configured yet"));
    assert!(SETTINGS_JS.contains("Radar · route tracing"));
}

#[test]
fn notfound_offers_back_and_breadcrumb_dedupes() {
    assert!(APP_JS.contains("data-notfound-back"));
    assert!(APP_JS.contains("crumbItem !== crumbHome"));
    // Sidebar subtitles wrap at a readable size instead of ellipsizing.
    assert!(APP_CSS.contains("#sidebar-nav a .txt span"));
    assert!(!APP_CSS.contains("font-size: 10.5px;\n  color: var(--color-text-muted);\n  white-space: nowrap;"));
}
