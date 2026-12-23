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
//   POST   /v1/proxies/{id}/test           probe; state/detail/scope/target/exit
//                                          (PX-06) + ok/latency_ms/status/error.
//                                          Disabled gates are not dialled and
//                                          are not failures; chain states blame
//                                          the chain/path, not this record.
//                                          Masked rows carry last_probe_* /
//                                          probe_state / probe_stale (ok TTL).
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
#px-page { padding: 0 0 var(--sp-6); max-width: none; display: grid; gap: var(--sp-3); }
#px-page > * { min-width: 0; }
#px-filter { overflow-x: auto; max-width: 100%; }
#px-filter button { padding: 0 9px; white-space: nowrap; }
#px-toolbar { position: relative; overflow: visible; border-bottom: 0; flex-wrap: wrap; }
.px-search { flex: 1 1 170px; max-width: 230px; min-width: 0; }
.px-topbar { display: flex; gap: var(--sp-3); }
.px-panel { flex: 1; min-width: 0; display: flex; align-items: center; gap: var(--sp-3); padding: 10px 14px; }
.px-panel-main { flex: 1; min-width: 0; }
.px-panel-t { font-weight: 700; font-size: var(--fs-3); white-space: nowrap; }
.px-panel-d { color: var(--color-text-muted); font-size: var(--fs-2); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.px-summary { display: flex; padding: 9px 6px; }
.px-sumcell { flex: 1; min-width: 0; padding: 0 12px; border-right: 1px solid var(--table-cell-border); }
.px-sumcell:last-child { border-right: 0; }
.px-sl { font-size: 10px; letter-spacing: .05em; text-transform: uppercase; color: var(--color-text-muted); white-space: nowrap; }
.px-sv { font-size: 17px; font-weight: 750; font-variant-numeric: tabular-nums; white-space: nowrap; }
.px-sv small { font-size: 11px; color: var(--color-text-muted); font-weight: 500; }
.px-sv.ok { color: var(--ui-ok); } .px-sv.err { color: var(--ui-err); } .px-sv.accent { color: var(--color-primary); }
.px-batch { display: flex; gap: 6px; align-items: center; flex-wrap: wrap; padding: 8px 12px; border-color: color-mix(in srgb, var(--color-primary) 45%, transparent); }
.px-batch-n { font-weight: 750; color: var(--color-primary); font-size: var(--fs-2); white-space: nowrap; }
.px-head, .px-row { display: grid; grid-template-columns: 30px minmax(170px,1.5fr) minmax(150px,1.3fr) 128px 200px 84px 144px; gap: 12px; align-items: center; padding: 0 14px; }
.px-head { min-height: 34px; font-size: 10px; letter-spacing: .06em; text-transform: uppercase; color: var(--color-text-muted); border-bottom: 1px solid var(--table-cell-border); font-weight: 700; }
.px-row { min-height: 56px; border-bottom: 1px solid var(--table-cell-border); padding-top: 7px; padding-bottom: 7px; }
.px-row:last-child { border-bottom: 0; }
.px-row:hover { background: var(--table-row-hover); }
.px-row.sel { background: var(--color-bg-alt); box-shadow: inset 2px 0 var(--color-primary); }
.px-row.disabled { opacity: .8; filter: grayscale(.7); }
.px-row.disabled:hover, .px-row.disabled:focus-within { opacity: .95; filter: grayscale(.2); }
.px-row > * { min-width: 0; }
.px-nm { display: flex; align-items: center; gap: 8px; min-width: 0; }
.px-dot { width: 8px; height: 8px; border-radius: 50%; flex: none; background: var(--color-text-muted); }
.px-dot.ok { background: var(--ui-ok); } .px-dot.err { background: var(--ui-err); } .px-dot.warn { background: var(--ui-warn); }
.px-name { font-weight: 650; font-size: var(--fs-3); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.px-kind-relay { color: var(--color-primary); background: var(--ci-color-accent-surface-subtle); border-color: transparent; }
.px-addr { font-family: ui-monospace, monospace; font-size: 12px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.px-addr small, .px-used small { display: block; font-family: inherit; color: var(--color-text-muted); font-size: 11px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.px-used { font-size: var(--fs-2); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.px-ping { display: flex; align-items: center; gap: 9px; white-space: nowrap; min-width: 0; }
.px-hit-dots { display: inline-flex; gap: 3px; flex: none; }
.px-hit-dot { width: 8px; height: 8px; border-radius: 50%; background: rgba(127,127,127,.35); }
.px-hit-dot.ok { background: var(--ui-ok); }
.px-hit-dot.err { background: var(--ui-err); }
.px-hit-dot.warn { background: var(--ui-warn); }
.px-hit-dot.live { background: var(--color-primary); }
.px-pnum { font-variant-numeric: tabular-nums; min-width: 0; }
.px-pnum b { font-size: 14px; }
.px-pnum small { display: block; color: var(--color-text-muted); font-size: 10.5px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.px-pfail { color: var(--ui-err); font-weight: 650; font-size: var(--fs-2); min-width: 0; }
.px-pfail small { display: block; color: var(--color-text-muted); font-weight: 400; font-size: 11px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.px-pwarn { color: var(--ui-warn); font-weight: 650; font-size: var(--fs-2); min-width: 0; }
.px-pwarn small { display: block; color: var(--color-text-muted); font-weight: 400; font-size: 11px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.px-when { color: var(--color-text-muted); font-size: var(--fs-2); white-space: nowrap; }
.px-acts { display: flex; justify-content: flex-end; align-items: center; gap: 2px; }
/* switch keeps the shared 38x22 track (coarse pointers grow it in ui.css) */
.px-empty-actions { display: flex; gap: var(--sp-2); justify-content: center; margin-top: var(--sp-1); }
.px-assign-empty { padding: var(--sp-3) var(--sp-4); }
.px-assign-note { padding: var(--sp-2) var(--sp-4) var(--sp-3); }
.px-check { display: flex; align-items: center; gap: 6px; font-size: var(--fs-3); color: var(--color-text-main); }
.px-check input[type="checkbox"] { accent-color: var(--color-primary); }
.px-switch-row { display: flex; align-items: center; gap: var(--sp-2); font-size: var(--fs-3); color: var(--color-text-main); }
.px-banner { display: flex; gap: var(--sp-2); align-items: flex-start; padding: var(--sp-3) var(--sp-4); }
.px-banner .material-symbols-outlined { color: var(--ui-err); flex: none; }
.px-banner-detail { overflow-wrap: anywhere; }
.px-up-body { display: grid; gap: var(--sp-3); padding: var(--sp-3) var(--sp-4); }
.px-up-row { display: flex; align-items: center; gap: var(--sp-3); flex-wrap: wrap; }
.px-up-row .ui-select { flex: 1 1 260px; max-width: 420px; min-width: 0; }
.px-up-limits { margin: 0; padding-left: 18px; display: grid; gap: 2px; }
.px-up-current { overflow-wrap: anywhere; }
.px-del-list { margin: var(--sp-2) 0 0; padding-left: 18px; display: grid; gap: 2px; overflow-wrap: anywhere; }
.px-test-progress { display: grid; gap: var(--sp-2); padding: var(--sp-3) var(--sp-4); }
.px-test-head { display: flex; align-items: center; gap: var(--sp-3); flex-wrap: wrap; }
.px-test-head b { font-size: var(--fs-3); }
.px-test-bar { height: 8px; border-radius: 999px; background: rgba(127,127,127,.25); overflow: hidden; }
.px-test-bar > span { display: block; height: 100%; background: var(--color-primary); transition: width .2s ease; }
@media (max-width: 1320px) {
  .px-head, .px-row { grid-template-columns: 30px minmax(160px,1.4fr) minmax(140px,1.2fr) 200px 144px; }
  .px-used, .px-when, .px-head-used, .px-head-when { display: none; }
}
@media (max-width: 1040px) {
  .px-head { display: none; }
  .px-row { grid-template-columns: 24px minmax(0,1fr) auto; grid-template-areas: "cb nm acts" "cb addr addr" "cb ping ping"; row-gap: 4px; }
  .px-cb { grid-area: cb; align-self: start; padding-top: 2px; } .px-nm { grid-area: nm; flex-wrap: wrap; } .px-addr { grid-area: addr; }
  .px-ping { grid-area: ping; } .px-acts { grid-area: acts; }
}
@media (max-width: 760px) {
  .px-topbar { flex-direction: column; }
  .px-panel-d { white-space: normal; }
  .px-summary { flex-wrap: wrap; }
  .px-sumcell { flex: 1 1 30%; }
  .px-head { display: none; }
  .px-row { grid-template-columns: 24px 1fr auto; grid-template-areas: "cb nm acts" "cb addr addr" "cb ping ping"; row-gap: 4px; }
  .px-cb { grid-area: cb; align-self: start; padding-top: 2px; } .px-nm { grid-area: nm; flex-wrap: wrap; } .px-addr { grid-area: addr; }
  .px-ping { grid-area: ping; } .px-acts { grid-area: acts; }
  .px-search { flex: 1 1 100%; max-width: none; }
}
@media (max-width: 560px) {
  .ui-phead-actions .ui-btn span:not(.material-symbols-outlined) { display: none; }
  /* three summary cells clip their labels at 320px; two per row fits */
  .px-sumcell { flex: 1 1 40%; }
  .px-sl { white-space: normal; }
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
    accountAssignments: {}, // connection_id -> proxy_id (account pins)
    upstream: null,
    proxiesEnabled: true, // {enabled, proxy_id, proxy(masked)|null, limits[]}
    loadError: null,
    upDraft: null, // unsaved {enabled, proxy_id}; survives list repaints
    upSaving: false,
    q: '',
    filter: '', // '' | alive | failed | relays | http | socks5 | unused | disabled
    selected: new Set(),
    chainOpen: false,
    batchBusy: false,
    testing: new Set(),
    masterSaving: false,
    testRun: null, // {total, done, currentId, currentName, hit, hitsPerProxy, cancelled, finished}
    testResults: new Map(), // id -> {hits: [{ok, latency_ms, status, error}], done}
    poolShown: 100, // windowed pool rows; Show more grows by 100
    testAbort: null, // AbortController for the in-flight test run
  };
  const TEST_HITS_PER_PROXY = 5;
  const TEST_CONCURRENCY = 6; // bounded: 300 dead proxies must not take 15 min sequential, nor stampede

  const say = (m, ok) => { try { toast(m, ok !== false); } catch (e) { /* headless */ } };
  const sayUndo = (m, fn) => { try { toast(m, true, 'Undo', fn); } catch (e) { say(m); } };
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
  // PX-06 probe states in plain words. Gates (disabled) never dialled, so
  // they are neutral, not failures; chain/path states are warnings about
  // the chain, not proof this record is broken. Unknown states (newer
  // gateway) are humanised, never guessed into ok/failed.
  const PROBE_LABELS = {
    ok: 'Reachable at last probe',
    failed: 'Probe failed',
    proxies_disabled: 'Not probed — proxies off',
    record_disabled: 'Not probed — proxy disabled',
    chain_disabled: 'Not probed — chain proxy disabled',
    chain_unavailable: 'Chain unavailable — proxy not tested',
    chain_incompatible: 'Chain cannot combine with this proxy',
    chain_failed: 'Chain proxy failed',
    path_failed: 'Path via chain failed',
    stale: 'Last probe ok — stale',
    never_probed: 'Never probed',
  };
  const GATE_STATES = ['proxies_disabled', 'record_disabled', 'chain_disabled'];
  const isGateState = (s) => GATE_STATES.indexOf(s) >= 0;
  const isChainState = (s) => typeof s === 'string' && (s.indexOf('chain_') === 0 || s === 'path_failed') && !isGateState(s);
  function probeLabel(s) {
    return PROBE_LABELS[s] || String(s || 'unknown').replace(/_/g, ' ');
  }
  function probeCls(s) {
    if (s === 'ok') return 'ok';
    if (s === 'failed') return 'err';
    if (s === 'stale' || isChainState(s)) return 'warn';
    return ''; // gates, never_probed, unknown: neutral
  }
  function chainName(id) {
    const px = id && state.proxies.find((x) => x.id === id);
    return px ? (px.name || px.id) : (id || '');
  }
  function scopeLabel(scope, chainId) {
    if (scope === 'record_only') return 'this proxy only';
    if (scope === 'record_via_chain') return 'via global chain' + (chainId ? ' (' + chainName(chainId) + ')' : '');
    if (scope === 'chain_record') return 'as global chain proxy';
    if (!scope || scope === 'not_probed') return '';
    return String(scope).replace(/_/g, ' ');
  }
  // exit_ip is IP-literal only; fall back to host, then a masked form
  // (string, or true with nothing else to show). Never invent an exit.
  function exitText(o, prefix) {
    if (!o) return '';
    const masked = o.exit_masked;
    return o[prefix + 'exit_ip'] || o[prefix + 'exit_host']
      || (typeof masked === 'string' ? masked : '') || (masked === true ? 'masked' : '');
  }
  function targetText(o, prefix) {
    return o ? (o[prefix + 'target_host'] || o[prefix + 'target_url'] || '') : '';
  }

  // Row probe summary from PX-06 fields, falling back to the old
  // last_ok_ms/last_error pair on an older gateway. A stale ok (past the
  // TTL, or probe_stale) is never presented as a fresh green ok.
  function rowProbe(p) {
    const ttl = num(p.probe_ok_ttl_ms) || 86400e3;
    const at = num(p.last_probe_ms) || num(p.last_ok_ms);
    let st = (typeof p.probe_state === 'string' && p.probe_state)
      || (typeof p.last_probe_state === 'string' && p.last_probe_state) || '';
    if (st === 'stale' && p.last_probe_state && p.last_probe_state !== 'ok') st = p.last_probe_state;
    if (!st) st = p.last_error ? 'failed' : num(p.last_ok_ms) ? 'ok' : 'never_probed';
    const stale = p.probe_stale === true || st === 'stale' || (st === 'ok' && p.probe_ok === false)
      || ((st === 'ok' || p.probe_ok === true) && at > 0 && Date.now() - at > ttl);
    if (stale && (st === 'ok' || st === 'stale')) st = 'stale';
    return { st, at, ttl };
  }

  function probeState(p) {
    if (!p.enabled) return { k: 'off', label: 'Disabled', cls: '' };
    const rp = rowProbe(p);
    return { k: rp.st, label: probeLabel(rp.st), cls: probeCls(rp.st) };
  }

  function probeSummary(p) {
    const rp = rowProbe(p);
    if (rp.st === 'never_probed' && !rp.at) return 'Never probed.';
    const exit = exitText(p, 'last_probe_');
    const target = targetText(p, 'last_probe_');
    return [
      'Last probe: ' + probeLabel(rp.st),
      rp.at ? absTime(rp.at) + ' (' + relTime(rp.at) + ')' : '',
      num(p.latency_ms) && (rp.st === 'ok' || rp.st === 'stale') ? num(p.latency_ms) + 'ms' : '',
      target ? 'target ' + target : '',
      exit ? 'exit ' + exit : '',
      p.last_probe_detail || (rp.st === 'failed' ? p.last_error : '') || '',
    ].filter(Boolean).join(' · ');
  }

  // One finished test run: reachable / record-failed / other (gates and
  // chain/path states — not counted as this record failing).
  function resultClass(r) {
    if (r.hits.some((h) => h.ok)) return 'ok';
    if (r.hits.some((h) => h.state === 'failed')) return 'failed';
    return 'other';
  }

  // Effective verdict: a finished test run this session beats the stored
  // probe; gates/chain states are neither alive nor failed.
  function effectiveState(p) {
    const r = state.testResults.get(p.id);
    if (r && r.done && r.hits.length) {
      const c = resultClass(r);
      return c === 'ok' ? 'ok' : c === 'failed' ? 'failed' : 'other';
    }
    return rowProbe(p).st;
  }
  const isAlive = (p) => !!p.enabled && effectiveState(p) === 'ok';
  const isFailed = (p) => !!p.enabled && effectiveState(p) === 'failed';
  const failedProxies = () => state.proxies.filter(isFailed);
  function isUnused(p) {
    return !usedBy(p.id).length && !pinsBy(p.id).length
      && !(state.upstream && state.upstream.proxy_id === p.id);
  }
  function matchesFilter(p) {
    switch (state.filter) {
      case 'alive': return isAlive(p);
      case 'failed': return isFailed(p);
      case 'relays': return p.kind === 'cf_relay';
      case 'http': return p.kind === 'http';
      case 'socks5': return p.kind === 'socks5';
      case 'unused': return isUnused(p);
      case 'disabled': return !p.enabled;
      default: return true;
    }
  }
  function visibleProxies() {
    const q = state.q.trim().toLowerCase();
    return state.proxies.filter((p) => {
      if (!matchesFilter(p)) return false;
      if (!q) return true;
      return [p.name, p.id, p.url, p.kind, KIND_LABEL[p.kind]].concat(usedBy(p.id), pinsBy(p.id)).some((x) => x && String(x).toLowerCase().indexOf(q) >= 0);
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
    for (let i = 0; i < 5; i += 1) {
      rows += `<div class="px-row"><span></span><span class="ui-skel" style="width:${140 + i * 30}px"></span>
        <span class="ui-skel" style="width:170px"></span><span class="ui-skel px-used" style="width:80px"></span>
        <span class="ui-skel" style="width:150px"></span><span class="ui-skel px-when" style="width:60px"></span><span></span></div>`;
    }
    return `<section class="ui-card" aria-label="Proxies loading">${rows}</section>`;
  }

  function errorState() {
    return `<div class="ui-card"><div class="ui-card-body">
      <div class="ui-error" role="alert" style="display:flex;align-items:center;gap:var(--sp-2)">
        ${icon('error')}<span style="flex:1">Could not load proxies — ${esc(state.error || 'unknown error')}</span>
        <button class="ui-btn ghost" data-act="retry">${icon('refresh')}Retry</button>
      </div>
    </div></div>`;
  }

  function emptyState(kind) {
    if (kind === 'none') {
      return `<div class="ui-card"><div class="ui-empty" style="min-height:118px">
        ${icon('dns')}
        <div>No proxies yet.</div>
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

  // Ping column: dots + avg/range when this session tested it (the part
  // worth keeping), otherwise the stored probe in one quiet line. Scope /
  // target / exit live in the title, not as a truncated text wall.
  function pingCell(p) {
    const r = state.testResults.get(p.id);
    const rp = rowProbe(p);
    if (r && r.hits.length) {
      const okHits = r.hits.filter((h) => h.ok);
      const lat = okHits.map((h) => num(h.latency_ms)).filter((n) => n > 0);
      const avg = lat.length ? Math.round(lat.reduce((a, b) => a + b, 0) / lat.length) : 0;
      const running = !!(state.testRun && !state.testRun.finished && state.testing.has(p.id));
      const lastBad = [...r.hits].reverse().find((h) => !h.ok);
      const uniformBad = !running && !okHits.length
        && r.hits.every((h) => h.state === r.hits[0].state) ? r.hits[0].state : '';
      const gated = r.hits.some((h) => isGateState(h.state));
      const stoppedEarly = !running && r.done && r.hits.length < TEST_HITS_PER_PROXY;
      const dotCount = (gated || stoppedEarly) ? r.hits.length : TEST_HITS_PER_PROXY;
      const dots = Array.from({ length: dotCount }, (_, i) => {
        const h = r.hits[i];
        const cls = h ? (h.ok ? (num(h.latency_ms) > 1000 ? 'warn' : 'ok')
          : isGateState(h.state) ? '' : isChainState(h.state) ? 'warn' : 'err')
          : (running && i === r.hits.length ? 'live' : '');
        const why = h ? [probeLabel(h.state), h.state === 'failed' ? h.error : '', h.detail,
          num(h.latency_ms) ? num(h.latency_ms) + 'ms' : ''].filter(Boolean).join(' · ') : '';
        return `<span class="px-hit-dot ${cls}" title="${esc(h ? 'hit ' + (i + 1) + ': ' + why : 'hit ' + (i + 1) + ': pending')}"></span>`;
      }).join('');
      const ctx = [...r.hits].reverse().find((h) => h.scope && h.scope !== 'not_probed');
      const title = ctx ? [scopeLabel(ctx.scope, ctx.chainId),
        ctx.target ? 'target ' + ctx.target : '', ctx.exit ? 'exit ' + ctx.exit : '',
        ctx.chainExit && ctx.chainExit !== ctx.exit ? 'chain exit ' + ctx.chainExit : '']
        .filter(Boolean).join(' · ') : '';
      let main;
      if (running) {
        main = `<span class="px-pwarn">Testing ${Math.min(r.hits.length + 1, TEST_HITS_PER_PROXY)}/${TEST_HITS_PER_PROXY}<small>${avg ? 'avg ' + avg + 'ms so far' : 'probing…'}</small></span>`;
      } else if (okHits.length) {
        main = `<span class="px-pnum"><b>${avg} ms</b> avg<small>${lat.length > 1 ? Math.min(...lat) + '–' + Math.max(...lat) + ' ms · ' : ''}${okHits.length}/${TEST_HITS_PER_PROXY} ok${lastBad ? ' · ' + esc(probeLabel(lastBad.state)) : ''}</small></span>`;
      } else if (uniformBad && isGateState(uniformBad)) {
        main = `<span class="px-pnum"><b>—</b><small>${esc(probeLabel(uniformBad))}</small></span>`;
      } else if (uniformBad && isChainState(uniformBad)) {
        main = `<span class="px-pwarn">${esc(probeLabel(uniformBad))}<small>${esc((lastBad && (lastBad.detail || lastBad.error)) || 'not this proxy')}</small></span>`;
      } else {
        const why = (lastBad && (lastBad.error || lastBad.detail)) || 'no answer';
        main = `<span class="px-pfail">Probe failed<small title="${esc(why)}">${esc(why)}${stoppedEarly ? ' · remaining hits skipped' : ''}</small></span>`;
      }
      return `<div class="px-ping" title="${esc(title)}"><span class="px-hit-dots">${dots}</span>${main}</div>`;
    }
    if (state.testing.has(p.id)) {
      return `<div class="px-ping"><span class="px-pwarn">Testing 1/${TEST_HITS_PER_PROXY}<small>probing…</small></span></div>`;
    }
    const title = probeSummary(p);
    if (!p.enabled) {
      return `<div class="px-ping" title="${esc(title)}"><span class="px-pnum"><b>Disabled</b><small>${rp.at ? 'last probe ' + esc(relTime(rp.at)) + ' · ' + esc(probeLabel(rp.st)) : 'never probed'}</small></span></div>`;
    }
    if (rp.st === 'ok') {
      return `<div class="px-ping" title="${esc(title)}"><span class="px-pnum"><b>${num(p.latency_ms) ? num(p.latency_ms) + ' ms' : 'OK'}</b><small>reachable at last probe</small></span></div>`;
    }
    if (rp.st === 'failed') {
      const why = p.last_probe_detail || p.last_error || 'no answer';
      return `<div class="px-ping" title="${esc(title)}"><span class="px-pfail">Probe failed<small>${esc(why)}</small></span></div>`;
    }
    if (rp.st === 'stale' || isChainState(rp.st)) {
      return `<div class="px-ping" title="${esc(title)}"><span class="px-pwarn">${esc(probeLabel(rp.st))}<small>${num(p.latency_ms) && rp.st === 'stale' ? num(p.latency_ms) + 'ms when last ok' : esc(p.last_probe_detail || '')}</small></span></div>`;
    }
    return `<div class="px-ping" title="${esc(title)}"><span class="px-pnum"><b>—</b><small>${esc(probeLabel(rp.st))}</small></span></div>`;
  }
  const stateCell = pingCell;

  function usedBy(proxyId) {
    return Object.keys(state.assignments || {}).filter((k) => state.assignments[k] === proxyId);
  }
  function pinsBy(proxyId) {
    return Object.keys(state.accountAssignments || {})
      .filter((k) => state.accountAssignments[k] === proxyId).sort();
  }
  // Tunnel (non-relay) provider assignments + account pins: these clash
  // with a tunnel global chain (two tunnels cannot nest, fail closed).
  function tunnelClashes() {
    const byId = new Map(state.proxies.map((x) => [x.id, x]));
    const isTunnel = (id) => { const px = byId.get(id); return px && px.kind !== 'cf_relay' && px.enabled !== false; };
    return {
      providers: Object.keys(state.assignments || {}).filter((k) => isTunnel(state.assignments[k])).sort(),
      pins: Object.keys(state.accountAssignments || {}).filter((k) => isTunnel(state.accountAssignments[k])).sort(),
    };
  }
  function clashText(c) {
    const bits = [];
    if (c.providers.length) bits.push(c.providers.length + ' provider assignment' + (c.providers.length===1?'':'s') + ' (' + c.providers.slice(0,6).join(', ') + (c.providers.length>6?', +'+(c.providers.length-6)+' more':'') + ')');
    if (c.pins.length) bits.push(c.pins.length + ' pinned account' + (c.pins.length===1?'':'s') + ' (' + c.pins.slice(0,6).join(', ') + (c.pins.length>6?', +'+(c.pins.length-6)+' more':'') + ')');
    return bits.join(' and ');
  }
  const credentialledName = (name) => /:\/\/[^/\s]*@/.test(name) || /^[^\s:]+:[^\s@]+@/.test(name);

  function rowHtml(p) {
    const testing = state.testing.has(p.id) || !!(state.testRun && !state.testRun.finished);
    const creds = [];
    if (p.has_username) creds.push('user');
    if (p.has_password) creds.push('password');
    if (p.has_relay_token) creds.push('relay token');
    const credNote = creds.length ? esc(creds.join(' · ')) + ' set' : 'no auth';
    const users = usedBy(p.id);
    const pins = pinsBy(p.id);
    const isUpstream = !!(state.upstream && state.upstream.proxy_id === p.id);
    const usedMain = users.length ? users.slice(0, 2).join(', ') + (users.length > 2 ? ' +' + (users.length - 2) : '')
      : pins.length ? pins.length + ' account' + (pins.length === 1 ? '' : 's')
      : isUpstream ? 'global chain' : '—';
    const usedHow = [users.length ? 'provider assignment' : '',
      pins.length ? pins.length + ' pinned account' + (pins.length === 1 ? '' : 's') : '',
      isUpstream && users.length ? 'also global chain' : '',
      !users.length && !pins.length && !isUpstream ? 'unused' : ''].filter(Boolean).join(' · ');
    const eff = effectiveState(p);
    const dotCls = !p.enabled ? '' : eff === 'ok' ? 'ok' : eff === 'failed' ? 'err'
      : (eff === 'stale' || isChainState(eff)) ? 'warn' : '';
    const kindCls = p.kind === 'cf_relay' ? 'px-kind-relay' : '';
    const kindLabel = p.kind === 'cf_relay' ? 'CF relay' : (KIND_LABEL[p.kind] || p.kind || '—');
    const sel = state.selected.has(p.id);
    const rp = rowProbe(p);
    const r = state.testResults.get(p.id);
    const testedAt = (r && r.done && r.at) ? r.at : rp.at;
    return `<div class="px-row${sel ? ' sel' : ''}${p.enabled ? '' : ' disabled'}" data-proxy="${esc(p.id)}">
      <span class="px-cb"><input type="checkbox" data-select="${esc(p.id)}"${sel ? ' checked' : ''} aria-label="Select ${esc(p.name || p.id)}"></span>
      <div class="px-nm"><span class="px-dot ${dotCls}" aria-hidden="true"></span><span class="px-name" title="${esc(p.id)}">${esc(p.name || p.id)}</span>${p.enabled ? chip(kindLabel, kindCls) : chip('disabled')}</div>
      <div class="px-addr" title="${esc(p.url || '')}">${esc(p.url || '—')}<small>${credNote}</small></div>
      <div class="px-used" title="${esc(users.concat(pins.map((id) => 'pinned: ' + id), isUpstream ? ['global upstream chain'] : []).join(', '))}">${esc(usedMain)}<small>${esc(usedHow)}</small></div>
      ${pingCell(p)}
      <div class="px-when" title="${esc(testedAt ? absTime(testedAt) : 'never')}">${esc(testedAt ? relTime(testedAt) : 'never')}</div>
      <div class="px-acts">
        <button class="ui-iconbtn" data-act="test" data-id="${esc(p.id)}" title="Probe this proxy" aria-label="Probe ${esc(p.name || p.id)}" ${testing || !p.enabled ? 'disabled' : ''}>${icon(testing ? 'hourglass_empty' : 'play_arrow')}</button>
        <button class="ui-iconbtn" data-act="edit" data-id="${esc(p.id)}" title="Edit proxy" aria-label="Edit ${esc(p.name || p.id)}">${icon('edit')}</button>
        <button class="ui-iconbtn" data-act="del" data-id="${esc(p.id)}" title="Delete proxy" aria-label="Delete ${esc(p.name || p.id)}">${icon('delete')}</button>
        <label class="ui-switch"><input type="checkbox" data-toggle="${esc(p.id)}"${p.enabled ? ' checked' : ''} aria-label="${p.enabled ? 'Disable' : 'Enable'} ${esc(p.name || p.id)}"></label>
      </div>
    </div>`;
  }

  function batchBar() {
    const n = state.selected.size;
    if (!n) return '';
    const busy = state.batchBusy ? ' disabled' : '';
    return `<section class="ui-card px-batch" aria-label="Batch actions">
      <span class="px-batch-n">${n} selected</span>
      <button class="ui-btn ghost sm" data-act="batch-test"${busy}>Test selected</button>
      <button class="ui-btn ghost sm" data-act="batch-enable"${busy}>Enable selected</button>
      <button class="ui-btn ghost sm" data-act="batch-disable"${busy}>Disable selected</button>
      <button class="ui-btn danger sm" data-act="batch-delete"${busy}>Delete selected</button>
      <span class="ui-spacer"></span>
      <button class="ui-btn ghost sm" data-act="select-failed"${busy}>Select failed</button>
      <button class="ui-btn ghost sm" data-act="select-clear"${busy}>Clear</button>
    </section>`;
  }

  function poolCard(rows) {
    // Windowed: 300 rows repainted via innerHTML on every test tick
    // was the scale jank. Exceptions stay reachable via search/filter;
    // Show more grows the window in bounded steps.
    const shown = rows.slice(0, state.poolShown);
    const shownSel = shown.filter((p) => state.selected.has(p.id)).length;
    return `<section class="ui-card" aria-label="Proxy pool">
      <div class="px-head"><span><input type="checkbox" id="px-select-all"${shown.length && shownSel === shown.length ? ' checked' : ''} aria-label="Select shown proxies"></span>
        <span>Proxy</span><span>Address</span><span class="px-head-used">Used by</span>
        <span>Ping · ${TEST_HITS_PER_PROXY} tries</span><span class="px-head-when">Tested</span>
        <span style="text-align:right">Actions</span></div>
      ${shown.map(rowHtml).join('')}
      <div class="ui-card-foot"><span>${shown.length < rows.length
        ? 'Showing ' + shown.length + ' of ' + rows.length + ' matching proxies · Show more loads the rest'
        : rows.length === state.proxies.length
        ? state.proxies.length + ' ' + (state.proxies.length === 1 ? 'proxy' : 'proxies')
        : rows.length + ' of ' + state.proxies.length + ' proxies'} · disabled proxies are greyed and skipped when distributing</span>
        ${shown.length < rows.length ? `<button class="ui-btn ghost sm" data-act="pool-more">Show more (${rows.length - shown.length} left)</button>` : ''}</div>
    </section>`;
  }

  function loadErrorBanner() {
    if (!state.loadError) return '';
    return `<section class="ui-card" role="alert" aria-label="Proxy store load error">
      <div class="px-banner">${icon('error')}
        <div><b>Proxy store failed to load</b> — the pool may be incomplete and writes blocked.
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
      : draftDisabled ? 'That proxy is disabled — enable it first.'
      : dirty ? 'Unsaved changes.'
      : !state.proxiesEnabled
        ? 'Master switch off — traffic goes direct.'
        : up.enabled
          ? 'On — requests leave through the chain proxy.'
          : 'Off — only account/provider proxies apply.';
    return `<section class="ui-card" aria-label="Global upstream chain">
      <div class="pv-ghead" style="padding:var(--sp-2) var(--sp-4);border-bottom:1px solid var(--table-cell-border)">
        <span class="pv-logo">${icon('hub')}</span>
        <h2 style="margin:0;font-size:var(--fs-4);font-weight:650">Global upstream chain</h2>
        <div class="pv-chips">${!state.proxiesEnabled ? chip('master switch off', 'warn', true) : up.enabled ? chip('enabled', 'ok', true) : chip('disabled')}${missing ? chip('proxy missing', 'err', true) : ''}${up.enabled && cur && !cur.enabled ? chip('proxy disabled', 'err', true) : ''}</div>
      </div>
      <div class="px-up-body">
        <div class="ui-small ui-muted">The gateway-wide exit for requests with no account or provider proxy of their own. One hop composes with a Cloudflare relay, but two tunnels cannot nest: a tunnel chain plus a tunnel account/provider proxy fails those requests closed — make one of the two a relay, or clear one.</div>
        ${up.enabled && cur && cur.kind !== 'cf_relay' && (tunnelClashes().providers.length || tunnelClashes().pins.length)
          ? `<div class="ui-small" role="alert" style="color:var(--ui-err)">Conflict: this tunnel chain cannot nest with ${esc(clashText(tunnelClashes()))} — those requests fail closed until one side becomes a relay or is cleared.</div>` : ''}
        <div class="ui-small px-up-current" role="status">${up.enabled && !state.proxiesEnabled
          ? `Stored chain proxy <b>${esc(cur ? (cur.name || cur.id) : (up.proxy_id || 'none'))}</b> — not in use while the master switch is off.`
          : up.enabled
          ? (cur && !cur.enabled
            ? `<span style="color:var(--ui-err)">Enabled, but <b>${esc(cur.name || cur.id)}</b> is disabled — chain requests fail closed.</span>`
            : cur
            ? `Currently via <b>${esc(cur.name || cur.id)}</b> · ${esc(KIND_LABEL[cur.kind] || cur.kind || '')} · <span class="ui-mono">${esc(cur.url || '—')}</span>`
            : `<span style="color:var(--ui-err)">Enabled, but its proxy (${esc(up.proxy_id || 'none')}) no longer exists — chain requests fail closed.</span>`)
          : (cur
            ? `Stored proxy (chain off): <b>${esc(cur.name || cur.id)}</b> · <span class="ui-mono">${esc(cur.url || '—')}</span>`
            : 'No chain proxy stored.')}</div>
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

  function masterPanel() {
    const provN = Object.keys(state.assignments || {}).length;
    const pinN = Object.keys(state.accountAssignments || {}).length;
    const chainOn = !!(state.upstream && state.upstream.enabled);
    return `<section class="ui-card px-panel" aria-label="Proxies master switch">
      <label class="ui-switch"><input type="checkbox" id="px-master-enabled"${state.proxiesEnabled ? ' checked' : ''}${state.masterSaving ? ' disabled' : ''} aria-label="Proxies enabled (master switch)"></label>
      <div class="px-panel-main"><div class="px-panel-t">${state.proxiesEnabled ? 'Proxies on' : 'Proxies off'}${state.masterSaving ? ' · saving…' : ''}</div>
      <div class="px-panel-d" title="Covers provider assignments, pinned accounts, the global chain and per-account proxy URLs. Off sends all of that traffic direct; stored assignments are kept.">${provN} provider assignment${provN === 1 ? '' : 's'} · ${pinN} pinned · chain ${chainOn ? 'on' : 'off'}</div></div>
      <span class="ui-spacer"></span>
      ${state.proxiesEnabled ? chip('on', 'ok', true) : chip('off — traffic direct', 'warn', true)}
    </section>`;
  }

  function chainPanel() {
    const up = state.upstream || { enabled: false, proxy_id: null, proxy: null };
    const cur = up.proxy || null;
    const missing = !!(up.proxy_id && !cur);
    const desc = !state.proxiesEnabled ? 'Master switch off — traffic goes direct'
      : missing ? 'Its proxy no longer exists — chain requests fail closed'
      : up.enabled && cur && !cur.enabled ? esc(cur.name || cur.id) + ' is disabled — chain requests fail closed'
      : up.enabled && cur ? 'Exit for requests with no proxy of their own · via ' + esc(cur.name || cur.id)
      : cur ? 'Exit for requests with no proxy of their own · stored: ' + esc(cur.name || cur.id)
      : 'Exit for requests with no proxy of their own · none selected';
    return `<section class="ui-card px-panel" aria-label="Global upstream chain">
      <div class="px-panel-main"><div class="px-panel-t">Global chain</div>
      <div class="px-panel-d">${desc}</div></div>
      <span class="ui-spacer"></span>
      ${missing || (up.enabled && cur && !cur.enabled) ? chip('broken', 'err', true)
        : up.enabled && state.proxiesEnabled ? chip('on', 'ok', true) : chip('off')}
      <button class="ui-btn ghost sm" data-act="chain-toggle" aria-expanded="${chainEditorOpen() ? 'true' : 'false'}">${chainEditorOpen() ? 'Hide setup' : 'Set up'}</button>
    </section>`;
  }

  // Editor opens on demand, but never hides an unsaved draft, a missing
  // chain proxy, or a tunnel conflict behind the Set up button.
  function chainEditorOpen() {
    if (state.chainOpen || upstreamDirty()) return true;
    const up = state.upstream || {};
    if (up.proxy_id && !up.proxy) return true;
    if (up.enabled && up.proxy && !up.proxy.enabled) return true;
    if (up.enabled && up.proxy && up.proxy.kind !== 'cf_relay'
      && (tunnelClashes().providers.length || tunnelClashes().pins.length)) return true;
    return false;
  }

  function summaryHtml() {
    const total = state.proxies.length;
    const alive = state.proxies.filter(isAlive).length;
    const failed = failedProxies().length;
    const relays = state.proxies.filter((p) => p.kind === 'cf_relay').length;
    const lats = state.proxies.map((p) => {
      const r = state.testResults.get(p.id);
      if (r && r.done) {
        const ok = r.hits.filter((h) => h.ok).map((h) => num(h.latency_ms)).filter((n) => n > 0);
        return ok.length ? Math.round(ok.reduce((a, b) => a + b, 0) / ok.length) : 0;
      }
      return effectiveState(p) === 'ok' ? num(p.latency_ms) : 0;
    }).filter((n) => n > 0).sort((a, b) => a - b);
    const fastest = lats.length ? lats[0] : 0;
    const median = lats.length ? lats[Math.floor(lats.length / 2)] : 0;
    const cell = (label, value, cls) => `<div class="px-sumcell"><div class="px-sl">${label}</div><div class="px-sv ${cls || ''}">${value}</div></div>`;
    return `<section class="ui-card px-summary" aria-label="Proxy summary">
      ${cell('Proxies', total)}
      ${cell('Alive', alive + (total ? ' <small>· ' + Math.round((alive / total) * 100) + '%</small>' : ''), 'ok')}
      ${cell('Failed last test', failed, failed ? 'err' : '')}
      ${cell('Relays', relays, 'accent')}
      ${cell('Fastest', fastest ? fastest + '<small> ms</small>' : '—')}
      ${cell('Median ping', median ? median + '<small> ms</small>' : '—')}
    </section>`;
  }

  function assignmentsCard() {
    const list = assignmentsList();
    const byId2 = new Map(state.proxies.map((x) => [x.id, x]));
    const pinRows = Object.keys(state.accountAssignments || {}).sort().map((conn) => {
      const pid = state.accountAssignments[conn]; const px = byId2.get(pid);
      return { conn, proxyId: pid, proxyName: px ? (px.name || px.id) : null };
    });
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
        <div class="pv-chips">${chip(list.length + (list.length === 1 ? ' provider' : ' providers'))}${pinRows.length ? chip(pinRows.length + ' pinned account' + (pinRows.length === 1 ? '' : 's')) : ''}</div>
      </div>
      ${list.length
        ? `<div class="px-table-wrap" tabindex="0" aria-label="Provider proxy assignments"><table class="ui-tbl"><thead><tr><th scope="col">Provider</th><th scope="col">Proxy</th><th scope="col" class="px-col-kind">State</th></tr></thead><tbody>${rows}</tbody></table></div>`
        : `<div class="ui-small ui-muted px-assign-empty">No provider is assigned a proxy yet.</div>`}
      ${pinRows.length ? `<div class="ui-small ui-muted px-assign-note">Pinned accounts (${pinRows.length}): ${pinRows.slice(0, 12).map((r) => esc(r.conn) + ' → ' + esc(r.proxyName || ('missing proxy (' + r.proxyId + ')'))).join(' · ')}${pinRows.length > 12 ? ' · +' + (pinRows.length - 12) + ' more' : ''}</div>` : ''}
      <div class="ui-small ui-muted px-assign-note">Assigned on the provider page; read-only here.${!state.proxiesEnabled
        ? ' Master switch off — none apply, traffic goes direct.'
        : ' A disabled or missing assigned proxy fails closed, with no fallback.'}</div>
    </section>`;
  }

  function testProgressHtml() {
    const run = state.testRun;
    if (!run) return '';
    const totalHits = run.total * run.hitsPerProxy;
    const doneHits = run.doneHits;
    const skippedHits = run.skippedHits || 0;
    const pct = totalHits ? Math.round(((doneHits + skippedHits) / totalHits) * 100) : 100;
    const results = [...state.testResults.values()];
    const okProxies = results.filter((r) => r.done && resultClass(r) === 'ok').length;
    const failedProxies = results.filter((r) => r.done && resultClass(r) === 'failed').length;
    const otherProxies = results.filter((r) => r.done && resultClass(r) === 'other').length;
    const title = run.finished
      ? (run.cancelled ? 'Proxy test cancelled' : 'Proxy test finished')
      : 'Testing proxies — ' + state.testing.size + ' at a time (max ' + TEST_CONCURRENCY + ')'
        + (run.currentName ? ' · latest ' + run.currentName : '');
    return `<section class="ui-card px-test-progress" id="px-test-progress" aria-label="Proxy test progress">
      <div class="px-test-head"><b>${esc(title)}</b>
        <span class="ui-small ui-muted" role="status">${run.done}/${run.total} proxies · ${doneHits}/${totalHits} hits${skippedHits ? ' · ' + skippedHits + ' skipped (dead)' : ''} · ${okProxies} reachable${failedProxies ? ' · ' + failedProxies + ' failed' : ''}${otherProxies ? ' · ' + otherProxies + ' not probed or chain issue' : ''}</span>
        <span class="ui-spacer"></span>
        ${run.finished
          ? '<button class="ui-btn ghost" data-act="test-clear">Dismiss</button>'
          : '<button class="ui-btn ghost" data-act="test-cancel">Cancel</button>'}
      </div>
      <div class="px-test-bar" role="progressbar" aria-valuemin="0" aria-valuemax="${totalHits}" aria-valuenow="${doneHits + skippedHits}" aria-label="Proxy test hits completed"><span style="width:${pct}%"></span></div>
    </section>`;
  }

  function listHtml() {
    if (state.loading && !state.proxies.length) return skeleton();
    if (state.error) return errorState();
    const head = testProgressHtml() + loadErrorBanner()
      + '<div class="px-topbar">' + masterPanel() + chainPanel() + '</div>'
      + (chainEditorOpen() ? upstreamCard() : '') + summaryHtml() + batchBar();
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
    const failed = state.proxies.filter((p) => p.enabled && rowProbe(p).st === 'failed').length;
    const chainBad = state.proxies.filter((p) => p.enabled && isChainState(rowProbe(p).st)).length;
    const parts = [
      state.proxies.length + (state.proxies.length === 1 ? ' proxy' : ' proxies'),
      on + ' enabled',
    ];
    if (failed) parts.push(failed + ' probe' + (failed === 1 ? '' : 's') + ' failed');
    if (chainBad) parts.push(chainBad + ' chain probe issue' + (chainBad === 1 ? '' : 's'));
    const n = Object.keys(state.assignments || {}).length;
    if (n) parts.push(n + (n === 1 ? ' provider' : ' providers') + ' assigned');
    const pinN = Object.keys(state.accountAssignments || {}).length;
    if (pinN) parts.push(pinN + ' pinned account' + (pinN === 1 ? '' : 's'));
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
    const testBtn = root.querySelector('[data-act="test-all"]');
    if (testBtn && !(state.testRun && !state.testRun.finished)) {
      testBtn.innerHTML = icon('play_arrow') + esc(testAllLabel());
    }
    root.querySelectorAll('#px-filter button').forEach((b) => {
      b.setAttribute('aria-pressed', b.dataset.filter === state.filter ? 'true' : 'false');
    });
    const dfBtn = root.querySelector('[data-act="disable-failed"]');
    if (dfBtn && dfBtn.dataset.armed !== '1') {
      const n = failedProxies().length;
      dfBtn.innerHTML = icon('block') + 'Disable failed (' + n + ')';
      dfBtn.disabled = !n || state.batchBusy;
      dfBtn.title = n ? 'Turn off the ' + n + ' proxies whose last test failed — nothing is deleted, undo is offered'
        : 'No enabled proxy failed its last test';
    }
    const all = document.getElementById('px-select-all');
    if (all) {
      const shown = visibleProxies().slice(0, state.poolShown);
      const sel = shown.filter((x) => state.selected.has(x.id)).length;
      all.indeterminate = sel > 0 && sel < shown.length;
    }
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
      state.accountAssignments = pickAssignments(res && res.account_assignments);
      state.upstream = (res && res.upstream && typeof res.upstream === 'object' && !Array.isArray(res.upstream)) ? res.upstream : null;
      state.proxiesEnabled = !res || res.proxies_enabled !== false;
      state.loadError = (res && typeof res.load_error === 'string' && res.load_error) || null;
      if (!upstreamDirty()) state.upDraft = null; // resync; keep unsaved edits
    } catch (e) {
      state.error = (e && e.message) || String(e);
    }
    state.selected = new Set([...state.selected].filter((id) => state.proxies.some((x) => x.id === id)));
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

  // ── drawer ───────────────────────────────────────────────────────────────
  // Registered in the shared overlay stack and closed on SPA navigation:
  // the scrim is body-appended, so without this it orphaned over the next
  // page and Escape (which required #px-page) could no longer close it.
  const drawerActs = {};
  let lastFocus = null;
  let drawerOverlay = null;
  let drawerAbort = null;
  let drawerPrevOverflow = '';

  function drawerFocusables(root) {
    const items = Array.from(root.querySelectorAll(
      'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]),'
      + ' textarea:not([disabled]), summary, [contenteditable="true"], [tabindex]:not([tabindex="-1"])'))
      .filter((el) => !el.hidden && !el.closest('[aria-hidden="true"]')
        && el.getClientRects().length && getComputedStyle(el).visibility !== 'hidden');
    // A radio group is one sequential stop, not one per input.
    const seenRadio = new Set();
    return items.filter((el) => {
      if (el.type !== 'radio' || !el.name) return true;
      if (seenRadio.has(el.name)) return el.checked;
      seenRadio.add(el.name);
      return true;
    });
  }

  function closeDrawer(opts) {
    const scrim = document.getElementById('px-scrim');
    const wasOpen = !!scrim;
    if (scrim && scrim.parentNode) scrim.parentNode.removeChild(scrim);
    if (drawerAbort) { drawerAbort.abort(); drawerAbort = null; }
    if (drawerOverlay) { drawerOverlay.release(); drawerOverlay = null; }
    if (wasOpen) document.documentElement.style.overflow = drawerPrevOverflow || '';
    if (window.uiCloseSelects) window.uiCloseSelects();
    const restore = !opts || opts.restoreFocus !== false;
    const opener = lastFocus;
    lastFocus = null;
    if (!wasOpen || !restore) return;
    if (opener && opener.isConnected && opener.getClientRects().length) {
      try { opener.focus(); return; } catch (e) { /* fall through */ }
    }
    const fallback = document.querySelector('#page h1, #page h2') || document.getElementById('page');
    if (fallback) {
      if (!fallback.hasAttribute('tabindex')) fallback.setAttribute('tabindex', '-1');
      try { fallback.focus(); } catch (e) { /* gone */ }
    }
  }

  function openDrawer(opts) {
    closeDrawer({ restoreFocus: false });
    lastFocus = document.activeElement;
    const scrim = document.createElement('div');
    scrim.className = 'ui-scrim';
    scrim.id = 'px-scrim';
    scrim.innerHTML = `<div class="ui-drawer" role="dialog" aria-modal="true" aria-labelledby="px-drawer-title" tabindex="-1">
      <div class="ui-drawer-head"><h2 id="px-drawer-title">${esc(opts.title)}</h2>
        <button class="ui-iconbtn" data-act="close" title="Close" aria-label="Close dialog" style="margin-left:auto">${icon('close')}</button>
      </div>
      <div class="ui-drawer-body" id="px-drawer-body">${opts.body || ''}</div>
      ${opts.foot ? `<div class="ui-drawer-foot">${opts.foot}</div>` : ''}
    </div>`;
    document.body.appendChild(scrim);
    drawerOverlay = window.uiOverlay ? window.uiOverlay.push(scrim, 'drawer') : null;
    drawerPrevOverflow = document.documentElement.style.overflow;
    document.documentElement.style.overflow = 'hidden';
    drawerAbort = new AbortController();
    const ac = drawerAbort.signal;
    // SPA navigation runs page cleanups before wiping #page; a body-appended
    // scrim must close there (without stealing focus from the new page).
    (window.__pageCleanups = window.__pageCleanups || []).push(() => {
      if (document.getElementById('px-scrim') === scrim) closeDrawer({ restoreFocus: false });
    });
    scrim.addEventListener('mousedown', (e) => { if (e.target === scrim) closeDrawer(); }, { signal: ac });
    scrim.addEventListener('click', (e) => {
      const el = e.target.closest && e.target.closest('[data-act]');
      if (!el || !scrim.contains(el)) return;
      const fn = drawerActs[el.dataset.act];
      if (fn) { e.preventDefault(); fn(el, scrim); }
    }, { signal: ac });
    document.addEventListener('keydown', (e) => {
      if (drawerOverlay && !drawerOverlay.isTop()) return;
      if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); closeDrawer(); return; }
      if (e.key !== 'Tab') return;
      const focusable = drawerFocusables(scrim);
      if (!focusable.length) { e.preventDefault(); scrim.querySelector('.ui-drawer').focus(); return; }
      const firstEl = focusable[0];
      const lastEl = focusable[focusable.length - 1];
      if (e.shiftKey && (document.activeElement === firstEl || !scrim.contains(document.activeElement))) {
        e.preventDefault(); lastEl.focus();
      } else if (!e.shiftKey && (document.activeElement === lastEl || !scrim.contains(document.activeElement))) {
        e.preventDefault(); firstEl.focus();
      }
    }, { signal: ac, capture: true });
    scrim.addEventListener('change', (e) => {
      const el = e.target;
      if (el && el.id === 'px-d-kind') syncKindFields(scrim);
    }, { signal: ac });
    if (opts.mount) opts.mount(scrim);
    const first = scrim.querySelector('.ui-drawer-body input, .ui-drawer-body select, .ui-drawer-body textarea')
      || drawerFocusables(scrim).find((el) => el.dataset.act !== 'close')
      || scrim.querySelector('.ui-drawer');
    try { first.focus(); } catch (e) { /* noop */ }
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
    const warn = scrim.querySelector('#px-d-kindwarn');
    if (warn) {
      const orig = scrim.dataset.origKind || '';
      const changed = orig && orig !== kind;
      warn.hidden = !changed;
      warn.textContent = changed
        ? (kind === 'cf_relay'
          ? 'Changing kind clears the stored username and password — a relay uses a relay token instead.'
          : 'Changing kind clears the stored relay token — a tunnel uses username and password instead.')
        : '';
    }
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
        <input class="ui-input" id="px-d-name" value="${esc(p.name || '')}" placeholder="eu-proxy" spellcheck="false"></div>
      <div class="ui-field"><label for="px-d-kind">Kind</label>
        <div class="ui-help" id="px-d-kindwarn" role="alert" hidden></div>
        <select class="ui-select" id="px-d-kind">
          ${KINDS.map(([id, label]) => `<option value="${esc(id)}"${kind === id ? ' selected' : ''}>${esc(label)}</option>`).join('')}
        </select></div>
      <div class="ui-field"><label for="px-d-url">URL</label>
        <input class="ui-input" id="px-d-url" value="${isEdit ? esc(p.url || '') : ''}" autocomplete="off" spellcheck="false"
          placeholder="${esc(KIND_PH[kind] || KIND_PH.http)}">
        <div class="ui-help">${isEdit
          ? 'Shown masked. Type a replacement to change it; leave as-is to keep it.'
          : 'Credentials below are never shown again.'}</div></div>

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
        <div class="ui-help">Relays only; tunnels use user + password.</div>
        ${credHelp(p.has_relay_token, 'px-d-token-clear', 'relay token')}</div>

      <div class="ui-eyebrow">State</div>
      <label class="px-switch-row"><input type="checkbox" id="px-d-enabled"${p.enabled !== false ? ' checked' : ''}>
        Enabled</label>
      ${isEdit ? `<div class="ui-eyebrow">This proxy</div>
      <div class="ui-help">${esc(probeSummary(p))}</div>` : ''}`;
    const foot = `<button class="ui-btn ghost" data-act="close">Cancel</button>
      <button class="ui-btn primary" data-act="proxy-save">${isEdit ? 'Save changes' : 'Add proxy'}</button>`;
    const scrim = openDrawer({
      title: isEdit ? 'Edit proxy' : 'Add proxy',
      body,
      foot,
      mount: (root) => {
        root.dataset.mode = isEdit ? 'edit' : 'add';
        if (isEdit) { root.dataset.proxy = p.id; root.dataset.origKind = p.kind || ''; }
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
    if (credentialledName(name)) { say('Name must not contain credentials (user:pass@…) — names are shown unmasked', false); return; }
    if (kind === 'cf_relay' && /^https?:\/\/[^/]*@/.test(url)) { say('Relay URL must not contain user:pass@ — put the credential in Relay token', false); return; }
    if (kind === 'cf_relay' && (!token && !(isEdit && (state.proxies.find((x) => x.id === root.dataset.proxy) || {}).has_relay_token) || /^http:\/\//i.test(url))) {
      const why = /^http:\/\//i.test(url) ? 'plain http (not https)' : 'no relay token';
      if (!await window.uiConfirmDialog('Save relay anyway?', 'This relay has ' + why + '. Anyone who can reach it may be able to use it as an open exit.', 'Save anyway')) return;
    }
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
        throw new Error('A password needs a username.');
      }
      if (isEdit) {
        const p = state.proxies.find((x) => x.id === root.dataset.proxy);
        if (!p) throw new Error('proxy disappeared');
        if (!name) throw new Error('Name cannot be blank.');
        if (!url) throw new Error('URL cannot be blank.');
        if (clearUser && !clearPass && p.has_password && !pass) {
          throw new Error('Clear or replace the stored password too.');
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
        <div class="ui-help">One per line; user:pass@host works.</div></div>
      <div class="ui-field"><label for="px-b-kind">Kind</label>
        <select class="ui-select" id="px-b-kind">
          <option value="auto">Auto — detect from each URL</option>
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
    const rawLines = String((root.querySelector('#px-b-lines') || {}).value || '')
      .split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
    const seen = new Set(); const lines = []; let dupes = 0;
    for (const l of rawLines) { if (seen.has(l)) dupes += 1; else { seen.add(l); lines.push(l); } }
    if (!lines.length) { if (out) out.textContent = 'Paste at least one proxy URL.'; return; }
    if (credentialledName(prefix)) { if (out) out.textContent = 'Name prefix must not contain credentials — names are shown unmasked.'; return; }
    const ambiguous = forced === 'auto' ? lines.filter((l) => /^https:\/\/[^/:]+\/?$/i.test(l)) : [];
    el.disabled = true;
    root.dataset.batchCancelled = '';
    let ok = 0; const failed = [];
    try {
      for (let i = 0; i < lines.length; i++) {
        if (root.dataset.batchCancelled === '1' || !document.body.contains(root)) break;
        const url = lines[i];
        const kind = forced === 'auto' ? detectKind(url) : forced;
        try {
          await write('/v1/proxies', {
            method: 'POST', headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ name: prefix + ' ' + (i + 1), kind, url, enabled: true }),
          });
          ok += 1;
        } catch (e) {
          failed.push(url);
          if (out) out.textContent = 'Line ' + (i + 1) + ' failed: ' + ((e && e.message) || 'rejected');
        }
        if (out && !failed.length) out.textContent = 'Adding… ' + (i + 1) + '/' + lines.length;
      }
      const cancelled = root.dataset.batchCancelled === '1';
      const notes = [dupes ? dupes + ' duplicate line' + (dupes===1?'':'s') + ' skipped' : '',
        ambiguous.length ? ambiguous.length + ' https URL' + (ambiguous.length===1?'':'s') + ' without a port treated as Cloudflare relay — pin Kind if that is wrong' : ''].filter(Boolean).join(' · ');
      if (out) out.textContent = (cancelled ? 'Cancelled. ' : '') + ok + ' added'
        + (failed.length ? ' · ' + failed.length + ' failed — kept below so retry does not duplicate the rest' : '')
        + (notes ? ' · ' + notes : '');
      say(ok + ' prox' + (ok === 1 ? 'y' : 'ies') + ' added' + (failed.length ? ', ' + failed.length + ' failed' : ''), !failed.length && !cancelled);
      if (failed.length) { const ta = root.querySelector('#px-b-lines'); if (ta) ta.value = failed.join('\n'); }
      if (ok) await refresh();
      if (ok && !failed.length && !cancelled && document.getElementById('px-scrim') === root) closeDrawer();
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
        : dirty ? 'Unsaved changes.'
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
    const clashes = draft.enabled && px && px.kind !== 'cf_relay' ? tunnelClashes() : { providers: [], pins: [] };
    const clashWarn = (clashes.providers.length || clashes.pins.length)
      ? ' Warning: this is a tunnel, and ' + clashText(clashes) + ' already use a tunnel — two tunnels cannot nest, so those requests will fail closed until one side becomes a relay or is cleared.'
      : '';
    if (draft.enabled && !up.enabled) {
      if (!await window.uiConfirmDialog('Enable global upstream chain', 'Route traffic with no account/provider proxy through "' + exitName + '"?' + clashWarn, 'Enable chain')) return;
    } else if (draft.enabled && up.enabled && draft.proxy_id !== (up.proxy_id || '')) {
      if (!await window.uiConfirmDialog('Switch chain proxy', 'Move chain traffic to "' + exitName + '" immediately?' + clashWarn, 'Switch')) return;
    } else if (clashWarn) {
      if (!await window.uiConfirmDialog('Save chain anyway?', 'Saving this tunnel chain.' + clashWarn, 'Save chain')) return;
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
      say(draft.enabled ? 'Chain enabled' : 'Chain saved (off)');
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
        + (run && !run.finished ? 'Testing ' + run.done + '/' + run.total : testAllLabel());
    }
    if (currentId) {
      const proxy = state.proxies.find((x) => x.id === currentId);
      const row = document.querySelector('[data-proxy="' + window.CSS.escape(currentId) + '"]');
      const cell = row && row.querySelector('.px-ping');
      if (proxy && cell) cell.outerHTML = pingCell(proxy);
      const testBtn = row && row.querySelector('[data-act="test"]');
      if (testBtn) {
        testBtn.disabled = state.testing.has(currentId);
        testBtn.innerHTML = icon(state.testing.has(currentId) ? 'hourglass_empty' : 'play_arrow');
      }
    }
  }

  // Bounded concurrency: up to TEST_CONCURRENCY proxies at once, hits
  // sequential per proxy. A live exit gets all five hits (one proves
  // almost nothing about a flaky exit; five show the pattern), but a
  // dead verdict before any success stops that proxy at once —
  // re-dialling a corpse four more times only burns timeouts. Cancel
  // aborts in-flight probes via AbortController, not just between
  // hits; an aborted hit is not recorded as a failure verdict.
  async function runProxyTests(rows) {
    if (state.testRun && !state.testRun.finished) return;
    if (!rows.length) { say('Nothing to test', false); return; }
    state.testResults = new Map();
    state.testAbort = typeof AbortController !== 'undefined' ? new AbortController() : null;
    state.testRun = {
      total: rows.length, done: 0, doneHits: 0, skippedHits: 0,
      currentId: null, currentName: '', hit: 0,
      hitsPerProxy: TEST_HITS_PER_PROXY, cancelled: false, finished: false,
    };
    paint();
    let next = 0;
    const worker = async () => {
      while (next < rows.length) {
        if (state.testRun.cancelled) return;
        const proxy = rows[next++];
        const result = { hits: [], done: false };
        state.testResults.set(proxy.id, result);
        state.testing.add(proxy.id);
        state.testRun.currentId = proxy.id;
        state.testRun.currentName = proxy.name || proxy.id;
        updateTestUi(proxy.id);
        for (let hit = 1; hit <= TEST_HITS_PER_PROXY; hit += 1) {
          if (state.testRun.cancelled) break;
          state.testRun.hit = hit;
          try {
            const v = await api('/v1/proxies/' + encodeURIComponent(proxy.id) + '/test',
              { method: 'POST', signal: state.testAbort ? state.testAbort.signal : undefined });
            if (state.testRun.cancelled) break;
            // PX-06 state wins; an older gateway only sends ok/error.
            const hitState = (v && typeof v.state === 'string' && v.state)
              || (v && v.ok ? 'ok' : 'failed');
            result.hits.push({
              ok: hitState === 'ok',
              state: hitState,
              detail: (v && v.detail) || '',
              scope: (v && v.scope) || '',
              target: targetText(v, ''),
              exit: exitText(v, ''),
              chainExit: (v && (v.chain_exit_ip || v.chain_exit_host)) || '',
              chainId: (v && v.chain_proxy_id) || '',
              latency_ms: num(v && v.latency_ms),
              status: v && v.status,
              error: hitState === 'failed' ? ((v && v.error) || '') : '',
            });
          } catch (e) {
            if (state.testRun.cancelled) break; // aborted: no verdict
            result.hits.push({ ok: false, state: 'failed', detail: '', scope: '', target: '', exit: '', chainExit: '', chainId: '', latency_ms: 0, error: (e && e.message) || 'Test failed' });
          }
          state.testRun.doneHits += 1;
          updateTestUi(proxy.id);
          // Fail fast: until a hit succeeds, any non-ok verdict is the
          // answer for this proxy; skip its remaining hits. Once one
          // hit is ok the exit is alive and earns the full five.
          const lastHit = result.hits[result.hits.length - 1];
          if (lastHit && !lastHit.ok && !result.hits.some((h) => h.ok)) {
            state.testRun.skippedHits += TEST_HITS_PER_PROXY - hit;
            break;
          }
        }
        state.testing.delete(proxy.id);
        if (!state.testRun.cancelled) {
          result.done = true; result.at = Date.now();
          state.testRun.done += 1;
        }
        updateTestUi(proxy.id);
      }
    };
    await Promise.all(Array.from(
      { length: Math.min(TEST_CONCURRENCY, rows.length) }, () => worker()));
    state.testRun.finished = true;
    state.testRun.currentId = null;
    state.testAbort = null;
    const results = [...state.testResults.values()].filter((r) => r.done);
    const ok = results.filter((r) => resultClass(r) === 'ok').length;
    const fail = results.filter((r) => resultClass(r) === 'failed').length;
    const other = results.length - ok - fail;
    const chainBad = results.some((r) => r.hits.some((h) => isChainState(h.state)));
    const summary = ok + ' reachable' + (fail ? ' · ' + fail + ' failed' : '')
      + (other ? ' · ' + other + ' not probed or chain issue' : '')
      + (state.testRun.cancelled
        ? ' · ' + (state.testRun.total - results.length) + ' not finished' : '');
    say(state.testRun.cancelled ? 'Proxy test cancelled — ' + summary : summary,
      fail === 0 && !chainBad && !state.testRun.cancelled);
    await refresh(true);
  }

  async function testProxy(id) {
    const proxy = state.proxies.find((x) => x.id === id);
    if (proxy) await runProxyTests([proxy]);
  }

  async function testAll() {
    const shown = visibleProxies();
    const enabled = shown.filter((p) => p.enabled);
    if (shown.length !== enabled.length) say('Skipping ' + (shown.length - enabled.length) + ' disabled prox' + (shown.length - enabled.length === 1 ? 'y' : 'ies'), true);
    await runProxyTests(enabled);
  }
  function testAllLabel() {
    const shown = visibleProxies().filter((p) => p.enabled).length;
    return 'Test matching (' + shown + ')';
  }

  // ── batch actions ─────────────────────────────────────────────────────────
  const selectedProxies = () => state.proxies.filter((p) => state.selected.has(p.id));
  function usedCount(rows) {
    return rows.filter((p) => usedBy(p.id).length || pinsBy(p.id).length
      || (state.upstream && state.upstream.proxy_id === p.id && state.upstream.enabled)).length;
  }
  // Bounded concurrency: sequential PATCHes crawl at pool scale,
  // unbounded would burst the gateway. Six in flight is plenty.
  async function patchEnabledBatch(rows, enabled) {
    const done = []; let failed = 0; let next = 0;
    async function worker() {
      while (next < rows.length) {
        const p = rows[next]; next += 1;
        try { await patchProxy(p.id, { enabled }); done.push(p); } catch (e) { failed += 1; }
      }
    }
    await Promise.all(Array.from({ length: Math.min(6, rows.length) }, worker));
    return { done, failed };
  }
  async function setEnabledBatch(rows, enabled, verb) {
    const targets = rows.filter((p) => !!p.enabled !== enabled);
    if (!targets.length) { say('Nothing to ' + verb + ' — already ' + (enabled ? 'enabled' : 'disabled')); return; }
    state.batchBusy = true; paint();
    const { done, failed } = await patchEnabledBatch(targets, enabled);
    state.batchBusy = false;
    await refresh(true);
    const msg = done.length + ' prox' + (done.length === 1 ? 'y' : 'ies') + ' ' + (enabled ? 'enabled' : 'disabled')
      + (failed ? ' · ' + failed + ' failed' : '');
    if (done.length) {
      sayUndo(msg, async () => {
        await patchEnabledBatch(done, !enabled);
        say('Undone — ' + done.length + ' prox' + (done.length === 1 ? 'y' : 'ies') + ' ' + (enabled ? 'disabled again' : 're-enabled'));
        await refresh(true);
      });
    } else say(msg, false);
  }
  async function deleteBatch(rows) {
    state.batchBusy = true; paint();
    let deleted = 0; let failed = 0; let unassigned = 0; let chainOff = false;
    for (const p of rows) {
      try {
        const res = await write('/v1/proxies/' + encodeURIComponent(p.id), { method: 'DELETE' });
        deleted += 1;
        state.selected.delete(p.id);
        if (res && Array.isArray(res.unassigned_providers)) unassigned += res.unassigned_providers.length;
        if (res && res.upstream_disabled) { chainOff = true; state.upDraft = null; }
      } catch (e) { failed += 1; }
    }
    state.batchBusy = false;
    await refresh(true);
    say(deleted + ' prox' + (deleted === 1 ? 'y' : 'ies') + ' deleted'
      + (unassigned ? ' · ' + unassigned + ' provider' + (unassigned === 1 ? '' : 's') + ' unassigned' : '')
      + (chainOff ? ' · global chain disabled' : '')
      + (failed ? ' · ' + failed + ' failed' : ''), !failed);
  }
  async function toggleOne(id, on, el) {
    const p = state.proxies.find((x) => x.id === id);
    if (!p) return;
    if (!on) {
      const users = usedBy(id); const pins = pinsBy(id);
      const chain = !!(state.upstream && state.upstream.proxy_id === id && state.upstream.enabled);
      if ((users.length || pins.length || chain)
        && !await window.uiConfirmDialog('Disable this proxy?',
          [users.length ? users.length + ' provider' + (users.length === 1 ? '' : 's') : '', pins.length ? pins.length + ' pinned account' + (pins.length === 1 ? '' : 's') : '', chain ? 'the global chain' : '']
            .filter(Boolean).join(', ') + ' will fail closed — no fallback.', 'Disable')) {
        paint(); return;
      }
    }
    try {
      await patchProxy(id, { enabled: on });
      say(on ? 'Proxy enabled' : 'Proxy disabled');
    } catch (e) { say((e && e.message) || 'Update failed', false); }
    await refresh();
  }

  const acts = {
    retry: () => { if (!state.proxies.length) { state.loading = true; paint(); } refresh(); },
    add: () => openProxyDrawer(null),
    batch: () => openBatchDrawer(),
    'test-all': () => testAll(),
    'disable-failed': async (el) => {
      const rows = failedProxies();
      if (!rows.length || state.batchBusy) return;
      const used = usedCount(rows);
      if (used && !window.uiArmConfirm(el, 'Confirm disable ' + rows.length + ' — ' + used + ' in use will fail closed')) return;
      await setEnabledBatch(rows, false, 'disable');
    },
    'select-failed': () => { failedProxies().forEach((p) => state.selected.add(p.id)); paint(); },
    'select-clear': () => { state.selected.clear(); paint(); },
    'batch-test': async () => {
      const rows = selectedProxies();
      const enabled = rows.filter((p) => p.enabled);
      if (rows.length !== enabled.length) say('Skipping ' + (rows.length - enabled.length) + ' disabled prox' + (rows.length - enabled.length === 1 ? 'y' : 'ies'), true);
      await runProxyTests(enabled);
    },
    'batch-enable': () => setEnabledBatch(selectedProxies(), true, 'enable'),
    'batch-disable': async (el) => {
      const rows = selectedProxies().filter((p) => p.enabled);
      const used = usedCount(rows);
      if (used && !window.uiArmConfirm(el, 'Confirm disable ' + rows.length + ' — ' + used + ' in use will fail closed')) return;
      await setEnabledBatch(rows, false, 'disable');
    },
    'batch-delete': async (el) => {
      const rows = selectedProxies();
      if (!rows.length) return;
      const used = usedCount(rows);
      if (!window.uiArmConfirm(el, 'Confirm delete ' + rows.length + (used ? ' — ' + used + ' in use get unassigned' : ''))) return;
      await deleteBatch(rows);
    },
    'test-cancel': () => { if (state.testRun) { state.testRun.cancelled = true;
      if (state.testAbort) { try { state.testAbort.abort(); } catch (e) {} }
      updateTestUi(state.testRun.currentId); } },
    'test-clear': () => { state.testRun = null; state.testResults = new Map(); paint(); },
    'upstream-save': () => saveUpstream(),
    'master-toggle': async (el) => {
      if (state.masterSaving) return;
      const previous = state.proxiesEnabled;
      const wanted = !!el.checked;
      if (!wanted) {
        const provN = Object.keys(state.assignments || {}).length;
        const pinN = Object.keys(state.accountAssignments || {}).length;
        const chainOn = !!(state.upstream && state.upstream.enabled);
        if (provN || pinN || chainOn) {
          const okOff = await window.uiConfirmDialog('Turn all proxies off?',
            'This ignores ' + provN + ' provider assignment' + (provN===1?'':'s') + ', ' + pinN
            + ' pinned account' + (pinN===1?'':'s') + (chainOn ? ', the global chain' : '')
            + ' and per-account proxy URLs — all that traffic goes direct. Stored assignments are kept.',
            'Turn proxies off');
          if (!okOff) { paint(); const cb = document.getElementById('px-master-enabled'); if (cb) cb.focus(); return; }
        }
      }
      state.proxiesEnabled = wanted;
      state.masterSaving = true;
      paint();
      try {
        const res = await write('/v1/proxies/enabled', {
          method: 'PUT', headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ enabled: wanted }),
        });
        state.proxiesEnabled = !res || res.proxies_enabled !== false;
        say(state.proxiesEnabled ? 'Proxies enabled' : 'Proxies off — traffic direct');
      } catch (e) {
        state.proxiesEnabled = previous;
        say((e && e.message) || 'Update failed', false);
      } finally {
        state.masterSaving = false;
      }
      await refresh(true);
      const cb = document.getElementById('px-master-enabled'); if (cb) cb.focus();
    },
    'upstream-reset': () => { state.upDraft = null; paint(); },
    'clear-filters': () => {
      state.q = '';
      state.filter = '';
      const q = document.getElementById('px-q');
      if (q) q.value = '';
      paint();
    },
    filter: (el) => { state.filter = el.dataset.filter || ''; state.poolShown = 100; paint(); },
    'chain-toggle': () => { state.chainOpen = !state.chainOpen; paint(); },
    'pool-more': () => { state.poolShown += 100; paint(); },
    test: (el) => testProxy(el.dataset.id),
    edit: (el) => {
      const p = state.proxies.find((x) => x.id === el.dataset.id);
      if (p) openProxyDrawer(p);
    },
    del: async (el) => {
      const p = state.proxies.find((x) => x.id === el.dataset.id);
      if (!p) return;
      const wasChain = !!(state.upstream && state.upstream.proxy_id === p.id);
      const chainWasOn = wasChain && !!state.upstream.enabled;
      const pinCount = pinsBy(p.id).length;
      const provCount = usedBy(p.id).length;
      if (!window.uiArmConfirm(el, (pinCount || provCount || wasChain)
        ? 'Confirm delete — unassigns ' + provCount + ' provider' + (provCount === 1 ? '' : 's') + ', ' + pinCount + ' pinned account' + (pinCount === 1 ? '' : 's') + (wasChain ? ', clears chain' : '')
        : undefined)) return;
      try {
        const res = await write('/v1/proxies/' + encodeURIComponent(p.id), { method: 'DELETE' });
        const unassigned = (res && Array.isArray(res.unassigned_providers)) ? res.unassigned_providers : [];
        const chainOff = !!(res && res.upstream_disabled);
        if (chainOff) state.upDraft = null;
        const bits = [];
        if (unassigned.length) bits.push(unassigned.length + ' provider' + (unassigned.length === 1 ? '' : 's') + ' unassigned');
        if (pinCount) bits.push(pinCount + ' pinned account' + (pinCount === 1 ? '' : 's') + ' unpinned');
        if (chainOff) bits.push(chainWasOn ? 'global chain disabled' : 'global chain selection cleared');
        say('Proxy deleted' + (bits.length ? ' — ' + bits.join(' · ') : ''));
        await refresh();
        if (unassigned.length || chainOff || pinCount) {
          openDrawer({
            title: 'Proxy deleted',
            body: `<div class="ui-small">“${esc(p.name || p.id)}” was removed.${chainOff
              ? (chainWasOn
                ? ' The <b>global chain was disabled</b> — other traffic now goes direct.'
                : ' The stored chain proxy was cleared.')
              : ''}</div>
              ${unassigned.length ? `<div class="ui-eyebrow" style="margin-top:var(--sp-3)">Providers unassigned (${unassigned.length})</div>
              <div class="ui-small ui-muted">These now use the global chain${state.upstream && state.upstream.enabled ? ' (on)' : ' (off — direct)'}:</div>
              <ul class="px-del-list ui-small">${unassigned.map((name) => `<li>${esc(name)}</li>`).join('')}</ul>` : ''}${pinCount ? '<div class="ui-small ui-muted" style="margin-top:var(--sp-2)">' + pinCount + ' pinned account' + (pinCount === 1 ? ' was' : 's were') + ' unpinned and now follow the provider/chain route.</div>' : ''}`,
            foot: '<button class="ui-btn primary" data-act="close">Done</button>',
          });
        }
      } catch (e) { say((e && e.message) || 'Delete failed', false); await refresh(); }
    },
  };

  drawerActs.close = (el, root) => { if (root) root.dataset.batchCancelled = '1'; closeDrawer(); };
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
      if (el.dataset && el.dataset.select) {
        if (el.checked) state.selected.add(el.dataset.select); else state.selected.delete(el.dataset.select);
        paint();
      }
      if (el.id === 'px-select-all') {
        const shown = visibleProxies().slice(0, state.poolShown);
        shown.forEach((x) => { if (el.checked) state.selected.add(x.id); else state.selected.delete(x.id); });
        paint();
      }
      if (el.dataset && el.dataset.toggle) toggleOne(el.dataset.toggle, !!el.checked, el);
      if (el.id === 'px-up-enabled') { upstreamDraft().enabled = !!el.checked; syncUpstreamCard(); }
      if (el.id === 'px-up-proxy') { upstreamDraft().proxy_id = el.value || ''; syncUpstreamCard(); }
    });

    root.addEventListener('input', (e) => {
      const el = e.target;
      if (!el) return;
      if (el.id === 'px-q') { state.q = el.value; state.poolShown = 100; paint(); }
    });
  }

  // ── page module ───────────────────────────────────────────────────────────
  const page = {
    title: 'Proxies',
    body() {
      closeDrawer({ restoreFocus: false });
      const filterBtn = (id, label) =>
        `<button data-act="filter" data-filter="${esc(id)}" aria-pressed="${state.filter === id ? 'true' : 'false'}">${esc(label)}</button>`;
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
          <div class="ui-seg" id="px-filter" role="group" aria-label="Proxy filter">
            ${filterBtn('', 'All')}${filterBtn('alive', 'Alive')}${filterBtn('failed', 'Failed')}${filterBtn('relays', 'Relays')}${filterBtn('http', 'HTTP')}${filterBtn('socks5', 'SOCKS5')}${filterBtn('unused', 'Unused')}${filterBtn('disabled', 'Disabled')}
          </div>
          <span class="ui-spacer"></span>
          <button class="ui-btn danger" data-act="disable-failed" ${failedProxies().length ? '' : 'disabled'}>${icon('block')}Disable failed (${failedProxies().length})</button>
          <button class="ui-btn ghost" data-act="test-all" title="Probe every enabled proxy matching the filters — ${TEST_HITS_PER_PROXY} hits each if alive, ${TEST_CONCURRENCY} at a time" ${state.testRun && !state.testRun.finished ? 'disabled' : ''}>${icon(state.testRun && !state.testRun.finished ? 'hourglass_empty' : 'play_arrow')}${state.testRun && !state.testRun.finished ? 'Testing ' + state.testRun.done + '/' + state.testRun.total : esc(testAllLabel())}</button>
          <button class="ui-btn ghost" data-act="batch">${icon('playlist_add')}Import</button>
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
