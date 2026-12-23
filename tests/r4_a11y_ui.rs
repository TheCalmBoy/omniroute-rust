//! Roxy cycle 4 slice D (a11y / backup / errors) source guards.
//! Behavioural proof is the rendered gate; these pin the contracts the
//! audit measured so they cannot silently regress.

const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");
const APP_CSS: &str = include_str!("../src/server/dashboard_assets/app.css");
const UI_CSS: &str = include_str!("../src/server/dashboard_assets/ui/ui.css");
const BOOT_JS: &str = include_str!("../src/server/dashboard_assets/ui/boot.js");
const KEYS_JS: &str = include_str!("../src/server/dashboard_assets/pages/keys.js");
const SETTINGS_JS: &str = include_str!("../src/server/dashboard_assets/pages/settings.js");
const PROVIDERS_JS: &str = include_str!("../src/server/dashboard_assets/pages/providers.js");
const OBSERVABILITY_JS: &str =
    include_str!("../src/server/dashboard_assets/pages/observability.js");
const INDEX_HTML: &str = include_str!("../src/server/dashboard_assets/index.html");
const QUOTA_JS: &str = include_str!("../src/server/dashboard_assets/pages/quota.js");

#[test]
fn corrupt_backup_restore_is_a_visible_named_error() {
    // Client-side JSON validation + in-place alert, never silence.
    assert!(APP_JS.contains("isn't valid JSON"));
    assert!(APP_JS.contains("Nothing was written."));
    assert!(APP_JS.contains("onRestoreFile().catch("));
    assert!(APP_JS.contains("fileEl.setAttribute('aria-invalid', 'true')"));
}

#[test]
fn restore_confirm_names_snapshot_not_raw_js() {
    // `label` in the click handler resolved to the global i18n helper and
    // stringified its source into the dialog. The name rides the row.
    assert!(APP_JS.contains("data-label=\"${esc(label)}\""));
    assert!(APP_JS.contains("Restore snapshot ${tr.dataset.label || id}"));
    assert!(!APP_JS.contains("Restore snapshot ${label}"));
}

#[test]
fn errors_are_plain_deduped_and_free_of_internals() {
    assert!(APP_JS.contains("Enter your password"));
    assert!(APP_JS.contains("That password didn't match"));
    assert!(APP_JS.contains("Allow local/private addresses"));
    // No HTTP-code suffix appended to a human sentence, no raw JSON body
    // or duplicate toast in the playground error path.
    assert!(!APP_JS.contains("${clean}${named} (HTTP ${status})"));
    assert!(!APP_JS.contains("prim.toast(`HTTP ${r.status}`, false)"));
    assert!(!APP_JS.contains("JSON.stringify(j, null, 2) : rawText"));
    // Identical toasts refresh instead of re-announcing.
    assert!(APP_JS.contains("t.__lastText === text"));
}

#[test]
fn revoke_rotate_and_service_use_verb_dialogs() {
    assert!(KEYS_JS.contains("'Rotate secret'"));
    assert!(KEYS_JS.contains("'Delete key'"));
    assert!(!KEYS_JS.contains("uiArmConfirm(btn, 'Confirm rotate"));
    assert!(!KEYS_JS.contains("uiArmConfirm(btn, 'Confirm delete"));
    assert!(APP_JS.contains("uiConfirmDialog(verb + '?', consequence, verb)"));
    // Safe default: the shared dialog focuses Cancel first.
    assert!(BOOT_JS.contains("initialFocus: '[data-confirm=\"cancel\"]'"));
}

#[test]
fn targets_and_type_meet_the_floor() {
    assert!(UI_CSS.contains("--fs-1: 12px"));
    assert!(UI_CSS.contains(".ui-iconbtn {\n  display: inline-flex;\n  align-items: center;\n  justify-content: center;\n  width: 32px;\n  height: 32px;"));
    assert!(UI_CSS.contains(".ui-btn.sm { height: 32px;"));
    assert!(KEYS_JS.contains(".keys-actions .ui-iconbtn { width: 32px; height: 32px;"));
}

#[test]
fn icon_ligatures_hidden_and_content_tabs_before_service_actions() {
    assert!(BOOT_JS.contains("hideIconLigatures"));
    assert!(BOOT_JS.contains("'.material-symbols-outlined:not([aria-hidden])'"));
    let main = INDEX_HTML.find("id=\"main\"").expect("main");
    let restart = INDEX_HTML.find("id=\"svc-restart\"").expect("restart");
    assert!(main < restart, "content must precede Restart/Stop in DOM");
    assert!(APP_CSS.contains("#app > .sb-actions"));
}

