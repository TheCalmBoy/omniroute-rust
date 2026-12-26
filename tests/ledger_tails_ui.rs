const OBSERVABILITY_JS: &str =
    include_str!("../src/server/dashboard_assets/pages/observability.js");
const PROVIDERS_JS: &str = include_str!("../src/server/dashboard_assets/pages/providers.js");
const SETTINGS_JS: &str = include_str!("../src/server/dashboard_assets/pages/settings.js");
const PROXIES_JS: &str = include_str!("../src/server/dashboard_assets/pages/proxies.js");
const SW_JS: &str = include_str!("../src/server/dashboard_assets/sw.js");

#[test]
fn observability_uses_honest_provider_and_error_fields() {
    assert!(OBSERVABILITY_JS.contains("s.uniqueProviders"));
    assert!(OBSERVABILITY_JS.contains("s.errorCount"));
    assert!(!OBSERVABILITY_JS.contains("Failed (fallback count)"));
    assert!(!OBSERVABILITY_JS.contains("Failed rate (fallback count)"));
    assert!(OBSERVABILITY_JS.contains("label: 'Errors'"));
    assert!(OBSERVABILITY_JS.contains("label: 'Error rate'"));
}

#[test]
fn capability_overrides_live_only_in_providers_drawer_with_scope() {
    assert!(PROVIDERS_JS.contains("id=\"pv2-me-scope\""));
    assert!(PROVIDERS_JS.contains("All providers"));
    assert!(PROVIDERS_JS.contains("scope === 'all' ? '*' : dr.provider"));
    assert!(!SETTINGS_JS.contains("Model capability overrides"));
    assert!(!SETTINGS_JS.contains("/v1/model-capability-overrides"));
}

#[test]
fn repaint_swaps_roots_without_outer_html_setter() {
    // Some engines have no outerHTML setter; settings paint() and the
    // proxies ping cell parse into a scratch node and replaceWith.
    assert!(!SETTINGS_JS.contains(".outerHTML"));
    assert!(!PROXIES_JS.contains(".outerHTML"));
    assert!(SETTINGS_JS.contains("page_.replaceWith(fresh)"));
    assert!(PROXIES_JS.contains("cell.replaceWith(tmp.firstElementChild)"));
}

#[test]
fn service_worker_cache_bumped_for_dashboard_changes() {
    assert!(SW_JS.contains("omniroute-dashboard-v163"));
}

const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");
const KEYS_JS: &str = include_str!("../src/server/dashboard_assets/pages/keys.js");
const QUOTA_JS: &str = include_str!("../src/server/dashboard_assets/pages/quota.js");

#[test]
fn ui_audit_top_fixes_stay_fixed() {
    // English-only boot (D-13): no languages.json fetch or LANGSGLOBAL
    // global remains to throw/abort boot.
    assert!(!APP_JS.contains("LANGSGLOBAL"));
    assert!(!APP_JS.contains("languages.json"));
    // Legacy home flash: rich tags stripped, {url} substituted, and
    // boot waits briefly for the home module instead of remounting.
    assert!(APP_JS.contains("legacyHome: true"));
    assert!(APP_JS.contains("replace('{url}', base)"));
    assert!(APP_JS.contains("__homeModuleReady"));
    // Sidebar / palette no-match is a message, not a blank nav.
    assert!(APP_JS.contains("No pages match"));
    // Playground refuses an empty prompt.
    assert!(APP_JS.contains("promptBlank"));
    assert!(APP_JS.contains("Write a prompt first"));
    // Endpoints: a loopback Host is never labelled public.
    assert!(KEYS_JS.contains("pubLoopback"));
    assert!(KEYS_JS.contains("not set"));
    // Quota copy says what the numbers are.
    assert!(!QUOTA_JS.contains("unknown \u{2014} not 0"));
    assert!(QUOTA_JS.contains("no reading yet"));
}

