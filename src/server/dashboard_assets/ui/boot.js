// ui/boot.js — re-dispatch after the page modules have loaded.
//
// app.js renders the initial page while it is still executing, before the
// pages/*.js scripts below it have replaced PAGES.<id>. One re-dispatch fixes
// the boot screen; every later navigation picks the module up on its own.
// `PAGES` and `CURRENT_PAGE` are classic-script top-level bindings, so they are
// shared with this file without any export.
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
