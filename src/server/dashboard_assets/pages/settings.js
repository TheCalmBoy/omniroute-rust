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

// ── Legacy batch 1: Health / Runtime / Resilience / Security ─────────────
// Preact+htm on the shared kit (dynamic import, embedded files only — this
// file is already in dashboard.rs, so no new-file embed trap). Replaces the
// legacy app.js renderers: bare tables, h1s, unlabelled inputs, no states.
// Endpoints preserved; extra returned fields now displayed (settings
// timeouts/thinking, quotas lanes, stats failure rate, auth login_required).
(function () {
  'use strict';
  const CSS = `
.sys-page{display:grid;gap:var(--sp-4);padding:0 0 var(--sp-6)}
.sys-kpis{display:grid;grid-template-columns:repeat(auto-fit,minmax(170px,1fr));gap:var(--sp-3)}
.sys-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(280px,1fr));gap:var(--sp-3)}
.sys-facts{display:grid;grid-template-columns:minmax(140px,1fr) auto;gap:6px var(--sp-3);font-size:var(--fs-3)}
.sys-facts dt{color:var(--color-text-muted)} .sys-facts dd{margin:0;font-weight:600;text-align:right;font-variant-numeric:tabular-nums;overflow-wrap:anywhere}
.sys-form{display:grid;gap:var(--sp-3);max-width:460px}
.sys-note{font-size:var(--fs-2);color:var(--color-text-muted)}
.sys-note code{font-family:ui-monospace,monospace;color:var(--color-primary)}
.sys-toolbar{flex-wrap:wrap;position:relative;overflow:visible}
.sys-search{flex:1 1 200px;max-width:340px;min-width:0}
@media(max-width:700px){.sys-facts{grid-template-columns:1fr auto}}
`;
  if (typeof window.uiStyle === 'function') { try { window.uiStyle('system-pages', CSS); } catch (e) {} }

  const N = (v) => (Number.isFinite(Number(v)) ? Number(v) : 0);
  const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});
  const arr = (v) => (Array.isArray(v) ? v : []);
  const fmtDur = (s) => { s = Math.max(0, Math.round(N(s)));
    if (s < 60) return s + 's'; const m = Math.floor(s / 60);
    if (m < 60) return m + 'm'; const h = Math.floor(m / 60);
    return h < 24 ? h + 'h ' + (m % 60) + 'm' : Math.floor(h / 24) + 'd ' + (h % 24) + 'h'; };
  const fmtMs = (ms) => { ms = N(ms); if (!ms) return '—';
    return ms < 1000 ? Math.round(ms) + ' ms' : (ms / 1000).toFixed(ms < 10000 ? 1 : 0) + ' s'; };
  const fmtKb = (kb) => { kb = N(kb); if (!kb) return '—';
    return kb >= 1048576 ? (kb / 1048576).toFixed(2) + ' GB' : Math.round(kb / 1024) + ' MB'; };
  const until = (ms) => { ms = N(ms); if (!ms) return '—';
    const d = ms - Date.now(); return d <= 0 ? 'now' : 'in ' + fmtDur(d / 1000); };

  async function mount(kind, host) {
    let kit, render;
    try { kit = await import('../ui/kit.js'); ({ render } = await import('preact')); }
    catch (e) { host.innerHTML = '<div class="ui-error" role="alert">Could not load the page module. Reload to retry.</div>'; return; }
    const { html, useState, useEffect, PageHeader, Card, Toolbar, Spacer, Search,
      Button, Badge, Kpi, CompactStat, CompactStatSection, ShareBar, DataTable,
      Empty, ErrorBox, Skeleton, Field, SwitchField, Icon,
      fmtCompact, fmtExact, fmtPct } = kit;

    function useLoad(loader) {
      const [st, setSt] = useState({ loading: true, error: null, data: null });
      const [nonce, setNonce] = useState(0);
      useEffect(() => { let alive = true;
        setSt((s) => ({ ...s, loading: true, error: null }));
        loader().then((data) => { if (alive) setSt({ loading: false, error: null, data }); })
          .catch((e) => { if (alive) setSt({ loading: false, error: (e && e.message) || String(e), data: null }); });
        return () => { alive = false; };
      }, [nonce]);
      return { ...st, reload: () => setNonce((n) => n + 1) };
    }
    const Facts = ({ rows }) => html`<dl class="sys-facts">${rows.map(([k, v]) => html`
      <dt key=${k}>${k}</dt><dd key=${k + 'v'}>${v == null || v === '' ? '—' : v}</dd>`)}</dl>`;
    const Shell = ({ title, sub, actions, children }) => html`
      <div class="ui-page sys-page">
        <${PageHeader} title=${title} sub=${sub} actions=${actions} />
        ${children}
      </div>`;

    function Health() {
      const [auto, setAuto] = useState(false);
      const load = useLoad(async () => {
        const probes = await Promise.all(['healthz', 'readyz', 'livez'].map(async (p) => {
          const t0 = performance.now();
          try { const r = await fetch('/' + p);
            return { probe: '/' + p, ok: r.ok, status: r.status, ms: performance.now() - t0 }; }
          catch (e) { return { probe: '/' + p, ok: false, status: 0, ms: performance.now() - t0 }; }
        }));
        const [stats, comp, settings] = await Promise.all([
          api('/v1/stats').catch(() => null),
          api('/v1/compression').catch(() => null),
          api('/v1/settings').catch(() => null),
        ]);
        return { probes, stats: obj(stats), comp: obj(comp), settings: obj(settings) };
      });
      useEffect(() => { if (!auto) return;
        const id = setInterval(load.reload, 15000); return () => clearInterval(id);
      }, [auto]);
      const d = load.data || { probes: [], stats: {}, comp: {}, settings: {} };
      const okCount = d.probes.filter((p) => p.ok).length;
      const failRate = N(d.stats.requests) ? (N(d.stats.failures) / N(d.stats.requests)) * 100 : null;
      return html`<${Shell} title="System health" sub="Probes, gateway process and effective modes"
        actions=${html`<${Button} variant="primary" icon="refresh" onClick=${load.reload}>Refresh<//>`}>
        <${Toolbar} label="Health controls" standalone wrap>
          <${SwitchField} id="sys-health-auto" label="Auto-refresh every 15s"
            checked=${auto} onChange=${setAuto} />
          <${Spacer} />
          <span class="ui-small ui-muted" role="status">${load.loading ? 'Checking…' :
            okCount + ' of ' + d.probes.length + ' probes ok'}</span>
        <//>
        ${load.error ? html`<${ErrorBox} message=${load.error} onRetry=${load.reload} />`
        : load.loading && !load.data ? html`<${Skeleton} rows=${5} label="Loading health" />`
        : html`
          <div class="sys-kpis">
            <${Kpi} icon="monitor_heart" label="Probes ok" value=${okCount + ' / ' + d.probes.length}
              tone=${okCount === d.probes.length ? null : 'err'} sub="healthz · readyz · livez" />
            <${Kpi} icon="schedule" label="Uptime" value=${fmtDur(d.stats.uptime_s)}
              sub=${'pid ' + (d.stats.pid ?? '—')} />
            <${Kpi} icon="memory" label="Gateway RSS" value=${fmtKb(d.stats.memory_kb)}
              sub="resident set size" />
            <${Kpi} icon="error" label="Failure rate" value=${failRate == null ? '—' : fmtPct(failRate, 2)}
              tone=${failRate > 5 ? 'err' : failRate > 1 ? 'warn' : null}
              sub=${fmtExact(d.stats.failures) + ' of ' + fmtExact(d.stats.requests) + ' requests'} />
          </div>
          <div class="sys-grid">
            <${Card} title="Probes" sub="Unauthenticated liveness/readiness endpoints">
              <${DataTable} caption="Health probes" wrapLabel="Health probes, scrollable"
                cols=${[{ key: 'probe', label: 'Probe' }, { key: 'state', label: 'State' },
                  { key: 'ms', label: 'Latency', align: 'right' }]}
                rows=${d.probes} rowKey=${(r) => r.probe}
                empty=${html`<${Empty} text="No probe results." />`}
                render=${(r, c) => c.key === 'probe' ? html`<code>${r.probe}</code>`
                  : c.key === 'state' ? html`<${Badge} status=${r.ok ? 'ok' : 'error'} dot>
                      ${r.ok ? 'ok' : r.status ? 'HTTP ' + r.status : 'unreachable'}<//>`
                  : fmtMs(r.ms)} />
            <//>
            <${Card} title="Effective modes" sub="What the gateway is actually running">
              <${Facts} rows=${[
                ['Compression', d.comp.enabled == null ? '—'
                  : (d.comp.enabled ? 'on' : 'off') + ' · ' + (d.comp.default_mode || '—')],
                ['Compression auto-trigger', d.comp.auto_trigger_tokens
                  ? fmtExact(d.comp.auto_trigger_tokens) + ' tokens' : '—'],
                ['Thinking mode', d.settings.thinking_mode],
                ['Thinking budget', d.settings.thinking_budget ? fmtExact(d.settings.thinking_budget) : '—'],
                ['Inference auth', d.settings.api_auth === 'key-required' ? 'API key required'
                  : d.settings.api_auth === 'open' ? 'open (no key)' : d.settings.api_auth],
                ['Providers with keys', fmtExact(d.stats.providers_with_keys)],
                ['Routable models', fmtExact(d.stats.models)],
              ]} />
            <//>
          </div>`}
      <//>`;
    }

    function Runtime() {
      const [every, setEvery] = useState('0');
      const load = useLoad(() => Promise.all([
        api('/v1/stats'), api('/v1/settings').catch(() => null),
      ]).then(([stats, settings]) => ({ stats: obj(stats), settings: obj(settings) })));
      useEffect(() => { const s = N(every); if (!s) return;
        const id = setInterval(load.reload, s * 1000); return () => clearInterval(id);
      }, [every]);
      const d = load.data || { stats: {}, settings: {} };
      const t = obj(d.settings.timeouts_ms);
      const failRate = N(d.stats.requests) ? (N(d.stats.failures) / N(d.stats.requests)) * 100 : null;
      return html`<${Shell} title="Runtime" sub="Gateway process, counters and configured timeouts"
        actions=${html`<${Button} variant="primary" icon="refresh" onClick=${load.reload}>Refresh<//>`}>
        <${Toolbar} label="Runtime controls" standalone wrap>
          <${Field} id="sys-rt-every" label="Auto-refresh">
            <select class="ui-select" id="sys-rt-every" value=${every}
              onChange=${(e) => setEvery(e.currentTarget.value)}>
              <option value="0">Off</option><option value="5">Every 5s</option>
              <option value="15">Every 15s</option><option value="60">Every 60s</option>
            </select><//>
          <${Spacer} />
          <span class="ui-small ui-muted" role="status">${load.loading ? 'Loading…' : 'Counters since boot'}</span>
        <//>
        ${load.error ? html`<${ErrorBox} message=${load.error} onRetry=${load.reload} />`
        : load.loading && !load.data ? html`<${Skeleton} rows=${5} label="Loading runtime" />`
        : html`
          <div class="sys-kpis">
            <${Kpi} icon="schedule" label="Uptime" value=${fmtDur(d.stats.uptime_s)} sub=${'pid ' + (d.stats.pid ?? '—')} />
            <${Kpi} icon="compare_arrows" label="Requests" value=${fmtCompact(d.stats.requests)}
              title=${fmtExact(d.stats.requests)} sub="since boot" />
            <${Kpi} icon="error" label="Failures" value=${fmtCompact(d.stats.failures)}
              title=${fmtExact(d.stats.failures)} tone=${failRate > 5 ? 'err' : null}
              sub=${failRate == null ? 'no requests yet' : fmtPct(failRate, 2) + ' of requests'} />
            <${Kpi} icon="memory" label="Gateway RSS" value=${fmtKb(d.stats.memory_kb)} sub="resident set size" />
            <${Kpi} icon="dns" label="Providers" value=${fmtExact(d.stats.providers_with_keys)} sub="with usable keys" />
            <${Kpi} icon="model_training" label="Models" value=${fmtExact(d.stats.models)} sub="routable across providers" />
          </div>
          <div class="sys-grid">
            <${Card} title="Rate limits" sub="Read from config; not editable here">
              <${Facts} rows=${[
                ['Requests / minute', fmtExact(d.settings.rate_rpm)],
                ['Min interval', fmtMs(d.settings.rate_min_interval_ms)],
                ['Max concurrent / provider', fmtExact(d.settings.rate_concurrent_requests)],
                ['Max queue wait', fmtMs(d.settings.rate_max_wait_ms)],
              ]} />
            <//>
            <${Card} title="Timeouts" sub="Effective upstream budgets from /v1/settings">
              <${Facts} rows=${[
                ['Request', fmtMs(t.request)], ['Connect', fmtMs(t.connect)],
                ['Stream idle', fmtMs(t.stream_idle)], ['Stream readiness', fmtMs(t.stream_readiness)],
                ['Readiness max', fmtMs(t.stream_readiness_max)], ['SSE heartbeat', fmtMs(t.sse_heartbeat)],
                ['Disconnect grace', fmtMs(t.disconnect_grace)],
              ]} />
            <//>
          </div>
          <p class="sys-note">Backend gap flagged for eris: no CPU, heap breakdown, connection
            pool or per-route latency in /v1/stats, so this page cannot show them honestly.</p>`}
      <//>`;
    }

    function Resilience() {
      const [q, setQ] = useState('');
      const [onlyCool, setOnlyCool] = useState(false);
      const [sort, setSort] = useState({ key: 'cooldownMs', dir: 'desc' });
      const load = useLoad(() => Promise.all([
        api('/v1/quotas'), api('/v1/settings').catch(() => null),
      ]).then(([quotas, settings]) => ({ quotas: obj(quotas), settings: obj(settings) })));
      const d = load.data || { quotas: {}, settings: {} };
      const all = arr(d.quotas.quotas).map(obj);
      const rows = all.filter((x) => (!onlyCool || N(x.cooldownMs) > 0) &&
        (!q.trim() || String(x.provider || '').toLowerCase().includes(q.trim().toLowerCase())))
        .sort((a, b) => { const k = sort.key;
          const va = k === 'provider' ? String(a.provider || '') : N(a[k]);
          const vb = k === 'provider' ? String(b.provider || '') : N(b[k]);
          return (va < vb ? -1 : va > vb ? 1 : 0) * (sort.dir === 'asc' ? 1 : -1); });
      const cooling = all.filter((x) => N(x.cooldownMs) > 0);
      const inflight = all.reduce((s, x) => s + N(x.concurrent), 0);
      const free = obj(d.quotas.opencodeFreeLane);
      const sub = obj(d.quotas.opencodeSubscription);
      const onSort = (key) => setSort((s) => ({ key, dir: s.key === key && s.dir === 'desc' ? 'asc' : 'desc' }));
      return html`<${Shell} title="Resilience" sub="Cooldowns, in-flight load and rate-limit windows"
        actions=${html`<${Button} variant="primary" icon="refresh" onClick=${load.reload}>Refresh<//>`}>
        <${Toolbar} label="Resilience controls" standalone wrap>
          <div class="sys-search"><${Search} id="sys-rs-q" label="Filter providers"
            placeholder="Filter providers…" value=${q} onInput=${setQ} /></div>
          <${SwitchField} id="sys-rs-cool" label="Cooling down only"
            checked=${onlyCool} onChange=${setOnlyCool} />
          <${Spacer} />
          <span class="ui-small ui-muted" role="status">${rows.length} of ${all.length} providers</span>
        <//>
        ${load.error ? html`<${ErrorBox} message=${load.error} onRetry=${load.reload} />`
        : load.loading && !load.data ? html`<${Skeleton} rows=${6} label="Loading resilience" />`
        : html`
          <div class="sys-kpis">
            <${Kpi} icon="ac_unit" label="Cooling down" value=${cooling.length}
              tone=${cooling.length ? 'warn' : null} sub=${'of ' + all.length + ' providers'} />
            <${Kpi} icon="hourglass_top" label="In-flight" value=${fmtExact(inflight)} sub="across providers" />
            <${Kpi} icon="speed" label="Rate limit" value=${fmtExact(d.settings.rate_rpm) + ' rpm'}
              sub=${'min interval ' + fmtMs(d.settings.rate_min_interval_ms)} />
            <${Kpi} icon="queue" label="Queue wait cap" value=${fmtMs(d.settings.rate_max_wait_ms)}
              sub=${'max concurrent ' + fmtExact(d.settings.rate_concurrent_requests) + ' / provider'} />
          </div>
          <${Card} title="Provider cooldowns" sub="Circuit state per provider; rpm budget is the backend default, not per-provider config">
            <${DataTable} caption="Provider cooldowns" wrapLabel="Provider cooldowns, scrollable"
              sort=${sort} onSort=${onSort}
              cols=${[{ key: 'provider', label: 'Provider', sortable: true },
                { key: 'cooldownMs', label: 'Cooldown', sortable: true, align: 'right' },
                { key: 'concurrent', label: 'In-flight', sortable: true, align: 'right' },
                { key: 'window', label: 'Window hits', sortable: true, align: 'right' }]}
              rows=${rows} rowKey=${(r) => r.provider}
              empty=${html`<${Empty} icon="ac_unit" title="Nothing matches"
                text=${onlyCool ? 'No provider is cooling down.' : 'No providers reported.'} />`}
              render=${(r, c) => c.key === 'provider' ? r.provider
                : c.key === 'cooldownMs' ? (N(r.cooldownMs) > 0
                    ? html`<${Badge} status="cooldown" dot>${fmtMs(r.cooldownMs)} left<//>`
                    : html`<${Badge} status="ok" dot>ready<//>`)
                : c.key === 'concurrent' ? fmtExact(r.concurrent)
                : html`<span title=${fmtExact(r.rpmWindowHits) + ' of ' + fmtExact(r.rpmBudget)}>
                    ${fmtExact(r.rpmWindowHits)} / ${fmtExact(r.rpmBudget)}</span>`} />
          <//>
          <div class="sys-grid">
            <${Card} title="OpenCode free lane" sub="Anonymous lane state from /v1/quotas">
              <${Facts} rows=${[
                ['Status', free.status], ['Directory models', fmtExact(free.directoryIds)],
                ['Successes', fmtExact(free.successes)], ['Failures', fmtExact(free.failures)],
                ['Denied models', fmtExact(arr(free.denied).length)],
                ['Verified models', fmtExact(arr(free.verified).length)],
                ['Consent gate', free.consentGateUntilMs ? until(free.consentGateUntilMs) : 'open'],
                ['Lane gate', free.laneGateUntilMs ? until(free.laneGateUntilMs) : 'open'],
                ['Last refresh', free.lastRefreshMs ? new Date(N(free.lastRefreshMs)).toLocaleString() : '—'],
              ]} />
              ${free.lastError ? html`<p class="sys-note">Last error: ${String(free.lastError).slice(0, 200)}</p>` : null}
            <//>
            <${Card} title="OpenCode subscription" sub="Rolling / weekly / monthly usage">
              ${d.quotas.opencodeSubscription ? html`
                ${[['Rolling', sub.rolling], ['Weekly', sub.weekly], ['Monthly', sub.monthly]].map(([k, v]) =>
                  v && typeof v === 'object' ? html`<${ShareBar} key=${k} label=${k}
                    pct=${N(v.usedPercent ?? v.percent ?? v.used_percent)}
                    value=${fmtPct(N(v.usedPercent ?? v.percent ?? v.used_percent)) + ' used'} />` : null)}
                <${Facts} rows=${[
                  ['Fresh', sub.fresh == null ? '—' : sub.fresh ? 'yes' : 'stale'],
                  ['Gated for', sub.gatedForMs ? fmtMs(sub.gatedForMs) : '—'],
                  ['Fetched', sub.fetchedAtMs ? new Date(N(sub.fetchedAtMs)).toLocaleString() : '—'],
                ]} />`
              : html`<${Empty} icon="subscriptions" text="No subscription usage reported." />`}
            <//>
          </div>
          <p class="sys-note">Backend gap flagged for eris: circuit backoff level, failure
            threshold, open-until and account-model cooldowns are collected but not returned.</p>`}
      <//>`;
    }

    function Security() {
      const [cur, setCur] = useState('');
      const [next, setNext] = useState('');
      const [show, setShow] = useState(false);
      const [busy, setBusy] = useState(false);
      const [msg, setMsg] = useState(null);
      const load = useLoad(() => Promise.all([
        api('/v1/auth/me'), api('/v1/settings').catch(() => null),
      ]).then(([me, settings]) => ({ me: obj(me), settings: obj(settings) })));
      const d = load.data || { me: {}, settings: {} };
      const valid = cur.length > 0 && next.length >= 8 && next !== cur;
      async function change() {
        if (!valid || busy) return;
        setBusy(true); setMsg(null);
        try {
          await api('/v1/auth/change-password', { method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ current_password: cur, new_password: next }) });
          setCur(''); setNext('');
          setMsg({ ok: true, text: 'Password updated.' });
          try { toast('Password changed'); } catch (e) {}
          load.reload();
        } catch (e) {
          setMsg({ ok: false, text: 'Failed — check the current password.' });
        } finally { setBusy(false); }
      }
      return html`<${Shell} title="Security" sub="Admin password and authentication state"
        actions=${html`<${Button} variant="ghost" icon="refresh" onClick=${load.reload}>Refresh<//>`}>
        ${load.error ? html`<${ErrorBox} message=${load.error} onRetry=${load.reload} />`
        : load.loading && !load.data ? html`<${Skeleton} rows=${5} label="Loading security" />`
        : html`
          ${d.me.using_default_password ? html`<div class="ui-error" role="alert">
            <span>The default admin password is still active. Change it below.</span></div>` : null}
          <div class="sys-grid">
            <${Card} title="Admin password" sub="Applies immediately, no restart">
              <form class="sys-form" onSubmit=${(e) => { e.preventDefault(); change(); }}>
                <${Field} id="sys-sec-cur" label="Current password">
                  <input class="ui-input" id="sys-sec-cur" type=${show ? 'text' : 'password'}
                    autocomplete="current-password" value=${cur}
                    onInput=${(e) => setCur(e.currentTarget.value)} /><//>
                <${Field} id="sys-sec-new" label="New password"
                  help="Minimum 8 characters; must differ from the current password."
                  error=${next && next.length < 8 ? 'Too short — minimum 8 characters.'
                    : next && next === cur ? 'Same as the current password.' : null}>
                  <input class="ui-input" id="sys-sec-new" type=${show ? 'text' : 'password'}
                    autocomplete="new-password" value=${next} aria-describedby="sys-sec-new-help"
                    onInput=${(e) => setNext(e.currentTarget.value)} /><//>
                <${SwitchField} id="sys-sec-show" label="Show passwords"
                  checked=${show} onChange=${setShow} />
                <div>
                  <button type="submit" class="ui-btn primary" disabled=${!valid || busy || null}>
                    <${Icon} name="lock_reset" />${busy ? 'Changing…' : 'Change password'}</button>
                </div>
                ${msg ? html`<p class="ui-small" role="status"
                  style=${msg.ok ? 'color:var(--ui-ok)' : 'color:var(--ui-err)'}>${msg.text}</p>` : null}
                <p class="sys-note">Forgot it? Run
                  <code>omniroute reset-password --password '&lt;new&gt;'</code> on the host.</p>
              </form>
            <//>
            <${Card} title="Authentication" sub="How this session and inference calls authenticate">
              <${Facts} rows=${[
                ['Authenticated', d.me.authenticated == null ? '—' : d.me.authenticated ? 'yes' : 'no'],
                ['Session method', d.me.method],
                ['Login required', d.me.login_required == null ? '—' : d.me.login_required ? 'yes' : 'no'],
                ['Default password', d.me.using_default_password == null ? '—'
                  : d.me.using_default_password ? 'still active' : 'changed'],
                ['Inference auth', d.settings.api_auth === 'key-required' ? 'API key required'
                  : d.settings.api_auth === 'open' ? 'open (no key)' : d.settings.api_auth],
                ['Sessions & keys', 'API Keys page'],
              ]} />
              <p class="sys-note">Backend gap flagged for eris: no session list, last-login
                or failed-attempt data is returned, so they cannot be shown here.</p>
            <//>
          </div>`}
      <//>`;
    }

    const App = { health: Health, runtime: Runtime, resilience: Resilience, security: Security }[kind];
    render(html`<${App} />`, host);
  }

  const page = (kind, title) => ({
    title,
    body() { return '<div id="sys-' + kind + '-root"><div class="ui-page">'
      + '<div class="ui-skel" style="height:22px;width:40%"></div></div></div>'; },
    after() { const host = document.getElementById('sys-' + kind + '-root');
      if (host) mount(kind, host); },
  });
  const reg = (id, p) => { if (typeof window.registerPage === 'function') window.registerPage(id, p);
    else if (typeof PAGES !== 'undefined') PAGES[id] = p; };
  reg('health', page('health', 'System Health'));
  reg('runtime', page('runtime', 'Runtime'));
  reg('resilience', page('resilience', 'Settings · Resilience'));
  reg('security', page('security', 'Settings · Security'));
})();

