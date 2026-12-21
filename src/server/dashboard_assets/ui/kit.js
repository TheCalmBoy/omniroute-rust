// ui/kit.js — the one component model for interactive dashboard pages.
//
// Preact 11 + htm, ~7.1 KB gzipped for the whole runtime, resolved through
// the import map in index.html. No build step, no bundler: plain ES modules
// embedded in the binary like any other asset. (Decision 2026-12-17: this
// replaces the blanket no-framework rule; the no-build-step rule stays.)
//
// Conventions:
//   - Sub-components go in as <${Card} .../> inside html``.
//   - Styling is the shared design system in ui/ui.css (`ui-` classes);
//     components here are the Preact twins of the classic `window.ui`
//     string helpers in ui/boot.js — same names/specs, one dialect.
//   - Components take data and callbacks only; they never fetch.
//   - Dialogs/toasts stay imperative via window.uiPrimitives (one
//     focus-trap behaviour for both dialects); Drawer below is for
//     page-owned panels that need declarative state.

import { html } from 'htm/preact';
import { useState, useEffect, useRef } from 'preact/hooks';

export { html, useState, useEffect, useRef };

const cls = (...p) => p.filter(Boolean).join(' ');
// Same filter as boot.js focusables(): disabled/hidden controls must not
// become the trap's first/last stop, or Tab escapes the dialog.
const kitFocusables = (root) => root
  ? [...root.querySelectorAll(
      'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])')]
      .filter((el) => !el.hidden && el.offsetParent !== null)
  : [];
const num = (n) => (Number.isFinite(Number(n)) ? Number(n) : null);

/** Icon ligature: <${Icon} name="dns" /> (decorative; label the control). */
export const Icon = ({ name, size }) => html`
  <span class="material-symbols-outlined" aria-hidden="true"
    style=${size ? `font-size:${size}px` : null}>${name}</span>`;

/* ── numbers ─────────────────────────────────────────────────────────────── */

// Compact for scanning, exact on demand (title) — never a rounded number
// with no way to see the real one. Mirrors window.ui.fmt* in boot.js.
export const fmtCompact = (n) => {
  const v = num(n);
  if (v == null) return '—';
  const abs = Math.abs(v);
  if (abs >= 1e9) return (v / 1e9).toFixed(abs >= 1e10 ? 1 : 2).replace(/\.?0+$/, '') + 'B';
  if (abs >= 1e6) return (v / 1e6).toFixed(abs >= 1e7 ? 1 : 2).replace(/\.?0+$/, '') + 'M';
  if (abs >= 1e3) return (v / 1e3).toFixed(abs >= 1e4 ? 1 : 2).replace(/\.?0+$/, '') + 'k';
  return String(Math.round(v));
};
export const fmtExact = (n) => {
  const v = num(n);
  return v == null ? '—' : v.toLocaleString('en-US');
};
export const fmtPct = (x, digits = 1) => {
  const v = num(x);
  return v == null ? '—' : v.toFixed(digits) + '%';
};
/** Back-compat alias (home.js originally imported `compact`). */
export const compact = fmtCompact;

/* ── page header ─────────────────────────────────────────────────────────── */

export const PageHeader = ({ crumbs = [], title, sub, actions }) => html`
  <div class="ui-phead">
    <div class="ui-phead-main">
      ${crumbs.length
        ? html`<nav class="ui-crumbs" aria-label="Breadcrumb">${crumbs.map((c, i) => html`
            ${i ? html`<span class="sep" aria-hidden="true">/</span>` : null}
            ${c.href ? html`<a href=${c.href}>${c.label}</a>` : html`<span>${c.label}</span>`}`)}
          </nav>`
        : null}
      <h2>${title}</h2>
      ${sub ? html`<div class="ui-phead-sub">${sub}</div>` : null}
    </div>
    ${actions ? html`<div class="ui-phead-actions">${actions}</div>` : null}
  </div>`;
export const PageHead = PageHeader;

/* ── surfaces ────────────────────────────────────────────────────────────── */

export const Card = ({ title, sub, chip, actions, flush, children, footer, labelledBy }) => html`
  <section class="ui-card" aria-labelledby=${labelledBy || null}>
    ${title || actions
      ? html`<header class="ui-card-head">
          <div>
            ${title ? html`<h2 id=${labelledBy || null}>${title}</h2>` : null}
            ${sub ? html`<div class="ui-card-sub">${sub}</div>` : null}
          </div>
          ${chip}
          ${actions ? html`<div class="ui-actions">${actions}</div>` : null}
        </header>`
      : null}
    <div class=${cls('ui-card-body', flush && 'flush')}>${children}</div>
    ${footer ? html`<footer class="ui-card-foot">${footer}</footer>` : null}
  </section>`;

