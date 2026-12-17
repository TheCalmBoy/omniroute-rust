// ui/boot.js — shared UI primitives + re-dispatch after page modules load.
//
// app.js renders the initial page while it is still executing, before the
// pages/*.js scripts below it have replaced PAGES.<id>. One re-dispatch fixes
// the boot screen; every later navigation picks the module up on its own.
// `PAGES` and `CURRENT_PAGE` are classic-script top-level bindings, so they are
// shared with this file without any export.
//
// Primitives live here, not in a new ui/primitives.js, because dashboard.rs
// embeds an explicit asset list: a new file would 404 in the real binary
// (the preview harness serves from disk and would mask it, the same trap as
// pages/home.js). If eris adds ui/primitives.js to the embed list, this block
// can move there unchanged. Patterns follow the WAI-ARIA APG dialog pattern
// and unify the drawer/modal shells combos.js, keys.js and providers.js each
// hand-rolled: role=dialog, aria-modal, labelledby, focus moved in on open,
// Tab trapped while open, Escape closes, focus returned on close.
(function () {
  // One shared stylesheet tag per lane: a page module ships its own rules
  // without a second Rust include and without touching app.css.
  window.uiStyle = function (id, css) {
    let el = document.getElementById('ui-style-' + id);
    if (!el) {
      el = document.createElement('style');
      el.id = 'ui-style-' + id;
      document.head.appendChild(el);
    }
    el.textContent = css;
  };

  // ── shared primitives: drawer / modal / toast / announce / states ──────
  const FOCUSABLE = 'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';
  let dialogSeq = 0;
  const dialogStack = []; // [{ scrim, prevFocus, prevOverflow, onClose, abort }]

  function focusables(root) {
    return [...root.querySelectorAll(FOCUSABLE)]
      .filter((el) => !el.hidden && el.offsetParent !== null);
  }

  function closeDialog() {
    const st = dialogStack.pop();
    if (!st) return;
    st.abort.abort();
    st.scrim.remove();
    if (!dialogStack.length) document.documentElement.style.overflow = st.prevOverflow || '';
    if (st.onClose) { try { st.onClose(); } catch (e) { console.error('dialog onClose failed', e); } }
    if (st.prevFocus && st.prevFocus.focus) { try { st.prevFocus.focus(); } catch (e) { /* gone */ } }
  }

  // openDialog({ kind: 'drawer'|'modal', title, body, foot, mount, onClose,
  //              initialFocus, dismissible }) -> dialog element.
  // Dialogs stack (a confirm modal can sit over a drawer); Escape and the
  // Tab trap act on the topmost dialog only, and closing it returns focus
  // to the control that opened it, inside the dialog underneath.
  function openDialog(opts) {
    const o = opts || {};
    const kind = o.kind === 'modal' ? 'modal' : 'drawer';
    const titleId = 'ui-dialog-title-' + (++dialogSeq);
    const scrim = document.createElement('div');
    scrim.className = 'ui-scrim' + (kind === 'modal' ? ' center' : '');
    scrim.innerHTML =
      '<div class="' + (kind === 'modal' ? 'ui-modal' : 'ui-drawer') + '" role="dialog" aria-modal="true" aria-labelledby="' + titleId + '" tabindex="-1">' +
        '<div class="ui-drawer-head"><h2 id="' + titleId + '"></h2>' +
          '<button type="button" class="ui-iconbtn" data-ui-close aria-label="Close" style="margin-left:auto">' +
            '<span class="material-symbols-outlined" aria-hidden="true">close</span></button>' +
        '</div>' +
        '<div class="ui-drawer-body">' + (o.body || '') + '</div>' +
        (o.foot ? '<div class="ui-drawer-foot">' + o.foot + '</div>' : '') +
      '</div>';
    // Title via textContent: callers pass plain text, never markup.
    scrim.querySelector('h2').textContent = o.title || '';
    document.body.appendChild(scrim);
    const dialog = scrim.firstElementChild;
    const abort = new AbortController();
    const ac = abort.signal;
    const state = {
      scrim,
      prevFocus: document.activeElement,
      prevOverflow: document.documentElement.style.overflow,
      onClose: o.onClose,
      abort,
    };
    scrim.style.zIndex = String(60 + dialogStack.length * 10);
    dialogStack.push(state);
    document.documentElement.style.overflow = 'hidden';
    scrim.querySelector('[data-ui-close]').addEventListener('click', closeDialog, { signal: ac });
    if (o.dismissible !== false) {
      scrim.addEventListener('mousedown', (e) => { if (e.target === scrim) closeDialog(); }, { signal: ac });
    }
    document.addEventListener('keydown', (e) => {
      if (dialogStack[dialogStack.length - 1] !== state) return;
      if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); closeDialog(); return; }
      if (e.key !== 'Tab') return;
      const items = focusables(dialog);
      if (!items.length) { e.preventDefault(); dialog.focus(); return; }
      const first = items[0];
      const last = items[items.length - 1];
      if (e.shiftKey && (document.activeElement === first || !dialog.contains(document.activeElement))) {
        e.preventDefault(); last.focus();
      } else if (!e.shiftKey && (document.activeElement === last || !dialog.contains(document.activeElement))) {
        e.preventDefault(); first.focus();
      }
    }, { signal: ac, capture: true });
    if (o.mount) { try { o.mount(dialog); } catch (e) { console.error('dialog mount failed', e); } }
    const initial = (o.initialFocus && dialog.querySelector(o.initialFocus)) || focusables(dialog)[0] || dialog;
    try { initial.focus(); } catch (e) { /* noop */ }
    return dialog;
  }

  // aria-live announcements: polite for status, assertive for errors. The
  // regions are created once and kept; text is set in a later frame so
  // screen readers pick up repeat messages.
  function liveRegion(kind) {
    const id = 'ui-live-' + kind;
    let el = document.getElementById(id);
    if (!el) {
      el = document.createElement('div');
      el.id = id;
      el.className = 'sr-only';
      el.setAttribute('role', kind === 'assertive' ? 'alert' : 'status');
      el.setAttribute('aria-live', kind);
      document.body.appendChild(el);
    }
    return el;
  }
  function announce(msg, assertive) {
    const el = liveRegion(assertive ? 'assertive' : 'polite');
    el.textContent = '';
    requestAnimationFrame(() => { el.textContent = String(msg == null ? '' : msg); });
  }

  // Toast on the existing #toast element, but announced and with a single
  // timer (the legacy toast() stacked timeouts, so a second message could
  // be hidden early by the first one's timer).
  let toastTimer = null;
  function uiToast(msg, ok = true) {
    const text = typeof msg === 'string' ? msg : ((msg && msg.detail) || (msg && msg.ok ? 'saved ✓' : 'error'));
    const t = document.getElementById('toast');
    if (t) {
      t.textContent = text;
      t.style.background = ok ? 'var(--ok)' : 'var(--bad)';
      t.style.opacity = 1;
      if (toastTimer) clearTimeout(toastTimer);
      toastTimer = setTimeout(() => { t.style.opacity = 0; }, 2400);
    }
    announce(text, !ok);
  }

  // Mandatory list states (UI-PLAN): loading / empty / error with retry.
  const escHtml = (s) => (typeof esc === 'function' ? esc(s) : String(s == null ? '' : s));
  const stateLoading = (label) =>
    '<div class="ui-empty" role="status"><div class="ui-skel" style="width:min(320px,80%)" aria-hidden="true"></div>' +
    '<span>' + escHtml(label || 'Loading…') + '</span></div>';
  const stateEmpty = (icon, text, actionHtml) =>
    '<div class="ui-empty"><span class="material-symbols-outlined" aria-hidden="true">' + escHtml(icon || 'inbox') + '</span>' +
    '<span>' + escHtml(text || 'Nothing here yet.') + '</span>' + (actionHtml || '') + '</div>';
  const stateError = (text, retryAttrs) =>
    '<div class="ui-error" role="alert">' + escHtml(text || 'Something went wrong.') +
    ' <button type="button" class="ui-btn ghost" ' + (retryAttrs || '') + '>Retry</button></div>';

  window.uiPrimitives = {
    openDrawer: (opts) => openDialog({ ...(opts || {}), kind: 'drawer' }),
    openModal: (opts) => openDialog({ ...(opts || {}), kind: 'modal' }),
    closeDialog,
    announce,
    toast: uiToast,
    stateLoading,
    stateEmpty,
    stateError,
  };

  // Preact pages are ES modules: a module has its own scope, so it cannot see
  // the classic script's top-level `PAGES` binding. Export the two things a
  // module needs, and let a module register through one call that re-renders if
  // its page is already on screen.
  window.PAGES = PAGES;
  window.registerPage = function (id, page) {
    PAGES[id] = page;
    try {
      if (typeof CURRENT_PAGE === 'string' && CURRENT_PAGE === id && typeof setPage === 'function') {
        setPage(id, { sync: false });
      }
    } catch (e) {
      console.error('registerPage re-render failed for', id, e);
    }
  };

  function redispatch() {
    try {
      if (typeof setPage === 'function' && typeof CURRENT_PAGE === 'string') {
        setPage(CURRENT_PAGE, { sync: false });
      }
    } catch (e) {
      console.error('ui boot re-dispatch failed', e);
    }
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', redispatch);
  else redispatch();
})();
