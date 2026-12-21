// pages/settings.js — Settings, system and appearance pages.
// Settings document: GET /v1/settings/document, PATCH /v1/settings.
(function () {
  'use strict';

  const CSS = `
#st-page { padding: 0 0 var(--sp-6); max-width: none; }
/* main#page overflow-x:auto would make it the sticky scroll box and
   defeat the save bar; settings content is checked for overflow itself. */
main#page:has(#st-page) { overflow-x: visible; }
/* display:contents so the sticky toolbar's containing block is the
   full-height page, not its own 48px wrapper. */
#st-bar { display: contents; }
#st-toolbar { position: sticky; top: 63px; z-index: 6; overflow: visible; flex-wrap: wrap;
  background: var(--color-card, var(--color-surface)); box-shadow: 0 6px 18px rgba(0,0,0,.18); }
@media (max-width: 760px) { #st-toolbar { top: 53px; } }
.st-row { scroll-margin-top: 150px; }
.st-badge { font-size: 10.5px; letter-spacing: .02em; border: 1px solid var(--color-border);
  border-radius: 999px; padding: 1px 7px; white-space: nowrap; color: var(--color-text-muted); }
.st-badge-saved { color: var(--color-primary); border-color: var(--color-primary); }
.st-src-row { display: grid; grid-template-columns: minmax(150px,1fr) auto auto; gap: var(--sp-3);
  align-items: center; padding: 9px var(--sp-3); border-bottom: 1px solid var(--color-border); }
.st-src-row:last-child { border-bottom: 0; }
@media (max-width: 720px) { .st-src-row { grid-template-columns: 1fr auto; }
  .st-src-row .ui-btn { grid-column: 1 / -1; justify-self: start; } }
#st-page [aria-invalid="true"] { outline: 2px solid var(--ui-err, #ef4444); outline-offset: 1px; }
.st-ro-val { font-size: 13px; font-weight: 600; font-variant-numeric: tabular-nums; text-align: right; }
.st-dirty { font-variant-numeric: tabular-nums; }
.st-sec { margin-bottom: var(--sp-3); }
.st-sec .ui-card-head { display: flex; align-items: baseline; gap: var(--sp-2); }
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

  // Mirrors router::combo::STRATEGIES plus the smart aliases.
  const STRATEGIES = ['priority', 'round-robin', 'fill-first', 'weighted', 'random', 'least-used', 'p2c', 'cost-optimized', 'context-optimized', 'lkgp', 'auto', 'smart', 'decision', 'cache-optimized', 'quota-weighted', 'reset-aware'];
  const SELECTION_MODES = ['smart', 'headroom', 'round-robin'];
  const SELECTION_LABELS = { smart: 'smart (recommended)', headroom: 'headroom — most quota left', 'round-robin': 'round-robin — rotate accounts' };
  const THINKING_MODES = ['passthrough', 'auto', 'custom', 'adaptive'];
  // auto and adaptive do the same thing in the gateway today: both
  // strip the client's thinking settings. Say so instead of
  // promising a picked budget / difficulty scaling that never happens.
  const THINKING_LABELS = {
    passthrough: 'passthrough — client setting unchanged',
    auto: 'auto — remove client thinking settings (same as adaptive)',
    custom: 'custom — fixed budget below',
    adaptive: 'adaptive — remove client thinking settings (same as auto)',
  };

  const SECTIONS = [
    {
      // The preserve-system-prompt toggle lives on Compression only
      // (duplicate-settings rule); it is not re-exposed here.
      id: 'cache', title: 'Prompt cache', path: 'prompt_cache',
      fields: [
        { key: 'strip_historical_reasoning', label: 'Strip historical reasoning', type: 'bool', help: 'Drops old thinking blocks from the prompt.' },
        { key: 'cache_tool_definitions', label: 'Cache tool definitions', type: 'bool', help: 'Sorts tool definitions. Rewrites the request body.' },
        { key: 'cache_system_prompts', label: 'Cache system prompts', type: 'bool', help: 'Adds a cache marker to the system block.' },
      ],
    },
    {
      id: 'timeouts', title: 'Upstream timeouts', path: 'provider_defaults',
      fields: [
        { key: 'request_timeout_ms', label: 'Request timeout', type: 'int', unit: 'ms', min: 1000, max: 3600000, help: 'Total time for one upstream request.' },
        { key: 'connect_timeout_ms', label: 'Connect timeout', type: 'int', unit: 'ms', min: 1000, max: 600000, help: 'Time allowed to connect.' },
        { key: 'stream_idle_timeout_ms', label: 'Stream idle timeout', type: 'int', unit: 'ms', min: 1000, max: 3600000, help: 'Stop a stream that sends nothing for this long.' },
        { key: 'heartbeat_ms', label: 'Heartbeat', type: 'int', unit: 'ms', min: 1000, max: 300000, help: 'Keep-alive interval for idle streams.' },
      ],
    },
    {
      id: 'routing', title: 'Routing defaults', path: 'proxy_defaults',
      fields: [
        { key: 'default_strategy', label: 'Default strategy', type: 'select', options: STRATEGIES, help: 'Used when a combo names no strategy.' },
        { key: 'sticky_session_window_seconds', label: 'Sticky session window', type: 'int', unit: 's', zeroMeansOff: true, min: 0, max: 86400, help: 'How long a session stays pinned to the account it started on. 0 means no routing override; account-selection affinity still applies.' },
        { key: 'egress_proxy_url', label: 'Egress proxy URL', type: 'text', nullable: true, placeholder: 'http://host:port or socks5://host:port', help: 'Outbound proxy for upstream traffic. A saved password is shown masked (****); leave the masked value as-is to keep it, clear the field to remove the proxy.' },
      ],
    },
    {
      // cache_groups / provider_modes are maps with no scalar control here;
      // sectionHtml shows read-only counts and where each is edited.
      id: 'selection', title: 'Account selection', path: 'selection',
      fields: [
        { key: 'mode', label: 'Selection mode', type: 'select', options: SELECTION_MODES, optionLabels: SELECTION_LABELS, help: 'Smart keeps a conversation on one account; new ones spread by quota left.' },
        { key: 'affinity_ttl_seconds', label: 'Affinity pin lifetime', type: 'int', unit: 's', zeroMeansOff: true, min: 0, max: 86400, help: 'How long a conversation stays pinned to its account. 0 disables affinity.' },
        { key: 'break_headroom_threshold', label: 'Break pin below headroom', type: 'float', min: 0, max: 1, step: 0.01, help: 'Move off the pinned account below this quota left (0-1).' },
        { key: 'hysteresis', label: 'Challenger margin', type: 'float', min: 0, max: 5, step: 0.05, help: 'Extra score another account needs to take over.' },
      ],
    },
    {
      id: 'logs', title: 'Log retention', path: 'log_retention',
      fields: [
        { key: 'max_age_days', label: 'Keep for', type: 'int', unit: 'days', min: 1, max: 365, help: 'Older entries are deleted.' },
        { key: 'max_entries', label: 'Maximum entries', type: 'int', unit: 'rows', min: 100, max: 1000000, help: 'Oldest entries are deleted past this count.' },
      ],
    },
    {
      id: 'runtime', title: 'Runtime limits', path: 'runtime_limits',
      fields: [
        { key: 'rate_rpm', label: 'Requests per minute', type: 'int', unit: '/min', min: 1, max: 100000, help: 'Extra requests queue.' },
        { key: 'rate_min_interval_ms', label: 'Minimum interval between requests', type: 'int', unit: 'ms', min: 0, max: 60000, help: '0 means no forced spacing.' },
        { key: 'rate_concurrent_requests', label: 'Concurrent requests', type: 'int', unit: 'req', min: 1, max: 10000, help: 'The rest queue.' },
        { key: 'rate_max_wait_ms', label: 'Max queue wait', type: 'int', unit: 'ms', min: 0, max: 600000, help: '0 means refuse at once when full.' },
        { key: 'thinking_mode', label: 'Thinking mode', type: 'select', options: THINKING_MODES, optionLabels: THINKING_LABELS, help: 'Used when the client does not set one.' },
        { key: 'thinking_budget', label: 'Thinking budget', type: 'int', unit: 'tok', min: 0, max: 1000000, placeholder: 'none', help: 'Custom mode only. Empty or 0 means custom changes nothing.' },
        { key: 'stream_readiness_timeout_ms', label: 'Stream readiness timeout', type: 'int', unit: 'ms', min: 0, max: 3600000, help: 'Time to first token. Must not exceed the max below.' },
        { key: 'stream_readiness_max_timeout_ms', label: 'Stream readiness max', type: 'int', unit: 'ms', min: 0, max: 3600000, help: 'Highest readiness timeout on retries. 0 means no ceiling.' },
        { key: 'disconnect_grace_ms', label: 'Disconnect grace', type: 'int', unit: 'ms', min: 0, max: 600000, help: 'Keep an upstream stream alive this long after the client disconnects.' },
      ],
    },
    {
      id: 'account-keys', title: 'Account keys', path: 'security',
      fields: [
        { key: 'show_full_api_keys', label: 'Show full API keys', type: 'bool', help: 'Full keys are shown only to your logged-in dashboard session.' },
      ],
    },
    {
      id: 'ui', title: 'Dashboard', path: 'ui',
      fields: [
        { key: 'log_page_size', label: 'Log page size', type: 'select', numeric: true, options: ['25', '50', '100', '200'] },
        { key: 'show_token_breakdown', label: 'Show token breakdown', type: 'bool', help: 'Input, output and cached counts in log tables.' },
        { key: 'default_combo', label: 'Default combo', type: 'text', nullable: true, placeholder: 'combo name', help: 'Opens first in the playground.' },
      ],
    },
  ];

  const state = { loading: true, error: null, doc: null, draft: null, saving: false, catalog: null, catalogError: null, catalogBusy: false,
    comboIds: null, comboError: null, unfreezeArm: null, unfreezeBusy: false };
  // Mirrors settings.rs LIVE_GROUPS: a group not in live_groups is
  // inherited (gateway config / live runtime wins) until this page
  // edits it; saving that group freezes the shown values in.
  const LIVE_GROUPS = [
    ['compression_defaults', 'Compression defaults', 'Edited on the Compression page.'],
    ['prompt_cache', 'Prompt cache', ''],
    ['proxy_defaults', 'Routing defaults', ''],
    ['provider_defaults', 'Upstream timeouts', ''],
    ['log_retention', 'Log retention', ''],
    ['runtime_limits', 'Runtime limits', ''],
  ];
  const isLive = (group) => !!(state.doc && Array.isArray(state.doc.live_groups)
    && state.doc.live_groups.includes(group));

  const esc = (s) => String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const icon = (name) => `<span class="material-symbols-outlined" aria-hidden="true">${name}</span>`;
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
    const helpId = 'st-help-' + path.replace(/[^a-z0-9]+/gi, '-');
    const attrs = `data-path="${esc(path)}" data-type="${f.type}"${f.numeric ? ' data-numeric="1"' : ''} aria-label="${esc(f.label)}"${f.help ? ` aria-describedby="${helpId}"` : ''}${inert ? ' disabled aria-disabled="true"' : ''}`;
    if (f.type === 'bool') {
      return `<label class="ui-toggle st-toggle"><input type="checkbox" ${attrs} ${v ? 'checked' : ''}><span></span></label>`;
    }
    if (f.type === 'select') {
      const legacy = v != null && !f.options.includes(String(v))
        ? `<option value="${esc(v)}" selected>${esc(v)} — not available</option>` : '';
      return `<select class="ui-select" ${attrs}>${legacy}${f.options.map((o) => `<option value="${esc(o)}" ${String(v) === o ? 'selected' : ''}>${esc((f.optionLabels || {})[o] || o)}</option>`).join('')}</select>`;
    }
    if (f.type === 'int' || f.type === 'float') {
      const extra = [f.min != null ? `min="${f.min}"` : '', f.max != null ? `max="${f.max}"` : '', f.step ? `step="${f.step}"` : ''].filter(Boolean).join(' ');
      return `<input class="ui-input st-num" type="number" inputmode="numeric" ${extra} ${attrs} value="${v == null ? '' : esc(v)}" placeholder="${esc(f.placeholder || '')}"><span class="st-unit">${esc(f.unit || '')}</span>`;
    }
    const list = path === 'ui.default_combo' && state.comboIds && state.comboIds.length
      ? ' list="st-combo-ids"' : '';
    return `<input class="ui-input" type="text" autocomplete="off" ${attrs}${list} value="${v == null ? '' : esc(v)}" placeholder="${esc(f.placeholder || '')}" spellcheck="false">`;
  }

  function secState(sec, doc) {
    const g = (k) => at(doc, sec.path + '.' + k);
    if (sec.id === 'cache') {
      const on = sec.fields.filter((f) => g(f.key)).length;
      return on + ' of ' + sec.fields.length + ' on';
    }
    if (sec.id === 'timeouts') return 'request ' + fmtMs(g('request_timeout_ms'));
    if (sec.id === 'selection') return g('mode') + ' · pin ' + g('affinity_ttl_seconds') + 's';
    if (sec.id === 'routing') return String(g('default_strategy') || '');
    if (sec.id === 'logs') return g('max_age_days') + ' days · ' + Number(g('max_entries') || 0).toLocaleString() + ' rows';
    if (sec.id === 'runtime') return g('rate_rpm') + '/min · ' + g('rate_concurrent_requests') + ' concurrent · thinking ' + g('thinking_mode');
    if (sec.id === 'account-keys') return g('show_full_api_keys') ? 'full keys shown' : 'masked';
    if (sec.id === 'ui') return g('log_page_size') + ' rows';
    return '';
  }

  function liveBadge(group) {
    if (!LIVE_GROUPS.some(([g]) => g === group)) return '';
    return isLive(group)
      ? '<span class="st-badge st-badge-saved" title="Values saved here win over gateway config">Saved here</span>'
      : '<span class="st-badge" title="Gateway config wins until you edit and save this section">Inherited</span>';
  }

  function selectionReadOnlyRows() {
    const sel = (state.draft && state.draft.selection) || {};
    const groups = sel.cache_groups && typeof sel.cache_groups === 'object' ? sel.cache_groups : {};
    const modes = sel.provider_modes && typeof sel.provider_modes === 'object' ? sel.provider_modes : {};
    const gCount = Object.keys(groups).length;
    const mCount = Object.keys(modes).length;
    const modeList = Object.entries(modes).slice(0, 6)
      .map(([k, v]) => esc(k) + ': ' + esc(v)).join(' · ');
    return `<div class="st-row">
        <div class="st-row-label"><b>Cache groups</b><div class="ui-help">Accounts sharing a group label are treated as one organisation for cache warmth. Edited via the settings API; shown here so the count is never hidden.</div></div>
        <div class="st-row-ctl"><span class="st-ro-val">${gCount} account${gCount === 1 ? '' : 's'} grouped</span></div>
      </div>
      <div class="st-row">
        <div class="st-row-label"><b>Provider selection overrides</b><div class="ui-help">Per-provider selection mode, set on each provider's page. Absent providers inherit the mode above.${modeList ? ' Current: ' + modeList + (mCount > 6 ? ' · +' + (mCount - 6) + ' more' : '') : ''}</div></div>
        <div class="st-row-ctl"><span class="st-ro-val">${mCount} provider${mCount === 1 ? '' : 's'}</span></div>
      </div>`;
  }

  function sectionHtml(sec) {
    const rows = sec.fields.map((f) => {
      const path = sec.path + '.' + f.key;
      const v = at(state.draft, path);
      const off = f.zeroMeansOff && (v === 0 || v === null) ? '<span class="st-off">off</span>' : '';
      const helpId = 'st-help-' + path.replace(/[^a-z0-9]+/gi, '-');
      let help = f.help || '';
      if (path === 'ui.default_combo') {
        help += state.comboError
          ? ' Combo names could not be checked just now, so a typo here will not be caught on save.'
          : ' Must match an existing combo name.';
      }
      return `<div class="st-row">
        <div class="st-row-label"><b>${esc(f.label)}</b>${help ? `<div class="ui-help" id="${helpId}">${esc(help)}</div>` : ''}</div>
        <div class="st-row-ctl">${ctl(f, path, sec.inert)}${off}</div>
      </div>`;
    }).join('') + (sec.id === 'selection' ? selectionReadOnlyRows() : '')
      + (sec.id === 'ui' && state.comboIds && state.comboIds.length
        ? `<datalist id="st-combo-ids">${state.comboIds.map((id) => `<option value="${esc(id)}"></option>`).join('')}</datalist>` : '');
    const inheritedNote = LIVE_GROUPS.some(([g]) => g === sec.path) && !isLive(sec.path)
      ? '<div class="st-ro-note">Inherited: gateway config wins for this section until you edit and save it — saving freezes the values shown here.</div>' : '';
    return `<section class="ui-card st-sec${sec.inert ? ' st-inert' : ''}" data-sec="${esc(sec.id)}">
      <div class="ui-card-head"><h2>${esc(sec.title)}</h2>${liveBadge(sec.path)}<span class="ui-spacer"></span><span class="ui-chip st-state">${esc(secState(sec, state.draft))}</span></div>
      ${inheritedNote}
      <div class="st-rows">${rows}</div>
    </section>`;
  }

  function sourcesHtml() {
    if (!state.doc) return '';
    const dirty = diff().count > 0;
    const rows = LIVE_GROUPS.map(([group, title, note]) => {
      const live = isLive(group);
      const armed = state.unfreezeArm === group;
      const btn = live
        ? `<button class="ui-btn ghost" data-act="unfreeze" data-group="${esc(group)}"
             ${dirty || state.unfreezeBusy ? 'disabled' : ''}
             title="${dirty ? 'Save or revert your changes first' : 'Stop using the values saved here; gateway config wins again'}">${armed ? 'Click again to use gateway config' : 'Use gateway config again'}</button>`
        : '<span class="ui-muted" style="font-size:12px">Nothing to undo</span>';
      return `<div class="st-src-row">
        <div class="st-row-label"><b>${esc(title)}</b><div class="ui-help">${live
          ? 'Saved here: the values on this page win over gateway config.'
          : 'Inherited: gateway config / live runtime wins until this section is edited and saved.'}${note ? ' ' + esc(note) : ''}</div></div>
        ${liveBadge(group)}${btn}
      </div>`;
    }).join('');
    return `<section class="ui-card st-sec" data-sec="sources">
      <div class="ui-card-head"><h2>Where these values come from</h2><span class="ui-spacer"></span>
      <span class="ui-chip st-state">${LIVE_GROUPS.filter(([g]) => isLive(g)).length} saved here · ${LIVE_GROUPS.filter(([g]) => !isLive(g)).length} inherited</span></div>
      <div class="st-rows">${rows}</div>
      ${dirty ? '<div class="st-ro-note">Save or revert your unsaved changes before switching a section back to gateway config.</div>' : ''}
    </section>`;
  }

  function catalogHtml() {
    const c = state.catalog;
    let inner;
    if (state.catalogError) inner = `<div class="ui-error" role="alert">${esc(state.catalogError)}</div>`;
    else if (!c) inner = '<div class="ui-muted">Loading…</div>';
    else {
      const cached = c.cachedAtMs ? new Date(Number(c.cachedAtMs)).toLocaleString() : 'never';
      inner = `<dl class="st-ro">
        <div><dt>Models</dt><dd>${esc(c.models == null ? '—' : c.models)}</dd></div>
        <div><dt>Auto-update</dt><dd>${c.autoUpdate ? 'on' : 'off'}</dd></div>
        <div><dt>TTL</dt><dd>${esc(c.ttlHours == null ? '—' : c.ttlHours + ' h')}</dd></div>
        <div><dt>Cached</dt><dd>${esc(cached)}</dd></div>
      </dl>
      ${c.url ? '<div class="st-ro-note">Source: <code>' + esc(c.url) + '</code></div>' : ''}`;
    }
    return `<section class="ui-card st-sec">
      <div class="ui-card-head"><h2>Model catalog</h2><span class="ui-spacer"></span>
      <button class="ui-btn ghost" data-act="catalog-refresh" ${state.catalogBusy ? 'aria-disabled="true"' : ''}>${icon('refresh')}${state.catalogBusy ? 'Refreshing…' : 'Refresh now'}</button></div>
      <div class="ui-card-body">${inner}</div></section>`;
  }

  async function loadCatalog() {
    try { state.catalog = await api('/v1/model-catalog'); state.catalogError = null; }
    catch (e) { state.catalogError = (e && e.message) || 'Could not read model catalog'; }
    paint();
  }

  async function refreshCatalog() {
    if (state.catalogBusy) return;
    state.catalogBusy = true; paint();
    try {
      const r = await api('/v1/model-catalog/refresh', { method: 'POST' });
      toast(r && r.ok ? 'Catalog refreshed · ' + (r.models || 0) + ' models' : ((r && r.detail) || 'Catalog refresh failed'), !!(r && r.ok));
    } catch (e) { toast((e && e.message) || 'Catalog refresh failed', false); }
    state.catalogBusy = false;
    await loadCatalog();
  }

  function bodyHtml() {
    if (state.loading) return `<div class="ui-card"><div class="ui-card-body ui-muted">Loading…</div></div>`;
    if (state.error) {
      return `<div class="ui-card"><div class="ui-card-body">
        <div class="ui-error">${esc(state.error)}</div>
        <button class="ui-btn ghost" data-act="retry">${icon('refresh')}Try again</button>
      </div></div>`;
    }
    return catalogHtml() + sourcesHtml() + SECTIONS.map(sectionHtml).join('');
  }

  function barHtml() {
    const d = state.doc ? diff() : { count: 0 };
    return `<div class="ui-card ui-toolbar" id="st-toolbar">
      <span class="ui-eyebrow">Settings</span>
      <span class="st-dirty ui-muted">${d.count ? d.count + ' unsaved change' + (d.count === 1 ? '' : 's') : 'No unsaved changes'}</span>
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
          <h1 tabindex="-1">Settings</h1>
          <div class="ui-phead-sub" id="st-sub">Gateway defaults</div>
        </div></div>
        <div id="st-bar">${barHtml()}</div>
        <div id="st-body">${bodyHtml()}</div>
      </div>`;
    },

    async after() {
      const root = document.getElementById('st-page');
      if (!root) return;
      bind(root);
      // Coming back with unsaved edits keeps the draft instead of
      // reloading over it. Revert is the explicit way to discard.
      if (state.doc && diff().count) { paint(); return; }
      if (!state.doc && !state.loading) return;
      await load();
    },
  };

  function captureFocus(root) {
    const el = document.activeElement;
    if (!el || !root || !root.contains(el)) return null;
    const key = el.dataset && el.dataset.path ? '[data-path="' + el.dataset.path + '"]'
      : el.dataset && el.dataset.act ? '[data-act="' + el.dataset.act + '"]'
        + (el.dataset.group ? '[data-group="' + el.dataset.group + '"]' : '')
      : null;
    if (!key) return null;
    let sel = null;
    try { sel = [el.selectionStart, el.selectionEnd]; } catch (e) {}
    return { key, sel };
  }
  function restoreFocus(root, cap) {
    if (!root || !cap) return;
    const el = root.querySelector(cap.key);
    if (el && !el.disabled) {
      el.focus({ preventScroll: true });
      if (cap.sel && cap.sel[0] != null) {
        try { el.setSelectionRange(cap.sel[0], cap.sel[1]); } catch (e) {}
      }
      return;
    }
    // The focused control is gone or disabled (e.g. Save while saving):
    // land on the page heading instead of dropping focus to <body>.
    const h = root.querySelector('h1[tabindex="-1"]') || document.getElementById('st-page');
    if (h && h.focus) h.focus({ preventScroll: true });
  }

  function repaintBar() {
    const bar = document.getElementById('st-bar');
    if (!bar) return;
    const cap = captureFocus(bar);
    bar.innerHTML = barHtml();
    restoreFocus(bar, cap);
  }

  function readField(el) {
    const type = el.dataset.type;
    if (type === 'bool') return el.checked;
    if (el.dataset.numeric) return Number(el.value);
    if (type === 'int' || type === 'float') {
      const raw = el.value.trim();
      if (raw === '') return null;
      const n = Number(raw);
      if (!Number.isFinite(n)) return null;
      return n; // int fields validate whole numbers on save; never round silently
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
      if (el.getAttribute('aria-invalid')) el.removeAttribute('aria-invalid');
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
      if (act === 'unfreeze') unfreeze(btn.dataset.group);
      if (act === 'catalog-refresh' && !state.catalogBusy) refreshCatalog();
    });
  }

  function paint() {
    const page_ = document.getElementById('st-page');
    if (!page_) return;
    const cap = captureFocus(page_);
    // Inner body only: page.body() is host-wrapped with the tab bar, and
    // repainting with it nested a fresh tab row on every paint.
    page_.outerHTML = (page.__hostInnerBody || page.body)();
    const fresh = document.getElementById('st-page');
    if (fresh) { bind(fresh); restoreFocus(fresh, cap); }
  }

  async function unfreeze(group) {
    if (!group || state.unfreezeBusy) return;
    if (diff().count) { toast('Save or revert your changes first', false); return; }
    if (state.unfreezeArm !== group) {
      state.unfreezeArm = group; paint();
      const btn = document.querySelector('[data-act="unfreeze"][data-group="' + group + '"]');
      if (btn) btn.focus({ preventScroll: true });
      return;
    }
    state.unfreezeArm = null;
    state.unfreezeBusy = true; paint();
    try {
      const saved = await apiDetailed('/v1/settings', {
        method: 'PATCH',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ unfreeze_groups: [group] }),
      });
      if (saved && typeof saved === 'object') {
        const keepUi = state.doc && state.doc.ui;
        state.doc = saved;
        if (keepUi) state.doc.ui = keepUi;
        state.draft = JSON.parse(JSON.stringify(state.doc));
      }
      toast('That section now follows gateway config again');
    } catch (e) {
      toast((e && e.message) || 'Could not switch back to gateway config', false);
    } finally {
      state.unfreezeBusy = false;
      paint();
    }
  }

  async function loadCombos() {
    try {
      const r = await api('/v1/combos/managed');
      const list = r && Array.isArray(r.combos) ? r.combos : null;
      if (!list) throw new Error('unexpected combo list');
      // Combo names are the model ids the playground matches
      // default_combo against; managed ids (config:<name> for
      // config combos) never match there.
      state.comboIds = list.map((c) => String((c && (c.name || c.id)) || '')).filter(Boolean);
      state.comboError = null;
    } catch (e) {
      state.comboIds = null;
      state.comboError = (e && e.message) || 'combo list unavailable';
    }
    paint();
  }

  async function load() {
    state.loading = true;
    state.error = null;
    paint();
    try {
      const doc = await api('/v1/settings/document');
      // An error body is an object too; do not render it as settings.
      const missing = SECTIONS.filter((s) => {
        const v = doc && at(doc, s.path);
        return !v || typeof v !== 'object';
      });
      if (missing.length) {
        throw new Error('Could not read settings.');
      }
      state.doc = doc;
      state.draft = JSON.parse(JSON.stringify(state.doc));
      // Dashboard preferences are backend-owned (settings.ui); older
      // browser-local copies migrate up via __backendUi on boot.
      if (window.__backendUi && !window.__backendUi.cache) {
        await window.__backendUi.load().catch(() => null);
      }
      if (window.__backendUi && window.__backendUi.cache) {
        // The document just fetched is fresher than a cache loaded at
        // boot (another tab may have changed prefs since): adopt it
        // instead of overwriting the fresh copy with the stale one.
        // After a first load, the cache carries the migration result.
        if (state.doc.ui && window.__backendUi.adopt) window.__backendUi.adopt(state.doc.ui);
        state.doc.ui = { ...(state.doc.ui || {}), ...window.__backendUi.cache };
        state.draft.ui = JSON.parse(JSON.stringify(state.doc.ui));
      }
      state.loading = false;
    } catch (e) {
      state.loading = false;
      state.error = (e && e.message) || 'Could not read settings';
    }
    paint();
    loadCatalog();
    loadCombos();
  }

  async function save() {
    const d = diff();
    if (!d.count) return;
    // A cleared numeric field is not a value: the gateway would
    // keep the old one and still report success. Name the field
    // and stop here instead. Thinking budget is the one numeric
    // field where empty legitimately clears.
    const invalid = (sec, f, message) => {
      const el = document.querySelector('#st-page [data-path="' + sec.path + '.' + f.key + '"]');
      if (el) {
        el.setAttribute('aria-invalid', 'true');
        el.focus({ preventScroll: false });
        el.scrollIntoView({ block: 'center' });
      }
      toast(message, false);
    };
    for (const sec of SECTIONS) {
      for (const f of sec.fields) {
        if (!(sec.path in d.patch) || !(f.key in d.patch[sec.path])) continue;
        const v = d.patch[sec.path][f.key];
        if ((f.type === 'int' || f.type === 'float') && v == null
            && !(sec.path === 'runtime_limits' && f.key === 'thinking_budget')) {
          invalid(sec, f, f.label + ' needs a number — clearing it does not reset it');
          return;
        }
        if (f.type === 'int' && typeof v === 'number' && !Number.isInteger(v)) {
          invalid(sec, f, f.label + ' must be a whole number — ' + v + ' was not rounded for you');
          return;
        }
        if (typeof v === 'number' && ((f.min != null && v < f.min) || (f.max != null && v > f.max))) {
          invalid(sec, f, f.label + ' must be between ' + f.min + ' and ' + f.max);
          return;
        }
        if (sec.path === 'ui' && f.key === 'default_combo' && v
            && state.comboIds && !state.comboIds.includes(String(v))) {
          invalid(sec, f, 'Default combo "' + v + '" does not match any combo — check the spelling or clear it');
          return;
        }
        if (sec.path === 'proxy_defaults' && f.key === 'egress_proxy_url' && v) {
          let ok = false;
          try { const u = new URL(String(v)); ok = !!u.hostname && /^(https?|socks5h?)$/.test(u.protocol.replace(':', '')); } catch (e) {}
          if (!ok) {
            invalid(sec, f, 'Egress proxy URL must look like http://host:port or socks5://host:port');
            return;
          }
        }
      }
    }
    state.saving = true;
    repaintBar();
    // Freeze the fields while the save is in flight so typing
    // cannot be wiped by the completion repaint.
    document.querySelectorAll('#st-page [data-path]').forEach((el) => { el.disabled = true; });
    try {
      const localPatch = d.patch.ui;
      let saved = await apiDetailed('/v1/settings', {
        method: 'PATCH',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(d.patch),
      });
      if (window.__backendUi && saved && saved.ui && window.__backendUi.adopt) {
        window.__backendUi.adopt(saved.ui);
      }
      const keepUi = (saved && saved.ui) || state.draft.ui;
      state.doc = saved || state.doc;
      state.draft = JSON.parse(JSON.stringify(state.doc));
      state.doc.ui = keepUi;
      state.draft.ui = JSON.parse(JSON.stringify(keepUi || {}));
      const thinkingNoop = at(state.draft, 'runtime_limits.thinking_mode') === 'custom'
        && !(Number(at(state.draft, 'runtime_limits.thinking_budget')) > 0);
      toast((localPatch && Object.keys(d.patch).length === 1
        ? 'Preferences saved' : 'Settings saved')
        + (thinkingNoop ? ' — custom thinking has no budget, so it changes nothing' : ''));
    } catch (e) {
      toast((e && e.message) || 'Save failed', false);
    } finally {
      state.saving = false;
      paint();
    }
  }

  // ── dirty guard ────────────────────────────────────────────────────────
  // General draft lives in module state (survives in-page revisit, not a
  // reload); security drafts register through __omniSecurityDirty. One
  // checker feeds beforeunload, sidebar/host-tab clicks, and shell's
  // palette/language navigation.
  const generalDirty = () => !!(state.doc && state.draft && diff().count);
  window.__omniSettingsDirty = () => generalDirty()
    || (typeof window.__omniSecurityDirty === 'function' && window.__omniSecurityDirty());
  if (!window.__omniDirtyGuardInstalled) {
    window.__omniDirtyGuardInstalled = true;
    window.addEventListener('beforeunload', (e) => {
      if (!window.__omniSettingsDirty()) return;
      e.preventDefault();
      e.returnValue = '';
    });
    let bypass = false;
    document.addEventListener('click', (e) => {
      if (bypass || !window.__omniSettingsDirty()) return;
      const t = e.target && e.target.closest ? e.target : null;
      if (!t) return;
      // Leaving = sidebar nav, breadcrumb, or a settings host tab other
      // than the one already showing the draft. Clicks inside the
      // settings page itself (save/revert/fields) are not leaving.
      const hostTab = t.closest('[data-hosttab]');
      const nav = t.closest('#sidebar-nav a[data-page], .ui-crumbs a, .breadcrumb a');
      const leaving = nav || (hostTab && hostTab.getAttribute('aria-selected') !== 'true');
      if (!leaving) return;
      if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
      e.preventDefault();
      e.stopPropagation();
      const target = leaving;
      const ask = typeof window.__omniConfirmLeave === 'function'
        ? window.__omniConfirmLeave('You have unsaved settings changes. Leave without saving them?')
        : Promise.resolve(window.confirm('You have unsaved settings changes. Leave without saving them?'));
      ask.then((leave) => {
        if (!leave) return;
        bypass = true;
        try { target.click(); } finally { bypass = false; }
      });
    }, true);
  }

  if (typeof window.uiStyle === 'function') window.uiStyle('settings', CSS);
  if (typeof window.registerPage === 'function') window.registerPage('settings', page);
  else if (typeof PAGES !== 'undefined') PAGES.settings = page;
})();

// ── Health / Runtime / Resilience / Security ────────────────────────────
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
.sys-redact{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(320px,100%),1fr));gap:var(--sp-4);margin-top:var(--sp-3)}
.sys-redact-card{border:1px solid var(--color-border);border-radius:var(--r-2);background:var(--color-surface);padding:var(--sp-4);display:grid;gap:var(--sp-4);align-content:start}
.sys-redact-card h3{margin:0;font-size:var(--fs-4)}
.sys-redact-card .sys-note{margin:0;line-height:1.55}
.sys-redact .sys-form{max-width:none}
.sys-checks{display:grid;gap:10px;font-size:var(--fs-3)}
.sys-checks label{border:1px solid var(--color-border);border-radius:var(--r-1);padding:10px 12px;background:var(--color-bg-alt)}
.sys-checks label{display:flex;gap:8px;align-items:flex-start;color:var(--color-text-muted)}
.sys-advanced{margin-top:var(--sp-4);border:1px solid var(--color-border);border-radius:var(--r-2);background:var(--color-surface)}
.sys-advanced>summary{cursor:pointer;padding:var(--sp-3) var(--sp-4);font-size:var(--fs-4);font-weight:650;list-style-position:outside}
.sys-advanced-body{display:grid;gap:var(--sp-4);padding:0 var(--sp-4) var(--sp-4)}
.sys-advanced-body .sys-form{max-width:460px}
.sys-advanced-notes{display:grid;gap:var(--sp-3)}
.sys-advanced-notes .sys-note{margin:0;line-height:1.55}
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

  async function mount(kind, host) {
    let kit, render;
    try { kit = await import('../ui/kit.js'); ({ render } = await import('preact')); }
    catch (e) { host.innerHTML = '<div class="ui-error" role="alert">Could not load the page module. Reload to retry.</div>'; return; }
    const { html, useState, useEffect, PageHeader, Card, Toolbar, Spacer, Search,
      Button, Badge, Kpi, CompactStat, CompactStatSection, DataTable,
      Empty, ErrorBox, Skeleton, Field, SwitchField, Icon,
      fmtCompact, fmtExact, fmtPct } = kit;

    function useLoad(loader) {
      const [st, setSt] = useState({ loading: true, error: null, data: null });
      const [nonce, setNonce] = useState(0);
      useEffect(() => { let alive = true;
        setSt((s) => ({ ...s, loading: true, error: null }));
        loader().then((data) => { if (alive) setSt({ loading: false, error: null, data }); })
          .catch((e) => { if (alive) setSt((s) => ({ loading: false, error: (e && e.message) || String(e), data: s.data })); });
        return () => { alive = false; };
      }, [nonce]);
      return { ...st, reload: () => setNonce((n) => n + 1) };
    }
    // Secondary loads: a failure is named, never folded into empty/zero.
    const secondary = async (label, promise) => {
      try { return { value: await promise, error: null }; }
      catch (e) { return { value: null, error: label + ' failed to load'
        + ((e && e.message) ? ' (' + e.message + ')' : '') + '.' }; }
    };
    const PartError = ({ message, onRetry }) => message ? html`
      <div class="ui-error" role="alert" style="display:flex;gap:8px;align-items:center;flex-wrap:wrap">
        <span>${message} What is shown below may be incomplete — it is not proof that nothing is there.</span>
        ${onRetry ? html`<button type="button" class="ui-btn ghost" onClick=${onRetry}>Try again</button>` : null}
      </div>` : null;
    const Facts = ({ rows }) => html`<dl class="sys-facts">${rows.map(([k, v]) => html`
      <dt key=${k}>${k}</dt><dd key=${k + 'v'}>${v == null || v === '' ? '—' : v}</dd>`)}</dl>`;
    const Shell = ({ title, sub, actions, children }) => html`
      <div class="ui-page sys-page">
        <${PageHeader} title=${title} sub=${sub} actions=${actions} />
        ${children}
      </div>`;

    const whenMs = (ms) => (N(ms) ? new Date(N(ms)).toLocaleString() : '—');
    function StatsDetail({ stats }) {
      const st = obj(stats);
      const routes = arr(st.routes).map(obj);
      const lat = obj(st.latency);
      const circ = obj(st.circuits);
      const cooling = arr(circ.cooling).map(obj);
      const modelCooling = arr(circ.model_cooling).map(obj);
      const reqLog = obj(st.request_log);
      const auditRing = obj(st.audit);
      if (!routes.length && !st.circuits && !st.request_log) return null;
      const occ = (o) => o.entries == null ? '—'
        : fmtExact(o.entries) + ' / ' + fmtExact(o.capacity) +
          (o.occupancy_pct != null ? ' (' + N(o.occupancy_pct).toFixed(1) + '%)' : '');
      return html`
        <div class="sys-grid">
          <div style="grid-column:1/-1;min-width:0">
          <${Card} title="Latency by route"
            sub=${'avg ' + fmtMs(lat.avg_ms) + ' · p50 ' + fmtMs(lat.p50_ms) +
              ' · p95 ' + fmtMs(lat.p95_ms) + ' · p99 ' + fmtMs(lat.p99_ms) +
              ' · max ' + fmtMs(lat.max_ms)}>
            <${DataTable} caption="Latency by route" wrapLabel="Latency by route, scrollable"
              cols=${[{ key: 'route', label: 'Route' },
                { key: 'requests', label: 'Requests', align: 'right' },
                { key: 'errors', label: 'Errors', align: 'right' },
                { key: 'p50', label: 'p50', align: 'right' },
                { key: 'p95', label: 'p95', align: 'right' },
                { key: 'p99', label: 'p99', align: 'right' },
                { key: 'max', label: 'Max', align: 'right' },
                { key: 'last', label: 'Last', align: 'right' }]}
              rows=${routes} rowKey=${(r) => r.route}
              empty=${html`<${Empty} text="No requests yet." />`}
              render=${(r, c) => c.key === 'route' ? html`<code>${r.route || '(unknown)'}</code>`
                : c.key === 'requests' ? fmtExact(r.requests)
                : c.key === 'errors' ? fmtExact(r.errors) + (r.error_rate != null ? ' (' + N(r.error_rate).toFixed(1) + '%)' : '')
                : c.key === 'p50' ? fmtMs(r.p50_latency_ms)
                : c.key === 'p95' ? fmtMs(r.p95_latency_ms)
                : c.key === 'p99' ? fmtMs(r.p99_latency_ms)
                : c.key === 'max' ? fmtMs(r.max_latency_ms)
                : whenMs(r.last_ts_ms)} />
          <//>
          </div>
          <${Card} title="Cooldowns">
            <${Facts} rows=${[
              ['Tracked accounts', fmtExact(circ.tracked_connections)],
              ['In flight', fmtExact(circ.in_flight)],
              ['Cooling accounts', fmtExact(circ.cooling_connections)],
              ['Open breakers', fmtExact(circ.open_breakers)],
              ['Model cooldowns', fmtExact(circ.model_cooldowns)],
              ['Account-model cooldowns', fmtExact(circ.account_model_cooldowns)],
              ['Model bans', fmtExact(circ.model_bans)],
            ]} />
            ${cooling.length ? html`
              <${DataTable} caption="Cooling accounts" wrapLabel="Cooling accounts, scrollable"
                cols=${[{ key: 'provider', label: 'Provider' },
                  { key: 'conn', label: 'Account' },
                  { key: 'cool', label: 'Cooldown left', align: 'right' },
                  { key: 'breaker', label: 'Breaker left', align: 'right' },
                  { key: 'backoff', label: 'Backoff', align: 'right' },
                  { key: 'flight', label: 'In flight', align: 'right' }]}
                rows=${cooling.slice(0, 10)} rowKey=${(r, i) => (r.connection_id || '') + i}
                render=${(r, c) => c.key === 'provider' ? (r.provider || '—')
                  : c.key === 'conn' ? html`<code>${r.connection_id || '—'}</code>`
                  : c.key === 'cool' ? fmtMs(r.cooldown_remaining_ms)
                  : c.key === 'breaker' ? fmtMs(r.breaker_remaining_ms)
                  : c.key === 'backoff' ? fmtExact(r.backoff_level)
                  : fmtExact(r.in_flight)} />
              ${cooling.length > 10 ? html`<p class="sys-note">+ ${fmtExact(cooling.length - 10)} more cooling accounts</p>` : null}` : null}
            ${modelCooling.length ? html`
              <${DataTable} caption="Model cooldowns and bans" wrapLabel="Model cooldowns and bans, scrollable"
                cols=${[{ key: 'provider', label: 'Provider' },
                  { key: 'model', label: 'Model' },
                  { key: 'kind', label: 'Kind' },
                  { key: 'cool', label: 'Left', align: 'right' }]}
                rows=${modelCooling.slice(0, 10)} rowKey=${(r, i) => (r.provider || '') + (r.model || '') + i}
                render=${(r, c) => c.key === 'provider' ? (r.provider || '—')
                  : c.key === 'model' ? (r.model || '—')
                  : c.key === 'kind' ? html`<${Badge} status=${r.kind === 'model-ban' ? 'error' : 'cooldown'} dot>${r.kind || '—'}<//>`
                  : fmtMs(r.cooldown_remaining_ms)} />
              ${modelCooling.length > 10 ? html`<p class="sys-note">+ ${fmtExact(modelCooling.length - 10)} more model cooldowns/bans</p>` : null}` : null}
          <//>
          <${Card} title="History">
            <${Facts} rows=${[
              ['Request log', occ(reqLog)],
              ['Request log oldest', whenMs(reqLog.oldest_ts_ms)],
              ['Request log newest', whenMs(reqLog.newest_ts_ms)],
              ['Audit log', occ(auditRing)],
              ['Audit oldest', whenMs(auditRing.oldest_ts_ms)],
              ['Audit newest', whenMs(auditRing.newest_ts_ms)],
            ]} />
          <//>
        </div>`;
    }

    function Health() {
      const [auto, setAuto] = useState(false);
      const load = useLoad(async () => {
        const probes = await Promise.all(['healthz', 'readyz', 'livez'].map(async (p) => {
          const t0 = performance.now();
          try { const r = await fetch('/' + p);
            return { probe: '/' + p, ok: r.ok, status: r.status, ms: performance.now() - t0 }; }
          catch (e) { return { probe: '/' + p, ok: false, status: 0, ms: performance.now() - t0 }; }
        }));
        const statsR = await secondary('Gateway stats', api('/v1/stats'));
        return { probes, stats: obj(statsR.value), statsError: statsR.error };
      });
      useEffect(() => { if (!auto) return;
        const id = setInterval(load.reload, 15000); return () => clearInterval(id);
      }, [auto]);
      const d = load.data || { probes: [], stats: {} };
      const statsUnknown = !!d.statsError;
      const okCount = d.probes.filter((p) => p.ok).length;
      const failRate = N(d.stats.requests) ? (N(d.stats.failures) / N(d.stats.requests)) * 100 : null;
      return html`<${Shell} title="System health"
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
          <${PartError} message=${d.statsError} onRetry=${load.reload} />
          <div class="sys-kpis">
            <${Kpi} icon="monitor_heart" label="Probes ok" value=${okCount + ' / ' + d.probes.length}
              tone=${okCount === d.probes.length ? null : 'err'} sub="healthz · readyz · livez" />
            <${Kpi} icon="schedule" label="Uptime" value=${statsUnknown ? '—' : fmtDur(d.stats.uptime_s)}
              sub=${statsUnknown ? 'stats unavailable' : 'pid ' + (d.stats.pid ?? '—')} />
            <${Kpi} icon="memory" label="Gateway RSS" value=${statsUnknown ? '—' : fmtKb(d.stats.memory_kb)}
              sub=${statsUnknown ? 'stats unavailable' : 'memory in use'} />
            <${Kpi} icon="error" label="Failure rate" value=${statsUnknown || failRate == null ? '—' : fmtPct(failRate, 2)}
              tone=${!statsUnknown && failRate > 5 ? 'err' : !statsUnknown && failRate > 1 ? 'warn' : null}
              sub=${statsUnknown ? 'stats unavailable' : fmtExact(d.stats.failures) + ' of ' + fmtExact(d.stats.requests) + ' requests'} />
          </div>
          <div class="sys-grid">
            <${Card} title="Probes">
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
          </div>
          ${statsUnknown ? null : html`<${StatsDetail} stats=${d.stats} />`}`}
      <//>`;
    }

    function Runtime() {
      const [every, setEvery] = useState('0');
      const load = useLoad(() => api('/v1/stats')
        .then((stats) => ({ stats: obj(stats) })));
      useEffect(() => { const s = N(every); if (!s) return;
        const id = setInterval(load.reload, s * 1000); return () => clearInterval(id);
      }, [every]);
      const d = load.data || { stats: {} };
      const failRate = N(d.stats.requests) ? (N(d.stats.failures) / N(d.stats.requests)) * 100 : null;
      return html`<${Shell} title="Runtime"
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
            <${Kpi} icon="memory" label="Gateway RSS" value=${fmtKb(d.stats.memory_kb)} sub="memory in use" />
            <${Kpi} icon="dns" label="Providers with keys" value=${fmtExact(d.stats.providers_with_keys)} sub="configured, keyed" />
            <${Kpi} icon="model_training" label="Routable models" value=${fmtExact(d.stats.models)} sub="model ids across providers" />
          </div>
          ${d.stats.routes || d.stats.circuits ? html`
            <div class="sys-grid">
              <${Card} title="Latency & cooldowns">
                <${Facts} rows=${[
                  ['Latency p50 / p95 / p99',
                    fmtMs(obj(d.stats.latency).p50_ms) + ' / ' + fmtMs(obj(d.stats.latency).p95_ms) +
                    ' / ' + fmtMs(obj(d.stats.latency).p99_ms) +
                    ' (' + fmtExact(obj(d.stats.latency).sampled) + ' sampled)'],
                  ['Routes', fmtExact(arr(d.stats.routes).length)],
                  ['In flight', fmtExact(obj(d.stats.circuits).in_flight)],
                  ['Cooling accounts / open breakers',
                    fmtExact(obj(d.stats.circuits).cooling_connections) + ' / ' +
                    fmtExact(obj(d.stats.circuits).open_breakers)],
                  ['Model cooldowns / bans',
                    fmtExact(obj(d.stats.circuits).model_cooldowns) + ' / ' +
                    fmtExact(obj(d.stats.circuits).model_bans)],
                  ['Request log', fmtExact(obj(d.stats.request_log).entries) + ' / ' +
                    fmtExact(obj(d.stats.request_log).capacity)],
                  ['Audit log', fmtExact(obj(d.stats.audit).entries) + ' / ' +
                    fmtExact(obj(d.stats.audit).capacity)],
                ]} />
              <//>
            </div>`
          : null}`}
      <//>`;
    }

    function Resilience() {
      const [q, setQ] = useState('');
      const [onlyCool, setOnlyCool] = useState(false);
      const [sort, setSort] = useState({ key: 'cooldownMs', dir: 'desc' });
      const [busy, setBusy] = useState('');
      const load = useLoad(() => Promise.all([
        api('/v1/quotas'),
        secondary('Account cooldowns', api('/v1/resilience/cooldowns')),
        secondary('Model cooldowns', api('/v1/resilience/model-cooldowns')),
      ]).then(([quotas, cd, mcd]) => ({ quotas: obj(quotas),
        cooldowns: arr(obj(cd.value).cooldowns).map(obj),
        modelCooldowns: arr(obj(mcd.value).modelCooldowns).map(obj),
        cooldownsError: cd.error, modelCooldownsError: mcd.error })));
      const d = load.data || { quotas: {}, cooldowns: [], modelCooldowns: [] };
      const post = (path, body, method) => api(path, { method: method || 'POST',
        headers: { 'content-type': 'application/json' }, body: JSON.stringify(body || {}) });
      const reset = async (scope, label, btn) => {
        if (!window.uiArmConfirm(btn, 'Confirm reset')) return;
        setBusy(label);
        try { const r = obj(await post('/v1/resilience/reset', scope));
          const n = r.cleared ?? r.reset ?? r.count ?? r.resetCount;
          toast(n == null ? 'Cooldown reset completed for ' + label + ' (gateway returned no count)'
            : 'Cooldowns cleared for ' + label + ' (' + fmtExact(n) + ' entries)');
          load.reload();
        } catch (e) { toast((e && e.message) || 'Reset failed', false); }
        setBusy('');
      };
      const all = arr(d.quotas.quotas).map(obj);
      const rows = all.filter((x) => (!onlyCool || N(x.cooldownMs) > 0) &&
        (!q.trim() || String(x.provider || '').toLowerCase().includes(q.trim().toLowerCase())))
        .sort((a, b) => { const k = sort.key;
          const va = k === 'provider' ? String(a.provider || '') : N(a[k]);
          const vb = k === 'provider' ? String(b.provider || '') : N(b[k]);
          return (va < vb ? -1 : va > vb ? 1 : 0) * (sort.dir === 'asc' ? 1 : -1); });
      const cooling = all.filter((x) => N(x.cooldownMs) > 0);
      const inflight = all.reduce((s, x) => s + N(x.concurrent), 0);
      const onSort = (key) => setSort((s) => ({ key, dir: s.key === key && s.dir === 'desc' ? 'asc' : 'desc' }));
      return html`<${Shell} title="Resilience"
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
          <${PartError} message=${d.cooldownsError} onRetry=${load.reload} />
          <${PartError} message=${d.modelCooldownsError} onRetry=${load.reload} />
          <div class="sys-kpis">
            <${Kpi} icon="ac_unit" label="Cooling down" value=${cooling.length}
              tone=${cooling.length ? 'warn' : null} sub=${'of ' + all.length + ' providers'} />
            <${Kpi} icon="hourglass_top" label="In-flight" value=${fmtExact(inflight)} sub="across providers" />
          </div>
          <${Card} title="Provider cooldowns">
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
            <${Card} title="Account cooldowns"
              actions=${html`<${Button} variant="ghost" sm disabled=${!!busy}
                onClick=${(e) => reset({ all: true }, 'everything', e.currentTarget)}>Reset all<//>`}>
              <${DataTable} caption="Account cooldowns" wrapLabel="Account cooldowns, scrollable"
                cols=${[{ key: 'provider', label: 'Provider' }, { key: 'left', label: 'Cooldown', align: 'right' },
                  { key: 'breaker', label: 'Breaker', align: 'right' }, { key: 'backoff', label: 'Backoff', align: 'right' },
                  { key: 'act', label: '' }]}
                rows=${d.cooldowns} rowKey=${(r, i) => (r.provider || '') + (r.connectionId || i)}
                empty=${html`<${Empty} icon="ac_unit" text=${d.cooldownsError
                  ? 'Account cooldowns could not be loaded — this does not mean none are cooling down.'
                  : 'No account is cooling down.'} />`}
                render=${(r, c) => c.key === 'provider' ? r.provider
                  : c.key === 'left' ? (N(r.cooldownRemainingMs) > 0 ? fmtMs(r.cooldownRemainingMs) + ' left' : 'ready')
                  : c.key === 'breaker' ? (N(r.breakerRemainingMs) > 0 ? fmtMs(r.breakerRemainingMs) + ' left' : 'closed')
                  : c.key === 'backoff' ? 'level ' + fmtExact(r.backoffLevel)
                  : html`<${Button} variant="ghost" sm disabled=${!!busy}
                      onClick=${(e) => reset({ provider: r.provider }, r.provider, e.currentTarget)}>Reset<//>`} />
            <//>
            <${Card} title="Model cooldowns">
              <${DataTable} caption="Model cooldowns" wrapLabel="Model cooldowns, scrollable"
                cols=${[{ key: 'model', label: 'Model' }, { key: 'kind', label: 'Kind' },
                  { key: 'left', label: 'Left', align: 'right' }, { key: 'act', label: '' }]}
                rows=${d.modelCooldowns} rowKey=${(r, i) => (r.provider || '') + (r.model || i)}
                empty=${html`<${Empty} icon="ac_unit" text=${d.modelCooldownsError
                  ? 'Model cooldowns could not be loaded — this does not mean none are cooling down.'
                  : 'No model is cooling down.'} />`}
                render=${(r, c) => c.key === 'model' ? (r.provider ? r.provider + '/' : '') + r.model
                  : c.key === 'kind' ? (r.kind || 'cooldown')
                  : c.key === 'left' ? fmtMs(r.cooldownRemainingMs)
                  : html`<${Button} variant="ghost" sm disabled=${!!busy}
                      onClick=${(e) => reset({ provider: r.provider, model: r.model }, r.model, e.currentTarget)}>Reset<//>`} />
            <//>
          </div>
`}
      <//>`;
    }

    function Security() {
      const [cur, setCur] = useState('');
      const [next, setNext] = useState('');
      const [show, setShow] = useState(false);
      const [busy, setBusy] = useState(false);
      const [msg, setMsg] = useState(null);
      const [draft, setDraft] = useState(null);
      const [redactBusy, setRedactBusy] = useState(false);
      const [redactMsg, setRedactMsg] = useState(null);
      const [ovKey, setOvKey] = useState('');
      // Vault password lives only in the DOM input until submit, never in
      // component state; only its length / confirm-match are tracked so
      // buttons can enable. Cleared on every submit attempt.
      const [vaultPassLen, setVaultPassLen] = useState(0);
      const [vaultConfirmOk, setVaultConfirmOk] = useState(false);
      const [vaultConfirmLen, setVaultConfirmLen] = useState(0);
      const [vaultBusy, setVaultBusy] = useState(false);
      const [vaultMsg, setVaultMsg] = useState(null);
      const [vaultLockArm, setVaultLockArm] = useState(false);
      const [corsDraft, setCorsDraft] = useState(null);
      const [corsPassLen, setCorsPassLen] = useState(0);
      const [corsBusy, setCorsBusy] = useState(false);
      const [corsMsg, setCorsMsg] = useState(null);
      const load = useLoad(() => Promise.all([
        api('/v1/auth/me'),
        secondary('Gateway settings', api('/v1/settings')),
        secondary('Secret-redaction settings', api('/v1/security/secret-redaction')),
        secondary('API keys', api('/v1/api-keys')),
        secondary('Settings document (allowed origins)', api('/v1/settings/document')),
      ]).then(([me, settingsR, redactionR, keysR, docR]) => ({
        me: obj(me), settings: obj(settingsR.value),
        redaction: redactionR.value && typeof redactionR.value === 'object' ? redactionR.value : null,
        corsOrigins: arr(obj(obj(docR.value).security).cors_allowed_origins),
        corsUnknown: !!docR.error,
        keys: arr(obj(keysR.value).keys || obj(keysR.value).api_keys || obj(keysR.value).data),
        partErrors: [settingsR.error, redactionR.error, keysR.error, docR.error].filter(Boolean),
      })));
      const d = load.data || { me: {}, settings: {}, redaction: null, corsOrigins: [] };
      const redactReady = !!(d.redaction && typeof d.redaction.enabled === 'boolean'
        && typeof d.redaction.mode === 'string' && d.redaction.categories
        && typeof d.redaction.categories === 'object');
      const counters = obj(d.redaction && d.redaction.counters);
      // Server-owned vault status (#146/#vault-password): never PUT back.
      // Encrypted is selectable when unlocked, or when a password entered
      // here can create/unlock it (needs_passphrase). Older backends omit
      // the new fields, so they keep the environment-key behaviour.
      const vault = obj(d.redaction && d.redaction.vault);
      const vaultUsable = vault.configured === true && vault.locked !== true;
      const vaultNeedsPass = vault.needs_passphrase === true && !vaultUsable;
      // Trust vault_exists when the backend sends it: configured is also
      // true for (invalid) environment key material with no vault file,
      // which is a creation, not an existing locked vault — the confirm
      // field must still show. Older backends omit it; fall back then.
      const vaultExists = typeof vault.vault_exists === 'boolean'
        ? vault.vault_exists : vault.configured === true;
      const vaultCreating = vaultNeedsPass && !vaultExists;
      // Draft edits locally; Save PUTs a partial document (backend merges,
      // counters stay server-owned). Until GET answers with the real
      // contract shape, controls stay disabled — no fake saves (#113).
      const cfg = draft || (redactReady ? {
        enabled: !!d.redaction.enabled, mode: d.redaction.mode || 'vault',
        storage: d.redaction.storage || 'ram', label_style: d.redaction.label_style || 'generic',
        // PUT merges into the current document; sending the TTL back is
        // harmless and keeps the draft a complete picture of the config.
        vault_ttl_hours: Number(d.redaction.vault_ttl_hours) || 24,
        categories: { provider_keys: true, generic: true, passwords: true, pii: false, ...obj(d.redaction.categories) },
        restore_tool_args: d.redaction.restore_tool_args !== false,
        overrides: obj(d.redaction.overrides),
      } : null);
      const setCfg = (patch) => { if (cfg) setDraft({ ...cfg, ...patch }); };
      const redactDirty = !!draft;
      // Saving with encrypted storage while the vault needs a
      // passphrase must create/unlock it first — including when
      // encrypted was already saved but no vault file exists yet.
      // Otherwise Save reported success and created nothing.
      const unlockForSave = vaultNeedsPass && !!cfg && cfg.storage === 'encrypted';
      const vaultPassReady = vaultCreating
        ? vaultPassLen >= 8 && vaultConfirmOk : vaultPassLen > 0;
      function readVaultPass() {
        const el = document.getElementById('sys-vault-pass');
        const cf = document.getElementById('sys-vault-confirm');
        const pass = el ? el.value : '';
        if (el) el.value = '';
        if (cf) cf.value = '';
        setVaultPassLen(0); setVaultConfirmOk(false); setVaultConfirmLen(0);
        return pass;
      }
      function clearVaultPass() {
        const el = document.getElementById('sys-vault-pass');
        const cf = document.getElementById('sys-vault-confirm');
        if (el) el.value = '';
        if (cf) cf.value = '';
        setVaultPassLen(0); setVaultConfirmOk(false); setVaultConfirmLen(0);
        setVaultMsg(null); setVaultLockArm(false);
      }
      function trackVaultPass() {
        const el = document.getElementById('sys-vault-pass');
        const cf = document.getElementById('sys-vault-confirm');
        setVaultPassLen(el ? el.value.length : 0);
        setVaultConfirmLen(cf ? cf.value.length : 0);
        setVaultConfirmOk(!!(el && cf && el.value && el.value === cf.value));
      }
      // Direct fetch, deliberately not api()/apiDetailed(): both treat any
      // 401 as a dead session (login overlay, and api() retries the POST,
      // double-counting a wrong password against the throttle). A wrong
      // vault password is a 401 that must stay inline here.
      async function vaultPost(path, body) {
        const headers = { 'content-type': 'application/json' };
        const r = await fetch(path, { method: 'POST', headers,
          body: JSON.stringify(body || {}) });
        let j = null;
        try { j = await r.json(); } catch (e) { /* empty/plain body */ }
        // Direct fetch bypasses api()'s cache invalidation: without
        // this, load.reload() served the pre-lock/unlock state.
        if (window.__apiCache) window.__apiCache.clear();
        if (r.ok) return j;
        const err = new Error('vault ' + r.status); err.status = r.status;
        throw err;
      }
      async function vaultErrorText(e, action) {
        const st = e && e.status;
        if (st === 401) {
          // Wrong password and an expired session are both 401; only the
          // second should send the operator back to login.
          const me = await fetch('/v1/auth/me')
            .then((x) => x.json()).catch(() => null);
          if (!me || !me.authenticated) return 'Your session has expired — log in again, then retry.';
          return 'Wrong password — the vault is still locked. Try again.';
        }
        if (st === 409) return action === 'lock'
          ? 'This vault was unlocked from the gateway environment, so it can only be locked by restarting the gateway.'
          : 'The vault is already unlocked.';
        if (st === 422) return 'A password cannot open this vault — it was created with a raw key from the gateway environment, or its file is damaged. Restart with that key, or check the vault file.';
        if (st === 429) return 'Too many failed attempts — wait a minute, then try again.';
        if (st === 400) return 'The gateway refused that password — it needs at least 8 characters.';
        return 'The gateway refused (HTTP ' + (st || '?') + '). Nothing was changed.';
      }
      async function unlockVault() {
        if (!vaultNeedsPass || vaultBusy || !vaultPassReady) return;
        const pass = readVaultPass();
        setVaultBusy(true); setVaultMsg(null);
        try {
          await vaultPost('/v1/security/secret-redaction/vault/unlock',
            { passphrase: pass });
          setVaultMsg({ ok: true, text: vaultExists ? 'Vault unlocked.' : 'Vault created and unlocked.' });
          load.reload();
        } catch (e) {
          setVaultMsg({ ok: false, text: await vaultErrorText(e, 'unlock') });
          if (e && e.status === 409) load.reload();
        } finally { setVaultBusy(false); }
      }
      async function lockVault() {
        if (vaultBusy) return;
        if (!vaultLockArm) { setVaultLockArm(true); return; }
        setVaultLockArm(false); setVaultBusy(true); setVaultMsg(null);
        try {
          await vaultPost('/v1/security/secret-redaction/vault/lock', {});
          setVaultMsg({ ok: true, text: 'Vault locked.' });
          load.reload();
        } catch (e) {
          setVaultMsg({ ok: false, text: await vaultErrorText(e, 'lock') });
        } finally { setVaultBusy(false); }
      }
      async function saveRedaction() {
        if (!cfg || redactBusy || vaultBusy) return;
        const ttl = Number(cfg.vault_ttl_hours);
        if (!Number.isInteger(ttl) || ttl < 1 || ttl > 720) {
          setRedactMsg({ ok: false, text: 'Vault entry lifetime must be between 1 and 720 hours.' });
          return;
        }
        if (unlockForSave && !vaultPassReady) {
          setVaultMsg({ ok: false, text: vaultCreating
            ? 'Set a vault password (at least 8 characters, typed twice the same) before saving.'
            : 'Enter the vault password before saving, so the vault can be unlocked first.' });
          return;
        }
        setRedactBusy(true); setRedactMsg(null); setVaultMsg(null);
        let unlocked = false;
        try {
          if (unlockForSave) {
            // Create/unlock first, then switch storage to encrypted; if
            // the password is wrong nothing is saved.
            await vaultPost('/v1/security/secret-redaction/vault/unlock',
              { passphrase: readVaultPass() });
            unlocked = true;
          }
          await apiDetailed('/v1/security/secret-redaction', { method: 'PUT',
            headers: { 'content-type': 'application/json' }, body: JSON.stringify(cfg) });
          setDraft(null);
          clearVaultPass();
          setRedactMsg({ ok: true, text: unlocked
            ? (vaultCreating ? 'Vault created and unlocked; secret redaction saved.'
              : 'Vault unlocked; secret redaction saved.')
            : 'Secret redaction saved.' });
          try { toast('Secret redaction saved'); } catch (e) {}
          load.reload();
        } catch (e) {
          if (unlockForSave && !unlocked) {
            setVaultMsg({ ok: false, text: await vaultErrorText(e, 'unlock') });
            if (e && e.status === 409) load.reload();
          } else {
            setRedactMsg({ ok: false, text: (unlocked
              ? 'Vault is unlocked, but settings were not saved — save again to finish. '
              : 'Not saved — ')
              + String((e && e.message) || e || 'gateway refused').slice(0, 240) });
            if (unlocked) load.reload();
          }
        } finally { setRedactBusy(false); }
      }
      const corsUnknown = !!d.corsUnknown;
      const corsSaved = (d.corsOrigins || []).join('\n');
      const corsText = corsDraft == null ? corsSaved : corsDraft;
      const corsOrigins = corsText.split(/[\n,]/).map((x) => x.trim()).filter(Boolean);
      const corsDirty = corsDraft != null
        && corsOrigins.join('\n') !== (d.corsOrigins || []).join('\n');
      const securityDirty = !!(draft || corsDirty || cur || next);
      useEffect(() => {
        window.__omniSecurityDirty = () => securityDirty;
        return () => { window.__omniSecurityDirty = () => false; };
      }, [securityDirty]);
      async function saveCors() {
        if (!corsDirty || corsBusy) return;
        const el = document.getElementById('sys-cors-pass');
        const pass = el ? el.value : '';
        if (el) el.value = '';
        setCorsPassLen(0);
        if (!pass) { setCorsMsg({ ok: false, text: 'Enter your admin password to save.' }); return; }
        setCorsBusy(true); setCorsMsg(null);
        try {
          // Direct fetch: a wrong password is a 401 here, not a dead
          // session, so it must not trigger the login overlay.
          const headers = { 'content-type': 'application/json' };
          const r = await fetch('/v1/settings', { method: 'PATCH', headers,
            body: JSON.stringify({ security: { cors_allowed_origins: corsOrigins },
              current_password: pass }) });
          let j = null;
          try { j = await r.json(); } catch (e) { /* empty/plain body */ }
          if (!r.ok) {
            const detail = j && typeof j.error === 'string' ? j.error : '';
            throw new Error(r.status === 401 ? 'Wrong password. Nothing was changed.'
              : detail || ('Save failed (HTTP ' + r.status + ').'));
          }
          setCorsDraft(null);
          setCorsMsg({ ok: true, text: 'Allowed origins saved.' });
          if (window.__apiCache) window.__apiCache.clear();
          load.reload();
        } catch (e) {
          setCorsMsg({ ok: false, text: (e && e.message) || 'Save failed.' });
        } finally { setCorsBusy(false); }
      }
      const valid = cur.length > 0 && next.length >= 8 && next !== cur;
      async function change() {
        if (!valid || busy) return;
        setBusy(true); setMsg(null);
        try {
          // Direct fetch, not api(): a wrong current password is a 401
          // while the session is still valid, and api()'s 401-retry
          // POSTed the change twice for one click (vault/CORS pattern).
          const headers = { 'content-type': 'application/json' };
          const r = await fetch('/v1/auth/change-password', { method: 'POST', headers,
            body: JSON.stringify({ current_password: cur, new_password: next }) });
          if (window.__apiCache) window.__apiCache.clear();
          if (!r.ok) {
            let j = null;
            try { j = await r.json(); } catch (e) { /* empty/plain body */ }
            const detail = j && typeof j.error === 'string' ? j.error
              : (j && j.error && j.error.message) || '';
            throw new Error(r.status === 401 ? 'Failed — check the current password.'
              : detail || ('Failed (HTTP ' + r.status + ').'));
          }
          setCur(''); setNext('');
          setMsg({ ok: true, text: 'Password updated.' });
          try { toast('Password changed'); } catch (e) {}
          load.reload();
        } catch (e) {
          setMsg({ ok: false, text: String((e && e.message) || 'Failed — check the current password.').slice(0, 240) });
        } finally { setBusy(false); }
      }
      return html`<${Shell} title="Security"
        actions=${html`<${Button} variant="ghost" icon="refresh" onClick=${load.reload}>Refresh<//>`}>
        ${load.error ? html`<${ErrorBox} message=${load.error} onRetry=${load.reload} />`
        : load.loading && !load.data ? html`<${Skeleton} rows=${5} label="Loading security" />`
        : html`
          ${(d.partErrors || []).map((m) => html`<${PartError} key=${m} message=${m} onRetry=${load.reload} />`)}
          ${d.me.using_default_password ? html`<div class="ui-error" role="alert">
            <span>The default admin password is still active. Change it below.</span></div>` : null}
          ${d.settings.api_auth === 'open' ? html`<div class="ui-error" role="alert">
            <span>Inference is open: anyone who can reach this gateway can call models without a key. Create an API key to require one.</span></div>` : null}
          <div class="sys-grid">
            <${Card} title="Admin password">
              <form class="sys-form" onSubmit=${(e) => { e.preventDefault(); change(); }}>
                <${Field} id="sys-sec-cur" label="Current password">
                  <input class="ui-input" id="sys-sec-cur" type=${show ? 'text' : 'password'}
                    autocomplete="current-password" value=${cur}
                    onInput=${(e) => setCur(e.currentTarget.value)} /><//>
                <${Field} id="sys-sec-new" label="New password"
                  help="At least 8 characters."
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
                <p class="sys-note">Forgot it? Run <code>omniroute reset-password</code> on the host.</p>
              </form>
            <//>
            <${Card} title="Authentication">
              <${Facts} rows=${[
                ['You are signed in', d.me.authenticated == null ? 'unknown' : d.me.authenticated ? 'yes' : 'no'],
                ['Signed in via', d.me.method === 'session' ? 'dashboard session' : d.me.method === 'api-key' ? 'admin API key' : d.me.method === 'open' ? 'no credential presented' : d.me.method],
                ['Default password', d.me.using_default_password == null ? '—'
                  : d.me.using_default_password ? 'still active' : 'changed'],
                ['Inference auth', d.settings.api_auth === 'key-required' ? 'API key required'
                  : d.settings.api_auth === 'open' ? 'open — no key needed until you create one' : d.settings.api_auth],
              ]} />
            <//>
          </div>
          <${Card} title="Allowed browser origins">
            <p class="sys-note">Websites allowed to call this gateway from a browser, one origin per line
              (for example <code>https://app.example.com</code>). This dashboard and local
              development origins are always allowed.</p>
            ${corsUnknown ? html`<p class="sys-note" role="alert">Allowed origins could not be loaded, so this list is unknown — not empty. Editing is disabled until it loads.</p>` : null}
            <div class="sys-form">
              <${Field} id="sys-cors-origins" label="Origins">
                <textarea class="ui-input" id="sys-cors-origins" rows="4" spellcheck="false"
                  placeholder="https://app.example.com" value=${corsUnknown ? '' : corsText}
                  disabled=${corsBusy || corsUnknown || null}
                  onInput=${(e) => setCorsDraft(e.currentTarget.value)}></textarea><//>
              <${Field} id="sys-cors-pass" label="Admin password"
                help="Required to change allowed origins.">
                <input class="ui-input" id="sys-cors-pass" type="password"
                  autocomplete="current-password" disabled=${corsBusy || null}
                  onInput=${(e) => setCorsPassLen(e.currentTarget.value.length)} /><//>
              <div style="display:flex;gap:8px;align-items:center;flex-wrap:wrap">
                <button type="button" class="ui-btn primary"
                  disabled=${!corsDirty || !corsPassLen || corsBusy || corsUnknown || null}
                  onClick=${saveCors}>${corsBusy ? 'Saving…' : 'Save origins'}</button>
                ${corsDirty ? html`<button type="button" class="ui-btn ghost" disabled=${corsBusy || null}
                  onClick=${() => { setCorsDraft(null); setCorsMsg(null); }}>Revert</button>` : null}
                ${corsMsg ? html`<span class="ui-small" role="status"
                  style=${corsMsg.ok ? 'color:var(--ui-ok)' : 'color:var(--ui-err)'}>${corsMsg.text}</span>` : null}
              </div>
            </div>
          <//>
          <${Card} title="Secret redaction">
            <p class="sys-note">Secrets are replaced with labels before a request is sent to a provider.</p>
            <div class="sys-redact">
              <section class="sys-redact-card"><h3>Masking</h3><div class="sys-form">
                <${SwitchField} id="sys-redact-on" label="Mask secrets in prompts"
                  help="Off by default."
                  checked=${!!(cfg && cfg.enabled)} disabled=${!redactReady || redactBusy}
                  onChange=${(v) => setCfg({ enabled: v })} />
                ${cfg ? html`<p class="sys-note" role="status">${cfg.enabled
                  ? (cfg.mode === 'off'
                      ? 'Masking is on but the mode is Off \u2014 secrets are still sent plain. Pick a mode in Advanced.'
                      : cfg.mode === 'block' ? 'Requests containing a secret are blocked.'
                      : cfg.mode === 'placeholder' ? 'Secrets are labelled and never restored.'
                      : 'Secrets are labelled, then restored in your answer'
                        + (cfg.restore_tool_args ? ' and into tool calls.' : ', but not into tool calls.'))
                  : 'Masking is off \u2014 secrets are sent as written.'}</p>` : null}
                <div class="sys-checks" aria-label="Secret types to mask">
                ${[['provider_keys', 'Provider API keys (OpenAI, Anthropic, GitHub, AWS…)'],
                   ['generic', 'Unknown keys and tokens'],
                   ['passwords', 'Passwords and connection strings'],
                   ['pii', 'Personal data (email, card, phone…)']].map(([k, label]) => html`
                  <label key=${k}><input type="checkbox" disabled=${!redactReady || redactBusy}
                    checked=${!!(cfg && cfg.categories[k])}
                    onChange=${(e) => setCfg({ categories: { ...cfg.categories, [k]: e.currentTarget.checked } })} />${label}</label>`)}
                </div>
              </div></section>
              <section class="sys-redact-card"><h3>Storage & label</h3><div class="sys-form">
                <${Field} id="sys-redact-storage" label="Storage"
                  help="Lossy labels can never be restored.">
                  <select class="ui-select" id="sys-redact-storage" disabled=${!redactReady || redactBusy} value=${(cfg && cfg.storage) || 'ram'} onChange=${(e) => { setCfg({ storage: e.currentTarget.value }); clearVaultPass(); }}>
                    <option value="ram">Memory only — lost on restart</option>
                    <option value="encrypted" disabled=${!vaultUsable && !vaultNeedsPass && (!cfg || cfg.storage !== 'encrypted') || null}>${vaultUsable
                      ? 'Encrypted vault — restorable after restart'
                      : vaultNeedsPass ? (vaultExists
                          ? 'Encrypted vault — locked, unlock below'
                          : 'Encrypted vault — set a password below')
                      : vault.configured ? 'Encrypted vault — locked, see below'
                      : 'Encrypted vault — not set up'}</option>
                    <option value="lossy">Lossy — never restorable</option>
                  </select><//>
                ${(vault.configured || vaultExists) ? html`<p class="sys-note" role=${vault.locked ? 'alert' : null}
                  style=${vault.locked ? 'color:var(--ui-err)' : null}>${vault.locked || vaultNeedsPass
                    ? (vaultNeedsPass
                      ? 'Vault locked. Masking still works, but stored labels cannot be restored until you unlock it with its password below. Entry count unknown while locked.'
                      : 'Vault locked: ' + (vault.error || 'the key does not open the stored vault.')
                        + ' Masking still works, but stored labels cannot be restored. Entry count unknown while locked.')
                    : 'Vault unlocked (' + (vault.key_source === 'settings' ? 'password entered here'
                        : vault.key_source === 'key' ? 'key from the gateway environment'
                        : 'passphrase from the gateway environment')
                      + '): ' + (vault.entries == null ? 'unknown' : vault.entries)
                      + ' of ' + (vault.max_entries || 512) + ' entries stored, each expiring after '
                      + (vault.ttl_hours || (cfg && cfg.vault_ttl_hours) || 24) + ' hours.'}</p>` : null}
                ${vaultNeedsPass && (vaultExists || (cfg && cfg.storage === 'encrypted')) ? html`
                  <${Field} id="sys-vault-pass"
                    label=${vaultCreating ? 'Create a vault password' : 'Vault password'}
                    help=${vaultCreating
                      ? 'At least 8 characters. It is never stored. Lose it and stored labels cannot be restored.'
                      : 'Never stored. Enter it again after a restart.'}
                    error=${vaultCreating && vaultPassLen > 0 && vaultPassLen < 8
                      ? 'Too short — minimum 8 characters.' : null}>
                    <input class="ui-input" id="sys-vault-pass" type="password"
                      autocomplete=${vaultCreating ? 'new-password' : 'current-password'}
                      disabled=${redactBusy || vaultBusy} onInput=${trackVaultPass}
                      onKeyDown=${(e) => { if (e.key === 'Enter' && vaultExists) { e.preventDefault(); unlockVault(); } }} /><//>
                  ${vaultCreating ? html`<${Field} id="sys-vault-confirm" label="Type the vault password again"
                    error=${vaultConfirmLen > 0 && !vaultConfirmOk
                      ? 'Both copies must match.' : null}>
                    <input class="ui-input" id="sys-vault-confirm" type="password"
                      autocomplete="new-password" disabled=${redactBusy || vaultBusy}
                      onInput=${trackVaultPass}
                      onKeyDown=${(e) => { if (e.key === 'Enter') { e.preventDefault(); saveRedaction(); } }} /><//>` : null}
                  <div>
                    <button type="button" class="ui-btn" disabled=${redactBusy || vaultBusy || !vaultPassReady || null}
                      onClick=${unlockVault}>${vaultBusy
                        ? (vaultExists ? 'Unlocking…' : 'Creating…')
                        : (vaultExists ? 'Unlock vault' : 'Create vault')}</button>
                  </div>
                  ${vaultExists ? null : html`<p class="sys-note">Create the vault now, or Save secret redaction to create it and save together.</p>`}
                ` : null}
                ${vaultUsable && vault.key_source === 'settings' ? html`<div>
                  <button type="button" class="ui-btn ghost" disabled=${redactBusy || vaultBusy || null}
                    onClick=${lockVault}>${vaultBusy ? 'Locking…'
                      : vaultLockArm ? 'Click again to lock the vault' : 'Lock vault'}</button>
                  ${vaultLockArm ? html`<span class="ui-small" style="margin-left:8px">
                    Stored labels cannot be restored until you unlock it again.</span>` : null}
                </div>` : null}
                ${vaultMsg ? html`<p class="ui-small" role=${vaultMsg.ok ? 'status' : 'alert'}
                  style=${vaultMsg.ok ? 'color:var(--ui-ok)' : 'color:var(--ui-err)'}>${vaultMsg.text}</p>` : null}
                <${Field} id="sys-redact-label" label="Label style">
                  <select class="ui-select" id="sys-redact-label" disabled=${!redactReady || redactBusy} value=${(cfg && cfg.label_style) || 'generic'} onChange=${(e) => setCfg({ label_style: e.currentTarget.value })}>
                    <option value="masked">Masked — [SECRET:sk-ran…ence]</option>
                    <option value="generic">Generic — [SECRET:unknown:1]</option>
                  </select><//>
              </div></section>
            </div>
            <details class="sys-advanced">
              <summary>Advanced${cfg ? ' \u2014 mode: ' + ({ off: 'off (send plain)', vault: 'label + restore', placeholder: 'label, never restore', block: 'block request' }[cfg.mode] || cfg.mode)
                + ' \u00b7 tool-call restore ' + (cfg.restore_tool_args ? 'on' : 'off')
                + ' \u00b7 ' + Object.keys(cfg.overrides || {}).length + ' per-key override'
                + (Object.keys(cfg.overrides || {}).length === 1 ? '' : 's') : ''}</summary>
              <div class="sys-advanced-body">
                <div class="sys-form">
                <${Field} id="sys-redact-mode" label="When a secret is found">
                  <select class="ui-select" id="sys-redact-mode" disabled=${!redactReady || redactBusy} value=${(cfg && cfg.mode) || 'vault'} onChange=${(e) => setCfg({ mode: e.currentTarget.value })}>
                    <option value="off">Off — send the plain secret</option>
                    <option value="vault">Label it, restore in my answer</option>
                    <option value="placeholder">Label it, never restore</option>
                    <option value="block">Block the request</option>
                  </select><//>
                <${Field} id="sys-redact-vault-ttl" label="Vault entry lifetime (hours)"
                  help="1 to 720. Encrypted vault only.">
                  <input class="ui-input" id="sys-redact-vault-ttl" type="number" min="1" max="720" step="1"
                    disabled=${!redactReady || redactBusy || !(vault.configured || vaultExists || (cfg && cfg.storage === 'encrypted'))}
                    value=${cfg && cfg.vault_ttl_hours !== '' && cfg.vault_ttl_hours != null ? cfg.vault_ttl_hours : ''}
                    onInput=${(e) => setCfg({ vault_ttl_hours: e.currentTarget.value === '' ? '' : Math.round(Number(e.currentTarget.value)) })} /><//>
                <${SwitchField} id="sys-redact-tools" label="Restore secrets into tool calls"
                  help="On by default. A tool call can then carry the real value, so turn this off if you do not trust where tool calls may send it."
                  checked=${!!(cfg && cfg.restore_tool_args)} disabled=${!redactReady || redactBusy}
                  onChange=${(v) => setCfg({ restore_tool_args: v })} />
                </div>
                <section class="sys-redact-card"><h3>Per-API-key overrides</h3>
              <p class="sys-note">Listed keys use their own on/off and mode.</p>
              ${cfg && Object.keys(cfg.overrides).length ? html`<div class="sys-form">
                ${Object.entries(cfg.overrides).map(([id, ov]) => html`
                  <div key=${id} style="display:flex;gap:8px;align-items:center;flex-wrap:wrap">
                    <code>${(d.keys.find((k) => String(k.id) === id) || {}).name || (id + ' (key not found \u2014 deleted?)')}</code>
                    <select class="ui-select" aria-label=${'Masking for ' + id} disabled=${redactBusy}
                      value=${ov && ov.enabled === false ? 'off' : ov && ov.enabled ? 'on' : 'inherit'}
                      onChange=${(e) => { const v = e.currentTarget.value;
                        setCfg({ overrides: { ...cfg.overrides, [id]: { ...(ov || {}),
                          enabled: v === 'inherit' ? null : v === 'on' } } }); }}>
                      <option value="inherit">Inherit on/off</option>
                      <option value="on">Masking on</option>
                      <option value="off">Masking off</option>
                    </select>
                    <select class="ui-select" aria-label=${'Mode for ' + id} disabled=${redactBusy}
                      value=${(ov && ov.mode) || 'inherit'}
                      onChange=${(e) => { const v = e.currentTarget.value;
                        setCfg({ overrides: { ...cfg.overrides, [id]: { ...(ov || {}),
                          mode: v === 'inherit' ? null : v } } }); }}>
                      <option value="inherit">Inherit mode</option>
                      <option value="off">Off — send the plain secret</option>
                      <option value="vault">Label it, restore in my answer</option>
                      <option value="placeholder">Label it, never restore</option>
                      <option value="block">Block the request</option>
                    </select>
                    <button type="button" class="ui-btn ghost" disabled=${redactBusy}
                      onClick=${() => { const o = { ...cfg.overrides }; delete o[id]; setCfg({ overrides: o }); }}>Remove</button>
                  </div>`)}
              </div>` : html`<p class="sys-note">No overrides.</p>`}
              <div class="sys-form" style="display:flex;gap:8px;flex-wrap:wrap;align-items:end">
                <${Field} id="sys-redact-ov-key" label="Add override for API key">
                  <select class="ui-select" id="sys-redact-ov-key" disabled=${!redactReady || redactBusy}
                    value=${ovKey} onChange=${(e) => setOvKey(e.currentTarget.value)}>
                    <option value="">Choose a key…</option>
                    ${d.keys.filter((k) => k.id && !(cfg && cfg.overrides[String(k.id)])).map((k) => html`
                      <option key=${k.id} value=${String(k.id)}>${k.name || k.id}</option>`)}
                  </select><//>
                <button type="button" class="ui-btn ghost" disabled=${!redactReady || redactBusy || !ovKey}
                  onClick=${() => { setCfg({ overrides: { ...cfg.overrides, [ovKey]: { enabled: true, mode: cfg.mode } } }); setOvKey(''); }}>
                  Add with current mode</button>
              </div>
            </section>
                <div class="sys-advanced-notes">
                ${Object.keys(counters).length ? html`<p class="sys-note">Masked so far:
                  ${Object.entries(counters).map(([k, v]) => k + ' ' + v).join(' · ')}</p>` : null}
                <p class="sys-note">Split, encoded or new-format secrets can be missed.</p>
                </div>
              </div>
            </details>
            <div style="display:flex;gap:8px;align-items:center;margin-top:var(--sp-4);flex-wrap:wrap">
              <button type="button" class="ui-btn primary" disabled=${!redactReady || redactBusy || !redactDirty}
                onClick=${saveRedaction}>${redactBusy ? 'Saving…' : 'Save secret redaction'}</button>
              ${redactDirty ? html`<button type="button" class="ui-btn ghost" disabled=${redactBusy}
                onClick=${() => { setDraft(null); setRedactMsg(null); clearVaultPass(); }}>Revert</button>` : null}
              ${redactMsg ? html`<span class="ui-small" role="status"
                style=${redactMsg.ok ? 'color:var(--ui-ok)' : 'color:var(--ui-err)'}>${redactMsg.text}</span>` : null}
            </div>
          <//>`}
      <//>`;
    }

    const App = { health: Health, runtime: Runtime, resilience: Resilience, security: Security }[kind];
    render(html`<${App} />`, host);
    (window.__pageCleanups = window.__pageCleanups || []).push(() => render(null, host));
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
      Field, SwitchField, Pager, fmtCompact, fmtExact } = kit;

    function useLoad(loader, deps) {
      const [st, setSt] = useState({ loading: true, error: null, data: null });
      const [nonce, setNonce] = useState(0);
      useEffect(() => { let alive = true;
        setSt((s) => ({ ...s, loading: true, error: null }));
        loader().then((data) => { if (alive) setSt({ loading: false, error: null, data }); })
          .catch((e) => { if (alive) setSt((s) => ({ loading: false, error: (e && e.message) || String(e), data: s.data })); });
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
      /* Server-side search/result/action filters + pagination (#138):
         one 50-row page per fetch, total over the whole matched set.
         Older gateways return only {audit[]} — labelled sample fallback. */
      const PAGE = 50;
      const [qInput, setQInput] = useState(''); const [q, setQ] = useState('');
      const [result, setResult] = useState('all');
      const [action, setAction] = useState('');
      const [page, setPage] = useState(0);
      const [seenActions, setSeenActions] = useState([]);
      useEffect(() => {
        const t = setTimeout(() => { setPage(0); setQ(qInput.trim()); }, 350);
        return () => clearTimeout(t);
      }, [qInput]);
      const load = useLoad(async () => {
        const p = new URLSearchParams({ limit: String(PAGE), offset: String(page * PAGE) });
        if (q) p.set('q', q);
        if (action) p.set('action', action);
        if (result !== 'all') p.set('ok', result === 'ok' ? 'true' : 'false');
        return obj(await api('/v1/audit?' + p.toString()));
      }, [q, result, action, page]);
      const data = load.data || {};
      const rows = arr(data.audit).map(obj);
      const server = typeof data.total === 'number';
      const total = server ? data.total : rows.length;
      const pages = Math.max(1, Math.ceil(total / PAGE));
      useEffect(() => {
        const found = rows.map((a) => a.action).filter(Boolean);
        if (found.some((a) => !seenActions.includes(a))) {
          setSeenActions((prev) => [...new Set([...prev, ...found])].sort());
        }
      }, [load.data]);
      const actions = [...new Set([...seenActions, ...(action ? [action] : [])])].sort();
      const deniedPage = rows.filter((a) => !a.ok).length;
      const paged = { page: Math.min(page, pages - 1), pages,
        setPage: (n) => setPage(Math.max(0, Math.min(pages - 1, n))),
        from: total ? page * PAGE + 1 : 0,
        to: Math.min(total, page * PAGE + rows.length), total };
      const download = () => {
        const csv = 'time,action,actor,ip,detail,ok\n' + rows.map((a) =>
          [new Date(N(a.ts_ms)).toISOString(), a.action, a.actor, a.ip, a.detail, a.ok]
            .map((v) => { const t = String(v ?? ''); return '"' + (/^[=+\-@\t\r]/.test(t) ? "'" + t : t).replace(/"/g, '""') + '"'; }).join(',')).join('\n');
        const a = document.createElement('a');
        a.href = URL.createObjectURL(new Blob([csv], { type: 'text/csv' }));
        a.download = 'omniroute-audit.csv'; a.click(); URL.revokeObjectURL(a.href);
      };
      return html`<${Shell} title="Audit log"
        sub="Management actions (login, keys, providers, password, service)"
        actions=${html`<${Button} variant="primary" icon="download" onClick=${download}
          disabled=${!rows.length}>Export page CSV<//>`}>
        <${Toolbar} label="Audit controls" standalone wrap>
          <div class="lb-search"><${Search} id="lb-au-q" label="Search audit log"
            placeholder="Search action or detail…" value=${qInput} onInput=${setQInput} /></div>
          <${Segmented} label="Result" value=${result}
            onChange=${(v) => { setPage(0); setResult(v); }}
            options=${[{ value: 'all', label: 'All' }, { value: 'ok', label: 'OK' },
              { value: 'denied', label: 'Denied' }]} />
          <${Field} id="lb-au-action" label="Action">
            <select class="ui-select" id="lb-au-action" value=${action}
              onChange=${(e) => { setPage(0); setAction(e.currentTarget.value); }}>
              <option value="">All actions</option>
              ${actions.map((a) => html`<option key=${a} value=${a}>${a}</option>`)}
            </select><//>
          <${Spacer} />
          <${Button} variant="ghost" icon="refresh" onClick=${load.reload}>Refresh<//>
          <span class="ui-small ui-muted" role="status">${load.loading && !load.data ? 'Loading…'
            : fmtExact(total) + ' matching entries' + (server ? '' : ' (sample)')}</span>
        <//>
        ${load.error ? html`<${ErrorBox} message=${load.error} onRetry=${load.reload} />`
        : load.loading && !load.data ? html`<${Skeleton} rows=${6} label="Loading audit log" />`
        : html`
          <div class="lb-kpis">
            <${Kpi} icon="policy" label="Matching entries" value=${fmtExact(total)}
              sub=${server ? 'whole audit ring, filters applied on the gateway'
                : 'older gateway — sample page only'} />
            <${Kpi} icon="database" label="Audit ring"
              value=${data.ring_entries != null
                ? fmtExact(data.ring_entries) + ' / ' + fmtExact(data.ring_capacity) : '—'}
              sub=${data.ring_capacity
                ? Math.round((N(data.ring_entries) / N(data.ring_capacity)) * 100) + '% full · older history in durable files'
                : 'occupancy not returned by this gateway'} />
            <${Kpi} icon="check_circle" label="Succeeded (this page)"
              value=${fmtExact(rows.length - deniedPage)} sub="management actions ok" />
            <${Kpi} icon="block" label="Denied (this page)" value=${fmtExact(deniedPage)}
              tone=${deniedPage ? 'warn' : null} sub="failed or rejected actions" />
          </div>
          <${Card} title="Management actions" sub="Newest first, as returned by /v1/audit">
            <${DataTable} caption="Audit log" wrapLabel="Audit log, scrollable"
              cols=${[{ key: 'ts', label: 'Time' }, { key: 'action', label: 'Action' },
                { key: 'actor', label: 'Actor' }, { key: 'ip', label: 'IP' },
                { key: 'detail', label: 'Detail' }, { key: 'ok', label: 'Result' }]}
              rows=${rows} rowKey=${(r, i) => (r.ts_ms || '') + '-' + (r.action || '') + '-' + i}
              empty=${html`<${Empty} icon="policy" title="Nothing matches"
                text=${total || q || action || result !== 'all'
                  ? 'No entries match these filters.' : 'No management actions recorded yet.'} />`}
              render=${(r, c) => c.key === 'ts' ? when(r.ts_ms)
                : c.key === 'action' ? html`<b>${r.action || '—'}</b>`
                : c.key === 'actor' ? (r.actor || '—')
                : c.key === 'ip' ? html`<span class="lb-mono">${r.ip || '—'}</span>`
                : c.key === 'detail' ? html`<span class="lb-detail">${r.detail || '—'}</span>`
                : html`<${Badge} status=${r.ok ? 'ok' : 'error'} dot>${r.ok ? 'ok' : 'denied'}<//>`} />
            <${Pager} paged=${paged} label="Audit log pages" />
          <//>
          <p class="lb-note">${server
            ? 'Action list grows from pages you have viewed — the gateway returns no action facet.'
            : 'Older gateway: filters and paging need the newer /v1/audit; showing one sample page.'}</p>`}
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
          const r = await fetch(url, {});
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
        ['OpenAI Responses', 'POST /v1/responses'],
      ];
      async function probe() {
        if (!model || busy) return; setBusy(true); setOut(null);
        const t0 = performance.now();
        try {
          const r = await fetch('/v1/messages', { method: 'POST',
            headers: { 'content-type': 'application/json', },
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
    (window.__pageCleanups = window.__pageCleanups || []).push(() => render(null, host));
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

// ── Legacy batch 3: Appearance / Embedded / Free tiers / Quota share / Trace ─
// Preact+htm on the shared kit (dynamic import, embedded files only).
// Behaviour/endpoints preserved; previously hidden returned fields are now
// shown (connection counts, service kinds, cooldowns, chain models/positions,
// stream/compression/token economics, runtime flags, headline reason).
(function () {
  'use strict';
  const CSS = `
.lb3-page{display:grid;gap:var(--sp-4);padding:0 0 var(--sp-6)}
.lb3-kpis{display:grid;grid-template-columns:repeat(auto-fit,minmax(170px,1fr));gap:var(--sp-3)}
.lb3-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(280px,1fr));gap:var(--sp-3)}
.lb3-toolbar{flex-wrap:wrap;position:relative;overflow:visible}
.lb3-search{flex:1 1 220px;max-width:380px;min-width:0}
.lb3-form{display:grid;gap:var(--sp-3)}
.lb3-note{font-size:var(--fs-2);color:var(--color-text-muted);overflow-wrap:anywhere}
.lb3-note code,.lb3-mono{font-family:ui-monospace,monospace;color:var(--color-primary);overflow-wrap:anywhere}
.lb3-detail{font-size:var(--fs-2);color:var(--color-text-muted);overflow-wrap:anywhere}
.lb3-chips{display:flex;gap:6px;flex-wrap:wrap;align-items:center}
.lb3-cardtitle{display:flex;gap:8px;align-items:center;min-width:0}
.lb3-cardtitle b{overflow-wrap:anywhere}
.lb3-avatar{display:inline-flex;align-items:center;justify-content:center;width:34px;height:34px;border-radius:8px;flex:0 0 auto;background:var(--ci-color-accent-surface-subtle);color:var(--color-primary);font-weight:650}
.lb3-linkbtn{background:none;border:0;padding:4px 2px;min-height:24px;font:inherit;font-weight:650;color:var(--color-primary);text-decoration:underline;cursor:pointer;text-align:left;overflow-wrap:anywhere}
.lb3-actions{display:flex;gap:6px;flex-wrap:wrap;align-items:center}
.lb3-models{margin:6px 0 0;padding:6px 6px 6px 24px;height:180px;overflow-y:auto;overscroll-behavior:contain;scrollbar-gutter:stable;border:1px solid var(--color-border);border-radius:8px}
.lb3-share{min-width:130px}
@media(max-width:720px){.lb3-search{max-width:none}.lb3-grid{grid-template-columns:1fr}}
`;
  if (typeof window.uiStyle === 'function') { try { window.uiStyle('legacy-batch-3', CSS); } catch (e) {} }
  const N = (v) => (Number.isFinite(Number(v)) ? Number(v) : 0);
  const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});
  const arr = (v) => (Array.isArray(v) ? v : []);
  const when = (ms) => (N(ms) ? new Date(N(ms)).toLocaleString() : '—');
  const time = (ms) => (N(ms) ? new Date(N(ms)).toLocaleTimeString() : '—');
  const secs = (ms) => (N(ms) > 0 ? Math.ceil(N(ms) / 1000) + 's' : '—');
  const hostLabel = (url) => {
    try {
      const h = new URL(url).hostname;
      return /^(?:\d{1,3}\.){3}\d{1,3}$/.test(h) ? '•••.•••.•••.•••' : h;
    } catch (e) { return ''; }
  };
  const maskedUrl = (url) => {
    const href = typeof safeHttpUrl === 'function' ? safeHttpUrl(url) : '';
    if (!href) return url ? 'configured' : 'registry default';
    try {
      const u = new URL(href);
      return u.protocol + '//' + hostLabel(href) + (u.port ? ':' + u.port : '') + (u.pathname === '/' ? '' : '/•••');
    } catch (e) { return 'configured'; }
  };

  async function mount(kind, host) {
    let kit, render;
    try { kit = await import('../ui/kit.js'); ({ render } = await import('preact')); }
    catch (e) { host.innerHTML = '<div class="ui-error" role="alert">Could not load the page module. Reload to retry.</div>'; return; }
    const { html, useState, useEffect, PageHeader, Card, Toolbar, Spacer, Search,
      Segmented, Button, Badge, Kpi, DataTable, Empty, ErrorBox, Skeleton,
      Field, Drawer, ShareBar, fmtCompact, fmtExact } = kit;

    function useLoad(loader, deps) {
      const [st, setSt] = useState({ loading: true, error: null, data: null });
      const [nonce, setNonce] = useState(0);
      useEffect(() => { let alive = true;
        setSt((s) => ({ ...s, loading: true, error: null }));
        loader().then((data) => { if (alive) setSt({ loading: false, error: null, data }); })
          .catch((e) => { if (alive) setSt((s) => ({ loading: false, error: (e && e.message) || String(e), data: s.data })); });
        return () => { alive = false; };
      }, [...(deps || []), nonce]);
      return { ...st, reload: () => setNonce((n) => n + 1),
        setData: (fn) => setSt((s) => ({ ...s, data: typeof fn === 'function' ? fn(s.data) : fn })) };
    }
    const Shell = ({ title, sub, actions, children }) => html`
      <div class="ui-page lb3-page">
        <${PageHeader} title=${title} sub=${sub} actions=${actions} />${children}
      </div>`;
    const statusBadge = (s) => html`<${Badge} status=${N(s) < 400 ? 'ok' : 'error'} dot>${s ?? '—'}<//>`;
    const extLink = (url, label) => {
      const href = typeof safeHttpUrl === 'function' ? safeHttpUrl(url) : '';
      return href ? html`<a class="ui-btn ghost sm" href=${href} target="_blank" rel="noreferrer"
        aria-label=${label + ' (' + hostLabel(href) + ')'}>${label}</a>` : null;
    };

    function Appearance() {
      const [theme, setTheme] = useState(() => {
        try {
          const pref = localStorage.getItem('omniroute_theme_pref');
          if (pref === 'system' || pref === 'dark' || pref === 'light') return pref;
        } catch (e) {}
        return document.documentElement.dataset.theme || 'dark';
      });
      const [accent, setAccentState] = useState(() => {
        try { return localStorage.getItem('omniroute_accent') === 'red' ? 'red' : 'copper'; }
        catch (e) { return 'copper'; }
      });
      const [density, setDensity] = useState(document.documentElement.dataset.density || 'comfortable');
      const [locale, setLocale] = useState(() => {
        const ui = window.__backendUi && window.__backendUi.cache;
        if (ui && ui.locale === 'zh') return 'zh-CN';
        if (ui && ui.locale === 'en') return 'en';
        try { return localStorage.getItem('omniroute_locale') || 'en'; } catch (e) { return 'en'; }
      });
      const [q, setQ] = useState('');
      const [busy, setBusy] = useState(false);
      const load = useLoad(async () => {
        const r = await fetch('/dashboard/languages.json');
        if (!r.ok) throw new Error('languages.json: HTTP ' + r.status);
        return arr(await r.json()).map(obj);
      });
      const langs = arr(load.data);
      // Snap a stored language code to a served pack.
      useEffect(() => {
        if (!langs.length || langs.some((l) => l.code === locale)) return;
        setLocale(/^zh/i.test(locale) && langs.some((l) => l.code === 'zh-CN') ? 'zh-CN' : 'en');
      }, [load.data]);
      const shown = langs.filter((l) => !q.trim()
        || ((l.code || '') + ' ' + (l.native || '') + ' ' + (l.name || '') + ' ' + (l.english || ''))
          .toLowerCase().includes(q.trim().toLowerCase()));
      const current = langs.find((l) => l.code === locale) || {};
      const applyTheme = (pref) => {
        const resolved = pref === 'system'
          ? (matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark')
          : pref;
        document.documentElement.dataset.theme = resolved;
        const icon = document.getElementById('theme-icon');
        if (icon) icon.textContent = resolved === 'light' ? 'dark_mode' : 'light_mode';
        try {
          localStorage.setItem('omniroute_theme_pref', pref);
          localStorage.setItem('omniroute_theme', resolved);
        } catch (e) {}
      };
      const changeTheme = (next) => { applyTheme(next); setTheme(next); };
      // Apply the stored preference on mount: the select must never
      // claim System/Dark/Light while a different theme is on screen.
      useEffect(() => { applyTheme(theme); }, []);
      useEffect(() => {
        if (theme !== 'system') return;
        const mq = matchMedia('(prefers-color-scheme: light)');
        const onChange = () => applyTheme('system');
        mq.addEventListener('change', onChange);
        return () => mq.removeEventListener('change', onChange);
      }, [theme]);
      const changeAccent = (next) => {
        if (typeof setAccent === 'function') setAccent(next);
        setAccentState(next);
      };
      const changeDensity = (next) => {
        if (next !== (document.documentElement.dataset.density || 'comfortable')) {
          const btn = document.getElementById('shell-density');
          if (btn) btn.click();
          else {
            document.documentElement.dataset.density = next;
            try { localStorage.setItem('omniroute_shell_density', next); } catch (e) {}
          }
        }
        setDensity(document.documentElement.dataset.density || next);
      };
      async function changeLocale(code) {
        if (!code || code === locale || busy) return;
        setBusy(true);
        try {
          await loadPack(code);
          try { localStorage.setItem('omniroute_locale', code); } catch (e) {}
          if (window.__backendUi) window.__backendUi.patch({ locale: /^zh/i.test(code) ? 'zh' : 'en' }).catch(() => {});
          document.cookie = 'omniroute_locale=' + code + '; Path=/dashboard; Max-Age=31536000; SameSite=Lax';
          document.documentElement.lang = code;
          document.documentElement.dir = ['ar', 'fa', 'he', 'ur'].includes(code) ? 'rtl' : 'ltr';
          const lang = langs.find((l) => l.code === code) || {};
          const flag = document.getElementById('lang-flag');
          const label = document.getElementById('lang-label');
          if (flag) flag.textContent = lang.flag || '🌐';
          if (label) label.textContent = (lang.code || code).toUpperCase();
          const nav = document.getElementById('nav-search');
          if (typeof buildSidebar === 'function') buildSidebar(nav ? nav.value : '');
          setLocale(code);
          if (typeof setPage === 'function') setPage('appearance');
        } finally { setBusy(false); }
      }
      return html`<${Shell} title="Settings · Appearance">
        <div class="lb3-kpis">
          <${Kpi} icon="dark_mode" label="Theme" value=${theme} />
          <${Kpi} icon="palette" label="Accent" value=${accent} />
          <${Kpi} icon="density_medium" label="Row density" value=${density} />
          <${Kpi} icon="language" label="Language" value=${(current.flag || '') + ' ' + (current.native || current.name || locale)} />
        </div>
        <div class="lb3-grid">
          <${Card} title="Display">
            <div class="lb3-form">
              <${Field} id="lb3-theme" label="Theme">
                <select class="ui-select" id="lb3-theme" value=${theme}
                  onChange=${(e) => changeTheme(e.currentTarget.value)}>
                  <option value="system">System</option>
                  <option value="dark">Dark</option><option value="light">Light</option>
                </select><//>
              <${Field} id="lb3-accent" label="Accent">
                <select class="ui-select" id="lb3-accent" value=${accent}
                  onChange=${(e) => changeAccent(e.currentTarget.value)}>
                  <option value="copper">Copper</option><option value="red">Red</option>
                </select><//>
              <${Field} id="lb3-density" label="Row density">
                <select class="ui-select" id="lb3-density" value=${density}
                  onChange=${(e) => changeDensity(e.currentTarget.value)}>
                  <option value="comfortable">Comfortable</option><option value="compact">Compact</option>
                </select><//>
            </div>
          <//>
          <${Card} title="Language">
            ${load.error ? html`<${ErrorBox} message=${load.error} onRetry=${load.reload} />`
            : load.loading && !load.data ? html`<${Skeleton} rows=${4} label="Loading languages" />`
            : html`<div class="lb3-form">
                <div class="lb3-search"><${Search} id="lb3-lang-q" label="Search languages"
                  placeholder="Search languages…" value=${q} onInput=${setQ} /></div>
                <${Field} id="lb3-locale" label="Language">
                  <select class="ui-select" id="lb3-locale" value=${locale} disabled=${busy || null}
                    onChange=${(e) => changeLocale(e.currentTarget.value)}>
                    ${shown.length ? shown.map((l) => html`<option key=${l.code} value=${l.code}>
                      ${(l.flag || '') + ' ' + (l.native || l.name || l.code)}</option>`)
                    : html`<option value=${locale}>No languages match</option>`}
                  </select><//>
                ${!shown.length ? html`<${Empty} icon="language" title="No languages match"
                  text="Clear the search."
                  action=${html`<${Button} variant="ghost" onClick=${() => setQ('')}>Clear search<//>`} />` : null}
                <p class="lb3-note">Current: <code>${locale}</code>${current.english ? ' · ' + current.english : ''}</p>
              </div>`}
          <//>
        </div>
        <${Card} title="About">
          <p class="lb3-note">OmniRoute (Rust) is MIT-licensed. It derives from the upstream
            <a href="https://github.com/diegosouzapw/OmniRoute" target="_blank" rel="noopener noreferrer">OmniRoute</a>
            project (MIT, © Cheaper Inference / Diego Souza); full notices ship in the repository's
            <code>THIRD-PARTY-NOTICES.md</code>.</p>
        <//>
      <//>`;
    }

    function Embedded() {
      const [q, setQ] = useState(''); const [view, setView] = useState('all');
      const load = useLoad(async () => obj(await api('/v1/embedded-services')));
      const local = arr(load.data && load.data.localProviders).map(obj);
      const execs = arr(load.data && load.data.bundledExecutors).map(obj);
      const match = (x) => !q.trim() || JSON.stringify(x).toLowerCase().includes(q.trim().toLowerCase());
      const shownLocal = local.filter(match);
      const shownExec = execs.filter((e) => match(e)
        && (view === 'all' || (view === 'available') === !!e.available));
      const cooling = local.filter((p) => N(p.cooldownMs) > 0).length;
      return html`<${Shell} title="Local services"
        sub="Local inference providers (Ollama, LM Studio…) and bundled executors. Connections are managed on Providers; this is the live status view."
        actions=${html`<span class="lb3-actions">
          <${Button} variant="ghost" icon="dns" onClick=${() => { if (typeof setPage === 'function') setPage('providers', { push: true }); }}>Manage connections<//>
          <${Button} variant="primary" icon="refresh" onClick=${load.reload}>Refresh<//></span>`}>
        ${load.data && !local.length && !execs.length ? null : html`<${Toolbar} label="Embedded service controls" standalone wrap>
          <div class="lb3-search"><${Search} id="lb3-es-q" label="Search embedded services"
            placeholder="Search providers or executors…" value=${q} onInput=${setQ} /></div>
          <${Segmented} label="Executor availability" value=${view} onChange=${setView}
            options=${[{ value: 'all', label: 'All' }, { value: 'available', label: 'Available' },
              { value: 'unavailable', label: 'Unavailable' }]} />
          <${Spacer} />
          <span class="ui-small ui-muted" role="status">${shownLocal.length} local · ${shownExec.length} executors</span>
        <//>`}
        ${load.error ? html`<${ErrorBox} message=${load.error} onRetry=${load.reload} />`
        : load.loading && !load.data ? html`<${Skeleton} rows=${6} label="Loading embedded services" />`
        : !local.length && !execs.length ? html`
          <${Empty} icon="memory" title="Nothing local yet"
            text=${'This tab only matters if you run models on this machine (Ollama, LM Studio…) '
              + 'or use bundled browser/CLI executors. None are registered, so there is nothing '
              + 'to show — cloud providers live on the Providers tab and need nothing here. '
              + 'To use a local model, add it as a provider connection (e.g. Ollama) and it will '
              + 'appear here with live status.'} />`
        : html`
          <div class="lb3-kpis">
            <${Kpi} icon="memory" label="Local providers" value=${fmtExact(local.length)}
              sub=${cooling ? cooling + ' in cooldown' : 'none in cooldown'} />
            <${Kpi} icon="swap_calls" label="In-flight" value=${fmtExact(local.reduce((a, p) => a + N(p.inFlight), 0))}
              sub="across local providers" />
            <${Kpi} icon="deployed_code" label="Bundled executors" value=${fmtExact(execs.length)}
              sub=${execs.filter((e) => e.available).length + ' available'} />
            <${Kpi} icon="terminal" label="Runtimes"
              value=${(load.data.pythonRuntime ? 'Python ' : '') + (load.data.nodeRuntime ? 'Node' : '') || 'none'}
              sub=${'python ' + (load.data.pythonRuntime ? 'yes' : 'no') + ' · node ' + (load.data.nodeRuntime ? 'yes' : 'no')} />
          </div>
          <${Card} title="Local inference providers" sub="Ollama / LM Studio family from the live runtime snapshot">
            ${shownLocal.length ? html`<div class="lb3-grid">${shownLocal.map((p) => html`
              <article class="ui-card" key=${p.id}>
                <div class="ui-card-body lb3-form">
                  <div class="lb3-cardtitle"><span class="lb3-avatar" aria-hidden="true">${String(p.id || '?').slice(0, 1).toUpperCase()}</span>
                    <b>${p.id || '—'}</b><${Spacer} />
                    <${Badge} status=${N(p.cooldownMs) > 0 ? 'cooldown' : 'ok'} dot>
                      ${N(p.cooldownMs) > 0 ? 'cooldown ' + secs(p.cooldownMs) : 'ready'}<//></div>
                  <div class="lb3-chips">
                    ${p.format ? html`<${Badge}>${p.format}<//>` : null}
                    ${p.kind ? html`<${Badge}>${p.kind}<//>` : null}
                    <${Badge}>${p.hasKey ? 'key set' : 'no key'}<//>
                    <${Badge}>${fmtExact(p.inFlight)} in-flight<//>
                  </div>
                  <p class="lb3-note">Base URL <code>${maskedUrl(p.baseUrl)}</code></p>
                </div>
              </article>`)}</div>`
            : html`<${Empty} icon="memory" title=${local.length ? 'No local providers match' : 'No local providers registered'}
                text=${local.length ? 'Clear the search.' : 'Add ollama/lmstudio to your config.'} />`}
          <//>
          <${Card} title="Bundled executors" sub="Browser/CLI surfaces reported honestly, never faked">
            <${DataTable} caption="Bundled executors" wrapLabel="Bundled executors, scrollable"
              cols=${[{ key: 'id', label: 'Executor' }, { key: 'description', label: 'Description' },
                { key: 'status', label: 'Status' }]}
              rows=${shownExec} rowKey=${(r) => r.id}
              empty=${html`<${Empty} icon="deployed_code" title="No executors match"
                text="Clear the search or availability filter." />`}
              render=${(r, c) => c.key === 'id' ? html`<b>${r.id || '—'}</b>`
                : c.key === 'description' ? html`<span class="lb3-detail">${r.description || '—'}</span>`
                : r.available ? html`<${Badge} status="ok" dot>available<//>`
                : html`<span class="lb3-detail">${r.reason || 'not available'}</span>`} />
          <//>`}
      <//>`;
    }

    // Catalog sync (phase 3): opt-in mnfst overlay refresh with a diff the
    // operator reviews before anything applies. Contract:
    // docs/free-provider-catalog.md "Sync API". GET status carries a pending
    // *summary* (counts only), so reviewing a waiting update re-runs preview
    // to load the full diff — what is on screen is what Apply will use.
    const FT_SECTIONS = [
      ['providersAdded', 'Providers added', 'New providers the source lists that your catalog does not have yet.'],
      ['providersChanged', 'Providers changed', 'Existing providers whose details (links, limits, gates…) changed.'],
      ['modelsAdded', 'Models added', 'New free models, under existing or newly added providers.'],
      ['modelsChanged', 'Models changed', 'Existing models whose details changed.'],
      ['modelsRetired', 'Models retired', 'Models the source says are discontinued. They stay visible, marked retired — never silently deleted.'],
      ['removedFromSource', 'Removed from source', 'Models mnfst no longer lists. Baseline-claimed ones stay in your catalog; only overlay-only ones retire.'],
      ['maskedByLocal', 'Hidden by your local override', 'Entries sync found but your local override/tombstone hides. Sync cannot bring these back — they are not counted as adds.'],
    ];
    const FT_CAT = { permanent: 'permanent free', keyless: 'keyless', trial: 'trial', credits: 'credits', unknown: 'unknown terms' };
    const ftDate = (v) => {
      if (!v) return 'never';
      const d = new Date(v);
      return Number.isNaN(d.getTime()) ? String(v)
        : d.toLocaleString('en-GB', { dateStyle: 'medium', timeStyle: 'short' });
    };
    const ftVal = (v) => {
      if (v === null || v === undefined || v === '') return '—';
      if (Array.isArray(v)) return v.length ? v.map(ftVal).join(', ') : '—';
      if (typeof v === 'object') { const s = JSON.stringify(v); return s.length > 90 ? s.slice(0, 90) + '…' : s; }
      return String(v);
    };
    const ftCatBadge = (c) => c ? html`<${Badge} key=${c}
      tone=${c === 'permanent' ? 'ok' : c === 'keyless' ? 'accent' : (c === 'trial' || c === 'credits') ? 'warn' : ''}
      title=${c === 'trial' ? 'Time-boxed offer — not a recurring free tier'
        : c === 'credits' ? 'Credit grant — not counted as recurring budget' : null}>${FT_CAT[c] || c}<//>` : null;
    const ftCall = (path, body) => apiDetailed(path, body === undefined ? { method: 'POST' }
      : { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
    const ftScrub = (e) => (typeof scrubDetail === 'function'
      ? scrubDetail((e && e.message) || e) : String((e && e.message) || e));

    function CatalogSync() {
      const load = useLoad(async () => {
        const [sync, metaR] = await Promise.all([
          apiDetailed('/v1/free-catalog/sync'),
          apiDetailed('/v1/free-catalog/meta')
            .then((value) => ({ value, error: null }))
            .catch((e) => ({ value: null, error: 'Catalog summary failed to load'
              + ((e && e.message) ? ' (' + e.message + ')' : '') + '.' })),
        ]);
        return { sync: obj(sync), meta: metaR.value ? obj(obj(metaR.value).meta) : null,
          metaError: metaR.error };
      });
      const [diff, setDiff] = useState(null);
      const [previewId, setPreviewId] = useState(null);
      const [warnings, setWarnings] = useState([]);
      const [busy, setBusy] = useState('');
      const [notice, setNotice] = useState('');
      const [actionError, setActionError] = useState('');
      const [confirm, setConfirm] = useState('');
      const [applied, setApplied] = useState(false);
      const [filter, setFilter] = useState('');
      const [expanded, setExpanded] = useState({});
      const [enabledOverride, setEnabledOverride] = useState(null);
      const s = obj(load.data && load.data.sync);
      const meta = load.data && load.data.meta;
      const src = obj(s.source);
      const srcUrl = typeof safeHttpUrl === 'function' ? safeHttpUrl(src.url) : '';
      const enabled = enabledOverride === null ? !!s.enabled : enabledOverride;
      const pending = s.pending ? obj(s.pending) : null;
      const counts = obj(diff ? obj(diff).counts : (pending && pending.counts));
      const total = FT_SECTIONS.reduce((n, [k]) => n + N(counts[k]), 0);
      const setSync = (sync) => load.setData((d) => ({ ...obj(d), sync: obj(sync) }));

      async function toggle(enabled) {
        setEnabledOverride(enabled);
        setBusy('settings'); setActionError(''); setNotice('');
        try {
          setSync(await ftCall('/v1/free-catalog/sync/settings', { enabled }));
          if (!enabled) { setDiff(null); setPreviewId(null); setConfirm(''); }
          setNotice(enabled
            ? 'Sync on. Nothing is fetched until you check (or the daily background check runs) — and nothing applies without your review.'
            : 'Sync off. Any waiting update was discarded; your current catalog is unchanged.');
        } catch (e) { setActionError('Could not change sync setting: ' + ftScrub(e)); }
        setEnabledOverride(null);
        setBusy('');
      }
      async function preview() {
        setBusy('preview'); setActionError(''); setNotice(''); setConfirm(''); setApplied(false);
        try {
          const r = obj(await ftCall('/v1/free-catalog/sync/preview'));
          setDiff(obj(r.diff)); setPreviewId(r.previewId || null);
          setWarnings(arr(r.warnings).map(String));
          if (r.sync) setSync(r.sync);
          const n = FT_SECTIONS.reduce((a, [k]) => a + N(obj(obj(r.diff).counts)[k]), 0);
          const sanityWarning = obj(obj(r.diff).sanity).warning;
          if (sanityWarning) {
            setWarnings((w) => [...w, String(sanityWarning)]);
            setNotice('Checked — this update changes most of the catalog at once, so it was NOT applied automatically. Review the changes below, then Apply update if they look right.');
          } else if (n && r.previewId) {
            const a = obj(await ftCall('/v1/free-catalog/sync/apply', { previewId: r.previewId }));
            if (a.sync) setSync(a.sync);
            setApplied(true);
            setNotice(`Catalog updated — ${fmtExact(n)} change${n === 1 ? '' : 's'} applied. New providers are listed below; local overrides still win.`);
            load.reload();
          } else setNotice('Checked — the source matches your catalog. Nothing to apply.');
        } catch (e) {
          setActionError(/409/.test((e && e.message) || '')
            ? 'Sync is off, so nothing was fetched. Turn it on first.'
            : 'Check failed: ' + ftScrub(e) + ' Your current catalog is unchanged.');
          load.reload();
        }
        setBusy('');
      }
      async function apply() {
        setBusy('apply'); setActionError('');
        try {
          const r = obj(await ftCall('/v1/free-catalog/sync/apply', { previewId }));
          if (r.sync) setSync(r.sync);
          if (r.diff) setDiff(obj(r.diff));
          setApplied(true); setConfirm('');
          setNotice('Update applied. The catalog now uses the synced overlay; your local overrides still win.');
          load.reload();
        } catch (e) {
          setConfirm('');
          if (/409/.test((e && e.message) || '')) {
            setActionError('This preview is stale — a newer check replaced it. Check for updates again and review the current changes before applying.');
            setDiff(null); setPreviewId(null); load.reload();
          } else setActionError('Apply failed: ' + ftScrub(e));
        }
        setBusy('');
      }
      async function discard() {
        setBusy('discard'); setActionError('');
        try {
          const id = previewId || (pending && pending.previewId);
          const r = obj(await ftCall('/v1/free-catalog/sync/discard', id ? { previewId: id } : {}));
          if (r.sync) setSync(r.sync);
          setDiff(null); setPreviewId(null); setConfirm(''); setWarnings([]);
          setNotice('Update discarded. Your catalog is unchanged.');
        } catch (e) {
          setConfirm('');
          setActionError(/409/.test((e && e.message) || '')
            ? 'That preview is no longer the waiting one — it may already have been replaced. Refreshing status.'
            : 'Discard failed: ' + ftScrub(e));
          load.reload();
        }
        setBusy('');
      }
      const countsHtml = html`<div class="ft-counts">${FT_SECTIONS.map(([k, label]) => html`
        <div class=${'ft-count' + (N(counts[k]) ? ' has' : '')} key=${k}>
          <b>${fmtExact(counts[k] || 0)}</b><span>${label}</span></div>`)}</div>`;
      const confirmHtml = (id) => confirm === 'apply' ? html`
        <div class="ft-confirm" role="alertdialog" aria-label="Confirm apply">
          <span>Apply this update to your catalog? Local overrides keep winning, and you can turn sync off any time.</span>
          <button type="button" class="ui-btn primary" id="ft-apply-yes" disabled=${!!busy} onClick=${apply}>${busy === 'apply' ? 'Applying…' : 'Yes, apply'}</button>
          <button type="button" class="ui-btn ghost" disabled=${!!busy} onClick=${() => setConfirm('')}>Cancel</button></div>`
        : confirm === 'discard' ? html`
        <div class="ft-confirm" role="alertdialog" aria-label="Confirm discard">
          <span>Discard this update? Your catalog stays exactly as it is.</span>
          <button type="button" class="ui-btn danger" id="ft-discard-yes" disabled=${!!busy} onClick=${discard}>${busy === 'discard' ? 'Discarding…' : 'Yes, discard'}</button>
          <button type="button" class="ui-btn ghost" disabled=${!!busy} onClick=${() => setConfirm('')}>Cancel</button></div>`
        : html`<div class="ft-actions">
          ${diff ? html`<button type="button" class="ui-btn primary" id="ft-apply" disabled=${!!busy} onClick=${() => setConfirm('apply')}>
              <span class="material-symbols-outlined" aria-hidden="true">check</span>Apply update</button>`
            : html`<button type="button" class="ui-btn primary" id="ft-review" disabled=${!!busy} onClick=${preview}>Review changes</button>`}
          <button type="button" class="ui-btn danger" id="ft-discard" disabled=${!!busy} onClick=${() => setConfirm('discard')}>Discard</button>
          ${id ? html`<span class="ui-muted ft-mono">preview ${String(id).slice(0, 12)}…</span>` : null}</div>`;
      const rowHtml = (key, e, i) => {
        e = obj(e);
        const cats = arr(e.categories).length ? arr(e.categories) : (e.category ? [e.category] : []);
        const title = key === 'maskedByLocal'
          ? (e.providerName || e.providerId || '') + (e.modelId ? ' · ' + e.modelId : ' (whole provider)')
          : e.modelId ? (e.displayName || e.modelId) : (e.providerName || e.providerId || '');
        const sub = [e.modelId && e.providerName ? e.providerName : '',
          e.providerId ? e.providerId + (e.modelId ? '/' + e.modelId : '') : '',
          e.modelCount != null ? fmtExact(e.modelCount) + ' model' + (e.modelCount === 1 ? '' : 's') : '',
          e.status && key !== 'modelsRetired' ? e.status : '',
          key === 'removedFromSource' ? (e.retired ? 'retired by this sync' : 'kept — another source still lists it') : '',
          key === 'maskedByLocal' ? (e.reason || 'local override') : ''].filter(Boolean).join(' · ');
        return html`<div class="ft-row" key=${key + i}>
          <div class="ft-row-main"><span class="ft-row-title">${title}</span>${cats.map(ftCatBadge)}</div>
          ${sub ? html`<div class="ft-row-sub">${sub}</div>` : null}
          ${arr(e.changes).map((c, j) => html`<div class="ft-change" key=${j}>
            <span class="ft-field">${obj(c).field || ''}</span>
            <span class="ft-from">${ftVal(obj(c).from)}</span><span aria-hidden="true">→</span>
            <span class="ft-to">${ftVal(obj(c).to)}</span></div>`)}
        </div>`;
      };

      if (load.loading && !load.data) return html`<${Card} title="Catalog updates">
        <${Skeleton} rows=${4} label="Loading catalog sync status" /><//>`;
      if (load.error && !load.data) return html`<${Card} title="Catalog updates">
        <${ErrorBox} message=${'Catalog sync status unavailable. ' + load.error} onRetry=${load.reload} /><//>`;
      const byCat = obj(meta && meta.modelsByCategory);
      return html`<div class="ft-page">
        ${load.data && load.data.metaError ? html`<div class="ui-error ft-warn" role="alert">${load.data.metaError} The summary counts are unknown, not zero.</div>` : null}
        ${meta ? html`<div class="ft-stats" aria-label="Catalog summary">
          <div class="ft-stat"><b>${fmtExact(meta.providerCount || 0)}</b><span>providers in catalog</span></div>
          ${['permanent', 'keyless', 'trial', 'credits', 'unknown'].filter((c) => byCat[c]).map((c) => html`
            <div class="ft-stat" key=${c}><b>${fmtExact(byCat[c])}</b><span>${FT_CAT[c]} models</span></div>`)}
          <div class="ft-stat"><b>${meta.baselineGeneratedAt ? String(meta.baselineGeneratedAt).slice(0, 10) : '—'}</b><span>built-in catalog date</span></div>
          <div class="ft-stat"><b>${meta.hasLocalOverrides ? 'yes' : 'none'}</b><span>local overrides</span></div>
        </div>
        ${arr(meta.warnings).map((w, i) => html`<div class="ui-error ft-warn" role="alert" key=${i}>${String(w)}</div>`)}` : null}
        <${Card} title="Catalog updates" labelledBy="ft-sync-h"
          sub="Sync pulls new free providers into this catalog automatically"
          chip=${html`<span class="lb3-chips">
            <${Badge} tone=${enabled ? 'ok' : ''}>${enabled ? 'sync on' : 'sync off'}<//>
            ${pending ? html`<${Badge} tone="warn">update waiting for review<//>` : null}
            ${s.hasOverlay ? html`<${Badge} tone="accent">synced overlay in use<//>`
              : html`<${Badge}>built-in catalog only<//>`}</span>`}
          actions=${html`<label class="ui-switch">
            <input type="checkbox" id="ft-enabled" checked=${enabled} disabled=${!!busy}
              onChange=${(e) => toggle(e.currentTarget.checked)} />
            <span>Check for catalog updates</span></label>`}>
          <p class="ft-brief">When on, the gateway <b>fetches</b> the free-provider list from
            ${' '}${srcUrl ? html`<a href=${srcUrl} target="_blank" rel="noopener noreferrer">${src.name || 'mnfst/awesome-free-llm-apis'}</a>`
              : (src.name || 'mnfst')} (${src.license || 'CC0-1.0'}) at most once a day and stages it for your review.
            New providers appear in this catalog automatically; your local
            overrides always win over anything sync brings in.</p>
          <p class="ft-brief ui-muted">${s.privacy || 'GET-only; no prompts, credentials, config, or telemetry are sent'}
            — the source only sees your IP address.
            ${src.dataUrl ? html` Data file: <span class="ft-mono">${src.dataUrl}</span>` : null}</p>
          <div class="ft-facts">
            ${[['Last checked', ftDate(s.lastPreviewAt)], ['Last applied', ftDate(s.lastAppliedAt)],
               ['Synced data dated', s.overlayGeneratedAt ? ftDate(s.overlayGeneratedAt) : 'no overlay yet'],
               ['Synced data fetched', s.overlayFetchedAt ? ftDate(s.overlayFetchedAt) : 'never']]
              .map(([label, value]) => html`<div class="ft-fact" key=${label}><span>${label}</span><b>${value}</b></div>`)}
          </div>
          ${s.lastError ? html`<div class="ui-error ft-warn" role="alert">
            <b>Last sync problem</b> (${ftDate(s.lastErrorAt)}): ${typeof scrubDetail === 'function' ? scrubDetail(s.lastError) : s.lastError}
            <div class="ui-muted">Your current catalog keeps serving as-is — a failed check changes nothing.</div></div>` : null}
          <div class="ft-actions">
            <button type="button" class="ui-btn primary" id="ft-check" disabled=${!enabled || !!busy} onClick=${preview}>
              <span class="material-symbols-outlined" aria-hidden="true">sync</span>${busy === 'preview' ? 'Checking…' : 'Check for updates'}</button>
            ${!enabled ? html`<span class="ui-muted">Turn sync on first — while it is off, nothing is fetched, ever.</span>` : null}
            ${pending && !diff ? html`<button type="button" class="ui-btn" id="ft-review-top" disabled=${!!busy} onClick=${preview}>
              Review waiting update (${fmtExact(total)} change${total === 1 ? '' : 's'})</button>` : null}
          </div>
          <p class="ft-brief ui-muted">A catalog is a phone book, not proof: it lists who <i>claims</i> to be free.
            Trial and credit offers are badged separately from permanent free tiers, and credits never count as recurring budget.
            Please don't abuse free tiers — one account per provider, within each provider's terms.</p>
        <//>
        ${notice ? html`<div class="ft-notice" role="status">${notice}</div>` : null}
        ${actionError ? html`<div class="ui-error" role="alert">${actionError}</div>` : null}
        ${pending && !diff ? html`<${Card} title="Update waiting for review" labelledBy="ft-pending-h"
            sub=${'fetched ' + ftDate(pending.fetchedAt) + ' · data dated ' + ftDate(pending.generatedAt)}>
            ${countsHtml}
            ${arr(pending.warnings).map((w, i) => html`<div class="ui-error ft-warn" role="alert" key=${i}>${String(w)}</div>`)}
            <p class="ft-brief">Nothing has been applied yet. Review loads the full list of changes (it re-checks the source,
              so what you review is exactly what Apply would use).</p>
            ${confirmHtml(pending.previewId)}
          <//>` : null}
        ${diff ? html`<${Card} title=${applied ? 'Applied update' : 'Review update'} labelledBy="ft-diff-h"
            chip=${html`<${Badge} tone=${total ? 'warn' : 'ok'}>${fmtExact(total)} change${total === 1 ? '' : 's'}<//>`}
            actions=${html`<label class="ui-search"><span class="material-symbols-outlined" aria-hidden="true">search</span>
              <input id="ft-filter" type="search" placeholder="Filter changes…" value=${filter}
                aria-label="Filter changes" onInput=${(e) => setFilter(e.currentTarget.value)} /></label>`}>
            ${applied ? html`<p class="ft-brief"><b>Applied.</b> Your local overrides still win over everything below.</p>`
              : html`<p class="ft-brief">This is a preview — <b>nothing has changed yet</b>. Apply writes only the synced overlay; your local overrides file is never touched.</p>`}
            ${countsHtml}
            ${obj(diff).truncated ? html`<p class="ft-brief ui-muted">Long lists are capped at 500 entries each below — the counts above are exact.</p>` : null}
            ${warnings.map((w, i) => html`<div class="ui-error ft-warn" role="alert" key=${i}>${w}</div>`)}
            ${FT_SECTIONS.map(([key, label, blurb]) => {
              const all = arr(obj(diff)[key]);
              const q = filter.trim().toLowerCase();
              const rows = q ? all.filter((e) => JSON.stringify(e).toLowerCase().includes(q)) : all;
              const shown = expanded[key] ? rows : rows.slice(0, 100);
              return html`<details class="ft-section" key=${key} open=${N(counts[key]) > 0}>
                <summary><span>${label}</span>
                  <${Badge} tone=${N(counts[key]) ? 'accent' : ''}>${fmtExact(counts[key] || 0)}<//>
                  ${q ? html`<span class="ui-muted">${fmtExact(rows.length)} match filter</span>` : null}</summary>
                <p class="ft-brief ui-muted">${blurb}</p>
                ${rows.length ? shown.map((e, i) => rowHtml(key, e, i)) : html`<p class="ui-muted">None.</p>`}
                ${rows.length > shown.length ? html`<button type="button" class="ui-btn ghost sm"
                  onClick=${() => setExpanded((x) => ({ ...x, [key]: true }))}>Show all ${fmtExact(rows.length)} listed</button>` : null}
              </details>`;
            })}
            ${applied ? null : confirmHtml(previewId)}
          <//>` : null}
      </div>`;
    }

    function FreeTiers() {
      const [q, setQ] = useState(''); const [cat, setCat] = useState('all');
      const [probeFor, setProbeFor] = useState(null);
      const [probeModel, setProbeModel] = useState('');
      const [probeBusy, setProbeBusy] = useState(false);
      const [probeResult, setProbeResult] = useState(null);
      const [addFor, setAddFor] = useState(null);
      const [addBusy, setAddBusy] = useState('');
      const [addError, setAddError] = useState('');
      const tiersLoad = useLoad(async () => obj(await api('/v1/free-tiers')));
      const discLoad = useLoad(async () => obj(await apiDetailed('/v1/discovery/candidates')));
      const tiers = arr(tiersLoad.data && tiersLoad.data.tiers).map(obj);
      const summary = obj(tiersLoad.data && tiersLoad.data.summary);
      const byCat = obj(summary.byCategory);
      const cats = ['all', ...Object.keys(byCat).sort()];
      const shown = tiers.filter((t) => !t.connected && (cat === 'all' || t.category === cat)
        && (!q.trim() || ((t.name || '') + ' ' + (t.provider || '') + ' ' + arr(t.models).join(' '))
          .toLowerCase().includes(q.trim().toLowerCase())));
      const candidates = arr(discLoad.data && discLoad.data.candidates).map(obj);
      const discMeta = obj(discLoad.data);
      const quotaText = (quota) => {
        const o = obj(quota);
        const parts = [['rpm', 'req/min'], ['rpd', 'req/day'], ['tpm', 'tok/min'],
          ['tpd', 'tok/day'], ['monthly_token_budget', 'tok/month']]
          .filter(([k]) => o[k] != null && Number.isFinite(Number(o[k])))
          .map(([k, unit]) => fmtExact(o[k]) + ' ' + unit);
        return parts.length ? parts.join(' · ') : '—';
      };
      const verdictTone = (v) => (v === 'free' ? 'ok' : v === 'paid_or_invalid' ? 'err' : 'warn');
      const openProviders = (provider) => {
        // Push a new history entry: replacing the Free Tiers entry made
        // Back skip it and land on whatever tab came before.
        window.__hostTab = { ...(window.__hostTab || {}), providers: null };
        if (typeof setPage === 'function') setPage('providers', { push: true, search: provider });
      };
      async function onboard(tier, body) {
        const r = obj(await apiDetailed('/v1/free-catalog/providers/'
          + encodeURIComponent(tier.provider) + '/onboarding/add', {
          method: 'POST', headers: { 'content-type': 'application/json' },
          body: JSON.stringify(body || {}) }));
        toast((tier.name || tier.provider) + ' added to your providers');
        setAddFor(null); tiersLoad.reload();
        return r;
      }
      async function addClick(tier) {
        if (addBusy) return;
        setAddBusy(tier.provider); setAddError('');
        try {
          const d = obj(await apiDetailed('/v1/free-catalog/providers/' + encodeURIComponent(tier.provider)));
          const p = obj(d.provider);
          if (p.requiresExecutor) { setAddFor({ tier, p, executor: true }); return; }
          if (p.authType === 'oauth' || p.authType === 'cookie') { openProviders(tier.provider); return; }
          if (p.keyRequired === false && p.resolvedBaseUrl) { await onboard(tier, {}); return; }
          setAddFor({ tier, p, base: p.resolvedBaseUrl || '' });
        } catch (e) { toast(ftScrub(e), false); }
        finally { setAddBusy(''); }
      }
      async function addSubmit() {
        if (!addFor || addBusy) return;
        const keyEl = document.getElementById('ft-add-key');
        const baseEl = document.getElementById('ft-add-base');
        const body = {};
        if (keyEl && keyEl.value.trim()) body.apiKey = keyEl.value.trim();
        if (baseEl && baseEl.value.trim()) body.baseUrl = baseEl.value.trim();
        setAddBusy(addFor.tier.provider); setAddError('');
        try { await onboard(addFor.tier, body); }
        catch (e) { setAddError(ftScrub(e)); }
        finally { if (keyEl) keyEl.value = ''; setAddBusy(''); }
      }
      async function refreshDiscovery() {
        try {
          const j = obj(await apiDetailed('/v1/discovery/candidates?refresh=1'));
          discLoad.setData(j);
          toast('Discovery catalogs refreshed');
        } catch (e) { toast((e && e.message) || 'Discovery refresh failed', false); }
      }
      async function runProbe() {
        const c = probeFor;
        if (!c || probeBusy) return;
        const keyInput = document.getElementById('lb3-probe-key');
        let key = keyInput ? keyInput.value.trim() : '';
        if (keyInput) keyInput.value = '';
        const model = probeModel.trim();
        setProbeBusy(true); setProbeResult(null);
        const scrubKey = (s) => {
          const raw = key ? String(s ?? '').split(key).join('••••') : s;
          return typeof scrubDetail === 'function' ? scrubDetail(raw) : String(raw ?? '');
        };
        try {
          const payload = { id: c.id };
          if (key) payload.api_key = key;
          if (model) payload.model = model;
          const j = obj(await apiDetailed('/v1/discovery/probe', {
            method: 'POST', headers: { 'content-type': 'application/json' },
            body: JSON.stringify(payload),
          }));
          const probe = obj(j.probe);
          setProbeResult({ probe, eligible: j.auto_free_eligible, cached: j.cached,
            note: scrubKey(j.note), detail: scrubKey(probe.detail) });
          discLoad.setData((prev) => {
            const next = { ...obj(prev) };
            next.candidates = arr(next.candidates).map((x) => {
              const row = { ...obj(x) };
              if (row.id !== c.id) return row;
              row.last_probe = probe;
              if (typeof j.auto_free_eligible === 'boolean') row.auto_free_eligible = j.auto_free_eligible;
              if (probe.verdict === 'free' || probe.verdict === 'paid_or_invalid') {
                row.verified_by = 'probe';
                row.verified_at_ms = probe.at_ms || Date.now();
              }
              return row;
            });
            return next;
          });
        } catch (e) {
          setProbeResult({ error: scrubKey(e && e.message ? e.message : e) });
        } finally {
          key = '';
          const input = document.getElementById('lb3-probe-key');
          if (input) input.value = '';
          setProbeBusy(false);
        }
      }
      const probeModels = probeFor ? arr(probeFor.models).map(String).filter(Boolean) : [];
      return html`<${Shell} title="Free Tier Catalog"
        sub="Free providers not in your catalog yet — Add onboards in one click"
        actions=${html`<${Button} variant="primary" icon="refresh" onClick=${() => { tiersLoad.reload(); discLoad.reload(); }}>Refresh<//>`}>
        <${Toolbar} label="Free tier controls" standalone wrap>
          <div class="lb3-search"><${Search} id="lb3-ft-q" label="Search free providers"
            placeholder="Search provider or model…" value=${q} onInput=${setQ} /></div>
          <${Field} id="lb3-ft-cat" label="Category">
            <select class="ui-select" id="lb3-ft-cat" value=${cat}
              onChange=${(e) => setCat(e.currentTarget.value)}>
              ${cats.map((c) => html`<option key=${c} value=${c}>${c} (${c === 'all' ? tiers.length : byCat[c]})</option>`)}
            </select><//>
          <${Spacer} />
          <span class="ui-small ui-muted" role="status">${shown.length} not yet added</span>
        <//>
        <${CatalogSync} />
        ${tiersLoad.error ? html`<${ErrorBox} message=${tiersLoad.error} onRetry=${tiersLoad.reload} />`
        : tiersLoad.loading && !tiersLoad.data ? html`<${Skeleton} rows=${6} label="Loading free tiers" />`
        : html`
          <div class="lb3-kpis">
            <${Kpi} icon="request_quote" label="Free-tier providers" value=${fmtExact(summary.freeProviders ?? tiers.length)}
              sub=${fmtExact(summary.connected || 0) + ' already in your catalog (hidden)'} />
            <${Kpi} icon="link" label="Enabled accounts"
              value=${fmtExact(tiers.reduce((a, t) => a + N(t.enabledConnections), 0))}
              sub=${'of ' + fmtExact(tiers.reduce((a, t) => a + N(t.totalConnections), 0)) + ' total accounts'} />
            <${Kpi} icon="category" label="Categories" value=${fmtExact(Object.keys(byCat).length)}
              sub=${Object.entries(byCat).map(([k, v]) => k + ' ' + v).join(' · ') || '—'} />
          </div>
          ${tiersLoad.data.headlineReason ? html`<p class="lb3-note">Headline budget: ${tiersLoad.data.headlineTokensPerMonth == null
            ? 'not summed — ' + tiersLoad.data.headlineReason
            : fmtCompact(tiersLoad.data.headlineTokensPerMonth) + ' tokens/month'}</p>` : null}
          ${shown.length ? html`<div class="lb3-grid">${shown.map((t) => {
            const models = arr(t.models).map(String).filter(Boolean);
            return html`<article class="ui-card" key=${t.provider}>
              <div class="ui-card-body lb3-form">
                <div class="lb3-cardtitle">
                  <span class="lb3-avatar" aria-hidden="true">${String(t.iconText || (t.name || t.provider || '?').slice(0, 1)).slice(0, 2)}</span>
                  <b>${t.name || t.provider}</b><${Spacer} />
                  <${Badge} tone="ok">Free<//>
                </div>
                ${t.freeNote ? html`<p class="lb3-note">${t.freeNote}</p>` : null}
                <div class="lb3-chips">
                  <${Badge} tone="accent">${t.category || 'apikey'}<//>
                  ${arr(t.capabilityTags).map((k) => html`<${Badge} key=${k}>${k}<//>`)}
                  <${Badge}>${models.length} free models<//>
                </div>
                ${models.length ? html`<details><summary aria-label=${models.length + ' free models for ' + (t.name || t.provider)}>
                    ${models.length} free models</summary>
                    <ul class="lb3-models" tabindex="0">${models.map((m) => html`<li key=${m}>${m}</li>`)}</ul>
                  </details>` : null}
                <div class="lb3-actions">
                  ${extLink(t.website, 'Site')}
                  <${Button} variant="primary" sm disabled=${!!addBusy}
                    onClick=${() => addClick(t)}>${addBusy === t.provider ? 'Adding…' : 'Add'}<//>
                </div>
              </div>
            </article>`;
          })}</div>`
          : html`<${Empty} icon="request_quote" title="No free-tier providers match"
              text="Clear the search or filters."
              action=${html`<${Button} variant="ghost" onClick=${() => { setQ(''); setCat('all'); }}>Clear filters<//>`} />`}`}
        <${Card} title="Discovered candidates"
          sub="Free providers found in external catalogs — candidates only, never auto-enabled"
          actions=${html`<${Button} variant="ghost" icon="refresh" onClick=${refreshDiscovery}>Refresh catalogs<//>`}>
          <p class="lb3-note" role="status">${discMeta.total ?? candidates.length} candidates ·
            ${discMeta.auto_free_eligible ?? candidates.filter((c) => c.auto_free_eligible).length} auto-free eligible.
            Probe one, then create a provider connection to use it.</p>
          ${discMeta.refresh_error ? html`<div class="ui-error" role="alert">Catalog refresh failed — showing the last saved list.
            ${typeof scrubDetail === 'function' ? scrubDetail(discMeta.refresh_error) : ''}</div>` : null}
          ${discMeta.refreshed ? html`<p class="lb3-note" role="status">Catalogs refreshed.</p>` : null}
          ${discLoad.error ? html`<${ErrorBox} message=${discLoad.error} onRetry=${discLoad.reload} />`
          : discLoad.loading && !discLoad.data ? html`<${Skeleton} rows=${5} label="Loading discovered candidates" />`
          : html`<${DataTable} caption="Discovered candidates" wrapLabel="Discovered candidates, scrollable"
              cols=${[{ key: 'candidate', label: 'Candidate' }, { key: 'guard', label: 'Guard' },
                { key: 'data', label: 'Data / card' }, { key: 'quota', label: 'Quota' },
                { key: 'models', label: 'Models' }, { key: 'eligibility', label: 'Eligibility' },
                { key: 'probe', label: 'Last probe' }, { key: 'links', label: 'Links' },
                { key: 'actions', label: 'Actions' }]}
              rows=${candidates} rowKey=${(r, i) => r.id || i}
              empty=${html`<${Empty} icon="travel_explore" title="No discovered candidates yet"
                text="Refresh pulls the external catalogs." />`}
              render=${(c, col) => {
                const guard = obj(c.guard); const reasons = arr(guard.reasons).map(String).filter(Boolean);
                const probe = obj(c.last_probe); const models = arr(c.models).map(String).filter(Boolean);
                const sources = arr(c.sources).map(String).filter(Boolean);
                const verified = [c.verified_by ? 'verified: ' + c.verified_by : '',
                  c.verified_at_ms ? when(c.verified_at_ms) : '',
                  c.catalog_verified_at ? 'catalog: ' + c.catalog_verified_at : ''].filter(Boolean);
                if (col.key === 'candidate') return html`<div><b>${c.name || c.id}</b>
                  <${Badge} tone="accent">${c.category || '—'}<//>
                  ${c.offering ? html`<div class="lb3-detail">${c.offering}</div>` : null}
                  ${c.limits ? html`<div class="lb3-detail">${c.limits}</div>` : null}
                  ${verified.length ? html`<div class="lb3-detail">${verified.join(' · ')}</div>` : null}</div>`;
                if (col.key === 'guard') return html`<div>
                  <${Badge} status=${guard.blocked ? 'error' : 'ok'}>${guard.blocked ? 'guard blocked' : 'guard clear'}<//>
                  ${reasons.map((r) => html`<div class="lb3-detail" key=${r}>${r}</div>`)}</div>`;
                if (col.key === 'data') return html`<div class="lb3-detail">
                  trains on data: ${c.trains_on_data == null ? 'unknown' : c.trains_on_data ? 'yes' : 'no'}<br />
                  card required: ${c.card_required == null ? 'unknown' : c.card_required ? 'yes' : 'no'}</div>`;
                if (col.key === 'quota') return html`<span class="lb3-detail">${quotaText(c.quota)}</span>`;
                if (col.key === 'models') return models.length
                  ? html`<details><summary aria-label=${models.length + ' models for ' + (c.name || c.id)}>${models.length} models</summary>
                      <ul class="lb3-models" tabindex="0">${models.map((m) => html`<li key=${m}>${m}</li>`)}</ul></details>`
                  : '—';
                if (col.key === 'eligibility') return html`<div class="lb3-chips">
                  <${Badge} status=${c.auto_free_eligible ? 'ok' : ''}>${c.auto_free_eligible ? 'auto-free eligible' : 'not auto-free eligible'}<//>
                  <${Badge} status=${c.enabled ? 'ok' : ''}>${c.enabled ? 'enabled' : 'disabled'}<//>
                  ${c.source ? html`<span class="lb3-detail">source: ${c.source}${sources.length ? ' (' + sources.length + ')' : ''}</span>` : null}</div>`;
                if (col.key === 'probe') return c.last_probe
                  ? html`<div><${Badge} tone=${verdictTone(probe.verdict)}>${probe.verdict || 'unknown'}<//>
                      ${probe.status != null ? html`<span class="lb3-detail"> HTTP ${probe.status}</span>` : null}
                      ${probe.at_ms ? html`<div class="lb3-detail">${when(probe.at_ms)}</div>` : null}
                      ${probe.detail ? html`<div class="lb3-detail">${String(typeof scrubDetail === 'function' ? scrubDetail(probe.detail) : probe.detail).slice(0, 120)}</div>` : null}</div>`
                  : html`<span class="lb3-detail">not probed</span>`;
                if (col.key === 'links') return html`<div class="lb3-actions">
                  ${extLink(c.key_url, 'Get key')}${extLink(c.url, 'Site')}${extLink(c.api_base_url, 'API')}
                  ${sources.slice(0, 2).map((s, i) => extLink(s, 'Source ' + (i + 1)))}</div>`;
                return html`<${Button} variant="ghost" sm ariaLabel=${'Probe ' + (c.name || c.id)}
                  onClick=${() => { setProbeFor(c); setProbeModel(models[0] || ''); setProbeResult(null); }}>Probe<//>`;
              }} />`}
        <//>
        <${Drawer} open=${!!addFor} title=${addFor ? 'Add — ' + (addFor.tier.name || addFor.tier.provider) : 'Add'}
          onClose=${() => setAddFor(null)}
          footer=${addFor && !addFor.executor ? html`<div class="lb3-actions">
            <${Button} variant="ghost" onClick=${() => setAddFor(null)}>Cancel<//>
            <${Button} variant="primary" disabled=${!!addBusy} onClick=${addSubmit}>${addBusy ? 'Adding…' : 'Add provider'}<//>
          </div>` : null}>
          ${addFor ? html`<div class="lb3-form">
            ${addFor.executor ? html`<p class="lb3-note">This provider has no OpenAI-compatible API root — it needs a dedicated executor and cannot be added yet.</p>`
            : html`
            <p class="lb3-note">One click adds the connection with catalog quota defaults and keeps only models that answer.</p>
            ${addFor.p.keyRequired !== false ? html`<${Field} id="ft-add-key" label="API key">
              <input class="ui-input" type="password" id="ft-add-key" autocomplete="off" /><//>` : null}
            ${!addFor.p.resolvedBaseUrl ? html`<${Field} id="ft-add-base" label="Base URL">
              <input class="ui-input" id="ft-add-base" autocomplete="off" placeholder="https://…/v1" /><//>` : null}
            ${addError ? html`<div class="ui-error" role="alert">${addError}</div>` : null}`}
          </div>` : null}
        <//>
        <${Drawer} open=${!!probeFor} title=${probeFor ? 'Probe — ' + (probeFor.name || probeFor.id) : 'Probe'}
          onClose=${() => { const i = document.getElementById('lb3-probe-key'); if (i) i.value = ''; setProbeFor(null); }}
          footer=${html`<div class="lb3-actions">
            <${Button} variant="ghost" onClick=${() => setProbeFor(null)}>Cancel<//>
            <${Button} variant="primary" disabled=${probeBusy} onClick=${runProbe}>${probeBusy ? 'Probing…' : 'Probe'}<//>
          </div>`}>
          ${probeFor ? html`<div class="lb3-form">
            <p class="lb3-note">Sends one 1-token chat request to this candidate and records whether it
              answers for free. Probing never enables the candidate.</p>
            <${Field} id="lb3-probe-model" label="Model (optional)" help="Defaults to the first listed model.">
              <input class="ui-input" id="lb3-probe-model" list="lb3-probe-models" value=${probeModel}
                autocomplete="off" onInput=${(e) => setProbeModel(e.currentTarget.value)} />
              <datalist id="lb3-probe-models">${probeModels.map((m) => html`<option key=${m} value=${m}></option>`)}</datalist>
            <//>
            <${Field} id="lb3-probe-key" label="API key (optional)"
              help="Leave blank to probe unauthenticated. Sent only to this candidate (https only), never stored, logged, or shown back.">
              <input class="ui-input" type="password" id="lb3-probe-key" autocomplete="off" />
            <//>
            <div aria-live="polite">
              ${probeBusy ? html`<${Skeleton} rows=${2} label="Probing candidate" />` : null}
              ${probeResult && probeResult.error ? html`<div class="ui-error" role="alert">Probe failed. ${probeResult.error}</div>` : null}
              ${probeResult && probeResult.probe ? html`<div class="lb3-form" role="status">
                <div class="lb3-chips">
                  <${Badge} tone=${verdictTone(probeResult.probe.verdict)}>${probeResult.probe.verdict || 'unknown'}<//>
                  ${probeResult.probe.status != null ? html`<span class="lb3-detail">HTTP ${probeResult.probe.status}</span>` : null}
                  <${Badge} status=${probeResult.eligible ? 'ok' : ''}>${probeResult.eligible ? 'auto-free eligible' : 'not auto-free eligible'}<//>
                  ${probeResult.cached ? html`<${Badge}>cached verdict<//>` : null}
                </div>
                ${probeResult.detail ? html`<p class="lb3-note">${probeResult.detail}</p>` : null}
                ${probeResult.note ? html`<p class="lb3-note">${probeResult.note}</p>` : null}
              </div>` : null}
            </div>
          </div>` : null}
        <//>
      <//>`;
    }

    function QuotaShare() {
      const [q, setQ] = useState(''); const [tier, setTier] = useState('all');
      const [sort, setSort] = useState({ key: 'provider', dir: 'asc' });
      const load = useLoad(async () => obj(await api('/v1/quota-share')));
      const shares = arr(load.data && load.data.shares).map(obj);
      const tiers = ['all', ...new Set(shares.map((s) => s.tier || 'unknown'))].sort();
      let rows = shares.filter((s) => (tier === 'all' || (s.tier || 'unknown') === tier)
        && (!q.trim() || String(s.provider || '').toLowerCase().includes(q.trim().toLowerCase())));
      rows = [...rows].sort((a, b) => {
        const av = a[sort.key], bv = b[sort.key];
        const cmp = typeof av === 'number' || typeof bv === 'number'
          ? N(av) - N(bv) : String(av || '').localeCompare(String(bv || ''));
        return sort.dir === 'asc' ? cmp : -cmp;
      });
      const onSort = (key) => setSort((s) => ({ key, dir: s.key === key && s.dir === 'asc' ? 'desc' : 'asc' }));
      const cooling = shares.filter((s) => N(s.cooldownMs) > 0);
      return html`<${Shell} title="Quota share"
        sub="How each provider's budget is shared across your API keys"
        actions=${html`<${Button} variant="primary" icon="refresh" onClick=${load.reload}>Refresh<//>`}>
        <${Toolbar} label="Quota share controls" standalone wrap>
          <div class="lb3-search"><${Search} id="lb3-qs-q" label="Search providers"
            placeholder="Search providers…" value=${q} onInput=${setQ} /></div>
          <${Field} id="lb3-qs-tier" label="Tier">
            <select class="ui-select" id="lb3-qs-tier" value=${tier}
              onChange=${(e) => setTier(e.currentTarget.value)}>
              ${tiers.map((t) => html`<option key=${t} value=${t}>${t === 'all' ? 'All tiers' : t}</option>`)}
            </select><//>
          <${Spacer} />
          <span class="ui-small ui-muted" role="status">${rows.length} of ${shares.length} shared providers</span>
        <//>
        ${load.error ? html`<${ErrorBox} message=${load.error} onRetry=${load.reload} />`
        : load.loading && !load.data ? html`<${Skeleton} rows=${6} label="Loading quota share" />`
        : html`
          <div class="lb3-kpis">
            <${Kpi} icon="key" label="Registered keys" value=${fmtExact(load.data.totalKeys)}
              sub=${fmtExact(load.data.enabledKeys) + ' enabled'} />
            <${Kpi} icon="pie_chart" label="Shared providers" value=${fmtExact(shares.length)}
              sub="with quota overrides" />
            <${Kpi} icon="speed" label="Window hits"
              value=${fmtCompact(shares.reduce((a, s) => a + N(s.windowHits), 0))}
              title=${fmtExact(shares.reduce((a, s) => a + N(s.windowHits), 0))}
              sub="current rate windows" />
            <${Kpi} icon="swap_calls" label="In-flight"
              value=${fmtExact(shares.reduce((a, s) => a + N(s.inFlight), 0))}
              sub=${cooling.length ? cooling.length + ' provider(s) cooling down' : 'none cooling down'}
              tone=${cooling.length ? 'warn' : null} />
          </div>
          <${Card} title="Shared budgets" sub="One shared budget per provider; per-key split is advisory">
            <${DataTable} caption="Quota share by provider" wrapLabel="Quota share, scrollable"
              cols=${[{ key: 'provider', label: 'Provider', sortable: true },
                { key: 'sharedRpm', label: 'Shared rpm', align: 'right', sortable: true },
                { key: 'keysInPool', label: 'Keys in pool', align: 'right', sortable: true },
                { key: 'perKeyRpm', label: 'Advisory per-key rpm', align: 'right', sortable: true },
                { key: 'windowHits', label: 'Window use', sortable: true },
                { key: 'concurrent', label: 'Concurrent', align: 'right', sortable: true },
                { key: 'cooldownMs', label: 'Cooldown', align: 'right', sortable: true },
                { key: 'tier', label: 'Tier', sortable: true }]}
              rows=${rows} rowKey=${(r) => r.provider} sort=${sort} onSort=${onSort}
              empty=${html`<${Empty} icon="pie_chart" title=${shares.length ? 'No providers match' : 'No quota overrides yet'}
                text=${shares.length ? 'Clear the search or tier filter.' : 'Set one on the Provider quota page.'} />`}
              render=${(r, c) => {
                if (c.key === 'provider') return html`<b>${r.provider || '—'}</b>`;
                if (c.key === 'windowHits') {
                  const pct = N(r.sharedRpm) ? (N(r.windowHits) / N(r.sharedRpm)) * 100 : 0;
                  return html`<div class="lb3-share"><${ShareBar} inline label=${(r.provider || '') + ' window use'}
                    pct=${pct} tone=${pct >= 90 ? 'err' : pct >= 75 ? 'warn' : null} />
                    <span class="lb3-detail">${fmtExact(r.windowHits)} / ${fmtExact(r.sharedRpm)} (${pct.toFixed(0)}%)</span></div>`;
                }
                if (c.key === 'concurrent') return fmtExact(r.inFlight) + ' / ' + fmtExact(r.concurrent);
                if (c.key === 'cooldownMs') return N(r.cooldownMs) > 0
                  ? html`<${Badge} status="cooldown" dot>${secs(r.cooldownMs)}<//>` : '—';
                if (c.key === 'tier') return html`<${Badge}>${r.tier || 'unknown'}<//>`;
                return fmtExact(r[c.key]);
              }} />
          <//>
          ${load.data.note ? html`<p class="lb3-note">${load.data.note}</p>` : null}`}
      <//>`;
    }

    function RoutingTrace() {
      const [q, setQ] = useState(''); const [view, setView] = useState('all');
      const [limit, setLimit] = useState('100');
      const [detail, setDetail] = useState(null);
      const load = useLoad(async () => obj(await api('/v1/routing/trace?limit=' + limit)), [limit]);
      const traces = arr(load.data && load.data.traces).map(obj);
      const rows = traces.filter((t) => {
        const isErr = N(t.status) >= 400;
        if (view === 'ok' && isErr) return false;
        if (view === 'errors' && !isErr) return false;
        if (view === 'fallback' && !t.fallback) return false;
        if (!q.trim()) return true;
        const hay = (t.model || '') + ' ' + (t.provider || '') + ' '
          + arr(t.candidate_chain).map((c) => (obj(c).provider || '') + '/' + (obj(c).model || '')).join(' ');
        return hay.toLowerCase().includes(q.trim().toLowerCase());
      });
      const errors = traces.filter((t) => N(t.status) >= 400).length;
      const fallbacks = traces.filter((t) => t.fallback).length;
      const avgMs = traces.length
        ? Math.round(traces.reduce((a, t) => a + N(t.latency_ms), 0) / traces.length) : 0;
      const chainText = (t) => arr(t.candidate_chain).map((c) => {
        const x = obj(c);
        return (x.position ? x.position + '. ' : '') + (x.provider || '?') + (x.model ? '/' + x.model : '');
      }).join(' → ') || 'direct';
      return html`<${Shell} title="Radar · route tracing"
        sub="Recent requests with the candidate chain resolved for them"
        actions=${html`<${Button} variant="primary" icon="refresh" onClick=${load.reload}>Refresh<//>`}>
        <${Toolbar} label="Route trace controls" standalone wrap>
          <div class="lb3-search"><${Search} id="lb3-rt-q" label="Search traces"
            placeholder="Search model, provider or chain…" value=${q} onInput=${setQ} /></div>
          <${Segmented} label="Result" value=${view} onChange=${setView}
            options=${[{ value: 'all', label: 'All' }, { value: 'ok', label: 'OK' },
              { value: 'errors', label: 'Errors', count: errors || null },
              { value: 'fallback', label: 'Fallback', count: fallbacks || null }]} />
          <${Field} id="lb3-rt-limit" label="Limit">
            <select class="ui-select" id="lb3-rt-limit" value=${limit}
              onChange=${(e) => setLimit(e.currentTarget.value)}>
              ${['50', '100', '250', '500'].map((n) => html`<option key=${n} value=${n}>${n}</option>`)}
            </select><//>
          <${Spacer} />
          <span class="ui-small ui-muted" role="status">${rows.length} of ${load.data && load.data.count != null ? load.data.count : traces.length} traces</span>
        <//>
        ${load.error ? html`<${ErrorBox} message=${load.error} onRetry=${load.reload} />`
        : load.loading && !load.data ? html`<${Skeleton} rows=${6} label="Loading route traces" />`
        : html`
          <div class="lb3-kpis">
            <${Kpi} icon="radar" label="Traces" value=${fmtExact(traces.length)}
              sub=${'limit ' + limit + ' · newest first'} />
            <${Kpi} icon="error" label="Errors" value=${fmtExact(errors)}
              tone=${errors ? 'err' : null}
              sub=${traces.length ? (errors / traces.length * 100).toFixed(1) + '% of traces' : '—'} />
            <${Kpi} icon="alt_route" label="Fallback" value=${fmtExact(fallbacks)}
              sub="served after a failure" />
            <${Kpi} icon="timer" label="Avg latency" value=${fmtExact(avgMs) + ' ms'}
              sub=${fmtCompact(traces.reduce((a, t) => a + N(t.prompt_tokens) + N(t.completion_tokens), 0))
                + ' tokens · ' + fmtCompact(traces.reduce((a, t) => a + N(t.tokens_saved), 0)) + ' saved'} />
          </div>
          <${Card} title="Recent routing decisions"
            sub="Chain is resolved from current config; per-attempt diagnostics are not returned yet">
            <${DataTable} caption="Route traces" wrapLabel="Route traces, scrollable"
              cols=${[{ key: 'ts', label: 'Time' }, { key: 'model', label: 'Model' },
                { key: 'provider', label: 'Served by' }, { key: 'position', label: 'Position', align: 'right' },
                { key: 'chain', label: 'Chain' }, { key: 'status', label: 'Status' },
                { key: 'tokens', label: 'In / out', align: 'right' },
                { key: 'saved', label: 'Saved', align: 'right' },
                { key: 'ms', label: 'Latency', align: 'right' }]}
              rows=${rows} rowKey=${(r, i) => (r.ts_ms || '') + '-' + i}
              empty=${html`<${Empty} icon="radar" title=${traces.length ? 'No traces match' : 'No requests recorded yet'}
                text=${traces.length ? 'Clear the search or result filter.' : 'Traces appear after the gateway serves traffic.'} />`}
              render=${(t, c) => {
                if (c.key === 'ts') return time(t.ts_ms);
                if (c.key === 'model') return html`<button type="button" class="lb3-linkbtn"
                  aria-label=${'Trace detail for ' + (t.model || 'request')}
                  onClick=${() => setDetail(t)}>${t.model || '—'}</button>`;
                if (c.key === 'provider') return html`<span>${t.provider || '—'}
                  ${t.provider_healthy === true ? html`<${Badge} status="ok" dot>healthy<//>`
                    : t.provider_healthy === false ? html`<${Badge} status="cooldown" dot>cooling<//>` : null}
                  ${t.fallback ? html`<${Badge} tone="warn">fallback<//>` : null}</span>`;
                if (c.key === 'position') return t.served_position
                  ? t.served_position + '/' + (t.chain_len || arr(t.candidate_chain).length) : '—';
                if (c.key === 'chain') return html`<span class="lb3-detail">${chainText(t)}</span>`;
                if (c.key === 'status') return statusBadge(t.status);
                if (c.key === 'tokens') return fmtCompact(t.prompt_tokens) + ' / ' + fmtCompact(t.completion_tokens);
                if (c.key === 'saved') return fmtCompact(t.tokens_saved);
                return N(t.latency_ms) ? fmtExact(t.latency_ms) + ' ms' : '—';
              }} />
          <//>
          <p class="lb3-note">${fmtExact(traces.filter((t) => t.stream).length)} streamed ·
            ${fmtExact(traces.filter((t) => t.compressed).length)} compressed ·
            per-attempt account/egress/skip reasons are transient and not returned.</p>`}
        <${Drawer} open=${!!detail} title=${detail ? 'Trace — ' + (detail.model || '') : 'Trace'}
          onClose=${() => setDetail(null)}
          footer=${html`<${Button} variant="ghost" onClick=${() => setDetail(null)}>Close<//>`}>
          ${detail ? html`<div class="lb3-form">
            <div class="lb3-chips">${statusBadge(detail.status)}
              ${detail.fallback ? html`<${Badge} tone="warn">fallback<//>` : null}
              ${detail.stream ? html`<${Badge}>stream<//>` : null}
              ${detail.compressed ? html`<${Badge}>compressed<//>` : null}
              ${detail.provider_healthy === true ? html`<${Badge} status="ok" dot>provider healthy<//>`
                : detail.provider_healthy === false ? html`<${Badge} status="cooldown" dot>provider cooling<//>` : null}
            </div>
            <dl class="lb3-form">
              <div><dt class="lb3-detail">Time</dt><dd>${when(detail.ts_ms)}</dd></div>
              <div><dt class="lb3-detail">Served by</dt><dd>${detail.provider || '—'}
                ${detail.served_position ? ' · position ' + detail.served_position + '/' + (detail.chain_len || arr(detail.candidate_chain).length) : ''}</dd></div>
              <div><dt class="lb3-detail">Latency</dt><dd>${fmtExact(detail.latency_ms)} ms</dd></div>
              <div><dt class="lb3-detail">Tokens</dt><dd>${fmtExact(detail.prompt_tokens)} in ·
                ${fmtExact(detail.completion_tokens)} out · ${fmtExact(detail.tokens_saved)} saved</dd></div>
              <div><dt class="lb3-detail">Candidate chain</dt><dd class="lb3-detail">${chainText(detail)}</dd></div>
            </dl>
          </div>` : null}
        <//>
      <//>`;
    }


    const App = { appearance: Appearance, embeddedservices: Embedded,
      freetiers: FreeTiers, quotashare: QuotaShare, routingtrace: RoutingTrace }[kind];
    render(html`<${App} />`, host);
    (window.__pageCleanups = window.__pageCleanups || []).push(() => render(null, host));
  }

  const page = (kind, title) => ({
    title,
    body() { return '<div id="lb3-' + kind + '-root"><div class="ui-page">'
      + '<div class="ui-skel" style="height:22px;width:40%"></div></div></div>'; },
    after() { const host = document.getElementById('lb3-' + kind + '-root');
      if (host) mount(kind, host); },
  });
  const reg = (id, p) => { if (typeof window.registerPage === 'function') window.registerPage(id, p);
    else if (typeof PAGES !== 'undefined') PAGES[id] = p; };
  reg('appearance', page('appearance', 'Settings · Appearance'));
  reg('embeddedservices', page('embeddedservices', 'Embedded Services'));
  reg('freetiers', page('freetiers', 'Free Tiers'));
  reg('quotashare', page('quotashare', 'Quota Share'));
  reg('routingtrace', page('routingtrace', 'Radar · route tracing'));
})();
