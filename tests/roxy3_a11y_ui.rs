//! Roxy3 slice D (a11y/touch) regression guards.
//!
//! The rendered gate is the behavioural proof; these tests pin the source
//! contracts it measured so a later edit cannot silently reintroduce the
//! dead coarse-pointer selector, the orphan drawers, the logs Tab-entry
//! hole, or a sub-AA primary active state. Contrast is computed from the
//! literal tokens in app.css, not restated as a magic ratio.

const APP_CSS: &str = include_str!("../src/server/dashboard_assets/app.css");
const UI_CSS: &str = include_str!("../src/server/dashboard_assets/ui/ui.css");
const OBS_JS: &str = include_str!("../src/server/dashboard_assets/pages/observability.js");
const PROXIES_JS: &str = include_str!("../src/server/dashboard_assets/pages/proxies.js");
const COMBOS_JS: &str = include_str!("../src/server/dashboard_assets/pages/combos.js");
const KEYS_JS: &str = include_str!("../src/server/dashboard_assets/pages/keys.js");

fn block<'a>(css: &'a str, selector: &str) -> &'a str {
    let start = css
        .find(selector)
        .unwrap_or_else(|| panic!("selector {selector} missing"));
    let rest = &css[start..];
    let end = rest.find('}').expect("unterminated block");
    &rest[..end]
}

fn token(block: &str, name: &str) -> String {
    for line in block.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix(name) {
            if let Some(value) = rest.trim().strip_prefix(':') {
                return value.trim().trim_end_matches(';').trim().to_string();
            }
        }
    }
    panic!("token {name} missing in block:\n{block}");
}

fn hex_rgb(hex: &str) -> [f64; 3] {
    let h = hex.strip_prefix('#').expect("hex colour");
    assert_eq!(h.len(), 6, "expected #rrggbb, got {hex}");
    [0, 2, 4].map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap() as f64 / 255.0)
}

fn luminance(rgb: [f64; 3]) -> f64 {
    let lin = |v: f64| {
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2])
}

