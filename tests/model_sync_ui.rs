const PROVIDERS_JS: &str =
    include_str!("../src/server/dashboard_assets/pages/providers.js");
const KIT_JS: &str = include_str!("../src/server/dashboard_assets/ui/kit.js");
const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");
const BOOT_JS: &str = include_str!("../src/server/dashboard_assets/ui/boot.js");

#[test]
fn model_sync_shows_busy_state_and_surfaces_errors() {
    // Re-entry guard: spamming Sync must not queue a refresh storm,
    // and a blocked action says so instead of silently no-oping.
    assert!(PROVIDERS_JS.contains("if (busyRef.current) {"));
    assert!(PROVIDERS_JS.contains("that action was not run"));
    // Available-models Sync disables and relabels while running; it syncs
    // once through the first account in priority order (provider-level
    // catalog) and surfaces the failure detail instead of ignoring it.
    assert!(PROVIDERS_JS.contains("disabled=${!g.conns.length || b === 'sync' || !!(mtestRun && mtestRun.running)}"));
    assert!(PROVIDERS_JS.contains("b === 'sync' ? 'Syncing…' : 'Sync'"));
    assert!(PROVIDERS_JS.contains("firstConn && c.id === firstConn.id"));
    assert!(PROVIDERS_JS.contains("'Sync failed: ' + ((r && r.detail)"));
    assert!(!PROVIDERS_JS.contains("say('Sync requested')"));
    // First-account and drawer sync buttons share the busy state.
    assert!(PROVIDERS_JS.contains("disabled=${b === 'sync'}"));
    assert!(PROVIDERS_JS.contains("disabled=${busy === 'sync'}"));
    assert!(KIT_JS.contains("disabled=${!!disabled}"));
}

#[test]
fn error_toasts_unwrap_raw_upstream_json() {
    // A failed sync/test detail can be the provider's raw JSON envelope
    // ({"errors":[{"code":7001,"message":"..."}]}); the toast must show
    // the human message, never the envelope. Both toast paths and the
    // apiDetailed error extractor route through plainErrorText.
    assert!(APP_JS.contains("const plainErrorText = (v, depth = 0) => {"));
    assert!(APP_JS.contains("arr(o.errors)[0]"));
    assert!(APP_JS.contains("plainErrorText(raw) || 'Something went wrong.'"));
    assert!(APP_JS.contains("const clean = plainErrorText(detail);"));
    assert!(BOOT_JS.contains("plainErrorText(raw)"));
    assert!(!PROVIDERS_JS.contains(": ((r && r.detail) || 'Sync failed')"));
    // A prefixed no-message envelope ("Sync failed: {\"success\":false}")
    // must not fall through to plain text and render verbatim; the
    // composed prefix + generic line is scrubbed and capped as a whole.
    assert!(APP_JS.contains("the provider returned an error with no explanation."));
    assert!(APP_JS.contains("return finish(prefix"));
    assert!(!APP_JS.contains("if (start === 0)"));
}

