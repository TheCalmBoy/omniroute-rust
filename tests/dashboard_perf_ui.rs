// Regression: boot mounted the landing page 3-4x (registerPage, boot.js
// re-dispatch, setLang, post-auth), refetching every endpoint each time.
// setPage must stay gated until the boot sequence renders once, and GETs
// must share the in-flight/TTL cache between api() and useApi.
const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");
const KIT_JS: &str = include_str!("../src/server/dashboard_assets/ui/kit.js");

#[test]
fn boot_renders_page_exactly_once() {
    assert!(APP_JS.contains("let BOOT_READY = false;"));
    assert!(
        APP_JS.contains("if (!BOOT_READY) { CURRENT_PAGE = id;"),
        "setPage must record the target without rendering before boot"
    );
    let boot = APP_JS
        .split("const authed = await bootAuth();")
        .nth(1)
        .expect("boot sequence exists");
    let ready = boot.find("BOOT_READY = true;").expect("boot flips the gate");
    let render = boot.find("if (signedIn) setPage(CURRENT_PAGE);").expect("boot renders");
    assert!(ready < render, "gate flips before the single boot render");
}

#[test]
fn get_requests_share_dedupe_cache() {
    assert!(APP_JS.contains("window.__apiCache"));
    assert!(APP_JS.contains("if (!isGet) window.__apiCache.clear();"));
    assert!(KIT_JS.contains("window.__apiCache"));
    assert!(
        KIT_JS.contains("nonce === 0"),
        "reload() must bypass the cache read"
    );
}
