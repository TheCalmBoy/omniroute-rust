const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");
const PROXIES_JS: &str = include_str!("../src/server/dashboard_assets/pages/proxies.js");

#[test]
fn detailed_writes_invalidate_cached_gets() {
    let detailed = APP_JS
        .split("async function apiDetailed")
        .nth(1)
        .expect("apiDetailed exists");
    let clear = detailed
        .find("window.__apiCache.clear()")
        .expect("apiDetailed clears the GET cache on writes");
    let fetch = detailed.find("await fetch").expect("apiDetailed fetches");
    assert!(clear < fetch, "cache clears before the write is sent");
}

#[test]
fn master_switch_is_optimistic_and_refreshes_fresh() {
    assert!(PROXIES_JS.contains("state.masterSaving"));
    assert!(PROXIES_JS.contains("state.proxiesEnabled = wanted;"));
    assert!(PROXIES_JS.contains("await refresh(true);"));
    assert!(PROXIES_JS.contains("api('/v1/proxies', fresh ? { cache: false } : {})"));
}

#[test]
fn proxy_tests_run_bounded_concurrency_with_five_live_hits() {
    assert!(PROXIES_JS.contains("const TEST_HITS_PER_PROXY = 5;"));
    assert!(PROXIES_JS.contains("const TEST_CONCURRENCY = 6;"));
    assert!(PROXIES_JS.contains("state.testAbort.abort()"));
    assert!(PROXIES_JS.contains("for (let hit = 1; hit <= TEST_HITS_PER_PROXY; hit += 1)"));
    assert!(PROXIES_JS.contains("updateTestUi(proxy.id);"));
    assert!(PROXIES_JS.contains("px-test-progress"));
    assert!(PROXIES_JS.contains("'test-cancel'"));
    // Fail fast: a non-ok verdict before any success skips the remaining
    // hits (counted as skipped so progress still completes), while an
    // exit with one ok hit keeps earning all five.
    assert!(PROXIES_JS.contains("!lastHit.ok && !result.hits.some((h) => h.ok)"));
    assert!(PROXIES_JS.contains("state.testRun.skippedHits += TEST_HITS_PER_PROXY - hit;"));
    assert!(PROXIES_JS.contains("remaining hits skipped"));
}

const PROVIDERS_JS: &str = include_str!("../src/server/dashboard_assets/pages/providers.js");

#[test]
fn pool_distribute_uses_the_by_id_endpoint() {
    // The pool checkbox must be live and wired to the server-side
    // distribute endpoint; the stale masked-address "off" copy is gone.
    assert!(PROVIDERS_JS.contains("api('/v1/proxies/distribute', { method:'POST',"));
    assert!(PROVIDERS_JS.contains("connection_ids: targets.map((c) => c.id), rotate"));
    assert!(!PROVIDERS_JS.contains("Pool distribute is off"));
    assert!(!PROVIDERS_JS.contains("pv2-pool-off"));
    // Manual masked URLs are still refused before anything is written.
    assert!(PROVIDERS_JS.contains("looks masked — paste the full URL"));
    assert!(PROVIDERS_JS.contains("validateManual(urls)"));
}

#[test]
fn proxy_list_batch_and_disable_failed() {
    // Compact grid rows with the ping column, batch selection, the
    // Disable failed button, and greyed disabled rows.
    for needle in [
        "px-row",
        "Ping · ",
        "data-select=",
        "px-select-all",
        "batchBar",
        "'batch-test'",
        "'batch-enable'",
        "'batch-disable'",
        "'batch-delete'",
        "'disable-failed'",
        "Disable failed (",
        "failedProxies",
        "sayUndo",
        ".px-row.disabled",
        "filter: grayscale(.7)",
        "summaryHtml",
        "chain-toggle",
    ] {
        assert!(PROXIES_JS.contains(needle), "missing {needle}");
    }
    // Failed means the record failed its probe — gates and chain states
    // are never counted as failed for Disable failed.
    assert!(PROXIES_JS.contains("const isFailed = (p) => !!p.enabled && effectiveState(p) === 'failed';"));
}