fn contrast(a: &str, b: &str) -> f64 {
    let (la, lb) = (luminance(hex_rgb(a)), luminance(hex_rgb(b)));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

#[test]
fn primary_ink_passes_aa_in_every_theme_accent_and_state() {
    // (block selector, label). Light-red inherits the light block's tokens
    // only where it does not override them, so it is checked on its own
    // overrides plus white ink.
    let cases: [(&str, &str); 4] = [
        (":root {", "dark copper"),
        ("html[data-theme=\"light\"] {", "light copper"),
        ("html[data-accent=\"red\"] {", "dark red"),
        ("html[data-theme=\"light\"][data-accent=\"red\"] {", "light red"),
    ];
    for (selector, label) in cases {
        let b = block(APP_CSS, selector);
        let ink = token(b, "--color-primary-ink");
        let active_ink = if b.contains("--color-primary-active-ink") {
            token(b, "--color-primary-active-ink")
        } else {
            ink.clone()
        };
        for (state, bg, fg) in [
            ("normal", token(b, "--color-primary"), &ink),
            ("hover", token(b, "--color-primary-hover"), &ink),
            ("active", token(b, "--color-primary-active"), &active_ink),
        ] {
            let ratio = contrast(fg, &bg);
            assert!(
                ratio >= 4.5,
                "{label} {state}: ink {fg} on {bg} is {ratio:.2}:1, below AA 4.5:1"
            );
        }
        // --accent-rgb must track the theme's primary, or every rgba()
        // tint/border keeps the pale dark-theme accent in light theme.
        let primary = hex_rgb(&token(b, "--color-primary"));
        let rgb: Vec<f64> = token(b, "--accent-rgb")
            .split(',')
            .map(|v| v.trim().parse::<f64>().unwrap() / 255.0)
            .collect();
        assert_eq!(rgb.len(), 3, "{label} --accent-rgb malformed");
        for i in 0..3 {
            assert!(
                (rgb[i] - primary[i]).abs() < 0.01,
                "{label} --accent-rgb does not match --color-primary"
            );
        }
    }
    // The active token must actually be painted somewhere.
    assert!(UI_CSS.contains(".ui-btn.primary:active"));
    assert!(APP_CSS.contains("button.save:active"));
}

#[test]
fn coarse_pointer_block_targets_real_controls() {
    let start = UI_CSS.find("@media (pointer: coarse)").expect("coarse block");
    let coarse = &UI_CSS[start..];
    // The dead selector that made the first block a no-op for small buttons.
    assert!(!coarse.contains(".ui-btn-sm"));
    assert!(coarse.contains(".ui-btn.sm"));
    // Switch track, not just its label; checkbox/radio and pin grow too.
    assert!(coarse.contains("label.ui-switch > input[type=\"checkbox\"]"));
    assert!(coarse.contains("input[type=\"radio\"]"));
    assert!(coarse.contains("#sidebar-nav .shell-pin"));
    assert!(coarse.contains("body #topbar .icon-btn"));
    // 16px must beat the form redesign's class rules (iOS focus zoom):
    // bare `input, select, textarea` element selectors lose on specificity.
    for sel in [".ui-input", ".ui-search input", "body .keys-toolbar .ui-search input"] {
        assert!(coarse.contains(sel), "coarse 16px list missing {sel}");
    }
    assert!(coarse.contains("font-size: 16px"));
    // Page-level small controls named in the audit.
    for sel in [".lg-qchip", ".ua-legend button", ".keys-chip button", ".ui-th-sort"] {
        assert!(coarse.contains(sel), "coarse targets missing {sel}");
    }
}

#[test]
fn combo_and_proxy_drawers_register_and_close_on_navigation() {
    for (name, js, id) in [
        ("combos", COMBOS_JS, "cb-drawer"),
        ("proxies", PROXIES_JS, "px-scrim"),
    ] {
        assert!(js.contains("window.uiOverlay.push"), "{name} drawer not in overlay stack");
        assert!(js.contains("drawerOverlay.isTop()"), "{name} Escape/Tab not top-gated");
        assert!(js.contains("__pageCleanups"), "{name} drawer not closed on SPA nav");
        assert!(
            js.contains(&format!("getElementById('{id}') === ")),
            "{name} nav cleanup not identity-guarded"
        );
        assert!(js.contains("restoreFocus: false"), "{name} nav close must not steal focus");
        // Trap recaptures focus that escaped to the background.
        assert!(js.contains("!wrap.contains(document.activeElement)")
            || js.contains("!scrim.contains(document.activeElement)"),
            "{name} trap does not recapture escaped focus");
    }
    // Proxies Escape used to require #px-page, stranding the orphan drawer.
    assert!(!PROXIES_JS.contains("if (!document.getElementById('px-page')) return;"));
    // Initial focus never lands on Close.
    assert!(COMBOS_JS.contains("el.dataset.close !== '1'"));
    assert!(PROXIES_JS.contains("el.dataset.act !== 'close'"));
    assert!(PROXIES_JS.contains("aria-labelledby=\"px-drawer-title\""));
}

#[test]
fn logs_row_tab_entry_and_tab_patterns() {
    // First row regains the Tab entry when the selection leaves the page.
    assert!(OBS_JS.contains("!shown.some((x) => keyOf(x) === sel)"));
    // aria-label on <tr> is prohibited naming; cells speak instead.
    assert!(!OBS_JS.contains("aria-label=${`${localClockOf(r.ts_ms)}"));
    // Detail tabs: ids, controls, roving tabindex, arrows, labelled panel.
    for needle in [
        "id=${'lg-dtab-' + k}",
        "aria-controls=\"lg-dpanel\"",
        "role=\"tabpanel\" id=\"lg-dpanel\"",
        "onDetailTabKey",
    ] {
        assert!(OBS_JS.contains(needle), "logs detail tabs missing {needle}");
    }
    // Usage tabs wire controls and keep panel labelling in sync.
    assert!(OBS_JS.contains("aria-controls=\"${id === 'overview' ? 'ua-body' : 'ua-section'}\""));
    assert!(OBS_JS.contains("section.setAttribute('aria-labelledby'"));
    // Contrast: no theme-direction colour mixing or hard-coded lat colours.
    assert!(!OBS_JS.contains("color-mix(in srgb, var(--ui-err) 55%, white)"));
    assert!(!OBS_JS.contains("#e8b36a"));
    assert!(OBS_JS.contains(".ua-err-num { color: var(--ui-err);"));
}

#[test]
fn min_track_guards_and_proxies_grid_breakpoints() {
    for (name, css) in [("app.css", APP_CSS), ("ui.css", UI_CSS), ("keys", KEYS_JS), ("observability", OBS_JS)] {
        assert!(
            !css.contains("minmax(248px, 1fr)") && !css.contains("minmax(220px, 1fr)"),
            "{name} still has an unguarded min track"
        );
    }
    assert!(KEYS_JS.contains("minmax(min(248px, 100%), 1fr)"));
    assert!(APP_CSS.contains("width: min(280px, 100%)"));
    // Proxies grid switches layout where each variant actually fits beside
    // the 220px sidebar, instead of clipping through laptop widths.
    assert!(PROXIES_JS.contains("@media (max-width: 1320px)"));
    assert!(PROXIES_JS.contains("@media (max-width: 1040px)"));
    assert!(!PROXIES_JS.contains("minmax(200px,1.5fr)"));
    // Topbar declutter at phone widths (title was squeezed to ~3px at 320).
    assert!(APP_CSS.contains("body #topbar #shell-density"));
    assert!(APP_CSS.contains("body #topbar #quick-nav kbd"));
}

#[test]
fn keys_dialog_owns_initial_focus_and_readable_states() {
    assert!(KEYS_JS.contains("if (!modal.contains(document.activeElement))"));
    assert!(KEYS_JS.contains("data-dlg-close"));
    // Disabled/off identity stays readable instead of opacity-washed.
    assert!(!PROXIES_JS.contains(".px-row.disabled { opacity: .55"));
    assert!(!UI_CSS.contains(".ui-btn:disabled, .ui-btn[aria-disabled=\"true\"] { opacity: 0.45"));
    // Prose links carry a non-colour cue; breadcrumbs too.
    assert!(APP_CSS.contains("text-decoration: underline; text-underline-offset: 2px;"));
    assert!(UI_CSS.contains(".ui-crumbs a { color: inherit; text-decoration: underline;"));
}
