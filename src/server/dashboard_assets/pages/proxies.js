// pages/proxies.js — Proxy pool.
//
// One place for every egress the gateway can dial: plain http/socks5 tunnels
// and Cloudflare relays. Mirrors pages/providers.js conventions: IIFE,
// page stylesheet via uiStyle (with the providers.js fallback shape), api()
// for fetches, esc() for interpolation, one toolbar row, four states
// (loading skeleton / empty / error with retry / populated).
//
// Backend (src/server/proxies_admin.rs):
//   GET    /v1/proxies                     masked pool + provider_assignments + upstream
//   POST   /v1/proxies                     {name, kind, url, username?, password?, relay_token?, enabled}
//   PATCH  /v1/proxies/{id}                partial; null clears a credential
//   DELETE /v1/proxies/{id}                {deleted, unassigned_providers, upstream_disabled}
//   PUT    /v1/proxies/upstream            {enabled, proxy_id} global chain (GET shape embedded above)
//   POST   /v1/proxies/{id}/test           probe; persists last_ok_ms / latency_ms / last_error
//   GET|PUT /v1/providers/{provider}/proxy provider-level assignment (owned by the provider page)
//
// Reads are masked server-side (url, has_username/has_password/has_relay_token,
// never the credential itself). This page renders the masked URL as returned
// and never tries to unmask it; the edit drawer therefore sends a credential
// field only when the operator typed one (blank = keep), and an explicit
// "clear" checkbox sends null, which is the only way to remove one.
(function () {
  'use strict';

  // ── page stylesheet (scoped .px-*; providers.js keeps its own pv-*) ───────
  const CSS = `
#px-page { padding: 0 0 var(--sp-6); max-width: none; }
#px-toolbar { position: relative; overflow: visible; border-bottom: 0; flex-wrap: nowrap; }
.px-search { flex: 1 1 220px; max-width: 340px; min-width: 0; }
.px-name { display: block; max-width: 200px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.px-url { max-width: 270px; }
.px-url .ui-mono { display: block; max-width: 270px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: 11.5px; color: var(--color-text-muted); }
.px-table-wrap { overflow-x: auto; }
.px-col-kind { width: 132px; white-space: nowrap; }
.px-col-state { width: 176px; }
.px-col-used { width: 132px; }
.px-col-used > span { display: block; max-width: 132px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.px-col-acts { width: 128px; }
.px-acts { display: flex; justify-content: flex-end; gap: 2px; opacity: .5; }
.ui-tbl tbody tr:hover .px-acts, .ui-tbl tbody tr:focus-within .px-acts { opacity: 1; }
.px-probe-err { display: block; max-width: 176px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.px-state { display: flex; flex-direction: column; align-items: flex-start; gap: 3px; }
.px-empty-actions { display: flex; gap: var(--sp-2); justify-content: center; margin-top: var(--sp-1); }
.px-assign-empty { padding: var(--sp-3) var(--sp-4); }
.px-assign-note { padding: var(--sp-2) var(--sp-4) var(--sp-3); }
.px-check { display: flex; align-items: center; gap: 6px; font-size: var(--fs-3); color: var(--color-text-main); }
.px-check input[type="checkbox"] { accent-color: var(--color-primary); }
.px-switch-row { display: flex; align-items: center; gap: var(--sp-2); font-size: var(--fs-3); color: var(--color-text-main); }
.px-switch-row .ui-help { margin-left: auto; }
.px-banner { display: flex; gap: var(--sp-2); align-items: flex-start; padding: var(--sp-3) var(--sp-4); }
.px-banner .material-symbols-outlined { color: var(--ui-err); flex: none; }
.px-banner-detail { overflow-wrap: anywhere; }
.px-up-body { display: grid; gap: var(--sp-3); padding: var(--sp-3) var(--sp-4); }
.px-up-row { display: flex; align-items: center; gap: var(--sp-3); flex-wrap: wrap; }
.px-up-row .ui-select { flex: 1 1 260px; max-width: 420px; min-width: 0; }
.px-up-limits { margin: 0; padding-left: 18px; display: grid; gap: 2px; }
.px-up-current { overflow-wrap: anywhere; }
.px-del-list { margin: var(--sp-2) 0 0; padding-left: 18px; display: grid; gap: 2px; overflow-wrap: anywhere; }
.px-test-progress { display: grid; gap: var(--sp-2); padding: var(--sp-3) var(--sp-4); margin-bottom: var(--sp-3); }
.px-test-head { display: flex; align-items: center; gap: var(--sp-3); flex-wrap: wrap; }
.px-test-head b { font-size: var(--fs-3); }
.px-test-bar { height: 8px; border-radius: 999px; background: var(--color-bg-muted, rgba(127,127,127,.25)); overflow: hidden; }
.px-test-bar > span { display: block; height: 100%; background: var(--color-primary); transition: width .2s ease; }
.px-hit-dots { display: inline-flex; gap: 3px; vertical-align: middle; }
.px-hit-dot { width: 8px; height: 8px; border-radius: 50%; background: rgba(127,127,127,.35); }
.px-hit-dot.ok { background: var(--ui-ok, #2e9e5b); }
.px-hit-dot.err { background: var(--ui-err, #d64545); }
.px-hit-dot.live { background: var(--color-primary); }

@media (max-width: 860px) {
  #px-toolbar { flex-wrap: wrap; }
  .px-search { flex: 1 1 100%; max-width: none; }
  .px-hide-sm { display: none !important; }
  .px-col-acts { width: auto; }
  .px-name { max-width: 42vw; }
  .px-url, .px-url .ui-mono { max-width: 46vw; }
}
@media (max-width: 560px) {
  .ui-phead-actions .ui-btn span:not(.material-symbols-outlined) { display: none; }
}
`;

  function injectCss() {
    if (typeof window.uiStyle === 'function') {
      try { window.uiStyle('proxies', CSS); return; } catch (e) { /* fall through */ }
    }
    let el = document.getElementById('ui-style-proxies');
    if (!el) {
      el = document.createElement('style');
      el.id = 'ui-style-proxies';
      document.head.appendChild(el);
    }
    el.textContent = CSS;
  }
  injectCss();

  // ── vocabulary ────────────────────────────────────────────────────────────
  const KINDS = [
    ['http', 'HTTP'],
    ['socks5', 'SOCKS5'],
    ['cf_relay', 'Cloudflare relay'],
  ];
  const KIND_LABEL = { http: 'HTTP', socks5: 'SOCKS5', cf_relay: 'Cloudflare relay' };
  const KIND_PH = {
    http: 'http://host:8080',
    socks5: 'socks5h://host:1080',
    cf_relay: 'https://relay.example',
  };

  // ── state ─────────────────────────────────────────────────────────────────
  const state = {
    loading: true,
    error: null,
    proxies: [],
    assignments: {},
    upstream: null,
    proxiesEnabled: true, // {enabled, proxy_id, proxy(masked)|null, limits[]}
    loadError: null,
    upDraft: null, // unsaved {enabled, proxy_id}; survives list repaints
    upSaving: false,
    q: '',
    kind: '', // '' = All
    testing: new Set(),
    masterSaving: false,
    testRun: null, // {total, done, currentId, currentName, hit, hitsPerProxy, cancelled, finished}
    testResults: new Map(), // id -> {hits: [{ok, latency_ms, status, error}], done}
  };
  const TEST_HITS_PER_PROXY = 5;

  const say = (m, ok) => { try { toast(m, ok !== false); } catch (e) { /* headless */ } };
  const write = (path, opts) => (typeof apiDetailed === 'function' ? apiDetailed(path, opts) : api(path, opts));
  const num = (v) => (Number.isFinite(Number(v)) ? Number(v) : 0);

  function relTime(ms) {
    if (!num(ms)) return 'never';
    const d = Date.now() - num(ms);
    if (d < 45000) return 'just now';
    if (d < 3600e3) return Math.max(1, Math.round(d / 60e3)) + 'm ago';
    if (d < 86400e3) return Math.round(d / 3600e3) + 'h ago';
    return Math.round(d / 86400e3) + 'd ago';
  }
  function absTime(ms) {
    if (!num(ms)) return 'never';
    try { return new Date(num(ms)).toLocaleString(); } catch (e) { return String(ms); }
  }

  // load_error can embed a quarantined-file path; keep the filename, mute
  // the directory so the banner never prints a local filesystem layout.
  function mutePaths(text) {
    return String(text || '').replace(/(\/[\w.\-~]+)+\/?/g, (m) => {
      const parts = m.split('/').filter(Boolean);
      return parts.length ? '…/' + parts[parts.length - 1] : m;
    });
  }

  function upstreamDraft() {
    if (!state.upDraft) {
      const up = state.upstream || {};
      state.upDraft = { enabled: !!up.enabled, proxy_id: up.proxy_id || '' };
    }
    return state.upDraft;
  }
  function upstreamDirty() {
    const up = state.upstream || {};
    const d = upstreamDraft();
    return d.enabled !== !!up.enabled || (d.proxy_id || '') !== (up.proxy_id || '');
  }

  // ── derivation ────────────────────────────────────────────────────────────
  function probeState(p) {
    if (!p.enabled) return { k: 'off', label: 'Disabled', cls: '' };
    if (p.last_error) return { k: 'err', label: 'Probe failed', cls: 'err' };
    if (num(p.last_ok_ms)) return { k: 'ok', label: 'Reachable', cls: 'ok' };
    return { k: 'idle', label: 'Not tested', cls: 'warn' };
  }

  function visibleProxies() {
    const q = state.q.trim().toLowerCase();
    return state.proxies.filter((p) => {
      if (state.kind && p.kind !== state.kind) return false;
      if (!q) return true;
      return [p.name, p.id, p.url, p.kind, KIND_LABEL[p.kind]].concat(usedBy(p.id)).some((x) => x && String(x).toLowerCase().indexOf(q) >= 0);
    });
  }

  function assignmentsList() {
    const byId = new Map(state.proxies.map((p) => [p.id, p]));
    return Object.keys(state.assignments || {})
      .sort((a, b) => a.localeCompare(b))
      .map((provider) => {
        const pid = state.assignments[provider];
        const px = byId.get(pid);
        return {
          provider,
          proxyId: pid,
          proxyName: px ? (px.name || px.id) : null,
          kind: px ? px.kind : null,
          enabled: px ? !!px.enabled : null,
        };
      });
  }

  // ── markup ────────────────────────────────────────────────────────────────
  const icon = (name) => `<span class="material-symbols-outlined" aria-hidden="true">${name}</span>`;

  function chip(label, cls, withDot) {
    return `<span class="ui-chip ${cls || ''}">${withDot ? '<span class="ui-dot"></span>' : ''}${esc(label)}</span>`;
  }

  function skeleton() {
    let rows = '';
    for (let i = 0; i < 3; i += 1) {
      rows += `<tr><td><span class="ui-skel" style="width:${120 + i * 40}px"></span></td>
        <td><span class="ui-skel" style="width:56px"></span></td>
        <td><span class="ui-skel" style="width:180px"></span></td>
        <td><span class="ui-skel" style="width:96px"></span></td>
        <td><span class="ui-skel" style="width:110px"></span></td>
        <td><span class="ui-skel" style="width:80px"></span></td></tr>`;
    }
    return `<section class="ui-card"><div class="px-table-wrap" tabindex="0" aria-label="Proxies loading">
      <table class="ui-tbl">
        <thead><tr><th scope="col">Name</th><th scope="col">Kind</th><th scope="col">URL</th><th scope="col">Used by</th><th scope="col">State</th><th scope="col"><span class="sr-only">Actions</span></th></tr></thead>
        <tbody>${rows}</tbody>
      </table></div>
    </section>`;
  }

  function errorState() {
    return `<div class="ui-card"><div class="ui-card-body">
      <div class="ui-error" style="display:flex;align-items:center;gap:var(--sp-2)">
        ${icon('error')}<span style="flex:1">Could not load proxies — ${esc(state.error || 'unknown error')}</span>
        <button class="ui-btn ghost" data-act="retry">${icon('refresh')}Retry</button>
      </div>
    </div></div>`;
  }

  function emptyState(kind) {
    if (kind === 'none') {
      return `<div class="ui-card"><div class="ui-empty" style="min-height:118px">
        ${icon('dns')}
        <div>No proxies yet — add one to route traffic through an exit.</div>
        <div class="px-empty-actions">
          <button class="ui-btn ghost" data-act="add">${icon('add')}Add proxy</button>
        </div>
      </div></div>`;
    }
    return `<div class="ui-card"><div class="ui-empty" style="min-height:118px">
      ${icon('search_off')}
      <div>Nothing matches these filters${state.q ? ` — “${esc(state.q)}”` : ''}.</div>
      <div class="px-empty-actions"><button class="ui-btn ghost" data-act="clear-filters">Clear filters</button></div>
    </div></div>`;
  }

  function testResultCell(p) {
    const r = state.testResults.get(p.id);
    if (!r || !r.hits.length) return null;
    const okHits = r.hits.filter((h) => h.ok);
    const lat = okHits.map((h) => num(h.latency_ms)).filter((n) => n > 0);
    const avg = lat.length ? Math.round(lat.reduce((a, b) => a + b, 0) / lat.length) : 0;
    const running = state.testRun && !state.testRun.finished && state.testRun.currentId === p.id;
    const dots = Array.from({ length: TEST_HITS_PER_PROXY }, (_, i) => {
      const h = r.hits[i];
      const cls = h ? (h.ok ? 'ok' : 'err') : (running && i === r.hits.length ? 'live' : '');
      const title = h ? (h.ok ? 'hit ' + (i + 1) + ': ok' + (num(h.latency_ms) ? ' ' + num(h.latency_ms) + 'ms' : '') : 'hit ' + (i + 1) + ': ' + (h.error || 'failed')) : 'hit ' + (i + 1) + ': pending';
      return `<span class="px-hit-dot ${cls}" title="${esc(title)}"></span>`;
    }).join('');
    const lastErr = [...r.hits].reverse().find((h) => !h.ok);
    const label = running
      ? 'Testing ' + Math.min(r.hits.length + 1, TEST_HITS_PER_PROXY) + '/' + TEST_HITS_PER_PROXY
      : okHits.length + '/' + TEST_HITS_PER_PROXY + ' ok';
    const cls = running ? 'warn' : okHits.length === TEST_HITS_PER_PROXY ? 'ok' : okHits.length ? 'warn' : 'err';
    const detail = [
      avg ? 'avg ' + avg + 'ms' : '',
      lat.length > 1 ? Math.min(...lat) + '–' + Math.max(...lat) + 'ms' : '',
      !running && lastErr && okHits.length < TEST_HITS_PER_PROXY ? (lastErr.error || 'failed') : '',
    ].filter(Boolean).join(' · ');
    return `<div class="px-state">${chip(label, cls, true)}<span class="px-hit-dots" aria-label="${esc(label)}">${dots}</span>${detail ? `<span class="ui-small ui-muted px-probe-err" title="${esc(detail)}">${esc(detail)}</span>` : ''}</div>`;
  }

  function stateCell(p) {
    const live = testResultCell(p);
    if (live) return live;
    if (state.testing.has(p.id)) {
      return `<div class="px-state">${chip('Testing 1/' + TEST_HITS_PER_PROXY, 'warn', true)}</div>`;
    }
    const st = probeState(p);
    const probe = p.last_error
      ? `<span class="ui-small ui-muted px-probe-err" title="${esc(p.last_error)}">${esc(p.last_error)}${num(p.last_ok_ms) ? ' · last ok ' + esc(relTime(p.last_ok_ms)) : ''}</span>`
      : num(p.last_ok_ms)
        ? `<span class="ui-small ui-muted" title="Last successful probe: ${esc(absTime(p.last_ok_ms))}">${esc(relTime(p.last_ok_ms))}${num(p.latency_ms) ? ' · ' + num(p.latency_ms) + 'ms' : ''}</span>`
        : '<span class="ui-small ui-muted">not probed yet</span>';
    return `<div class="px-state">${chip(st.label, st.cls, !!st.cls)}${probe}</div>`;
  }

  function usedBy(proxyId) {
    return Object.keys(state.assignments || {}).filter((k) => state.assignments[k] === proxyId);
  }

  function rowHtml(p) {
    const testing = state.testing.has(p.id) || !!(state.testRun && !state.testRun.finished);
    const creds = [];
    if (p.has_username) creds.push('user');
    if (p.has_password) creds.push('password');
    if (p.has_relay_token) creds.push('relay token');
    const credNote = creds.length
      ? `<div class="ui-small ui-muted">${esc(creds.join(' · '))} set</div>`
      : '';
    const users = usedBy(p.id);
    const isUpstream = !!(state.upstream && state.upstream.proxy_id === p.id);
    const usedParts = users.slice(0, 2).concat(isUpstream ? ['global chain'] : []);
    const usedCell = usedParts.length
      ? `<span title="${esc(users.concat(isUpstream ? ['global upstream chain'] : []).join(', '))}">${esc(usedParts.join(', '))}${users.length > 2 ? ' +' + (users.length - 2) : ''}</span>`
      : '<span class="ui-muted">—</span>';
    return `<tr data-proxy="${esc(p.id)}">
      <td><span class="px-name" title="${esc(p.id)}">${esc(p.name || p.id)}</span></td>
      <td class="px-col-kind">${chip(KIND_LABEL[p.kind] || p.kind || '—')}</td>
      <td class="px-url"><span class="ui-mono" title="${esc(p.url || '')}">${esc(p.url || '—')}</span>${credNote}</td>
      <td class="px-col-used px-hide-sm">${usedCell}</td>
      <td class="px-col-state">${stateCell(p)}</td>
      <td class="px-col-acts"><div class="px-acts">
        <button class="ui-iconbtn" data-act="test" data-id="${esc(p.id)}" title="Probe this proxy" aria-label="Probe ${esc(p.name || p.id)}" ${testing ? 'disabled' : ''}>${icon(testing ? 'hourglass_empty' : 'play_arrow')}</button>
        <button class="ui-iconbtn" data-act="toggle" data-id="${esc(p.id)}" data-on="${p.enabled ? '1' : '0'}" title="${p.enabled ? 'Disable proxy' : 'Enable proxy'}" aria-label="${p.enabled ? 'Disable' : 'Enable'} ${esc(p.name || p.id)}" aria-pressed="${p.enabled ? 'true' : 'false'}">${icon(p.enabled ? 'toggle_on' : 'toggle_off')}</button>
        <button class="ui-iconbtn" data-act="edit" data-id="${esc(p.id)}" title="Edit proxy" aria-label="Edit ${esc(p.name || p.id)}">${icon('edit')}</button>
        <button class="ui-iconbtn" data-act="del" data-id="${esc(p.id)}" title="Delete proxy" aria-label="Delete ${esc(p.name || p.id)}">${icon('delete')}</button>
      </div></td>
    </tr>`;
  }

  function poolCard(rows) {
    const body = rows.map(rowHtml).join('');
    return `<section class="ui-card"><div class="px-table-wrap" tabindex="0" aria-label="Proxy pool">
      <table class="ui-tbl">
        <thead><tr>
          <th scope="col">Name</th>
          <th scope="col" class="px-col-kind">Kind</th>
          <th scope="col">URL</th>
          <th scope="col" class="px-col-used px-hide-sm">Used by</th>
          <th scope="col" class="px-col-state">State</th>
          <th scope="col" class="px-col-acts"><span class="sr-only">Actions</span></th>
        </tr></thead>
        <tbody>${body}</tbody>
      </table></div>
      <div class="ui-card-foot"><span>${rows.length === state.proxies.length
        ? state.proxies.length + ' ' + (state.proxies.length === 1 ? 'proxy' : 'proxies')
        : rows.length + ' of ' + state.proxies.length + ' proxies'}</span></div>
    </section>`;
  }

  function loadErrorBanner() {
    if (!state.loadError) return '';
    return `<section class="ui-card" role="alert" aria-label="Proxy store load error">
      <div class="px-banner">${icon('error')}
        <div><b>Proxy store failed to load</b> — the pool below may be incomplete, and writes may be blocked until the store is repaired.
          <div class="ui-small ui-muted px-banner-detail">${esc(mutePaths(state.loadError))}</div>
        </div>
      </div>
    </section>`;
  }

  function upstreamCard() {
    const up = state.upstream || { enabled: false, proxy_id: null, proxy: null, limits: [] };
    const draft = upstreamDraft();
    const dirty = upstreamDirty();
    const cur = up.proxy || null;
    const missing = !!(up.proxy_id && !cur);
    const options = ['<option value="">No proxy selected</option>'].concat(state.proxies.map((px) => {
      const dis = px.enabled === false && draft.proxy_id !== px.id;
      return `<option value="${esc(px.id)}"${draft.proxy_id === px.id ? ' selected' : ''}${dis ? ' disabled' : ''}>${esc(px.name || px.id)} · ${esc(KIND_LABEL[px.kind] || px.kind || '')}${px.enabled === false ? ' (disabled)' : ''}</option>`;
    })).join('');
    const limits = Array.isArray(up.limits) ? up.limits.filter((l) => typeof l === 'string' && l) : [];
    const draftProxy = state.proxies.find((px) => px.id === draft.proxy_id);
    const draftDisabled = !!(draft.enabled && draftProxy && !draftProxy.enabled);
    const saveBlocked = state.upSaving || !dirty || (draft.enabled && !draft.proxy_id) || draftDisabled;
    const status = state.upSaving ? 'Saving…'
      : draft.enabled && !draft.proxy_id ? 'Pick a proxy before enabling the chain.'
      : draftDisabled ? 'That proxy is disabled — enabling the chain through it would fail every request that uses it. Enable the proxy first.'
      : dirty ? 'Unsaved changes.'
      : !state.proxiesEnabled
        ? 'Master switch off — all proxy routing is bypassed and traffic goes direct, whatever is stored here.'
        : up.enabled
          ? 'On — requests leave through the chain exit (under any account/provider proxy).'
          : 'Off — only account/provider proxies apply; the rest goes direct.';
    return `<section class="ui-card" aria-label="Global upstream chain">
      <div class="pv-ghead" style="padding:var(--sp-2) var(--sp-4);border-bottom:1px solid var(--table-cell-border)">
        <span class="pv-logo">${icon('hub')}</span>
        <h2 style="margin:0;font-size:var(--fs-4);font-weight:650">Global upstream chain</h2>
        <div class="pv-chips">${!state.proxiesEnabled ? chip('master switch off', 'warn', true) : up.enabled ? chip('enabled', 'ok', true) : chip('disabled')}${missing ? chip('proxy missing', 'err', true) : ''}${up.enabled && cur && !cur.enabled ? chip('exit disabled', 'err', true) : ''}</div>
      </div>
      <div class="px-up-body">
        <div class="ui-small ui-muted">The gateway-wide exit underneath everything: an account's own proxy or the provider's assigned proxy is dialled <i>through</i> this chain when it is on, and requests with neither leave through it directly.</div>
        <div class="ui-small ui-muted">Separate from this chain, Settings → Routing defaults has a <b>default egress proxy</b> URL, used only when no account, provider or chain proxy applies. Importing a TypeScript backup fills this pool and the provider assignments; its global proxy lands on that setting (a Cloudflare relay lands on this chain instead).</div>
        <div class="ui-small px-up-current" role="status">${up.enabled && !state.proxiesEnabled
          ? `Stored chain exit <b>${esc(cur ? (cur.name || cur.id) : (up.proxy_id || 'none'))}</b> — not in use while the master switch is off; traffic goes direct.`
          : up.enabled
          ? (cur && !cur.enabled
            ? `<span style="color:var(--ui-err)">Enabled, but its exit <b>${esc(cur.name || cur.id)}</b> is disabled — requests using the chain fail closed until the proxy or the chain is fixed.</span>`
            : cur
            ? `Currently exiting via <b>${esc(cur.name || cur.id)}</b> · ${esc(KIND_LABEL[cur.kind] || cur.kind || '')} · <span class="ui-mono">${esc(cur.url || '—')}</span>`
            : `<span style="color:var(--ui-err)">Enabled, but its proxy (${esc(up.proxy_id || 'none')}) no longer exists — requests relying on the chain fail closed.</span>`)
          : (cur
            ? `Stored exit (chain off): <b>${esc(cur.name || cur.id)}</b> · <span class="ui-mono">${esc(cur.url || '—')}</span>`
            : 'No chain exit stored.')}</div>
        <div class="px-up-row">
          <label class="px-check" for="px-master-enabled"><input type="checkbox" id="px-master-enabled"${state.proxiesEnabled ? ' checked' : ''}${state.masterSaving ? ' disabled' : ''}>Proxies enabled (master switch — assignments stay stored while off)${state.masterSaving ? ' · saving…' : ''}</label>
        </div>
        <div class="px-up-row">
          <label class="px-check" for="px-up-enabled"><input type="checkbox" id="px-up-enabled"${draft.enabled ? ' checked' : ''}>Enabled</label>
          <label class="sr-only" for="px-up-proxy">Chain proxy</label>
          <select class="ui-select" id="px-up-proxy" ${state.proxies.length ? '' : 'disabled'}>${options}</select>
          <button class="ui-btn primary" data-act="upstream-save" ${saveBlocked ? 'disabled' : ''}>${icon('save')}Save chain</button>
          <button class="ui-btn ghost" data-act="upstream-reset" ${dirty ? '' : 'disabled'}>Reset</button>
        </div>
        <div class="ui-small ui-muted" id="px-up-status" role="status">${esc(status)}${state.proxies.length ? '' : ' Add a proxy below before enabling the chain.'}</div>
        ${limits.length ? `<div><div class="ui-eyebrow">Chain limits</div>
          <ul class="px-up-limits ui-small ui-muted">${limits.map((l) => `<li>${esc(l)}</li>`).join('')}</ul></div>` : ''}
      </div>
    </section>`;
  }

  function assignmentsCard() {
    const list = assignmentsList();
    const rows = list.map((a) => `<tr>
      <td><span class="px-name" title="${esc(a.provider)}">${esc(a.provider)}</span></td>
      <td>${a.proxyName
        ? `<span class="px-name" title="${esc(a.proxyId)}">${esc(a.proxyName)}</span>${a.kind ? ' ' + chip(KIND_LABEL[a.kind] || a.kind) : ''}`
        : `<span class="ui-small ui-muted" title="${esc(a.proxyId)}">missing proxy (${esc(a.proxyId)})</span>`}
      </td>
      <td class="px-col-kind">${a.enabled === null ? '' : a.enabled ? chip('enabled', 'ok', true) : chip('disabled')}</td>
    </tr>`).join('');
    return `<section class="ui-card" aria-label="Assigned to providers">
      <div class="pv-ghead" style="padding:var(--sp-2) var(--sp-4);border-bottom:1px solid var(--table-cell-border)">
        <span class="pv-logo">${icon('lan')}</span>
        <h2 style="margin:0;font-size:var(--fs-4);font-weight:650">Assigned to providers</h2>
        <div class="pv-chips">${chip(list.length + (list.length === 1 ? ' provider' : ' providers'))}</div>
      </div>
      ${list.length
        ? `<div class="px-table-wrap" tabindex="0" aria-label="Provider proxy assignments"><table class="ui-tbl"><thead><tr><th scope="col">Provider</th><th scope="col">Proxy</th><th scope="col" class="px-col-kind">State</th></tr></thead><tbody>${rows}</tbody></table></div>`
        : `<div class="ui-small ui-muted px-assign-empty">No provider is assigned a proxy yet.</div>`}
      <div class="ui-small ui-muted px-assign-note">Assignment happens on the provider page — this list is read-only.${!state.proxiesEnabled
        ? ' The master switch is off, so none of these assignments apply right now and traffic goes direct.'
        : ' A provider assigned a disabled or missing proxy fails closed — it does not fall back. Providers not listed here use only the global upstream chain' + (state.upstream && state.upstream.enabled ? ' (currently on).' : ' (currently off, so direct).')}</div>
    </section>`;
  }

  function testProgressHtml() {
    const run = state.testRun;
    if (!run) return '';
    const totalHits = run.total * run.hitsPerProxy;
    const doneHits = run.doneHits;
    const pct = totalHits ? Math.round((doneHits / totalHits) * 100) : 100;
    const results = [...state.testResults.values()];
    const okProxies = results.filter((r) => r.done && r.hits.some((h) => h.ok)).length;
    const failedProxies = results.filter((r) => r.done && !r.hits.some((h) => h.ok)).length;
    const title = run.finished
      ? (run.cancelled ? 'Proxy test cancelled' : 'Proxy test finished')
      : 'Testing proxies — ' + run.currentName + ' · hit ' + run.hit + '/' + run.hitsPerProxy;
    return `<section class="ui-card px-test-progress" id="px-test-progress" aria-label="Proxy test progress">
      <div class="px-test-head"><b>${esc(title)}</b>
        <span class="ui-small ui-muted" role="status">${run.done}/${run.total} proxies · ${doneHits}/${totalHits} hits · ${okProxies} reachable${failedProxies ? ' · ' + failedProxies + ' failed' : ''}</span>
        <span class="ui-spacer"></span>
        ${run.finished
          ? '<button class="ui-btn ghost" data-act="test-clear">Dismiss</button>'
          : '<button class="ui-btn ghost" data-act="test-cancel">Cancel</button>'}
      </div>
      <div class="px-test-bar" role="progressbar" aria-valuemin="0" aria-valuemax="${totalHits}" aria-valuenow="${doneHits}" aria-label="Proxy test hits completed"><span style="width:${pct}%"></span></div>
    </section>`;
  }

  function listHtml() {
    if (state.loading && !state.proxies.length) return skeleton();
    if (state.error) return errorState();
    const head = testProgressHtml() + loadErrorBanner() + upstreamCard();
    const rows = visibleProxies();
    if (!state.proxies.length) {
      return head + emptyState('none') + assignmentsCard();
    }
    if (!rows.length) {
      return head + emptyState('filtered') + assignmentsCard();
    }
    return head + poolCard(rows) + assignmentsCard();
  }

  function subLine() {
    if (state.loading) return 'Loading proxies…';
    if (state.error) return 'Proxies unavailable';
    const on = state.proxies.filter((p) => p.enabled).length;
    const failed = state.proxies.filter((p) => p.enabled && p.last_error).length;
    const parts = [
      state.proxies.length + (state.proxies.length === 1 ? ' proxy' : ' proxies'),
      on + ' enabled',
    ];
    if (failed) parts.push(failed + ' probe' + (failed === 1 ? '' : 's') + ' failed');
    const n = Object.keys(state.assignments || {}).length;
    if (n) parts.push(n + (n === 1 ? ' provider' : ' providers') + ' assigned');
    if (!state.proxiesEnabled) parts.push('master switch off — traffic direct');
    else if (state.upstream && state.upstream.enabled) {
      const cur = state.upstream.proxy;
      parts.push('global chain on' + (cur ? ' via ' + (cur.name || cur.id) + (cur.enabled ? '' : ' (disabled — failing)') : ' (proxy missing)'));
    }
    if (state.loadError) parts.push('store load error');
    return parts.join(' · ');
  }

  // ── painting ──────────────────────────────────────────────────────────────
  function paint() {
    const root = document.getElementById('px-page');
    if (!root) return;
    const sub = document.getElementById('px-sub');
    if (sub) sub.textContent = subLine();
    const list = document.getElementById('px-list');
    if (list) list.innerHTML = listHtml();
    root.querySelectorAll('#px-kind button').forEach((b) => {
      b.setAttribute('aria-pressed', b.dataset.kind === state.kind ? 'true' : 'false');
    });
  }

  // ── data ──────────────────────────────────────────────────────────────────
  function pickProxies(raw) {
    const list = Array.isArray(raw) ? raw : (raw && raw.proxies);
    return Array.isArray(list) ? list.filter((x) => x && typeof x === 'object') : [];
  }
  function pickAssignments(raw) {
    if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return {};
    const out = {};
    Object.keys(raw).forEach((k) => { if (typeof raw[k] === 'string' && raw[k]) out[k] = raw[k]; });
    return out;
  }

  async function load(fresh) {
    state.error = null;
    try {
      const res = await api('/v1/proxies', fresh ? { cache: false } : {});
      state.proxies = pickProxies(res);
      state.assignments = pickAssignments(res && res.provider_assignments);
      state.upstream = (res && res.upstream && typeof res.upstream === 'object' && !Array.isArray(res.upstream)) ? res.upstream : null;
      state.proxiesEnabled = !res || res.proxies_enabled !== false;
      state.loadError = (res && typeof res.load_error === 'string' && res.load_error) || null;
      if (!upstreamDirty()) state.upDraft = null; // resync; keep unsaved edits
    } catch (e) {
      state.error = (e && e.message) || String(e);
    }
    state.loading = false;
  }

  async function refresh(fresh) {
    await load(fresh);
    paint();
  }

  async function patchProxy(id, body) {
    await write('/v1/proxies/' + encodeURIComponent(id), {
      method: 'PATCH', headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
    });
  }

  // ── drawer (same scrim shape as providers.js; local copy) ─────────────────
  const drawerActs = {};
  let lastFocus = null;

  function closeDrawer() {
    const scrim = document.getElementById('px-scrim');
    if (scrim && scrim.parentNode) scrim.parentNode.removeChild(scrim);
    if (lastFocus && lastFocus.focus) { try { lastFocus.focus(); } catch (e) { /* gone */ } }
    lastFocus = null;
  }

  function openDrawer(opts) {
    closeDrawer();
    lastFocus = document.activeElement;
    const scrim = document.createElement('div');
    scrim.className = 'ui-scrim';
    scrim.id = 'px-scrim';
    scrim.innerHTML = `<div class="ui-drawer" role="dialog" aria-modal="true" aria-label="${esc(opts.title)}">
      <div class="ui-drawer-head"><h2>${esc(opts.title)}</h2>
        <button class="ui-iconbtn" data-act="close" title="Close" aria-label="Close dialog" style="margin-left:auto">${icon('close')}</button>
      </div>
      <div class="ui-drawer-body" id="px-drawer-body">${opts.body || ''}</div>
      ${opts.foot ? `<div class="ui-drawer-foot">${opts.foot}</div>` : ''}
    </div>`;
    document.body.appendChild(scrim);
    scrim.addEventListener('mousedown', (e) => { if (e.target === scrim) closeDrawer(); });
    scrim.addEventListener('click', (e) => {
      const el = e.target.closest && e.target.closest('[data-act]');
      if (!el || !scrim.contains(el)) return;
      const fn = drawerActs[el.dataset.act];
      if (fn) { e.preventDefault(); fn(el, scrim); }
    });
    scrim.addEventListener('keydown', (e) => {
      if (e.key !== 'Tab') return;
      const focusable = Array.from(scrim.querySelectorAll('button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])'))
        .filter((el) => !el.hidden && el.offsetParent !== null);
      if (!focusable.length) return;
      const firstEl = focusable[0];
      const lastEl = focusable[focusable.length - 1];
      if (e.shiftKey && document.activeElement === firstEl) { e.preventDefault(); lastEl.focus(); }
      else if (!e.shiftKey && document.activeElement === lastEl) { e.preventDefault(); firstEl.focus(); }
    });
    scrim.addEventListener('change', (e) => {
      const el = e.target;
      if (el && el.id === 'px-d-kind') syncKindFields(scrim);
    });
    const first = scrim.querySelector('.ui-drawer-body input, .ui-drawer-body select, .ui-drawer-body textarea');
    if (first) setTimeout(() => { try { first.focus(); } catch (e) { /* noop */ } }, 30);
    if (opts.mount) opts.mount(scrim);
    return scrim;
  }

  function syncKindFields(scrim) {
    const kind = (scrim.querySelector('#px-d-kind') || {}).value || 'http';
    const isRelay = kind === 'cf_relay';
    const relayRow = scrim.querySelector('#px-d-tokenrow');
    const userRow = scrim.querySelector('#px-d-userrow');
    const passRow = scrim.querySelector('#px-d-passrow');
    if (relayRow) relayRow.hidden = !isRelay;
    if (userRow) userRow.hidden = isRelay;
    if (passRow) passRow.hidden = isRelay;
    const url = scrim.querySelector('#px-d-url');
    if (url) url.placeholder = KIND_PH[kind] || KIND_PH.http;
  }

  function readVal(root, id) {
    const el = root.querySelector('#' + id);
    return el ? String(el.value || '') : '';
  }
  function readChecked(root, id) {
    const el = root.querySelector('#' + id);
    return !!(el && el.checked);
  }

  function openProxyDrawer(proxy) {
    const isEdit = !!proxy;
    const p = proxy || {};
    const kind = p.kind || 'http';
    const credHelp = (has, clearId, what) =>
      has
        ? `<label class="px-check"><input type="checkbox" id="${clearId}">Clear the stored ${what}</label>`
        : '';
    const body = `
      <div class="ui-eyebrow">Identity</div>
      <div class="ui-field"><label for="px-d-name">Name</label>
        <input class="ui-input" id="px-d-name" value="${esc(p.name || '')}" placeholder="egress-eu" spellcheck="false"></div>
      <div class="ui-field"><label for="px-d-kind">Kind</label>
        <select class="ui-select" id="px-d-kind">
          ${KINDS.map(([id, label]) => `<option value="${esc(id)}"${kind === id ? ' selected' : ''}>${esc(label)}</option>`).join('')}
        </select></div>
      <div class="ui-field"><label for="px-d-url">URL</label>
        <input class="ui-input" id="px-d-url" value="${isEdit ? esc(p.url || '') : ''}" autocomplete="off" spellcheck="false"
          placeholder="${esc(KIND_PH[kind] || KIND_PH.http)}">
        <div class="ui-help">${isEdit
          ? 'Shown masked, exactly as stored reads return it. Type a replacement to change the exit; leave it as-is to keep it.'
          : 'The tunnel (or relay origin) requests leave through. Credentials below are spliced in, never returned.'}</div></div>

      <div class="ui-eyebrow">Credentials</div>
      <div class="ui-field" id="px-d-userrow"><label for="px-d-user">Username</label>
        <input class="ui-input" id="px-d-user" value="" autocomplete="off" spellcheck="false"
          placeholder="${p.has_username ? 'stored — blank keeps it' : 'optional'}">
        ${credHelp(p.has_username, 'px-d-user-clear', 'username')}</div>
      <div class="ui-field" id="px-d-passrow"><label for="px-d-pass">Password</label>
        <input class="ui-input" id="px-d-pass" type="password" value="" autocomplete="off" spellcheck="false"
          placeholder="${p.has_password ? 'stored — blank keeps it' : 'optional'}">
        ${credHelp(p.has_password, 'px-d-pass-clear', 'password')}</div>
      <div class="ui-field" id="px-d-tokenrow"><label for="px-d-token">Relay token</label>
        <input class="ui-input" id="px-d-token" type="password" value="" autocomplete="off" spellcheck="false"
          placeholder="${p.has_relay_token ? 'stored — blank keeps it' : 'relay credential'}">
        <div class="ui-help">Only a Cloudflare relay authenticates this way; tunnels use user + password.</div>
        ${credHelp(p.has_relay_token, 'px-d-token-clear', 'relay token')}</div>

      <div class="ui-eyebrow">State</div>
      <label class="px-switch-row"><input type="checkbox" id="px-d-enabled"${p.enabled !== false ? ' checked' : ''}>
        Enabled
        <span class="ui-help">A disabled proxy keeps its record but nothing routes through it.</span></label>
      ${isEdit ? `<div class="ui-eyebrow">This proxy</div>
      <div class="ui-help">Last successful probe ${esc(absTime(p.last_ok_ms))}${num(p.latency_ms) ? ' · ' + num(p.latency_ms) + 'ms' : ''}
        ${p.last_error ? ' · last error: ' + esc(p.last_error) : ''}</div>` : ''}`;
    const foot = `<button class="ui-btn ghost" data-act="close">Cancel</button>
      <button class="ui-btn primary" data-act="proxy-save">${isEdit ? 'Save changes' : 'Add proxy'}</button>`;
    const scrim = openDrawer({
      title: isEdit ? 'Edit proxy' : 'Add proxy',
      body,
      foot,
      mount: (root) => {
        root.dataset.mode = isEdit ? 'edit' : 'add';
        if (isEdit) root.dataset.proxy = p.id;
      },
    });
    if (scrim) syncKindFields(scrim);
    return scrim;
  }

  async function saveProxy(el, root) {
    const isEdit = root.dataset.mode === 'edit';
    const name = readVal(root, 'px-d-name').trim();
    const kind = readVal(root, 'px-d-kind') || 'http';
    const url = readVal(root, 'px-d-url').trim();
    const user = readVal(root, 'px-d-user').trim();
    const pass = readVal(root, 'px-d-pass');
    const token = readVal(root, 'px-d-token').trim();
    const enabled = readChecked(root, 'px-d-enabled');
    const btn = el;
    btn.disabled = true;
    try {
      const clearUser = readChecked(root, 'px-d-user-clear');
      const clearPass = readChecked(root, 'px-d-pass-clear');
      const clearToken = readChecked(root, 'px-d-token-clear');
      if ((clearUser && user) || (clearPass && pass) || (clearToken && token)) {
        throw new Error('Either clear a stored credential or type a replacement — not both.');
      }
      if (kind !== 'cf_relay' && pass && !user && !(isEdit && (state.proxies.find((x) => x.id === root.dataset.proxy) || {}).has_username && !clearUser)) {
        throw new Error('A password needs a username — the gateway rejects a password on its own.');
      }
      if (isEdit) {
        const p = state.proxies.find((x) => x.id === root.dataset.proxy);
        if (!p) throw new Error('proxy disappeared');
        if (!name) throw new Error('Name cannot be blank.');
        if (!url) throw new Error('URL cannot be blank — type a replacement or leave the masked URL as-is.');
        if (clearUser && !clearPass && p.has_password && !pass) {
          throw new Error('Clearing the username would strand the stored password — clear or replace the password too.');
        }
        const body = {};
        if (name !== (p.name || '')) body.name = name;
        if (kind !== p.kind) {
          body.kind = kind;
          // Stored credentials of the old kind make the gateway reject the
          // whole patch; clear the ones the new kind cannot carry.
          if (kind === 'cf_relay') { body.username = null; body.password = null; }
          else body.relay_token = null;
        }
        // The list only ever carries the masked URL. Re-sending it unchanged
        // is a no-op server-side (it dials the same exit); a changed value is
        // the operator replacing the exit, credentials included.
        if (url && url !== (p.url || '')) body.url = url;
        if (kind !== 'cf_relay') {
          if (clearUser) body.username = null;
          else if (user) body.username = user;
          if (clearPass) body.password = null;
          else if (pass) body.password = pass;
        }
        if (kind === 'cf_relay') {
          if (clearToken) body.relay_token = null;
          else if (token) body.relay_token = token;
        }
        if (enabled !== !!p.enabled) body.enabled = enabled;
        if (!Object.keys(body).length) { say('Nothing changed'); closeDrawer(); return; }
        await patchProxy(p.id, body);
        say('Proxy saved');
      } else {
        if (!url) throw new Error('a proxy URL is required');
        // Never default the name to the URL: it can carry user:pass@ and the
        // name is shown unmasked. Blank lets the gateway name it by id.
        const body = { name, kind, url, enabled };
        if (kind === 'cf_relay') {
          if (token) body.relay_token = token;
        } else {
          if (user) body.username = user;
          if (pass) body.password = pass;
        }
        await write('/v1/proxies', {
          method: 'POST', headers: { 'content-type': 'application/json' },
          body: JSON.stringify(body),
        });
        say('Proxy added');
      }
      closeDrawer();
      await refresh();
    } catch (e) {
      say((e && e.message) || 'Save failed', false);
    } finally {
      btn.disabled = false;
    }
  }

  // ── batch add ─────────────────────────────────────────────────────────────
  // The API takes one proxy per POST, so this is a loop of creates with a
  // per-line report. Kind is inferred from the scheme unless the operator
  // pins one, because a pasted list is usually mixed.
  function detectKind(url) {
    const u = String(url || '').toLowerCase();
    if (u.indexOf('socks') === 0) return 'socks5';
    if (/^https?:\/\/[^/]+:\d+/.test(u)) return 'http';
    if (u.indexOf('https://') === 0) return 'cf_relay';
    return 'http';
  }

  function openBatchDrawer() {
    const body = `
      <div class="ui-field"><label for="px-b-lines">Proxy URLs</label>
        <textarea class="ui-textarea" id="px-b-lines" rows="7" spellcheck="false"
          placeholder="socks5h://user:pass@host:1080&#10;http://host:8080&#10;https://relay.example"></textarea>
        <div class="ui-help">One per line. Credentials can sit in the URL (user:pass@host) and are split off server-side.</div></div>
      <div class="ui-field"><label for="px-b-kind">Kind</label>
        <select class="ui-select" id="px-b-kind">
          <option value="auto">Auto — detect from each URL (socks… → SOCKS5, http://host:port → HTTP, https://… → relay)</option>
          ${KINDS.map(([id, label]) => `<option value="${esc(id)}">${esc(label)}</option>`).join('')}
        </select></div>
      <div class="ui-field"><label for="px-b-prefix">Name prefix</label>
        <input class="ui-input" id="px-b-prefix" value="proxy" spellcheck="false" autocomplete="off">
        <div class="ui-help">Each entry is named "prefix 1", "prefix 2", …</div></div>
      <div class="ui-small ui-muted" id="px-b-out" role="status"></div>`;
    const foot = `<button class="ui-btn ghost" data-act="close">Cancel</button>
      <button class="ui-btn primary" data-act="batch-save">Add proxies</button>`;
    return openDrawer({ title: 'Batch add proxies', body, foot });
  }

  async function batchSave(el, root) {
    const out = root.querySelector('#px-b-out');
    const forced = (root.querySelector('#px-b-kind') || {}).value || 'auto';
    const prefix = String((root.querySelector('#px-b-prefix') || {}).value || '').trim() || 'proxy';
    const lines = String((root.querySelector('#px-b-lines') || {}).value || '')
      .split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
    if (!lines.length) { if (out) out.textContent = 'Paste at least one proxy URL.'; return; }
    el.disabled = true;
    let ok = 0, fail = 0, firstErr = '';
    try {
      for (let i = 0; i < lines.length; i++) {
        const url = lines[i];
        const kind = forced === 'auto' ? detectKind(url) : forced;
        try {
          await write('/v1/proxies', {
            method: 'POST', headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ name: prefix + ' ' + (i + 1), kind, url, enabled: true }),
          });
          ok += 1;
        } catch (e) {
          fail += 1;
          if (!firstErr) firstErr = (e && e.message) || 'rejected';
        }
        if (out) out.textContent = 'Adding… ' + (i + 1) + '/' + lines.length;
      }
      if (out) {
        out.textContent = ok + ' added' + (fail ? ' · ' + fail + ' failed (' + firstErr + ')' : '');
      }
      say(ok + ' prox' + (ok === 1 ? 'y' : 'ies') + ' added' + (fail ? ', ' + fail + ' failed' : ''), fail === 0);
      if (ok) await refresh();
      if (ok && !fail) closeDrawer();
    } finally {
      el.disabled = false;
    }
  }

  // Reflect draft validity without a full repaint (which would drop focus
  // from the checkbox/select the operator is using).
  function syncUpstreamCard() {
    const draft = upstreamDraft();
    const dirty = upstreamDirty();
    const draftProxy = state.proxies.find((px) => px.id === draft.proxy_id);
    const draftDisabled = !!(draft.enabled && draftProxy && !draftProxy.enabled);
    const save = document.querySelector('[data-act="upstream-save"]');
    if (save) save.disabled = state.upSaving || !dirty || (draft.enabled && !draft.proxy_id) || draftDisabled;
    const reset = document.querySelector('[data-act="upstream-reset"]');
    if (reset) reset.disabled = state.upSaving || !dirty;
    const status = document.getElementById('px-up-status');
    if (status) {
      status.textContent = state.upSaving ? 'Saving…'
        : draft.enabled && !draft.proxy_id ? 'Pick a proxy before enabling the chain.'
        : draftDisabled ? 'That proxy is disabled — enable it before enabling the chain through it.'
        : dirty ? 'Unsaved changes — Save chain applies them.'
        : 'No unsaved changes.';
    }
  }

  async function saveUpstream() {
    const up = state.upstream || {};
    const draft = upstreamDraft();
    if (state.upSaving || !upstreamDirty()) return;
    if (draft.enabled && !draft.proxy_id) { say('Pick a proxy before enabling the chain', false); return; }
    const draftPx = state.proxies.find((x) => x.id === draft.proxy_id);
    if (draft.enabled && draftPx && !draftPx.enabled) { say('That proxy is disabled — enable it first', false); return; }
    const px = state.proxies.find((x) => x.id === draft.proxy_id);
    const exitName = px ? (px.name || px.id) : draft.proxy_id;
    if (draft.enabled && !up.enabled) {
      if (!await window.uiConfirmDialog('Enable global upstream chain', 'Enable the global upstream chain via "' + exitName + '"? This reroutes all traffic that has no account- or provider-level proxy through that exit.', 'Enable chain')) return;
    } else if (draft.enabled && up.enabled && draft.proxy_id !== (up.proxy_id || '')) {
      if (!await window.uiConfirmDialog('Switch chain exit', 'Switch the global upstream chain exit to "' + exitName + '"? All traffic relying on the chain moves to that exit immediately.', 'Switch exit')) return;
    }
    state.upSaving = true;
    syncUpstreamCard();
    try {
      const res = await write('/v1/proxies/upstream', {
        method: 'PUT', headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ enabled: !!draft.enabled, proxy_id: draft.proxy_id || null }),
      });
      state.upstream = res || state.upstream;
      state.upDraft = null;
      say(draft.enabled ? 'Global upstream chain enabled' : 'Global upstream chain saved (off)');
      await refresh();
    } catch (e) {
      say((e && e.message) || 'Chain save failed', false);
      const status = document.getElementById('px-up-status');
      if (status) status.textContent = 'Save failed: ' + ((e && e.message) || 'unknown error');
    } finally {
      state.upSaving = false;
      syncUpstreamCard();
    }
  }

  // ── actions ───────────────────────────────────────────────────────────────
  function updateTestUi(currentId) {
    const progress = document.getElementById('px-test-progress');
    if (progress) {
      const tmp = document.createElement('div');
      tmp.innerHTML = testProgressHtml();
      if (tmp.firstElementChild) progress.replaceWith(tmp.firstElementChild);
    }
    const btn = document.querySelector('[data-act="test-all"]');
    if (btn) {
      const run = state.testRun;
      btn.disabled = !!(run && !run.finished);
      btn.innerHTML = icon(run && !run.finished ? 'hourglass_empty' : 'play_arrow')
        + (run && !run.finished ? 'Testing ' + run.done + '/' + run.total : 'Test all');
    }
    if (currentId) {
      const proxy = state.proxies.find((x) => x.id === currentId);
      const row = document.querySelector('tr[data-proxy="' + CSS.escape(currentId) + '"]');
      const cell = row && row.querySelector('.px-col-state');
      if (proxy && cell) cell.innerHTML = stateCell(proxy);
      const testBtn = row && row.querySelector('[data-act="test"]');
      if (testBtn) {
        testBtn.disabled = state.testing.has(currentId);
        testBtn.innerHTML = icon(state.testing.has(currentId) ? 'hourglass_empty' : 'play_arrow');
      }
    }
  }

  // Sequential by design: one proxy at a time, five hits each, with the
  // progress card and that proxy's row updated after every hit. A single
  // hit proves almost nothing about a flaky exit; five show the pattern.
  async function runProxyTests(rows) {
    if (state.testRun && !state.testRun.finished) return;
    if (!rows.length) { say('Nothing to test', false); return; }
    state.testResults = new Map();
    state.testRun = {
      total: rows.length, done: 0, doneHits: 0,
      currentId: null, currentName: '', hit: 0,
      hitsPerProxy: TEST_HITS_PER_PROXY, cancelled: false, finished: false,
    };
    paint();
    for (const proxy of rows) {
      if (state.testRun.cancelled) break;
      const result = { hits: [], done: false };
      state.testResults.set(proxy.id, result);
      state.testing.add(proxy.id);
      state.testRun.currentId = proxy.id;
      state.testRun.currentName = proxy.name || proxy.id;
      for (let hit = 1; hit <= TEST_HITS_PER_PROXY; hit += 1) {
        if (state.testRun.cancelled) break;
        state.testRun.hit = hit;
        updateTestUi(proxy.id);
        try {
          const v = await api('/v1/proxies/' + encodeURIComponent(proxy.id) + '/test', { method: 'POST' });
          result.hits.push({
            ok: !!(v && v.ok),
            latency_ms: num(v && v.latency_ms),
            status: v && v.status,
            error: (v && v.error) || '',
          });
        } catch (e) {
          result.hits.push({ ok: false, latency_ms: 0, error: (e && e.message) || 'Test failed' });
        }
        state.testRun.doneHits += 1;
        updateTestUi(proxy.id);
      }
      result.done = true;
      state.testing.delete(proxy.id);
      state.testRun.done += 1;
      updateTestUi(proxy.id);
    }
    state.testRun.finished = true;
    state.testRun.currentId = null;
    const results = [...state.testResults.values()].filter((r) => r.done);
    const ok = results.filter((r) => r.hits.some((h) => h.ok)).length;
    const fail = results.length - ok;
    say(state.testRun.cancelled
      ? 'Proxy test cancelled — ' + ok + ' reachable' + (fail ? ' · ' + fail + ' failed' : '')
      : ok + ' reachable' + (fail ? ' · ' + fail + ' failed' : ''), fail === 0 && !state.testRun.cancelled);
    await refresh(true);
  }

  async function testProxy(id) {
    const proxy = state.proxies.find((x) => x.id === id);
    if (proxy) await runProxyTests([proxy]);
  }

  async function testAll() {
    await runProxyTests(visibleProxies());
  }

  const acts = {
    retry: () => { if (!state.proxies.length) { state.loading = true; paint(); } refresh(); },
    add: () => openProxyDrawer(null),
    batch: () => openBatchDrawer(),
    'test-all': () => testAll(),
    'test-cancel': () => { if (state.testRun) { state.testRun.cancelled = true; updateTestUi(state.testRun.currentId); } },
    'test-clear': () => { state.testRun = null; state.testResults = new Map(); paint(); },
    'upstream-save': () => saveUpstream(),
    'master-toggle': async (el) => {
      if (state.masterSaving) return;
      const previous = state.proxiesEnabled;
      const wanted = !!el.checked;
      state.proxiesEnabled = wanted;
      state.masterSaving = true;
      paint();
      try {
        const res = await write('/v1/proxies/enabled', {
          method: 'PUT', headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ enabled: wanted }),
        });
        state.proxiesEnabled = !res || res.proxies_enabled !== false;
        say(state.proxiesEnabled ? 'Proxies enabled' : 'Proxies off — assignments preserved, traffic direct');
      } catch (e) {
        state.proxiesEnabled = previous;
        say((e && e.message) || 'Update failed', false);
      } finally {
        state.masterSaving = false;
      }
      await refresh(true);
    },
    'upstream-reset': () => { state.upDraft = null; paint(); },
    'clear-filters': () => {
      state.q = '';
      state.kind = '';
      const q = document.getElementById('px-q');
      if (q) q.value = '';
      paint();
    },
    kind: (el) => { state.kind = el.dataset.kind || ''; paint(); },
    test: (el) => testProxy(el.dataset.id),
    toggle: async (el) => {
      const on = el.dataset.on === '1';
      try {
        await patchProxy(el.dataset.id, { enabled: !on });
        say(on ? 'Proxy disabled' : 'Proxy enabled');
      } catch (e) { say((e && e.message) || 'Update failed', false); }
      await refresh();
    },
    edit: (el) => {
      const p = state.proxies.find((x) => x.id === el.dataset.id);
      if (p) openProxyDrawer(p);
    },
    del: async (el) => {
      const p = state.proxies.find((x) => x.id === el.dataset.id);
      if (!p) return;
      const wasChain = !!(state.upstream && state.upstream.proxy_id === p.id);
      const chainWasOn = wasChain && !!state.upstream.enabled;
      if (!window.uiArmConfirm(el)) return;
      try {
        const res = await write('/v1/proxies/' + encodeURIComponent(p.id), { method: 'DELETE' });
        const unassigned = (res && Array.isArray(res.unassigned_providers)) ? res.unassigned_providers : [];
        const chainOff = !!(res && res.upstream_disabled);
        if (chainOff) state.upDraft = null;
        const bits = [];
        if (unassigned.length) bits.push(unassigned.length + ' provider' + (unassigned.length === 1 ? '' : 's') + ' unassigned');
        if (chainOff) bits.push(chainWasOn ? 'global chain disabled' : 'global chain selection cleared');
        say('Proxy deleted' + (bits.length ? ' — ' + bits.join(' · ') : ''));
        await refresh();
        if (unassigned.length || chainOff) {
          openDrawer({
            title: 'Proxy deleted',
            body: `<div class="ui-small">“${esc(p.name || p.id)}” was removed.${chainOff
              ? (chainWasOn
                ? ' The <b>global upstream chain was disabled</b> — traffic without a more specific proxy now goes direct.'
                : ' The stored global-chain exit was cleared (the chain was already off).')
              : ''}</div>
              ${unassigned.length ? `<div class="ui-eyebrow" style="margin-top:var(--sp-3)">Providers unassigned (${unassigned.length})</div>
              <div class="ui-small ui-muted">These now inherit the global chain${state.upstream && state.upstream.enabled ? ' (on)' : ' (off — direct)'}:</div>
              <ul class="px-del-list ui-small">${unassigned.map((name) => `<li>${esc(name)}</li>`).join('')}</ul>` : ''}`,
            foot: '<button class="ui-btn primary" data-act="close">Done</button>',
          });
        }
      } catch (e) { say((e && e.message) || 'Delete failed', false); await refresh(); }
    },
  };

  drawerActs.close = () => closeDrawer();
  drawerActs['proxy-save'] = (el, root) => saveProxy(el, root);
  drawerActs['batch-save'] = (el, root) => batchSave(el, root);

  function bind(root) {
    if (root.dataset.bound === '1') return;
    root.dataset.bound = '1';

    root.addEventListener('click', (e) => {
      const el = e.target.closest && e.target.closest('[data-act]');
      if (!el) return;
      const fn = acts[el.dataset.act];
      if (!fn) return;
      e.preventDefault();
      fn(el, e);
    });

    root.addEventListener('change', (e) => {
      const el = e.target;
      if (!el) return;
      if (el.id === 'px-master-enabled') acts['master-toggle'](el);
      if (el.id === 'px-up-enabled') { upstreamDraft().enabled = !!el.checked; syncUpstreamCard(); }
      if (el.id === 'px-up-proxy') { upstreamDraft().proxy_id = el.value || ''; syncUpstreamCard(); }
    });

    root.addEventListener('input', (e) => {
      const el = e.target;
      if (!el) return;
      if (el.id === 'px-q') { state.q = el.value; paint(); }
    });
  }

  document.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape') return;
    if (!document.getElementById('px-page')) return;
    if (document.getElementById('px-scrim')) closeDrawer();
  });

  // ── page module ───────────────────────────────────────────────────────────
  const page = {
    title: 'Proxies',
    body() {
      closeDrawer();
      const kindBtn = (id, label) =>
        `<button data-act="kind" data-kind="${esc(id)}" aria-pressed="${state.kind === id ? 'true' : 'false'}">${esc(label)}</button>`;
      return `<div class="ui-page" id="px-page">
        <div class="ui-phead">
          <div class="ui-phead-main">
            <h1>Proxies</h1>
            <div class="ui-phead-sub" id="px-sub">${esc(subLine())}</div>
          </div>
        </div>
        <div class="ui-card ui-toolbar" id="px-toolbar">
          <label class="ui-search px-search" for="px-q">
            <span class="material-symbols-outlined" aria-hidden="true">search</span>
            <input id="px-q" type="search" aria-label="Search proxies by name, URL, kind or assigned provider" placeholder="Search name, URL, kind, provider" value="${esc(state.q)}" autocomplete="off" spellcheck="false">
          </label>
          <div class="ui-seg" id="px-kind" role="group" aria-label="Proxy kind">
            ${kindBtn('', 'All')}${kindBtn('http', 'HTTP')}${kindBtn('socks5', 'SOCKS5')}${kindBtn('cf_relay', 'Cloudflare relay')}
          </div>
          <span class="ui-spacer"></span>
          <button class="ui-btn ghost" data-act="test-all" ${state.testRun && !state.testRun.finished ? 'disabled' : ''}>${icon(state.testRun && !state.testRun.finished ? 'hourglass_empty' : 'play_arrow')}${state.testRun && !state.testRun.finished ? 'Testing ' + state.testRun.done + '/' + state.testRun.total : 'Test all'}</button>
          <button class="ui-btn ghost" data-act="batch">${icon('playlist_add')}Batch add</button>
          <button class="ui-btn primary" data-act="add">${icon('add')}Add proxy</button>
        </div>
        <div id="px-list">${state.loading ? skeleton() : listHtml()}</div>
      </div>`;
    },
    async after() {
      const root = document.getElementById('px-page');
      if (!root) return;
      bind(root);
      if (!state.proxies.length || state.error || state.loading) {
        state.loading = true;
        paint();
      } else {
        paint(); // show what we have, then revalidate below
      }
      await refresh();
    },
  };

  // providers.js assigns PAGES.providers directly; the brief asks for the
  // registerPage bridge, which boot.js provides for module pages and which
  // re-renders when this page is already on screen. Fall back to the direct
  // assignment so the page still registers if boot.js has not run yet.
  if (typeof window.registerPage === 'function') {
    window.registerPage('proxies', page);
  } else if (typeof PAGES !== 'undefined') {
    PAGES.proxies = page;
  }
})();
