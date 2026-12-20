const PROVIDERS_JS: &str =
    include_str!("../src/server/dashboard_assets/pages/providers.js");
const KIT_JS: &str = include_str!("../src/server/dashboard_assets/ui/kit.js");

#[test]
fn model_sync_shows_busy_state_and_surfaces_errors() {
    // Re-entry guard: spamming Sync must not queue a refresh storm,
    // and a blocked action says so instead of silently no-oping.
    assert!(PROVIDERS_JS.contains("if (busyRef.current) {"));
    assert!(PROVIDERS_JS.contains("that action was not run"));
    // Available-models Sync disables and relabels while running; it syncs
    // once through the first account in priority order (provider-level
    // catalog) and surfaces the failure detail instead of ignoring it.
    assert!(PROVIDERS_JS.contains("disabled=${!g.conns.length || b === 'sync'}"));
    assert!(PROVIDERS_JS.contains("b === 'sync' ? 'Syncing…' : 'Sync'"));
    assert!(PROVIDERS_JS.contains("firstConn && c.id === firstConn.id"));
    assert!(PROVIDERS_JS.contains("((r && r.detail) || 'Sync failed')"));
    assert!(!PROVIDERS_JS.contains("say('Sync requested')"));
    // First-account and drawer sync buttons share the busy state.
    assert!(PROVIDERS_JS.contains("disabled=${b === 'sync'}"));
    assert!(PROVIDERS_JS.contains("disabled=${busy === 'sync'}"));
    assert!(KIT_JS.contains("disabled=${!!disabled}"));
}