// ── Legacy batch 2: Audit / Log export / Translator / Batch / Batch files ──
// Preact+htm on the shared kit (dynamic import, embedded files only).
// Endpoints preserved; batch calls now send the required
// x-omniroute-provider header (legacy never did, so lookup always 400'd),
// batch list/create and file upload are exposed, log preview shows
// requester/account/endpoint/saved, audit gains search/result/action filters.
(function () {
  'use strict';
  const CSS = `
.lb-page{display:grid;gap:var(--sp-4);padding:0 0 var(--sp-6)}
.lb-kpis{display:grid;grid-template-columns:repeat(auto-fit,minmax(170px,1fr));gap:var(--sp-3)}
.lb-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(300px,1fr));gap:var(--sp-3)}
.lb-toolbar{flex-wrap:wrap;position:relative;overflow:visible}
.lb-search{flex:1 1 200px;max-width:340px;min-width:0}
.lb-form{display:grid;gap:var(--sp-3)}
.lb-note{font-size:var(--fs-2);color:var(--color-text-muted)}
.lb-note code,.lb-mono{font-family:ui-monospace,monospace;color:var(--color-primary);overflow-wrap:anywhere}
.lb-pre{white-space:pre-wrap;overflow-wrap:anywhere;font-size:12px;max-height:420px;overflow:auto;margin:0}
.lb-detail{font-size:var(--fs-2);color:var(--color-text-muted);overflow-wrap:anywhere}
`;
  if (typeof window.uiStyle === 'function') { try { window.uiStyle('legacy-batch-2', CSS); } catch (e) {} }
  const N = (v) => (Number.isFinite(Number(v)) ? Number(v) : 0);
  const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});
  const arr = (v) => (Array.isArray(v) ? v : []);
  const when = (ms) => (N(ms) ? new Date(N(ms)).toLocaleString() : '—');
  const whenS = (s) => (N(s) ? new Date(N(s) * 1000).toLocaleString() : '—');
  const pretty = (v) => { try { return JSON.stringify(v, null, 2); } catch (e) { return String(v); } };

  async function mount(kind, host) {
    let kit, render;
    try { kit = await import('../ui/kit.js'); ({ render } = await import('preact')); }
    catch (e) { host.innerHTML = '<div class="ui-error" role="alert">Could not load the page module. Reload to retry.</div>'; return; }
    const { html, useState, useEffect, PageHeader, Card, Toolbar, Spacer, Search,
      Segmented, Button, Badge, Kpi, DataTable, Empty, ErrorBox, Skeleton,
      Field, SwitchField, fmtCompact, fmtExact } = kit;

    function useLoad(loader, deps) {
      const [st, setSt] = useState({ loading: true, error: null, data: null });
      const [nonce, setNonce] = useState(0);
      useEffect(() => { let alive = true;
        setSt((s) => ({ ...s, loading: true, error: null }));
        loader().then((data) => { if (alive) setSt({ loading: false, error: null, data }); })
          .catch((e) => { if (alive) setSt({ loading: false, error: (e && e.message) || String(e), data: null }); });
        return () => { alive = false; };
      }, [...(deps || []), nonce]);
      return { ...st, reload: () => setNonce((n) => n + 1) };
    }
    const Shell = ({ title, sub, actions, children }) => html`
      <div class="ui-page lb-page">
        <${PageHeader} title=${title} sub=${sub} actions=${actions} />${children}
      </div>`;
    const statusBadge = (s) => html`<${Badge} status=${N(s) < 400 ? 'ok' : 'error'} dot>${s ?? '—'}<//>`;
    async function copyText(text, okMsg) {
      try { await navigator.clipboard.writeText(text); toast(okMsg); }
      catch (e) { toast('Copy failed — select the text manually', false); }
    }

    function Audit() {
      const [q, setQ] = useState(''); const [result, setResult] = useState('all');
      const [action, setAction] = useState('');
      const load = useLoad(async () => obj(await api('/v1/audit?limit=200')));
      const all = arr(load.data && load.data.audit).map(obj);
      const actions = [...new Set(all.map((a) => a.action).filter(Boolean))].sort();
      const rows = all.filter((a) => (!action || a.action === action)
        && (result === 'all' || (result === 'ok') === !!a.ok)
        && (!q.trim() || (String(a.action || '') + ' ' + String(a.detail || ''))
          .toLowerCase().includes(q.trim().toLowerCase())));
      const denied = all.filter((a) => !a.ok).length;
      const download = () => {
        const csv = 'time,action,detail,ok\n' + rows.map((a) =>
          [new Date(N(a.ts_ms)).toISOString(), a.action, a.detail, a.ok]
            .map((v) => '"' + String(v ?? '').replace(/"/g, '""') + '"').join(',')).join('\n');
        const a = document.createElement('a');
        a.href = URL.createObjectURL(new Blob([csv], { type: 'text/csv' }));
        a.download = 'omniroute-audit.csv'; a.click(); URL.revokeObjectURL(a.href);
      };
      return html`<${Shell} title="Audit log"
        sub="Management actions (login, keys, providers, password, service)"
        actions=${html`<${Button} variant="primary" icon="download" onClick=${download}
          disabled=${!rows.length}>Export CSV<//>`}>
        <${Toolbar} label="Audit controls" standalone wrap>
          <div class="lb-search"><${Search} id="lb-au-q" label="Search audit log"
            placeholder="Search action or detail…" value=${q} onInput=${setQ} /></div>
          <${Segmented} label="Result" value=${result} onChange=${setResult}
            options=${[{ value: 'all', label: 'All' }, { value: 'ok', label: 'OK' },
              { value: 'denied', label: 'Denied', count: denied || null }]} />
          <${Field} id="lb-au-action" label="Action">
            <select class="ui-select" id="lb-au-action" value=${action}
              onChange=${(e) => setAction(e.currentTarget.value)}>
              <option value="">All actions</option>
              ${actions.map((a) => html`<option key=${a} value=${a}>${a}</option>`)}
            </select><//>
          <${Spacer} />
          <${Button} variant="ghost" icon="refresh" onClick=${load.reload}>Refresh<//>
          <span class="ui-small ui-muted" role="status">${rows.length} of ${all.length} entries</span>
        <//>
        ${load.error ? html`<${ErrorBox} message=${load.error} onRetry=${load.reload} />`
        : load.loading && !load.data ? html`<${Skeleton} rows=${6} label="Loading audit log" />`
        : html`
          <div class="lb-kpis">
            <${Kpi} icon="policy" label="Entries" value=${fmtExact(all.length)} sub="latest 200 from the audit ring" />
            <${Kpi} icon="check_circle" label="Succeeded" value=${fmtExact(all.length - denied)} sub="management actions ok" />
            <${Kpi} icon="block" label="Denied" value=${fmtExact(denied)}
              tone=${denied ? 'warn' : null} sub="failed or rejected actions" />
            <${Kpi} icon="category" label="Action types" value=${fmtExact(actions.length)} sub="distinct actions in window" />
          </div>
          <${Card} title="Management actions" sub="Newest first, as returned by /v1/audit">
            <${DataTable} caption="Audit log" wrapLabel="Audit log, scrollable"
              cols=${[{ key: 'ts', label: 'Time' }, { key: 'action', label: 'Action' },
                { key: 'detail', label: 'Detail' }, { key: 'ok', label: 'Result' }]}
              rows=${rows} rowKey=${(r, i) => (r.ts_ms || '') + '-' + (r.action || '') + '-' + i}
              empty=${html`<${Empty} icon="policy" title="Nothing matches"
                text=${all.length ? 'No entries match these filters.' : 'No management actions recorded yet.'} />`}
              render=${(r, c) => c.key === 'ts' ? when(r.ts_ms)
                : c.key === 'action' ? html`<b>${r.action || '—'}</b>`
                : c.key === 'detail' ? html`<span class="lb-detail">${r.detail || '—'}</span>`
                : html`<${Badge} status=${r.ok ? 'ok' : 'error'} dot>${r.ok ? 'ok' : 'denied'}<//>`} />
          <//>
          <p class="lb-note">Backend gap flagged for eris: audit ring occupancy/capacity and
            actor/IP are not returned, so coverage and who acted cannot be shown.</p>`}
      <//>`;
    }

    function LogExport() {
      const [provider, setProvider] = useState(''); const [model, setModel] = useState('');
      const [errors, setErrors] = useState(false); const [format, setFormat] = useState('csv');
      const [busy, setBusy] = useState(false);
      const qs = () => { const p = [];
        if (provider.trim()) p.push('provider=' + encodeURIComponent(provider.trim()));
        if (model.trim()) p.push('model=' + encodeURIComponent(model.trim()));
        if (errors) p.push('errors=true'); return p.join('&'); };
      const load = useLoad(() => readLogs({ limit: 50, qs: qs() }), [provider, model, errors]);
      const rows = arr(load.data && load.data.logs).map(obj);
      async function download() {
        setBusy(true);
        try {
          const url = '/v1/logs/export?limit=1000&format=' + format + (qs() ? '&' + qs() : '') + '&durable=1';
          const r = await fetch(url, { headers: { authorization: 'Bearer ' + (localStorage.getItem('omniroute_session') || '') } });
          if (!r.ok) { toast('Export failed: HTTP ' + r.status, false); return; }
          const a = document.createElement('a');
          a.href = URL.createObjectURL(await r.blob());
          a.download = 'omniroute-requests.' + format; a.click(); URL.revokeObjectURL(a.href);
          toast('Export downloaded');
        } catch (e) { toast('Export failed', false); } finally { setBusy(false); }
      }
      return html`<${Shell} title="Log export" sub="Filter request history and download it"
        actions=${html`<${Button} variant="primary" icon="download" onClick=${download}
          disabled=${busy}>${busy ? 'Downloading…' : 'Download'}<//>`}>
        <${Toolbar} label="Export filters" standalone wrap>
          <${Field} id="lb-ex-provider" label="Provider">
            <input class="ui-input" id="lb-ex-provider" placeholder="(any)" value=${provider}
              onInput=${(e) => setProvider(e.currentTarget.value)} /><//>
          <${Field} id="lb-ex-model" label="Model contains">
            <input class="ui-input" id="lb-ex-model" placeholder="(any)" value=${model}
              onInput=${(e) => setModel(e.currentTarget.value)} /><//>
          <${SwitchField} id="lb-ex-errors" label="Errors only" checked=${errors} onChange=${setErrors} />
          <${Field} id="lb-ex-format" label="Format">
            <select class="ui-select" id="lb-ex-format" value=${format}
              onChange=${(e) => setFormat(e.currentTarget.value)}>
              <option value="csv">CSV</option><option value="json">JSON</option>
            </select><//>
          <${Spacer} />
          <span class="ui-small ui-muted" role="status">${load.loading ? 'Loading preview…'
            : rows.length + ' rows preview (limit 50) · source: ' + ((load.data && load.data.source) || '—')
              + ' · export limit 1000, durable history'}</span>
        <//>
        ${load.error ? html`<${ErrorBox} message=${load.error} onRetry=${load.reload} />`
        : load.loading && !load.data ? html`<${Skeleton} rows=${6} label="Loading log preview" />`
        : html`<${Card} title="Preview" sub="Same filters as the download">
            <${DataTable} caption="Log export preview" wrapLabel="Log export preview, scrollable"
              cols=${[{ key: 'ts', label: 'Time' }, { key: 'model', label: 'Model' },
                { key: 'provider', label: 'Provider' }, { key: 'account', label: 'Account' },
                { key: 'requester', label: 'API key' }, { key: 'endpoint', label: 'Endpoint' },
                { key: 'status', label: 'Status' }, { key: 'tok', label: 'In / out', align: 'right' },
                { key: 'saved', label: 'Saved', align: 'right' }, { key: 'ms', label: 'Latency', align: 'right' }]}
              rows=${rows} rowKey=${(r, i) => (r.ts_ms || '') + '-' + i}
              empty=${html`<${Empty} icon="cloud_upload" title="No rows match"
                text="Loosen the filters to preview exportable requests." />`}
              render=${(r, c) => c.key === 'ts' ? when(r.ts_ms)
                : c.key === 'status' ? statusBadge(r.status)
                : c.key === 'tok' ? fmtCompact(r.prompt_tokens) + ' / ' + fmtCompact(r.completion_tokens)
                : c.key === 'saved' ? fmtCompact(r.tokens_saved)
                : c.key === 'ms' ? (N(r.latency_ms) ? fmtExact(r.latency_ms) + ' ms' : '—')
                : (r[c.key] || '—')} />
          <//>`}
      <//>`;
    }

    function Translator() {
      const [model, setModel] = useState(''); const [prompt, setPrompt] = useState('ping');
      const [maxTokens, setMaxTokens] = useState('16'); const [busy, setBusy] = useState(false);
      const [out, setOut] = useState(null);
      const load = useLoad(async () => arr(obj(await api('/v1/models')).data).map(obj));
      const models = arr(load.data);
      useEffect(() => { if (!model && models.length) setModel(models[0].id || ''); }, [models.length]);
      const formats = [
        ['Anthropic Messages', 'POST /v1/messages'],
        ['OpenAI Chat Completions', 'POST /v1/chat/completions'],
        ['Gemini generateContent', 'POST /v1beta/models/{model}:generateContent'],
        ['OpenAI Responses', 'POST /v1/responses'],
      ];
      async function probe() {
        if (!model || busy) return; setBusy(true); setOut(null);
        const t0 = performance.now();
        try {
          const r = await fetch('/v1/messages', { method: 'POST',
            headers: { 'content-type': 'application/json',
              authorization: 'Bearer ' + (localStorage.getItem('omniroute_session') || '') },
            body: JSON.stringify({ model, max_tokens: Math.max(1, N(maxTokens) || 16),
              messages: [{ role: 'user', content: prompt || 'ping' }] }) });
          const text = await r.text();
          let shown = text; try { shown = pretty(JSON.parse(text)); } catch (e) {}
          setOut({ status: r.status, ms: Math.round(performance.now() - t0),
            text: shown.slice(0, 4000) });
        } catch (e) { setOut({ status: 0, ms: Math.round(performance.now() - t0), text: String(e) }); }
        finally { setBusy(false); }
      }
      return html`<${Shell} title="Translator"
        sub="The gateway translates between wire formats automatically"
        actions=${html`<${Button} variant="primary" icon="send" onClick=${probe}
          disabled=${busy || !model}>${busy ? 'Probing…' : 'Send probe'}<//>`}>
        <div class="lb-grid">
          <${Card} title="Format matrix" sub="Every inbound format can reach every provider format">
            <${DataTable} caption="Translation matrix" wrapLabel="Translation matrix, scrollable"
              cols=${[{ key: 'in', label: 'Inbound' }, { key: 'ep', label: 'Endpoint' },
                { key: 'out', label: 'Outbound' }]}
              rows=${formats.map(([n, ep]) => ({ n, ep }))} rowKey=${(r) => r.ep}
              empty=${html`<${Empty} text="No formats." />`}
              render=${(r, c) => c.key === 'in' ? r.n
                : c.key === 'ep' ? html`<code class="lb-mono">${r.ep}</code>`
                : html`<${Badge} status="ok" dot>anthropic · openai · gemini · responses<//>`} />
          <//>
          <${Card} title="Live conversion check" sub="Sends a Claude-shaped request through the gateway (real provider call)">
            ${load.error ? html`<${ErrorBox} message=${load.error} onRetry=${load.reload} />`
            : load.loading && !load.data ? html`<${Skeleton} rows=${4} label="Loading models" />`
            : html`<div class="lb-form">
                <${Field} id="lb-tr-model" label="Model">
                  <select class="ui-select" id="lb-tr-model" value=${model}
                    onChange=${(e) => setModel(e.currentTarget.value)}>
                    ${models.map((m) => html`<option key=${m.id} value=${m.id}>${m.id}</option>`)}
                  </select><//>
                <${Field} id="lb-tr-prompt" label="Prompt">
                  <input class="ui-input" id="lb-tr-prompt" value=${prompt}
                    onInput=${(e) => setPrompt(e.currentTarget.value)} /><//>
                <${Field} id="lb-tr-max" label="Max tokens" help="Small on purpose — this is a probe, not a completion.">
                  <input class="ui-input" id="lb-tr-max" type="number" min="1" max="1024"
                    value=${maxTokens} onInput=${(e) => setMaxTokens(e.currentTarget.value)} /><//>
                ${out ? html`<div>
                  <p class="ui-small" role="status">${statusBadge(out.status)}
                    <span class="ui-muted"> ${out.ms} ms · POST /v1/messages · model ${model}</span></p>
                  <pre class="lb-pre" tabindex="0" role="region" aria-label="Probe response">${out.text}</pre>
                  <${Button} variant="ghost" icon="content_copy"
                    onClick=${() => copyText(out.text, 'Response copied')}>Copy response<//>
                </div>` : html`<p class="lb-note">No probe sent yet. Response, status and latency appear here.</p>`}
              </div>`}
          <//>
        </div>
      <//>`;
    }

    function Batch() {
      const [provider, setProvider] = useState('openai'); const [batchId, setBatchId] = useState('');
      const [fileId, setFileId] = useState(''); const [endpoint, setEndpoint] = useState('/v1/chat/completions');
      const [window_, setWindow] = useState('24h'); const [busy, setBusy] = useState('');
      const [list, setList] = useState(null); const [detail, setDetail] = useState(null);
      const [err, setErr] = useState(null);
      const headers = () => ({ 'x-omniroute-provider': provider.trim() });
      async function call(kind) {
        if (!provider.trim() || busy) { setErr('Provider is required — batches are routed by the x-omniroute-provider header.'); return; }
        setBusy(kind); setErr(null);
        try {
          if (kind === 'list') {
            const v = obj(await apiDetailed('/v1/batches', { headers: headers() }));
            setList(arr(v.data).map(obj));
          } else if (kind === 'get') {
            if (!batchId.trim()) { setErr('Enter a batch id.'); return; }
            setDetail(obj(await apiDetailed('/v1/batches/' + encodeURIComponent(batchId.trim()),
              { headers: headers() })));
          } else {
            if (!fileId.trim()) { setErr('Enter an input file id (upload one on Batch files).'); return; }
            const v = obj(await apiDetailed('/v1/batches', { method: 'POST',
              headers: { ...headers(), 'content-type': 'application/json' },
              body: JSON.stringify({ input_file_id: fileId.trim(), endpoint,
                completion_window: window_ }) }));
            setDetail(v); if (v.id) setBatchId(v.id);
            toast('Batch created');
          }
        } catch (e) { setErr((e && e.message) || String(e)); }
        finally { setBusy(''); }
      }
      const counts = (b) => { const c = obj(b.request_counts);
        return [c.completed, c.failed, c.total].some((v) => v != null)
          ? fmtExact(c.completed) + ' done · ' + fmtExact(c.failed) + ' failed · ' + fmtExact(c.total) + ' total' : '—'; };
      return html`<${Shell} title="Batch" sub="Batch API passthrough — provider chosen via the x-omniroute-provider header"
        actions=${html`<${Button} variant="primary" icon="refresh" onClick=${() => call('list')}
          disabled=${!!busy}>${busy === 'list' ? 'Listing…' : 'List batches'}<//>`}>
        ${err ? html`<${ErrorBox} message=${err} />` : null}
        <div class="lb-grid">
          <${Card} title="Provider & lookup" sub="Every batch call is scoped to one provider account">
            <div class="lb-form">
              <${Field} id="lb-bt-provider" label="Provider" help="Sent as x-omniroute-provider; required by the backend.">
                <input class="ui-input" id="lb-bt-provider" value=${provider} spellcheck="false"
                  onInput=${(e) => setProvider(e.currentTarget.value)} /><//>
              <${Field} id="lb-bt-id" label="Batch id">
                <input class="ui-input" id="lb-bt-id" placeholder="batch_…" value=${batchId} spellcheck="false"
                  onInput=${(e) => setBatchId(e.currentTarget.value)} /><//>
              <div><${Button} variant="ghost" icon="search" onClick=${() => call('get')}
                disabled=${!!busy}>${busy === 'get' ? 'Fetching…' : 'Fetch status'}<//></div>
            </div>
          <//>
          <${Card} title="Create batch" sub="POST /v1/batches with an uploaded input file">
            <div class="lb-form">
              <${Field} id="lb-bt-file" label="Input file id" help="From Batch files upload (purpose=batch).">
                <input class="ui-input" id="lb-bt-file" placeholder="file-…" value=${fileId} spellcheck="false"
                  onInput=${(e) => setFileId(e.currentTarget.value)} /><//>
              <${Field} id="lb-bt-endpoint" label="Endpoint">
                <select class="ui-select" id="lb-bt-endpoint" value=${endpoint}
                  onChange=${(e) => setEndpoint(e.currentTarget.value)}>
                  <option value="/v1/chat/completions">/v1/chat/completions</option>
                  <option value="/v1/embeddings">/v1/embeddings</option>
                  <option value="/v1/responses">/v1/responses</option>
                </select><//>
              <${Field} id="lb-bt-window" label="Completion window">
                <input class="ui-input" id="lb-bt-window" value=${window_}
                  onInput=${(e) => setWindow(e.currentTarget.value)} /><//>
              <div><${Button} variant="ghost" icon="add" onClick=${() => call('create')}
                disabled=${!!busy}>${busy === 'create' ? 'Creating…' : 'Create batch'}<//></div>
            </div>
          <//>
        </div>
        <${Card} title="Batches" sub=${list ? list.length + ' returned by ' + provider : 'List batches to load them'}>
          ${list == null ? html`<${Empty} icon="view_list" title="Not loaded"
              text="Choose a provider and list its batches." />`
          : html`<${DataTable} caption="Batches" wrapLabel="Batches, scrollable"
              cols=${[{ key: 'id', label: 'Batch' }, { key: 'status', label: 'Status' },
                { key: 'counts', label: 'Requests' }, { key: 'created', label: 'Created' },
                { key: 'files', label: 'Files' }]}
              rows=${list} rowKey=${(r, i) => r.id || i}
              empty=${html`<${Empty} icon="view_list" title="No batches"
                text="This provider account has no batches." />`}
              render=${(r, c) => c.key === 'id' ? html`<button type="button" class="ui-btn ghost sm"
                    onClick=${() => { setBatchId(r.id || ''); setDetail(r); }}>${r.id || '—'}</button>`
                : c.key === 'status' ? html`<${Badge} status=${r.status === 'completed' ? 'ok'
                    : r.status === 'failed' || r.status === 'expired' ? 'error' : 'pending'} dot>${r.status || '—'}<//>`
                : c.key === 'counts' ? counts(r)
                : c.key === 'created' ? whenS(r.created_at)
                : html`<span class="lb-detail">${[r.input_file_id, r.output_file_id, r.error_file_id]
                    .filter(Boolean).join(' → ') || '—'}</span>`} />`}
        <//>
        ${detail ? html`<${Card} title=${'Batch ' + (detail.id || '')}
            sub=${(detail.status || '') + ' · ' + counts(detail)}
            actions=${html`<${Button} variant="ghost" icon="content_copy"
              onClick=${() => copyText(pretty(detail), 'Batch JSON copied')}>Copy JSON<//>`}>
            <pre class="lb-pre" tabindex="0" role="region" aria-label="Batch detail">${pretty(detail)}</pre>
          <//>` : null}
      <//>`;
    }

    function BatchFiles() {
      const [provider, setProvider] = useState('openai'); const [purpose, setPurpose] = useState('batch');
      const [file, setFile] = useState(null); const [busy, setBusy] = useState(false);
      const [result, setResult] = useState(null); const [err, setErr] = useState(null);
      const curl = 'curl ' + location.origin + '/v1/files \\\n'
        + '  -H "Authorization: Bearer $OMNIROUTE_KEY" \\\n'
        + '  -H "x-omniroute-provider: ' + (provider.trim() || 'openai') + '" \\\n'
        + '  -F purpose=' + purpose + ' \\\n  -F file=@input.jsonl';
      async function upload() {
        if (!provider.trim() || !file || busy) {
          setErr(!file ? 'Choose a file to upload.' : 'Provider is required.'); return; }
        setBusy(true); setErr(null); setResult(null);
        try {
          const fd = new FormData(); fd.append('purpose', purpose); fd.append('file', file);
          const v = obj(await apiDetailed('/v1/files', { method: 'POST',
            headers: { 'x-omniroute-provider': provider.trim() }, body: fd }));
          setResult(v); toast('File uploaded');
        } catch (e) { setErr((e && e.message) || String(e)); }
        finally { setBusy(false); }
      }
      return html`<${Shell} title="Batch files"
        sub="OpenAI-compatible Files API passthrough for batch inputs"
        actions=${html`<${Button} variant="primary" icon="upload" onClick=${upload}
          disabled=${busy || !file}>${busy ? 'Uploading…' : 'Upload file'}<//>`}>
        ${err ? html`<${ErrorBox} message=${err} />` : null}
        <div class="lb-grid">
          <${Card} title="Upload" sub="Proxied straight to the chosen provider — contents leave this gateway">
            <div class="lb-form">
              <${Field} id="lb-bf-provider" label="Provider" help="Sent as x-omniroute-provider.">
                <input class="ui-input" id="lb-bf-provider" value=${provider} spellcheck="false"
                  onInput=${(e) => setProvider(e.currentTarget.value)} /><//>
              <${Field} id="lb-bf-purpose" label="Purpose">
                <select class="ui-select" id="lb-bf-purpose" value=${purpose}
                  onChange=${(e) => setPurpose(e.currentTarget.value)}>
                  <option value="batch">batch</option><option value="fine-tune">fine-tune</option>
                  <option value="assistants">assistants</option><option value="vision">vision</option>
                </select><//>
              <${Field} id="lb-bf-file" label="File" help="JSONL for batch inputs. No local registry is kept.">
                <input class="ui-input" id="lb-bf-file" type="file"
                  onChange=${(e) => setFile(e.currentTarget.files && e.currentTarget.files[0] || null)} /><//>
              ${file ? html`<p class="lb-note" role="status">${file.name} · ${fmtExact(file.size)} bytes
                → ${provider.trim() || '—'} (${purpose})</p>` : null}
            </div>
          <//>
          <${Card} title="Result" sub="Returned file object from the provider"
            actions=${result ? html`<${Button} variant="ghost" icon="content_copy"
              onClick=${() => copyText(pretty(result), 'File JSON copied')}>Copy JSON<//>` : null}>
            ${result ? html`<div>
                <div class="lb-kpis">
                  <${Kpi} icon="description" label="File id" value=${result.id || '—'} sub=${result.filename || ''} />
                  <${Kpi} icon="info" label="Status" value=${result.status || '—'} sub=${result.purpose || purpose} />
                  <${Kpi} icon="storage" label="Bytes" value=${fmtCompact(result.bytes)} title=${fmtExact(result.bytes)} sub="upstream-reported" />
                  <${Kpi} icon="schedule" label="Created" value=${whenS(result.created_at)} sub="provider clock" />
                </div>
                <pre class="lb-pre" tabindex="0" role="region" aria-label="Upload result">${pretty(result)}</pre>
                <p class="lb-note">Use this file id as input_file_id on the Batch page.</p>
              </div>`
            : html`<${Empty} icon="folder" title="Nothing uploaded yet"
                text="The gateway keeps no local file registry, so there is no list to show — query the provider for file status." />`}
          <//>
        </div>
        <${Card} title="Example" sub="Same call from a terminal"
          actions=${html`<${Button} variant="ghost" icon="content_copy"
            onClick=${() => copyText(curl, 'Curl example copied')}>Copy curl<//>`}>
          <pre class="lb-pre" tabindex="0" role="region" aria-label="Curl example">${curl}</pre>
        <//>
      <//>`;
    }

    const App = { audit: Audit, logexport: LogExport, translator: Translator,
      batch: Batch, batchfiles: BatchFiles }[kind];
    render(html`<${App} />`, host);
  }

  const page = (kind, title) => ({
    title,
    body() { return '<div id="lb-' + kind + '-root"><div class="ui-page">'
      + '<div class="ui-skel" style="height:22px;width:40%"></div></div></div>'; },
    after() { const host = document.getElementById('lb-' + kind + '-root');
      if (host) mount(kind, host); },
  });
  const reg = (id, p) => { if (typeof window.registerPage === 'function') window.registerPage(id, p);
    else if (typeof PAGES !== 'undefined') PAGES[id] = p; };
  reg('audit', page('audit', 'Audit Log'));
  reg('logexport', page('logexport', 'Log Export'));
  reg('translator', page('translator', 'Translator'));
  reg('batch', page('batch', 'Batch'));
  reg('batchfiles', page('batchfiles', 'Batch Files'));
})();
