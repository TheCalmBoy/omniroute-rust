//! Roxy3 slice B honesty: home/quota/providers must not present
//! loading, unknown, unprobed, or failed reads as clear/healthy/zero.

const HOME_JS: &str = include_str!("../src/server/dashboard_assets/pages/home.js");
const QUOTA_JS: &str = include_str!("../src/server/dashboard_assets/pages/quota.js");
const PROVIDERS_JS: &str =
    include_str!("../src/server/dashboard_assets/pages/providers.js");

#[test]
fn home_loading_is_not_clear_and_unknown_quota_is_counted() {
    // Attention chip must have a checking state while first loads settle.
    assert!(HOME_JS.contains("attentionLoading"));
    assert!(HOME_JS.contains("checking"));
    // Unknown severity is derived from the backend totals tuple, which
    // has no unknown bucket, and rendered neutrally.
    assert!(HOME_JS.contains("quotaUnknown"));
    assert!(HOME_JS.contains("unknown"));
    // Healthy at zero must not wear the ok tone.
    assert!(!HOME_JS.contains("<${Badge} tone=\"ok\">${fmtExact(quotaSummary.healthy)} healthy</${Badge}>"));
    // The backend quotaStatus reason reaches the page when present.
    assert!(HOME_JS.contains("quotaStatus"));
}

#[test]
fn home_failed_sources_are_unknown_not_zero_or_empty() {
    // Either provider source failing with no rows is unknown for the
    // chip, the empty state, and the in-flight count — never 0/none.
    assert!(HOME_JS.contains(
        "const providerUnknown = !healthRows.length &&\n    (unknownSource(providerStats) || unknownSource(providers));"
    ));
    assert!(HOME_JS.contains("const inFlightUnknown = providerUnknown;"));
    assert!(HOME_JS.contains("inFlightUnknown ? 'in flight unknown'"));
    assert!(!HOME_JS.contains("providerStats.error && providers.error"));
    // Cache/burn/projected come from the history sample, so a failed
    // history load gates them even when dedup data is present.
    assert!(HOME_JS.contains("const historyUnknown = !!history.error && !history.data;"));
    assert!(HOME_JS.contains("const savingsUnknown = !dedup && historyUnknown;"));
    let cache = HOME_JS.split("label=\"Cache read\"").nth(1).unwrap();
    let projected = cache.split("label=\"Projected next 24h\"").nth(1).unwrap();
    assert!(cache.contains("historyUnknown ? '—'"));
    assert!(projected.contains("historyUnknown ? '—'"));
    assert!(!cache.split("label=\"Projected next 24h\"").next().unwrap()
        .contains("savingsUnknown"));
}

#[test]
fn home_errors_keep_the_server_reason() {
    // useHomeApi must not discard the body of a non-OK response.
    assert!(!HOME_JS.contains("throw new Error(`${r.status} ${r.statusText}`)"));
    assert!(HOME_JS.contains("errorDetail"));
}

#[test]
fn providers_say_configured_not_connected() {
    for fake in [
        "' connected'",
        " connected, '",
        "No provider connected yet",
        "Hide connected",
        ">connected<",
    ] {
        assert!(!PROVIDERS_JS.contains(fake), "still says: {fake}");
    }
    assert!(PROVIDERS_JS.contains("configured"));
    // An unprobed account is not "no errors".
    assert!(!PROVIDERS_JS.contains("'no errors reported'"));
    assert!(PROVIDERS_JS.contains("not tested yet"));
}

#[test]
fn quota_polls_refetches_and_stamps_as_of() {
    assert!(QUOTA_JS.contains("setInterval"));
    assert!(QUOTA_JS.contains("asOf"));
    assert!(QUOTA_JS.contains("auto-refresh 30s"));
    // Revisit refetches provider quotas too, not detail alone.
    assert!(!QUOTA_JS.contains("} else { loadDetail(); paint(); }"));
}

#[test]
fn quota_error_bodies_are_not_empty_data() {
    // A 200 {error} body (or a malformed accounts field) is a failure,
    // never an empty account list.
    assert!(QUOTA_JS.contains("quotaErrorBody"));
    assert!(PROVIDERS_JS.contains("errorBody"));
    assert!(QUOTA_JS.contains("No configured providers yet"));
    assert!(!QUOTA_JS.contains("No connected providers yet"));
}

#[test]
fn learned_windows_are_labelled_estimates_or_unknown() {
    // Last-429 provenance (header signal vs unattributed) is rendered.
    assert!(QUOTA_JS.contains("last429Source"));
    assert!(QUOTA_JS.contains("probeClaimed"));
    // No learned data means unknown, never a fake zero limit.
    assert!(QUOTA_JS.contains("not zero"));
    assert!(QUOTA_JS.contains("floor unknown"));
}
