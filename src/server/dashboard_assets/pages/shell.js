// pages/shell.js — dashboard shell augmentation.
//
// This file does not redefine PAGES.*: it decorates the shell that app.js
// already rendered and re-decorates it after every re-render.
//
// ── Re-render strategy (documented, single mechanism) ──────────────────────
// One MutationObserver watches #sidebar-nav and #page (childList). app.js
// rebuilds #sidebar-nav via innerHTML in buildSidebar() and replaces #page's
// innerHTML in setPage(), so every navigation, every section collapse, every
// nav-search keystroke and every popstate pass through those two mutations.
// The callback is debounced with requestAnimationFrame and decoration is
// idempotent (it detects its own wrappers), so a rebuild re-decorates and an
// in-place patch costs nothing. No interval, no monkey-patching of setPage.
//
// ── What it adds ───────────────────────────────────────────────────────────
//  1. Sidebar dedupe: the 14 entries that all route to `compression` collapse
//     into one 'Compression' group with a count badge; every destination keeps
//     its own anchor (moved, never recreated, so app.js listeners survive).
//  2. Collapsible sections keep app.js's own persisted state
//     ('sidebar-expanded-sections', appearance/layout); pins are
//     backend-owned (settings.ui.shell_pins) and render in a
//     Pinned block at the top of #sidebar-nav.
//  3. Breadcrumbs: the `.breadcrumb` string setPage() injects is replaced by
//     the `.ui-crumbs` primitive, same links and order.
//  4. Ctrl-K command palette: centred overlay, fuzzy filter over label +
//     section + keywords, arrows + Enter, Esc, focus trap. app.js's own
//     #modal palette is shadowed by a capture-phase listener.
//  5. Density switch in the topbar: html[data-density] comfortable/compact,
//     persisted; touches --ui-row-h and .ui-tbl padding only.
//  6. Focus + contrast pass on shell elements: --color-primary :focus-visible
//     ring, decorative icons hidden from AT, health dot aria-label.
//  7. Language picker: the topbar trigger is a real <button> (index.html);
//     a capture-phase click opens this file's dialog (real buttons, focus
//     trap/return, Escape, scrim) instead of app.js's legacy #modal rows.
//     The legacy modal itself stays app.js/slice-A territory; it is never
//     opened for language while this interception is in place.
//  8. Unsaved-changes confirm dialog (window.__omniConfirmLeave) shared by
//     the settings dirty guard and palette/language navigation.
//
// Every innerHTML write below is either a literal template in this file or an
// esc()-escaped interpolation of NAV metadata (labels, icons, ids) that app.js
// itself already renders into the same DOM — never remote/user input.
//
// Debug hooks (read-only):
//   window.__shellLane5 = { tokens, index(), decorate(), openPalette, closePalette }
(function () {
  'use strict';
  if (window.__shellLane5) return; // app.js re-dispatch must never double-bind

  const D = document;
  const root = D.documentElement;
  const mqMobile = window.matchMedia('(max-width: 760px)');

  // ── storage ──────────────────────────────────────────────────────────────
  const KEY = {
    compression: 'omniroute_shell_compression_open',
    density: 'omniroute_shell_density',
    sidebar: 'omniroute_shell_sidebar',
  };
  const LS = {
    get(k, fb) { try { const v = localStorage.getItem(k); return v === null ? fb : v; } catch (e) { return fb; } },
    set(k, v) { try { localStorage.setItem(k, v); } catch (e) {} },
    json(k, fb) { try { const raw = localStorage.getItem(k); return raw ? JSON.parse(raw) : fb; } catch (e) { return fb; } },
    setJson(k, v) { try { localStorage.setItem(k, JSON.stringify(v)); } catch (e) {} },
  };

  const esc = (s) => String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const navLabel = (it) => (typeof label === 'function' ? label(it.k, it.label) : it.label);
  const navSub = (it) => (typeof subLabel === 'function' ? subLabel(it.k, it.sub, it.subKey) || it.sub || '' : it.sub || '');
  const itemAccent = (id) => (typeof iconAccent === 'function' ? iconAccent(id) : 'currentColor');

  // ── stylesheet (all shell CSS lives here; app.css is untouched) ───────────
  const CSS = `
/* ── 0. flat surface: the decorative grid lives in app.css (body::before) ── */
body::before { background-image: none !important; background: none !important; }
body { --grid-line: transparent; }
main#page { background: var(--color-bg); }

/* ── 1. focus pass: one visible ring, --color-primary, shell only ────────── */
:is(#sidebar, #topbar, .shell-pal-scrim, .ui-crumbs) :is(a, button, input, [tabindex]):focus-visible,
#quick-nav:focus-visible {
  outline: 2px solid var(--color-primary);
  outline-offset: 2px;
  border-radius: 6px;
}
#sidebar-nav .shell-row > a:focus-visible { outline-offset: -2px; }

/* ── 2. sidebar rows: wrapper + pin affordance ───────────────────────────── */
#sidebar-nav .shell-row { display: flex; align-items: center; position: relative; }
#sidebar-nav .shell-row > a { flex: 1 1 auto; min-width: 0; padding-right: 32px; }
#sidebar-nav .shell-pin {
  position: absolute; right: 14px; top: 50%; transform: translateY(-50%);
  display: inline-flex; align-items: center; justify-content: center;
  width: 24px; height: 24px; padding: 0;
  background: none; border: 0; border-radius: 5px; cursor: pointer;
  color: var(--color-text-muted); opacity: 0;
  transition: opacity .12s ease;
}
#sidebar-nav .shell-pin .material-symbols-outlined { font-size: 14px; }
#sidebar-nav .shell-pin:hover { background: rgba(255, 255, 255, .07); color: var(--color-text-main); }
#sidebar-nav .shell-row:hover .shell-pin,
#sidebar-nav .shell-pin:focus-visible,
#sidebar-nav .shell-pin[aria-pressed="true"] { opacity: 1; }
#sidebar-nav .shell-pin[aria-pressed="true"] { color: var(--color-primary); }
#sidebar-nav .shell-pin[aria-pressed="true"] .material-symbols-outlined { font-variation-settings: "FILL" 1, "wght" 400, "GRAD" 0, "opsz" 24; }
@media (hover: none) { #sidebar-nav .shell-pin { opacity: .55; } }

/* ── 3. pinned block ─────────────────────────────────────────────────────── */
#sidebar-nav > .shell-pinned { margin: 2px 0 6px; padding-bottom: 6px; border-bottom: 1px solid var(--color-border); }
.shell-pinned-head {
  display: flex; align-items: center; gap: 6px;
  padding: 10px 16px 4px;
  font-size: 10px; font-weight: 600; letter-spacing: .1em; text-transform: uppercase;
  color: var(--color-text-muted);
}
.shell-pinned-head .material-symbols-outlined { font-size: 13px; color: var(--color-primary); }
.shell-count {
  margin-left: 2px; padding: 0 5px; border-radius: 999px;
  background: var(--ci-color-accent-surface-subtle); color: var(--color-primary);
  font-size: 9.5px; font-weight: 650; letter-spacing: 0; line-height: 15px;
}

/* ── 4. compression group (the 14 duplicate compression rows) ────────────── */
.shell-grp { margin: 2px 0 4px; }
.shell-grp-head {
  display: flex; align-items: center; gap: 6px;
  width: calc(100% - 16px); margin: 6px 8px 2px; padding: 5px 8px;
  background: none; border: 0; border-radius: 6px; cursor: pointer;
  color: var(--color-text-muted); font: inherit;
  font-size: 10.5px; font-weight: 600; text-transform: uppercase; letter-spacing: .08em;
}
.shell-grp-head:hover { background: rgba(255, 255, 255, .045); color: var(--color-text-main); }
.shell-grp-head[aria-expanded="true"] { color: var(--color-text-main); }
.shell-grp-head .material-symbols-outlined { font-size: 15px; margin-left: auto; }
.shell-grp-body[hidden] { display: none; }
.shell-grp-body { border-left: 1px solid var(--color-border); margin-left: 16px; }
.shell-grp-body > .shell-row > a { padding-left: 10px; }

/* ── 5. section toggles: the chevron app.js already renders, made legible ── */
#sidebar-nav .grp-toggle { min-height: 26px; }
#sidebar-nav .grp-toggle[aria-expanded="false"] { color: var(--color-text-muted); }

/* ── 6. breadcrumbs → .ui-crumbs ─────────────────────────────────────────── */
.ui-crumbs { margin-bottom: 8px; }
.ui-crumbs span[aria-current="page"] { color: var(--color-text-main); }

/* ── 7. density switch ───────────────────────────────────────────────────── */
html[data-density="comfortable"] { --ui-row-h: 40px; }
html[data-density="compact"] { --ui-row-h: 28px; }
html[data-density="compact"] :is(.ui-tbl, #page table) tbody td { padding-top: 3px; padding-bottom: 3px; }
html[data-density="compact"] :is(.ui-tbl, #page table) thead th { padding-top: 4px; padding-bottom: 4px; }
html[data-density="compact"] .ui-tbl tbody td { padding-left: 8px; padding-right: 8px; }
#shell-density { font-size: 0; }

/* ── 8. command palette ──────────────────────────────────────────────────── */
.shell-pal-scrim {
  position: fixed; inset: 0; z-index: 90;
  display: none; align-items: flex-start; justify-content: center;
  padding: 12vh 16px 16px;
  background: rgba(5, 7, 11, .58);
}
.shell-pal-scrim.open { display: flex; }
.shell-pal {
  width: min(620px, 100%);
  max-height: min(72vh, 560px);
  display: flex; flex-direction: column;
  background: var(--color-surface);
  border: 1px solid var(--color-border);
  border-radius: var(--r-3);
  box-shadow: 0 24px 60px rgba(0, 0, 0, .5);
  overflow: hidden;
}
.shell-pal-head { display: flex; align-items: center; gap: 10px; padding: 10px 12px 10px 14px; border-bottom: 1px solid var(--table-cell-border); }
.shell-pal-head > .material-symbols-outlined { font-size: 18px; color: var(--color-text-muted); }
.shell-pal-head input {
  flex: 1 1 auto; min-width: 0;
  background: none; border: 0; outline: none;
  color: var(--color-text-main); font: inherit; font-size: 15px;
}
.shell-pal-head input::placeholder { color: var(--color-text-muted); }
.shell-pal-close {
  display: inline-flex; align-items: center; justify-content: center;
  width: 26px; height: 26px; padding: 0;
  background: none; border: 0; border-radius: 6px; cursor: pointer;
  color: var(--color-text-muted);
}
.shell-pal-close:hover { background: var(--table-row-hover); color: var(--color-text-main); }
.shell-pal-close .material-symbols-outlined { font-size: 16px; }
.shell-pal-list { flex: 1 1 auto; overflow: auto; padding: 6px 8px 6px 6px; scrollbar-gutter: stable; }
.shell-pal-row {
  display: flex; align-items: center; gap: 10px;
  padding: 8px 10px; border-radius: 8px; cursor: pointer;
  color: var(--color-text-main); font-size: 13px;
}
.shell-pal-row[aria-selected="true"] { background: var(--ci-color-accent-surface-subtle); }
.shell-pal-row .material-symbols-outlined { font-size: 17px; color: var(--color-text-muted); }
.shell-pal-row[aria-selected="true"] .material-symbols-outlined { color: var(--color-primary); }
.shell-pal-row b { font-weight: 550; }
.shell-pal-row .shell-pal-sub { font-size: 11.5px; color: var(--color-text-muted); margin-top: 1px; }
.shell-pal-row .shell-pal-sec { margin-left: auto; flex: 0 0 auto; font-size: 10.5px; color: var(--color-text-muted); letter-spacing: .04em; text-transform: uppercase; }
.shell-pal-empty { padding: 22px 16px; text-align: center; color: var(--color-text-muted); font-size: 12.5px; }
.shell-pal-foot {
  display: flex; align-items: center; gap: 14px;
  padding: 8px 14px; border-top: 1px solid var(--table-cell-border);
  font-size: 11px; color: var(--color-text-muted);
}
.shell-pal-foot .ui-kbd { margin-right: 3px; }
.shell-pal-foot .shell-pal-count { margin-left: auto; font-variant-numeric: tabular-nums; }

/* ── 9. topbar: Ctrl K hint + density button ─────────────────────────────── */
#quick-nav { cursor: pointer; }
#quick-nav kbd { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; letter-spacing: .04em; }
#shell-density .material-symbols-outlined { font-size: 18px; }

/* ── 9b. language button + shell dialogs ─────────────────────────────────── */
#lang-selector {
  background: transparent; color: inherit; font: inherit; cursor: pointer;
  min-height: 32px; flex: 0 0 auto;
}
.shell-lang-scrim, .shell-confirm-scrim {
  position: fixed; inset: 0; z-index: 90; display: none;
  align-items: center; justify-content: center; padding: 16px;
  background: rgba(5, 7, 11, .62);
}
.shell-lang-scrim.open, .shell-confirm-scrim.open { display: flex; }
.shell-lang, .shell-confirm {
  width: min(380px, 100%); max-height: calc(100vh - 32px); overflow: auto;
  background: var(--color-card, var(--color-surface)); color: var(--color-text-main);
  border: 1px solid var(--color-border); border-radius: 14px; padding: 16px;
  box-shadow: 0 18px 50px rgba(0,0,0,.45);
}
.shell-lang-head { display: flex; align-items: center; gap: 8px; margin-bottom: 12px; }
.shell-lang-head h2 { margin: 0; font-size: 15px; text-transform: none; letter-spacing: 0; color: inherit; }
.shell-lang-close { margin-left: auto; }
.shell-lang-list { display: grid; gap: 4px; }
.shell-lang-opt {
  display: flex; align-items: center; gap: 10px; width: 100%; text-align: left;
  padding: 10px 12px; min-height: 44px; border: 1px solid transparent; border-radius: 10px;
  background: transparent; color: inherit; font: inherit; cursor: pointer;
}
.shell-lang-opt:hover { background: rgba(255,255,255,.05); }
.shell-lang-opt[aria-current="true"] { border-color: var(--color-primary); }
.shell-lang-opt .shell-lang-en { margin-left: auto; color: var(--color-text-muted); font-size: 12px; }
.shell-lang-opt .shell-lang-check { color: var(--color-primary); font-size: 18px; }
.shell-lang-error { color: var(--ui-err, #ef4444); font-size: 12.5px; }
.shell-confirm p { margin: 0 0 16px; font-size: 13px; line-height: 1.55; }
.shell-confirm-actions { display: flex; gap: 8px; justify-content: flex-end; flex-wrap: wrap; }
:is(.shell-lang, .shell-confirm) :is(button, [tabindex]):focus-visible {
  outline: 2px solid var(--color-primary); outline-offset: 2px;
}

/* ── 10. intermediate widths: topbar must shrink, not overflow ───────────── */
/* Between the mobile breakpoint and ~1100px the full topbar (quick-nav label,
   language selector, page subtitle) is wider than the space left beside the
   sidebar; the page title was squeezed to 0px and the last buttons pushed
   past the right edge. Drop the label first, then the selector/subtitle. */
@media (max-width: 1100px) {
  #topbar .page-head { flex: 1 1 auto; min-width: 0; overflow: hidden; }
  #topbar .page-head > div { min-width: 0; }
  #topbar .page-title { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  #topbar .quick-nav { flex: 0 0 auto; min-width: 0; width: auto; }
  #topbar #quick-nav-label { display: none; }
}
@media (max-width: 900px) and (min-width: 761px) {
  /* Language stays reachable at tablet widths: compact, never removed. */
  #lang-selector { padding: 4px 7px; gap: 4px; }
  #topbar .page-sub { display: none; }
}
@media (prefers-reduced-motion: reduce) {
  #sidebar, #sidebar-nav .shell-pin { transition: none !important; }
}

/* ── 11. narrow viewports: sidebar becomes a drawer ──────────────────────── */
@media (min-width: 761px) {
  html[data-sb="hidden"] #sidebar { display: none; }
}
@media (max-width: 760px) {
  #sidebar {
    position: fixed; top: 0; left: 0; bottom: 0;
    width: min(86vw, 300px); height: 100vh; z-index: 70;
    transform: translateX(-103%);
    /* visibility:hidden also removes the closed drawer from the Tab order;
       transform alone left invisible focus stops in the off-canvas sidebar. */
    visibility: hidden;
    transition: transform .18s ease, visibility 0s linear .18s;
    box-shadow: none;
  }
  html[data-sb="open"] #sidebar {
    transform: none; visibility: visible;
    transition: transform .18s ease;
    box-shadow: 16px 0 48px rgba(0, 0, 0, .5);
  }
  #main { width: 100%; }
  #topbar { padding: 8px 10px; gap: 4px; flex-wrap: nowrap; }
  #topbar .icon-btn { width: 28px; height: 28px; }
  /* the page title is the only shrinkable item, so it must ellipsis not overlap */
  #topbar .page-head { flex: 1 1 auto; min-width: 0; overflow: hidden; gap: 8px; }
  #topbar .page-head > div { min-width: 0; }
  #topbar .page-icon { width: 26px; height: 26px; }
  #topbar .page-sub { display: none; }
  #topbar .page-title { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; font-size: 14px; }
  #topbar .spacer { display: none; }
  #topbar .quick-nav { flex: 0 0 auto; min-width: 0; padding: 5px 7px; gap: 5px; }
  #topbar .quick-nav #quick-nav-label { display: none; }
  /* Language stays reachable on mobile. Density and power duplicate
     sidebar/settings controls, so they yield the space instead. */
  #lang-selector { padding: 3px 6px; gap: 3px; min-height: 28px; }
  #shell-density, #power-btn { display: none !important; }
  main#page { padding: 16px 14px 32px; }
  .shell-pal-scrim { padding: 8px; }
  .shell-pal { max-height: calc(100vh - 16px); width: 100%; }
  .shell-pal-row .shell-pal-sec { display: none; }
  .shell-pal-foot { gap: 10px; flex-wrap: wrap; }
}
.shell-scrim {
  position: fixed; inset: 0; z-index: 65;
  display: none; background: rgba(5, 7, 11, .5);
}
@media (max-width: 760px) { html[data-sb="open"] .shell-scrim { display: block; } }
`;

  function applyStyle(css) {
    if (typeof window.uiStyle === 'function') { window.uiStyle('shell', css); return; }
    // boot.js has not executed yet when this file is parsed; keep a fallback.
    let el = D.getElementById('ui-style-shell');
    if (!el) { el = D.createElement('style'); el.id = 'ui-style-shell'; D.head.appendChild(el); }
    el.textContent = css;
  }

  // ── pins ─────────────────────────────────────────────────────────────────
  function pinnedIds() {
    const arr = (window.__backendUi && window.__backendUi.cache
      && window.__backendUi.cache.shell_pins) || [];
    return Array.isArray(arr) ? arr.filter((x) => typeof x === 'string') : [];
  }
  // Pin ids come from the gateway now, so another client can store
  // any 1-128 char id. Never interpolate one into a selector — a
  // quote in the id threw on every decoration pass. Compare dataset
  // values instead.
  function navAnchor(root, id) {
    for (const a of root.querySelectorAll('a[data-item-id]')) {
      if (a.dataset.itemId === id) return a;
    }
    return null;
  }
  function togglePin(id) {
    const ids = pinnedIds();
    const at = ids.indexOf(id);
    const adding = at < 0;
    if (adding && ids.length >= 12) {
      if (typeof toast === 'function') toast('Pinned list is full (12) — unpin an item first', false);
      return;
    }
    // Optimistic render, delta write against a fresh gateway list.
    // On failure roll the toggle back and say so — pins used to
    // fake-save: shown now, silently gone after reload.
    const optimistic = adding ? [...ids, id] : ids.filter((x) => x !== id);
    if (window.__backendUi && window.__backendUi.cache) {
      window.__backendUi.cache.shell_pins = optimistic;
    }
    const nav = D.getElementById('sidebar-nav');
    if (nav) { renderPinned(nav); syncPinButtons(nav); }
    if (!window.__backendUi) return;
    window.__backendUi.mutateList('shell_pins', (list) => {
      const next = list.filter((x) => typeof x === 'string');
      const i = next.indexOf(id);
      if (adding) { if (i < 0 && next.length < 12) next.push(id); }
      else if (i >= 0) next.splice(i, 1);
      return next.slice(0, 12);
    }).then(() => {
      const n = D.getElementById('sidebar-nav');
      if (n) { renderPinned(n); syncPinButtons(n); }
    }).catch(() => {
      if (window.__backendUi.cache) {
        const cur = pinnedIds();
        window.__backendUi.cache.shell_pins = cur.includes(id)
          ? cur.filter((x) => x !== id) : [...cur, id].slice(0, 12);
      }
      const n = D.getElementById('sidebar-nav');
      if (n) { renderPinned(n); syncPinButtons(n); }
      if (typeof toast === 'function') toast('Could not save pinned items on the gateway', false);
    });
  }

  // ── sidebar decoration ───────────────────────────────────────────────────
  function isDecorated(nav) {
    const anchors = nav.querySelectorAll('a[data-item-id]');
    if (!anchors.length) return false;
    for (const a of anchors) {
      if (!a.parentElement || !a.parentElement.classList.contains('shell-row')) return false;
    }
    return true;
  }

  // 14 anchors all point at `compression`; collapse them under one header.
  function groupCompression(nav) {
    const links = Array.from(nav.querySelectorAll('a[data-page="compression"]'));
    if (links.length < 2) return;
    if (links[0].closest('.shell-grp')) return;

    const first = links[0];
    let caption = first.previousElementSibling;
    // app.js draws an in-section caption ("Compression Context") right above them.
    if (caption && !caption.classList.contains('grp')) caption = null;

    const grp = D.createElement('div');
    grp.className = 'shell-grp';
    const head = D.createElement('button');
    head.type = 'button';
    head.className = 'shell-grp-head';
    head.innerHTML = '<span class="shell-grp-title">Compression</span>' +
      `<span class="shell-count">${links.length}</span>` +
      '<span class="material-symbols-outlined" aria-hidden="true">keyboard_arrow_down</span>';
    const body = D.createElement('div');
    body.className = 'shell-grp-body';
    body.id = 'shell-compression-items';
    head.setAttribute('aria-controls', body.id);

    const activeInside = links.some((a) => a.classList.contains('active'));
    let open = LS.get(KEY.compression, '') === '1';
    if (activeInside && !open) { open = true; LS.set(KEY.compression, '1'); }

    const paint = () => {
      head.setAttribute('aria-expanded', open ? 'true' : 'false');
      const chev = head.querySelector('.material-symbols-outlined');
      if (chev) chev.textContent = open ? 'keyboard_arrow_up' : 'keyboard_arrow_down';
      body.hidden = !open;
    };
    paint();
    head.addEventListener('click', () => {
      open = !open;
      LS.set(KEY.compression, open ? '1' : '0');
      paint();
    });

    grp.appendChild(head);
    grp.appendChild(body);
    if (caption) caption.replaceWith(grp); else nav.insertBefore(grp, first);
    for (const a of links) body.appendChild(a); // moved, listeners intact
  }

  function wrapRow(a) {
    if (a.parentElement && a.parentElement.classList.contains('shell-row')) return;
    const row = D.createElement('div');
    row.className = 'shell-row';
    a.replaceWith(row);
    row.appendChild(a);
    const icon = a.querySelector(':scope > .material-symbols-outlined');
    if (icon) icon.setAttribute('aria-hidden', 'true');
    const pin = D.createElement('button');
    pin.type = 'button';
    pin.className = 'shell-pin';
    pin.dataset.pinId = a.dataset.itemId;
    pin.addEventListener('click', (e) => {
      e.preventDefault();
      e.stopPropagation();
      togglePin(a.dataset.itemId);
    });
    row.appendChild(pin);
  }

  function syncPinButtons(nav) {
    const ids = pinnedIds();
    nav.querySelectorAll('.shell-pin').forEach((btn) => {
      const on = ids.indexOf(btn.dataset.pinId) >= 0;
      const a = btn.parentElement && btn.parentElement.querySelector('a');
      const nameEl = a && a.querySelector('.txt > div');
      const name = (nameEl && nameEl.textContent.trim()) || btn.dataset.pinId;
      btn.setAttribute('aria-pressed', on ? 'true' : 'false');
      btn.setAttribute('aria-label', (on ? 'Unpin ' : 'Pin ') + name);
      btn.title = (on ? 'Unpin ' : 'Pin ') + name;
      btn.innerHTML = '<span class="material-symbols-outlined" aria-hidden="true">push_pin</span>';
    });
  }

  function renderPinned(nav) {
    const ids = pinnedIds();
    let block = nav.querySelector(':scope > .shell-pinned');
    // While the nav search is filtering, the pinned block would show only the
    // pinned items that also match — under a head count of all pins. Hide it
    // until the search clears so results are the only thing on screen.
    const search = D.getElementById('nav-search');
    if (!ids.length || (search && search.value.trim())) { if (block) block.remove(); return; }
    // Only pins whose live row exists can render (a hidden-section preference
    // can remove the row); the head count must match the rows shown.
    const liveIds = ids.filter((id) => navAnchor(nav, id));
    if (!liveIds.length) { if (block) block.remove(); return; }
    const sig = liveIds.join('|');
    if (block && block.dataset.sig === sig) return;
    if (block) block.remove();

    block = D.createElement('div');
    block.className = 'shell-pinned';
    block.dataset.sig = sig;
    block.innerHTML = '<div class="shell-pinned-head"><span class="material-symbols-outlined" aria-hidden="true">push_pin</span><span>Pinned</span>' +
      `<span class="shell-count">${liveIds.length}</span></div>`;

    for (const id of liveIds) {
      const live = navAnchor(nav, id);
      if (!live) continue;
      const row = D.createElement('div');
      row.className = 'shell-row';
      const a = live.cloneNode(true);
      a.removeAttribute('data-item-id');
      a.removeAttribute('data-page');
      a.removeAttribute('aria-current');
      a.dataset.pinItem = id;
      a.title = 'Pinned: ' + (a.querySelector('.txt > div') || {}).textContent;
      a.addEventListener('click', (e) => { e.preventDefault(); goToPinned(id); });
      row.appendChild(a);
      const unpin = D.createElement('button');
      unpin.type = 'button';
      unpin.className = 'shell-pin';
      unpin.dataset.pinId = id;
      unpin.setAttribute('aria-pressed', 'true');
      unpin.setAttribute('aria-label', 'Unpin pinned item');
      unpin.title = 'Unpin';
      unpin.innerHTML = '<span class="material-symbols-outlined" aria-hidden="true">push_pin</span>';
      unpin.addEventListener('click', (e) => { e.preventDefault(); e.stopPropagation(); togglePin(id); });
      row.appendChild(unpin);
      block.appendChild(row);
    }
    nav.insertBefore(block, nav.firstChild);
  }

  function goToPinned(id) {
    const find = () => {
      const nav = D.getElementById('sidebar-nav');
      return nav ? navAnchor(nav, id) : null;
    };
    let a = find();
    if (!a) return;
    // Reveal the two kinds of collapsed ancestor before clicking through.
    const wrap = a.closest('.grp-items.collapsed');
    if (wrap) {
      const tgl = wrap.previousElementSibling;
      if (tgl && tgl.classList.contains('grp-toggle')) { tgl.click(); a = find(); }
    }
    const grpBody = a && a.closest('.shell-grp-body[hidden]');
    if (grpBody) {
      const head = grpBody.parentElement && grpBody.parentElement.querySelector('.shell-grp-head');
      if (head && head.getAttribute('aria-expanded') !== 'true') { head.click(); a = find(); }
    }
    if (a) a.click();
  }

  function syncPinnedActive(nav) {
    const cur = typeof CURRENT_ITEM === 'string' ? CURRENT_ITEM : null;
    nav.querySelectorAll('.shell-pinned a[data-pin-item]').forEach((a) => {
      a.classList.toggle('active', !!cur && a.dataset.pinItem === cur);
      if (cur && a.dataset.pinItem === cur) a.setAttribute('aria-current', 'page');
      else a.removeAttribute('aria-current');
    });
  }

  function sectionAria(nav) {
    nav.querySelectorAll('.grp-toggle').forEach((btn) => {
      const body = btn.nextElementSibling;
      const expanded = !(body && body.classList.contains('collapsed'));
      btn.setAttribute('aria-expanded', expanded ? 'true' : 'false');
      btn.setAttribute('aria-label', (btn.querySelector('span:nth-child(2)') || {}).textContent || 'Section');
      const chev = btn.querySelector('.material-symbols-outlined');
      if (chev) chev.setAttribute('aria-hidden', 'true');
      const dot = btn.querySelector('.dotmark');
      if (dot) dot.setAttribute('aria-hidden', 'true');
    });
    nav.querySelectorAll('a[data-item-id] > .material-symbols-outlined').forEach((i) => i.setAttribute('aria-hidden', 'true'));
  }


  // ── roving tabindex: one Tab stop for the whole sidebar ──────────────────
  // Before this, every nav link, pin button and section toggle was its own
  // Tab stop (82 in the sidebar alone). Now Tab lands once (on the active
  // item), ArrowUp/ArrowDown/Home/End move within the nav, ArrowRight moves
  // from a link to its pin button and ArrowLeft returns. Pin buttons are
  // never Tab stops. This is the WAI-ARIA navigation pattern for a large
  // link list; every destination stays reachable and in DOM order.
  const ROVING_SEL = '.grp-toggle, .shell-grp-head, a[data-item-id], a[data-pin-item], a[target="_blank"]';
  function rovingItems(nav) {
    return Array.from(nav.querySelectorAll(ROVING_SEL))
      .filter((el) => el.getClientRects().length > 0);
  }
  function applyRoving(nav) {
    const items = rovingItems(nav);
    if (!items.length) return;
    const focused = items.indexOf(D.activeElement);
    let active = items.findIndex((el) => el.classList.contains('active') && !el.dataset.pinItem);
    if (active < 0) active = items.findIndex((el) => el.classList.contains('active'));
    const stop = focused >= 0 ? focused : (active >= 0 ? active : 0);
    items.forEach((el, i) => { el.tabIndex = i === stop ? 0 : -1; });
    nav.querySelectorAll('.shell-pin').forEach((btn) => { btn.tabIndex = -1; });
  }
  function wireSidebarKeys() {
    const nav = D.getElementById('sidebar-nav');
    if (!nav || nav.dataset.rovingWired) return;
    nav.dataset.rovingWired = '1';
    nav.addEventListener('keydown', (e) => {
      const t = e.target;
      if (t.classList && t.classList.contains('shell-pin')) {
        if (e.key === 'ArrowLeft' || e.key === 'Escape') {
          const a = t.parentElement && t.parentElement.querySelector('a');
          if (a) { e.preventDefault(); a.focus(); }
        }
        return;
      }
      const items = rovingItems(nav);
      const i = items.indexOf(t);
      if (i < 0) return;
      let next = null;
      if (e.key === 'ArrowDown') next = items[Math.min(items.length - 1, i + 1)];
      else if (e.key === 'ArrowUp') next = items[Math.max(0, i - 1)];
      else if (e.key === 'Home') next = items[0];
      else if (e.key === 'End') next = items[items.length - 1];
      else if (e.key === 'ArrowRight') {
        // Only a nav link wrapped in its own .shell-row has a pin; toggles and
        // external links share a container with other rows' pins.
        const row = t.parentElement;
        const pin = row && row.classList.contains('shell-row') ? row.querySelector('.shell-pin') : null;
        if (pin) { e.preventDefault(); pin.focus(); }
        return;
      } else if (e.key.length === 1 && /[a-z0-9]/i.test(e.key) && !e.ctrlKey && !e.metaKey && !e.altKey) {
        // typeahead: next item whose label starts with the typed character
        const ch = e.key.toLowerCase();
        for (let n = 1; n <= items.length; n++) {
          const cand = items[(i + n) % items.length];
          const nameEl = cand.querySelector('.txt > div, .shell-grp-title') || cand;
          const name = (nameEl.textContent || '').trim().toLowerCase();
          if (name.startsWith(ch)) { next = cand; break; }
        }
        if (!next) return;
      } else return;
      if (next && next !== t) { e.preventDefault(); next.focus(); }
    });
    nav.addEventListener('focusin', () => applyRoving(nav));
  }

  function decorateSidebar() {
    const nav = D.getElementById('sidebar-nav');
    if (!nav) return;
    if (!isDecorated(nav)) {
      groupCompression(nav);
      nav.querySelectorAll('a[data-item-id]').forEach(wrapRow);
    }
    renderPinned(nav);
    syncPinButtons(nav);
    syncPinnedActive(nav);
    sectionAria(nav);
    applyRoving(nav);
  }

  // ── breadcrumbs → .ui-crumbs ─────────────────────────────────────────────
  function decoratePage() {
    const page = D.getElementById('page');
    if (!page) return;
    const crumb = page.querySelector(':scope > .breadcrumb');
    if (crumb) {
      const parts = [];
      for (const el of crumb.children) {
        if (el.classList.contains('material-symbols-outlined')) continue; // chevron glyph
        const text = (el.textContent || '').trim();
        if (!text) continue;
        if (el.tagName === 'A') parts.push({ kind: 'link', href: el.getAttribute('href') || '/home', text });
        else if (el.tagName === 'B') parts.push({ kind: 'current', text });
        else parts.push({ kind: 'text', text });
      }
      const nav = D.createElement('nav');
      nav.className = 'ui-crumbs';
      nav.setAttribute('aria-label', 'Breadcrumb');
      parts.forEach((p, i) => {
        if (i) {
          const sep = D.createElement('span');
          sep.className = 'sep';
          sep.setAttribute('aria-hidden', 'true');
          sep.textContent = '/';
          nav.appendChild(sep);
        }
        if (p.kind === 'link') {
          const a = D.createElement('a');
          a.href = p.href;
          a.textContent = p.text;
          a.addEventListener('click', (e) => {
            e.preventDefault();
            if (typeof setPage === 'function') setPage('home', { push: true });
          });
          nav.appendChild(a);
        } else {
          const s = D.createElement('span');
          s.textContent = p.text;
          if (p.kind === 'current') s.setAttribute('aria-current', 'page');
          nav.appendChild(s);
        }
      });
      crumb.replaceWith(nav);
    }
    const nav = D.getElementById('sidebar-nav');
    if (nav) syncPinnedActive(nav);
  }

  // ── palette index: every NAV route, label + section + keywords ───────────
  function paletteIndex() {
    const out = [];
    const seen = new Set();
    const navs = typeof NAV !== 'undefined' ? NAV : [];
    const vis = typeof visibleItems === 'function' ? visibleItems : (sec) => sec.items || [];
    for (const sec of navs) {
      const secTitle = sec.title ? (typeof label === 'function' ? label(sec.k, sec.title) : sec.title) : '';
      for (const it of vis(sec)) {
        if (it.grp || it.href || !it.p || seen.has(it.id)) continue;
        seen.add(it.id);
        const l = navLabel(it);
        const sub = navSub(it);
        out.push({
          id: it.id, page: it.p, icon: it.icon || 'widgets',
          label: l, sub, section: secTitle,
          hay: [l, sub, secTitle, it.id, it.k, it.p, it.title || '', it.subKey || ''].join(' ').replace(/[·/]/g, ' '),
        });
      }
    }
    const TABS = [
      ['quota-limits', 'limits', 'Quota · Limits', 'Budgets you configure', 'tune'],
      ['quota-share', 'quotashare', 'Quota · Sharing', 'Per-key split', 'tune'],
      ['usage-providers', 'providerstats', 'Usage · Providers', 'Provider stats section', 'analytics'],
      ['usage-combos', 'combohealth', 'Usage · Combos', 'Combo health section', 'analytics'],
      ['usage-compression', 'compressionstats', 'Usage · Compression & cache', 'Savings section', 'analytics'],
      ['usage-utilization', 'utilization', 'Usage · Utilization', 'Rate-limit windows', 'analytics'],
      ['combos-live', 'combostudio', 'Combos · Live routing', 'Resolved chain cascade', 'layers'],
      ['endpoints-connect', 'clicode', 'Endpoints · Connect a client', 'CLI Code catalog', 'terminal'],
      ['playground-translator', 'translator', 'Playground · Translator probe', 'Format conversion', 'translate'],
      ['batch-files', 'batchfiles', 'Batch · Upload files', 'Files API', 'folder'],
      ['settings-appearance', 'appearance', 'Settings · Appearance', 'Theme & language', 'palette'],
      ['settings-sidebar', 'sidebarsettings', 'Settings · Sidebar', 'Visible sections', 'view_sidebar'],
    ];
    for (const [tid, page, label, sub, icon] of TABS) {
      if (seen.has(tid)) continue;
      out.push({ id: tid, page, icon, label, sub, section: 'Sections',
        hay: [label, sub, tid, page].join(' ').replace(/[·/]/g, ' ') });
    }
    return out;
  }

  // subsequence scoring: whole-string prefix > word-start > in-order gaps
  function fuzzy(q, entry) {
    if (!q) return 1;
    const hay = entry.hay.toLowerCase();
    const lab = entry.label.toLowerCase();
    let qi = 0, score = 0, streak = 0, prev = -2;
    for (let i = 0; i < hay.length && qi < q.length; i++) {
      if (hay[i] !== q[qi]) { streak = 0; continue; }
      score += 10 + (i === prev + 1 ? streak * 5 : 0);
      if (i === 0 || /[^a-z0-9]/.test(hay[i - 1])) score += 9;
      prev = i; qi++; streak++;
    }
    if (qi < q.length) return 0;
    if (lab.startsWith(q)) score += 40;
    else if (lab.indexOf(q) >= 0) score += 18;
    if (entry.section.toLowerCase().startsWith(q)) score += 6;
    return score - Math.min(24, Math.max(0, hay.length - q.length)) * 0.15;
  }

  // ── palette ──────────────────────────────────────────────────────────────
  let pal = null;
  let palState = { rows: [], active: 0, returnFocus: null, overlay: null };
  let drawerOverlay = null;
  const loginVisible = () => {
    const el = D.getElementById('login-screen');
    return !!el && el.style.display !== 'none' && getComputedStyle(el).display !== 'none';
  };
  // The palette must never open over a modal (or the login screen): it
  // painted at z-90 over everything and navigating away orphaned the form
  // underneath. Any registered overlay blocks it; Escape closes the top
  // overlay first, then Ctrl-K works again.
  const paletteBlocked = () => loginVisible()
    || (window.uiOverlay ? window.uiOverlay.depth() > 0 : false);

  function ensurePalette() {
    if (pal) return pal;
    const scrim = D.createElement('div');
    scrim.className = 'shell-pal-scrim';
    scrim.id = 'shell-pal';
    scrim.innerHTML = `
      <div class="shell-pal" role="dialog" aria-modal="true" aria-label="Command palette">
        <div class="shell-pal-head">
          <span class="material-symbols-outlined" aria-hidden="true">search</span>
          <input id="shell-pal-input" type="text" role="combobox" aria-expanded="true"
                 aria-controls="shell-pal-list" aria-autocomplete="list" aria-label="Search pages and sections"
                 placeholder="Jump to a page or section…" autocomplete="off" spellcheck="false">
          <button type="button" class="shell-pal-close" aria-label="Close palette"><span class="material-symbols-outlined" aria-hidden="true">close</span></button>
        </div>
        <div class="shell-pal-list" id="shell-pal-list" role="listbox" aria-label="Pages"></div>
        <div class="shell-pal-foot">
          <span><kbd class="ui-kbd">↑</kbd><kbd class="ui-kbd">↓</kbd> move</span>
          <span><kbd class="ui-kbd">Enter</kbd> open</span>
          <span><kbd class="ui-kbd">Esc</kbd> close</span>
          <span class="shell-pal-count" id="shell-pal-count"></span>
        </div>
      </div>`;
    D.body.appendChild(scrim);

    const input = scrim.querySelector('#shell-pal-input');
    const list = scrim.querySelector('#shell-pal-list');
    const closeBtn = scrim.querySelector('.shell-pal-close');

    input.addEventListener('input', () => renderPalette(input.value.trim().toLowerCase()));
    // Key handling lives on the scrim, not the input: Tab from the close button
    // must reach the same handler or focus escapes the dialog.
    scrim.addEventListener('keydown', onPaletteKey);
    // Belt and braces: anything that still tries to move focus outside the
    // dialog is pulled back to the input while the palette is open.
    D.addEventListener('focusin', (e) => {
      if (!pal || !pal.classList.contains('open')) return;
      if (!pal.contains(e.target)) pal.querySelector('#shell-pal-input').focus({ preventScroll: true });
    });
    closeBtn.addEventListener('click', closePalette);
    scrim.addEventListener('mousedown', (e) => { if (e.target === scrim) closePalette(); });
    list.addEventListener('mousemove', (e) => {
      const row = e.target.closest && e.target.closest('.shell-pal-row');
      if (row) setActive(Number(row.dataset.idx));
    });
    list.addEventListener('click', (e) => {
      const row = e.target.closest && e.target.closest('.shell-pal-row');
      if (row) activate(Number(row.dataset.idx));
    });
    pal = scrim;
    return pal;
  }

  function renderPalette(q) {
    const list = pal.querySelector('#shell-pal-list');
    const count = pal.querySelector('#shell-pal-count');
    const all = paletteIndex();
    let rows = all;
    if (q) {
      rows = all
        .map((e) => ({ e, s: fuzzy(q, e) }))
        .filter((r) => r.s > 0)
        .sort((a, b) => b.s - a.s)
        .map((r) => r.e);
    } else {
      const pins = pinnedIds();
      rows = all.slice().sort((a, b) => {
        const pa = pins.indexOf(a.id) >= 0 ? 1 : 0;
        const pb = pins.indexOf(b.id) >= 0 ? 1 : 0;
        return pb - pa;
      });
    }
    palState.rows = rows.slice(0, 60);
    palState.active = 0;
    list.innerHTML = '';
    if (!palState.rows.length) {
      const empty = D.createElement('div');
      empty.className = 'shell-pal-empty';
      empty.textContent = 'No page matches “' + q + '”';
      list.appendChild(empty);
      count.textContent = '0 / ' + all.length;
      return;
    }
    palState.rows.forEach((e, i) => {
      const row = D.createElement('div');
      row.className = 'shell-pal-row';
      row.id = 'shell-pal-row-' + i;
      row.dataset.idx = String(i);
      row.setAttribute('role', 'option');
      row.setAttribute('aria-selected', i === 0 ? 'true' : 'false');
      row.innerHTML = `<span class="material-symbols-outlined" aria-hidden="true" style="color:${esc(itemAccent(e.id))}">${esc(e.icon)}</span>` +
        `<span><b>${esc(e.label)}</b></span>` +
        `<span class="shell-pal-sec">${esc(e.section)}</span>`;
      list.appendChild(row);
    });
    count.textContent = palState.rows.length + ' / ' + all.length;
    syncActive();
  }

  function setActive(i) {
    if (!palState.rows.length) return;
    palState.active = Math.max(0, Math.min(palState.rows.length - 1, i));
    syncActive();
  }

  function syncActive() {
    const list = pal.querySelector('#shell-pal-list');
    if (!list) return;
    list.querySelectorAll('.shell-pal-row').forEach((row) => {
      const on = Number(row.dataset.idx) === palState.active;
      row.setAttribute('aria-selected', on ? 'true' : 'false');
    });
    const cur = list.querySelector('.shell-pal-row[aria-selected="true"]');
    const input = pal.querySelector('#shell-pal-input');
    if (cur) {
      input.setAttribute('aria-activedescendant', cur.id);
      if (cur.scrollIntoView) cur.scrollIntoView({ block: 'nearest' });
    } else {
      input.removeAttribute('aria-activedescendant');
    }
  }

  async function activate(i) {
    const entry = palState.rows[i];
    if (!entry) return;
    closePalette();
    if (typeof window.__omniSettingsDirty === 'function' && window.__omniSettingsDirty()) {
      const leave = await confirmLeave(
        'You have unsaved settings changes. Leave without saving them?');
      if (!leave) return;
    }
    if (typeof setPage !== 'function' || typeof PAGES === 'undefined' || !PAGES[entry.page]) return;
    setPage(entry.page, { itemId: entry.id, push: true });
  }

  function onPaletteKey(e) {
    if (e.key === 'ArrowDown') { e.preventDefault(); setActive(palState.active + 1); return; }
    if (e.key === 'ArrowUp') { e.preventDefault(); setActive(palState.active - 1); return; }
    if (e.key === 'Home') { e.preventDefault(); setActive(0); return; }
    if (e.key === 'End') { e.preventDefault(); setActive(palState.rows.length - 1); return; }
    if (e.key === 'Enter') {
      // Let the close button's native activation run; intercepting Enter here
      // navigated to the selected row instead of closing the palette.
      if (e.target && e.target.closest && e.target.closest('.shell-pal-close')) return;
      e.preventDefault(); e.stopPropagation(); activate(palState.active); return;
    }
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); closePalette(); return; }
    if (e.key === 'Tab') {
      // two focusables inside the dialog: cycle between them, never escape.
      e.preventDefault();
      const input = pal.querySelector('#shell-pal-input');
      const closeBtn = pal.querySelector('.shell-pal-close');
      const to = D.activeElement === input ? closeBtn : input;
      to.focus();
      return;
    }
  }

  function openPalette() {
    ensurePalette();
    if (pal.classList.contains('open')) return;
    if (paletteBlocked()) return;
    palState.returnFocus = D.activeElement;
    palState.overlay = window.uiOverlay ? window.uiOverlay.push(pal, 'palette') : null;
    pal.classList.add('open');
    const input = pal.querySelector('#shell-pal-input');
    input.value = '';
    renderPalette('');
    input.focus({ preventScroll: true });
    D.body.style.overflow = 'hidden';
    const qn = D.getElementById('quick-nav');
    if (qn) qn.setAttribute('aria-expanded', 'true');
  }

  function closePalette() {
    if (!pal || !pal.classList.contains('open')) return;
    if (palState.overlay) { palState.overlay.release(); palState.overlay = null; }
    pal.classList.remove('open');
    D.body.style.overflow = '';
    const qn = D.getElementById('quick-nav');
    if (qn) qn.setAttribute('aria-expanded', 'false');
    const back = palState.returnFocus;
    palState.returnFocus = null;
    if (back && back.focus && D.contains(back)) back.focus({ preventScroll: true });
  }

  // ── language picker + unsaved-changes confirm ───────────────────────────
  // app.js owns loadPack/buildSidebar/setPage and the legacy #modal; this
  // dialog reuses those globals and never opens the legacy modal. If a
  // global is missing (partial boot), choosing still stores the locale
  // and reloads rather than pretending it applied.
  let langScrim = null;
  let langState = { returnFocus: null, overlay: null, langs: null, busy: false };
  let confirmScrim = null;
  let confirmResolve = null;
  let confirmReturnFocus = null;

  function syncLangLabel() {
    const btn = D.getElementById('lang-selector');
    const label = D.getElementById('lang-label');
    if (!btn || !label) return;
    const code = (label.textContent || 'EN').trim();
    const name = code.toUpperCase().startsWith('ZH') ? '中文 (Chinese)' : 'English';
    const want = 'Language: ' + name + '. Change language';
    if (btn.getAttribute('aria-label') !== want) btn.setAttribute('aria-label', want);
  }

  function trapTab(e, rootEl) {
    const items = [...rootEl.querySelectorAll('button:not([disabled]), [tabindex]:not([tabindex="-1"])')]
      .filter((el) => el.offsetParent !== null || el === D.activeElement);
    if (!items.length) { e.preventDefault(); return; }
    const first = items[0]; const last = items[items.length - 1];
    if (e.shiftKey && (D.activeElement === first || !rootEl.contains(D.activeElement))) {
      e.preventDefault(); last.focus({ preventScroll: true });
    } else if (!e.shiftKey && (D.activeElement === last || !rootEl.contains(D.activeElement))) {
      e.preventDefault(); first.focus({ preventScroll: true });
    }
  }

  function ensureConfirm() {
    if (confirmScrim) return confirmScrim;
    const scrim = D.createElement('div');
    scrim.className = 'shell-confirm-scrim';
    scrim.innerHTML = `
      <div class="shell-confirm" role="alertdialog" aria-modal="true"
           aria-labelledby="shell-confirm-title" aria-describedby="shell-confirm-text">
        <div class="shell-lang-head"><h2 id="shell-confirm-title">Unsaved changes</h2></div>
        <p id="shell-confirm-text"></p>
        <div class="shell-confirm-actions">
          <button type="button" class="ui-btn ghost" data-confirm="stay">Stay and keep editing</button>
          <button type="button" class="ui-btn" data-confirm="leave">Leave without saving</button>
        </div>
      </div>`;
    D.body.appendChild(scrim);
    scrim.addEventListener('click', (e) => {
      const b = e.target.closest && e.target.closest('[data-confirm]');
      if (b) closeConfirm(b.dataset.confirm === 'leave');
      else if (e.target === scrim) closeConfirm(false);
    });
    scrim.addEventListener('keydown', (e) => {
      if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); closeConfirm(false); }
      else if (e.key === 'Tab') trapTab(e, scrim);
    });
    D.addEventListener('focusin', (e) => {
      if (!confirmScrim || !confirmScrim.classList.contains('open')) return;
      if (!confirmScrim.contains(e.target)) {
        const stay = confirmScrim.querySelector('[data-confirm="stay"]');
        if (stay) stay.focus({ preventScroll: true });
      }
    });
    confirmScrim = scrim;
    return scrim;
  }
  function closeConfirm(answer) {
    if (!confirmScrim || !confirmScrim.classList.contains('open')) return;
    confirmScrim.classList.remove('open');
    D.body.style.overflow = '';
    const resolve = confirmResolve; confirmResolve = null;
    const back = confirmReturnFocus; confirmReturnFocus = null;
    if (back && back.focus && D.contains(back)) back.focus({ preventScroll: true });
    if (resolve) resolve(!!answer);
  }
  // Resolves true only when the operator explicitly chooses to leave.
  // Cancel is first in Tab order and receives initial focus.
  function confirmLeave(message) {
    ensureConfirm();
    if (confirmResolve) return Promise.resolve(false);
    confirmScrim.querySelector('#shell-confirm-text').textContent = message
      || 'You have unsaved changes. Leave without saving them?';
    confirmReturnFocus = D.activeElement;
    confirmScrim.classList.add('open');
    D.body.style.overflow = 'hidden';
    const stay = confirmScrim.querySelector('[data-confirm="stay"]');
    if (stay) stay.focus({ preventScroll: true });
    return new Promise((resolve) => { confirmResolve = resolve; });
  }
  window.__omniConfirmLeave = confirmLeave;

  function ensureLang() {
    if (langScrim) return langScrim;
    const scrim = D.createElement('div');
    scrim.className = 'shell-lang-scrim';
    scrim.innerHTML = `
      <div class="shell-lang" id="shell-lang-dialog" role="dialog" aria-modal="true" aria-labelledby="shell-lang-title">
        <div class="shell-lang-head">
          <h2 id="shell-lang-title">Language</h2>
          <button type="button" class="icon-btn shell-lang-close" aria-label="Close language picker">
            <span class="material-symbols-outlined" aria-hidden="true">close</span>
          </button>
        </div>
        <div class="shell-lang-list" role="group" aria-label="Languages"></div>
      </div>`;
    D.body.appendChild(scrim);
    scrim.querySelector('.shell-lang-close').addEventListener('click', closeLang);
    scrim.addEventListener('mousedown', (e) => { if (e.target === scrim) closeLang(); });
    scrim.addEventListener('keydown', (e) => {
      if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); closeLang(); return; }
      if (e.key === 'Tab') { trapTab(e, scrim); return; }
      if (['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) {
        const opts = [...scrim.querySelectorAll('.shell-lang-opt:not([disabled])')];
        if (!opts.length) return;
        e.preventDefault();
        const i = opts.indexOf(D.activeElement);
        const next = e.key === 'Home' ? opts[0]
          : e.key === 'End' ? opts[opts.length - 1]
          : opts[(i + (e.key === 'ArrowDown' ? 1 : -1) + opts.length) % opts.length];
        if (next) next.focus({ preventScroll: true });
      }
    });
    D.addEventListener('focusin', (e) => {
      if (!langScrim || !langScrim.classList.contains('open')) return;
      if (confirmScrim && confirmScrim.classList.contains('open')) return;
      if (!langScrim.contains(e.target)) {
        const cur = langScrim.querySelector('.shell-lang-opt[aria-current="true"]')
          || langScrim.querySelector('.shell-lang-opt, .shell-lang-close');
        if (cur) cur.focus({ preventScroll: true });
      }
    });
    langScrim = scrim;
    return scrim;
  }

  async function openLang() {
    if (loginVisible() || (window.uiOverlay && window.uiOverlay.depth() > 0
        && !(langScrim && langScrim.classList.contains('open')))) return;
    ensureLang();
    if (langScrim.classList.contains('open')) return;
    langState.returnFocus = D.activeElement;
    langState.overlay = window.uiOverlay ? window.uiOverlay.push(langScrim, 'language') : null;
    langScrim.classList.add('open');
    D.body.style.overflow = 'hidden';
    const btn = D.getElementById('lang-selector');
    if (btn) btn.setAttribute('aria-expanded', 'true');
    const list = langScrim.querySelector('.shell-lang-list');
    list.innerHTML = '<p class="shell-lang-error" role="status" style="color:var(--color-text-muted)">Loading languages…</p>';
    langScrim.querySelector('.shell-lang-close').focus({ preventScroll: true });
    try {
      if (!langState.langs) {
        const r = await fetch('/dashboard/languages.json');
        if (!r.ok) throw new Error('HTTP ' + r.status);
        const data = await r.json();
        langState.langs = Array.isArray(data) ? data : [];
      }
    } catch (err) {
      list.innerHTML = '';
      const p = D.createElement('p');
      p.className = 'shell-lang-error'; p.setAttribute('role', 'alert');
      p.textContent = 'Could not load the language list. Close this and try again, '
        + 'or use Settings → Appearance.';
      list.appendChild(p);
      return;
    }
    if (!langScrim.classList.contains('open')) return;
    const current = LS.get('omniroute_locale', '')
      || D.documentElement.lang || 'en';
    list.innerHTML = '';
    for (const l of langState.langs) {
      if (!l || !l.code) continue;
      const b = D.createElement('button');
      b.type = 'button'; b.className = 'shell-lang-opt'; b.dataset.lang = l.code;
      const isCur = l.code === current
        || (/^zh/i.test(l.code) && /^zh/i.test(current));
      if (isCur) b.setAttribute('aria-current', 'true');
      b.innerHTML = '<span aria-hidden="true">' + esc(l.flag || '') + '</span>'
        + '<b>' + esc(l.native || l.name || l.code) + '</b>'
        + '<span class="shell-lang-en">' + esc(l.english || '') + '</span>'
        + (isCur ? '<span class="material-symbols-outlined shell-lang-check" aria-hidden="true">check</span>' : '');
      b.addEventListener('click', () => chooseLang(l));
      list.appendChild(b);
    }
    if (!list.children.length) {
      list.innerHTML = '<p class="shell-lang-error" role="alert">No languages are available.</p>';
      return;
    }
    const cur = list.querySelector('[aria-current="true"]') || list.querySelector('.shell-lang-opt');
    if (cur) cur.focus({ preventScroll: true });
  }

  function closeLang() {
    if (!langScrim || !langScrim.classList.contains('open')) return;
    if (langState.overlay) { langState.overlay.release(); langState.overlay = null; }
    langScrim.classList.remove('open');
    D.body.style.overflow = '';
    const btn = D.getElementById('lang-selector');
    if (btn) btn.setAttribute('aria-expanded', 'false');
    const back = langState.returnFocus; langState.returnFocus = null;
    const target = (back && D.contains(back)) ? back : btn;
    if (target && target.focus) target.focus({ preventScroll: true });
  }

  async function chooseLang(lang) {
    if (langState.busy || !lang || !lang.code) return;
    // Changing language re-renders the current page; a dirty settings
    // draft (security especially) would be lost in that remount.
    if (typeof window.__omniSettingsDirty === 'function' && window.__omniSettingsDirty()) {
      const leave = await confirmLeave(
        'You have unsaved settings changes. Changing language reloads this page '
        + 'and would lose them. Change language anyway?');
      if (!leave) return;
    }
    langState.busy = true;
    const code = lang.code;
    closeLang();
    try {
      if (typeof loadPack === 'function') await loadPack(code);
      LS.set('omniroute_locale', code);
      if (window.__backendUi) {
        window.__backendUi.patch({ locale: /^zh/i.test(code) ? 'zh' : 'en' })
          .catch(() => { if (typeof toast === 'function') toast('Language changed here, but saving it on the gateway failed', false); });
      }
      D.cookie = 'omniroute_locale=' + code + '; Path=/dashboard; Max-Age=31536000; SameSite=Lax';
      D.documentElement.lang = code;
      D.documentElement.dir = ['ar', 'fa', 'he', 'ur'].includes(code) ? 'rtl' : 'ltr';
      const flag = D.getElementById('lang-flag');
      const label = D.getElementById('lang-label');
      if (flag) flag.textContent = lang.flag || '🌐';
      if (label) label.textContent = String(lang.code || code).toUpperCase();
      syncLangLabel();
      try {
        if (typeof T === 'function') {
          const setText = (id, key, fb) => { const el = D.getElementById(id); if (el) el.textContent = T(key) || fb; };
          setText('svc-restart-label', 'sidebar.restart', 'Restart');
          setText('svc-stop-label', 'sidebar.shutdown', 'Stop');
          setText('quick-nav-label', 'common.quickNavigation', 'Quick navigation');
          const nav = D.getElementById('nav-search');
          if (nav) nav.placeholder = T('common.search') || 'Search';
        }
      } catch (e) {}
      const nav = D.getElementById('nav-search');
      if (typeof buildSidebar === 'function') buildSidebar(nav ? nav.value : '');
      if (typeof setPage === 'function'
          && typeof CURRENT_PAGE === 'string' && CURRENT_PAGE) {
        setPage(CURRENT_PAGE);
      }
    } finally { langState.busy = false; }
  }

  // ── density ──────────────────────────────────────────────────────────────
  function applyDensity(mode, persist) {
    const m = mode === 'compact' ? 'compact' : 'comfortable';
    root.dataset.density = m;
    const btn = D.getElementById('shell-density');
    if (btn) {
      btn.setAttribute('aria-pressed', m === 'compact' ? 'true' : 'false');
      btn.setAttribute('aria-label', 'Row density: ' + m + ' (activate for ' + (m === 'compact' ? 'comfortable' : 'compact') + ')');
      btn.title = 'Density: ' + m;
      const icon = btn.querySelector('.material-symbols-outlined');
      if (icon) icon.textContent = m === 'compact' ? 'density_small' : 'density_medium';
    }
    if (persist) LS.set(KEY.density, m);
  }
  function initDensity() {
    applyDensity(LS.get(KEY.density, 'comfortable'), false);
  }
  function mountDensityButton() {
    if (D.getElementById('shell-density')) return;
    const bar = D.getElementById('topbar');
    if (!bar) return;
    const btn = D.createElement('button');
    btn.id = 'shell-density';
    btn.type = 'button';
    btn.className = 'icon-btn';
    btn.innerHTML = '<span class="material-symbols-outlined" aria-hidden="true">density_medium</span>';
    btn.addEventListener('click', () => {
      applyDensity(root.dataset.density === 'compact' ? 'comfortable' : 'compact', true);
    });
    const qn = D.getElementById('quick-nav');
    if (qn && qn.parentElement === bar) qn.insertAdjacentElement('afterend', btn);
    else bar.appendChild(btn);
    applyDensity(root.dataset.density || LS.get(KEY.density, 'comfortable'), false);
  }

  // ── topbar: make the Ctrl K hint real ────────────────────────────────────
  function mountQuickNav() {
    const qn = D.getElementById('quick-nav');
    if (!qn) return;
    qn.setAttribute('tabindex', '0');
    qn.setAttribute('role', 'button');
    qn.setAttribute('aria-keyshortcuts', 'Control+K Meta+K');
    qn.setAttribute('aria-haspopup', 'dialog');
    qn.setAttribute('aria-expanded', 'false');
    qn.setAttribute('aria-label', 'Quick navigation — open command palette (Ctrl K)');
    qn.title = 'Command palette — Ctrl K';
    let kbd = qn.querySelector('kbd');
    if (!kbd) { kbd = D.createElement('kbd'); qn.appendChild(kbd); }
    kbd.textContent = 'Ctrl K';
    kbd.setAttribute('aria-hidden', 'true');
    qn.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); e.stopPropagation(); openPalette(); }
    });
  }

  // ── health dot: aria-label synced to the title app.js writes ─────────────
  function syncHealthDot() {
    const dot = D.getElementById('health-dot');
    if (!dot) return;
    const state = dot.title || (dot.classList.contains('ok') ? 'healthy' : 'unreachable');
    dot.setAttribute('role', 'img');
    if (dot.tabIndex < 0) dot.tabIndex = 0; // status text is otherwise mouse-title only
    const label = 'Service health: ' + state;
    if (dot.getAttribute('aria-label') !== label) dot.setAttribute('aria-label', label);
  }

  // ── sidebar drawer / collapse ────────────────────────────────────────────
  function setSb(state, persist) {
    root.dataset.sb = state;
    if (state === 'open' && mqMobile.matches && !drawerOverlay && window.uiOverlay) {
      drawerOverlay = window.uiOverlay.push(D.getElementById('sidebar'), 'drawer-nav');
    } else if (state !== 'open' && drawerOverlay) {
      drawerOverlay.release();
      drawerOverlay = null;
      const sb = D.getElementById('sidebar');
      if (sb) sb.style.zIndex = '';
    }
    if (persist) LS.set(KEY.sidebar, state);
    const scrim = D.querySelector('.shell-scrim');
    if (scrim) scrim.hidden = state !== 'open';
    const tgl = D.getElementById('sidebar-toggle');
    if (tgl) {
      const expanded = state === 'open' || state === 'shown';
      tgl.setAttribute('aria-expanded', expanded ? 'true' : 'false');
      tgl.setAttribute('aria-controls', 'sidebar');
      tgl.title = expanded ? 'Hide sidebar' : 'Show sidebar';
    }
  }
  // Closing the mobile drawer must not strand focus inside the now-hidden
  // sidebar: send it to the toggle (Esc/scrim) or the page (after navigating).
  function closeDrawer(focusTarget) {
    if (root.dataset.sb !== 'open') return;
    setSb('closed', false);
    const el = focusTarget === 'page' ? D.getElementById('page') : D.getElementById('sidebar-toggle');
    if (el) el.focus({ preventScroll: true });
  }
  function toggleSidebar() {
    if (mqMobile.matches) {
      const open = root.dataset.sb === 'open';
      if (open) { closeDrawer('toggle'); return; }
      setSb('open', false);
      const first = D.querySelector('#sidebar-nav a, #sidebar-nav .grp-toggle');
      if (first) first.focus({ preventScroll: true });
    } else {
      setSb(root.dataset.sb === 'hidden' ? 'shown' : 'hidden', true);
    }
  }
  function initSidebarState() {
    if (!D.querySelector('.shell-scrim')) {
      const scrim = D.createElement('div');
      scrim.className = 'shell-scrim';
      scrim.hidden = true;
      scrim.addEventListener('click', () => closeDrawer('toggle'));
      D.body.appendChild(scrim);
    }
    const saved = LS.get(KEY.sidebar, 'shown');
    setSb(mqMobile.matches ? 'closed' : (saved === 'hidden' ? 'hidden' : 'shown'), false);
    if (mqMobile.addEventListener) {
      mqMobile.addEventListener('change', (ev) => {
        setSb(ev.matches ? 'closed' : (LS.get(KEY.sidebar, 'shown') === 'hidden' ? 'hidden' : 'shown'), false);
      });
    }
  }

  // ── event interception (capture phase: app.js binds on bubble) ───────────
  function wireKeys() {
    D.addEventListener('keydown', (e) => {
      const k = e.key || '';
      if ((e.ctrlKey || e.metaKey) && (k === 'k' || k === 'K')) {
        e.preventDefault();
        e.stopPropagation();
        if (pal && pal.classList.contains('open')) closePalette();
        else if (!paletteBlocked()) openPalette();
        return;
      }
      if (k === 'Escape') {
        if (confirmScrim && confirmScrim.classList.contains('open')) return; // dialog owns it
        if (langScrim && langScrim.classList.contains('open')) return; // dialog owns it
        if (pal && pal.classList.contains('open')) { e.preventDefault(); e.stopPropagation(); closePalette(); return; }
        // Only the top overlay answers Escape: a modal over the drawer
        // closes first, the drawer on the next press.
        const top = window.uiOverlay ? window.uiOverlay.top() : null;
        if (mqMobile.matches && root.dataset.sb === 'open' && (!top || top.kind === 'drawer-nav')) {
          e.stopPropagation(); closeDrawer('toggle');
        }
        return;
      }
      if (k === 'Tab' && mqMobile.matches && root.dataset.sb === 'open') {
        const top = window.uiOverlay ? window.uiOverlay.top() : null;
        if (top && top.kind !== 'drawer-nav') return; // modal above owns Tab
        const sb = D.getElementById('sidebar');
        if (!sb) return;
        const items = [...sb.querySelectorAll('a[href], button:not([disabled]), input:not([disabled]), [tabindex]:not([tabindex="-1"])')]
          .filter((el) => el.offsetParent !== null || el === D.activeElement);
        if (!items.length) { e.preventDefault(); return; }
        const first = items[0];
        const last = items[items.length - 1];
        if (e.shiftKey && (D.activeElement === first || !sb.contains(D.activeElement))) {
          e.preventDefault(); last.focus({ preventScroll: true });
        } else if (!e.shiftKey && (D.activeElement === last || !sb.contains(D.activeElement))) {
          e.preventDefault(); first.focus({ preventScroll: true });
        }
      }
    }, true);

    D.addEventListener('click', (e) => {
      const t = e.target && e.target.closest ? e.target : null;
      if (!t) return;
      // Navigating from the mobile drawer closes it; otherwise the new page
      // renders behind the drawer and scrim.
      if (mqMobile.matches && root.dataset.sb === 'open' && t.closest('#sidebar-nav a')) {
        window.setTimeout(() => closeDrawer('page'), 0);
      }
      if (t.closest('#sidebar-toggle')) {
        e.preventDefault();
        e.stopPropagation();
        toggleSidebar();
        return;
      }
      if (t.closest('#quick-nav')) {
        e.preventDefault();
        e.stopPropagation();
        openPalette();
        return;
      }
      if (t.closest('#lang-selector')) {
        // Capture phase: app.js's bubble handler would open the legacy
        // #modal with click-only rows. This dialog replaces that path.
        e.preventDefault();
        e.stopPropagation();
        openLang();
      }
    }, true);
  }

  // ── observer: one mechanism, documented at the top of this file ──────────
  // A macrotask, not requestAnimationFrame: rAF is suspended in a background
  // tab, and the shell must be decorated even when the dashboard boots hidden.
  let pending = false;
  function schedule() {
    if (pending) return;
    pending = true;
    window.setTimeout(() => {
      pending = false;
      try { decorateSidebar(); decoratePage(); syncHealthDot(); syncLangLabel(); } catch (err) { console.error('shell decoration failed', err); }
    }, 0);
  }

  function observe() {
    const mo = new MutationObserver(schedule);
    const nav = D.getElementById('sidebar-nav');
    const page = D.getElementById('page');
    if (nav) mo.observe(nav, { childList: true });
    if (page) mo.observe(page, { childList: true });
    const dot = D.getElementById('health-dot');
    if (dot) mo.observe(dot, { attributes: true, attributeFilter: ['class', 'title'] });
  }

  // ── boot ─────────────────────────────────────────────────────────────────
  function boot() {
    applyStyle(CSS);
    initDensity();
    mountDensityButton();
    mountQuickNav();
    initSidebarState();
    ensurePalette();
    wireKeys();
    wireSidebarKeys();
    observe();
    decorateSidebar();
    decoratePage();
    syncHealthDot();
    syncLangLabel();
  }

  if (D.readyState === 'loading') D.addEventListener('DOMContentLoaded', boot);
  else boot();

  window.__shellLane5 = {
    tokens: KEY,
    index: paletteIndex,
    decorate: () => { decorateSidebar(); decoratePage(); },
    openPalette,
    closePalette,
    openLang,
    closeLang,
    confirmLeave,
    setDensity: (m) => applyDensity(m, true),
    pinnedIds,
  };
})();

