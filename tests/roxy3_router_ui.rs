//! Roxy3 slice A: router/fetch honesty guards.
//!
//! The behavioural proof is the rendered gate (synthetic fixture,
//! desktop + mobile); these tests pin the structural invariants that
//! gate exercised so a later edit cannot silently reintroduce them:
//! cleanup consumption order, exact deep-link matching, the shared
//! error-envelope contract, one toast owner, and explicit login
//! lockout units.

const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");
const BOOT_JS: &str = include_str!("../src/server/dashboard_assets/ui/boot.js");
const KIT_JS: &str = include_str!("../src/server/dashboard_assets/ui/kit.js");

fn pos(haystack: &str, needle: &str) -> usize {
    haystack
        .find(needle)
        .unwrap_or_else(|| panic!("missing {needle:?}"))
}

#[test]
fn cleanups_only_run_on_real_navigation() {
    // Inside setPage, the BOOT_READY and page-exists early returns must
    // come before runPageCleanups(): a non-navigating call must not
    // consume the current page's teardown.
    let set_page = &APP_JS[pos(APP_JS, "function setPage(")..];
    let boot_guard = pos(set_page, "if (!BOOT_READY)");
    let page_guard = pos(set_page, "if (!p) return;");
    let cleanups = pos(set_page, "runPageCleanups();");
    assert!(boot_guard < cleanups, "cleanups run before BOOT_READY guard");
    assert!(page_guard < cleanups, "cleanups run before page-exists guard");
    // Classic-page teardown is registered, not leaked per visit.
    assert!(APP_JS.contains("formEditAbort.abort()"));
    assert!(APP_JS.contains("window.__pageCleanups.push(() => clearInterval(poll))"));
    assert!(APP_JS.contains("window.__pageCleanups.push(stopHomePolling)"));
    // Body-appended overlays close on navigation.
    assert!(BOOT_JS.contains("window.uiCloseDialogs"));
    assert!(APP_JS.contains("window.uiCloseDialogs()"));
    // Custom-select observers are disconnected once detached.
    assert!(BOOT_JS.contains("entry.observer.disconnect()"));
}

#[test]
fn body_and_after_errors_replace_with_retry() {
    assert!(APP_JS.contains("function renderPageError("));
    assert!(APP_JS.contains("data-page-retry"));
    // The old append-under-skeleton boundary is gone.
    assert!(!APP_JS.contains("insertAdjacentHTML('beforeend',\n        '<div class=\"ui-error\""));
    // body() is inside the boundary.
    let set_page = &APP_JS[pos(APP_JS, "function setPage(")..];
    assert!(pos(set_page, "try {") < pos(set_page, "p.body()"));
}

#[test]
fn error_envelope_contract_is_shared() {
    // 200-with-{error} throws in api(), apiDetailed() and kit useApi(),
    // while a data payload carrying an error field still resolves
    // (envelope check is key-shape based, not presence based).
    assert!(APP_JS.contains("const errorEnvelope = (j) => {"));
    assert!(APP_JS.contains("window.errorEnvelope = errorEnvelope;"));
    assert!(APP_JS.contains("window.errorDetailFrom = errorDetailFrom;"));
    assert_eq!(APP_JS.matches("errorEnvelope(j)").count(), 2);
    assert!(KIT_JS.contains("window.errorEnvelope(j)"));
    assert!(KIT_JS.contains("window.errorDetailFrom(j, r.status)"));
    // Kit no longer discards the server reason.
    assert!(!KIT_JS.contains("throw new Error(`${r.status} ${r.statusText}`);"));
}

#[test]
fn fetch_deadline_covers_body_and_caller_signal() {
    // fetchTimed combines the caller signal with the deadline instead of
    // dropping the deadline when a signal is supplied, and does not
    // clear the timer when headers arrive.
    assert!(!APP_JS.contains("if (typeof AbortController === 'undefined' || opts.signal)"));
    assert!(!APP_JS.contains(".finally(() => clearTimeout(timer))"));
    // Shared GETs are detached from any one caller's signal.
    assert!(APP_JS.contains("const { signal, ...detached } = opts;"));
    // 401-on-write keeps the server detail.
    assert!(APP_JS.contains("' — not retried, check before resending.'"));
    assert!(APP_JS.contains("errorDetailFrom(first.j, 401)"));
}

#[test]
fn one_toast_owner_no_role_flip() {
    // app.js toast() is the owner; boot uiToast delegates.
    assert!(BOOT_JS.contains("window.toast(msg, ok)"));
    assert!(!BOOT_JS.contains("let toastTimer"));
    // #toast carries no flipping role; live regions announce.
    assert!(!APP_JS.contains("t.setAttribute('role'"));
    assert!(APP_JS.contains("t.removeAttribute('role')"));
    assert!(APP_JS.contains("toastLiveRegion(ok ? 'polite' : 'assertive')"));
}

#[test]
fn deep_links_are_exact_and_tabs_validated() {
    // No prefix fallback landing typo'd subpaths on the parent page;
    // provider detail is the one legitimate sub-route.
    assert!(!APP_JS.contains("clean.startsWith(p + '/')"));
    assert!(APP_JS.contains(r"/^\/dashboard\/providers\/[^/]+$/"));
    // ?tab= is validated against the tabs the page actually has.
    assert!(APP_JS.contains("function validTabFor(pageId, tab)"));
    assert!(APP_JS.contains("validTabFor('quota', tabParam)"));
    assert!(APP_JS.contains("const staleTab ="));
    // Modifier/middle clicks open a new tab instead of being hijacked.
    assert!(APP_JS.contains("e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0"));
}

#[test]
fn login_lockout_units_are_explicit() {
    // No magnitude guessing: 10800s must not render as 11s.
    assert!(!APP_JS.contains("wait > 10000"));
    assert!(APP_JS.contains("const loginWaitSeconds = async (r) => {"));
    assert!(APP_JS.contains("o.retryAfterMs ?? o.retry_after_ms"));
    // One writer of the disabled state.
    assert!(APP_JS.contains("finally { loginBusy = false; paintLoginLock(); }"));
    assert!(!APP_JS.contains("finally { if (Date.now() >= loginLockUntil)"));
}