/* ── toolbar: exactly one row ────────────────────────────────────────────── */

export const Toolbar = ({ label, standalone, wrap, children }) => html`
  <div class=${cls('ui-toolbar', standalone && 'standalone', wrap && 'wrap')}
    role="toolbar" aria-label=${label || null}>${children}</div>`;
export const Spacer = () => html`<span class="ui-spacer" />`;

export const Search = ({ id, label = 'Search', value, onInput, placeholder = 'Search…' }) => html`
  <div class="ui-search">
    <${Icon} name="search" />
    <input id=${id || null} type="search" value=${value} placeholder=${placeholder}
      aria-label=${label} autocomplete="off"
      onInput=${(e) => onInput(e.currentTarget.value)} />
  </div>`;

export const Segmented = ({ label, value, options, onChange }) => html`
  <div class="ui-seg" role="group" aria-label=${label || null}>
    ${options.map((o) => html`
      <button type="button" key=${o.value} disabled=${o.disabled || null}
        aria-pressed=${o.value === value ? 'true' : 'false'}
        onClick=${() => onChange(o.value)}>${o.label}${o.count != null ? ` ${o.count}` : ''}</button>`)}
  </div>`;

/** Extra filters live here, never as a wall of pills. */
export const FiltersButton = ({ count = 0, onClick }) => html`
  <button type="button" class="ui-btn ghost" onClick=${onClick}>
    <${Icon} name="filter_alt" />Filters${count ? ` (${count})` : ''}
  </button>`;

export const Popover = ({ open, onClose, label, children }) => {
  const ref = useRef(null);
  useEffect(() => {
    if (!open) return;
    const prevFocus = document.activeElement;
    const overlay = window.uiOverlay && ref.current
      ? window.uiOverlay.push(ref.current, 'popover') : null;
    const onDoc = (e) => { if (ref.current && !ref.current.contains(e.target)) onClose(); };
    const onKey = (e) => {
      if (overlay && !overlay.isTop()) return; // a modal above owns keys
      if (e.key === 'Escape') { e.stopPropagation(); onClose(); return; }
      if (e.key !== 'Tab' || !ref.current) return;
      const items = kitFocusables(ref.current);
      if (!items.length) return;
      const first = items[0], last = items[items.length - 1];
      if (e.shiftKey && (document.activeElement === first || !ref.current.contains(document.activeElement))) {
        e.preventDefault(); last.focus();
      } else if (!e.shiftKey && (document.activeElement === last || !ref.current.contains(document.activeElement))) {
        e.preventDefault(); first.focus();
      }
    };
    document.addEventListener('mousedown', onDoc);
    document.addEventListener('keydown', onKey, true);
    const first = kitFocusables(ref.current)[0];
    if (first) first.focus();
    return () => {
      if (overlay) overlay.release();
      document.removeEventListener('mousedown', onDoc);
      document.removeEventListener('keydown', onKey, true);
      if (prevFocus && prevFocus.isConnected && prevFocus.focus) prevFocus.focus();
    };
  }, [open]);
  if (!open) return null;
  return html`<div ref=${ref} class="ui-popover" role="dialog" aria-label=${label || null}>${children}</div>`;
};

export const Button = ({ variant, kind, sm, icon, onClick, children, disabled, title, ariaLabel }) => html`
  <button type="button" class=${cls('ui-btn', variant || kind, sm && 'sm')}
    disabled=${disabled || null} title=${title || null} aria-label=${ariaLabel || null}
    onClick=${onClick}>
    ${icon ? html`<${Icon} name=${icon} />` : null}${children}
  </button>`;

export const IconButton = ({ icon, title, onClick, pressed, disabled }) => html`
  <button type="button" class="ui-iconbtn" title=${title} aria-label=${title} disabled=${!!disabled}
    aria-pressed=${pressed == null ? null : String(pressed)} onClick=${onClick}>
    <${Icon} name=${icon} />
  </button>`;

/* ── badges ──────────────────────────────────────────────────────────────── */