#[test]
fn observability_facet_and_drawer_use_templated_labels() {
    // Legacy rows carry raw resource ids in endpoint/model labels.
    // The client facet grouping and the drawer "Filter to model"
    // must use the templated label (mirroring the server's
    // route_label/model_label) or every file/batch/video/upload id
    // mints its own facet group and the drawer filter matches
    // nothing the facet list shows. Only videos/generations is a
    // literal route; an id that happens to read "generations" on
    // the other resources still templates.
    for needle in [
        "const routeLabel = (s) => {",
        "['batches', 'files', 'videos', 'uploads'].includes(res)",
        "if (res === 'videos' && id === 'generations') return v;",
        "['content', 'cancel', 'parts', 'complete'].includes(suffix)",
        "return prefix + res + '/{id}' + keep;",
        "const modelLabel = (s) => {",
        ": group === 'model' ? modelLabel(modelOf(r))",
        ": routeLabel(endpointOf(r));",
        "model: [modelLabel(modelOf(r))]",
    ] {
        assert!(
            OBSERVABILITY_JS.contains(needle),
            "observability.js missing {needle}"
        );
    }
}

#[test]
fn provider_icon_fallback_covers_glyphs_missing_from_subset() {
    // auto_fix_high/business/cloud_queue have no glyph in the icon
    // subset font, so those providers must take the initials-badge
    // fallback like the older BAD_ICONS entries instead of
    // rendering the raw ligature text.
    for needle in [
        "'auto_fix_high','business','cloud_queue'",
        "BAD_ICONS.has(p.icon)",
    ] {
        assert!(
            PROVIDERS_JS.contains(needle),
            "providers.js missing {needle}"
        );
    }
}

const COMBOS_JS: &str = include_str!("../src/server/dashboard_assets/pages/combos.js");
const HOME_JS: &str = include_str!("../src/server/dashboard_assets/pages/home.js");
const BOOT_JS: &str = include_str!("../src/server/dashboard_assets/ui/boot.js");
const KIT_JS: &str = include_str!("../src/server/dashboard_assets/ui/kit.js");

#[test]
fn dead_dashboard_code_stays_removed() {
    // The dead-code port removed helpers, aliases and data-*
    // hooks with no callers after verifying deadness on the
    // spine. Guard the JS surface (pure CSS deletions are
    // covered by the rendered check, not string guards) so a
    // later merge cannot silently resurrect dead code or drop
    // the live replacements it was confused with.
    for (name, src, gone) in [
        (
            "app.js",
            APP_JS,
            &[
                "provIcon",
                "safeColor",
                "fmtUptime",
                "let modelsCache",
                "const current_page",
                "const modeRadio",
            ][..],
        ),
        (
            "combos.js",
            COMBOS_JS,
            &["stratDesc", "cb-strategy-line"][..],
        ),
        (
            "home.js",
            HOME_JS,
            &[
                "freeRemaining",
                "rosterDenied",
                "rosterVerified",
                "egressExits",
                "laneFree",
            ][..],
        ),
        (
            "keys.js",
            KEYS_JS,
            &["data-ep", "data-n=", "is-dead", "is-confirm"][..],
        ),
        (
            "observability.js",
            OBSERVABILITY_JS,
            &[
                "data-s=",
                "lg-toolbar",
                "lg-export-fmt",
                "lg-status",
                "ua-bar",
            ][..],
        ),
        (
            "providers.js",
            PROVIDERS_JS,
            &[
                "pv2-toolbar",
                ".pv2-cap{",
                ".pv2-cap-grid",
                "pv2-known",
                "pv2-proxybadge",
                "pv2-actspace",
            ][..],
        ),
        (
            "proxies.js",
            PROXIES_JS,
            &["probeCls", "probeState", "const stateCell"][..],
        ),
        (
            "settings.js",
            SETTINGS_JS,
            &[
                "data-sec=\"",
                "sys-toolbar",
                "lb-toolbar",
                "lb3-toolbar",
                "lb3-mono",
            ][..],
        ),
        (
            "boot.js",
            BOOT_JS,
            &["uiSyncBootGuards", "uiEnhanceSelects", "data-value=\""][..],
        ),
        (
            "kit.js",
            KIT_JS,
            &[
                "export const PageHead =",
                "FiltersButton",
                "export const Chip",
                "usePaged",
                "EmptyState",
                "ErrorState",
                "LoadingState",
                "useApiOptional",
            ][..],
        ),
    ] {
        for needle in gone {
            assert!(!src.contains(needle), "{name} regained dead {needle}");
        }
    }
    // Live neighbours the port deliberately kept.
    assert!(BOOT_JS.contains("window.uiCloseDialogs"));
    assert!(KEYS_JS.contains("is-unservable"));
}
