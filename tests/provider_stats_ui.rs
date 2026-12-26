const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");

#[test]
fn provider_stats_after_defines_its_own_pw_helper() {
    // body() and after() are separate closures: a helper defined only in
    // body() is out of scope in after(), so the load-failure branch threw
    // ReferenceError instead of showing the honest unknown-not-empty row.
    let page = APP_JS
        .split("PAGES.providerstats = {")
        .nth(1)
        .expect("providerstats page exists");
    let after = page
        .split("after: async () => {")
        .nth(1)
        .expect("providerstats after() exists");
    let defined = after
        .find("const pw = (k, fb) => T('providerStats.' + k) || fb;")
        .expect("after() defines pw like compressionstats defines aw");
    let used = after
        .find("pw('loadError'")
        .expect("load-failure branch uses pw");
    assert!(
        defined < used,
        "pw must be defined before its use in after()"
    );
}

/// True when a lowercased opening tag carries a real `role` attribute
/// (preceded by whitespace, so `data-role` does not count) whose value is
/// `alert`, allowing `role = 'alert'` / `role=alert` spellings.
fn tag_has_alert_role(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    let mut i = 0;
    while let Some(pos) = tag[i..].find("role") {
        let start = i + pos;
        i = start + 4;
        if start == 0 || !bytes[start - 1].is_ascii_whitespace() {
            continue;
        }
        let mut j = i;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if bytes.get(j) != Some(&b'=') {
            continue;
        }
        j += 1;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if bytes.get(j).is_some_and(|b| *b == b'"' || *b == b'\'') {
            j += 1;
        }
        if tag[j..].starts_with("alert") {
            let after = bytes.get(j + 5);
            if after.is_none()
                || after.is_some_and(|b| *b == b'"' || *b == b'\'' || b.is_ascii_whitespace())
            {
                return true;
            }
        }
    }
    false
}

#[test]
fn load_failure_alerts_do_not_override_table_cell_role() {
    // role="alert" on a <td> replaces its cell semantics (WCAG 1.3.1/4.1.2);
    // the alert belongs on an inner span, as elsewhere in app.js. Guards both
    // the providerstats and compressionstats load-failure rows. The span may
    // share a source line with its <td>, so inspect each <td ...> opening
    // tag itself rather than whole lines.
    // Lowercased once so <TD ROLE=...> spellings are caught too; ASCII
    // lowercasing preserves byte length, so indices stay aligned.
    let lower = APP_JS.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;
    while let Some(pos) = lower[i..].find("<td") {
        let start = i + pos;
        let after_name = start + 3;
        // <tdx...> is a different element; a cell tag ends its name with
        // whitespace or '>'.
        let boundary = bytes
            .get(after_name)
            .is_some_and(|b| *b == b'>' || b.is_ascii_whitespace());
        if !boundary {
            i = after_name;
            continue;
        }
        // Scan to the closing '>' outside quoted attribute values, which
        // can themselves contain '>' (e.g. class="${rate > 90 ? ...}").
        let mut quote = None;
        let mut end = after_name;
        while end < bytes.len() {
            match (quote, bytes[end]) {
                (Some(q), b) if b == q => quote = None,
                (None, b'"' | b'\'') => quote = Some(bytes[end]),
                (None, b'>') => break,
                _ => {}
            }
            end += 1;
        }
        let tag = &lower[start..end.min(lower.len())];
        assert!(
            !tag_has_alert_role(tag),
            "alert role must not sit on a table cell: {tag}"
        );
        i = (end + 1).min(lower.len());
    }
    assert!(APP_JS.contains("<span role=\"alert\">${esc(pw('loadError'"));
    assert!(APP_JS.contains("<span role=\"alert\">${esc(aw('compressionLoadError'"));
}

#[test]
fn combo_recent_consumes_history_error_instead_of_rendering_false_empty() {
    // readLogs falls back to the ring when durable history fails and
    // carries that failure as historyError. The combo-recent caller used
    // to destructure only .logs, so history-fail + empty ring rendered
    // "no requests recorded yet" — a false empty. It must consume
    // historyError and route that case to the existing recent === null
    // alert, while ring rows that do exist still show.
    let page = APP_JS
        .split("PAGES.combohealth = {")
        .nth(1)
        .expect("combohealth page exists");
    let recent = page
        .split("// recent requests for exactly this combo")
        .nth(1)
        .expect("combo recent-requests branch exists")
        .split("const recentLabel")
        .next()
        .expect("combo recent-requests fetch precedes its label");
    assert!(
        recent.contains("const { logs, historyError } = await readLogs("),
        "combo-recent must destructure historyError from readLogs, not only .logs"
    );
    assert!(
        recent.contains("if (historyError && !recent.length) recent = null;"),
        "history failure with no ring rows must become the unknown-not-empty alert"
    );
}

#[test]
fn analytics_load_failures_render_unknown_not_zero_or_empty() {
    // A failed health/stats read is unknown, not zero: the
    // compression cards must dash instead of claiming 0 requests,
    // the engine card must say unavailable when its config read
    // failed, provider stats must not render the empty-history
    // row, and combo recent must show the alert (not "no
    // requests recorded yet") when recent is null.
    for needle in [
        "const healthKnown = !!health;",
        "healthKnown ? compactNum(compressed) : '—'",
        "healthKnown ? compactNum(total) : '—'",
        "healthKnown ? compactNum(saved) : '—'",
        "healthKnown && compressed ?",
        "healthKnown && total ?",
        "obj(cfg).default_mode || (cfg ? '—' : 'unavailable')",
        "rows.innerHTML = !healthKnown",
        "const raw = await api('/v1/stats/providers').catch(() => null);",
        "rowsEl.innerHTML = !raw",
        "recent === null",
        "comboHealthRecentError",
    ] {
        assert!(APP_JS.contains(needle), "app.js missing {needle}");
    }
}
