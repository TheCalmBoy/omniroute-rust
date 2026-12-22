const HOME_JS: &str = include_str!("../src/server/dashboard_assets/pages/home.js");
const QUOTA_JS: &str = include_str!("../src/server/dashboard_assets/pages/quota.js");
const KEYS_JS: &str = include_str!("../src/server/dashboard_assets/pages/keys.js");
const OBS_JS: &str = include_str!("../src/server/dashboard_assets/pages/observability.js");
const SHELL_JS: &str = include_str!("../src/server/dashboard_assets/pages/shell.js");
const COMBOS_JS: &str = include_str!("../src/server/dashboard_assets/pages/combos.js");
const BOOT_JS: &str = include_str!("../src/server/dashboard_assets/ui/boot.js");
const EN_JSON: &str = include_str!("../src/server/dashboard_assets/locales/en.json");
const ZH_JSON: &str = include_str!("../src/server/dashboard_assets/locales/zh-CN.json");

#[test]
fn stale_copy_is_gone_from_rest_of_dashboard() {
    for stale in [
        "shown once and cannot be read again",
        "MCP is not part of the Rust build",
        "VS Code token alias",
        "Live cascade",
        "gateway ring",
        "Older gateway",
        "Token savings are not tracked",
        "History writer",
        "semantic cache ${",
        "Provider diversity",
        "serviceTierCard",
    ] {
        for (name, src) in [
            ("home", HOME_JS),
            ("quota", QUOTA_JS),
            ("keys", KEYS_JS),
            ("observability", OBS_JS),
            ("shell", SHELL_JS),
            ("combos", COMBOS_JS),
        ] {
            assert!(!src.contains(stale), "{name} still contains {stale:?}");
        }
    }
    for stale in [
        "\"tipSecure\"",
        "\"keyCreatedNote\"",
        "\"keyOnlyAvailableAtCreation\"",
        "\"mcpNote\"",
        "\"vscodeAlias\"",
        "\"advancedProtocols\"",
    ] {
        assert!(!EN_JSON.contains(stale), "en.json still contains {stale}");
        assert!(!ZH_JSON.contains(stale), "zh-CN.json still contains {stale}");
    }
}

#[test]
fn combo_aliases_map_to_canonical_strategies() {
    // Smart aliases are not offered as separate strategies.
    for offered in [
        "['cache-optimized'",
        "['quota-weighted'",
        "['reset-aware'",
        "['strict-random'",
        "['quota-share'",
    ] {
        assert!(!COMBOS_JS.contains(offered), "alias offered: {offered}");
    }
    // Existing/imported aliases resolve to the backend canonical strategy.
    for mapping in [
        "'cache-optimized': 'smart'",
        "'quota-weighted': 'smart'",
        "'reset-aware': 'smart'",
        "'strict-random': 'random'",
        "'quota-share': 'smart'",
        "strategy: canonicalStrategy(existing && existing.strategy)",
        "canonicalStrategy(raw.strategy)",
    ] {
        assert!(COMBOS_JS.contains(mapping), "missing alias handling: {mapping}");
    }
    assert!(COMBOS_JS.contains("Live routing"));
    assert!(SHELL_JS.contains("Combos · Live routing"));
}

#[test]
fn endpoint_descriptions_only_where_needed() {
    assert!(KEYS_JS.contains("ocr: 'Documents go to the chosen provider.'"));
    assert!(KEYS_JS.contains("batches: 'Pick the provider with the x-omniroute-provider header.'"));
    assert!(!KEYS_JS.contains("chat: 'OpenAI-compatible"));
}

#[test]
fn capability_tags_are_plain() {
    for tag in ["add('Vision')", "add('Reasoning')", "add('PDF')", "add('Tools')"] {
        assert!(BOOT_JS.contains(tag), "missing plain tag {tag}");
    }
    for stale in ["image-in · vision", "audio-out · voice", "add('thinking')"] {
        assert!(!BOOT_JS.contains(stale), "stale tag {stale}");
    }
}

#[test]
fn palette_rows_have_no_subtitles() {
    assert!(!SHELL_JS.contains("shell-pal-sub\">${esc(e.sub)}"));
    // Subtitles stay in the search haystack.
    assert!(SHELL_JS.contains("hay: [l, sub, secTitle"));
}
