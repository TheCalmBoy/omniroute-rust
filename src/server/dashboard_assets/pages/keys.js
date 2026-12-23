// pages/keys.js — Lane 3: the API keys page and the Endpoints page.
//
// Registers PAGES.apikeys and PAGES.endpoints. Both are rebuilt on the shared
// `ui-*` primitives from ui/ui.css; everything page-specific (markup behaviour
// and the `keys-*` layout rules) lives in this one file.
//
// Behaviour carried over from the legacy pages in app.js:
//   API keys — search, status filter, create (name + role + access mode),
//   reveal (audited POST) → click-to-copy, hide again, edit model access
//   (all | restricted over models + combos + bare ids), enable/disable,
//   rotate, delete.
//   Endpoints — public/local base URL with copy, test link, local server id,
//   tunnel states, custom system prompt toggle, endpoints with copy.
(function () {
  'use strict';

  // ── translation shorthands (same namespaces the legacy pages used) ──────
  const aw = (k, fb) => T('apiManager.' + k) || fb;
  const ew = (k, fb) => T('endpoints.' + k) || fb;
  const cw = (k, fb) => T('common.' + k) || fb;

  // ── styles: one tag per lane, same id ui/boot.js would use ─────────────
  // uiStyle() is defined by ui/boot.js, which loads *after* pages/*.js, so it
  // is not callable at module load time — inject lazily, on first render.
  const CSS = `
/* ── API keys ─────────────────────────────────────────────────────────── */
#keys-page .keys-card { overflow: hidden; border-radius: 14px; }
#keys-page .ui-phead h1 { letter-spacing: -.02em; }
#keys-page .keys-tbl thead th {
  font-size: 12px; letter-spacing: .08em; text-transform: uppercase;
  color: var(--color-text-muted); font-weight: 600;
}
#keys-page .keys-tbl tbody tr { transition: background .12s ease; }
#keys-page .keys-tbl tbody tr:hover { background: var(--table-row-hover); }
#keys-page .keys-tbl tbody td { padding-top: 10px; padding-bottom: 10px; vertical-align: middle; }

/* ONE toolbar row: search · status segments · Filters (popover) · New key.
   .ui-toolbar is the kit's single-row strip; the rules below only tighten
   its geometry to this page (40px controls, pill segments) and let the
   filters popover escape the strip. */
.keys-toolbar {
  position: relative;
  gap: var(--sp-2);
  padding: var(--sp-2) var(--sp-4);
  flex-wrap: nowrap;
  overflow: visible;
}
.keys-toolbar .ui-search {
  flex: 0 1 264px; min-width: 160px;
  height: 40px; border-radius: 9999px; padding: 0 var(--sp-3);
}
.keys-toolbar .ui-search input { font-size: 14px; }
.keys-toolbar .ui-search .material-symbols-outlined { font-size: 18px; }
.keys-toolbar .ui-btn {
  height: 40px; border-radius: 9999px;
  padding: 0 var(--sp-4); font-size: 13.5px;
}
.keys-toolbar .ui-btn .material-symbols-outlined { font-size: 18px; }
.keys-toolbar .ui-spacer { margin-left: auto; }

.keys-seg { height: 40px; border-radius: 9999px; padding: 3px; gap: 2px; flex: none; }
.keys-seg button {
  display: inline-flex; align-items: center;
  height: 32px; border-radius: 9999px;
  padding: 0 var(--sp-3); font-size: 13px; white-space: nowrap;
}
.keys-seg-n { margin-left: 5px; color: var(--color-text-muted); font-variant-numeric: tabular-nums; }
.ui-seg button[aria-pressed="true"] .keys-seg-n { color: inherit; opacity: .75; }

/* filters popover — same anatomy as the providers page, page-scoped prefix */
.keys-fwrap { position: relative; display: inline-flex; flex: none; }
.keys-pop {
  position: absolute; top: calc(100% + 8px); right: 0; z-index: 40;
  width: 320px; max-width: calc(100vw - 32px);
  padding: var(--sp-3); display: grid; gap: var(--sp-3);
  background: var(--color-surface); border: 1px solid var(--color-border);
  border-radius: 12px;
  box-shadow: 0 16px 40px rgba(0, 0, 0, .38);
}
.keys-pop[hidden] { display: none; }
.keys-pop-group { display: grid; gap: 6px; }
.keys-pop .ui-seg { height: 32px; padding: 2px; }
.keys-pop .ui-seg button { height: 32px; padding: 0 var(--sp-2); font-size: 12px; }
.keys-pop .ui-btn { height: 32px; padding: 0 var(--sp-2); font-size: 12px; border-radius: 9999px; }
.keys-pop-foot {
  display: flex; align-items: center; justify-content: space-between; gap: var(--sp-2);
  padding-top: var(--sp-2); border-top: 1px solid var(--table-cell-border);
}
.keys-pop-n { font-size: var(--fs-2); font-variant-numeric: tabular-nums; }
.keys-fbtn[aria-expanded="true"] { background: var(--color-surface); color: var(--color-text-main); }

.keys-tblwrap { overflow-x: auto; }
/* fixed columns keep the masked key, which grows on reveal, in the widest slot */
.keys-tbl thead th:nth-child(1) { width: 240px; }
.keys-tbl thead th:nth-child(3) { width: 118px; }
.keys-tbl thead th:nth-child(4) { width: 100px; }
.keys-tbl thead th:nth-child(5) { width: 168px; }
.keys-tbl thead th:nth-child(6) { width: 150px; }
.keys-expires { white-space: nowrap; }
.keys-expires .is-expired { color: var(--ui-err); font-weight: 600; }
.keys-expires .is-soon { color: var(--ui-warn); }
.keys-expiry-row { display: flex; align-items: center; gap: var(--sp-3); flex-wrap: wrap; }
.keys-expiry-row .ui-input { flex: 1 1 220px; max-width: 300px; min-width: 0; }
.keys-expiry-bar { display: flex; align-items: center; gap: var(--sp-3); flex-wrap: wrap;
  padding: var(--sp-2) var(--sp-4); border-bottom: 1px solid var(--table-cell-border); }
.keys-expiry-bar .ui-input { flex: 0 1 240px; min-width: 0; }
.keys-tbl th.keys-a { width: 172px; }
.keys-tbl td.keys-a { text-align: right; }
.keys-tbl td.keys-name-c { max-width: 240px; }
#keys-page .keys-tbl tbody td { font-size: 14px; }
#keys-page .keys-tbl tbody td.ui-muted, #keys-page .keys-tbl tbody td .ui-small { font-size: var(--fs-2); }

.keys-name { display: flex; align-items: center; gap: var(--sp-2); min-width: 0; }
.keys-name > .material-symbols-outlined { font-size: 16px; color: var(--color-text-muted); flex: none; }
.keys-name-txt { display: flex; align-items: center; gap: 4px var(--sp-2); min-width: 0; flex: 1; flex-wrap: wrap; }
.keys-name-txt b {
  font-weight: 600; min-width: 0; flex: 1; letter-spacing: -.01em;
  overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
}
.keys-name-chips { display: flex; align-items: center; gap: 4px; flex: none; margin-left: auto; }

.keys-key { display: flex; align-items: center; gap: 6px; min-width: 0; }
.keys-key code {
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: var(--fs-2);
  color: var(--color-text-muted);
  background: var(--color-bg-alt);
  border: 1px solid var(--color-border);
  border-radius: var(--sp-1);
  padding: 2px 6px;
  max-width: 300px;
  overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
}
.keys-key code.is-shown {
  color: var(--color-text-main);
  border-color: color-mix(in srgb, var(--color-primary) 45%, transparent);
  white-space: normal; word-break: break-all;
  cursor: pointer;
  line-height: 1.35;
}
.keys-key .ui-iconbtn.is-busy { opacity: .7; }
.keys-key .ui-iconbtn.is-dead { opacity: .55; cursor: help; }
.keys-key .ui-iconbtn[aria-pressed="true"] { color: var(--color-primary); }

.keys-actions { display: flex; justify-content: flex-end; align-items: center; flex-wrap: wrap; gap: var(--sp-1); opacity: .9; }
.keys-actions .ui-iconbtn { width: 32px; height: 32px; flex: none; border-radius: 8px; }
.keys-actions .ui-iconbtn:hover { background: var(--table-row-hover); }
/* Armed "Confirm rotate/delete" takes its own line in the actions
   cell instead of overlapping the neighbouring icon buttons. */
.keys-actions .ui-armed { order: 10; flex-basis: auto; margin-left: auto; height: 32px; border-radius: 8px; }
.keys-limits { font-size: var(--fs-1); color: var(--color-text-muted); margin-top: 2px; line-height: 1.45; }
.keys-limits .is-capped { color: var(--ui-warn); font-weight: 600; }
.keys-limits-bar { display: flex; align-items: end; gap: var(--sp-3); flex-wrap: wrap; padding: var(--sp-2) var(--sp-4); border-bottom: 1px solid var(--table-cell-border); }
.keys-limits-bar .ui-field { gap: 4px; }
.keys-limits-bar .ui-input { width: 130px; }
.keys-tbl tr:hover .keys-actions,
.keys-tbl tr:focus-within .keys-actions { opacity: 1; }
.keys-actions .keys-danger { color: var(--ui-err); }
.keys-actions .ui-iconbtn.is-confirm { color: var(--ui-err); }

.keys-used { white-space: nowrap; }
.keys-used small { color: var(--color-text-muted); font-size: var(--fs-2); }
.keys-cell-lbl { display: none; }

.keys-tbl td.ui-statecell { height: auto; padding: 0; }

/* ── dialog: centred, not a drawer ────────────────────────────────────── */
.keys-scrim {
  position: fixed; inset: 0; z-index: 70;
  display: flex; align-items: center; justify-content: center;
  padding: var(--sp-4);
  background: rgba(5, 7, 11, .62);
}
.keys-modal {
  display: flex; flex-direction: column;
  width: min(920px, 100%);
  max-height: min(88vh, 780px);
  background: var(--color-surface);
  border: 1px solid var(--color-border);
  border-radius: var(--r-3);
  box-shadow: 0 24px 64px rgba(0, 0, 0, .45);
  overflow: hidden;
}
.keys-modal-head {
  display: flex; align-items: center; gap: var(--sp-2);
  padding: var(--sp-3) var(--sp-4);
  border-bottom: 1px solid var(--table-cell-border);
}
.keys-modal-head h2 {
  margin: 0; font-size: var(--fs-5); font-weight: 650; letter-spacing: -.01em;
  text-transform: none;
}
.keys-modal-head .keys-x { margin-left: auto; }
.keys-modal-body { flex: 1; min-height: 0; display: flex; flex-direction: column; overflow: auto; }
.keys-modal-body.pad { padding: var(--sp-4); gap: var(--sp-3); }
.keys-modal-foot {
  display: flex; align-items: center; gap: var(--sp-2);
  padding: var(--sp-3) var(--sp-4);
  border-top: 1px solid var(--table-cell-border);
}
.keys-modal-foot .ui-spacer { margin-left: auto; }
.keys-foot-hint { font-size: var(--fs-2); color: var(--color-text-muted); min-width: 0; }
.keys-foot-hint.warn { color: var(--ui-warn); }

.keys-modal-bar {
  display: flex; align-items: center; gap: var(--sp-2);
  padding: var(--sp-2) var(--sp-4);
  border-bottom: 1px solid var(--table-cell-border);
  flex-wrap: wrap;
}
.keys-modal-bar .ui-search { flex: 1 1 200px; min-width: 0; }
.keys-modal-bar .ui-search input { min-width: 0; width: 100%; }
/* app.css gives focused inputs their own border/bg, which doubles the
   ui-search shell border; keep the ring on the shell instead. */
#keys-page .ui-search input, #keys-dlg-root .ui-search input {
  border: 0; background: none; outline: none; box-shadow: none;
}
#keys-page .ui-search:focus-within, #keys-dlg-root .ui-search:focus-within {
  border-color: var(--color-primary);
}
.keys-count { font-size: var(--fs-2); color: var(--color-text-muted); font-variant-numeric: tabular-nums; white-space: nowrap; }

.keys-cols {
  flex: 1; min-height: 0;
  display: grid; grid-template-columns: minmax(0, 1.55fr) minmax(0, 1fr);
  overflow: hidden;
}
.keys-col { display: flex; flex-direction: column; min-height: 0; padding: var(--sp-3) var(--sp-4); }
.keys-col + .keys-col { border-left: 1px solid var(--table-cell-border); }
.keys-col-head { display: flex; align-items: baseline; gap: var(--sp-2); }
.keys-col-head .ui-muted { font-variant-numeric: tabular-nums; }
.keys-cols.is-off { opacity: .7; pointer-events: none; }

.keys-scroll {
  flex: 1; min-height: 140px; margin-top: var(--sp-2);
  overflow: auto;
  background: var(--color-bg-alt);
  border: 1px solid var(--color-border);
  border-radius: var(--r-1);
  padding: var(--sp-1) 0;
}
.keys-grouphead {
  position: sticky; top: 0; z-index: 1;
  display: flex; align-items: center; gap: 6px;
  padding: 6px var(--sp-3) 4px;
  background: var(--color-bg-alt);
  border-bottom: 1px solid var(--table-cell-border);
  font-size: 12px; letter-spacing: .1em; text-transform: uppercase;
  color: var(--color-text-muted);
}
.keys-grouphead .ui-chip { margin-left: auto; letter-spacing: 0; text-transform: none; }
label.keys-opt {
  display: flex; width: 100%; box-sizing: border-box; align-items: center; gap: var(--sp-2);
  padding: 3px var(--sp-3);
  font-size: var(--fs-3);
  cursor: pointer;
}
.keys-opt:hover { background: var(--table-row-hover); }
.keys-opt input { accent-color: var(--color-primary); margin: 0; flex: none; }
.keys-opt .m { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.keys-opt .ui-chip { margin-left: auto; flex: none; }
.keys-opt.is-hidden, .keys-group.is-hidden { display: none; }
.keys-emptyline { padding: var(--sp-3); font-size: var(--fs-2); color: var(--color-text-muted); }
.keys-winnote { padding: 6px var(--sp-3); font-size: var(--fs-2); color: var(--color-text-muted); border-top: 1px solid var(--table-cell-border); }
.keys-addnote { padding: var(--sp-3); font-size: var(--fs-2); color: var(--ui-err); }

.keys-bare { display: flex; gap: 6px; margin-top: var(--sp-2); }
.keys-bare .ui-input { flex: 1; min-width: 0; }
.keys-chips { display: flex; flex-wrap: wrap; gap: 6px; margin-top: var(--sp-2); }
.keys-chip {
  display: inline-flex; align-items: center; gap: 2px;
  height: 32px; padding: 0 2px 0 8px;
  border: 1px solid var(--color-border);
  border-radius: 999px;
  background: var(--color-bg-alt);
  font-size: var(--fs-1);
  color: var(--color-text-main);
}
.keys-chip button {
  display: inline-flex; align-items: center; justify-content: center;
  width: 32px; height: 32px;
  border: 0; border-radius: 999px;
  background: none; color: var(--color-text-muted);
  cursor: pointer;
}
.keys-chip button:hover { background: var(--table-row-hover); color: var(--ui-err); }
.keys-chip button .material-symbols-outlined { font-size: 13px; }
.keys-barehint { margin-top: var(--sp-2); }
.keys-barehint code { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; }

/* create / secret dialogs */
.keys-form { display: flex; flex-direction: column; gap: var(--sp-3); }
.keys-form .ui-seg { align-self: flex-start; }
.keys-secret { display: flex; flex-direction: column; gap: var(--sp-3); }
.keys-secret p { margin: 0; font-size: var(--fs-3); }
.keys-secret .keys-key code { max-width: 100%; min-width: 0; flex: 1; font-size: var(--fs-2); color: var(--color-text-main); }
.keys-secret .keys-key .ui-btn { flex: none; }

/* ── endpoints ────────────────────────────────────────────────────────── */
.keys-epgroups { display: flex; flex-direction: column; gap: var(--sp-5); }
.keys-epgroup { display: flex; flex-direction: column; gap: var(--sp-2); }
.keys-epgroup-head { display: flex; align-items: baseline; gap: var(--sp-2); }
.keys-epgroup-head h2 { margin: 0; font-size: var(--fs-5); font-weight: 650; letter-spacing: -.01em; }
.keys-epgrid { display: grid; grid-template-columns: repeat(auto-fill, minmax(min(248px, 100%), 1fr)); gap: var(--sp-3); }
.keys-epcard {
  display: flex; flex-direction: column; gap: 6px;
  min-width: 0;
  padding: var(--sp-3);
  background: var(--color-surface);
  border: 1px solid var(--color-border);
  border-radius: var(--r-2);
}
.keys-epcard-head { display: flex; align-items: center; gap: 6px; min-width: 0; }
.keys-epcard-title { font-size: var(--fs-4); font-weight: 550; min-width: 0; line-height: 1.3; }
.keys-epcard-meta { font-size: var(--fs-1); color: var(--color-text-muted); font-variant-numeric: tabular-nums; }
.keys-epcard.is-unservable { opacity: .62; }
.keys-prov-bar { padding: var(--sp-2) var(--sp-4); border-bottom: 1px solid var(--table-cell-border); display: grid; gap: 6px; }
.keys-prov-list { display: flex; flex-wrap: wrap; gap: 4px 14px; max-height: 96px; overflow-y: auto; }
.keys-epcard-head .ui-iconbtn { margin-left: auto; flex: none; }
.keys-epcard-url {
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: var(--fs-1);
  color: var(--color-text-muted);
  overflow-wrap: anywhere;
  line-height: 1.45;
}
.keys-epcard-desc { font-size: var(--fs-2); color: var(--color-text-muted); line-height: 1.45; }

.keys-rows { display: flex; flex-direction: column; }
.keys-row {
  display: grid; grid-template-columns: 88px minmax(0, 1fr) 26px;
  align-items: center; gap: var(--sp-2);
  padding: var(--sp-2) var(--sp-4);
  border-bottom: 1px solid var(--table-cell-border);
  min-height: 40px;
}
.keys-row:last-child { border-bottom: 0; }
.keys-off { opacity: .55; filter: grayscale(.7); }
.keys-off:hover, .keys-off:focus-within { opacity: .85; filter: grayscale(.3); }
.keys-row code {
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: var(--fs-2);
  color: var(--color-text-main);
  overflow-wrap: anywhere;
}
.keys-row-v { display: flex; align-items: center; gap: var(--sp-2); min-width: 0; flex-wrap: wrap; }
.keys-row-help { grid-column: 2 / -1; font-size: var(--fs-2); color: var(--color-text-muted); margin-top: 2px; }
.keys-prompt { grid-column: 1 / -1; display: flex; flex-direction: column; gap: var(--sp-2); padding-top: var(--sp-2); }
.keys-prompt[hidden] { display: none; }
.keys-switch {
  display: inline-flex; align-items: center; gap: 5px;
  height: 32px; padding: 0 var(--sp-2) 0 4px;
  border: 1px solid var(--color-border);
  border-radius: 999px;
  background: var(--color-bg-alt);
  color: var(--color-text-muted);
  font: inherit; font-size: var(--fs-2);
  cursor: pointer;
}
.keys-switch[aria-pressed="true"] { color: var(--color-primary); border-color: color-mix(in srgb, var(--color-primary) 40%, transparent); }
.keys-switch .material-symbols-outlined { font-size: 18px; }

/* ── responsive ───────────────────────────────────────────────────────── */
@media (max-width: 860px) {
  .keys-cols { grid-template-columns: minmax(0, 1fr); flex: none; overflow: visible; }
  .keys-col { min-height: 0; }
  .keys-scroll { flex: none; max-height: 240px; }
  .keys-col + .keys-col { border-left: 0; border-top: 1px solid var(--table-cell-border); }
  .keys-modal { max-height: 92vh; }
}
/* A single 40px row needs ~880px; below that the strip wraps to two lines
   (search, then controls) instead of clipping its buttons. */
@media (max-width: 1000px) {
  .keys-toolbar { flex-wrap: wrap; overflow: visible; padding: var(--sp-2) var(--sp-3); row-gap: var(--sp-2); }
  .keys-toolbar .ui-search { flex: 1 1 100%; max-width: none; }
  .keys-toolbar .ui-spacer { margin-left: 0; flex: 1 1 auto; }
  .keys-toolbar .ui-btn.primary { margin-left: auto; }
  .keys-pop { left: var(--sp-2); right: var(--sp-2); width: auto; max-width: none; }
  .keys-fwrap { position: static; }
}
@media (max-width: 720px) {
  .keys-tblwrap { overflow: visible; }
  .keys-tbl thead { display: none; }
  .keys-tbl, .keys-tbl tbody, .keys-tbl tr, .keys-tbl td { display: block; width: auto; }
  .keys-tbl tbody tr {
    padding: var(--sp-3) var(--sp-4);
    border-bottom: 1px solid var(--table-cell-border);
  }
  .keys-tbl tbody tr:last-child { border-bottom: 0; }
  .keys-tbl tbody td { height: auto; padding: 2px 0; border: 0; }
  .keys-tbl td.keys-a { text-align: left; padding-top: var(--sp-2); }
  .keys-tbl td.keys-name-c { max-width: none; }
  .keys-tbl td.keys-created, .keys-tbl td.keys-used, .keys-tbl td.keys-expires { display: inline-flex; margin-right: var(--sp-3); }
  .keys-tbl td.keys-created, .keys-tbl td.keys-used, .keys-tbl td.keys-expires { align-items: center; gap: 4px; }
  .keys-cell-lbl { display: inline; color: var(--color-text-muted); font-size: var(--fs-1); }
  .keys-actions { opacity: 1; justify-content: flex-start; }
  .keys-key code { max-width: 100%; }
  .keys-row { grid-template-columns: minmax(0, 1fr) 26px; padding: var(--sp-3) var(--sp-4); }
  .keys-row .ui-eyebrow { grid-column: 1 / -1; }
  .keys-row-help { grid-column: 1 / -1; }
  .keys-prompt { padding-top: 0; }
}
@media (max-width: 560px) {
  /* counts live in the footer on phones; labels collapse to icons */
  .keys-seg button { padding: 0 4px; font-size: 11.5px; }
  .keys-seg-n { display: none; }
  .keys-new-lbl, .keys-fbtn-lbl { display: none; }
  .keys-toolbar .ui-btn { padding: 0 10px; }
  .keys-toolbar .ui-btn .material-symbols-outlined { font-size: 20px; }
  /* the status strip scrolls inside itself instead of pushing a third line;
     flex-basis 0 matters: with wrap on, a content-sized basis wraps first */
  .keys-toolbar .ui-spacer { display: none; }
  .keys-seg { flex: 1 1 0; min-width: 0; overflow-x: auto; scrollbar-width: none; }
  .keys-seg::-webkit-scrollbar { display: none; }
}
`;

  let cssDone = false;
  function injectCss() {
    if (cssDone) return;
    cssDone = true;
    try {
      if (typeof uiStyle === 'function') { uiStyle('keys', CSS); return; }
    } catch (e) { /* fall through to the local tag */ }
    let el = document.getElementById('ui-style-keys');
    if (!el) {
      el = document.createElement('style');
      el.id = 'ui-style-keys';
      document.head.appendChild(el);
    }
    el.textContent = CSS;
  }

  // ── small utilities ────────────────────────────────────────────────────

  const ICON = (name, cls) =>
    `<span class="material-symbols-outlined${cls ? ' ' + cls : ''}" aria-hidden="true">${name}</span>`;

  const pad2 = (n) => String(n).padStart(2, '0');

  function fmtDate(ms) {
    if (!ms) return '—';
    const d = new Date(Number(ms));
    if (isNaN(d.getTime())) return '—';
    return d.getFullYear() + '-' + pad2(d.getMonth() + 1) + '-' + pad2(d.getDate());
  }

  function fmtAgo(ms) {
    if (!ms) return 'never';
    const diff = Date.now() - Number(ms);
    if (!isFinite(diff) || diff < 0) return 'just now';
    const m = Math.floor(diff / 60000);
    if (m < 1) return 'just now';
    if (m < 60) return m + 'm ago';
    const h = Math.floor(m / 60);
    if (h < 24) return h + 'h ago';
    const d = Math.floor(h / 24);
    if (d < 30) return d + 'd ago';
    return fmtDate(ms);
  }

  const fmtInt = (n) => Number(n || 0).toLocaleString();

  // ── key expiry (expiresAtMs; null/0 = never) ───────────────────────────
  const expiryMs = (k) => {
    const v = Number(k && k.expiresAtMs);
    return Number.isFinite(v) && v > 0 ? v : null;
  };

  function fmtDateTime(ms) {
    const d = new Date(Number(ms));
    if (isNaN(d.getTime())) return '—';
    return fmtDate(ms) + ' ' + pad2(d.getHours()) + ':' + pad2(d.getMinutes());
  }

  // "in 12d" / "in 3h" / "expired 2d ago" — coarse on purpose.
  function fmtExpiryRel(ms) {
    const diff = Number(ms) - Date.now();
    const abs = Math.abs(diff);
    const unit = abs < 3600e3 ? [Math.max(1, Math.round(abs / 60e3)), 'm']
      : abs < 86400e3 ? [Math.round(abs / 3600e3), 'h']
      : abs < 86400e3 * 60 ? [Math.round(abs / 86400e3), 'd']
      : [Math.round(abs / (86400e3 * 30.44)), 'mo'];
    return diff <= 0
      ? aw('expiredAgo', 'expired') + ' ' + unit[0] + unit[1] + ' ago'
      : 'in ' + unit[0] + unit[1];
  }

  function expiryCell(k) {
    const ms = expiryMs(k);
    if (!ms) return `<span class="ui-muted">${esc(aw('neverExpires', 'never'))}</span>`;
    const expired = ms <= Date.now();
    const soon = !expired && ms - Date.now() < 7 * 86400e3;
    const cls = expired ? 'is-expired' : (soon ? 'is-soon' : '');
    return `<span class="ui-num ${cls}" title="${esc(fmtDateTime(ms))}">${esc(fmtDate(ms))}</span>`
      + ` <small class="ui-muted ${cls}">· ${esc(fmtExpiryRel(ms))}</small>`;
  }

  function expirySummary(k) {
    const ms = expiryMs(k);
    return ms
      ? aw('expires', 'Expires') + ' ' + fmtDateTime(ms) + ' (' + fmtExpiryRel(ms) + ')'
      : aw('neverExpiresLong', 'No expiry — this key does not expire.');
  }

  // datetime-local value in local time (toISOString would shift by the zone).
  function toLocalInput(ms) {
    const d = new Date(Number(ms));
    if (isNaN(d.getTime())) return '';
    return d.getFullYear() + '-' + pad2(d.getMonth() + 1) + '-' + pad2(d.getDate())
      + 'T' + pad2(d.getHours()) + ':' + pad2(d.getMinutes());
  }

  // Editor markup shared by create + edit. `prefix` namespaces the ids.
  function expiryFieldHtml(prefix, ms) {
    const none = !ms;
    return `<div class="keys-expiry-row">
        <input class="ui-input" type="datetime-local" id="${prefix}-expiry"
               value="${ms ? esc(toLocalInput(ms)) : ''}"${none ? ' disabled' : ''}
               aria-label="${esc(aw('expiry', 'Expiry date and time'))}" aria-describedby="${prefix}-expiry-help">
        <label class="ui-check" for="${prefix}-noexpiry">
          <input type="checkbox" id="${prefix}-noexpiry"${none ? ' checked' : ''}>
          ${esc(aw('noExpiry', 'No expiry'))}
        </label>
        <button type="button" class="ui-btn ghost" id="${prefix}-expiry-clear">${esc(aw('clear', 'Clear'))}</button>
      </div>
      <span class="ui-help" id="${prefix}-expiry-help">${esc(aw('expiryHelp', 'Leave “No expiry” ticked for no expiry.'))}</span>`;
  }

  // Wire an expiryFieldHtml block; returns a getter yielding epoch ms, or
  // null for no-expiry. Throws (with a displayable message) on a half-set
  // value, so a save can never silently drop an intended expiry.
  function wireExpiry(root, prefix, initialMs) {
    const input = qs(root, '#' + prefix + '-expiry');
    const none = qs(root, '#' + prefix + '-noexpiry');
    const clear = qs(root, '#' + prefix + '-expiry-clear');
    const sync = () => { if (input && none) input.disabled = none.checked; if (clear && none) clear.disabled = none.checked; };
    if (none) none.addEventListener('change', () => {
      sync();
      if (!none.checked && input && !input.value) {
        input.value = toLocalInput(Date.now() + 30 * 86400e3);
      }
      if (!none.checked && input) { try { input.focus(); } catch (e) {} }
    });
    if (input) input.addEventListener('change', () => {
      if (input.value && none) { none.checked = false; sync(); }
    });
    if (clear) clear.addEventListener('click', () => {
      if (input) input.value = '';
      if (none) none.checked = true;
      sync();
    });
    sync();
    // The input only carries minute precision; an untouched field must
    // hand back the exact stored ms (seconds included), not a truncated
    // rewrite of it on an unrelated save.
    const initialValue = input ? input.value : '';
    const initialNone = !!(none && none.checked);
    return () => {
      if (input && input.value === initialValue
          && !!(none && none.checked) === initialNone) {
        return initialMs || null;
      }
      if (!input || (none && none.checked)) return null;
      if (!input.value) throw new Error(aw('expiryPick', 'Pick an expiry date, or tick “No expiry”.'));
      const ms = new Date(input.value).getTime();
      if (!Number.isFinite(ms) || ms <= 0) throw new Error(aw('expiryInvalid', 'That expiry date is not valid.'));
      return ms;
    };
  }

  // Clipboard with a non-secure-context fallback; never throws into the console.
  async function copyText(text, okMsg) {
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(text);
        toast(okMsg || cw('copied', 'copied'));
        return true;
      }
    } catch (e) { /* denied or unavailable: try the legacy path */ }
    try {
      const ta = document.createElement('textarea');
      ta.value = text;
      ta.setAttribute('readonly', '');
      ta.style.position = 'fixed';
      ta.style.top = '-1000px';
      ta.style.opacity = '0';
      document.body.appendChild(ta);
      ta.focus();
      ta.select();
      const ok = document.execCommand('copy');
      ta.remove();
      if (ok) { toast(okMsg || cw('copied', 'copied')); return true; }
    } catch (e) { /* fall through to the toast */ }
    toast(cw('copyFailed', 'copy failed — select the text manually'), false);
    return false;
  }

  const httpStatus = (e) => {
    const m = /HTTP (\d{3})/.exec(String((e && e.message) || e));
    return m ? Number(m[1]) : 0;
  };
  const errText = (e) => String((e && e.message) || e || 'request failed');

  // ── dialog plumbing (centred modal, one at a time) ─────────────────────

  let dlg = null;
  let popDocOff = null;

  function dialogRoot() {
    let root = document.getElementById('keys-dlg-root');
    if (!root) {
      root = document.createElement('div');
      root.id = 'keys-dlg-root';
      document.body.appendChild(root);
    }
    return root;
  }

  function onDialogKey(e) {
    // A confirm stacked over this modal owns Escape/Tab until it closes;
    // answering here too would drop the form under the confirm.
    if (dlg && dlg.overlay && !dlg.overlay.isTop()) return;
    if (e.key === 'Escape') {
      e.stopPropagation();
      closeDialog();
      return;
    }
    if (e.key !== 'Tab' || !dlg || !dlg.modal) return;
    const focusable = qsa(dlg.modal,
      'button:not([disabled]), input:not([disabled]), select:not([disabled]),'
      + ' textarea:not([disabled]), a[href], summary, [contenteditable="true"],'
      + ' [tabindex]:not([tabindex="-1"])')
      .filter((el) => !el.closest('[aria-hidden="true"]')
        && (el.getClientRects().length || el === document.activeElement));
    if (!focusable.length) { e.preventDefault(); return; }
    const first = focusable[0];
    const last = focusable[focusable.length - 1];
    if (e.shiftKey && (document.activeElement === first || !dlg.modal.contains(document.activeElement))) {
      e.preventDefault(); last.focus();
    } else if (!e.shiftKey && (document.activeElement === last || !dlg.modal.contains(document.activeElement))) {
      e.preventDefault(); first.focus();
    }
  }

  function closeDialog() {
    const root = document.getElementById('keys-dlg-root');
    const st = dlg;
    dlg = null;
    if (st && st.overlay) st.overlay.release();
    if (window.uiCloseSelects) window.uiCloseSelects();
    if (root) root.innerHTML = '';
    document.removeEventListener('keydown', onDialogKey, true);
    if (st) {
      try { document.documentElement.style.overflow = st.prevOverflow || ''; } catch (e) {}
      if (st.onClose) { try { st.onClose(); } catch (e) {} }
      // The opener row is often redrawn by the save's reload, detaching
      // prevFocus; fall back to the same action on the same row.
      let target = (st.prevFocus && st.prevFocus.isConnected
        && st.prevFocus.getClientRects().length) ? st.prevFocus : null;
      if (!target && st.prevFocusSel) target = document.querySelector(st.prevFocusSel);
      if (!target) target = document.querySelector('#page h1, #page h2')
        || document.getElementById('page');
      if (target && target.focus) {
        if (!target.hasAttribute('tabindex')
            && !/^(A|BUTTON|INPUT|SELECT|TEXTAREA)$/.test(target.tagName)) {
          target.setAttribute('tabindex', '-1');
        }
        try { target.focus(); } catch (e) {}
      }
    }
  }

  // Back/Forward or session loss must close the dialog through the same
  // path as Escape (overflow, overlay, onClose), never orphan it.
  window.addEventListener('popstate', () => { if (dlg) closeDialog(); });
  window.__keysPurgeSecrets = () => {
    if (dlg) closeDialog();
    document.querySelectorAll('#keys-rows code.is-shown').forEach((code) => {
      code.textContent = code.dataset.mask || '';
      code.classList.remove('is-shown');
      code.removeAttribute('title');
      code.onclick = null; code.onkeydown = null;
    });
  };

  /**
   * openDialog({ title, body, foot, width, bodyClass, mount, onClose })
   * Returns the modal element; `mount` receives it for wiring.
   */
  function openDialog(opts) {
    closeDialog();
    const root = dialogRoot();
    const prevFocus = document.activeElement;
    const prevOverflow = document.documentElement.style.overflow;
    root.innerHTML =
      `<div class="keys-scrim" data-scrim>
         <div class="keys-modal" role="dialog" aria-modal="true" aria-labelledby="keys-dlg-title"
              ${opts.width ? `style="width:min(${opts.width}px,100%)"` : ''}>
           <div class="keys-modal-head">
             <h2 id="keys-dlg-title">${esc(opts.title || '')}</h2>
             <button type="button" class="ui-iconbtn keys-x" data-dlg-close
                     title="${esc(cw('close', 'close'))}" aria-label="${esc(cw('close', 'close'))}">${ICON('close')}</button>
           </div>
           <div class="keys-modal-body${opts.bodyClass ? ' ' + opts.bodyClass : ''}">${opts.body || ''}</div>
           ${opts.foot ? `<div class="keys-modal-foot">${opts.foot}</div>` : ''}
         </div>
       </div>`;
    const modal = root.querySelector('.keys-modal');
    const overlay = window.uiOverlay ? window.uiOverlay.push(root.querySelector('[data-scrim]'), 'modal') : null;
    const prevTr = prevFocus && prevFocus.closest ? prevFocus.closest('tr[data-id]') : null;
    const prevFocusSel = prevTr && prevFocus.dataset && prevFocus.dataset.act
      ? 'tr[data-id="' + window.CSS.escape(prevTr.dataset.id) + '"] [data-act="'
        + window.CSS.escape(prevFocus.dataset.act) + '"]'
      : null;
    dlg = { modal, onClose: opts.onClose, prevFocus, prevFocusSel, prevOverflow, overlay };
    try { document.documentElement.style.overflow = 'hidden'; } catch (e) {}
    document.addEventListener('keydown', onDialogKey, true);
    root.querySelector('[data-dlg-close]').addEventListener('click', closeDialog);
    const scrim = root.querySelector('[data-scrim]');
    scrim.addEventListener('mousedown', (e) => { if (e.target === scrim) closeDialog(); });
    if (opts.mount) { try { opts.mount(modal); } catch (e) { console.error('keys dialog mount failed', e); } }
    if (!modal.contains(document.activeElement)) {
      const initial = modal.querySelector(
        '.keys-modal-body input, .keys-modal-body select, .keys-modal-body textarea')
        || qsa(modal, 'button:not([disabled]), a[href], [tabindex]:not([tabindex="-1"])')
          .find((el) => !el.hasAttribute('data-dlg-close') && el.getClientRects().length)
        || modal;
      if (initial === modal && !modal.hasAttribute('tabindex')) modal.setAttribute('tabindex', '-1');
      try { initial.focus(); } catch (e) { /* noop */ }
    }
    return modal;
  }

  const qs = (root, sel) => root.querySelector(sel);
  const qsa = (root, sel) => Array.from(root.querySelectorAll(sel));

  // ══════════════════════════════════════════════════════════════════════
  // Model-access scope picker
  //
  // Shared by the row's "edit scope" action; state is a pair of Sets so the
  // same picker can be reopened without leaking a previous selection.
  // Previously-saved entries that the catalogue no longer offers stay visible
  // and checked (their own group / chips), so saving cannot silently drop
  // them.
  // ══════════════════════════════════════════════════════════════════════

  function openScopePicker(opts) {
    const selModels = new Set(opts.models || []);
    const selCombos = new Set(opts.combos || []);
    // Per-key provider access is independent of model access mode
    // (and applies to admin keys): empty = all providers, non-empty
    // = only those. It stays editable in every mode.
    const selProviders = new Set((opts.providers || []).map((v) => String(v).toLowerCase()));
    // Admin keys cannot be restricted (backend 400s); never offer it.
    let mode = (!opts.admin && opts.mode === 'restricted') ? 'restricted' : 'all';
    let catalog = opts.catalog || null;
    const isAdmin = !!opts.admin;

    const body =
      `<div class="keys-modal-bar">
         <div class="ui-seg" id="ks-mode" role="group" aria-label="${esc(aw('accessMode', 'Access mode'))}">
           <button type="button" data-mode="all">${esc(aw('accessAll', 'All models &amp; combos').replace('&amp;', '&'))}</button>
           <button type="button" data-mode="restricted"${isAdmin ? ' disabled title="Admin keys reach every model"' : ''}>${esc(aw('accessRestricted', 'Restricted'))}</button>
         </div>
         <label class="ui-search">${ICON('search')}
           <input type="search" id="ks-q" autocomplete="off" spellcheck="false"
                  aria-label="${esc(aw('scopeSearch', 'Filter models and combos'))}"
                  placeholder="${esc(aw('scopeSearch', 'Filter models and combos'))}">
         </label>
         <span class="keys-count" id="ks-count" role="status"></span>
         <button type="button" class="ui-btn ghost" id="ks-refresh" title="Refresh model list" aria-label="Refresh model list">${ICON('refresh')}</button>
         <button type="button" class="ui-btn ghost" id="ks-clear">${esc(aw('clearAll', 'Clear'))}</button>
       </div>
       <div class="keys-expiry-bar">
         <span class="ui-eyebrow">${esc(aw('expiry', 'Expiry'))}</span>
         ${expiryFieldHtml('ks', opts.expiresAtMs || null)}
         <span class="ui-small ui-muted" role="status">${esc(expirySummary({ expiresAtMs: opts.expiresAtMs }))}</span>
       </div>
       <div class="keys-limits-bar">
         <label class="ui-field"><span>Daily spend limit (USD)</span>
           <input class="ui-input" type="number" id="ks-daily-limit" min="0" step="0.01" inputmode="decimal"
                  placeholder="no limit" value="${opts.dailyUsageLimitUsd == null ? '' : esc(opts.dailyUsageLimitUsd)}">
         </label>
         <label class="ui-field"><span>Weekly spend limit (USD)</span>
           <input class="ui-input" type="number" id="ks-weekly-limit" min="0" step="0.01" inputmode="decimal"
                  placeholder="no limit" value="${opts.weeklyUsageLimitUsd == null ? '' : esc(opts.weeklyUsageLimitUsd)}">
         </label>
         <label class="ui-check" for="ks-nolog">
           <input type="checkbox" id="ks-nolog"${opts.noLog ? ' checked' : ''}>
           No logging for this key
         </label>
         <span class="ui-help">Empty limit = no cap. With a cap set, priced requests stop once the limit is reached — and <b>catalog models with no price are refused outright</b>: with no price, the gateway cannot check them against your cap, so it will not spend on them. Leave both limits empty if those models must run.</span>
       </div>
       <div class="keys-prov-bar">
         <div style="display:flex;gap:8px;align-items:baseline;flex-wrap:wrap">
           <span class="ui-eyebrow">Providers this key may use</span>
           <span class="ui-muted ui-small" id="ks-pcount" role="status"></span>
           <button type="button" class="ui-btn ghost sm" id="ks-prov-clear">Allow all providers</button>
         </div>
         <div class="keys-prov-list" id="ks-providers"></div>
         <span class="ui-help">None selected = every provider. Selecting any restricts this key to only those providers, on top of the model access below (both must allow a request). Applies to admin keys too.</span>
         <span class="ui-help" id="ks-prov-warn" role="status"></span>
       </div>
       <div class="keys-cols" id="ks-cols">
         <div class="keys-col">
           <div class="keys-col-head">
             <span class="ui-eyebrow">${esc(aw('allowedModels', 'Models'))}</span>
             <span class="ui-muted ui-small" id="ks-mcount"></span>
           </div>
           <div class="keys-scroll" id="ks-models"></div>
         </div>
         <div class="keys-col">
           <div class="keys-col-head">
             <span class="ui-eyebrow">${esc(aw('allowedCombos', 'Combos'))}</span>
             <span class="ui-muted ui-small" id="ks-ccount"></span>
           </div>
           <div class="keys-scroll" id="ks-combos" style="min-height:100px"></div>
           <div class="keys-bare">
             <input class="ui-input" id="ks-bare" autocomplete="off" spellcheck="false" aria-label="Bare model id"
                    placeholder="${esc(aw('scopeBarePlaceholder', 'bare model id, e.g. deepseek-v4-flash'))}">
             <button type="button" class="ui-btn" id="ks-bare-add">${esc(aw('add', 'Add'))}</button>
           </div>
           <div class="keys-chips" id="ks-chips"></div>
           <div class="ui-muted ui-small keys-barehint">${esc(aw('scopeBareHint', 'A bare id admits that model on any provider; pick provider/model above to pin one pair.'))}</div>
         </div>
       </div>`;

    const foot =
      `<span class="keys-foot-hint" id="ks-hint"></span>
       <span class="ui-spacer"></span>
       <button type="button" class="ui-btn ghost" id="ks-cancel">${esc(cw('cancel', 'Cancel'))}</button>
       <button type="button" class="ui-btn primary" id="ks-save">${esc(cw('save', 'Save'))}</button>`;

    const rawTitle = aw('editScopeTitle', 'Model access — {name}');
    const dialogTitle = rawTitle.indexOf('{name}') >= 0
      ? rawTitle.replace('{name}', opts.name || '')
      : rawTitle + (opts.name ? ' — ' + opts.name : '');

    const modal = openDialog({
      title: dialogTitle,
      body,
      foot,
      bodyClass: 'flush',
      mount: wire,
      onClose: opts.onClose,
    });

    function wire(m) {
      const cols = qs(m, '#ks-cols');
      const modelsEl = qs(m, '#ks-models');
      const combosEl = qs(m, '#ks-combos');
      const chipsEl = qs(m, '#ks-chips');
      const providersEl = qs(m, '#ks-providers');
      const pcountEl = qs(m, '#ks-pcount');
      const pwarnEl = qs(m, '#ks-prov-warn');
      const countEl = qs(m, '#ks-count');
      const mcountEl = qs(m, '#ks-mcount');
      const ccountEl = qs(m, '#ks-ccount');
      const hintEl = qs(m, '#ks-hint');
      const qEl = qs(m, '#ks-q');

      const bareIds = () => Array.from(selModels).filter((v) => v.indexOf('/') < 0).sort();

      function syncModeControls() {
        const off = mode === 'all';
        cols.classList.toggle('is-off', off);
        // Dimmed-but-tabbable controls are a trap: in All mode the picker
        // must be genuinely inert, including rows drawn after this runs.
        qsa(cols, 'input, button').forEach((el) => { el.disabled = off; });
        const clearBtn = qs(m, '#ks-clear');
        if (clearBtn) clearBtn.disabled = off;
        qEl.disabled = off;
      }

      function setMode(next) {
        mode = (!isAdmin && next === 'restricted') ? 'restricted' : 'all';
        qsa(m, '#ks-mode button').forEach((b) => {
          b.setAttribute('aria-pressed', String(b.dataset.mode === mode));
        });
        syncModeControls();
        // Disabling the focused control drops focus to <body> behind the
        // modal; keep the keyboard inside the dialog.
        if (mode === 'all' && m.contains(document.activeElement)
            && document.activeElement.closest('#ks-cols, #ks-q, #ks-clear')) {
          const allBtn = qs(m, '#ks-mode [data-mode="all"]');
          if (allBtn) { try { allBtn.focus(); } catch (e) {} }
        }
        refresh();
      }

      function refresh() {
        const n = selModels.size + selCombos.size;
        const bare = bareIds().length;
        if (mode === 'all') {
          countEl.textContent = aw('accessAllCount', 'every model & combo is reachable');
        } else {
          const selWord = aw('selected', 'selected');
          // Some locales carry the count as a {count} placeholder.
          countEl.textContent = selWord.indexOf('{count}') >= 0
            ? selWord.replace('{count}', String(n))
            : n + ' ' + selWord;
        }
        mcountEl.textContent = selModels.size
          ? selModels.size + (bare ? ' (' + bare + ' bare)' : '')
          : '';
        ccountEl.textContent = selCombos.size ? String(selCombos.size) : '';
        const empty = mode === 'restricted' && n === 0;
        hintEl.textContent = empty
          ? aw('scopeEmptyHint', 'No models or combos selected — this key would reach nothing.')
          : (isAdmin
            ? 'Admin keys reach every model and combo, so restricted access is not available for this key.'
            : '');
        hintEl.classList.toggle('warn', empty || isAdmin);
        drawChips();
      }

      function providerIds() {
        return ((catalog && catalog.providers) || [])
          .map((prov) => prov && prov.provider).filter(Boolean);
      }
      function drawProviders() {
        const known = providerIds();
        const knownSet = new Set(known.map((v) => String(v).toLowerCase()));
        const unknown = Array.from(selProviders).filter((v) => !knownSet.has(v)).sort();
        if (!catalog) {
          providersEl.innerHTML = '<span class="ui-muted ui-small">Loading providers…</span>';
        } else if (catalog.__error) {
          providersEl.innerHTML = '<span class="ui-muted ui-small">Provider list could not be loaded — saved provider access is kept as-is.</span>'
            + Array.from(selProviders).sort().map((id) =>
              `<label class="keys-opt"><input type="checkbox" data-kind="provider" value="${esc(id)}" checked><span class="m">${esc(id)}</span></label>`).join('');
        } else if (!known.length && !unknown.length) {
          providersEl.innerHTML = '<span class="ui-muted ui-small">No providers in the catalog yet — this key can use every provider once one exists.</span>';
        } else {
          providersEl.innerHTML = known.map((id) => {
            const low = String(id).toLowerCase();
            return `<label class="keys-opt"><input type="checkbox" data-kind="provider" value="${esc(low)}"${selProviders.has(low) ? ' checked' : ''}><span class="m">${esc(id)}</span></label>`;
          }).join('') + unknown.map((id) =>
            `<label class="keys-opt"><input type="checkbox" data-kind="provider" value="${esc(id)}" checked><span class="m">${esc(id)}</span><span class="ui-chip warn">not in catalog</span></label>`).join('');
        }
        pcountEl.textContent = selProviders.size
          ? 'only ' + selProviders.size + ' provider' + (selProviders.size === 1 ? '' : 's')
          : 'all providers';
        pwarnEl.textContent = (catalog && !catalog.__error && unknown.length)
          ? 'Warning: ' + unknown.join(', ') + ' not in the catalog — kept, not blocked. Requests to it are denied until a provider with that id exists.'
          : '';
        pwarnEl.classList.toggle('warn', !!(catalog && !catalog.__error && unknown.length));
      }

      function drawChips() {
        chipsEl.innerHTML = bareIds()
          .map((id) =>
            `<span class="keys-chip">${esc(id)}<button type="button" data-bare="${esc(id)}"${mode === 'all' ? ' disabled' : ''}
               title="${esc(aw('remove', 'remove'))}" aria-label="${esc(aw('remove', 'remove'))} ${esc(id)}">${ICON('close')}</button></span>`)
          .join('');
      }

      // Windowed picker: at catalogue scale (thousands of models) only a
      // capped slice reaches the DOM. Selection lives in the Sets, so a
      // selected model filtered or windowed out of view stays saved; the
      // note under each list says exactly what is and is not shown.
      const MODEL_CAP = 40;
      const COMBO_CAP = 20;
      let modelRowsCache = null;
      let modelRowsFor = null;
      const query = () => (qEl.value || '').trim().toLowerCase();
      const winNote = (shown, total, noun, hiddenSelected) => total > shown
        ? `<div class="keys-winnote" role="status">Showing ${shown} of ${total} ${noun} — search to narrow.${
            hiddenSelected ? ` ${hiddenSelected} selected ${noun} not shown here stay saved.` : ''}</div>`
        : '';
      const optRow = (kind, id, label, checked, stale) =>
        `<label class="keys-opt">
           <input type="checkbox" data-kind="${kind}" value="${esc(id)}"${checked ? ' checked' : ''}>
           <span class="m" title="${esc(id)}">${esc(label)}</span>
           ${stale ? `<span class="ui-chip warn">${esc(aw('notOffered', 'not offered now'))}</span>` : ''}
         </label>`;

      function modelRows() {
        if (modelRowsFor === catalog && modelRowsCache) return modelRowsCache;
        const rows = [];
        const known = new Set();
        ((catalog && catalog.providers) || []).forEach((prov) => {
          (prov.models || []).forEach((mm) => {
            const id = prov.provider + '/' + mm;
            known.add(id);
            rows.push({ id, short: mm, group: prov.provider,
              connected: prov.connected !== false, stale: false,
              search: id.toLowerCase() });
          });
        });
        Array.from(selModels)
          .filter((v) => v.indexOf('/') > 0 && !known.has(v)).sort()
          .forEach((id) => rows.push({ id, short: id,
            group: aw('scopeOther', 'Saved — not offered now'),
            connected: true, stale: true, search: id.toLowerCase() }));
        modelRowsCache = rows;
        modelRowsFor = catalog;
        return rows;
      }

      function drawModels() {
        if (!catalog) {
          modelsEl.innerHTML =
            `<div class="keys-group">` +
            Array.from({ length: 8 }, () => `<div style="padding:5px 12px"><span class="ui-skel" style="width:70%"></span></div>`).join('') +
            `</div>`;
          return;
        }
        if (catalog.__error) {
          const saved = Array.from(selModels).filter((v) => v.indexOf('/') > 0).sort();
          const shown = saved.slice(0, MODEL_CAP);
          modelsEl.innerHTML =
            `<div class="keys-addnote">${esc(aw('catalogError', 'The model catalog could not be loaded — only saved entries are shown.'))}</div>`
            + shown.map((id) => optRow('model', id, id, true, false)).join('')
            + winNote(shown.length, saved.length, 'models', 0);
          return;
        }
        const all = modelRows();
        if (!all.length) {
          modelsEl.innerHTML = `<div class="keys-emptyline">${esc(aw('noConnectedModels', 'No connected provider offers models yet.'))}</div>`;
          return;
        }
        const q = query();
        const matches = q ? all.filter((r) => r.search.indexOf(q) >= 0) : all;
        if (!matches.length) {
          modelsEl.innerHTML = `<div class="keys-emptyline">No models match this search.</div>`;
          return;
        }
        // Selected first so the current scope is visible without hunting,
        // then catalogue order up to the cap.
        const picked = matches.filter((r) => selModels.has(r.id));
        const rest = matches.filter((r) => !selModels.has(r.id));
        const shown = picked.concat(rest).slice(0, MODEL_CAP);
        const hiddenSelected = picked.length - shown.filter((r) => selModels.has(r.id)).length;
        let html = '';
        let lastGroup = null;
        shown.forEach((r) => {
          const group = selModels.has(r.id) && picked.length ? 'Selected' : r.group;
          if (group !== lastGroup) {
            if (lastGroup !== null) html += '</div>';
            html += `<div class="keys-group"><div class="keys-grouphead"><span>${esc(group)}</span>${
              r.stale && group !== 'Selected'
                ? `<span class="ui-chip warn">${esc(aw('notOffered', 'not offered now'))}</span>`
                : (!r.connected && group !== 'Selected'
                  ? `<span class="ui-chip">${esc(aw('noConnection', 'no connection'))}</span>` : '')
              }</div>`;
            lastGroup = group;
          }
          html += optRow('model', r.id, (r.stale || group === 'Selected') ? r.id : r.short, selModels.has(r.id), r.stale && group === 'Selected');
        });
        if (lastGroup !== null) html += '</div>';
        modelsEl.innerHTML = html + winNote(shown.length, matches.length, 'models', hiddenSelected);
      }

      function drawCombos() {
        if (!catalog) {
          combosEl.innerHTML = `<div class="keys-group">` +
            Array.from({ length: 3 }, () => `<div style="padding:5px 12px"><span class="ui-skel" style="width:60%"></span></div>`).join('') +
            `</div>`;
          return;
        }
        const offered = ((catalog.combos || []).map((c) => c && c.name).filter(Boolean));
        const offeredSet = new Set(offered);
        const stale = Array.from(selCombos).filter((c) => !offeredSet.has(c)).sort();
        const rows = offered.map((name) => ({ name, stale: false }))
          .concat(stale.map((name) => ({ name, stale: true })));
        if (!rows.length) {
          combosEl.innerHTML = `<div class="keys-emptyline">${esc(aw('noCombos', 'No combos can resolve right now.'))}</div>`;
          return;
        }
        const q = query();
        const matches = q ? rows.filter((c) => c.name.toLowerCase().indexOf(q) >= 0) : rows;
        if (!matches.length) {
          combosEl.innerHTML = `<div class="keys-emptyline">No combos match this search.</div>`;
          return;
        }
        const picked = matches.filter((c) => selCombos.has(c.name));
        const rest = matches.filter((c) => !selCombos.has(c.name));
        const shown = picked.concat(rest).slice(0, COMBO_CAP);
        const hiddenSelected = picked.length - shown.filter((c) => selCombos.has(c.name)).length;
        combosEl.innerHTML = shown
          .map((c) => optRow('combo', c.name, c.name, selCombos.has(c.name), c.stale)).join('')
          + winNote(shown.length, matches.length, 'combos', hiddenSelected);
      }

      // Search re-windows from data instead of walking thousands of DOM rows.
      function applyFilter() {
        drawModels();
        drawCombos();
        drawProviders();
        syncModeControls();
      }

      function draw() {
        drawModels();
        drawCombos();
        drawProviders();
        syncModeControls();
        refresh();
      }

      qsa(m, '#ks-mode button').forEach((b) => {
        b.addEventListener('click', () => setMode(b.dataset.mode));
      });

      m.addEventListener('change', (e) => {
        const input = e.target.closest('input[data-kind]');
        if (!input) return;
        const set = input.dataset.kind === 'combo' ? selCombos
          : input.dataset.kind === 'provider' ? selProviders : selModels;
        if (input.checked) set.add(input.value);
        else set.delete(input.value);
        if (input.dataset.kind === 'provider') drawProviders();
        refresh();
      });

      let qTimer = null;
      qEl.addEventListener('input', () => {
        clearTimeout(qTimer);
        qTimer = setTimeout(applyFilter, 120);
      });
      qs(m, '#ks-refresh').addEventListener('click', async () => {
        if (!opts.loadCatalogForce) return;
        const btn = qs(m, '#ks-refresh');
        btn.disabled = true;
        try {
          catalog = await opts.loadCatalogForce() || { providers: [], combos: [] };
        } catch (e) {
          catalog = { providers: [], combos: [], __error: true };
        }
        btn.disabled = false;
        draw();
      });

      qs(m, '#ks-clear').addEventListener('click', () => {
        selModels.clear();
        selCombos.clear();
        modelRowsFor = null;
        draw();
      });

      qs(m, '#ks-prov-clear').addEventListener('click', () => {
        selProviders.clear();
        drawProviders();
        refresh();
      });

      const bareEl = qs(m, '#ks-bare');
      const addBare = () => {
        const v = (bareEl.value || '').trim();
        if (!v) return;
        if (/[\s/]/.test(v)) {
          hintEl.textContent = 'A bare model id has no spaces or slashes — pick provider/model above to pin one pair.';
          hintEl.classList.add('warn');
          return;
        }
        selModels.add(v);
        bareEl.value = '';
        refresh();
        applyFilter();
      };
      qs(m, '#ks-bare-add').addEventListener('click', addBare);
      bareEl.addEventListener('keydown', (e) => {
        if (e.key === 'Enter') { e.preventDefault(); addBare(); }
      });

      chipsEl.addEventListener('click', (e) => {
        const btn = e.target.closest('button[data-bare]');
        if (!btn) return;
        selModels.delete(btn.dataset.bare);
        modelRowsFor = null;
        refresh();
        applyFilter();
      });

      const readExpiry = wireExpiry(m, 'ks', opts.expiresAtMs || null);

      qs(m, '#ks-cancel').addEventListener('click', closeDialog);
      qs(m, '#ks-save').addEventListener('click', async () => {
        const saveBtn = qs(m, '#ks-save');
        saveBtn.disabled = true;
        try {
          const expiresAtMs = readExpiry();
          if (expiresAtMs && expiresAtMs !== (opts.expiresAtMs || null) && expiresAtMs <= Date.now()
              && !await window.uiConfirmDialog('Expiry in the past', aw('expiryPastConfirm', 'That expiry is in the past — the key will be expired immediately. Save anyway?'), 'Save anyway')) {
            saveBtn.disabled = false;
            return;
          }
          const readLimit = (id) => {
            const raw = (qs(m, id).value || '').trim();
            if (!raw) return null;
            const v = Number(raw);
            if (!Number.isFinite(v) || v < 0) throw new Error('Spend limits must be a non-negative USD amount, or empty for no limit.');
            return v;
          };
          await opts.onSave({
            mode,
            models: Array.from(selModels).sort(),
            combos: Array.from(selCombos).sort(),
            providers: Array.from(selProviders).sort(),
            expiresAtMs,
            dailyUsageLimitUsd: readLimit('#ks-daily-limit'),
            weeklyUsageLimitUsd: readLimit('#ks-weekly-limit'),
            noLog: !!qs(m, '#ks-nolog').checked,
          });
          closeDialog();
        } catch (e) {
          saveBtn.disabled = false;
          hintEl.textContent = errText(e);
          hintEl.classList.add('warn');
        }
      });

      setMode(mode);
      draw();
      if (opts.loadCatalog) {
        Promise.resolve()
          .then(() => opts.loadCatalog())
          .then((c) => { catalog = c || { providers: [], combos: [] }; draw(); })
          .catch(() => { catalog = { providers: [], combos: [], __error: true }; draw(); });
      }
      // Focus now, not when the catalogue lands: a late focus() would yank
      // the keyboard away from wherever the operator already tabbed to.
      try {
        if (mode === 'all') qs(m, '#ks-mode [data-mode="all"]').focus();
        else qEl.focus();
      } catch (e) {}
    }

    return modal;
  }

  // ══════════════════════════════════════════════════════════════════════
  // API keys page
  // ══════════════════════════════════════════════════════════════════════

  const keyStatus = (k) => String(k.status || (k.enabled ? 'enabled' : 'disabled'));
  const scopeMode = (k) => (String(k.modelAccessMode || 'all') === 'restricted' ? 'restricted' : 'all');
  const allowedModels = (k) => (Array.isArray(k.allowedModels) ? k.allowedModels : []);
  const allowedCombos = (k) => (Array.isArray(k.allowedCombos) ? k.allowedCombos : []);
  const allowedProviders = (k) => (Array.isArray(k.allowedProviders) ? k.allowedProviders : []);
  const scopeCount = (k) => allowedModels(k).length + allowedCombos(k).length;

  // Spend caps are enforced server-side (security.rs spend_limit_exceeded:
  // spent >= limit blocks priced requests, and unpriced catalog models are
  // refused while any cap is set), but status_of() never mentions
  // them, so a capped key used to read as a green "active". Derive the
  // capped state from the same fields the server sends.
  const numOrNull = (v) => (v == null || v === '' || !Number.isFinite(Number(v)) ? null : Number(v));
  const capOf = (k) => {
    const dailyLimit = numOrNull(k.dailyUsageLimitUsd);
    const weeklyLimit = numOrNull(k.weeklyUsageLimitUsd);
    // Null spent is unknown, never $0.00.
    const dailySpent = numOrNull(k.dailySpentUsd);
    const weeklySpent = numOrNull(k.weeklySpentUsd);
    const dailyHit = dailyLimit != null && dailySpent != null && dailySpent >= dailyLimit;
    const weeklyHit = weeklyLimit != null && weeklySpent != null && weeklySpent >= weeklyLimit;
    return { dailyLimit, weeklyLimit, dailySpent, weeklySpent, dailyHit, weeklyHit,
             capped: dailyHit || weeklyHit, hasLimit: dailyLimit != null || weeklyLimit != null };
  };
  const isCapped = (k) => keyStatus(k) === 'enabled' && capOf(k).capped;
  const usd = (v) => '$' + Number(v || 0).toFixed(2);

  function statusChip(k) {
    const s = keyStatus(k);
    if (s === 'enabled' && capOf(k).capped) {
      const c = capOf(k);
      const which = c.dailyHit && c.weeklyHit ? 'daily + weekly limit reached'
        : c.dailyHit ? 'daily limit reached' : 'weekly limit reached';
      return `<span class="ui-chip warn" title="${esc('Priced requests are blocked until the window resets, or the limit is raised.')}"><i class="ui-dot"></i>${esc(which)}</span>`;
    }
    const label = {
      enabled: cw('active', 'active'),
      disabled: aw('statusDisabled', 'disabled'),
      // Disabled restricted keys are not "revoked" — the row still has an
      // Enable toggle. Name what the operator can undo.
      revoked: aw('statusDisabled', 'disabled'),
      expired: aw('statusExpired', 'expired'),
    }[s] || s;
    const tone = s === 'enabled' ? 'ok' : (s === 'expired' ? 'warn' : 'err');
    return `<span class="ui-chip ${tone}"><i class="ui-dot"></i>${esc(label)}</span>`;
  }

  // One plain line under the name: what this key spent, what stops it, and
  // whether its requests are logged. Only rendered when there is something
  // to say, so uncapped logged keys keep the compact row.
  function limitsLine(k) {
    const c = capOf(k);
    const parts = [];
    if (c.dailyLimit != null) parts.push(`<span class="${c.dailyHit ? 'is-capped' : ''}">${c.dailySpent == null ? 'spend unknown' : esc(usd(c.dailySpent))} of ${esc(usd(c.dailyLimit))} today</span>`);
    if (c.weeklyLimit != null) parts.push(`<span class="${c.weeklyHit ? 'is-capped' : ''}">${c.weeklySpent == null ? 'spend unknown' : esc(usd(c.weeklySpent))} of ${esc(usd(c.weeklyLimit))} this week</span>`);
    // Backend verdict (unpricedBlocked) mirrors enforcement exactly,
    // including a stored zero cap and limits toggled off; fall back to
    // limit presence only for older gateways that omit the field.
    const unpricedBlocked = typeof k.unpricedBlocked === 'boolean'
      ? k.unpricedBlocked : c.hasLimit;
    if (unpricedBlocked) parts.push(`<span class="is-capped">${esc('catalog models with no price are refused while this spend limit is set')}</span>`);
    const cost = numOrNull(k.cost_usd);
    const totalReq = numOrNull(k.total_requests);
    if (!c.hasLimit && cost != null && cost > 0) parts.push(esc(usd(cost)) + ' spent in total');
    if (!c.hasLimit && cost == null && totalReq != null && totalReq > 0) {
      parts.push(esc('total spend unknown'));
    }
    if (totalReq != null && totalReq > 0 && !(cost > 0) && !(Number(k.unpricedRequests) > 0)) {
      parts.push(esc('no priced spend recorded'));
    }
    if (k.noLog) parts.push(esc('no logging — requests with this key leave no log row'));
    const unpriced = numOrNull(k.unpricedRequests);
    if (unpriced != null && unpriced > 0) {
      parts.push(esc('cost not tracked for ' + unpriced + (unpriced === 1 ? ' unpriced request' : ' unpriced requests')));
    }
    return parts.length ? `<div class="keys-limits">${parts.join(' · ')}</div>` : '';
  }

  function scopeChip(k) {
    const provs = allowedProviders(k);
    const provChip = provs.length
      ? ` <span class="ui-chip accent" title="${esc('Only these providers: ' + provs.join(', '))}">providers: ${provs.length}</span>`
      : '';
    if (scopeMode(k) === 'restricted') {
      const n = scopeCount(k);
      const title = allowedModels(k).length + ' ' + cw('models', 'models') + ' · ' +
        allowedCombos(k).length + ' ' + cw('combos', 'combos');
      return `<span class="ui-chip accent" title="${esc(title)}">${esc(aw('restrictedShort', 'restricted'))} (${n})</span>${provChip}`;
    }
    return `<span class="ui-chip" title="${esc(aw('allModelsHint', 'Every model and combo is reachable'))}">${esc(aw('allShort', 'all'))} models</span>${provChip}`;
  }

  function keyRow(k) {
    const id = esc(k.id);
    const name = esc(k.name || aw('untitled', 'untitled'));
    const masked = esc(k.key || '');
    // Every interpolation below goes through esc(); the markup is built from
    // escaped strings only, so innerHTML never receives raw server text.
    const dead = !k.enabled || keyStatus(k) === 'expired';
    return `<tr class="${dead ? 'keys-off' : ''}" data-id="${id}" data-name="${name}">
      <td class="keys-name-c">
        <div class="keys-name">
          ${ICON(k.role === 'admin' ? 'vpn_key' : 'key')}
          <div class="keys-name-txt">
            <b title="${name}">${name}</b>
            <span class="keys-name-chips">
              ${k.role === 'admin' ? `<span class="ui-chip accent">${esc(aw('typeAdmin', 'admin'))}</span>` : ''}
              ${statusChip(k)}
            </span>
          </div>
        </div>
        ${limitsLine(k)}
      </td>
      <td>
        <div class="keys-key">
          <code data-mask="${masked}" title="${masked}">${masked}</code>
          <button type="button" class="ui-iconbtn" data-act="reveal" aria-pressed="false"
                  title="${esc(aw('reveal', 'Reveal the secret (audited)'))}"
                  aria-label="${esc(aw('reveal', 'Reveal the secret (audited)') + ' — ' + (k.name || ''))}">${ICON('lock')}</button>
        </div>
      </td>
      <td><span class="keys-cell-lbl">${esc(aw('permissions', 'Access'))} </span>${scopeChip(k)}</td>
      <td class="keys-created ui-muted ui-small"><span class="keys-cell-lbl">${esc(cw('created', 'created'))}</span> <span class="ui-num">${esc(fmtDate(k.created_at_ms))}</span></td>
      <td class="keys-expires ui-small"><span class="keys-cell-lbl">${esc(aw('expires', 'expires'))}</span> ${expiryCell(k)}</td>
      <td class="keys-used">
        <span class="ui-num"><span class="keys-cell-lbl">${esc(aw('lastUsed', 'last used'))}</span> ${esc(!k.last_used_at_ms && numOrNull(k.total_requests) > 0 ? 'not recorded' : fmtAgo(k.last_used_at_ms))}</span>
        <small class="ui-num"> · ${numOrNull(k.total_requests) == null ? '—' : fmtInt(k.total_requests)} ${esc(aw('reqShort', 'req'))}${numOrNull(k.total_requests) == null ? ' (unknown)' : ''}</small>
      </td>
      <td class="keys-a">
        <div class="keys-actions">
          <button type="button" class="ui-iconbtn" data-act="toggle" data-on="${k.enabled ? 'true' : 'false'}"
                  title="${esc(k.enabled ? cw('disable', 'Disable') : cw('enable', 'Enable'))}"
                  aria-label="${esc((k.enabled ? cw('disable', 'Disable') : cw('enable', 'Enable')) + ' ' + (k.name || ''))}">${ICON(k.enabled ? 'toggle_on' : 'toggle_off')}</button>
          <button type="button" class="ui-iconbtn" data-act="scope"
                  title="${esc(aw('editScope', 'Edit model access'))}"
                  aria-label="${esc(aw('editScope', 'Edit model access') + ' — ' + (k.name || ''))}">${ICON('lock_person')}</button>
          <button type="button" class="ui-iconbtn" data-act="rotate"
                  title="${esc(aw('rotate', 'Rotate secret'))}"
                  aria-label="${esc(aw('rotate', 'Rotate secret') + ' — ' + (k.name || '') + '. The old secret stops working.')}">${ICON('refresh')}</button>
          <button type="button" class="ui-iconbtn keys-danger" data-act="delete"
                  title="${esc(aw('revoke', 'Delete key'))}"
                  aria-label="${esc(aw('revoke', 'Delete key') + ' — ' + (k.name || '') + '. Clients using it stop working.')}">${ICON('delete')}</button>
        </div>
      </td>
    </tr>`;
  }

  function skeletonRows(n) {
    return Array.from({ length: n }, (_, i) =>
      `<tr class="keys-skelrow" aria-hidden="true">
         <td><span class="ui-skel" style="width:${45 + ((i * 17) % 40)}%"></span></td>
         <td><span class="ui-skel" style="width:${55 + ((i * 11) % 30)}%"></span></td>
         <td><span class="ui-skel" style="width:60%"></span></td>
         <td><span class="ui-skel" style="width:70%"></span></td>
         <td><span class="ui-skel" style="width:65%"></span></td>
         <td><span class="ui-skel" style="width:50%"></span></td>
         <td></td>
       </tr>`).join('');
  }

  function keysBody() {
    injectCss();
    // A dialog outlives #page (it lives on <body>); close a stale one
    // through the normal path so overflow/overlay/focus are restored.
    if (dlg) closeDialog();

    return `<div class="ui-page" id="keys-page">
      <div class="ui-phead">
        <div class="ui-phead-main">
          <h1>${esc(aw('title', 'API keys'))}</h1>
        </div>
      </div>

      <section class="ui-card keys-card">
        <div class="ui-toolbar keys-toolbar" id="keys-toolbar">
          <label class="ui-search" for="keys-q">${ICON('search')}
            <input type="search" id="keys-q" autocomplete="off" spellcheck="false"
                   placeholder="${esc(cw('search', 'Search'))}…" aria-label="${esc(cw('search', 'Search'))}">
          </label>
          <div class="ui-seg keys-seg" id="keys-filter" role="group" aria-label="${esc(aw('filterStatus', 'Filter by status'))}">
            <button type="button" data-f="all" aria-pressed="true">${esc(cw('all', 'All'))}<span class="keys-seg-n" data-n="all"></span></button>
          </div>
          <span class="keys-fwrap">
            <button type="button" class="ui-btn ghost keys-fbtn" id="keys-fbtn"
                    aria-expanded="false" aria-controls="keys-pop"
                    title="${esc(aw('filters', 'Filters'))}" aria-label="${esc(aw('filters', 'Filters'))}">
              ${ICON('tune')}<span class="keys-fbtn-lbl">${esc(aw('filters', 'Filters'))}</span><span class="keys-seg-n" id="keys-fcount"></span>
            </button>
            <div class="keys-pop" id="keys-pop" hidden>
              <div class="keys-pop-group">
                <span class="ui-eyebrow">${esc(aw('role', 'Role'))}</span>
                <div class="ui-seg" id="keys-f-role" role="group" aria-label="${esc(aw('role', 'Role'))}">
                  <button type="button" data-r="any" aria-pressed="true">${esc(cw('any', 'Any'))}</button>
                  <button type="button" data-r="admin" aria-pressed="false">${esc(aw('typeAdmin', 'Admin'))}</button>
                  <button type="button" data-r="default" aria-pressed="false">${esc(aw('roleStandard', 'Standard'))}</button>
                </div>
              </div>
              <div class="keys-pop-group">
                <span class="ui-eyebrow">${esc(aw('accessMode', 'Model access'))}</span>
                <div class="ui-seg" id="keys-f-access" role="group" aria-label="${esc(aw('accessMode', 'Model access'))}">
                  <button type="button" data-a="any" aria-pressed="true">${esc(cw('any', 'Any'))}</button>
                  <button type="button" data-a="all" aria-pressed="false">${esc(aw('allShort', 'all models'))}</button>
                  <button type="button" data-a="restricted" aria-pressed="false">${esc(aw('restrictedShort', 'restricted'))}</button>
                </div>
              </div>
              <div class="keys-pop-foot">
                <span class="keys-pop-n ui-muted" id="keys-pop-n"></span>
                <button type="button" class="ui-btn ghost" id="keys-f-clear">${esc(aw('resetFilters', 'Reset'))}</button>
              </div>
            </div>
          </span>
          <span class="ui-spacer"></span>
          <button type="button" class="ui-btn primary" id="keys-new" title="${esc(aw('newKey', 'New key'))}" aria-label="${esc(aw('newKey', 'New key'))}">${ICON('add')}<span class="keys-new-lbl">${esc(aw('newKey', 'New key'))}</span></button>
        </div>

        <div class="keys-tblwrap">
          <table class="ui-tbl keys-tbl" id="keys-tbl">
            <thead>
              <tr>
                <th scope="col">${esc(cw('name', 'Name'))}</th>
                <th scope="col">${esc(aw('keyColumn', 'Key'))}</th>
                <th scope="col">${esc(aw('permissions', 'Access'))}</th>
                <th scope="col">${esc(cw('created', 'Created'))}</th>
                <th scope="col">${esc(aw('expires', 'Expires'))}</th>
                <th scope="col">${esc(aw('lastUsed', 'Last used'))}</th>
                <th scope="col" class="keys-a"><span class="sr-only">${esc(cw('actions', 'Actions'))}</span></th>
              </tr>
            </thead>
            <tbody id="keys-rows">${skeletonRows(5)}</tbody>
          </table>
        </div>
        <div id="keys-pager"></div>
        <div class="ui-card-foot" id="keys-foot" role="status">${esc(aw('loading', 'Loading keys…'))}</div>
      </section>
    </div>`;
  }

  async function keysAfter() {
    const page = document.getElementById('keys-page');
    if (!page) return;

    const tbody = qs(page, '#keys-rows');
    const foot = qs(page, '#keys-foot');
    const pagerEl = qs(page, '#keys-pager');
    const searchEl = qs(page, '#keys-q');
    const filterEl = qs(page, '#keys-filter');

    let all = [];
    let filter = 'all';
    let fRole = 'any';
    let fAccess = 'any';
    let q = '';
    let loadError = null;
    let pageNo = 0;
    let catalogCache = null;
    let catalogAt = 0;
    let pendingFocusSel = null;

    // Status buckets come from the data, not from a fixed list: a build that
    // never expires keys should not paint an "Expired 0" segment.
    const BUCKETS = ['active', 'capped', 'disabled', 'expired'];
    const bucketLabel = (b) => ({
      active: cw('active', 'Active'),
      capped: 'Limit reached',
      disabled: aw('statusDisabled', 'Disabled'),
      expired: aw('statusExpired', 'Expired'),
    }[b] || b);

    function bucketOf(k) {
      if (isCapped(k)) return 'capped';
      const s = keyStatus(k);
      if (s === 'enabled') return 'active';
      return s === 'revoked' ? 'disabled' : s;
    }

    function activeFilterCount() {
      return (fRole === 'any' ? 0 : 1) + (fAccess === 'any' ? 0 : 1);
    }

    function renderSeg() {
      const present = BUCKETS;
      const items = [{ id: 'all', label: cw('all', 'All'), n: all.length }].concat(
        present.map((b) => ({ id: b, label: bucketLabel(b), n: all.filter((k) => bucketOf(k) === b).length })));
      filterEl.innerHTML = items.map((it) =>
        `<button type="button" data-f="${it.id}" aria-pressed="${it.id === filter}">${esc(it.label)}<span class="keys-seg-n" data-n="${it.id}"> ${it.n}</span></button>`).join('');
    }

    function visible() {
      const needle = q.trim().toLowerCase();
      return all.filter((k) => {
        if (filter !== 'all' && bucketOf(k) !== filter) return false;
        if (fRole !== 'any' && String(k.role || 'default') !== fRole) return false;
        if (fAccess !== 'any') {
          const restricted = scopeMode(k) === 'restricted' || allowedProviders(k).length > 0;
          if ((fAccess === 'restricted') !== restricted) return false;
        }
        if (!needle) return true;
        return String(k.name || '').toLowerCase().indexOf(needle) >= 0
          || String(k.key || '').toLowerCase().indexOf(needle) >= 0
          || String(k.id || '').toLowerCase().indexOf(needle) >= 0;
      });
    }

    // Toolbar chrome that must follow every render: filter badge, popover
    // count, and the aria-expanded mirror of the popover's open state.
    function syncChrome() {
      const n = activeFilterCount();
      const badge = qs(page, '#keys-fcount');
      if (badge) badge.textContent = n ? ' ' + n : '';
      const pn = qs(page, '#keys-pop-n');
      if (pn) pn.textContent = visible().length + ' of ' + all.length;
      const fb = qs(page, '#keys-fbtn');
      const pop = qs(page, '#keys-pop');
      if (fb && pop) fb.setAttribute('aria-expanded', String(!pop.hidden));
    }

    function draw() {
      // A redraw replaces tbody/pager; keep the keyboard on the same row
      // action instead of dropping focus to <body> after toggle/delete.
      const ae = document.activeElement;
      const aeTr = ae && ae.closest ? ae.closest('tr[data-id]') : null;
      const focusSel = aeTr && ae.dataset && ae.dataset.act
        ? 'tr[data-id="' + window.CSS.escape(aeTr.dataset.id) + '"] [data-act="'
          + window.CSS.escape(ae.dataset.act) + '"]'
        : (ae && pagerEl.contains(ae) && ae.dataset && ae.dataset.pager
          ? '#keys-pager [data-pager="' + window.CSS.escape(ae.dataset.pager) + '"]' : null);
      const restoreFocus = () => {
        const sel = pendingFocusSel || focusSel;
        pendingFocusSel = null;
        if (!sel) return;
        const t = document.querySelector(sel)
          || qs(page, '#keys-new');
        if (t && t.focus && document.activeElement !== t) {
          try { t.focus(); } catch (e) {}
        }
      };
      syncChrome();
      if (loadError) {
        tbody.innerHTML =
          `<tr><td colspan="7" class="ui-statecell">
             <div class="ui-error" role="alert" style="margin:12px">
               ${esc(aw('loadFailed', 'Could not load API keys'))} — ${esc(errText(loadError))}.
               <button type="button" class="ui-btn ghost" id="keys-retry" style="margin-left:8px">${esc(aw('retry', 'Retry'))}</button>
             </div>
           </td></tr>`;
        foot.textContent = ''; pagerEl.innerHTML = '';
        wireRetry();
        restoreFocus();
        return;
      }
      if (!all.length) {
        tbody.innerHTML =
          `<tr><td colspan="7" class="ui-statecell">
             <div class="ui-empty">
               ${ICON('vpn_key')}
               <div>${esc(aw('emptyKeys', 'No API keys yet.'))} Inference is refused until you create the first key.</div>
               <button type="button" class="ui-btn ghost" data-empty-new>${ICON('add')}${esc(aw('create', 'Create key'))}</button>
             </div>
           </td></tr>`;
        const b = qs(tbody, '[data-empty-new]');
        if (b) b.addEventListener('click', openCreate);
        pagerEl.innerHTML = '';
        foot.textContent = '0 of 0 ' + cw('keys', 'keys');
        restoreFocus();
        return;
      }
      const rows = visible();
      if (!rows.length) {
        tbody.innerHTML =
          `<tr><td colspan="7" class="ui-statecell">
             <div class="ui-empty">
               ${ICON('search')}
               <div>${esc(aw('noMatch', 'No keys match this search or filter.'))}</div>
               <button type="button" class="ui-btn ghost" data-clear-filter>${esc(aw('clearFilters', 'Clear filters'))}</button>
             </div>
           </td></tr>`;
        pagerEl.innerHTML = '';
        const b = qs(tbody, '[data-clear-filter]');
        if (b) b.addEventListener('click', () => {
          q = '';
          searchEl.value = '';
          fRole = 'any';
          fAccess = 'any';
          pageNo = 0;
          qsa(page, '#keys-f-role button').forEach((x) => x.setAttribute('aria-pressed', String(x.dataset.r === 'any')));
          qsa(page, '#keys-f-access button').forEach((x) => x.setAttribute('aria-pressed', String(x.dataset.a === 'any')));
          setFilter('all');
        });
        foot.textContent = rows.length + ' of ' + all.length + ' ' + cw('keys', 'keys');
        restoreFocus();
        return;
      }
      const win = window.ui.window(rows, pageNo, 50);
      pageNo = win.page;
      tbody.innerHTML = win.rows.map(keyRow).join('');
      pagerEl.innerHTML = window.ui.pager(win, 'API key pages');
      foot.textContent = rows.length + ' of ' + all.length + ' ' + cw('keys', 'keys')
        + ' matching filters · ' + all.filter((k) => allowedProviders(k).length).length
        + ' provider-restricted · ' + aw('revealNote', 'revealing a secret is audited');
      restoreFocus();
    }

    function setFilter(next) {
      pageNo = 0;
      filter = next;
      qsa(filterEl, 'button').forEach((b) => b.setAttribute('aria-pressed', String(b.dataset.f === filter)));
      draw();
    }

    // Filters popover: role + model-access refinements layered on the status
    // segments. Single open state; the document listener is re-bound per
    // render and the previous one is dropped, so navigation cannot stack them.
    function wireFilters() {
      const pop = qs(page, '#keys-pop');
      const fbtn = qs(page, '#keys-fbtn');
      const roleEl = qs(page, '#keys-f-role');
      const accessEl = qs(page, '#keys-f-access');
      if (!pop || !fbtn || !roleEl || !accessEl) return;

      let popOverlay = null;
      const openPop = (on) => {
        pop.hidden = !on;
        fbtn.setAttribute('aria-expanded', String(on));
        if (on && !popOverlay && window.uiOverlay) {
          popOverlay = window.uiOverlay.push(pop, 'popover');
        } else if (!on && popOverlay) {
          popOverlay.release();
          popOverlay = null;
        }
      };

      fbtn.addEventListener('click', () => openPop(pop.hidden));

      const pick = (host, attr, key, set) => host.addEventListener('click', (e) => {
        const b = e.target.closest('button[' + attr + ']');
        if (!b) return;
        qsa(host, 'button').forEach((x) => x.setAttribute('aria-pressed', String(x === b)));
        set(b.dataset[key]);
        draw();
      });
      pick(roleEl, 'data-r', 'r', (v) => { fRole = v; pageNo = 0; });
      pick(accessEl, 'data-a', 'a', (v) => { fAccess = v; pageNo = 0; });

      qs(page, '#keys-f-clear').addEventListener('click', () => {
        fRole = 'any';
        fAccess = 'any';
        pageNo = 0;
        qsa(roleEl, 'button').forEach((x) => x.setAttribute('aria-pressed', String(x.dataset.r === 'any')));
        qsa(accessEl, 'button').forEach((x) => x.setAttribute('aria-pressed', String(x.dataset.a === 'any')));
        draw();
      });

      if (popDocOff) { popDocOff(); popDocOff = null; }
      const onDoc = (e) => {
        if (!document.contains(pop)) {
          if (popDocOff) { popDocOff(); popDocOff = null; }
          return;
        }
        if (e.type === 'keydown') {
          if (e.key === 'Escape' && !pop.hidden
              && (!popOverlay || popOverlay.isTop())) {
            e.stopPropagation();
            openPop(false);
            try { fbtn.focus(); } catch (err) {}
          }
          return;
        }
        if (pop.hidden) return;
        if (pop.contains(e.target) || fbtn.contains(e.target)) return;
        openPop(false);
      };
      document.addEventListener('click', onDoc, true);
      document.addEventListener('keydown', onDoc, true);
      popDocOff = () => {
        document.removeEventListener('click', onDoc, true);
        document.removeEventListener('keydown', onDoc, true);
      };
    }

    function wireRetry() {
      const btn = qs(tbody, '#keys-retry');
      if (btn) btn.addEventListener('click', () => load());
    }

    async function load() {
      loadError = null;
      if (!all.length) tbody.innerHTML = skeletonRows(5);
      try {
        const v = await api('/v1/api-keys');
        all = Array.isArray(v.api_keys) ? v.api_keys : [];
      } catch (e) {
        loadError = e;
        all = [];
      }
      renderSeg();
      draw();
    }

    // ── reveal: audited POST, then click-to-copy, second click re-masks ──
    function hideSecret(btn) {
      const cell = btn.closest('.keys-key');
      const code = cell && cell.querySelector('code');
      const tr = btn.closest('tr');
      if (btn._hideTimer) { clearTimeout(btn._hideTimer); btn._hideTimer = null; }
      if (!code) return;
      code.textContent = code.dataset.mask || code.textContent;
      code.classList.remove('is-shown');
      code.removeAttribute('title');
      code.removeAttribute('role');
      code.removeAttribute('tabindex');
      code.removeAttribute('aria-label');
      code.onclick = null;
      code.onkeydown = null;
      code.style.cursor = '';
      btn.setAttribute('aria-pressed', 'false');
      btn.querySelector('.material-symbols-outlined').textContent = 'lock';
      btn.title = aw('reveal', 'Reveal the secret (audited)');
      btn.setAttribute('aria-label',
        btn.title + ' — ' + ((tr && tr.dataset.name) || ''));
    }

    async function reveal(btn) {
      const cell = btn.closest('.keys-key');
      const code = cell.querySelector('code');
      const tr = btn.closest('tr');
      if (btn.getAttribute('aria-pressed') === 'true') {
        hideSecret(btn);
        return;
      }
      // One revealed secret at a time.
      qsa(tbody, '[data-act="reveal"][aria-pressed="true"]')
        .forEach((other) => { if (other !== btn) hideSecret(other); });
      btn.disabled = true;
      btn.classList.add('is-busy');
      try {
        const v = await api('/v1/api-keys/' + encodeURIComponent(tr.dataset.id) + '/reveal', { method: 'POST' });
        if (!v || typeof v.key !== 'string' || !v.key) throw new Error('reveal returned no secret');
        code.textContent = v.key;
        code.classList.add('is-shown');
        code.title = aw('copyHint', 'click to copy');
        code.style.cursor = 'pointer';
        code.setAttribute('role', 'button');
        code.setAttribute('tabindex', '0');
        code.setAttribute('aria-label', cw('copy', 'Copy') + ' — ' + (tr.dataset.name || ''));
        code.onclick = () => { copyText(v.key, cw('copied', 'copied')); };
        code.onkeydown = (ev) => {
          if (ev.key === 'Enter' || ev.key === ' ') { ev.preventDefault(); copyText(v.key, cw('copied', 'copied')); }
        };
        btn.setAttribute('aria-pressed', 'true');
        btn.querySelector('.material-symbols-outlined').textContent = 'lock_open';
        btn.title = aw('hide', 'Hide the secret');
        btn.setAttribute('aria-label', btn.title + ' — ' + (tr.dataset.name || ''));
        if (btn._hideTimer) clearTimeout(btn._hideTimer);
        btn._hideTimer = setTimeout(() => {
          if (btn.isConnected) hideSecret(btn);
        }, 60000);
      } catch (e) {
        // Keep the masked value and say why, but stay retryable: a transient
        // failure must not brick reveal for this row until a page reload.
        const status = httpStatus(e);
        toast(aw('revealUnavailable', 'Reveal is unavailable here')
          + (status ? ` (HTTP ${status})` : '') + ' — ' + errText(e), false);
      } finally {
        btn.disabled = false;
        btn.classList.remove('is-busy');
      }
    }

    async function patchKey(id, body) {
      return api('/v1/api-keys/' + encodeURIComponent(id), {
        method: 'PATCH',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(body),
      });
    }

    async function loadCatalog(force) {
      const fresh = catalogCache && !force && Date.now() - catalogAt < 60000;
      if (fresh) return catalogCache;
      const v = await api('/v1/model-catalog/choices');
      catalogCache = {
        providers: Array.isArray(v.providers) ? v.providers : [],
        combos: Array.isArray(v.combos) ? v.combos : [],
      };
      catalogAt = Date.now();
      return catalogCache;
    }

    function openScopeFor(k) {
      openScopePicker({
        name: k.name || '',
        admin: k.role === 'admin',
        mode: scopeMode(k),
        models: allowedModels(k),
        combos: allowedCombos(k),
        providers: allowedProviders(k),
        expiresAtMs: expiryMs(k),
        dailyUsageLimitUsd: numOrNull(k.dailyUsageLimitUsd),
        weeklyUsageLimitUsd: numOrNull(k.weeklyUsageLimitUsd),
        noLog: !!k.noLog,
        catalog: catalogCache,
        loadCatalog: () => loadCatalog(false),
        loadCatalogForce: () => loadCatalog(true),
        onSave: async ({ mode, models, combos, providers, expiresAtMs, dailyUsageLimitUsd, weeklyUsageLimitUsd, noLog }) => {
          // expiresAtMs must ride with the scoping fields: the PATCH handler
          // only applies update_fields (name/type/expiresAtMs) when a scoping
          // field is present. null clears the expiry server-side.
          await patchKey(k.id, {
            model_access_mode: mode, allowed_models: models, allowed_combos: combos,
            // Always send provider access ([] clears to all): omitting
            // it would silently keep the old restriction.
            allowed_providers: providers || [],
            expiresAtMs: expiresAtMs == null ? null : expiresAtMs,
            dailyUsageLimitUsd, weeklyUsageLimitUsd, noLog,
          });
          toast(cw('saved', 'saved'));
          await load();
        },
      });
    }

    function showSecret({ title, secret, id, canScope, note }) {
      openDialog({
        title: title,
        width: 560,
        bodyClass: 'pad',
        body: `<div class="keys-secret">
            <p>${esc(aw('copyNow', 'Copy this secret now.'))}</p>
            <div class="keys-key">
              <code class="is-shown">${esc(secret)}</code>
              <button type="button" class="ui-btn ghost" id="sec-copy">${ICON('content_copy')}${esc(cw('copy', 'Copy'))}</button>
            </div>
            <p class="ui-muted ui-small">${esc(aw('secretUsage', 'Send it as Authorization: Bearer <key> to any /v1 endpoint.'))}</p>
            ${note ? `<p class="ui-small" role="status">${esc(note)}</p>` : ''}
          </div>`,
        foot: `${canScope ? `<button type="button" class="ui-btn ghost" id="sec-scope">${esc(aw('editScope', 'Edit model access'))}</button>` : ''}
               <span class="ui-spacer"></span>
               <button type="button" class="ui-btn primary" data-done>${esc(cw('done', 'Done'))}</button>`,
        mount: (m) => {
          qs(m, '#sec-copy').addEventListener('click', () => copyText(secret, cw('copied', 'copied')));
          qs(m, '[data-done]').addEventListener('click', closeDialog);
          const scopeBtn = qs(m, '#sec-scope');
          if (scopeBtn) {
            scopeBtn.addEventListener('click', () => {
              closeDialog();
              const entry = all.find((x) => x.id === id);
              if (entry) openScopeFor(entry);
            });
          }
          try { qs(m, '#sec-copy').focus(); } catch (e) {}
        },
      });
    }

    function openCreate() {
      let role = 'default';
      let mode = 'all';

      const modal = openDialog({
        title: aw('createTitle', 'Create API key'),
        width: 560,
        bodyClass: 'pad',
        body: `<div class="keys-form">
            <label class="ui-field">
              <span>${esc(cw('name', 'Name'))}</span>
              <input class="ui-input" id="kc-name" maxlength="200" autocomplete="off"
                     aria-describedby="kc-name-error"
                     placeholder="${esc(aw('keyNamePlaceholder', 'e.g. ci-pipeline'))}">
              <span class="ui-field-error" id="kc-name-error" role="alert" hidden></span>
            </label>
            <div class="ui-field">
              <span>${esc(aw('role', 'Role'))}</span>
              <div class="ui-seg" id="kc-role" role="group" aria-label="${esc(aw('role', 'Role'))}">
                <button type="button" data-role="default" aria-pressed="true">${esc(aw('roleStandard', 'Standard'))}</button>
                <button type="button" data-role="admin" aria-pressed="false">${esc(aw('roleAdmin', 'Admin'))}</button>
              </div>
              <span class="ui-help" id="kc-role-help">${esc(aw('roleHelp', 'Admin keys bypass model access. Provider access can still restrict any key after creating it.'))}</span>
            </div>
            <div class="ui-field">
              <span>${esc(aw('accessMode', 'Model access'))}</span>
              <div class="ui-seg" id="kc-mode" role="group" aria-label="${esc(aw('accessMode', 'Model access'))}">
                <button type="button" data-mode="all" aria-pressed="true">${esc(aw('accessAllShort', 'All models & combos'))}</button>
                <button type="button" data-mode="restricted" aria-pressed="false">${esc(aw('accessRestricted', 'Restricted'))}</button>
              </div>
              <span class="ui-help" id="kc-mode-help">${esc(aw('createScopeHelp', 'Restricted keys start empty — pick their models right after creating.'))}</span>
            </div>
            <div class="ui-field">
              <span>${esc(aw('expiry', 'Expiry'))}</span>
              ${expiryFieldHtml('kc', null)}
            </div>
          </div>`,
        foot: `<span class="ui-spacer"></span>
               <button type="button" class="ui-btn ghost" data-cancel>${esc(cw('cancel', 'Cancel'))}</button>
               <button type="button" class="ui-btn primary" id="kc-create">${esc(aw('create', 'Create key'))}</button>`,
        mount: (m) => {
          const nameEl = qs(m, '#kc-name');
          const readExpiry = wireExpiry(m, 'kc');
          const sync = () => {
            qsa(m, '#kc-role button').forEach((b) => b.setAttribute('aria-pressed', String(b.dataset.role === role)));
            qsa(m, '#kc-mode button').forEach((b) => {
              const dis = role === 'admin' && b.dataset.mode === 'restricted';
              b.setAttribute('aria-pressed', String(b.dataset.mode === mode));
              b.disabled = dis;
              b.style.opacity = dis ? '.4' : '';
            });
            qs(m, '#kc-mode-help').textContent = role === 'admin'
              ? aw('adminModeHelp', 'Admin keys reach every model.')
              : aw('createScopeHelp', 'Restricted keys start empty — pick their models right after creating.');
          };
          qsa(m, '#kc-role button').forEach((b) => b.addEventListener('click', () => {
            role = b.dataset.role;
            if (role === 'admin') mode = 'all';
            sync();
          }));
          qsa(m, '#kc-mode button').forEach((b) => b.addEventListener('click', () => {
            if (b.disabled) return;
            mode = b.dataset.mode;
            sync();
          }));
          nameEl.addEventListener('input', () => {
            nameEl.removeAttribute('aria-invalid');
            const errEl = qs(m, '#kc-name-error');
            if (errEl) { errEl.hidden = true; errEl.textContent = ''; }
          });
          qs(m, '[data-cancel]').addEventListener('click', closeDialog);
          qs(m, '#kc-create').addEventListener('click', async () => {
            const btn = qs(m, '#kc-create');
            if (btn.disabled) return;
            btn.disabled = true; // before confirm awaits: no orphan duplicates
            const name = (nameEl.value || '').trim();
            if (!name) {
              const errEl = qs(m, '#kc-name-error');
              if (errEl) {
                errEl.textContent = 'Name the key first — the name is how you tell keys apart later.';
                errEl.hidden = false;
              }
              nameEl.setAttribute('aria-invalid', 'true');
              btn.disabled = false;
              try { nameEl.focus(); } catch (e) {}
              return;
            }
            if (all.some((x) => String(x.name || '').toLowerCase() === name.toLowerCase())
                && !await window.uiConfirmDialog('Name already used',
                  'Another key is already named "' + name + '". Create a second one with the same name?',
                  'Create anyway')) { btn.disabled = false; return; }
            let expiresAtMs;
            try { expiresAtMs = readExpiry(); } catch (e) {
              toast(errText(e), false); btn.disabled = false;
              const expEl = qs(m, '#kc-expiry');
              if (expEl && !expEl.disabled) {
                expEl.setAttribute('aria-invalid', 'true');
                try { expEl.focus(); } catch (err) {}
              }
              return;
            }
            if (expiresAtMs && expiresAtMs <= Date.now()
                && !await window.uiConfirmDialog('Expiry in the past', aw('expiryPastConfirm', 'That expiry is in the past — the key will be expired immediately. Create anyway?'), 'Create anyway')) { btn.disabled = false; return; }
            try {
              const v = await api('/v1/api-keys', {
                method: 'POST',
                headers: { 'content-type': 'application/json' },
                body: JSON.stringify({
                  name: name,
                  role: role,
                  type: role === 'admin' ? 'admin' : (mode === 'restricted' ? 'restricted' : 'standard'),
                  modelAccessMode: mode,
                  allowedModels: [],
                  allowedCombos: [],
                  allowedProviders: [],
                  // Create stores expiresAtMs atomically (admin.rs
                  // parse_expires_at_ms); no follow-up PATCH window where
                  // the key is live without its expiry.
                  expiresAtMs: expiresAtMs || null,
                }),
              });
              const created = (v && v.api_key) || null;
              if (!created || !created.key) throw new Error('the key was not returned');
              const note = expiresAtMs
                ? expirySummary({ expiresAtMs })
                : aw('neverExpiresLong', 'No expiry — this key does not expire.');
              closeDialog();
              toast(aw('created', 'key created'));
              await load();
              showSecret({
                title: aw('secretTitle', 'Your new key'),
                secret: created.key,
                id: created.id,
                canScope: true, // provider access applies to every key, admin included
                note,
              });
            } catch (e) {
              btn.disabled = false;
              toast(errText(e), false);
            }
          });
          try { nameEl.focus(); } catch (e) {}
        },
      });
      return modal;
    }

    // ── row actions, event delegated so re-renders keep working ──────────
    tbody.addEventListener('click', async (e) => {
      const btn = e.target.closest('button[data-act]');
      if (!btn) return;
      const tr = btn.closest('tr');
      const id = tr && tr.dataset.id;
      const entry = all.find((x) => x.id === id);
      if (!id) return;

      if (btn.dataset.act === 'reveal') { reveal(btn); return; }
      if (!entry) return;
      // Disabling the button drops focus before the reload redraws, so
      // remember where the keyboard was for draw() to restore.
      pendingFocusSel = 'tr[data-id="' + window.CSS.escape(id)
        + '"] [data-act="' + window.CSS.escape(btn.dataset.act) + '"]';

      if (btn.dataset.act === 'toggle') {
        btn.disabled = true;
        try {
          await patchKey(id, { enabled: !(btn.dataset.on === 'true') });
          await load();
        } catch (err) {
          btn.disabled = false;
          toast(errText(err), false);
        }
        return;
      }
      if (btn.dataset.act === 'scope') { openScopeFor(entry); return; }
      if (btn.dataset.act === 'rotate') {
        if (!await window.uiConfirmDialog(
          'Rotate secret for “' + (entry.name || 'this key') + '”?',
          'A new secret is created and the old one stops working straight away. Clients still using the old secret will fail until you update them.',
          'Rotate secret')) return;
        btn.disabled = true;
        try {
          const v = await api('/v1/api-keys/' + encodeURIComponent(id) + '/rotate', { method: 'POST' });
          const fresh = (v && v.api_key) || null;
          if (!fresh || !fresh.key) throw new Error('the new secret was not returned');
          await load();
          showSecret({ title: aw('rotatedTitle', 'New secret for ' + (entry.name || aw('untitled', 'untitled'))), secret: fresh.key, id, canScope: false });
        } catch (err) {
          btn.disabled = false;
          toast(errText(err), false);
        }
        return;
      }
      if (btn.dataset.act === 'delete') {
        if (!await window.uiConfirmDialog(
          'Delete key “' + (entry.name || 'this key') + '”?',
          'Clients using this key stop working straight away. This cannot be undone — disabling the key instead keeps it for later.',
          'Delete key')) return;
        btn.disabled = true;
        try {
          await api('/v1/api-keys/' + encodeURIComponent(id), { method: 'DELETE' });
          toast(aw('deleted', 'key deleted'));
          await load();
        } catch (err) {
          btn.disabled = false;
          toast(errText(err), false);
        }
      }
    });

    pagerEl.addEventListener('click', (e) => {
      const b = e.target.closest('[data-pager]');
      if (!b || b.disabled) return;
      pageNo += b.dataset.pager === 'next' ? 1 : -1;
      draw();
    });
    searchEl.addEventListener('input', () => { q = searchEl.value || ''; pageNo = 0; draw(); });
    // Delegated: the status segments are rebuilt from the data on every load.
    filterEl.addEventListener('click', (e) => {
      const b = e.target.closest('button[data-f]');
      if (b) setFilter(b.dataset.f);
    });
    qs(page, '#keys-new').addEventListener('click', openCreate);
    wireFilters();

    await load();
  }

  PAGES.apikeys = {
    title: 'API keys',
    body: keysBody,
    after: keysAfter,
  };

  // ══════════════════════════════════════════════════════════════════════
  // Endpoints page
  // ══════════════════════════════════════════════════════════════════════

  const EP_TITLES = {
    chat: 'Chat completions',
    responses: 'Responses',
    completions: 'Legacy completions',
    messages: 'Anthropic messages',
    embeddings: 'Embeddings',
    'images-generations': 'Image generation',
    'images-edits': 'Image edits',
    'audio-transcriptions': 'Audio transcriptions',
    'audio-speech': 'Audio speech',
    'images-upscale': 'Image upscale',
    videos: 'Videos',
    'audio-translations': 'Audio translations',
    'speech-to-text': 'Speech to text (alias)',
    'text-to-speech': 'Text to speech (alias)',
    ocr: 'OCR',
    'count-tokens': 'Count tokens',
    rerank: 'Rerank',
    moderations: 'Moderations',
    batches: 'Batches',
    files: 'Files',
    'models-list': 'Models',
    'music-generations': 'Music generation',
    'videos-generations': 'Video generation',
    search: 'Web search',
  };

  const EP_DESC = {
    ocr: 'Documents go to the chosen provider.',
    batches: 'Pick the provider with the x-omniroute-provider header.',
  };

  const EP_GROUPS = [
    ['Chat', ['chat', 'responses', 'completions', 'messages', 'count-tokens']],
    ['Media & multimodal', ['embeddings', 'images-generations', 'images-edits', 'images-upscale', 'videos', 'videos-generations', 'music-generations', 'audio-transcriptions', 'audio-translations', 'audio-speech', 'speech-to-text', 'text-to-speech', 'ocr']],
    ['Tools', ['search', 'rerank', 'moderations', 'batches', 'files', 'models-list']],
  ];

  function endpointsBody() {
    injectCss();
    if (dlg) closeDialog();

    return `<div class="ui-page" id="ep-page">
      <div class="ui-phead">
        <div class="ui-phead-main">
          <h1>${esc(ew('title', 'Endpoints'))}</h1>
        </div>
        <div class="ui-phead-actions">
          <a class="ui-btn primary" id="ep-test" href="/v1/models" target="_blank" rel="noopener">${ICON('play_arrow')}${esc(ew('testEndpoint', 'Test endpoint'))}</a>
        </div>
      </div>

      <section class="ui-card" id="ep-conn">
        <div class="ui-card-head"><h2>${esc(ew('connection', 'Connection'))}</h2></div>
        <div class="ui-card-body flush">
          <div class="keys-rows" id="ep-conn-rows">
            <div class="keys-row"><span class="ui-eyebrow">public</span><span class="ui-skel" style="width:60%"></span><span></span></div>
            <div class="keys-row"><span class="ui-eyebrow">local</span><span class="ui-skel" style="width:50%"></span><span></span></div>
            <div class="keys-row"><span class="ui-eyebrow">server</span><span class="ui-skel" style="width:30%"></span><span></span></div>
          </div>
        </div>
      </section>

      <div class="keys-epgroups" id="ep-catalog">
        ${EP_GROUPS.map(([label, ids]) =>
          `<div class="keys-epgroup"><div class="keys-epgroup-head"><h2>${esc(label)}</h2></div>
             <div class="keys-epgrid">${ids.slice(0, 3).map(() =>
               `<div class="keys-epcard" aria-hidden="true">
                  <span class="ui-skel" style="width:55%"></span>
                  <span class="ui-skel" style="width:85%"></span>
                  <span class="ui-skel" style="width:70%"></span>
                </div>`).join('')}</div>
           </div>`).join('')}
      </div>

      <section class="ui-card" id="ep-gateway">
        <div class="ui-card-head"><h2>${esc(ew('gateway', 'Gateway'))}</h2></div>
        <div class="ui-card-body flush">
          <div class="keys-rows" id="ep-gateway-rows">
            <div class="keys-row"><span class="ui-skel" style="width:40%"></span><span class="ui-skel" style="width:30%"></span><span></span></div>
          </div>
        </div>
      </section>
    </div>`;
  }

  function epCard(e, rootUrl) {
    const title = EP_TITLES[e.id] || String(e.id || '').replace(/-/g, ' ');
    let desc = EP_DESC[e.id] || '';
    const url = rootUrl + (e.path || '');
    const models = e.models == null || !Number.isFinite(Number(e.models))
      ? null : Number(e.models);
    // The catalogue count is not always models: for media/search schemes the
    // server counts connected providers that offer the capability.
    const providerCounted = ['search', 'embeddings', 'images-generations', 'images-edits',
      'images-upscale', 'videos', 'videos-generations', 'music-generations',
      'audio-transcriptions', 'audio-translations', 'audio-speech',
      'speech-to-text', 'text-to-speech', 'ocr'].includes(e.id);
    let meta = '';
    let unservable = false;
    if (e.id === 'search') {
      desc = 'POST a query, or use model search/auto in chat.';
      meta = models == null ? 'Search provider count not reported.'
        : models > 0
          ? fmtInt(models) + (models === 1 ? ' search provider connected' : ' search providers connected')
          : 'No search provider connected yet — connect one on Providers first.';
      unservable = models === 0;
    } else if (e.id === 'count-tokens') {
      meta = models == null
        ? 'Counts tokens for chat models — model count not reported.'
        : 'Counts tokens for the same ' + fmtInt(models) + ' chat model ids — not a separate model pool.';
      unservable = models === 0;
    } else if (models == null) {
      meta = (providerCounted ? 'Provider' : 'Model') + ' count not reported — availability unknown.';
    } else if (models > 0) {
      meta = fmtInt(models) + ' ' + (providerCounted
        ? (models === 1 ? 'connected provider can serve this' : 'connected providers can serve this')
        : cw('models', 'models') + ' routable');
    } else if (['ocr', 'rerank', 'moderations', 'batches', 'files'].includes(e.id)) {
      // Backend reports a hard-coded 0 for these, not a measured
      // count — do not present it as "nothing can serve this".
      meta = 'Serving providers are not counted for this endpoint — availability unknown.';
    } else {
      meta = 'No connected provider can serve this yet — the route exists, requests will fail until one is connected.';
      unservable = true;
    }
    return `<article class="keys-epcard${unservable ? ' is-unservable' : ''}" data-ep="${esc(e.id)}">
      <div class="keys-epcard-head">
        <span class="keys-epcard-title">${esc(title)}</span>
        <button type="button" class="ui-iconbtn" data-copy-url="${esc(url)}"
                title="${esc(cw('copy', 'Copy'))} ${esc(url)}"
                aria-label="${esc(cw('copy', 'Copy'))} ${esc(url)}">${ICON('content_copy')}</button>
      </div>
      <code class="keys-epcard-url">${esc(url)}</code>
      ${desc ? `<div class="keys-epcard-desc">${esc(desc)}</div>` : ''}
      ${meta ? `<div class="keys-epcard-meta">${esc(meta)}</div>` : ''}
    </article>`;
  }

  // HTTP MCP is a real route (POST /mcp, src/server/mcp.rs) that the
  // endpoint catalogue does not list, so the page renders it directly:
  // transport, auth, and the read-only tools, in plain words.
  function mcpGroup(rootUrl) {
    const url = rootUrl + '/mcp';
    const tools = ['list_models', 'list_combos', 'usage_summary', 'health', 'selection_stats', 'quota_learned'];
    return `<div class="keys-epgroup">
      <div class="keys-epgroup-head"><h2>MCP</h2>
        <span class="ui-muted ui-small">1 endpoint</span></div>
      <div class="keys-epgrid">
        <article class="keys-epcard" data-ep="mcp">
          <div class="keys-epcard-head">
            <span class="keys-epcard-title">MCP over HTTP</span>
            <button type="button" class="ui-iconbtn" data-copy-url="${esc(url)}"
                    title="${esc(cw('copy', 'Copy'))} ${esc(url)}"
                    aria-label="${esc(cw('copy', 'Copy'))} ${esc(url)}">${ICON('content_copy')}</button>
          </div>
          <code class="keys-epcard-url">POST ${esc(url)}</code>
          <div class="keys-epcard-desc">Point an MCP client at this URL (streamable HTTP, JSON-RPC). It needs an admin API key or dashboard session as its Bearer token — a normal inference key is not enough. Read-only tools: ${esc(tools.join(', '))}. No tool returns provider keys or secrets. A local stdio transport is also available as <code>omniroute mcp</code>.</div>
          <div class="keys-epcard-meta">${tools.length} read-only tools</div>
        </article>
      </div>
    </div>`;
  }

  async function endpointsAfter() {
    const page = document.getElementById('ep-page');
    if (!page) return;
    const connEl = qs(page, '#ep-conn-rows');
    const catalogEl = qs(page, '#ep-catalog');
    const gatewayEl = qs(page, '#ep-gateway-rows');
    const testEl = qs(page, '#ep-test');

    function connSkeleton() {
      connEl.innerHTML =
        `<div class="keys-row"><span class="ui-eyebrow">public</span><span class="ui-skel" style="width:60%"></span><span></span></div>
         <div class="keys-row"><span class="ui-eyebrow">local</span><span class="ui-skel" style="width:50%"></span><span></span></div>
         <div class="keys-row"><span class="ui-eyebrow">server</span><span class="ui-skel" style="width:30%"></span><span></span></div>`;
    }

    function errorState(err) {
      connEl.innerHTML =
        `<div class="keys-row"><span class="ui-eyebrow">status</span>
           <span class="ui-muted ui-small">${esc(ew('dataUnavailable', 'endpoint data unavailable'))}</span><span></span></div>`;
      catalogEl.innerHTML =
        `<section class="ui-card"><div class="ui-error" role="alert" style="margin:12px">
           ${esc(ew('loadFailed', 'Could not load endpoints'))} — ${esc(errText(err))}.
           <button type="button" class="ui-btn ghost" id="ep-retry" style="margin-left:8px">${esc(aw('retry', 'Retry'))}</button>
         </div></section>`;
      gatewayEl.innerHTML = `<div class="keys-row"><span class="ui-muted ui-small">${esc(ew('dataUnavailable', 'endpoint data unavailable'))}</span></div>`;
      const retry = qs(catalogEl, '#ep-retry');
      if (retry) retry.addEventListener('click', () => render(null, true));
    }

    function connectionRows(v) {
      const pub = (v.active && v.active.public) || '';
      const loc = (v.active && v.active.local) || '';
      const sid = (v.localServer && v.localServer.id) || '';
      const running = !!(v.localServer && v.localServer.running);
      const row = (label, value, copyable) =>
        `<div class="keys-row">
           <span class="ui-eyebrow">${esc(label)}</span>
           <code>${esc(value || '—')}</code>
           ${copyable
            ? `<button type="button" class="ui-iconbtn" data-copy-url="${esc(value)}"
                 title="${esc(cw('copy', 'Copy'))}" aria-label="${esc(cw('copy', 'Copy'))} ${esc(label)}">${ICON('content_copy')}</button>`
            : '<span></span>'}
         </div>`;
      // active.public echoes the Host header: opened via loopback it
      // is a loopback URL, and labelling that "public" invites copying
      // an address no other device can reach.
      const pubLoopback = /^(?:https?:\/\/)?(?:127\.\d+\.\d+\.\d+|localhost|\[::1\]|0\.0\.0\.0)(?::\d+)?(?:\/|$)/i.test(pub);
      connEl.innerHTML =
        row('public', pubLoopback
          ? 'not set \u2014 open the dashboard via its LAN or tunnel address to get a shareable URL'
          : pub, !!pub && !pubLoopback) +
        row('local', loc, !!loc) +
        `<div class="keys-row">
           <span class="ui-eyebrow">server</span>
           <div class="keys-row-v">
             <span class="ui-mono ui-muted">${esc(sid ? sid.slice(0, 8) : '—')}</span>
             <span class="ui-chip ${running ? 'ok' : 'err'}"><i class="ui-dot"></i>${esc(running ? ew('running', 'running') : ew('stopped', 'stopped'))}</span>
           </div>
           <span></span>
         </div>`;
    }

    function catalog(v) {
      const base = ((v.active && v.active.public) || '') || (location.origin + '/v1');
      const rootUrl = base.replace(/\/v1\/?$/, '');
      const list = Array.isArray(v.endpoints) ? v.endpoints : [];
      testEl.href = rootUrl + '/v1/models';
      if (!list.length) {
        catalogEl.innerHTML =
          `<div class="ui-card"><div class="ui-empty">
             ${ICON('link')}
             <div>${esc(ew('emptyCatalog', 'No endpoints.'))}</div>
           </div></div>` + mcpGroup(rootUrl);
        return;
      }
      const byId = {};
      list.forEach((e) => { if (e && e.id && !byId[e.id]) byId[e.id] = e; });
      const known = new Set(EP_GROUPS.flatMap(([, ids]) => ids));
      const groups = EP_GROUPS.map(([label, ids]) => {
        const cards = ids.filter((id) => byId[id]).map((id) => epCard(byId[id], rootUrl));
        if (!cards.length) return '';
        return `<div class="keys-epgroup">
            <div class="keys-epgroup-head">
              <h2>${esc(label)}</h2>
              <span class="ui-muted ui-small">${cards.length} ${cards.length === 1 ? 'endpoint' : 'endpoints'}</span>
            </div>
            <div class="keys-epgrid">${cards.join('')}</div>
          </div>`;
      });
      // Anything the catalogue serves that this page has no group for still
      // renders — dropping it made new endpoints undiscoverable.
      const unknown = Object.keys(byId).filter((id) => !known.has(id)).sort();
      if (unknown.length) {
        groups.push(`<div class="keys-epgroup">
            <div class="keys-epgroup-head">
              <h2>Other</h2>
              <span class="ui-muted ui-small">${unknown.length} ${unknown.length === 1 ? 'endpoint' : 'endpoints'}</span>
            </div>
            <div class="keys-epgrid">${unknown.map((id) => epCard(byId[id], rootUrl)).join('')}</div>
          </div>`);
      }
      groups.push(mcpGroup(rootUrl));
      catalogEl.innerHTML = groups.join('');
    }

    function tunnels(v) {
      const list = Array.isArray(v.tunnels) ? v.tunnels : [];
      if (!list.length) return '';
      const rows = list.map((t) => {
        const state = String(t.state || '');
        const tone = state === 'enabled' ? 'ok' : (state === 'needs-auth' ? 'warn' : '');
        return `<div class="keys-row">
            <span class="ui-eyebrow">tunnel</span>
            <div class="keys-row-v">
              <span>${esc(t.label || t.id || '')}</span>
              <span class="ui-chip ${tone}"><i class="ui-dot"></i>${esc(state)}</span>
              <button type="button" class="ui-btn ghost" disabled title="${esc(t.reason || '')}">${esc(ew('enable', 'Enable'))}</button>
            </div>
            <span></span>
            <div class="keys-row-help">${esc(t.reason || '')}</div>
          </div>`;
      }).join('');
      return `<section class="ui-card">
          <div class="ui-card-head"><h2>${esc(ew('tunnels', 'Tunnels'))}</h2>
            <span class="ui-chip">${list.length}</span></div>
          <div class="ui-card-body flush"><div class="keys-rows">${rows}</div></div>
        </section>`;
    }

    function gateway(v) {
      const prompt = v.customSystemPrompt || '';
      gatewayEl.innerHTML =
        `<div class="keys-row">
           <span class="ui-eyebrow">prompt</span>
           <div class="keys-row-v">
             <span>${esc(ew('customPrompt', 'Custom system prompt'))}</span>
             <button type="button" class="keys-switch" id="ep-prompt-toggle" aria-pressed="${prompt ? 'true' : 'false'}">
               ${ICON(prompt ? 'toggle_on' : 'toggle_off')}<span>${esc(prompt ? ew('on', 'on') : ew('off', 'off'))}</span>
             </button>
           </div>
           <span></span>
           <div class="keys-prompt" id="ep-prompt-box" hidden>
             <textarea class="ui-textarea" id="ep-prompt-text" rows="4" aria-label="${esc(ew('customPrompt', 'Custom system prompt'))}"
                       placeholder="${esc(ew('customPromptPlaceholder', 'You are a concise assistant…'))}">${esc(prompt)}</textarea>
             <div class="keys-row-v">
               <button type="button" class="ui-btn" id="ep-prompt-save">${esc(cw('save', 'Save'))}</button>
               <span class="ui-muted ui-small" id="ep-prompt-msg"></span>
             </div>
           </div>
         </div>`;

      const toggle = qs(gatewayEl, '#ep-prompt-toggle');
      const box = qs(gatewayEl, '#ep-prompt-box');
      const text = qs(gatewayEl, '#ep-prompt-text');
      const msg = qs(gatewayEl, '#ep-prompt-msg');
      const save = async (value) => {
        msg.textContent = '';
        try {
          await api('/v1/settings/custom-system-prompt', {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ prompt: value }),
          });
          toast(value ? ew('promptSaved', 'system prompt saved') : ew('promptCleared', 'system prompt cleared'));
          v.customSystemPrompt = value;
          if (!value) text.value = '';
          toggle.setAttribute('aria-pressed', value ? 'true' : 'false');
          toggle.innerHTML = ICON(value ? 'toggle_on' : 'toggle_off') + `<span>${esc(value ? ew('on', 'on') : ew('off', 'off'))}</span>`;
          box.hidden = !value;
        } catch (e) {
          msg.textContent = errText(e);
        }
      };
      const confirmClear = async () => {
        if (!v.customSystemPrompt) return true;
        return window.uiConfirmDialog
          ? window.uiConfirmDialog('Clear custom system prompt?',
              'Turning this off deletes the saved prompt. This cannot be undone.', 'Delete prompt')
          : true;
      };
      toggle.addEventListener('click', async () => {
        const on = toggle.getAttribute('aria-pressed') === 'true';
        if (on) { if (await confirmClear()) save(''); return; }
        box.hidden = false;
        try { text.focus(); } catch (e) {}
      });
      qs(gatewayEl, '#ep-prompt-save').addEventListener('click', async () => {
        const value = (text.value || '').trim();
        if (!value) { if (await confirmClear()) save(''); return; }
        save(value);
      });
    }

    async function render(v, retry) {
      if (!v) {
        connSkeleton();
        try {
          v = await api('/v1/endpoints');
        } catch (e) {
          errorState(e);
          return;
        }
      }
      connectionRows(v);
      catalog(v);
      gateway(v);
      const host = qs(page, '#ep-gateway');
      const tun = tunnels(v);
      if (host) {
        // Tunnels are their own card between the catalog and gateway options.
        let card = document.getElementById('ep-tunnels');
        if (!card && tun) {
          card = document.createElement('div');
          card.id = 'ep-tunnels';
          host.parentNode.insertBefore(card, host);
        }
        if (card) card.innerHTML = tun;
      }
    }

    page.addEventListener('click', (e) => {
      const btn = e.target.closest('[data-copy-url]');
      if (!btn) return;
      copyText(btn.dataset.copyUrl, cw('copied', 'copied'));
    });

    await render(null);
  }

  PAGES.endpoints = {
    title: 'Endpoints',
    body: endpointsBody,
    after: endpointsAfter,
  };
})();