#[test]
fn form_errors_wire_aria_and_focus() {
    assert!(KEYS_JS.contains("aria-describedby=\"kc-name-error\""));
    assert!(KEYS_JS.contains("nameEl.setAttribute('aria-invalid', 'true')"));
    assert!(SETTINGS_JS.contains("el.setAttribute('aria-invalid', 'true')"));
    assert!(SETTINGS_JS.contains("described.add(errId)"));
    assert!(BOOT_JS.contains("aria-invalid=\"true\""));
    assert!(INDEX_HTML.contains("aria-describedby=\"login-hint login-error\""));
}

#[test]
fn settings_dirty_guard_covers_back_reload_and_leaving_clicks() {
    assert!(SETTINGS_JS.contains("window.addEventListener('beforeunload'"));
    assert!(SETTINGS_JS.contains("[data-goto]"));
    // Back/Forward guard lives in app.js popstate handling.
    assert!(APP_JS.contains("Back/Forward must not bypass the unsaved-changes guard."));
}

#[test]
fn free_lane_ceiling_reads_backend_field_without_invented_cap() {
    // The backend budget field is dailyLimitPerAccount. A missing field
    // means no ceiling is shown — never an invented 200/day cap.
    assert!(PROVIDERS_JS.contains("dailyLimitPerAccount"));
    assert!(!PROVIDERS_JS.contains("?? 200"));
    assert!(!PROVIDERS_JS.contains("??200"));
}

#[test]
fn backup_copy_does_not_claim_a_full_backup() {
    // Snapshot copy must stay honest about what a snapshot contains;
    // it must not promise a full backup with secrets and history.
    assert!(!APP_JS.contains("full backups — secrets and history included"));
}

/// A nav hover is covered in the light theme when a light-scoped override
/// exists, when the base rule paints with a token the light block
/// redefines, or when the base rule no longer uses a white overlay
/// (invisible on the light sidebar). Any of those shapes satisfies the
/// contract; a white overlay with no light treatment does not.
fn light_hover_covered(selector: &str) -> bool {
    if APP_CSS.contains(&format!("html[data-theme=\"light\"] {selector}:hover")) {
        return true;
    }
    let Some(start) = APP_CSS.find(&format!("{selector}:hover")) else {
        return false;
    };
    let rule = &APP_CSS[start..];
    let rule = &rule[..rule.find('}').unwrap_or(rule.len())];
    if !rule.contains("255, 255, 255") && !rule.contains("#fff") {
        return true;
    }
    let Some(var) = rule.find("var(--") else {
        return false;
    };
    let token = &rule[var + 4..];
    let token = &token[..token.find([')', ',']).unwrap_or(token.len())];
    [APP_CSS, UI_CSS].iter().any(|css| {
        css.split("html[data-theme=\"light\"] {")
            .skip(1)
            .any(|block| {
                let block = &block[..block.find("\n}").unwrap_or(block.len())];
                block.contains(&format!("{token}:"))
            })
    })
}

/// Relative luminance of an sRGB triple (WCAG 2.x), channels 0..=255.
fn luminance(rgb: [f64; 3]) -> f64 {
    let lin = |c: f64| {
        let c = c / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2])
}

/// `#rrggbb` value of a token in a CSS block.
fn hex_token(block: &str, token: &str) -> [f64; 3] {
    let rest = block
        .split(&format!("{token}:"))
        .nth(1)
        .unwrap_or_else(|| panic!("{token} in light block"))
        .trim_start();
    let hex = rest.strip_prefix('#').expect("hex token value");
    let channel = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex channel") as f64;
    [channel(0), channel(2), channel(4)]
}

#[test]
fn light_theme_covers_nav_surface_and_hovers() {
    // The light block redefines the sidebar surface token, and both nav
    // hovers (rows and group toggles) stay visible on it.
    let light = APP_CSS
        .split("html[data-theme=\"light\"] {")
        .nth(1)
        .expect("light theme block");
    let light = &light[..light.find("\n}").unwrap_or(light.len())];
    assert!(light.contains("--color-sidebar:"));
    assert!(light_hover_covered("#sidebar-nav a"));
    assert!(light_hover_covered(".grp-toggle"));
    // Active-nav text is the light primary token on its 12% accent wash
    // over the sidebar surface; that pairing must clear AA for normal
    // text (the previous light copper measured 4.37:1 there).
    let primary = hex_token(light, "--color-primary");
    let sidebar = hex_token(light, "--color-sidebar");
    let accent: Vec<f64> = light
        .split("--accent-rgb:")
        .nth(1)
        .expect("--accent-rgb in light block")
        .split(';')
        .next()
        .expect("accent rgb value")
        .split(',')
        .map(|c| c.trim().parse().expect("accent rgb channel"))
        .collect();
    let wash = [
        0.12 * accent[0] + 0.88 * sidebar[0],
        0.12 * accent[1] + 0.88 * sidebar[1],
        0.12 * accent[2] + 0.88 * sidebar[2],
    ];
    let (hi, lo) = (luminance(wash), luminance(primary));
    let ratio = (hi + 0.05) / (lo + 0.05);
    assert!(
        ratio >= 4.5,
        "light nav primary contrast {ratio:.2}:1 < 4.5:1"
    );
}

