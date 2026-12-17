// pages/settings.js — Gateway settings page.
//
// Replaces the legacy compression-settings renderer. Same conventions as
// pages/quota.js: IIFE, page stylesheet through uiStyle, api() for fetches,
// esc() for interpolation, four states (loading / error+retry / populated).
//
// Backend:
//   GET   /v1/settings/document   the persisted document, in the shape PATCH takes
//   PATCH /v1/settings            merge; unknown keys ignored, bad values 400
//   GET   /v1/settings            runtime rate/thinking config from state.config
//
// Two documents share the /v1/settings prefix: the GET answers runtime limits
// read from the config file, the PATCH merges the persisted document. The rate
// fields are NOT patchable, so they are rendered read-only with a pointer to
// where they actually live. Getting this wrong would produce a form that saves
// 200 OK and changes nothing.
(function () {
  'use strict';

  const CSS = `
#st-page { padding: 0 0 var(--sp-6); max-width: none; }
#st-toolbar { position: relative; overflow: visible; border-bottom: 0; flex-wrap: nowrap; }
.st-dirty { font-variant-numeric: tabular-nums; }
.st-sec { margin-bottom: var(--sp-3); }
.st-sec .ui-card-head { display: flex; align-items: baseline; gap: var(--sp-2); }
.st-sec-blurb { font-size: 12px; color: var(--color-text-muted); font-weight: 400; }
.st-rows { padding: 0; }
.st-row { display: grid; grid-template-columns: minmax(220px, 1fr) minmax(150px, 260px); gap: var(--sp-3); align-items: center; padding: 9px var(--sp-3); border-bottom: 1px solid var(--color-border); }
.st-row:last-child { border-bottom: 0; }
.st-row-label b { font-size: 13px; font-weight: 550; }
.st-row-label .ui-help { margin-top: 2px; }
.st-row-ctl { display: flex; justify-content: flex-end; align-items: center; gap: 6px; }
.st-row-ctl .ui-input, .st-row-ctl .ui-select { width: 100%; max-width: 240px; }
.st-row-ctl .st-num { max-width: 120px; text-align: right; font-variant-numeric: tabular-nums; }
.st-unit { font-size: 11px; color: var(--color-text-muted); min-width: 26px; }
.st-off { font-size: 10.5px; letter-spacing: .04em; text-transform: uppercase; color: var(--color-text-muted); border: 1px solid var(--color-border); border-radius: 4px; padding: 1px 5px; }
.st-state { font-size: 11px; font-variant-numeric: tabular-nums; white-space: nowrap; }
.st-toggle { width: 38px; height: 22px; flex: 0 0 auto; }
.st-ro { display: grid; grid-template-columns: repeat(auto-fit, minmax(148px, 1fr)); gap: 8px; padding: var(--sp-3); }
.st-ro dt { font-size: 10.5px; letter-spacing: .04em; text-transform: uppercase; color: var(--color-text-muted); margin: 0; }
.st-ro dd { margin: 2px 0 0; font-size: 15px; font-weight: 600; font-variant-numeric: tabular-nums; }
.st-ro-note { padding: 0 var(--sp-3) var(--sp-3); font-size: 12px; color: var(--color-text-muted); }
.st-ro-note code { font-family: var(--font-mono, ui-monospace); font-size: 11.5px; }
@media (max-width: 720px) { .st-row { grid-template-columns: 1fr; gap: 6px; } .st-row-ctl { justify-content: flex-start; } }
`;

  const MODES = ['off', 'lite', 'standard', 'aggressive', 'ultra', 'rtk', 'lrc'];
  const STRATEGIES = ['priority', 'round-robin', 'fill-first', 'weighted', 'random', 'least-used', 'p2c', 'cost-optimized', 'lkgp', 'auto'];
  const THEMES = ['system', 'dark', 'light'];

  const SECTIONS = [
    {
      id: 'compression', title: 'Compression defaults', path: 'compression_defaults', inert: true,
      blurb: 'Used by combos and providers that do not set their own.',
      fields: [
        { key: 'enabled', label: 'Compress by default', type: 'bool', help: 'Off means new combos send the request unchanged.' },
        { key: 'default_mode', label: 'Default mode', type: 'select', options: MODES, help: 'How hard the compressor works on a request.' },
        { key: 'auto_trigger_tokens', label: 'Auto-trigger above', type: 'int', unit: 'tok', zeroMeansOff: true, help: 'Only compress once the prompt exceeds this size. 0 disables the trigger.' },
        { key: 'min_message_length', label: 'Minimum message length', type: 'int', unit: 'chr', zeroMeansOff: true, help: 'Shorter messages are left alone. 0 means no minimum.' },
        { key: 'ultra_compression_rate', label: 'Ultra sampling rate', type: 'float', step: '0.05', min: 0, max: 1, help: 'Share of turns Ultra is allowed to rewrite.' },
        { key: 'ultra_min_score', label: 'Ultra minimum score', type: 'float', step: '0.05', min: 0, max: 1, help: 'Below this score a rewrite is discarded.' },
      ],
    },
    {
      id: 'cache', title: 'Prompt cache', path: 'prompt_cache', inert: true,
      blurb: 'What the gateway keeps stable across requests so upstream caches still hit.',
      fields: [
        { key: 'strip_historical_reasoning', label: 'Strip historical reasoning', type: 'bool', help: 'Drops old thinking blocks from the prompt.' },
        { key: 'preserve_system_prompt', label: 'Preserve system prompt', type: 'bool', help: 'Keeps the system block byte-identical across turns.' },
        { key: 'cache_tool_definitions', label: 'Cache tool definitions', type: 'bool', help: 'Holds the tool block stable when the tool set has not changed.' },
        { key: 'cache_system_prompts', label: 'Cache system prompts', type: 'bool', help: 'Adds an explicit cache marker to the system block.' },
      ],
    },
    {
      id: 'timeouts', title: 'Upstream timeouts', path: 'provider_defaults', inert: true,
      blurb: 'Per-connection defaults; a provider or connection can override any of these.',
      fields: [
        { key: 'request_timeout_ms', label: 'Request timeout', type: 'int', unit: 'ms', help: 'Total budget for one upstream request.' },
        { key: 'connect_timeout_ms', label: 'Connect timeout', type: 'int', unit: 'ms', help: 'Time allowed to establish the connection.' },
        { key: 'stream_idle_timeout_ms', label: 'Stream idle timeout', type: 'int', unit: 'ms', help: 'Give up when a stream produces nothing for this long.' },
        { key: 'heartbeat_ms', label: 'Heartbeat', type: 'int', unit: 'ms', help: 'Keep-alive interval on idle streams.' },
      ],
    },
    {
      id: 'routing', title: 'Routing defaults', path: 'proxy_defaults', inert: true,
      blurb: 'Applied when a combo or provider has no strategy of its own.',
      fields: [
        { key: 'default_strategy', label: 'Default strategy', type: 'select', options: STRATEGIES, help: 'How a combo picks its next connection.' },
        { key: 'sticky_session_window_seconds', label: 'Sticky session window', type: 'int', unit: 's', zeroMeansOff: true, help: 'Reuse the same connection for this long. 0 means no stickiness.' },
        { key: 'egress_proxy_url', label: 'Default egress proxy', type: 'text', nullable: true, placeholder: 'http://host:port', help: 'Fallback proxy for providers with no assignment of their own.' },
      ],
    },
    {
      id: 'logs', title: 'Log retention', path: 'log_retention', inert: true,
      blurb: 'How much request history the dashboard keeps on disk.',
      fields: [
        { key: 'max_age_days', label: 'Keep for', type: 'int', unit: 'days', help: 'Older entries are pruned.' },
        { key: 'max_entries', label: 'Maximum entries', type: 'int', unit: 'rows', help: 'Oldest entries are dropped past this count.' },
      ],
    },
    {
      id: 'ui', title: 'Dashboard preferences', path: 'ui', inert: true,
      blurb: 'Yours, not the gateway\'s: these change how this dashboard renders.',
      fields: [
        { key: 'theme', label: 'Theme', type: 'select', options: THEMES },
        { key: 'locale', label: 'Locale', type: 'text', placeholder: 'en' },
        { key: 'log_page_size', label: 'Log page size', type: 'int', unit: 'rows' },
        { key: 'show_token_breakdown', label: 'Show token breakdown', type: 'bool', help: 'Per-request input/output/cached counts in the log tables.' },
        { key: 'default_combo', label: 'Default combo', type: 'text', nullable: true, placeholder: 'combo id', help: 'Combo that opens first when you visit the playground.' },
      ],
    },
  ];

  const state = { loading: true, error: null, doc: null, draft: null, runtime: null, saving: false, catalog: null, catalogError: null, catalogBusy: false };

  const esc = (s) => String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const icon = (name) => `<span class="material-symbols-outlined">${name}</span>`;
  const at = (obj, path) => path.split('.').reduce((o, k) => (o == null ? undefined : o[k]), obj);

  function fmtMs(ms) {
    if (ms == null) return '—';
    const one = (v) => (Number.isInteger(v) ? String(v) : v.toFixed(1));
    if (ms >= 60000) return one(ms / 60000) + ' min';
    if (ms >= 1000) return one(ms / 1000) + ' s';
    return ms + ' ms';
  }

  // Every changed leaf, grouped by section, in the shape PATCH merges.
  function diff() {
    const out = {};
    let count = 0;
    for (const sec of SECTIONS) {
      for (const f of sec.fields) {
        const path = sec.path + '.' + f.key;
        const before = at(state.doc, path);
        const after = at(state.draft, path);
        const same = (before == null && after == null) || before === after;
        if (same) continue;
        out[sec.path] = out[sec.path] || {};
        out[sec.path][f.key] = after === undefined ? null : after;
        count += 1;
      }
    }
    return { patch: out, count };
  }

  function ctl(f, path, inert) {
    const v = at(state.draft, path);
    const attrs = `data-path="${esc(path)}" data-type="${f.type}" aria-label="${esc(f.label)}"${inert ? ' disabled aria-disabled="true"' : ''}`;
    if (f.type === 'bool') {
      return `<label class="ui-toggle st-toggle"><input type="checkbox" ${attrs} ${v ? 'checked' : ''}><span></span></label>`;
    }
    if (f.type === 'select') {
      return `<select class="ui-select" ${attrs}>${f.options.map((o) => `<option value="${esc(o)}" ${String(v) === o ? 'selected' : ''}>${esc(o)}</option>`).join('')}</select>`;
    }
    if (f.type === 'int' || f.type === 'float') {
      const extra = [f.min != null ? `min="${f.min}"` : '', f.max != null ? `max="${f.max}"` : '', f.step ? `step="${f.step}"` : ''].filter(Boolean).join(' ');
      return `<input class="ui-input st-num" type="number" inputmode="numeric" ${extra} ${attrs} value="${v == null ? '' : esc(v)}"><span class="st-unit">${esc(f.unit || '')}</span>`;
    }
    return `<input class="ui-input" type="text" ${attrs} value="${v == null ? '' : esc(v)}" placeholder="${esc(f.placeholder || '')}" spellcheck="false">`;
  }

  // Each card states its own condition in the header: a page of zeros and
  // 'off' reads as 'nothing is configured', when in fact those ARE the
  // shipped defaults (compression is opt-in, 0 means disabled).
  function secState(sec, doc) {
    const g = (k) => at(doc, sec.path + '.' + k);
    if (sec.id === 'compression') return g('enabled') ? 'on · ' + g('default_mode') : 'off by default';
    if (sec.id === 'cache') {
      const on = sec.fields.filter((f) => g(f.key)).length;
      return on + ' of ' + sec.fields.length + ' on';
    }
    if (sec.id === 'timeouts') return 'request ' + fmtMs(g('request_timeout_ms'));
    if (sec.id === 'routing') return g('default_strategy') + (g('sticky_session_window_seconds') ? ' · sticky ' + g('sticky_session_window_seconds') + 's' : ' · no sticky');
    if (sec.id === 'logs') return g('max_age_days') + ' days · ' + Number(g('max_entries') || 0).toLocaleString() + ' rows';
    if (sec.id === 'ui') return String(g('theme') || 'system');
    return '';
  }

  function sectionHtml(sec) {
    const rows = sec.fields.map((f) => {
      const path = sec.path + '.' + f.key;
      const v = at(state.draft, path);
      const off = f.zeroMeansOff && (v === 0 || v === null) ? '<span class="st-off">off</span>' : '';
      return `<div class="st-row">
        <div class="st-row-label"><b>${esc(f.label)}</b>${f.help ? `<div class="ui-help">${esc(f.help)}</div>` : ''}</div>
        <div class="st-row-ctl">${ctl(f, path, sec.inert)}${off}</div>
      </div>`;
    }).join('');
    return `<section class="ui-card st-sec${sec.inert ? ' st-inert' : ''}" data-sec="${esc(sec.id)}">
      <div class="ui-card-head"><h2>${esc(sec.title)}</h2><span class="st-sec-blurb">${esc(sec.blurb)}</span><span class="ui-spacer"></span><span class="ui-chip st-state">${esc(secState(sec, state.draft))}</span>${sec.inert ? '<span class="ui-chip warn">stored only · not enforced</span>' : ''}</div>
      <div class="st-rows">${rows}</div>
    </section>`;
  }

  function catalogHtml() {
    const c = state.catalog;
    let inner;
    if (state.catalogError) inner = `<div class="ui-error" role="alert">${esc(state.catalogError)}</div>`;
    else if (!c) inner = '<div class="ui-muted">Reading model catalog…</div>';
    else {
      const cached = c.cachedAtMs ? new Date(Number(c.cachedAtMs)).toLocaleString() : 'never';
      inner = `<dl class="st-ro">
        <div><dt>Models</dt><dd>${esc(c.models == null ? '—' : c.models)}</dd></div>
        <div><dt>Auto-update</dt><dd>${c.autoUpdate ? 'on' : 'off'}</dd></div>
        <div><dt>TTL</dt><dd>${esc(c.ttlHours == null ? '—' : c.ttlHours + ' h')}</dd></div>
        <div><dt>Cached</dt><dd>${esc(cached)}</dd></div>
      </dl>
      <div class="st-ro-note">Capability metadata (context, vision, reasoning) for combos and model pickers.${c.url ? ' Source: <code>' + esc(c.url) + '</code>.' : ''}</div>`;
    }
    return `<section class="ui-card st-sec">
      <div class="ui-card-head"><h2>Model catalog</h2><span class="st-sec-blurb">capability metadata freshness</span><span class="ui-spacer"></span>
      <button class="ui-btn ghost" data-act="catalog-refresh" ${state.catalogBusy ? 'disabled' : ''}>${icon('refresh')}${state.catalogBusy ? 'Refreshing…' : 'Refresh now'}</button></div>
      <div class="ui-card-body">${inner}</div></section>`;
  }

  async function loadCatalog() {
    try { state.catalog = await api('/v1/model-catalog'); state.catalogError = null; }
    catch (e) { state.catalogError = (e && e.message) || 'Could not read model catalog'; }
    paint();
  }

  async function refreshCatalog() {
    state.catalogBusy = true; paint();
    try {
      const r = await api('/v1/model-catalog/refresh', { method: 'POST' });
      toast(r && r.ok ? 'Catalog refreshed · ' + (r.models || 0) + ' models' : ((r && r.detail) || 'Catalog refresh failed'), !!(r && r.ok));
    } catch (e) { toast((e && e.message) || 'Catalog refresh failed', false); }
    state.catalogBusy = false;
    await loadCatalog();
  }

  function runtimeHtml() {
    const r = state.runtime;
    if (!r) return '';
    const budget = r.thinking_budget;
    const budgetText = budget == null ? '—'
      : typeof budget === 'object'
        ? (budget.default != null ? String(budget.default) : Object.keys(budget).length + ' per-model')
        : String(budget);
    const t = r.timeouts_ms || {};
    const cells = [
      ['Requests / min', r.rate_rpm],
      ['Min interval', r.rate_min_interval_ms + ' ms'],
      ['Concurrency', r.rate_concurrent_requests],
      ['Max queue wait', fmtMs(r.rate_max_wait_ms)],
      ['Thinking mode', r.thinking_mode],
      ['Thinking budget', budgetText],
      ['Compression mode', r.compression_default_mode],
      ['API auth', r.api_auth === 'key-required' || r.api_auth === 'required' ? 'required' : 'open'],
      // timeouts_ms is nested: these four were prepared by the backend and shown
      // nowhere, so a slow first token looked like a hang instead of a 80 s
      // stream-readiness budget.
      ['Request timeout', fmtMs(t.request)],
      ['Connect timeout', fmtMs(t.connect)],
      ['Stream idle', fmtMs(t.stream_idle)],
      ['Stream readiness', t.stream_readiness == null ? null : fmtMs(t.stream_readiness) + (t.stream_readiness_max != null ? ' → ' + fmtMs(t.stream_readiness_max) : '')],
      ['SSE heartbeat', fmtMs(t.sse_heartbeat)],
      ['Disconnect grace', fmtMs(t.disconnect_grace)],
    ].filter(([, v]) => v != null && v !== '—');
    return `<section class="ui-card st-sec">
      <div class="ui-card-head"><h2>Runtime limits</h2><span class="st-sec-blurb">read-only — comes from the config file and environment</span></div>
      <dl class="st-ro">${cells.map(([k, v]) => `<div><dt>${esc(k)}</dt><dd>${esc(v == null ? '—' : v)}</dd></div>`).join('')}</dl>
      <div class="st-ro-note">Change these in <code>omniroute.toml</code> or the matching <code>OMNIROUTE_*</code> variable, then restart. Saving this page never touches them.</div>
    </section>`;
  }

  function bodyHtml() {
    if (state.loading) return `<div class="ui-card"><div class="ui-card-body ui-muted">Reading settings…</div></div>`;
    if (state.error) {
      return `<div class="ui-card"><div class="ui-card-body">
        <div class="ui-error">${esc(state.error)}</div>
        <button class="ui-btn ghost" data-act="retry">${icon('refresh')}Try again</button>
      </div></div>`;
    }
    const updated = state.doc && state.doc.updated_at_ms ? new Date(Number(state.doc.updated_at_ms)).toLocaleString() : null;
    return `<section class="ui-card st-sec"><div class="ui-card-body">
      <div role="note">The document sections below are <b>stored only — the gateway does not enforce them yet</b>, so their controls are disabled rather than pretending to work. Effective behaviour comes from the runtime limits card${updated ? ' · document last saved ' + esc(updated) : ''}.</div>
    </div></section>` + catalogHtml() + SECTIONS.map(sectionHtml).join('') + runtimeHtml();
  }

  function barHtml() {
    const d = state.doc ? diff() : { count: 0 };
    return `<div class="ui-card ui-toolbar" id="st-toolbar">
      <span class="ui-eyebrow">Settings</span>
      <span class="st-dirty ui-muted">${d.count ? d.count + ' unsaved change' + (d.count === 1 ? '' : 's') : 'Stored document is read-only until the gateway enforces it'}</span>
      <span class="ui-spacer"></span>
      <button class="ui-btn ghost" data-act="revert" ${d.count && !state.saving ? '' : 'disabled'}>${icon('undo')}Revert</button>
      <button class="ui-btn primary" data-act="save" ${d.count && !state.saving ? '' : 'disabled'}>${icon(state.saving ? 'hourglass_empty' : 'save')}${state.saving ? 'Saving…' : 'Save changes'}</button>
    </div>`;
  }

  const page = {
    title: 'Settings',
    body() {
      return `<div class="ui-page" id="st-page">
        <div class="ui-phead"><div class="ui-phead-main">
          <h1>Settings</h1>
          <div class="ui-phead-sub" id="st-sub">Gateway defaults, applied to new requests</div>
        </div></div>
        <div id="st-bar">${barHtml()}</div>
        <div id="st-body">${bodyHtml()}</div>
      </div>`;
    },

    async after() {
      const root = document.getElementById('st-page');
      if (!root) return;
      bind(root);
      if (!state.doc && !state.loading) return;
      await load();
    },
  };

  function repaintBar() {
    const bar = document.getElementById('st-bar');
    if (bar) bar.innerHTML = barHtml();
  }

  function readField(el) {
    const type = el.dataset.type;
    if (type === 'bool') return el.checked;
    if (type === 'int' || type === 'float') {
      const raw = el.value.trim();
      if (raw === '') return null;
      const n = Number(raw);
      if (!Number.isFinite(n)) return null;
      return type === 'int' ? Math.round(n) : n;
    }
    const v = el.value;
    return v === '' ? null : v;
  }

  function bind(root) {
    root.addEventListener('input', (e) => {
      const el = e.target.closest('[data-path]');
      if (!el) return;
      const path = el.dataset.path;
      const parts = path.split('.');
      state.draft = state.draft || {};
      let node = state.draft;
      for (let i = 0; i < parts.length - 1; i += 1) {
        node[parts[i]] = node[parts[i]] || {};
        node = node[parts[i]];
      }
      node[parts[parts.length - 1]] = readField(el);
      repaintBar();
    });
    root.addEventListener('change', (e) => {
      const el = e.target.closest('[data-path]');
      if (!el) return;
      if (el.dataset.type === 'bool' || el.tagName === 'SELECT') {
        el.dispatchEvent(new Event('input', { bubbles: true }));
      }
    });
    root.addEventListener('click', (e) => {
      const btn = e.target.closest('[data-act]');
      if (!btn) return;
      const act = btn.dataset.act;
      if (act === 'retry') { state.error = null; state.loading = true; paint(); load(); }
      if (act === 'revert') { state.draft = JSON.parse(JSON.stringify(state.doc)); paint(); }
      if (act === 'save') save();
      if (act === 'catalog-refresh') refreshCatalog();
    });
  }

  function paint() {
    const page_ = document.getElementById('st-page');
    if (!page_) return;
    page_.outerHTML = page.body();
    const fresh = document.getElementById('st-page');
    if (fresh) bind(fresh);
  }

  async function load() {
    state.loading = true;
    state.error = null;
    paint();
    try {
      const [doc, runtime] = await Promise.all([
        api('/v1/settings/document'),
        api('/v1/settings').catch(() => null),
      ]);
      // A 404 body deserialises to {error:{…}}, which is an object but not a
      // document: rendering it produced a page of empty inputs with no defaults,
      // which reads as 'nothing is configured' rather than 'this build predates
      // the route'. Refuse to render a document that is missing its sections.
      const missing = SECTIONS.filter((s) => {
        const v = doc && at(doc, s.path);
        return !v || typeof v !== 'object';
      });
      if (missing.length) {
        const hint = (doc && doc.error && (doc.error.message || doc.error.code)) || 'no settings document';
        throw new Error('This gateway has no settings document (' + hint + '). Rebuild the binary so /v1/settings/document exists.');
      }
      state.doc = doc;
      state.draft = JSON.parse(JSON.stringify(state.doc));
      state.runtime = runtime || null;
      state.loading = false;
    } catch (e) {
      state.loading = false;
      state.error = (e && e.message) || 'Could not read settings';
    }
    paint();
    loadCatalog();
  }

  async function save() {
    const d = diff();
    if (!d.count) return;
    state.saving = true;
    repaintBar();
    try {
      const saved = await api('/v1/settings', {
        method: 'PATCH',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(d.patch),
      });
      state.doc = saved || state.draft;
      state.draft = JSON.parse(JSON.stringify(state.doc));
      toast('Settings saved');
    } catch (e) {
      toast((e && e.message) || 'Save failed', false);
    } finally {
      state.saving = false;
      paint();
    }
  }

  if (typeof window.uiStyle === 'function') window.uiStyle('settings', CSS);
  if (typeof window.registerPage === 'function') window.registerPage('settings', page);
  else if (typeof PAGES !== 'undefined') PAGES.settings = page;
})();
