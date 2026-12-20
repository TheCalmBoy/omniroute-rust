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
fn proxy_tests_run_sequentially_with_five_live_hits() {
    assert!(PROXIES_JS.contains("const TEST_HITS_PER_PROXY = 5;"));
    assert!(PROXIES_JS.contains("for (const proxy of rows)"));
    assert!(PROXIES_JS.contains("for (let hit = 1; hit <= TEST_HITS_PER_PROXY; hit += 1)"));
    assert!(PROXIES_JS.contains("updateTestUi(proxy.id);"));
    assert!(PROXIES_JS.contains("px-test-progress"));
    assert!(PROXIES_JS.contains("'test-cancel'"));
}