const toneOf = (status) => {
  const s = String(status || '').toLowerCase();
  if (['ok', 'connected', 'active', 'healthy', 'ready', 'success'].includes(s)) return 'ok';
  if (['warn', 'warning', 'cooldown', 'degraded', 'limited', 'pending', 'critical'].includes(s)) {
    return s === 'critical' ? 'err' : 'warn';
  }
  if (['err', 'error', 'failed', 'banned', 'disabled', 'exhausted'].includes(s)) return 'err';
  return '';
};

/** Canonical badge (ui-badge); Chip is the legacy alias, same rendering. */
export const Badge = ({ status, tone, dot, title, children }) => html`
  <span class=${cls('ui-badge', tone || toneOf(status))} title=${title || null}>
    ${dot ? html`<span class="ui-dot" aria-hidden="true" />` : null}${children || status}
  </span>`;
export const Chip = Badge;

/* ── KPI / compact stats / share bar ─────────────────────────────────────── */

export const Kpi = ({ icon, label, value, sub, delta, deltaTone, tone, title, spark }) => html`
  <div class="ui-kpi">
    <div class="ui-kpi-label">${icon ? html`<${Icon} name=${icon} />` : null}${label}</div>
    <div class=${cls('ui-kpi-value', ['err', 'warn'].includes(tone) && tone)} title=${title || null}>
      ${value == null ? '—' : value}
    </div>
    ${sub ? html`<div class="ui-kpi-sub">${sub}</div>` : null}
    ${delta ? html`<div class=${cls('ui-kpi-delta', ['up', 'down'].includes(deltaTone) ? deltaTone : 'flat')}>${delta}</div>` : null}
    ${spark ? html`<div class="ui-kpi-spark">${Array.isArray(spark) ? html`<${Sparkline} values=${spark} label=${label + ' trend'} />` : spark}</div>` : null}
  </div>`;

export const CompactStat = ({ icon, label, value, title }) => html`
  <div class="ui-stat-item">
    ${icon ? html`<${Icon} name=${icon} />` : null}
    <span class="ui-stat-label">${label}</span>
    <span class="ui-stat-value" title=${title || null}>${value == null ? '—' : value}</span>
  </div>`;

export const CompactStatSection = ({ title, children }) => html`
  <div class="ui-stat-section">
    ${title ? html`<h3>${title}</h3>` : null}
    ${children}
  </div>`;

export const ShareBar = ({ label, value, pct, tone, inline }) => {
  const p = Math.max(0, Math.min(100, num(pct) || 0));
  return html`
    <div class=${cls('ui-share', inline && 'inline')}>
      ${inline ? null : html`
        <div class="ui-share-head">
          <span class="ui-share-label" title=${label || null}>${label}</span>
          ${value != null ? html`<span class="ui-share-value">${value}</span>` : null}
        </div>`}
      <div class="ui-share-track" role="img"
        aria-label=${`${label || 'share'} ${p.toFixed(1)}%`}>
        <div class=${cls('ui-share-fill', ['warn', 'err', 'muted'].includes(tone) && tone)}
          style=${`width:${p.toFixed(1)}%`} />
      </div>
    </div>`;
};

/* ── charts (inline SVG, no library) ─────────────────────────────────────── */

/** Tiny trend line for KPI cards. Decorative: the KPI value carries the data. */
export const Sparkline = ({ values = [], label }) => {
  const vals = values.map(num).filter((v) => v != null);
  if (vals.length < 2) return null;
  const max = Math.max(...vals), min = Math.min(...vals), span = max - min || 1;
  const pts = vals.map((v, i) =>
    `${(i / (vals.length - 1)) * 100},${22 - ((v - min) / span) * 20}`).join(' ');
  return html`
    <svg viewBox="0 0 100 24" preserveAspectRatio="none" role="img"
      aria-label=${label || `trend ${fmtCompact(vals[0])} to ${fmtCompact(vals[vals.length - 1])}`}>
      <polyline points=${pts} fill="none" stroke="var(--color-primary)"
        stroke-width="1.5" vector-effect="non-scaling-stroke" />
    </svg>`;
};

/**
 * Hourly/daily bars. `bars`: [{label, value, errValue?}] — errValue renders
 * as an error-coloured segment at the base. Text summary via aria-label;
 * callers add a data table when the numbers matter.
 */
