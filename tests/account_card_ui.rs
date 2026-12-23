const PROVIDERS_JS: &str =
    include_str!("../src/server/dashboard_assets/pages/providers.js");

#[test]
fn account_card_matches_row_actions_and_shortens_id() {
    let card = PROVIDERS_JS
        .split("const acctCard")
        .nth(1)
        .expect("account card renderer exists");
    let card = &card[..card.find("const models = arr(p.models)").expect("card ends")];
    for needle in [
        "shortId(c.id)",
        "<${TestSplit} c=${c} />",
        "proxy:",
        "randomProxy(c)",
        "List position (no priority set)",
    ] {
        assert!(card.contains(needle), "card missing {needle}");
    }
    // Pedro split button: the card (and row) render the shared
    // TestSplit helper — main action is the no-message key check,
    // the caret menu holds the only message-sending option.
    for needle in [
        "const TestSplit = ({ c }) =>",
        "onClick=${() => testConn(c, 'key')}>Test key<//>",
        "title=\"Checks auth/quota/models only — sends no message\"",
        "aria-haspopup=\"menu\"",
        "Test with message…<//>",
        "Test key above sends nothing.",
    ] {
        assert!(PROVIDERS_JS.contains(needle), "split test button missing {needle}");
    }
    assert_eq!(
        PROVIDERS_JS.matches("<${TestSplit} c=${c} />").count(),
        2,
        "account card and row both use the split test button"
    );
    assert!(
        !card.contains("Priority within provider"),
        "card position chip must not claim list position is priority"
    );
    assert!(
        !PROVIDERS_JS.contains("copyText(c.id, 'connection ID')}>${c.id}</button>"),
        "full connection UUID must not render as the id chip"
    );
    assert!(!card.contains("per-key proxy"), "label is just proxy");
    assert!(!card.contains("health:"), "health lives in the status tag");
    assert!(!card.contains("models<//>"), "no per-key model count");
    assert!(PROVIDERS_JS.contains("firstConn && c.id === firstConn.id"),
        "only the first key syncs");
    assert!(PROVIDERS_JS.contains(".pv2-acct .pv2-acts{margin-top:auto;border-top:"),
        "card actions pinned in footer row");
}

const SETTINGS_JS: &str = include_str!("../src/server/dashboard_assets/pages/settings.js");

#[test]
fn full_api_keys_are_a_settings_toggle_and_copyable_on_cards() {
    assert!(SETTINGS_JS.contains("show_full_api_keys"), "settings toggle exists");
    assert!(SETTINGS_JS.contains("Show full API keys"), "toggle is labelled");
    assert!(PROVIDERS_JS.contains("c.apiKeyFull"), "card checks the full-key flag");
    assert!(PROVIDERS_JS.contains("title=\"Copy API key\""), "full key is a copy button");
    assert!(
        PROVIDERS_JS.contains("say('Copied API key')"),
        "copy toast must not echo the key"
    );
}

const KEYS_JS: &str = include_str!("../src/server/dashboard_assets/pages/keys.js");

#[test]
fn disabled_keys_are_greyed_out() {
    assert!(PROVIDERS_JS.contains(".pv2-acct.off,.pv2-row.off,.pv2-tile.off{opacity:.55;filter:grayscale(.7)}"));
    assert_eq!(PROVIDERS_JS.matches("(c.enabled ? '' : ' off')").count(), 2);
    assert!(KEYS_JS.contains(".keys-off { opacity: .55; filter: grayscale(.7); }"));
    assert!(KEYS_JS.contains("const dead = !k.enabled")); assert!(KEYS_JS.contains("dead ? 'keys-off' : ''"));
}

#[test]
fn all_disabled_provider_tile_is_greyed_out() {
    // Pedro 2026-12-20: disabled provider cards (every account off)
    // rendered full-brightness; only account cards/rows greyed (#249).
    assert!(PROVIDERS_JS.contains(".pv2-tile.off{opacity:.55;filter:grayscale(.7)}"));
    assert!(PROVIDERS_JS.contains(".pv2-tile.off:hover,.pv2-tile.off:focus-within{opacity:.85;filter:grayscale(.3)}"));
    assert!(PROVIDERS_JS.contains("const allOff = !g.st.ok && !g.st.err && g.st.off > 0;"));
    assert!(PROVIDERS_JS.contains("'pv2-tile pv2-prov-tile' + (allOff ? ' off' : '')"));
}

#[test]
fn upstream_quota_is_compact_and_never_fakes_zero_left() {
    // Pedro 2026-12-20: per-account wall repeating the same explanation,
    // red banner, and "0 of 10,000 · 0% left" for failed refreshes.
    assert!(PROVIDERS_JS.contains("const uqTrusted = (r) => (!!num(r.anchorFetchedAtMs)"));
    // Local-only estimate (analytics refused) is trusted only with
    // real recorded burn today; zero-burn placeholder stays untrusted.
    assert!(PROVIDERS_JS.contains("(r.localOnly && !!r.estimatedFresh)"));
    // Detail is a hoisted function declared after the component's
    // return; a const defined down there is in its temporal dead zone
    // when Detail renders and crashes the upstream quota wall.
    let uq_def = PROVIDERS_JS.find("const uqTrusted").unwrap();
    let detail_publish = PROVIDERS_JS.find("pvLatest.Detail = Detail").unwrap();
    assert!(uq_def < detail_publish, "uqTrusted must be defined before the return");
    assert!(PROVIDERS_JS.contains("const failed = uqReadings.filter((r) => !uqTrusted(r));"));
    // Pedro direct 2026-12-20: sum only. No per-account rows, expand,
    // failure wall, notes or explanation paragraph in upstream quota.
    assert!(PROVIDERS_JS.contains("pv2-summary"));
    assert!(!PROVIDERS_JS.contains("function UpstreamFailures({ rows })"));
    assert!(!PROVIDERS_JS.contains("Per account ("));
    assert_eq!(PROVIDERS_JS.matches("Exhaustion only lowers smart-selection headroom").count(), 0);
    assert!(!PROVIDERS_JS.contains("Last refresh failed: ${r.error} — showing the last good reading"));
    assert!(!PROVIDERS_JS.contains("Estimated remaining <b>"));
}

