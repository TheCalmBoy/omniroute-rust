const PROVIDERS_JS: &str =
    include_str!("../src/server/dashboard_assets/pages/providers.js");
const KIT_JS: &str = include_str!("../src/server/dashboard_assets/ui/kit.js");

#[test]
fn model_sync_shows_busy_state_and_surfaces_errors() {
    // Re-entry guard: spamming Sync must not queue a refresh storm.
    assert!(PROVIDERS_JS.contains("if (busyRef.current) return;"));
    // Available-models Sync disables and relabels while running, and
    // aggregates per-account results instead of ignoring failures.
    assert!(PROVIDERS_JS.contains("disabled=${!g.conns.length || b === 'syncall'}"));
    assert!(PROVIDERS_JS.contains("b === 'syncall' ? 'Syncing…' : 'Sync'"));
    assert!(PROVIDERS_JS.contains("'Sync failed — ' + errs.join(' · ')"));
    assert!(!PROVIDERS_JS.contains("say('Sync requested')"));
    // Per-account and drawer sync buttons share the busy state.
    assert!(PROVIDERS_JS.contains("disabled=${b === 'sync' || b === 'syncall'}"));
    assert!(PROVIDERS_JS.contains("disabled=${busy === 'sync'}"));
    assert!(KIT_JS.contains("disabled=${!!disabled}"));
}