#[test]
fn logs_search_label_is_distinct_from_nav_search() {
    // Two search boxes share the page; their accessible names must say
    // which is which instead of both reading as a bare "Search".
    assert!(OBSERVABILITY_JS.contains("id=\"lg-q\" label=\"Search requests\""));
    assert!(!INDEX_HTML.contains("id=\"nav-search\""));
    assert!(APP_JS.contains("inp.setAttribute('aria-label', 'Search navigation')"));
}

#[test]
fn backend_ask_fields_are_consumed_not_rederived() {
    // #342 seam: unpricedBlocked is the enforcement verdict (zero cap
    // counts, toggled-off limits do not) — the key row must use it.
    assert!(KEYS_JS.contains("typeof k.unpricedBlocked === 'boolean'"));
    // OAuth status is {pending, hasAccessToken, hasRefreshToken} —
    // poll completion must recognise that shape, not only ok/status.
    assert!(PROVIDERS_JS.contains("d.pending === false && (d.hasAccessToken || d.hasRefreshToken)"));
    // Provider-stated remaining renders as the stated fraction.
    assert!(QUOTA_JS.contains("statedRemaining: Array.isArray(a.statedRemaining)"));
    assert!(QUOTA_JS.contains("'provider stated'"));
}

#[test]
fn oauth_paste_parses_code_and_never_burns_flow_on_malformed() {
    // B2: backend reads only `code` and consumes the pending flow
    // before exchanging — a pasted callback URL must be parsed (and
    // state-checked) client-side, malformed pastes never POST.
    assert!(PROVIDERS_JS.contains("const parsePaste = (paste) => {"));
    assert!(PROVIDERS_JS.contains("params.get('code')"));
    assert!(PROVIDERS_JS.contains("st8 !== expectedState.current"));
    assert!(PROVIDERS_JS.contains("code:parsed.code"));
    assert!(!PROVIDERS_JS.contains("body.callbackUrl"));
    assert!(!PROVIDERS_JS.contains("{ connectionId:connId, code:paste }"));
}

#[test]
fn oauth_drawer_can_set_authorize_url() {
    // B3: catalog OAuth providers 422 without
    // oauth.providerSpecificData.authorizeUrl — the drawer must be
    // able to set the field its own error copy names.
    assert!(PROVIDERS_JS.contains("meta2.authorizeUrl = f.authorizeUrl.trim()"));
    assert!(PROVIDERS_JS.contains("id=\"pv2-oa-authorize\" label=\"Authorize URL\""));
}

#[test]
fn endpoint_cards_use_measured_model_counts() {
    // B4: counts are measured models now; only batches/files are
    // uncounted. No provider-count wording may remain.
    assert!(KEYS_JS.contains("['batches', 'files'].includes(e.id)"));
    assert!(KEYS_JS.contains("' search models routable'"));
    assert!(!KEYS_JS.contains("search providers connected"));
    assert!(!KEYS_JS.contains("connected providers can serve this"));
    assert!(!KEYS_JS.contains("'ocr', 'rerank', 'moderations', 'batches', 'files'"));
}

#[test]
fn coarse_pointer_floor_wins_cascade_and_picker_fetches_candidates() {
    // 32px floor must precede the coarse block or it defeats 40px.
    let floor = UI_CSS.find("target-size floor").expect("floor block");
    let coarse = UI_CSS
        .find("@media (pointer: coarse)")
        .expect("coarse block");
    assert!(
        floor < coarse,
        "32px floor after coarse block defeats 40px targets"
    );
    // Test picker reads candidates from /{id}/models, not the list row.
    assert!(PROVIDERS_JS.contains("encodeURIComponent(c.id) + '/models'"));
    assert!(PROVIDERS_JS.contains("mapCandidates(v && v.messageCandidates)"));
    assert!(!PROVIDERS_JS.contains("arr(c.messageCandidates)"));
    assert!(!PROVIDERS_JS.contains("c.defaultMessageModel"));
    // Playground: only freeLane is the built-in lane, free is just free.
    assert!(APP_JS.contains("if (m.freeLane) parts.push('built-in free lane"));
    assert!(!APP_JS.contains("(m.free || m.freeLane) parts.push"));
    assert!(APP_JS.contains("!m.isCombo && m.freeLane"));
}
