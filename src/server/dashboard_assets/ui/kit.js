// ui/kit.js — the component layer every Preact page builds on.
//
// Preact 11 + htm, ~7.2 KB gzipped for the whole runtime, resolved through the
// import map in index.html. No build step: these are plain ES modules served
// from the binary like any other asset.
//
// Conventions (catchup/UI-PLAN.md is the authority):
//   - Sub-components go in as <${Card} .../> inside html``.
//   - Every class name starts with `ui-` so it cannot collide with the legacy
//     stylesheet the un-migrated pages still use.
//   - Components take data and callbacks only; they never fetch.

import { html } from 'htm/preact';
import { useState, useEffect, useRef } from 'preact/hooks';

export { html, useState, useEffect, useRef };

const cls = (...p) => p.filter(Boolean).join(' ');

/** Icon ligature: <${Icon} name="dns" /> */
export const Icon = ({ name, size }) => html`
  <span class="material-symbols-outlined" style=${size ? `font-size:${size}px` : null}>${name}</span>`;

/* ── page header ─────────────────────────────────────────────────────────── */

export const PageHeader = ({ crumbs = [], title, sub, actions }) => html`
  <div class="ui-phead">
    <div class="ui-phead-main">
      ${crumbs.length
        ? html`<div class="ui-crumbs">${crumbs.map((c, i) => html`
            ${i ? html`<span class="sep">/</span>` : null}
            ${c.href ? html`<a href=${c.href}>${c.label}</a>` : html`<span>${c.label}</span>`}`)}
          </div>`
        : null}
      <h1>${title}</h1>
      ${sub ? html`<div class="ui-phead-sub">${sub}</div>` : null}
    </div>
    ${actions ? html`<div class="ui-phead-actions">${actions}</div>` : null}
  </div>`;

/* ── surfaces ────────────────────────────────────────────────────────────── */

export const Card = ({ title, chip, actions, flush, children, footer }) => html`
  <section class="ui-card">
    ${title || actions
      ? html`<header class="ui-card-head">
          ${title ? html`<h2>${title}</h2>` : null}
          ${chip}
          ${actions ? html`<div class="ui-actions">${actions}</div>` : null}
        </header>`
      : null}
    <div class=${cls('ui-card-body', flush && 'flush')}>${children}</div>
    ${footer ? html`<footer class="ui-card-foot">${footer}</footer>` : null}
  </section>`;

/* ── toolbar: exactly one row ────────────────────────────────────────────── */

export const Toolbar = ({ children }) => html`<div class="ui-toolbar">${children}</div>`;
export const Spacer = () => html`<span class="ui-spacer" />`;

export const Search = ({ value, onInput, placeholder = 'Search…' }) => html`
  <label class="ui-search">
    <${Icon} name="search" />
    <input type="search" value=${value} placeholder=${placeholder}
      onInput=${(e) => onInput(e.currentTarget.value)} />
  </label>`;

export const Segmented = ({ value, options, onChange }) => html`
  <div class="ui-seg" role="group">
    ${options.map((o) => html`
      <button type="button" aria-pressed=${o.value === value ? 'true' : 'false'}
        onClick=${() => onChange(o.value)}>${o.label}${o.count != null ? ` ${o.count}` : ''}</button>`)}
  </div>`;

/** Extra filters live here, never as a wall of pills. */
export const FiltersButton = ({ count = 0, onClick }) => html`
  <button type="button" class="ui-btn ghost" onClick=${onClick}>
    <${Icon} name="filter_alt" />Filters${count ? ` (${count})` : ''}
  </button>`;

export const Popover = ({ open, onClose, children }) => {
  const ref = useRef(null);
  useEffect(() => {
    if (!open) return;
    const onDoc = (e) => { if (ref.current && !ref.current.contains(e.target)) onClose(); };
    const onKey = (e) => { if (e.key === 'Escape') onClose(); };
    document.addEventListener('mousedown', onDoc);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('mousedown', onDoc);
      document.removeEventListener('keydown', onKey);
    };
  }, [open]);
  if (!open) return null;
  return html`<div ref=${ref} class="ui-popover" role="dialog">${children}</div>`;
};

export const Button = ({ variant, icon, onClick, children, disabled }) => html`
  <button type="button" class=${cls('ui-btn', variant)} disabled=${disabled} onClick=${onClick}>
    ${icon ? html`<${Icon} name=${icon} />` : null}${children}
  </button>`;

export const IconButton = ({ icon, title, onClick, pressed }) => html`
  <button type="button" class="ui-iconbtn" title=${title} aria-label=${title}
    aria-pressed=${pressed == null ? null : String(pressed)} onClick=${onClick}>
    <${Icon} name=${icon} />
  </button>`;

/* ── chips ───────────────────────────────────────────────────────────────── */

const toneOf = (status) => {
  const s = String(status || '').toLowerCase();
  if (['ok', 'connected', 'active', 'healthy', 'ready', 'success'].includes(s)) return 'ok';
  if (['warn', 'cooldown', 'degraded', 'limited', 'pending'].includes(s)) return 'warn';
  if (['err', 'error', 'failed', 'banned', 'disabled', 'exhausted'].includes(s)) return 'err';
  return '';
};