#[test]
fn key_and_message_tests_are_distinct_and_models_auto_hide_permanent_only() {
    // Key tests never send inference and never pin catalogue models[0]
    // (a retired first model made healthy keys read as broken);
    // message tests let the backend pick the probe model.
    assert!(PROVIDERS_JS.contains("const body = { mode:m };"));
    assert!(PROVIDERS_JS.contains("testConn(c, 'message', m)"));
    assert!(PROVIDERS_JS.contains("testConn(c, 'key')"));
    assert!(!PROVIDERS_JS.contains("arr(meta(c.provider).models)[0]"));
    // Batch account tests are key tests, and say so.
    assert!(PROVIDERS_JS.contains("body: JSON.stringify({ mode:'key' })"));
    assert!(PROVIDERS_JS.contains("Test all keys"));
    assert!(PROVIDERS_JS.contains("no messages sent"));
    // Model tests name the model and run as messages.
    assert!(PROVIDERS_JS.contains("body: JSON.stringify({ mode:'message', model:m, recordVerdict:false })"));
    // Sequential account preflight: dead accounts never test a model,
    // no working account hides nothing, cancel hides nothing.
    assert!(PROVIDERS_JS.contains("const preflightAccount = async (onTry) => {"));
    assert!(PROVIDERS_JS.contains("No working account — "));
    assert!(PROVIDERS_JS.contains("no models tested, nothing hidden"));
    assert!(PROVIDERS_JS.contains("const permanent = run.cancelled ? [] :"));
    assert!(PROVIDERS_JS.contains("Checking account "));
    assert!(PROVIDERS_JS.contains("first working account"));
    assert!(PROVIDERS_JS.contains("Test all models (${modelRows.length} shown)"));
    assert!(PROVIDERS_JS.contains("Auto-hide permanently failed"));
    assert!(PROVIDERS_JS.contains("const [autoHideFailed, setAutoHideFailed] = useState(true);"));
    // Only permanent failures hide; rate-limited/transient/egress/unknown stay.
    assert!(PROVIDERS_JS.contains("results[m].failureClass === 'permanent'"));
    assert!(PROVIDERS_JS.contains("kept visible (rate-limited/transient/egress/unknown)"));
    assert!(PROVIDERS_JS.contains("failureClass:'unknown'"));
    assert!(PROVIDERS_JS.contains("Undo hide (${mtestRun.hiddenCount})"));
    // One verdict per model, newest wins: a single retest writes into
    // the same run the badge/bar read, so a pass after a batch failure
    // flips the tag and counts; an auto-hidden model that now passes
    // is shown again instead of staying hidden behind a pass toast.
    assert!(PROVIDERS_JS.contains("const recordModelResult = (m, result, accountName, restore) =>"));
    assert!(PROVIDERS_JS.contains("recordModelResult(m, result, c.name || c.id);"));
    assert!(PROVIDERS_JS.contains("shown again (was auto-hidden)"));
    // The single test is running:'single' from before preflight, so
    // Test-all/Dismiss/Undo cannot race it; a failed preflight
    // restores the prior verdict instead of a stuck 'testing'.
    assert!(PROVIDERS_JS.contains("phase:testing ? 'single' : 'done'"));
    assert!(PROVIDERS_JS.contains("recordModelResult(m, { state:'testing' }, null);"));
    assert!(PROVIDERS_JS.contains("recordModelResult(m, priorResult, priorAccount || null,"));
    assert!(PROVIDERS_JS.contains("pv2-mtestslot"));
    // No-reading cards surface the upstream reason, not a bare red label.
    assert!(PROVIDERS_JS.contains("const readingError = (c) => {"));
    assert!(PROVIDERS_JS.contains("reading failed: ${rerr}"));
    assert!(PROVIDERS_JS.contains("'No quota reading — ' + rerr"));
}

#[test]
fn cf_model_tags_and_local_base_url_ui() {
    // Kind is stated, never minted: decision/extraction/moderation
    // label as themselves, text input alone is not Chat, and a
    // no-metadata model gets no guessed Chat (inferred).
    assert!(BOOT_JS.contains("decision:'Decision'"));
    assert!(BOOT_JS.contains("extraction:'Extraction'"));
    assert!(BOOT_JS.contains("moderation:'Moderation'"));
    assert!(BOOT_JS.contains("else if (!kind && (has('chat','llm') || outHas('text'))) add('Chat');"));
    assert!(!BOOT_JS.contains("add('Chat', true)"));
    // Cards reserve wrapped-chip height; fail detail wraps, not truncates.
    assert!(PROVIDERS_JS.contains(".pv2-mcard{border:1px solid var(--color-border);border-radius:var(--r-2);padding:var(--sp-2) var(--sp-3);display:flex;flex-direction:column"));
    assert!(PROVIDERS_JS.contains(".pv2-mtestslot .ui-badge{max-width:100%;white-space:normal;overflow-wrap:anywhere"));
    // Tile consumes backend visible-only models[]; no per-account union.
    assert!(PROVIDERS_JS.contains("const modelList = [...new Set(arr(g.p.models).map(String).filter(Boolean))].sort();"));
    assert!(!PROVIDERS_JS.contains("distinct models hidden on at least one account"));
    // Local gateways: base URL upfront + required only when the
    // backend says requiresBaseUrl; isLocal with a default (ollama,
    // LM Studio) must not be forced to retype that default.
    assert!(PROVIDERS_JS.contains(
        "const needsBaseOf = (p) => !!(p && p.requiresBaseUrl === true);"
    ));
    assert!(!PROVIDERS_JS.contains("p.isLocal === true));"));
    assert!(PROVIDERS_JS.contains("Uses the default base URL"));
    assert!(PROVIDERS_JS.contains("Base URL (required — local gateway)"));
    assert!(PROVIDERS_JS.contains("pv2-batch-base"));
    assert!(PROVIDERS_JS.contains("base URL not set"));
    assert!(PROVIDERS_JS.contains("API key (optional)"));
}

#[test]
fn preflight_rejection_cannot_wedge_model_tests() {
    // A rejected preflight (paint throw, malformed verdict) must
    // land in the no-working-account path that resets run state,
    // never leave running:'single'/phase:'preflight' stuck.
    assert!(PROVIDERS_JS.contains("const preflightOrNone = async (onTry) => {"));
    assert!(PROVIDERS_JS.contains("const pre = await preflightOrNone();"));
    assert!(PROVIDERS_JS.contains("const pre = await preflightOrNone((name, i, total) => {"));
    assert!(!PROVIDERS_JS.contains("const pre = await preflightAccount"));
}
