const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");

#[test]
fn rtk_has_one_control_the_engine_stage_toggle() {
    assert!(!APP_JS.contains("cp-addon-rtk"), "duplicate RTK add-on toggle must stay removed");
    assert!(!APP_JS.contains("Also trim long tool output"));
    assert!(APP_JS.contains("data-engine=\"${esc(mode)}\""));
    for label in ["Filler words (Caveman)", "Tool output (RTK)", "Old history (LRC)"] {
        assert!(APP_JS.contains(label), "engine missing plain label {label}");
    }
    // Backend default is 120 lines (compression config); the old add-on
    // silently seeded 40.
    assert!(APP_JS.contains("Default: 120."));
    assert!(!APP_JS.contains("lines.value = 40"));
}

#[test]
fn preset_cards_are_one_plain_line_without_synthetic_figures() {
    for gone in ["Good for:", "Trade-off:", "fidelity", "% smaller ·", "leaves risky parts"] {
        assert!(!APP_JS.contains(gone), "preset copy still contains {gone}");
    }
    assert!(APP_JS.contains("'Shrinks old history. Recommended.'"));
    assert!(APP_JS.contains("'Shrinks old history, including old assistant messages.'"));
}

#[test]
fn stage_move_buttons_hide_at_the_ends() {
    assert!(APP_JS.contains("${on && stageIdx > 0 ?"), "Earlier must hide on the first stage");
    assert!(
        APP_JS.contains("stageIdx < pipelineOrder.length - 1 ?"),
        "Later must hide on the last stage"
    );
    assert!(!APP_JS.contains("stageIdx === 0 ? 'disabled'"));
}

#[test]
fn preserve_system_prompt_lives_once_in_compression() {
    assert_eq!(APP_JS.matches("id=\"cp-preserve\"").count(), 1);
    assert!(APP_JS.contains("Never compress the system prompt"));
}

#[test]
fn backup_warnings_match_backend_behaviour() {
    assert!(!APP_JS.contains("Snapshots are full backups — secrets and history included"));
    assert!(APP_JS.contains("history_included"));
    assert!(APP_JS.contains(
        "Only enable this to restore a redacted backup. Placeholder secrets are disabled or cleared on restore, and the dashboard password stays locked until reset."
    ));
    assert!(!APP_JS.contains("unless the file you are restoring is a full backup"));
}

#[test]
fn cache_page_has_no_compression_or_semantic_cards() {
    let cache = APP_JS.split("PAGES.cachehealth").nth(1).unwrap();
    let cache = cache.split("PAGES.clicode").next().unwrap();
    for gone in ["semantic", "Semantic", "requestsCompressed", "tokens saved by compression"] {
        assert!(!cache.contains(gone), "cache page still contains {gone}");
    }
}

#[test]
fn built_in_sample_is_generic() {
    assert!(!APP_JS.contains("The dashboard feels slow"));
    assert!(APP_JS.contains("three-day trip to the coast"));
}

#[test]
fn preset_names_the_gateway_rejects_never_poison_migration_or_save() {
    // cleanPresets must drop built-in-named legacy presets like
    // other gateway-rejected entries (local copy kept for
    // recovery), or the one migration PATCH fails forever. The
    // custom-preset save check must reject control/bidi names
    // with a clear message instead of a generic gateway failure;
    // the migration-side ranges are pinned in dashboard.rs.
    for needle in [
        "['off', 'safe', 'balanced', 'strong', 'max'].includes(name.toLowerCase())",
        "Preset names must not contain control characters — pick another",
    ] {
        assert!(APP_JS.contains(needle), "app.js missing {needle}");
    }
    // The save-side check uses the same ranges as cleanPresets:
    // both occurrences of the character class must be present.
    assert_eq!(
        APP_JS
            .matches(r"[\u0000-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]")
            .count(),
        2,
        "control/bidi preset-name check must exist in cleanPresets and in the save handler"
    );
}