export const Chip = ({ status, tone, children }) => html`
  <span class=${cls('ui-chip', tone || toneOf(status))}>
    ${children || status}
  </span>`;

/* ── table ───────────────────────────────────────────────────────────────── */

/**
 * <${DataTable} cols=${[{key,label,align,width}]} rows=${rows}
 *    rowKey=${r => r.id} empty=${html`…`} render=${(row, col) => vnode} />
 */
export const DataTable = ({ cols, rows, rowKey, render, empty, loading, error, onRetry }) => {
  if (loading) return html`<${Skeleton} rows=${4} />`;
  if (error) return html`<${ErrorBox} message=${error} onRetry=${onRetry} />`;
  if (!rows || !rows.length) return empty || html`<${Empty} text="Nothing here yet." />`;
  return html`
    <table class="ui-tbl">
      <thead><tr>
        ${cols.map((c) => html`<th class=${c.align === 'right' ? 'num' : null}
          style=${c.width ? `width:${c.width}` : null}>${c.label}</th>`)}
      </tr></thead>
      <tbody>
        ${rows.map((row, i) => html`
          <tr key=${rowKey ? rowKey(row) : i}>
            ${cols.map((c) => html`<td class=${c.align === 'right' ? 'num' : null}>
              ${render ? render(row, c) : row[c.key]}
            </td>`)}
          </tr>`)}
      </tbody>
    </table>`;
};

/* ── states ──────────────────────────────────────────────────────────────── */

export const Empty = ({ icon = 'inbox', text, action }) => html`
  <div class="ui-empty">
    <${Icon} name=${icon} />
    <div>${text}</div>
    ${action || null}
  </div>`;

export const ErrorBox = ({ message, onRetry }) => html`
  <div class="ui-error" role="alert">
    ${message}${onRetry ? html` <button class="ui-btn ghost" onClick=${onRetry}>Retry</button>` : null}
  </div>`;

export const Skeleton = ({ rows = 3 }) => html`
  <div class="ui-card-body" aria-busy="true">
    ${Array.from({ length: rows }, (_, i) => html`
      <div class="ui-skel" style=${`width:${90 - i * 12}%;margin:${i ? '10px 0 0' : '0'}`} />`)}
  </div>`;

/* ── form field ──────────────────────────────────────────────────────────── */

export const Field = ({ label, help, children }) => html`
  <div class="ui-field">
    ${label ? html`<label>${label}</label>` : null}
    ${children}
    ${help ? html`<div class="ui-help">${help}</div>` : null}
  </div>`;

/* ── drawer ──────────────────────────────────────────────────────────────── */

export const Drawer = ({ open, title, onClose, children, footer }) => {
  useEffect(() => {
    if (!open) return;
    const onKey = (e) => { if (e.key === 'Escape') onClose(); };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [open, onClose]);
  if (!open) return null;
  return html`
    <div class="ui-scrim" onClick=${(e) => { if (e.target === e.currentTarget) onClose(); }}>
      <aside class="ui-drawer" role="dialog" aria-modal="true" aria-label=${title}>
        <header class="ui-drawer-head">
          <h2>${title}</h2>
          <span class="ui-spacer" />
          <${IconButton} icon="close" title="Close" onClick=${onClose} />
        </header>
        <div class="ui-drawer-body">${children}</div>
        ${footer ? html`<footer class="ui-drawer-foot">${footer}</footer>` : null}
      </aside>
    </div>`;
};

/* ── data helper ─────────────────────────────────────────────────────────── */

/**
 * useApi('/v1/stats') -> {data, error, loading, reload}
 * Reads the session token the classic app() stores, so a page fetches exactly
 * like the legacy renderers do.
 */
export function useApi(path, deps = []) {
  const [state, setState] = useState({ data: null, error: null, loading: true });
  const [nonce, setNonce] = useState(0);
  useEffect(() => {
    let alive = true;
    setState((s) => ({ ...s, loading: true, error: null }));
    const token = localStorage.getItem('omniroute_session');
    const headers = token ? { authorization: 'Bearer ' + token } : {};
    fetch(path, { headers })
      .then((r) => {
        if (!r.ok) throw new Error(`${r.status} ${r.statusText}`);
        return r.json();
      })
      .then((data) => { if (alive) setState({ data, error: null, loading: false }); })
      .catch((e) => { if (alive) setState({ data: null, error: e.message || String(e), loading: false }); });
    return () => { alive = false; };
  }, [path, nonce, ...deps]);
  return { ...state, reload: () => setNonce((n) => n + 1) };
}

/* ── numbers ─────────────────────────────────────────────────────────────── */

export const compact = (n) => {
  const v = Number(n);
  if (!Number.isFinite(v)) return '—';
  if (v >= 1e9) return (v / 1e9).toFixed(1).replace(/\.0$/, '') + 'B';
  if (v >= 1e6) return (v / 1e6).toFixed(1).replace(/\.0$/, '') + 'M';
  if (v >= 1e3) return (v / 1e3).toFixed(1).replace(/\.0$/, '') + 'k';
  return String(v);
};
