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
        "Test message",
        "Retest",
        "per-key proxy:",
        "health:",
        "focusProxy:true",
        "List position (no priority set)",
    ] {
        assert!(card.contains(needle), "card missing {needle}");
    }
    assert!(
        !card.contains("Priority within provider"),
        "card position chip must not claim list position is priority"
    );
    assert!(
        !PROVIDERS_JS.contains("copyText(c.id, 'connection ID')}>${c.id}</button>"),
        "full connection UUID must not render as the id chip"
    );
    assert!(
        PROVIDERS_JS.contains("document.getElementById('pv2-proxy')"),
        "egress proxy button must focus the proxy field"
    );
}
