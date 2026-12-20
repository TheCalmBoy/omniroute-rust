// pages/quota.js — Provider quota (limits) page.
//
// Replaces the legacy PAGES.quota renderer in app.js. Same conventions as
// pages/proxies.js: IIFE, page stylesheet through uiStyle, api() for fetches,
// esc() for interpolation, one toolbar row, four states (loading / empty /
// error with retry / populated).
//
// Backend (src/server/dashboard.rs):
//   GET  /v1/provider-quotas              {accounts:[…], totals:{total,critical,warning,healthy}}
//   GET  /v1/quota/usage                  {accounts:[{provider,connection_id,name,windows:[…]}]}
//   GET  /v1/account-quotas               upstream per-credential windows (often percent-only)
// All three merge into ONE section per provider: combined bars once per
// name+kind+unit+source, then compact per-account rows. Nothing repeats.
//   POST /v1/provider-quotas/{provider}   {cutoff?, balance?, currency?, tier?, note?}
//
// One row is one connected provider (or one override whose provider has no live
// registration). `windowHits` is this account's rate-window hit count;
// `cutoff` is the operator's per-account threshold (each account gets its
// own; provider totals are cutoff x eligible accounts). severity is
// computed server-side
// from the two, so this page never invents its own colour rules.
(function () {
  'use strict';

  const CSS = `
#pq-page { padding: 0 0 var(--sp-6); max-width: none; }
#pq-toolbar { position: relative; overflow: visible; border-bottom: 0; flex-wrap: nowrap; }
.pq-search { flex: 1 1 220px; max-width: 340px; min-width: 0; }
.pq-name { display: block; max-width: 280px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.pq-col-num { width: 92px; text-align: right; }
.pq-col-sev { width: 118px; }
.pq-col-acts { width: 96px; }
.pq-acts { display: flex; justify-content: flex-end; gap: 2px; }
.ui-tbl tbody tr:hover .pq-acts, .ui-tbl tbody tr:focus-within .pq-acts { opacity: 1; }
.pq-kpis { display: grid; grid-template-columns: repeat(auto-fit, minmax(150px, 1fr)); gap: 8px; margin-bottom: var(--sp-3); }
.pq-kpi { border: 1px solid var(--color-border); border-radius: 6px; background: var(--color-surface); padding: 10px 12px; }
.pq-kpi dt { font-size: 10.5px; letter-spacing: .04em; text-transform: uppercase; color: var(--color-text-muted); margin: 0; }
.pq-kpi dd { margin: 2px 0 0; font-size: 20px; font-weight: 600; font-variant-numeric: tabular-nums; }
.pq-kpi.critical dd { color: var(--ui-err); }
.pq-kpi.warning dd { color: var(--ui-warn); }
.pq-kpi.healthy dd { color: var(--ui-ok); }
.pq-bar { display: block; width: 74px; height: 5px; border-radius: 3px; background: var(--color-bg-alt); overflow: hidden; margin-left: auto; }
.pq-bar > span { display: block; height: 100%; background: var(--color-primary); }
.pq-bar.critical > span { background: var(--ui-err); }
.pq-bar.warning > span { background: var(--ui-warn); }
.pq-empty-actions { display: flex; gap: var(--sp-2); justify-content: center; margin-top: var(--sp-1); }
.pq-check { display: flex; align-items: center; gap: 6px; font-size: var(--fs-3); color: var(--color-text-main); }
.pq-check input[type="checkbox"] { accent-color: var(--color-primary); }
.pq-detail { display: grid; gap: var(--sp-4); margin-top: var(--sp-4); }
.pq-section { display: grid; gap: var(--sp-3); }
.pq-section-head { display: flex; align-items: baseline; gap: 8px; flex-wrap: wrap; margin-top: var(--sp-2); }
.pq-section-head h2 { margin: 0; font-size: var(--fs-5); }
.pq-section-head .ui-muted { font-size: var(--fs-2); }
.pq-source { margin-left: auto; }
.pq-provider { display: flex; gap: 10px; align-items: center; min-width: 0; }
.pq-provider-mark { width: 34px; height: 34px; flex: none; display: grid; place-items: center; border-radius: 9px; background: var(--ci-color-accent-surface-subtle); color: var(--color-primary); font-weight: 750; text-transform: uppercase; }
.pq-acct-left { font-size: var(--fs-6); font-weight: 700; font-variant-numeric: tabular-nums; line-height: 1.15; }
.pq-acct-left small { font-size: var(--fs-2); font-weight: 500; color: var(--color-text-muted); }
.pq-acct-left.critical { color: var(--ui-err); } .pq-acct-left.warning { color: var(--ui-warn); }
.pq-agg { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(260px,100%),1fr)); gap: var(--sp-3); }
.pq-agg-card { border: 1px solid var(--color-border); border-radius: 6px; padding: 10px 12px; display: grid; gap: 6px; }
.pq-agg-card .pq-bar { margin-left: 0; width: 100%; height: 8px; }
.pq-acct-tools { display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }
.pq-acct-tools .ui-search { flex: 1 1 220px; max-width: 340px; }

.pq-pool { display: grid; gap: 6px; }
.pq-pool .pq-bar { margin-left: 0; width: min(340px,100%); height: 8px; }
.pq-pool-wins { display: grid; grid-template-columns: repeat(auto-fill,minmax(150px,220px)); gap: 14px; }
.pq-pool-win .pq-bar { width: 100%; margin: 3px 0; }
.pq-pool-models { display: grid; gap: 4px; font-size: var(--fs-2); }
.pq-pool-model { display: flex; gap: 8px; flex-wrap: wrap; align-items: baseline; }
.pq-pool-model .num { margin-left: auto; font-variant-numeric: tabular-nums; }

.pq-prov { border: 1px solid var(--color-border); border-radius: 6px; background: var(--color-surface); padding: 12px; display: grid; gap: 10px; }
.pq-prov-head { display: flex; gap: 10px; align-items: center; flex-wrap: wrap; min-width: 0; }
.pq-prov-head .pq-acts { margin-left: auto; align-items: center; }
.pq-combined { display: grid; gap: 6px; }
.pq-comb { display: grid; grid-template-columns: minmax(130px,190px) minmax(80px,1fr) auto; gap: 10px; align-items: center; }
.pq-comb .pq-bar { width: 100%; margin-left: 0; height: 8px; }
.pq-comb-nums { text-align: right; font-variant-numeric: tabular-nums; font-size: var(--fs-2); }
.pq-acct-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(340px,100%),1fr)); gap: var(--sp-3); }
.pq-acct-row { border: 1px solid var(--color-border); border-radius: 6px; padding: 10px 12px; display: grid; gap: 6px; align-content: start; min-width: 0; }
.pq-acct-head { display: flex; gap: 6px; flex-wrap: wrap; align-items: center; min-width: 0; }
.pq-win-line { display: grid; grid-template-columns: minmax(96px,140px) minmax(56px,1fr) auto; gap: 8px; align-items: center; font-size: var(--fs-2); }
.pq-win-line .pq-bar { width: 100%; margin-left: 0; }
.pq-win-nums { text-align: right; font-variant-numeric: tabular-nums; }
.pq-density-compact .pq-prov { padding: 8px; gap: 6px; }
.pq-density-compact .pq-acct-row { padding: 6px 8px; gap: 3px; }
.pq-density-compact .pq-win-line { font-size: 11px; }
.pq-kpi.unknown dd { color: var(--color-text-muted); }
.pq-kpi small { display:block; font-size:11px; color:var(--color-text-muted); margin-top:2px; font-weight:500; }
.pq-tiles { display:grid; grid-template-columns:repeat(auto-fill,minmax(min(360px,100%),1fr)); gap:var(--sp-3); align-items:start; }
.pq-tile { border:1px solid var(--color-border); border-radius:10px; background:var(--color-surface); padding:14px; display:grid; gap:10px; min-width:0; }
.pq-tile.open { grid-column:1/-1; }
.pq-tile.critical { border-color:color-mix(in srgb,var(--ui-err) 55%,var(--color-border)); }
.pq-tile.warning { border-color:color-mix(in srgb,var(--ui-warn) 50%,var(--color-border)); }
.pq-tile-head { display:flex; gap:10px; align-items:center; min-width:0; }
.pq-tile-head .pq-acts { margin-left:auto; }
.pq-big { display:flex; align-items:baseline; gap:8px; }
.pq-big b { font-size:34px; line-height:1; font-variant-numeric:tabular-nums; }
.pq-big.critical b { color:var(--ui-err); } .pq-big.warning b { color:var(--ui-warn); } .pq-big.healthy b { color:var(--ui-ok); }
.pq-big span { color:var(--color-text-muted); font-size:var(--fs-2); }
.pq-tile .pq-comb { grid-template-columns:minmax(92px,130px) minmax(60px,1fr); }
.pq-tile .pq-comb-nums { grid-column:1/-1; text-align:left; color:var(--color-text-muted); }
.pq-unknown { border:1px dashed var(--color-border); border-radius:10px; padding:12px 14px; display:grid; gap:10px; }
.pq-unknown-head { display:flex; gap:10px; align-items:center; flex-wrap:wrap; }
.pq-unknown-head .ui-btn { margin-left:auto; }
.pq-unknown-grid { display:grid; grid-template-columns:repeat(auto-fill,minmax(min(210px,100%),1fr)); gap:8px; }
.pq-unknown-tile { border:1px solid var(--color-border); border-radius:8px; padding:9px 10px; display:grid; gap:5px; min-width:0; background:var(--color-surface); }
.pq-unknown-tile.open { grid-column:1/-1; }
.pq-unknown-tile .pq-acts { justify-content:flex-start; flex-wrap:wrap; }
.pq-unknown-tile.critical { border-color:color-mix(in srgb,var(--ui-err) 55%,var(--color-border)); }
.pq-unknown-tile.warning { border-color:color-mix(in srgb,var(--ui-warn) 50%,var(--color-border)); }
.pq-tile, .pq-unknown-tile, .pq-acct-row, .pq-agg-card, .pq-pool { overflow-wrap:anywhere; }
.pq-big { flex-wrap:wrap; }
.pq-tile-head .pq-acts { flex-wrap:wrap; justify-content:flex-end; }
.pq-table-wrap { overflow-x:auto; max-width:100%; }
.pq-table-wrap .ui-tbl { min-width:560px; }
.pq-pool-wins { grid-template-columns:repeat(auto-fill,minmax(min(150px,100%),220px)); }
@media (max-width: 700px) {
  .pq-comb, .pq-win-line { grid-template-columns: 1fr; gap: 3px; }
  .pq-comb-nums, .pq-win-nums { text-align: left; }
}
@media (max-width: 860px) {
  #pq-toolbar { flex-wrap: wrap; }
  .pq-search { flex: 1 1 100%; max-width: none; }
  .pq-hide-sm { display: none !important; }
  .pq-col-acts { width: auto; }
  .pq-name { max-width: 44vw; }
}
`;

  function injectCss() {
    if (typeof window.uiStyle === 'function') { window.uiStyle('quota', CSS); return; }
    if (document.getElementById('pq-style')) return;
    const el = document.createElement('style');
    el.id = 'pq-style';
    el.textContent = CSS;
    document.head.appendChild(el);
  }

  // ── state ────────────────────────────────────────────────────────────────
  const state = {
    loading: true,
    error: null,
    accounts: [],
    totals: { total: 0, critical: 0, warning: 0, healthy: 0 },
    q: '',
    severity: '',
    detail: null,
    detailError: null,
    detailBusy: '',
    acctSort: 'critical',
    density: 'comfortable',
    listShown: 50,
    openGroups: {},
    groupShown: {},
    openWindows: {},
    unknownOpen: false,
    openCombined: {},
    selection: null,
    learned: null,
    pools: null,
  };

  const SEVERITIES = [['', 'All'], ['critical', 'Critical'], ['warning', 'Warning'], ['healthy', 'Healthy'], ['unknown', 'Unknown']];
  const TIERS = [['free', 'Free'], ['paid', 'Paid'], ['unknown', 'Unknown']]; // edit-form only
  const SEV_CLS = { critical: 'err', warning: 'warn', healthy: 'ok', unknown: '' };
  const icon = (name) => `<span class="material-symbols-outlined" aria-hidden="true">${name}</span>`;

  function relTime(ms) {
    const n = Number(ms) || 0;
    if (!n) return 'never';
    const d = Math.max(0, Date.now() - n);
    if (d < 60e3) return Math.round(d / 1000) + 's ago';
    if (d < 3600e3) return Math.round(d / 60e3) + 'm ago';
    if (d < 86400e3) return Math.round(d / 3600e3) + 'h ago';
    return Math.round(d / 86400e3) + 'd ago';
  }

  const SEV_ORDER = { critical: 0, warning: 1, unknown: 2, healthy: 3 };

  // ── cells ────────────────────────────────────────────────────────────────
  function sevChip(s) {
    const cls = SEV_CLS[s] || '';
    return `<span class="ui-chip ${cls}"><span class="ui-dot ${cls}"></span>${esc(s || 'unknown')}</span>`;
  }

  function quotaCounts() {
    const counts = { total: 0, critical: 0, warning: 0, healthy: 0, unknown: 0, reporting: 0, synthetic: 0 };
    for (const g of buildProvidersCached()) {
      for (const r of g.rows) {
        if (r.synthetic) { counts.synthetic++; continue; }
        counts.total++;
        counts[r.health] = (counts[r.health] || 0) + 1;
        if (r.windows.length) counts.reporting++;
      }
    }
    return counts;
  }

  function kpiHtml() {
    // Same merged rows the tiles and severity filter use, so the counts
    // cannot disagree with what is shown below. The provider-quotas summary
    // only measures request hits against the cutoff, not quota left.
    const t = quotaCounts();
    const cell = (label, val, cls, sub) => `<dl class="pq-kpi ${cls || ''}"><dt>${esc(label)}</dt><dd class="num">${Number(val) || 0}${sub ? `<small>${esc(sub)}</small>` : ''}</dd></dl>`;
    return `<div class="pq-kpis">
      ${cell('Accounts', t.total, '', t.reporting + ' with a quota window · ' + (t.total - t.reporting) + ' without' + (t.synthetic ? ' · ' + t.synthetic + ' synthetic row' + (t.synthetic===1?'':'s') + ' not counted' : ''))}
      ${cell('Critical', t.critical, 'critical', '≤10% left or near cutoff')}
      ${cell('Warning', t.warning, 'warning', '≤25% left or near cutoff')}
      ${cell('Healthy', t.healthy, 'healthy')}
      ${cell('Unknown', t.unknown, 'unknown')}
    </div>`;
  }

  function skeleton() {
    return `<div class="ui-card"><div class="ui-card-body">
      ${[1, 2, 3, 4, 5].map(() => '<div class="ui-skel" style="height:34px;margin-bottom:8px"></div>').join('')}
    </div></div>`;
  }

  function errorState() {
    return `<div class="ui-card"><div class="ui-card-body">
      <div class="ui-error" role="alert">${esc(state.error || 'Could not read provider quotas')}</div>
      <div class="pq-empty-actions"><button class="ui-btn" data-act="retry">${icon('refresh')}Retry</button></div>
    </div></div>`;
  }

  function emptyState() {
    const filtered = state.accounts.length > 0;
    return `<div class="ui-card"><div class="ui-card-body">
      <div class="ui-empty">
        <span class="material-symbols-outlined" aria-hidden="true">${filtered ? 'filter_alt_off' : 'tune'}</span>
        <p>${filtered ? 'No account matches these filters.' : 'No connected providers yet.'}</p>
      </div>
      ${filtered ? '<div class="pq-empty-actions"><button class="ui-btn" data-act="clear-filters">Clear filters</button></div>' : ''}
    </div></div>`;
  }

  function subLine() {
    if (state.loading) return 'Reading quota state…';
    if (state.error) return state.detail ? 'Quota partially unavailable — provider quotas failed to load' : 'Quota unavailable';
    const t = quotaCounts();
    const parts = [t.total + (t.total === 1 ? ' account' : ' accounts')];
    if (t.critical) parts.push(t.critical + ' critical');
    if (t.warning) parts.push(t.warning + ' warning');
    return parts.join(' · ');
  }

  function resetText(ms) {
    const n = Number(ms) || 0;
    if (!n) return '';
    const d = n - Date.now();
    if (d <= 0) return 'reset due';
    const days = Math.floor(d / 86400e3), h = Math.floor((d % 86400e3) / 3600e3), m = Math.floor((d % 3600e3) / 60e3);
    return 'resets in ' + (days ? days + 'd ' + h + 'h' : (h ? h + 'h ' : '') + m + 'm');
  }


  // Operator shared pools (#71): GET /v1/quota/pools — named connection
  // groups sharing one budget set, charged atomically with each account's
  // own limits. `used` is per limit window in display units; `unit` says
  // what the t* budgets measure (tokens/requests/neurons/usd).
  const POOL_WINDOWS = [['rps','req/sec'],['tps','tok/sec'],['rpm','req/min'],['tpm','tok/min'],
    ['rph','req/hour'],['tph','tok/hour'],['rpd','req/day'],['tpd','tok/day'],
    ['rpw','req/week'],['tpw','tok/week'],['rp_month','req/month','rpMonth'],['tp_month','tok/month','tpMonth']];
  function poolsHtml() {
    const pools = state.pools;
    if (!pools) return '';
    const fmt = (n) => (Math.round((Number(n) || 0) * 100) / 100).toLocaleString('en-US');
    const cards = pools.filter((pool) => pool && typeof pool === 'object').map((pool) => {
      const members = (Array.isArray(pool.members) ? pool.members : []).filter((m) => m != null);
      const limits = pool.limits || {};
      const used = pool.used || {};
      const unit = pool.unit || limits.unit || 'tokens';
      const wins = POOL_WINDOWS.filter(([k, , lk]) => limits[lk || k] != null).map(([k, label, lk]) => {
        const lim = Number(limits[lk || k]) || 0;
        const uRaw = used[k] == null ? null : Number(used[k]);
        const u = uRaw != null && Number.isFinite(uRaw) ? uRaw : null;
        const pctLeft = lim > 0 && u != null ? Math.min(100, Math.max(0, Math.round((1 - u / lim) * 100))) : null;
        const winUnit = k.startsWith('t') ? unit : 'requests';
        const tone = pctLeft != null && pctLeft <= 10 ? 'critical' : pctLeft != null && pctLeft <= 25 ? 'warning' : '';
        return `<div class="pq-pool-win"><div class="ui-small ui-muted">${esc(label)}</div>
          <div class="pq-acct-left ${tone}">${pctLeft == null ? '—' : pctLeft + '%'}<small> left</small></div>
          <span class="pq-bar ${tone}" aria-hidden="true"><span style="width:${pctLeft == null ? 0 : pctLeft}%"></span></span>
          <div class="ui-small ui-muted num">${u == null ? 'usage unknown · budget ' + fmt(lim) + ' ' + esc(winUnit) : fmt(Math.max(0, lim - u)) + ' / ' + fmt(lim) + ' ' + esc(winUnit) + ' left · ' + fmt(u) + ' used'}</div></div>`;
      }).join('');
      return `<div class="pq-agg-card pq-pool">
        <div style="display:flex;gap:8px;align-items:baseline;flex-wrap:wrap">
          <b>${esc(pool.name || pool.id)}</b>
          <span class="ui-muted ui-small mono">${esc(pool.id)}</span>
          ${pool.enabled === false ? '<span class="ui-chip warn">disabled</span>' : '<span class="ui-chip ok">enabled</span>'}
          <span class="ui-muted ui-small">${members.length} member${members.length === 1 ? '' : 's'} · unit ${esc(unit)}${pool.units_per_1k_tokens ? ' · ' + esc(pool.units_per_1k_tokens) + ' per 1k tokens' : ''}</span>
          <span style="margin-left:auto;display:flex;gap:4px">
            <button class="ui-btn ghost sm" data-act="pool-toggle" data-pool="${esc(pool.id)}">${pool.enabled === false ? 'Enable' : 'Disable'}</button>
            <button class="ui-btn ghost sm" data-act="pool-reset" data-pool="${esc(pool.id)}">Reset usage</button>
            <button class="ui-btn ghost sm" data-act="pool-delete" data-pool="${esc(pool.id)}">Delete</button>
          </span>
        </div>
        ${wins ? `<div class="pq-pool-wins">${wins}</div>` : '<div class="ui-muted ui-small">No budgets set.</div>'}
        ${members.length ? `<div class="ui-muted ui-small">Members: ${members.slice(0, 12).map((m) => esc(typeof m === 'object' ? ((m.provider ? m.provider + '/' : '') + (m.connection_id || '')) : m)).join(', ')}${members.length > 12 ? ' +' + (members.length - 12) + ' more' : ''}</div>` : ''}
      </div>`;
    }).join('');
    return `<div class="ui-card"><div class="ui-card-body">
      <div class="ui-small ui-muted" style="margin-bottom:var(--sp-3)">A shared pool is one budget that several accounts drain together. Example: five accounts share 10,000 tokens a day — if one account uses it all, the other four stop too, even though each looks fine on its own. An account that hits its own limit is skipped by itself; the pool only stops everyone when the combined total runs out.</div>
      ${cards ? `<div class="pq-agg">${cards}</div>`
        : '<div class="ui-muted">No pools yet.</div>'}
      <details style="margin-top:12px"><summary class="ui-small">Create a pool</summary>
        <div class="pq-acct-tools" style="margin-top:8px">
          <label class="ui-small">Id <input class="ui-input" id="pq-pool-id" placeholder="shared-daily" autocomplete="off"></label>
          <label class="ui-small">Name <input class="ui-input" id="pq-pool-name" placeholder="Shared daily budget" autocomplete="off"></label>
          <label class="ui-small">Unit <select class="ui-select" id="pq-pool-unit">
            <option value="tokens">tokens</option><option value="requests">requests</option>
            <option value="neurons">neurons</option><option value="usd">usd</option></select></label>
          <label class="ui-small">Units per 1k tokens <input class="ui-input" id="pq-pool-rate" type="number" min="0" step="any" placeholder="neurons/usd only"></label>
          <label class="ui-small">Daily budget (in the unit above) <input class="ui-input" id="pq-pool-tpd" type="number" min="0" placeholder="10000"></label>
          <label class="ui-small">Daily requests <input class="ui-input" id="pq-pool-rpd" type="number" min="0" placeholder="optional"></label>
          <label class="ui-small" style="flex:1 1 260px">Member connection ids (comma separated) <input class="ui-input" id="pq-pool-members" placeholder="conn-a1, conn-a2" autocomplete="off"></label>
          <button class="ui-btn primary" data-act="pool-create">Create pool</button>
        </div>
        <div class="ui-muted ui-small">Units other than tokens or requests need a rate per 1,000 tokens.</div>
      </details>
      </div></div>`;
  }

  const fmtInt = (n) => (Number(n) || 0).toLocaleString('en-US');
  const fmtTok = (n) => {
    const v = Math.max(0, Number(n) || 0);
    if (v >= 1e6) return (v / 1e6).toFixed(1).replace(/\.0$/, '') + 'M';
    if (v >= 1e3) return (v / 1e3).toFixed(1).replace(/\.0$/, '') + 'k';
    return String(v);
  };

  // Smart account selection (GET /v1/quota/selection): cache-affinity pins,
  // hit rate, estimated cache savings. Settings live in Settings (selection
  // group via PATCH /v1/settings); this panel is read-only state.
  function selectionHtml() {
    const s = state.selection;
    if (!s) return '';
    const pct = s.affinityHitRate == null ? null : Math.round(Number(s.affinityHitRate) * 1000) / 10;
    const reasons = s.reasonCounts && typeof s.reasonCounts === 'object'
      ? Object.entries(s.reasonCounts).filter(([, v]) => Number(v) > 0)
        .sort((a, b) => Number(b[1]) - Number(a[1])) : [];
    const cell = (label, val) => `<dl class="pq-kpi"><dt>${esc(label)}</dt><dd class="num">${esc(val)}</dd></dl>`;
    return `<div class="ui-card"><div class="ui-card-head"><h2>Account selection</h2>
      <span class="ui-muted ui-small">mode ${esc(s.mode || 'smart')}</span></div>
      <div class="ui-card-body">
      <div class="pq-kpis">
        ${cell('Selections', fmtInt(s.selections))}
        ${cell('Affinity hit rate', pct == null ? '—' : pct + '%')}
        ${cell('Pinned conversations', fmtInt(s.pins))}
        ${cell('Est. cache saved', fmtTok(s.estCacheSavedTokens) + ' tok')}
        ${cell('Tokens re-read cold', fmtTok(s.coldIngestTokens) + ' tok')}
      </div>
      <div class="ui-small ui-muted">Affinity hits ${fmtInt(s.affinityHits)} · group hits ${fmtInt(s.affinityGroupHits)} ·
        pins broken for headroom ${fmtInt(s.affinityBroken)} · new conversations ${fmtInt(s.newConversations)} ·
        spreads ${fmtInt(s.spreads)} · pin TTL ${fmtInt(s.affinityTtlSeconds)}s ·
        pin breaks below ${Math.round((Number(s.breakHeadroomThreshold) || 0) * 100)}% left · challenger margin ${esc(s.hysteresis == null || !Number.isFinite(Number(s.hysteresis)) ? '—' : s.hysteresis)}
        ${reasons.length ? ' · reasons: ' + reasons.map(([k, v]) => esc(k) + ' ' + fmtInt(v)).join(', ') : ''}</div>
      </div></div>`;
  }

  // Learned rate limits (GET /v1/quota/learned): smart-429 intervals
  // [lower, upper] per provider+model dimension with confidence, plus
  // active per-key cooldowns. Estimates, labelled as such; user limits
  // are never raised by these.
  function learnedHtml() {
    const l = state.learned;
    if (!l) return '';
    const models = (Array.isArray(l.models) ? l.models : []).filter((m) => m && typeof m === 'object');
    const cooldowns = (Array.isArray(l.cooldowns) ? l.cooldowns : []).filter((c) => c && typeof c === 'object');
    if (!models.length && !cooldowns.length) {
      return `<div class="ui-card"><div class="ui-card-head"><h2>Learned rate limits</h2></div>
        <div class="ui-card-body ui-muted">Nothing learned yet.</div></div>`;
    }
    const dimLabel = { rpm: 'req/min', rpd: 'req/day', tpm: 'tok/min', tpd: 'tok/day', rph: 'req/hour', tph: 'tok/hour' };
    const rows = [];
    for (const m of models) {
      const dims = m.dimensions && typeof m.dimensions === 'object' ? Object.entries(m.dimensions).filter(([, iv]) => iv && typeof iv === 'object') : [];
      if (!dims.length) {
        rows.push(`<tr><td>${esc(m.provider)}</td><td class="mono">${esc(m.model)}</td>
          <td>—</td><td class="num">—</td><td class="num">—</td>
          <td class="num">${fmtInt(m.successes)} ok · ${fmtInt(m.rateLimited)} × 429</td></tr>`);
      }
      for (const [dim, iv] of dims) {
        const range = iv.upper == null ? '≥ ' + fmtInt(iv.lower)
          : fmtInt(iv.lower) + '–' + fmtInt(iv.upper);
        rows.push(`<tr><td>${esc(m.provider)}</td><td class="mono">${esc(m.model)}</td>
          <td>${esc(dimLabel[dim] || dim)}</td><td class="num"><b>${esc(range)}</b></td>
          <td class="num">${iv.confidence == null ? '—' : Math.round(Number(iv.confidence) * 100) + '%'}</td>
          <td class="num">${fmtInt(iv.samples)} samples · ${fmtInt(iv.attributed429s)} attributed · ${fmtInt(iv.heuristic429s)} inferred${Number(iv.contradictions) ? ' · ' + fmtInt(iv.contradictions) + ' contradictions' : ''}</td></tr>`);
      }
    }
    const shown = rows.slice(0, 50);
    return `<div class="ui-card"><div class="ui-card-head"><h2>Learned rate limits</h2></div>
      <div class="ui-card-body">
      ${rows.length ? `<div class="pq-table-wrap" tabindex="0" role="region" aria-label="Learned rate limits table"><table class="ui-tbl"><thead><tr><th>Provider</th><th>Model</th><th>Limit</th>
        <th class="num">Estimated range</th><th class="num">Confidence</th><th class="num">Evidence</th></tr></thead>
        <tbody>${shown.join('')}</tbody>
        </table></div>
        ${rows.length > shown.length ? `<div class="ui-small ui-muted">Showing ${shown.length} of ${rows.length} learned intervals.</div>` : ''}` : ''}
      ${cooldowns.length ? `<h3>Cooling down now (${cooldowns.length})</h3>
        <div class="pq-table-wrap" tabindex="0" role="region" aria-label="Cooling down table"><table class="ui-tbl"><thead><tr><th>Provider</th><th>Model</th><th>Account</th>
        <th class="num">Remaining</th><th>Reason</th></tr></thead><tbody>
        ${cooldowns.slice(0, 50).map((c) => `<tr><td>${esc(c.provider)}</td><td class="mono">${esc(c.model)}</td>
          <td class="mono">${esc(c.account)}</td>
          <td class="num">${c.probeClaimed ? 'probing' : Math.ceil((Number(c.cooldownRemainingMs) || 0) / 1000) + 's'}</td>
          <td>${esc(c.reason || '—')}${Number(c.level) ? ' · level ' + fmtInt(c.level) : ''}</td></tr>`).join('')}
        </tbody></table></div>
        ${cooldowns.length > 50 ? `<div class="ui-small ui-muted">Showing 50 of ${cooldowns.length} cooling-down accounts.</div>` : ''}` : ''}
      </div></div>`;
  }

  // ── unified per-provider view ────────────────────────────────────────────
  // Three sources merge into one row per account, one section per provider:
  // provider-quotas (health/cutoff/balance override), account-quotas
  // (upstream windows, often percent-only), quota/usage (local windows with
  // real numbers). Matched by provider-scoped connection id, then
  // name+provider only when that cannot merge distinct connections.
  const KIND_ORDER = { 'per second': 0, 'per minute': 1, rolling: 2, 'per hour': 3,
    daily: 4, weekly: 5, monthly: 6 };
  const fmtNum = (n) => {
    const v = Number(n) || 0;
    return v.toLocaleString('en-US',
      { maximumFractionDigits: v !== 0 && Math.abs(v) < 1 ? 4 : 2 });
  };
  const toneOf = (pct) => pct != null && pct <= 10 ? 'critical'
    : pct != null && pct <= 25 ? 'warning' : '';

  const finiteOrNull = (v) => {
    if (v == null || v === '' || typeof v === 'boolean') return null;
    const n = Number(v);
    return Number.isFinite(n) ? n : null;
  };

  function normWindow(w, source) {
    let limit = finiteOrNull(w.limit);
    if (limit != null && limit <= 0) limit = null; // 0 is spelled "no limit"
    const usedRaw = finiteOrNull(w.used);
    const used = usedRaw == null ? null : Math.max(0, usedRaw);
    let remaining = finiteOrNull(w.remaining);
    if (remaining == null && limit != null && used != null) {
      remaining = Math.max(0, limit - used);
    }
    if (remaining != null) remaining = Math.max(0, remaining);
    let pct = finiteOrNull(w.remainingPercent);
    if (pct == null && limit && remaining != null) pct = remaining / limit * 100;
    if (pct != null) pct = Math.min(100, Math.max(0, pct));
    return { name: w.name || '', kind: w.kind || 'window', unit: w.unit || '',
      used, limit, remaining, pct, resetsAtMs: finiteOrNull(w.resetsAtMs || w.resetAtMs),
      status: w.status || '', source: w.source || source, sharedKey: w.sharedKey || null };
  }

  function windowSource(a) {
    // Plain labels, never raw fetcher/probe ids: an upstream reading
    // is an upstream reading whichever fetcher produced it.
    if (a.upstreamReading) return 'upstream reading';
    const raw = String(a.source || a.groupSource || 'upstream');
    if (raw === 'upstream') return 'upstream';
    if (raw === 'local') return 'local';
    if (raw === 'error' || raw === 'unknown') return raw === 'error' ? 'upstream (read failed)' : 'upstream (no reading)';
    return raw;
  }
  const isUpstreamSource = (src) => /^upstream/.test(String(src || ''));

  function addWindows(row, wins, source) {
    const keyOf = (w) => [w.name || '', w.kind, w.unit].join('\u0000');
    for (const raw of (Array.isArray(wins) ? wins : [])) {
      if (!raw || typeof raw !== 'object') continue;
      const w = normWindow(raw, source);
      const key = keyOf(w);
      const at = row.windows.findIndex((x) => keyOf(x) === key);
      if (at < 0) { row.windows.push(w); continue; }
      const old = row.windows[at];
      // Same name+kind+unit from two sources is one budget reported
      // twice; the upstream reading wins. Distinct names (rpm vs tpm,
      // local tpd cap vs unnamed upstream allocation) never reach
      // here — their keys differ, so both stay visible.
      if ((isUpstreamSource(w.source) && !isUpstreamSource(old.source))
        || (old.limit == null && w.limit != null)
        || (old.limit == null && w.pct != null && (old.pct == null || w.pct < old.pct))) {
        w.sharedKey = w.sharedKey || old.sharedKey;
        row.windows[at] = w;
      } else if (w.sharedKey && !old.sharedKey) old.sharedKey = w.sharedKey;
    }
    row.windows.sort((a, b) => (KIND_ORDER[a.kind] ?? 7) - (KIND_ORDER[b.kind] ?? 7)
      || (a.name || '').localeCompare(b.name || '')
      || a.unit.localeCompare(b.unit) || a.source.localeCompare(b.source));
  }

  function rowHealth(row) {
    const pcts = row.windows.map((w) => w.pct).filter((v) => v != null);
    row.worst = pcts.length ? Math.min(...pcts) : null;
    let sev = row.severity && row.severity !== 'unknown' ? row.severity : null;
    // A cutoff-only "healthy" with no cutoff set and no window is no basis.
    if (sev === 'healthy' && !row.windows.length && !(Number(row.cutoff) > 0)) sev = null;
    const fromPct = row.worst == null ? null
      : row.worst <= 10 ? 'critical' : row.worst <= 25 ? 'warning' : 'healthy';
    if (fromPct && (!sev || SEV_ORDER[fromPct] < SEV_ORDER[sev])) sev = fromPct;
    if (row.verdict && row.verdict.indexOf('exhausted') === 0) sev = 'critical';
    row.health = sev || 'unknown';
    return row.health;
  }

  function buildProviders() {
    const groups = new Map();
    const byConn = new Map();
    const byName = new Map();
    const groupOf = (provider) => {
      if (!groups.has(provider)) {
        groups.set(provider, { provider, rows: [], hits: 0, cutoff: 0,
          cutoffAccounts: 0, cutoffPerAccount: 0, editable: false });
      }
      return groups.get(provider);
    };
    const register = (row, connId, name, provider) => {
      const scope = provider || row.provider;
      if (connId) byConn.set(scope + '\u0000' + String(connId), row);
      if (name) {
        const key = scope + '\u0000' + String(name).toLowerCase();
        if (!byName.has(key)) byName.set(key, row);
      }
    };
    const rowFor = (provider, connId, name) => {
      let row = connId ? byConn.get(provider + '\u0000' + String(connId)) || null : null;
      if (!row && name) {
        const named = byName.get(provider + '\u0000' + String(name).toLowerCase());
        if (named && (!connId || !named.connectionId)) row = named;
      }
      if (!row) {
        row = { provider, name: name || provider, connectionId: connId || null,
          aliases: [], otherProviders: [], sources: [], windows: [] };
        groupOf(provider).rows.push(row);
      }
      if (!row.connectionId && connId) row.connectionId = connId;
      register(row, connId, name);
      return row;
    };

    for (const a of (Array.isArray(state.accounts) ? state.accounts : [])) {
      if (!a || typeof a !== 'object') continue;
      const provider = a.provider || 'unknown';
      const row = rowFor(provider, a.connectionId || a.connection_id, a.name || a.account);
      Object.assign(row, { severity: a.severity, concurrent: a.concurrent,
        cooldownMs: a.cooldownMs, format: a.format, authKind: a.authKind,
        hasKey: a.hasKey, enabled: a.enabled, note: a.note,
        overrideBalance: a.balance, currency: a.currency || row.currency, cutoff: Number(a.cutoff) || 0 });
      const g = groupOf(provider);
      g.editable = true;
      // Per-account cutoff: the provider total is the sum over eligible
      // accounts (cutoff each), never one account's cap against combined
      // hits. Disabled/keyless accounts cannot spend, so they add no
      // capacity and their stale hits do not count either.
      const cap = Number(a.cutoff) || 0;
      if (cap > 0 && a.enabled !== false && a.hasKey !== false) {
        g.hits += Number(a.windowHits) || 0;
        g.cutoff += cap;
        g.cutoffAccounts++;
        g.cutoffPerAccount = Math.max(g.cutoffPerAccount, cap);
      }
    }

    const d = state.detail || {};
    const upstream = [];
    ((d.accountQuotas && Array.isArray(d.accountQuotas.groups)) ? d.accountQuotas.groups : [])
      .forEach((g) => ((g && Array.isArray(g.accounts)) ? g.accounts : [])
        .forEach((a) => { if (a && typeof a === 'object') upstream.push(
          Object.assign({}, a, { probe: g.probe, groupSource: g.source })); }));
    // Upstream readings (Cloudflare neurons today) live on their own
    // endpoint — without this merge Cloudflare never surfaces here and
    // its accounts land in "No quota reported" despite real readings.
    // Accounts sharing one credential share one reading. The reading
    // names only one connection; account-quotas groups name every
    // connection on a credential, so expand through that match when
    // it exists. (When it does not, the backend must list the sharing
    // connections on the reading — ledgered for eris.)
    const connsByCredential = new Map();
    upstream.forEach((a) => { if (a.credential && Array.isArray(a.accounts)) {
      connsByCredential.set(a.credential, a.accounts); } });
    ((d.upstreamQuota && Array.isArray(d.upstreamQuota.readings)) ? d.upstreamQuota.readings : [])
      .forEach((r) => { if (!r || typeof r !== 'object') return;
        const trusted = !!Number(r.anchorFetchedAtMs)
          && (r.estimatedRemainingToday == null || !!r.estimatedFresh);
        const shared = (r.credential && connsByCredential.get(r.credential)) || null;
        upstream.push({ accounts: shared && shared.length
            ? shared.slice()
            : [{ account: r.connectionName || r.connectionId,
                connectionId: r.connectionId, provider: r.provider }],
          providers: [r.provider].filter(Boolean), probe: r.fetcher || 'upstream',
          upstreamReading: true, credential: r.credential || null,
          source: 'upstream', fetchedAtMs: r.fetchedAtMs,
          error: trusted ? null : (r.error || 'no trusted reading (anchor over 6h old)'),
          windows: trusted ? [{ kind: 'daily', unit: r.unit || 'units',
            used: r.estimatedUsedToday, limit: r.allocationPerDay,
            remaining: r.estimatedRemainingToday,
            remainingPercent: r.estimatedHeadroom != null ? Number(r.estimatedHeadroom) * 100 : null,
            resetsAtMs: r.resetsAtMs }] : [] }); });
    const sub0 = (d.opencodeUsage && d.opencodeUsage.usage) || null;
    if (sub0) {
      const wins = ['rolling', 'weekly', 'monthly'].filter((k) => sub0[k]).map((k) => {
        const w = sub0[k];
        const used = w.used_percent != null ? w.used_percent : w.usedPercent;
        return { kind: k, remainingPercent: used == null ? null : 100 - Number(used),
          resetsAtMs: w.resets_at_ms || w.resetsAtMs, status: w.status };
      });
      const gated0 = Number(d.opencodeUsage && d.opencodeUsage.gatedForMs) || 0;
      upstream.push({ synthetic: true, accounts: [{ account: 'subscription' }], providers: ['opencode'],
        probe: 'opencode',
        source: gated0 > 0 ? 'gated ' + Math.ceil(gated0 / 60000) + ' min' : 'upstream',
        fetchedAtMs: sub0.fetchedAtMs || sub0.fetchedAt, windows: wins, error: sub0.error });
    }
    const free0 = d.opencodeFree || null;
    if (free0) {
      ((free0.budget && Array.isArray(free0.budget.credentials)) ? free0.budget.credentials : []).forEach((c) => {
        if (!c || typeof c !== 'object') return;
        const limit = Number(c.effectiveLimit != null ? c.effectiveLimit : c.limit) || 0;
        const used = Number(c.used) || 0;
        upstream.push({ synthetic: true, accounts: [{ account: c.label || c.id || 'free lane' }],
          providers: ['opencode'], probe: 'opencode',
          source: 'free lane' + (c.exhausted ? ' · exhausted' : '')
            + (c.cooldownMs ? ' · cooldown ' + Math.ceil(c.cooldownMs / 1000) + 's' : ''),
          windows: [{ kind: 'daily', unit: 'requests', used, limit: limit || null,
            remaining: limit ? Math.max(0, limit - used) : null,
            remainingPercent: limit ? Math.max(0, Math.round((1 - used / limit) * 100)) : null,
            resetsAtMs: c.resetsAtMs || c.resetAtMs }] });
      });
      const roster0 = (Array.isArray(free0.roster) ? free0.roster : []).filter((r) => r && typeof r === 'object');
      const denied0 = roster0.filter((r) => !r.allowed);
      const exits0 = (free0.egress && Array.isArray(free0.egress.exits)) ? free0.egress.exits : [];
      if (roster0.length || exits0.length) {
        upstream.push({ synthetic: true, accounts: [{ account: 'free-lane directory' }], providers: ['opencode'],
          source: roster0.filter((r) => r.allowed).length + ' models allowed · '
            + denied0.length + ' denied · ' + exits0.length + ' egress exits'
            + (free0.totals ? ' · ' + (Number(free0.totals.successes) || 0) + ' ok / '
              + (Number(free0.totals.failures) || 0) + ' failed' : ''),
          windows: [], error: denied0.length ? 'Denied: ' + denied0.slice(0, 6)
            .map((r) => (r.id || r.model || '') + (r.reason ? ' (' + r.reason + ')' : ''))
            .join(', ') : null });
      }
    }
    for (const a of upstream) {
      const providers = Array.isArray(a.providers) ? a.providers.filter(Boolean) : [];
      const provider = providers[0] || 'other';
      const accts = (Array.isArray(a.accounts) ? a.accounts : [])
        .filter((x) => x && typeof x === 'object');
      const findRow = (x) => {
        if (!x.connectionId) return null;
        const scopes = [x.provider, ...providers].filter(Boolean);
        for (const scope of scopes) {
          const row = byConn.get(scope + '\u0000' + String(x.connectionId));
          if (row) return row;
        }
        return null;
      };
      // Several accounts on one credential (same provider) share this
      // reading: every account row shows it, marked shared so the
      // combined total counts it once. Accounts spanning providers
      // keep the old single-row merge (one subscription, listed once).
      const sameProvider = accts.length > 1 && accts.every((x) => x.connectionId
        && (!x.provider || x.provider === provider));
      let rows;
      if (sameProvider) {
        rows = [...new Set(accts.map((x) => findRow(x)
          || rowFor(provider, x.connectionId, x.account)))];
      } else {
        let row = null;
        for (const x of accts) { row = findRow(x); if (row) break; }
        if (!row) {
          const label = accts.map((x) => x.account).filter(Boolean).join(', ')
            || providers.join(', ') || 'account';
          row = rowFor(provider, accts[0] && accts[0].connectionId,
            (accts[0] && accts[0].account) || label);
          if (!row.name || row.name === provider) row.name = label;
        }
        rows = [row];
      }
      const shared = rows.length > 1;
      const wins = (Array.isArray(a.windows) ? a.windows : []).map((w) => shared
        ? { ...w, sharedKey: [a.credential || rows.map((r) => r.connectionId).sort().join(','),
            w.name || '', w.kind || '', w.unit || '', windowSource(a)].join('\u0000') }
        : w);
      for (const row of rows) {
        for (const x of accts) {
          if (shared && x.connectionId && row.connectionId !== x.connectionId) continue;
          register(row, x.connectionId, x.account, x.provider || provider);
          if (!row.connectionId && x.connectionId) row.connectionId = x.connectionId;
          if (!shared && x.account && x.account !== row.name && !row.aliases.includes(x.account)) {
            row.aliases.push(x.account);
          }
        }
        for (const p of providers.slice(1)) {
          if (p !== row.provider && !row.otherProviders.includes(p)) row.otherProviders.push(p);
        }
        const srcLabel = windowSource(a);
        if (srcLabel === 'upstream reading') {
          row.sources = row.sources.filter((x) => x !== 'upstream');
        }
        if (srcLabel && !(srcLabel === 'upstream' && row.sources.includes('upstream reading'))
            && !row.sources.includes(srcLabel)) row.sources.push(srcLabel);
        if (a.fetchedAtMs) row.fetchedAtMs = Math.max(row.fetchedAtMs || 0, a.fetchedAtMs);
        if (a.error && !row.error) row.error = a.error;
        if (a.synthetic) row.synthetic = true;
        if (a.balance != null && !shared) row.balance = a.balance;
        else if (a.balance != null && shared && row === rows[0]) row.balance = a.balance;
        if (a.manualBalance != null) row.manualBalance = a.manualBalance;
        if (a.currency) row.currency = a.currency;
        addWindows(row, wins, windowSource(a));
      }
    }

    for (const a of ((d.usage && Array.isArray(d.usage.accounts)) ? d.usage.accounts : [])) {
      if (!a || typeof a !== 'object') continue;
      const row = rowFor(a.provider || 'unknown', a.connection_id, a.name);
      row.verdict = a.verdict;
      row.retryAfterMs = a.retry_after_ms;
      if (!row.sources.includes('local')) row.sources.push('local');
      addWindows(row, a.windows, 'local');
    }

    const list = [...groups.values()].filter((g) => g.rows.length);
    for (const g of list) {
      g.counts = { critical: 0, warning: 0, healthy: 0, unknown: 0 };
      g.flight = 0; g.cooling = 0; g.maxCooldown = 0; g.flightKnown = false;
      const combined = new Map();
      const combinedShared = new Set();
      for (const row of g.rows) {
        g.counts[rowHealth(row)]++;
        if (row.concurrent != null) { g.flightKnown = true; g.flight += Number(row.concurrent) || 0; }
        if (Number(row.cooldownMs) > 0) {
          g.cooling++;
          g.maxCooldown = Math.max(g.maxCooldown, Number(row.cooldownMs));
        }
        for (const w of row.windows) {
          const key = [w.name || '', w.kind, w.unit, w.source].join('\u0000');
          // Shared-credential window shown on several rows: count the
          // accounts, sum the numbers once.
          const sharedSeen = w.sharedKey && combinedShared.has(w.sharedKey);
          if (w.sharedKey) combinedShared.add(w.sharedKey);
          if (!combined.has(key)) {
            combined.set(key, { name: w.name || '', kind: w.kind, unit: w.unit,
              source: w.source, used: 0, limit: 0, remaining: 0, numeric: 0,
              pcts: [], accounts: 0, lowest: null, earliestReset: null });
          }
          const c = combined.get(key);
          c.accounts++;
          if (sharedSeen) { c.sharedAccounts = (c.sharedAccounts || 1) + 1; continue; }
          if (w.sharedKey) c.sharedAccounts = c.sharedAccounts || 1;
          if (w.pct != null) {
            c.lowest = c.lowest == null ? w.pct : Math.min(c.lowest, w.pct);
          }
          if (w.limit != null && w.used != null && w.remaining != null) {
            c.numeric++;
            c.used += w.used;
            c.limit += w.limit;
            c.remaining += w.remaining;
          } else if (w.limit != null) c.unknownNums = (c.unknownNums || 0) + 1;
          else if (w.pct != null) c.pcts.push(w.pct);
          const reset = Number(w.resetsAtMs) || 0;
          if (reset > Date.now() && (!c.earliestReset || reset < c.earliestReset)) {
            c.earliestReset = reset;
          }
        }
      }
      g.combined = [...combined.values()].sort((a, b) =>
        (KIND_ORDER[a.kind] ?? 7) - (KIND_ORDER[b.kind] ?? 7)
        || a.name.localeCompare(b.name)
        || a.unit.localeCompare(b.unit) || a.source.localeCompare(b.source));
      g.worst = Math.min(...g.rows.map((r) => r.worst).filter((v) => v != null), 101);
      g.sev = ['critical', 'warning', 'healthy', 'unknown'].find((k) => g.counts[k]) || 'unknown';
      g.rows.sort((a, b) => state.acctSort === 'name'
        ? a.name.localeCompare(b.name)
        : (SEV_ORDER[a.health] - SEV_ORDER[b.health])
          || ((a.worst ?? 101) - (b.worst ?? 101)) || a.name.localeCompare(b.name));
    }
    const TILE_ORDER = { critical: 0, warning: 1, healthy: 2, unknown: 3 };
    list.sort((a, b) => state.acctSort === 'name'
      ? a.provider.localeCompare(b.provider)
      : (TILE_ORDER[a.sev] - TILE_ORDER[b.sev]) || (a.worst - b.worst)
        || b.rows.length - a.rows.length || a.provider.localeCompare(b.provider));
    return list;
  }

  // One build per data change: KPI counts, tiles and filters all read the
  // same merged rows, and a search keystroke must not rebuild them.
  let providersCache = null;
  function buildProvidersCached() {
    const key = [state.accounts, state.detail, state.acctSort];
    if (providersCache && providersCache.key.every((v, i) => v === key[i])) {
      return providersCache.list;
    }
    const list = buildProviders();
    providersCache = { key, list };
    return list;
  }

  function windowNums(w) {
    const reset = resetText(w.resetsAtMs);
    const tail = (reset ? ' · ' + reset : '') + (w.status ? ' · ' + w.status : '');
    if (w.limit != null) {
      if (w.used == null || w.remaining == null) {
        return 'usage unknown · limit ' + fmtNum(w.limit) + (w.unit ? ' ' + w.unit : '')
          + (w.pct == null ? '' : ' · ' + Math.round(w.pct) + '% left') + tail;
      }
      return fmtNum(w.used) + ' used · ' + fmtNum(w.remaining) + ' left of '
        + fmtNum(w.limit) + (w.unit ? ' ' + w.unit : '')
        + (w.pct == null ? '' : ' · ' + Math.round(w.pct) + '% left') + tail;
    }
    return (w.pct == null ? 'no reading' : Math.round(w.pct) + '% left')
      + ' · percent-only' + tail;
  }

  function combinedHtml(g, cap) {
    if (!g.combined.length) return '';
    const openAll = !!state.openCombined[g.provider];
    const list = cap && !openAll ? g.combined.slice(0, cap) : g.combined;
    const hidden = g.combined.length - list.length;
    return '<div class="pq-combined" aria-label="Combined quota for ' + esc(g.provider) + '">'
      + list.map((c) => {
        const numeric = c.numeric > 0;
        const pct = numeric
          ? (c.limit ? c.remaining / c.limit * 100 : null)
          : (c.pcts.length ? Math.min(...c.pcts) : null); // lowest, never an average that hides an empty account
        const reset = resetText(c.earliestReset);
        let nums;
        if (numeric) {
          nums = fmtNum(c.used) + ' used · ' + fmtNum(c.remaining) + ' left of '
            + fmtNum(c.limit) + (c.unit ? ' ' + c.unit : '')
            + (pct == null ? '' : ' · ' + Math.round(pct) + '% left')
            + (c.accounts > 1 && c.lowest != null
              ? ' · lowest ' + Math.round(c.lowest) + '%' : '')
            + (c.pcts.length ? ' · +' + c.pcts.length + ' percent-only' : '')
            + (c.unknownNums ? ' · ' + c.unknownNums + ' with unknown usage not summed' : '')
            + (c.numeric > 1 ? ' · summed across accounts' : '');
        } else {
          nums = (pct == null ? 'no reading'
            : Math.round(pct) + '% left' + (c.pcts.length > 1 ? ' (lowest of ' + c.pcts.length + ' accounts)' : ''))
            + ' · percent-only';
        }
        nums += ' · ' + c.accounts + ' account' + (c.accounts === 1 ? '' : 's')
          + (c.sharedAccounts > 1 ? ' sharing one credential — counted once' : '')
          + (reset ? ' · earliest ' + reset : '');
        return `<div class="pq-comb">
          <div><b>${esc(c.kind)}</b>${c.name && c.name !== c.kind ? ' <span class="ui-muted">' + esc(c.name) + '</span>' : ''}${c.unit ? ' <span class="ui-muted">' + esc(c.unit) + '</span>' : ''}
            <span class="ui-muted ui-small">${esc(c.source)}</span></div>
          <span class="pq-bar ${toneOf(c.lowest != null ? c.lowest : pct)}" aria-hidden="true"><span style="width:${Math.max(0, Math.min(100, pct || 0))}%"></span></span>
          <div class="pq-comb-nums">${esc(nums)}</div></div>`;
      }).join('')
      + (cap && g.combined.length > cap
        ? `<div><button class="ui-btn ghost sm" data-act="combined-toggle" data-group="${esc(g.provider)}" aria-expanded="${openAll}">${openAll ? 'Show fewer windows' : '+' + hidden + ' more window' + (hidden === 1 ? '' : 's')}</button></div>`
        : '')
      + '</div>';
  }

  function acctRowHtml(r, showManual) {
    const meta = [r.format, r.authKind, r.sources.join(', ') || null,
      r.fetchedAtMs ? 'read ' + relTime(r.fetchedAtMs) : null,
      r.aliases.length ? 'also ' + r.aliases.join(', ') : null,
      r.otherProviders.length ? 'also under ' + r.otherProviders.join(', ') : null,
      Number(r.concurrent) > 0 ? r.concurrent + ' in flight' : null,
      Number(r.cooldownMs) > 0 ? 'cooling ' + Math.round(r.cooldownMs / 1000) + 's' : null,
      r.verdict && r.verdict !== 'allowed'
        ? r.verdict + (Number(r.retryAfterMs) > 0
          ? ' · retry ' + Math.ceil(r.retryAfterMs / 1000) + 's' : '') : null,
      r.hasKey === false ? 'no key' : null,
      r.enabled === false ? 'disabled' : null,
      r.note || null].filter(Boolean).join(' · ');
    const bal = r.balance != null
      ? `<span class="ui-chip">balance ${esc(fmtNum(r.balance))}${r.currency ? ' ' + esc(r.currency) : ''}</span>` : '';
    const manualVal = r.manualBalance != null ? r.manualBalance : r.overrideBalance;
    const manual = showManual !== false && manualVal != null && manualVal !== r.balance
      ? `<span class="ui-chip">manual ${esc(fmtNum(manualVal))}${r.currency ? ' ' + esc(r.currency) : ''}</span>` : '';
    const tightest = [...r.windows].sort((a, b) =>
      ((a.pct ?? 101) - (b.pct ?? 101))
      || (KIND_ORDER[a.kind] ?? 7) - (KIND_ORDER[b.kind] ?? 7)
      || (a.name || '').localeCompare(b.name || '')
      || a.unit.localeCompare(b.unit) || a.source.localeCompare(b.source));
    const winKey = encodeURIComponent(r.provider + '\u0000' + (r.connectionId || r.name));
    const winsOpen = !!state.openWindows[winKey];
    const shownWins = winsOpen ? tightest : tightest.slice(0, 4);
    const hiddenWins = tightest.length - shownWins.length;
    const wins = shownWins.map((w) => `<div class="pq-win-line">
        <div>${esc(w.kind)}${w.name && w.name !== w.kind ? ' <span class="ui-muted">' + esc(w.name) + '</span>' : ''}${w.unit ? ' <span class="ui-muted">' + esc(w.unit) + '</span>' : ''}
          <span class="ui-muted">${esc(w.source)}</span></div>
        <span class="pq-bar ${toneOf(w.pct)}" aria-hidden="true"><span style="width:${Math.max(0, Math.min(100, w.pct || 0))}%"></span></span>
        <div class="pq-win-nums">${esc(windowNums(w))}</div></div>`).join('');
    const winsToggle = tightest.length > 4
      ? `<div><button class="ui-btn ghost sm" data-act="acct-windows-toggle"
          data-acct="${esc(winKey)}" aria-expanded="${winsOpen}">${winsOpen
            ? 'Show fewer windows'
            : '+' + hiddenWins + ' more window' + (hiddenWins === 1 ? '' : 's')}</button></div>`
      : '';
    return `<div class="pq-acct-row">
      <div class="pq-acct-head"><b>${esc(r.name)}</b>${sevChip(r.health)}${bal}${manual}</div>
      ${meta ? `<div class="ui-small ui-muted">${esc(meta)}</div>` : ''}
      ${r.error ? `<div class="ui-error ui-small">${esc(r.error)}</div>` : ''}
      ${wins || '<div class="ui-muted ui-small">No quota windows reported.</div>'}
      ${winsToggle}
    </div>`;
  }

  function providerHtml(g, shownRows) {
    const open = state.openGroups[g.provider] !== undefined
      ? state.openGroups[g.provider] : false;
    const shownN = state.groupShown[g.provider] || 25;
    const chips = ['critical', 'warning', 'healthy', 'unknown'].filter((k) => g.counts[k])
      .map((k) => `<span class="ui-chip ${SEV_CLS[k] || ''}">${g.counts[k]} ${k}</span>`).join('');
    const freshest = Math.max(0, ...g.rows.map((r) => Number(r.fetchedAtMs) || 0));
    const meta = [g.rows.length + ' account' + (g.rows.length === 1 ? '' : 's'),
      freshest ? 'read ' + relTime(freshest) : null,
      g.flightKnown && g.flight ? g.flight + ' in flight' : null,
      g.cooling ? g.cooling + ' cooling · max ' + Math.round(g.maxCooldown / 1000) + 's' : null,
      g.cutoff ? 'local ' + fmtNum(g.hits) + '/' + fmtNum(g.cutoff) + ' req last 60s across '
        + g.cutoffAccounts + ' account' + (g.cutoffAccounts === 1 ? '' : 's')
        + ' · cutoff ' + fmtNum(g.cutoffPerAccount) + '/account' : null,
      shownRows.length !== g.rows.length
        ? 'showing ' + shownRows.length + ' of ' + g.rows.length + ' accounts' : null,
    ].filter(Boolean).join(' · ');
    const acts = `<span class="pq-acts">
          <button class="ui-btn ghost sm" data-act="group-toggle" data-group="${esc(g.provider)}"
            aria-expanded="${open}">${open ? 'Hide accounts' : 'Accounts'}</button>
          ${g.editable ? `<button class="ui-btn ghost sm" data-act="edit" data-p="${esc(g.provider)}"
            title="Edit per-account cutoff / balance override">${icon('edit')}Cutoffs</button>` : ''}
        </span>`;
    const accounts = open ? `<div class="pq-acct-grid">${shownRows.slice(0, shownN).map((r, i) => acctRowHtml(r, i === 0)).join('')}</div>
        ${shownRows.length > shownN ? `<div><button class="ui-btn ghost" data-act="group-more"
          data-group="${esc(g.provider)}">Show ${Math.min(50, shownRows.length - shownN)} more of ${shownRows.length} accounts</button></div>` : ''}` : '';
    if (!g.combined.length) {
      return `<section class="pq-unknown-tile ${esc(g.sev)}${open ? ' open' : ''}" aria-label="${esc(g.provider)} quota">
        <div class="pq-tile-head"><span class="pq-provider-mark" aria-hidden="true">${esc(g.provider.slice(0, 2))}</span>
          <span style="min-width:0"><span class="pq-name"><b>${esc(g.provider)}</b></span>
          <span class="ui-small ui-muted">${esc(meta)}</span></span></div>
        <div style="display:flex;gap:4px;flex-wrap:wrap">${chips}</div>
        ${acts}${accounts}</section>`;
    }
    const worst = g.worst <= 100 ? Math.round(g.worst) : null;
    const resets = g.combined.map((c) => c.earliestReset).filter(Boolean);
    const reset = resets.length ? resetText(Math.min(...resets)) : '';
    return `<section class="pq-tile ${esc(g.sev)}${open ? ' open' : ''}" aria-label="${esc(g.provider)} quota">
      <div class="pq-tile-head">
        <span class="pq-provider-mark" aria-hidden="true">${esc(g.provider.slice(0, 2))}</span>
        <span style="min-width:0"><span class="pq-name"><b>${esc(g.provider)}</b></span>
          <span class="ui-small ui-muted">${esc(meta)}</span></span>
        ${acts}
      </div>
      <div class="pq-big ${esc(g.sev)}"><b>${worst == null ? '—' : worst + '%'}</b>
        <span>tightest window left${reset ? ' · earliest ' + esc(reset) : ''}</span>
        <span style="margin-left:auto;display:flex;gap:4px;flex-wrap:wrap">${chips}</span></div>
      ${combinedHtml(g, open ? 0 : 3)}
      ${accounts}
    </section>`;
  }

  function providersHtml() {
    const tools = `<div class="pq-acct-tools">
        <div class="ui-seg" role="group" aria-label="Account sort">
          <button data-act="acct-sort" data-sort="critical" aria-pressed="${state.acctSort === 'critical'}">Critical first</button>
          <button data-act="acct-sort" data-sort="name" aria-pressed="${state.acctSort === 'name'}">Name</button>
        </div>
        <div class="ui-seg" role="group" aria-label="Density">
          <button data-act="density" data-density="comfortable" aria-pressed="${state.density === 'comfortable'}">Comfortable</button>
          <button data-act="density" data-density="compact" aria-pressed="${state.density === 'compact'}">Compact</button>
        </div>
        ${!state.detail && !state.detailError ? '<span class="ui-muted ui-small">Reading quota…</span>' : ''}
      </div>`;
    const shell = (inner) => `<section class="pq-section" aria-labelledby="pq-providers-title">
      <div class="pq-section-head"><h2 id="pq-providers-title">Providers</h2>
        <span class="ui-spacer"></span>
        <button class="ui-btn ghost" data-act="refresh-usage" ${state.detailBusy ? 'disabled' : ''}>${icon('refresh')}Refresh subscription</button>
        <button class="ui-btn ghost" data-act="refresh-free" ${state.detailBusy ? 'disabled' : ''}>${icon('refresh')}Refresh free-lane list</button>
      </div>
      ${state.error ? `<div class="ui-error" role="alert">Provider quotas could not be read — ${esc(state.error)}. Showing partial data from other sources only; cutoff editing is unavailable until this loads. <button class="ui-btn ghost sm" data-act="retry">${icon('refresh')}Retry</button></div>` : ''}
      ${state.detailError ? `<div class="ui-error" role="alert">${esc(state.detailError)}</div>` : ''}
      ${tools}
      <div class="pq-density-${esc(state.density)}" style="display:grid;gap:var(--sp-3)">${inner}</div>
    </section>`;

    if (state.loading && !state.accounts.length && !state.detail) return shell(skeleton());
    const groups = buildProvidersCached();
    if (state.error && !groups.length) return shell(errorState());
    if (!groups.length) return shell(emptyState());

    const q = state.q.trim().toLowerCase();
    const matches = (g, r) => {
      if (state.severity && r.health !== state.severity) return false;
      const text = [g.provider, r.name, r.aliases.join(' '), r.format, r.authKind,
        r.note, r.sources.join(' '), r.verdict].filter(Boolean).join(' ').toLowerCase();
      return !q || text.indexOf(q) >= 0;
    };
    const visibleGroups = groups
      .map((g) => ({ g, rows: g.rows.filter((r) => matches(g, r)) }))
      .filter((x) => x.rows.length);
    if (!visibleGroups.length) {
      return shell(`<div class="ui-card"><div class="ui-card-body"><div class="ui-empty">
        <span class="material-symbols-outlined" aria-hidden="true">filter_alt_off</span>
        <p>No account matches these filters.</p></div>
        <div class="pq-empty-actions"><button class="ui-btn" data-act="clear-filters">Clear filters</button></div>
        </div></div>`);
    }
    const totalRows = groups.reduce((x, g) => x + g.rows.length, 0);
    const shownRows = visibleGroups.reduce((x, v) => x + v.rows.length, 0);
    const hasSignal = (g) => g.combined.length || g.counts.critical || g.counts.warning
      || g.rows.some((r) => r.error);
    const known = visibleGroups.filter(({ g }) => hasSignal(g));
    const unknown = visibleGroups.filter(({ g }) => !hasSignal(g));
    const shownKnown = known.slice(0, state.listShown);
    const unknownAccts = unknown.reduce((x, v) => x + v.rows.length, 0);
    const forceUnknown = state.severity === 'unknown' || !!q || !known.length;
    const unknownOpen = state.unknownOpen || forceUnknown;
    const unknownHtml = unknown.length ? `<section class="pq-unknown" aria-label="Providers with no quota reported">
        <div class="pq-unknown-head"><b>No quota reported</b>
          <span class="ui-muted ui-small">${unknown.length} provider${unknown.length === 1 ? '' : 's'} · ${unknownAccts} account${unknownAccts === 1 ? '' : 's'}</span>
          ${forceUnknown ? '' : `<button class="ui-btn ghost sm" data-act="unknown-toggle" aria-expanded="${unknownOpen}">${unknownOpen ? 'Collapse' : 'Show providers'}</button>`}</div>
        ${unknownOpen ? `<div class="pq-unknown-grid">${unknown.map(({ g, rows }) => providerHtml(g, rows)).join('')}</div>` : ''}
      </section>` : '';
    return shell(
      (shownKnown.length ? `<div class="pq-tiles">${shownKnown.map(({ g, rows }) => providerHtml(g, rows)).join('')}</div>` : '')
      + unknownHtml
      + `<div class="ui-small ui-muted">${visibleGroups.length} of ${groups.length} providers · `
      + `${shownRows} of ${totalRows} accounts</div>`
      + (known.length > shownKnown.length
        ? `<div><button class="ui-btn ghost" data-act="list-more">Show ${Math.min(50, known.length - shownKnown.length)} more providers</button></div>`
        : ''));
  }

  function detailHtml() {
    const pools = poolsHtml();
    return `<div class="pq-detail">
      ${providersHtml()}
      ${pools ? `<section class="pq-section" aria-labelledby="pq-pools-title">
        <div class="pq-section-head"><h2 id="pq-pools-title">Shared pools</h2></div>${pools}</section>` : ''}
      <section class="pq-section" aria-labelledby="pq-routing-title">
        <div class="pq-section-head"><h2 id="pq-routing-title">Routing</h2></div>
        ${selectionHtml()}${learnedHtml()}</section>
    </div>`;
  }

  let detailSeq = 0; let loadSeq = 0;
  async function loadDetail() {
    const seq = ++detailSeq;
    const failed = [];
    const grab = (label, path) => api(path).catch(() => { failed.push(label); return null; });
    const [accountQuotas, usage, opencodeUsage, opencodeFree, selection, learned, pools, upstreamQuota] = await Promise.all([
      grab('upstream account quotas', '/v1/account-quotas'),
      grab('local usage windows', '/v1/quota/usage'),
      grab('subscription usage', '/v1/opencode-usage'),
      grab('free-lane state', '/v1/opencode-free'),
      grab('account selection', '/v1/quota/selection'),
      grab('learned rate limits', '/v1/quota/learned'),
      grab('shared pools', '/v1/quota/pools'),
      grab('upstream quota readings', '/v1/quota/upstream'),
    ]);
    if (seq !== detailSeq) return; // a newer refresh superseded this one
    state.pools = pools && Array.isArray(pools.pools) ? pools.pools : null;
    state.selection = selection && typeof selection === 'object' ? selection : null;
    state.learned = learned && typeof learned === 'object' ? learned : null;
    state.detail = { accountQuotas, usage, opencodeUsage, opencodeFree, upstreamQuota };
    state.detailError = failed.length
      ? 'Could not read ' + failed.join(', ') + '.'
      : null;
    paint();
  }

  async function refreshDetail(kind) {
    state.detailBusy = kind; paint();
    try {
      if (kind === 'usage') {
        const r = await api('/v1/opencode-usage/refresh', { method: 'POST' });
        say(r && r.ok === false ? (r.detail || 'Subscription refresh failed') : 'Subscription refreshed', !(r && r.ok === false));
      } else {
        const r = await api('/v1/opencode-free/refresh', { method: 'POST' });
        say(r && r.ok === false ? (r.detail || 'Free-lane refresh failed') : 'Free-lane list refreshed', !(r && r.ok === false));
      }
    } catch (e) { say((e && e.message) || 'Refresh failed', false); }
    state.detailBusy = '';
    await loadDetail();
  }

  function say(msg, ok) {
    if (typeof window.toast === 'function') { window.toast(msg, ok !== false); return; }
    const el = document.getElementById('pq-sub');
    if (el) el.textContent = msg;
  }

  // innerHTML is safe here by construction: every interpolated value above goes
  // through esc(), and the templates are string literals owned by this module.
  const POOL_FORM_IDS = ['pq-pool-id','pq-pool-name','pq-pool-unit','pq-pool-rate','pq-pool-tpd','pq-pool-rpd','pq-pool-members'];
  function paint() {
    // Preserve the pool-create form across repaints (Q-08): values, the
    // open <details>, and focus survive a background refresh.
    const savedForm = {};
    let formOpen = false; let focusId = null;
    for (const id of POOL_FORM_IDS) {
      const el = document.getElementById(id);
      if (el) { savedForm[id] = el.value; if (document.activeElement === el) focusId = id; }
    }
    const det0 = document.querySelector('#pq-detail details');
    if (det0 && det0.open) formOpen = true;
    const sub = document.getElementById('pq-sub');
    if (sub) sub.textContent = subLine();
    const kpis = document.getElementById('pq-kpis');
    if (kpis && !state.loading) kpis.innerHTML = state.error && !state.accounts.length ? '' : kpiHtml();
    const det = document.getElementById('pq-detail');
    if (det) {
      det.innerHTML = detailHtml(); // R-01: bind only the page root (renderTab), never nested
      for (const id of POOL_FORM_IDS) {
        const el = document.getElementById(id);
        if (el && savedForm[id] != null) el.value = savedForm[id];
      }
      if (formOpen) { const d = det.querySelector('details'); if (d) d.open = true; }
      if (focusId) { const el = document.getElementById(focusId); if (el) el.focus(); }
    }
    const tb = document.getElementById('pq-toolbar');
    if (tb) {
      tb.querySelectorAll('[data-sev]').forEach((b) => b.setAttribute('aria-pressed', b.dataset.sev === state.severity ? 'true' : 'false'));
    }
  }

  // ── data ─────────────────────────────────────────────────────────────────
  async function load() {
    const seq = ++loadSeq;
    try {
      const res = await api('/v1/provider-quotas');
      if (seq !== loadSeq) return;
      state.accounts = (res && Array.isArray(res.accounts))
        ? res.accounts.filter((a) => a && typeof a === 'object') : [];
      state.totals = (res && (res.summary || res.totals)) || { total: state.accounts.length };
      state.error = null;
    } catch (e) {
      if (seq !== loadSeq) return;
      state.error = (e && e.message) || 'Could not read provider quotas';
      state.accounts = [];
    } finally {
      state.loading = false;
      paint();
    }
  }

  async function refresh() {
    state.loading = true;
    paint();
    await Promise.all([load(), loadDetail()]);
  }

  // ── drawer ───────────────────────────────────────────────────────────────
  let lastFocus = null;

  function closeDrawer() {
    const scrim = document.getElementById('pq-scrim');
    if (scrim && scrim.parentNode) scrim.parentNode.removeChild(scrim);
    if (lastFocus && lastFocus.focus) { try { lastFocus.focus(); } catch (e) { /* gone */ } }
    lastFocus = null;
  }

  function openDrawer(opts) {
    closeDrawer();
    lastFocus = document.activeElement;
    const scrim = document.createElement('div');
    scrim.className = 'ui-scrim';
    scrim.id = 'pq-scrim';
    scrim.innerHTML = `<div class="ui-drawer" role="dialog" aria-modal="true" aria-label="${esc(opts.title)}">
      <div class="ui-drawer-head"><h2>${esc(opts.title)}</h2>
        <button class="ui-iconbtn" data-act="close" title="Close" aria-label="Close" style="margin-left:auto">${icon('close')}</button>
      </div>
      <div class="ui-drawer-body">${opts.body || ''}</div>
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
      const focusable = [...scrim.querySelectorAll('button, input, select, [tabindex]')]
        .filter((el) => !el.disabled && el.offsetParent !== null);
      if (!focusable.length) return;
      const firstEl = focusable[0];
      const lastEl = focusable[focusable.length - 1];
      if (e.shiftKey && document.activeElement === firstEl) { e.preventDefault(); lastEl.focus(); }
      else if (!e.shiftKey && document.activeElement === lastEl) { e.preventDefault(); firstEl.focus(); }
    });
    const first = scrim.querySelector('.ui-drawer-body input:not([disabled]), .ui-drawer-body select:not([disabled])');
    if (first) setTimeout(() => { try { first.focus(); } catch (e) { /* noop */ } }, 30);
    return scrim;
  }

  function openQuotaDrawer(a) {
    const body = `
      <div class="ui-eyebrow">Identity</div>
      <div class="ui-field"><label for="pq-d-provider">Provider</label>
        <input class="ui-input" id="pq-d-provider" value="${esc(a.provider)}" disabled></div>

      <div class="ui-eyebrow">Classification</div>
      <div class="ui-field"><label for="pq-d-tier">Tier</label>
        <select class="ui-select" id="pq-d-tier">
          ${TIERS.map(([id, label]) => `<option value="${esc(id || 'unknown')}"${(a.tier || 'unknown') === (id || 'unknown') ? ' selected' : ''}>${esc(label)}</option>`).join('')}
        </select></div>

      <div class="ui-eyebrow">Limits</div>
      <div class="ui-field"><label for="pq-d-cutoff">Cutoff (requests in the last minute, per account)</label>
        <input class="ui-input" id="pq-d-cutoff" type="number" min="0" step="1" value="${a.cutoff == null ? '' : Number(a.cutoff)}" placeholder="empty = no threshold">
        <div class="ui-help">Each account gets its own cutoff: 10 accounts at 50 allow 500/min in total. Warning at 70%, critical at 90% of an account's own cutoff. Empty = no cutoff.</div></div>
      <div class="ui-field"><label for="pq-d-balance">Balance</label>
        <input class="ui-input" id="pq-d-balance" type="number" step="0.01" value="${a.balance == null ? '' : Number(a.balance)}" placeholder="optional"></div>
      <div class="ui-field"><label for="pq-d-currency">Currency</label>
        <input class="ui-input" id="pq-d-currency" value="${esc(a.currency || '')}" placeholder="USD" spellcheck="false"></div>

      <div class="ui-eyebrow">Note</div>
      <div class="ui-field"><label for="pq-d-note">Operator note</label>
        <input class="ui-input" id="pq-d-note" value="${esc(a.note || '')}" placeholder="e.g. workspace limit resets on the 1st" spellcheck="false"></div>
      <div class="ui-small ui-muted">Last override change ${esc(relTime(a.updatedAtMs))}</div>`;
    const foot = `<button class="ui-btn ghost" data-act="close">Cancel</button>
      <button class="ui-btn primary" data-act="quota-save">Save override</button>`;
    const scrim = openDrawer({ title: 'Quota — ' + a.provider, body, foot });
    if (scrim) scrim.dataset.provider = a.provider;
    return scrim;
  }

  function readVal(root, id) {
    const el = root.querySelector('#' + id);
    return el ? String(el.value || '') : '';
  }

  async function saveQuota(el, root) {
    const provider = root.dataset.provider;
    if (!provider) return;
    const numOrNull = (v) => (v.trim() === '' ? null : Number(v));
    const cutoff = numOrNull(readVal(root, 'pq-d-cutoff'));
    const balance = numOrNull(readVal(root, 'pq-d-balance'));
    if ((cutoff != null && (!Number.isFinite(cutoff) || cutoff < 0))
      || (balance != null && !Number.isFinite(balance))) {
      say('Cutoff must be 0 or more and balance must be a number', false);
      return;
    }
    el.disabled = true;
    const body = {
      tier: readVal(root, 'pq-d-tier') || 'unknown',
      cutoff,
      balance,
      // Empty string, not null: the endpoint ignores null here, so null
      // would silently keep the old currency/note instead of clearing it.
      currency: readVal(root, 'pq-d-currency').trim(),
      note: readVal(root, 'pq-d-note').trim(),
    };
    try {
      await api('/v1/provider-quotas/' + encodeURIComponent(provider), {
        method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body),
      });
      say('Quota override saved');
      closeDrawer();
      await refresh();
    } catch (e) {
      say((e && e.message) || 'Save failed', false);
    } finally {
      el.disabled = false;
    }
  }

  const drawerActs = {
    close: () => closeDrawer(),
    'quota-save': (el, root) => saveQuota(el, root),
  };

  // ── interactions ─────────────────────────────────────────────────────────
  const acts = {
    retry: () => refresh(),
    clear: () => refresh(),
    'clear-filters': () => {
      state.q = '';
      state.severity = '';
            const q = document.getElementById('pq-q');
      if (q) q.value = '';
      paint();
    },
    sev: (el) => { state.severity = el.dataset.sev || ''; paint(); },
    'refresh-usage': () => refreshDetail('usage'),
    'acct-sort': (el) => { state.acctSort = el.dataset.sort || 'critical'; paint(); },
    density: (el) => { state.density = el.dataset.density || 'comfortable'; paint(); },
    'group-toggle': (el) => { const g = el.dataset.group;
      state.openGroups[g] = !(state.openGroups[g] !== undefined ? state.openGroups[g] : el.getAttribute('aria-expanded') === 'true');
      paint(); },
    'group-more': (el) => { const g = el.dataset.group;
      state.groupShown[g] = (state.groupShown[g] || 25) + 50; paint(); },
    'acct-windows-toggle': (el) => { const k = el.dataset.acct;
      state.openWindows[k] = !state.openWindows[k]; paint(); },
    'list-more': () => { state.listShown += 50; paint(); },
    'unknown-toggle': () => { state.unknownOpen = !state.unknownOpen; paint(); },
    'combined-toggle': (el) => { const g = el.dataset.group;
      state.openCombined[g] = !state.openCombined[g]; paint(); },
    'refresh-free': () => refreshDetail('free'),
    'pool-toggle': async (el) => {
      if (el.disabled) return; el.disabled = true;
      const pool = (state.pools || []).find((x) => x.id === el.dataset.pool);
      try {
        await api('/v1/quota/pools/' + encodeURIComponent(el.dataset.pool),
          { method: 'PATCH', headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ enabled: !(pool && pool.enabled !== false) }) });
        say('Pool ' + el.dataset.pool + ' updated');
      } catch (e) { say((e && e.message) || 'Pool update failed', false); }
      await loadDetail();
    },
    'pool-reset': async (el) => {
      if (!window.uiArmConfirm(el, 'Confirm reset')) return;
      if (el.disabled) return; el.disabled = true;
      try {
        await api('/v1/quota/reset', { method: 'POST', headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ pool_id: el.dataset.pool }) });
        say('Pool usage reset');
      } catch (e) { say((e && e.message) || 'Reset failed', false); }
      await loadDetail();
    },
    'pool-delete': async (el) => {
      if (!window.uiArmConfirm(el)) return;
      if (el.disabled) return; el.disabled = true;
      try {
        await api('/v1/quota/pools/' + encodeURIComponent(el.dataset.pool), { method: 'DELETE' });
        say('Pool deleted');
      } catch (e) { say((e && e.message) || 'Delete failed', false); }
      await loadDetail();
    },
    'pool-create': async (el) => {
      const v = (id) => { const el2 = document.getElementById(id); return el2 ? el2.value.trim() : ''; };
      const id = v('pq-pool-id');
      if (!id) { say('Pool id is required', false); return; }
      // Fail closed until the backend refuses duplicates (409): if we
      // cannot see the existing pools, creating could silently replace one.
      if (!Array.isArray(state.pools)) { say('Pool list not loaded — refresh before creating, so an existing pool is not silently replaced', false); return; }
      const existing = state.pools.find((x) => x && x.id === id);
      if (existing && !window.uiArmConfirm(el, 'Replace existing pool "' + id + '"?')) {
        say('Pool "' + id + '" already exists — click again to replace it, or pick another id', false); return;
      }
      const positive = (raw, label) => {
        if (!raw) return null;
        const n = Number(raw);
        if (!Number.isFinite(n) || n <= 0) { say(label + ' must be a number above 0', false); return undefined; }
        return n;
      };
      const tpd = positive(v('pq-pool-tpd'), 'Daily budget');
      const rpd = positive(v('pq-pool-rpd'), 'Daily requests');
      const rate = positive(v('pq-pool-rate'), 'Units per 1k tokens');
      if (tpd === undefined || rpd === undefined || rate === undefined) return;
      const limits = {};
      if (tpd != null) limits.tpd = tpd;
      if (rpd != null) limits.rpd = rpd;
      const body = { id, name: v('pq-pool-name') || id, enabled: true,
        unit: v('pq-pool-unit') || 'tokens', limits,
        members: v('pq-pool-members').split(',').map((x) => x.trim()).filter(Boolean)
          .map((connection_id) => ({ connection_id })) };
      if (rate != null) body.units_per_1k_tokens = rate;
      el.disabled = true;
      try {
        const res = await api('/v1/quota/pools', { method: 'POST', headers: { 'content-type': 'application/json' },
          body: JSON.stringify(body) });
        say(res && res.created === false ? 'Pool ' + id + ' replaced' : 'Pool ' + id + ' created');
      } catch (e) { el.disabled = false; say((e && e.message) || 'Create failed', false); return; }
      await loadDetail();
    },
    edit: (el) => {
      const a = state.accounts.find((x) => x.provider === el.dataset.p);
      if (a) openQuotaDrawer(a);
    },
  };

  function bind(root) {
    if (!root || root.dataset.bound === '1') return;
    root.dataset.bound = '1';
    root.addEventListener('click', (e) => {
      const el = e.target.closest && e.target.closest('[data-act]');
      if (!el || !root.contains(el)) return;
      const fn = acts[el.dataset.act];
      if (!fn) return;
      e.preventDefault();
      fn(el, e);
    });
    root.addEventListener('input', (e) => {
      if (e.target && e.target.id === 'pq-q') { state.q = e.target.value; state.listShown = 50; paint(); }
    });
  }

  document.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape') return;
    if (!document.getElementById('pq-page')) return;
    if (document.getElementById('pq-scrim')) closeDrawer();
  });

  // ── page module ───────────────────────────────────────────────────────────
  // One Quota page, three tabs (IA dedupe): Provider quota = live rate-window
  // state + cutoffs; Limits = budgets you configure; Sharing = how a
  // provider budget splits across API keys. Old pages alias here.
  const QTABS = [
    ['overview', 'Provider quota'],
    ['limits', 'Limits'],
    ['share', 'Sharing'],
  ];
  let qtab = 'overview';
  const page = {
    title: 'Quota',
    body() {
      injectCss();
      closeDrawer();
      qtab = QTABS.some(([id]) => id === window.__quotaTab) ? window.__quotaTab : 'overview';
      return `<div class="ui-page" id="pq-page">
        <div class="ui-phead">
          <div class="ui-phead-main">
            <h1>Quota</h1>
          </div>
        </div>
        <div class="ui-tabs" role="tablist" aria-label="Quota sections">
          ${QTABS.map(([id, label]) => `<button type="button" role="tab" id="pq-tab-${id}"
            aria-selected="${qtab === id}" aria-controls="pq-section" data-qtab="${id}">${esc(label)}</button>`).join('')}
        </div>
        <div id="pq-section" role="tabpanel" aria-labelledby="pq-tab-${qtab}"></div>
      </div>`;
    },
    overviewHtml() {
      const sevBtn = (id, label) =>
        `<button data-act="sev" data-sev="${esc(id)}" aria-pressed="${state.severity === id ? 'true' : 'false'}">${esc(label)}</button>`;
      return `
        <div class="ui-small ui-muted" id="pq-sub" role="status">${esc(subLine())}</div>
        <div class="ui-card ui-toolbar" id="pq-toolbar">
          <label class="ui-search pq-search" for="pq-q">
            <span class="material-symbols-outlined" aria-hidden="true">search</span>
            <input id="pq-q" type="search" placeholder="Search provider, account or note" value="${esc(state.q)}" autocomplete="off" spellcheck="false">
          </label>
          <div class="ui-seg" role="group" aria-label="Severity">
            ${SEVERITIES.map(([id, label]) => sevBtn(id, label)).join('')}
          </div>
          <span class="ui-spacer"></span>
          <button class="ui-btn ghost" data-act="clear-filters">${icon('filter_alt_off')}Clear</button>
          <button class="ui-btn primary" data-act="clear">${icon('refresh')}Refresh</button>
        </div>
        <div id="pq-kpis">${state.loading && !state.accounts.length ? '' : kpiHtml()}</div>
        <div id="pq-detail">${detailHtml()}</div>`;
    },
    async after() {
      const root = document.getElementById('pq-page');
      const section = document.getElementById('pq-section');
      if (!root || !section) return;
      const renderTab = async (push = false) => {
        root.querySelectorAll('[data-qtab]').forEach((b) => {
          b.setAttribute('aria-selected', String(b.dataset.qtab === qtab));
        });
        section.setAttribute('aria-labelledby', 'pq-tab-' + qtab);
        window.__quotaTab = qtab;
        const want = '/dashboard/quota' + (qtab === 'overview' ? '' : '?tab=' + qtab);
        if (location.pathname + location.search !== want) {
          if (push) history.pushState(null, '', want); else history.replaceState(history.state, '', want);
        }
        if (qtab === 'limits' && PAGES.limits) {
          section.innerHTML = PAGES.limits.body();
          await PAGES.limits.after();
          return;
        }
        if (qtab === 'share' && PAGES.quotashare) {
          section.innerHTML = PAGES.quotashare.body();
          await PAGES.quotashare.after();
          return;
        }
        section.innerHTML = page.overviewHtml();
        bind(root);
        if (state.loading || state.error || !state.accounts.length) {
          state.loading = true;
          paint();
          await load(); loadDetail();
        } else { loadDetail(); paint(); }
      };
      root.querySelectorAll('[data-qtab]').forEach((b) => {
        b.addEventListener('click', () => { qtab = b.dataset.qtab; renderTab(true); });
        b.addEventListener('keydown', (e) => {
          const ids = QTABS.map(([id]) => id);
          const i = ids.indexOf(qtab);
          let next = null;
          if (e.key === 'ArrowRight') next = ids[(i + 1) % ids.length];
          if (e.key === 'ArrowLeft') next = ids[(i - 1 + ids.length) % ids.length];
          if (e.key === 'Home') next = ids[0];
          if (e.key === 'End') next = ids[ids.length - 1];
          if (next) { e.preventDefault(); qtab = next; renderTab(true);
            const btn = document.getElementById('pq-tab-' + next); if (btn) btn.focus(); }
        });
      });
      await renderTab();
    },
  };

  if (typeof window.registerPage === 'function') {
    window.registerPage('quota', page);
  } else if (typeof PAGES !== 'undefined') {
    PAGES.quota = page;
  }
})();