export const BarChart = ({ bars = [], label, height = 96 }) => {
  const max = Math.max(1, ...bars.map((b) => num(b.value) || 0));
  const w = Math.max(bars.length, 1) * 10;
  return html`
    <svg viewBox=${`0 0 ${w} 100`} preserveAspectRatio="none" role="img"
      aria-label=${label || 'bar chart'} style=${`width:100%;height:${height}px;display:block`}>
      ${bars.map((b, i) => {
        const v = num(b.value) || 0, e = Math.min(v, num(b.errValue) || 0);
        const h = (v / max) * 96, eh = (e / max) * 96;
        return html`
          <g key=${i}>
            <title>${b.label}: ${fmtExact(v)}${e ? ` (${fmtExact(e)} errors)` : ''}</title>
            <rect x=${i * 10 + 1} y=${98 - h} width="8" height=${Math.max(h, v ? 1.5 : 0)}
              fill="var(--color-primary)" opacity="0.85" />
            ${eh ? html`<rect x=${i * 10 + 1} y=${98 - eh} width="8" height=${Math.max(eh, 1.5)}
              fill="var(--ui-err)" />` : null}
          </g>`;
      })}
    </svg>`;
};

/* ── windowing (DataList pager) ──────────────────────────────────────────── */

/**
 * usePaged(rows, size, resetKey) -> {pageRows, page, pages, setPage, from, to}
 * Client-side windowing over the full filtered payload: only one page of
 * rows reaches the DOM, so a 500-row log sample or 320 accounts cost the
 * same as 50. Page resets when resetKey changes (search/filter/sort) and
 * clamps when rows shrink (live tail, deletions). Server-side pagination
 * is future backend work; this keeps the DOM bounded until then.
 */
export function usePaged(rows, size = 50, resetKey = '') {
  const [page, setPage] = useState(0);
  useEffect(() => { setPage(0); }, [resetKey]);
  const total = rows ? rows.length : 0;
  const pages = Math.max(1, Math.ceil(total / size));
  const cur = Math.min(page, pages - 1);
  return {
    pageRows: rows ? rows.slice(cur * size, cur * size + size) : [],
    page: cur, pages, setPage,
    from: total ? cur * size + 1 : 0,
    to: Math.min(total, cur * size + size),
    total,
  };
}

export const Pager = ({ paged, label = 'Pages' }) => {
  if (!paged || paged.pages <= 1) return null;
  const { page, pages, setPage, from, to, total } = paged;
  return html`
    <nav class="ui-pager" aria-label=${label}>
      <span class="ui-pager-range" aria-live="polite">${fmtExact(from)}–${fmtExact(to)} of ${fmtExact(total)}</span>
      <${Button} variant="ghost" sm disabled=${page <= 0}
        onClick=${() => setPage(page - 1)}>Previous</${Button}>
      <span>Page ${page + 1} of ${pages}</span>
      <${Button} variant="ghost" sm disabled=${page >= pages - 1}
        onClick=${() => setPage(page + 1)}>Next</${Button}>
    </nav>`;
};

/* ── table ───────────────────────────────────────────────────────────────── */

export const TableWrap = ({ label = 'Table, scrollable', flush, stickyFirst, children }) => html`
  <div class=${cls('ui-table-wrap', flush && 'flush', stickyFirst && 'sticky-first')}
    tabindex="0" role="region" aria-label=${label}>${children}</div>`;

/**
 * <${DataTable} cols=${[{key,label,align,width,sortable}]} rows=${rows}
 *    rowKey=${r => r.id} sort=${{key,dir}} onSort=${key => …}
 *    empty=${html`…`} render=${(row, col) => vnode} />
 * Sort state is owned by the caller; headers expose aria-sort.
 */
export const DataTable = ({
  cols, rows, rowKey, render, empty, loading, error, onRetry,
  sort, onSort, caption, dense, wrapLabel,
}) => {
  if (loading && !(rows && rows.length)) return html`<${Skeleton} rows=${4} />`;
  if (error && !(rows && rows.length)) return html`<${ErrorBox} message=${error} onRetry=${onRetry} />`;
  if (!rows || !rows.length) return empty || html`<${Empty} text="Nothing here yet." />`;
  const table = html`
    <table class=${cls('ui-tbl', dense && 'dense')}>
      ${caption ? html`<caption class="sr-only">${caption}</caption>` : null}
      <thead><tr>
        ${cols.map((c) => {
          const active = sort && sort.key === c.key;
          const head = c.sortable && onSort
            ? html`<button type="button" class="ui-th-sort" onClick=${() => onSort(c.key)}>
                ${c.label}${active ? (sort.dir === 'asc' ? ' ↑' : ' ↓') : ''}
              </button>`
            : c.label;
          return html`<th key=${c.key} scope="col"
            class=${c.align === 'right' ? 'num' : null}
            style=${c.width ? `width:${c.width}` : null}
            aria-sort=${c.sortable ? (active ? (sort.dir === 'asc' ? 'ascending' : 'descending') : 'none') : null}>
            ${head}
          </th>`;
        })}
      </tr></thead>
      <tbody>
        ${rows.map((row, i) => html`
          <tr key=${rowKey ? rowKey(row) : i}>
            ${cols.map((c) => html`<td key=${c.key} class=${c.align === 'right' ? 'num' : null}>
              ${render ? render(row, c) : row[c.key]}
            </td>`)}
          </tr>`)}
      </tbody>
    </table>`;
  return wrapLabel === false ? table : html`<${TableWrap} label=${wrapLabel || caption || 'Table, scrollable'} flush>${table}</${TableWrap}>`;
};

