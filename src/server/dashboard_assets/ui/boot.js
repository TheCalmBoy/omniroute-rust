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