#[test]
fn account_card_actions_wrap_inside_card_bounds() {
    // Test message/key + switch + label + icon buttons are wider than
    // a 300px card; nowrap pushed them past the card edge.
    // Eli grid polish: 320px cards, footer actions one nowrap row
    // inside bounds (hit-tested rendered), label hidden on narrow.
    assert!(PROVIDERS_JS.contains(".pv2-acct .pv2-acts{margin-top:auto;border-top:1px solid var(--table-cell-border);padding-top:12px;justify-content:flex-start;flex-wrap:wrap;gap:3px;min-width:0;align-items:center}"));
    assert!(PROVIDERS_JS.contains(".pv2-acct .ui-badge{max-width:100%;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;flex:0 0 auto}"));
}

#[test]
fn upstream_readings_feed_compact_and_total_quota() {
    // Cloudflare-style upstream readings are in neither account-quotas
    // nor local usage, so per-account compact quota and the summed
    // provider header were empty for those providers.
    assert!(PROVIDERS_JS.contains("const uq = uqReadings.find((r) => r.connectionId === c.id"));
    assert!(PROVIDERS_JS.contains("if (uq && uqTrusted(uq)) add({ kind:'daily'"));
    assert!(PROVIDERS_JS.contains("remaining:uq.estimatedRemainingToday"));
    // Distinct budgets stay distinct: a local cap (tpd neurons, rpm vs
    // tpm) never merges into the upstream allocation of the same
    // kind/unit; dedupe is within one source class by name+kind+unit.
    assert!(PROVIDERS_JS.contains("const key = [source, w.name, w.kind, w.unit].join('\\u0000');"));
}

#[test]
fn batch_test_has_no_warning_modal_and_drawer_opens_at_end() {
    assert!(!PROVIDERS_JS.contains("Each test sends one upstream request, run one at a time."));
    assert!(PROVIDERS_JS.contains("const [testRun, setTestRun] = useState(null);"));
    assert!(PROVIDERS_JS.contains("testing…"));
    assert!(PROVIDERS_JS.contains("test failed"));
    // Results drawer opens at the end only when no other drawer/modal
    // is open (never clobbers typed input); otherwise the finished-run
    // bar carries View results.
    assert!(PROVIDERS_JS.contains("if (drawerRef.current || onboardRef.current)"));
    assert!(PROVIDERS_JS.contains("View results"));
    assert!(PROVIDERS_JS.contains("cancelled:testCancel.current"));
    // Failures first in the summary.
    assert!(PROVIDERS_JS.contains("${fails.map(trow)}${passes.map(trow)}"));
}

#[test]
fn paid_models_on_free_tier_provider_are_not_free() {
    // Source: provider freeTier flag leaked into per-model badges.
    assert!(!PROVIDERS_JS.contains("p.freeTier || r.meta.free"));
    assert!(!PROVIDERS_JS.contains("provFree"));
    assert!(PROVIDERS_JS.contains("const isFree = (x) => x.free === true;"));
    assert!(PROVIDERS_JS.contains("Free only"));
    assert!(PROVIDERS_JS.contains("Free tier<//>"));
}

#[test]
fn hide_model_is_instant_provider_toggle_no_modal() {
    assert!(!PROVIDERS_JS.contains("accounts?', hide ? 'Hide' : 'Show'"));
    assert!(PROVIDERS_JS.contains("title=${r.hidden ? 'Show model' : 'Hide model'}"));
    // Undo restores the exact prior per-account state, not the
    // inverse toggle (which wiped deliberate partial hides).
    assert!(PROVIDERS_JS.contains("restoreHidden(prior)"));
    assert!(!PROVIDERS_JS.contains("() => setModelHidden(m, !hide)"));
}

#[test]
fn distribute_panel_explains_silent_failure_modes() {
    assert!(PROVIDERS_JS.contains("Master proxy switch is off"));
    assert!(PROVIDERS_JS.contains("masterOff: !!(d && d.proxies_enabled === false)"));
    assert!(PROVIDERS_JS.contains("aria-expanded=${panel === 'proxies'"));
    assert!(PROVIDERS_JS.contains("pv2-distribute-panel"));
    assert!(PROVIDERS_JS.contains("No enabled tunnel proxies in the pool"));
}

#[test]
fn hidden_model_cards_are_greyed_out() {
    assert!(PROVIDERS_JS.contains(".pv2-mcard.is-hidden{border-style:dashed;opacity:.55;filter:grayscale(.7)}"));
    assert!(PROVIDERS_JS.contains(".pv2-mcard.is-hidden:hover,.pv2-mcard.is-hidden:focus-within{opacity:.85;filter:grayscale(.3)}"));
}