/* ── states ──────────────────────────────────────────────────────────────── */

export const Empty = ({ icon = 'inbox', text, title, action }) => html`
  <div class="ui-empty">
    <${Icon} name=${icon} />
    ${title ? html`<div class="ui-empty-title">${title}</div>` : null}
    <div>${text}</div>
    ${action || null}
  </div>`;
export const EmptyState = Empty;

export const ErrorBox = ({ message, onRetry }) => html`
  <div class="ui-error" role="alert">
    <span>${message}</span>
    ${onRetry ? html`<button type="button" class="ui-btn ghost" onClick=${onRetry}>Retry</button>` : null}
  </div>`;
export const ErrorState = ErrorBox;

export const Skeleton = ({ rows = 3, label = 'Loading' }) => html`
  <div class="ui-loading-rows" aria-busy="true" aria-label=${label}>
    ${Array.from({ length: rows }, (_, i) => html`
      <div key=${i} class="ui-skel" style=${`width:${90 - i * 12}%`} />`)}
  </div>`;
export const LoadingState = Skeleton;

/* ── form fields ─────────────────────────────────────────────────────────── */

export const Field = ({ id, label, help, error, children }) => {
  // Wire help/error ids onto the control so they are announced.
  try {
    const describedBy = [help && id ? id + '-help' : null,
      error && id ? id + '-error' : null].filter(Boolean).join(' ');
    const child = Array.isArray(children) ? children[0] : children;
    if (describedBy && child && child.props && !child.props['aria-describedby']) {
      child.props['aria-describedby'] = describedBy;
    }
  } catch (e) { /* help still renders visually */ }
  return html`
  <div class="ui-field">
    ${label ? html`<label for=${id || null}>${label}</label>` : null}
    ${children}
    ${help ? html`<span class="ui-help" id=${id ? id + '-help' : null}>${help}</span>` : null}
    ${error ? html`<span class="ui-field-error" role="alert" id=${id ? id + '-error' : null}>${error}</span>` : null}
  </div>`;
};

export const SwitchField = ({ id, label, help, checked, disabled, onChange }) => html`
  <div>
    <label class="ui-switch">
      <input id=${id || null} type="checkbox" checked=${!!checked} disabled=${disabled || null}
        onChange=${(e) => onChange && onChange(e.currentTarget.checked)} />
      <span>${label}</span>
    </label>
    ${help ? html`<span class="ui-help">${help}</span>` : null}
  </div>`;

/* ── drawer (page-owned; imperative dialogs use uiPrimitives) ────────────── */

export const Drawer = ({ open, title, onClose, children, footer }) => {
  const ref = useRef(null);
  const closeRef = useRef(onClose); closeRef.current = onClose;
  useEffect(() => {
    if (!open) return;
    const prevFocus = document.activeElement;
    const overlay = window.uiOverlay && ref.current
      ? window.uiOverlay.push(ref.current.parentElement, 'drawer') : null;
    const onKey = (e) => {
      if (overlay && !overlay.isTop()) return; // stacked confirm owns keys
      if (e.key === 'Escape') { e.stopPropagation(); closeRef.current(); return; }
      if (e.key !== 'Tab' || !ref.current) return;
      const items = kitFocusables(ref.current);
      if (!items.length) { e.preventDefault(); return; }
      const first = items[0], last = items[items.length - 1];
      if (e.shiftKey && (document.activeElement === first || !ref.current.contains(document.activeElement))) {
        e.preventDefault(); last.focus();
      } else if (!e.shiftKey && (document.activeElement === last || !ref.current.contains(document.activeElement))) {
        e.preventDefault(); first.focus();
      }
    };
    document.addEventListener('keydown', onKey, true);
    // Land on the first field, not the header Close button.
    const items = kitFocusables(ref.current);
    const first = items.find((el) => el.hasAttribute('autofocus'))
      || items.find((el) => /^(INPUT|SELECT|TEXTAREA)$/.test(el.tagName))
      || items.find((el) => el.getAttribute('aria-label') !== 'Close')
      || items[0];
    if (first) first.focus();
    return () => {
      if (overlay) overlay.release();
      if (window.uiCloseSelects) window.uiCloseSelects();
      document.removeEventListener('keydown', onKey, true);
      if (prevFocus && prevFocus.isConnected && prevFocus.focus) prevFocus.focus();
    };
  }, [open]);
  if (!open) return null;
  return html`
    <div class="ui-scrim" onClick=${(e) => { if (e.target === e.currentTarget) onClose(); }}>
      <aside ref=${ref} class="ui-drawer" role="dialog" aria-modal="true" aria-label=${title}>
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
 * Reads the session token the classic app stores, so a page fetches exactly
 * like the legacy renderers do. Optional endpoints: pass {optional:true}
 * via useApiOptional so a 404/500 degrades to data=null without an error
 * state — for bands that enrich a page rather than define it.
 */
export function useApi(path, deps = []) {
  const [state, setState] = useState({ data: null, error: null, loading: true });
  const [nonce, setNonce] = useState(0);
  useEffect(() => {
    let alive = true;
    setState((s) => ({ ...s, loading: true, error: null }));
    const headers = {};
    // Shared GET cache with app.js api(): in-flight dedupe + 10s TTL.
    // reload() (nonce > 0) bypasses the read so Refresh really refreshes.
    const cache = (window.__apiCache = window.__apiCache || new Map());
    // Bound the shared cache: expired entries and overflow (oldest first)
    // are evicted here; app.js writes into the same Map (its side is
    // partition A's to cap, this keeps the total bounded meanwhile).
    const now = Date.now();
    for (const [k, v] of cache) if (now - v.at >= 10000) cache.delete(k);
    while (cache.size >= 64) cache.delete(cache.keys().next().value);
    const hit = cache.get(path);
    const fresh = nonce === 0 && hit && Date.now() - hit.at < 10000;
    const promise = fresh
      ? hit.promise
      : (async () => {
          const ctl = new AbortController();
          const timer = setTimeout(() => ctl.abort(), 20000);
          try {
            const r = await fetch(path, { headers, signal: ctl.signal });
            if (r.status === 401 && typeof window.showLogin === 'function') {
              window.showLogin(true);
            }
            // Same error contract as app.js api(): keep the server's
            // reason (errorDetailFrom), treat a 200 error envelope as a
            // failure, and let the deadline cover the body read. A bare
            // "400 Bad Request" discarded exactly what the operator
            // needs; r.json() on a plain-text body threw SyntaxError.
            const text = await r.text();
            let j = null;
            try { j = text ? JSON.parse(text) : null; } catch { /* plain-text body */ }
            const envelope = typeof window.errorEnvelope === 'function' && window.errorEnvelope(j);
            if (!r.ok || envelope) {
              throw new Error(j && typeof window.errorDetailFrom === 'function'
                ? window.errorDetailFrom(j, r.status)
                : ((typeof window.plainErrorText === 'function' ? window.plainErrorText(text) : text.trim().slice(0, 300)) || `${r.status} ${r.statusText}`));
            }
            return j;
          } catch (e) {
            if (e && e.name === 'AbortError') throw new Error(path + ': timed out after 20s');
            throw e;
          } finally { clearTimeout(timer); }
        })();
    if (!fresh) {
      cache.set(path, { at: Date.now(), promise });
      promise.catch(() => { if (cache.get(path)?.promise === promise) cache.delete(path); });
    }
    promise
      .then((data) => { if (alive) setState({ data, error: null, loading: false }); })
      .catch((e) => { if (alive) setState((s) => ({ data: s.data, error: e.message || String(e), loading: false })); });
    return () => { alive = false; };
  }, [path, nonce, ...deps]);
  return { ...state, reload: () => setNonce((n) => n + 1) };
}

export function useApiOptional(path, deps = []) {
  const r = useApi(path, deps);
  return { ...r, error: null, failed: !!r.error };
}
