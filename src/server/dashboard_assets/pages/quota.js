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
// All three merge into ONE compact card per provider: one line per limit
// (bold label, left / total, thin bar, % left), slow limits first and
// per-minute pace last. Per-account numbers live in the Accounts drawer:
// the sum first, reporting accounts one line each, no-reading accounts
// grouped. Unknown is a dash on a hatched bar, never 0; estimates are
// striped and marked approx; free and paid are never added together.
//   POST /v1/provider-quotas/{provider}   {cutoff?, balance?, currency?, tier?, note?}
//
// One row is one configured provider (or one override whose provider has no live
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
.pq-acts { display: flex; justify-content: flex-end; gap: 4px; flex-wrap: wrap; }
.pq-summary { display: flex; gap: 8px; flex-wrap: wrap; margin-bottom: var(--sp-3); }
.pq-sum { border: 1px solid var(--color-border); border-radius: 9px; background: var(--color-surface); padding: 7px 12px; color: var(--color-text-muted); font-size: var(--fs-2); }
.pq-sum b { color: var(--color-text-main); font-size: 16px; font-weight: 700; margin-right: 5px; font-variant-numeric: tabular-nums; }
.pq-sum.critical b { color: var(--ui-err); } .pq-sum.warning b { color: var(--ui-warn); } .pq-sum.healthy b { color: var(--ui-ok); }
.pq-empty-actions { display: flex; gap: var(--sp-2); justify-content: center; margin-top: var(--sp-1); }
.pq-detail { display: grid; gap: var(--sp-4); margin-top: var(--sp-4); }
.pq-section { display: grid; gap: var(--sp-3); }
.pq-section-head { display: flex; align-items: baseline; gap: 8px; flex-wrap: wrap; margin-top: var(--sp-2); }
.pq-section-head h2 { margin: 0; font-size: var(--fs-5); }
.pq-section-head .ui-muted { font-size: var(--fs-2); }
.pq-provider-mark { width: 28px; height: 28px; flex: none; display: grid; place-items: center; border-radius: 7px; background: var(--ci-color-accent-surface-subtle); color: var(--color-primary); font-weight: 800; font-size: 11px; text-transform: uppercase; }
.pq-agg { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(260px,100%),1fr)); gap: var(--sp-3); }
.pq-agg-card { border: 1px solid var(--color-border); border-radius: 10px; padding: 11px 13px; display: grid; gap: 6px; min-width: 0; }
.pq-acct-tools { display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }
.pq-acct-tools .ui-search { flex: 1 1 220px; max-width: 340px; }
.pq-pool { display: grid; gap: 6px; }
.pq-pool .pq-rows { max-width: 640px; }
/* Compact cards pack by height (masonry columns), one line per limit:
   bold label | left / total | thin bar | % left. Same columns everywhere. */
.pq-tiles { columns: 3; column-gap: 10px; }
.pq-tile { break-inside: avoid; margin-bottom: 10px; border: 1px solid var(--color-border); border-radius: 11px; background: var(--color-surface); padding: 11px 13px; display: grid; gap: 6px; min-width: 0; overflow-wrap: anywhere; }
.pq-tile.critical { border-color: color-mix(in srgb, var(--ui-err) 55%, var(--color-border)); }
.pq-tile.warning { border-color: color-mix(in srgb, var(--ui-warn) 50%, var(--color-border)); }
.pq-tile-head { display: flex; gap: 8px; align-items: center; min-width: 0; }
.pq-tile-head .pq-acts { margin-left: auto; flex: none; flex-wrap: nowrap; }
.pq-tile-head h3 { margin: 0; font-size: 14.5px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.pq-meta { display: block; color: var(--color-text-muted); font-size: 11.5px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.pq-tile-head > span:nth-child(2) { flex: 1 1 auto; min-width: 0; }
.pq-health { display: flex; gap: 5px; flex-wrap: wrap; }
.pq-rows { display: grid; }
.pq-row { display: grid; grid-template-columns: 104px minmax(0,1fr) 60px 44px; gap: 9px; align-items: center; padding: 6px 0; border-top: 1px solid var(--table-cell-border, var(--color-border)); }
.pq-row > * { min-width: 0; }
.pq-label { font-weight: 650; font-size: 12.5px; line-height: 1.2; }
.pq-label small { display: block; color: var(--color-text-muted); font-weight: 400; font-size: 10.5px; }
.pq-nums { font-variant-numeric: tabular-nums; font-weight: 750; font-size: 13.5px; overflow-wrap: anywhere; }
.pq-nums span { color: var(--color-text-muted); font-weight: 400; font-size: 11.5px; }
.pq-bar { display: block; height: 5px; border-radius: 9px; background: var(--color-bg-alt); overflow: hidden; }
.pq-bar > span { display: block; height: 100%; border-radius: 9px; background: var(--ui-ok); }
.pq-bar.warning > span { background: var(--ui-warn); }
.pq-bar.critical > span { background: var(--ui-err); }
.pq-bar.est > span { background: repeating-linear-gradient(45deg, var(--color-primary) 0 6px, color-mix(in srgb, var(--color-primary) 45%, transparent) 6px 12px); }
.pq-bar.unknown > span { width: 100%; background: repeating-linear-gradient(45deg, color-mix(in srgb, var(--color-text-muted) 45%, transparent) 0 5px, transparent 5px 10px); }
.pq-pct { text-align: right; font-weight: 800; font-variant-numeric: tabular-nums; white-space: nowrap; }
.pq-pct.critical { color: var(--ui-err); } .pq-pct.warning { color: var(--ui-warn); }
.pq-pct small { display: block; font-size: 9.5px; font-weight: 600; color: var(--color-text-muted); letter-spacing: .02em; }
.pq-foot { color: var(--color-text-muted); font-size: 11.5px; margin: 2px 0 0; }
.pq-unknown { border: 1px dashed var(--color-border); border-radius: 11px; padding: 12px 14px; display: grid; gap: 10px; }
.pq-unknown-head { display: flex; gap: 10px; align-items: center; flex-wrap: wrap; }
.pq-unknown-head .ui-btn { margin-left: auto; }
.pq-unknown-grid { columns: 3; column-gap: 10px; }
.pq-unknown-list { display: grid; }
.pq-unknown-row { display: flex; gap: 10px; align-items: center; min-width: 0; padding: 7px 2px; border-top: 1px solid var(--table-cell-border, var(--color-border)); }
.pq-unknown-row .pq-acts { margin-left: auto; }
.pq-sumbox { border: 1px solid var(--color-border); border-radius: 9px; padding: 4px 12px; }
.pq-acct { padding: 8px 2px; border-bottom: 1px solid var(--table-cell-border, var(--color-border)); display: grid; gap: 2px; min-width: 0; }
.pq-acct-head { display: flex; gap: 6px; flex-wrap: wrap; align-items: center; min-width: 0; }
.pq-acct .pq-row, .pq-sumbox .pq-row { grid-template-columns: 104px minmax(0,1fr) 52px 44px; }
.pq-acct .pq-row:first-of-type { border-top: 0; }
.pq-group { border: 1px solid color-mix(in srgb, var(--ui-warn) 40%, var(--color-border)); border-radius: 9px; padding: 10px 12px; display: grid; gap: 6px; }
.pq-group-head { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; }
.pq-group-head .ui-btn { margin-left: auto; }
.pq-table-wrap { overflow-x: auto; max-width: 100%; }
.pq-table-wrap .ui-tbl { min-width: 560px; }
@media (max-width: 1100px) { .pq-tiles, .pq-unknown-grid { columns: 2; } }
@media (max-width: 860px) {
  #pq-toolbar { flex-wrap: wrap; }
  .pq-search { flex: 1 1 100%; max-width: none; }
}
.pq-phone-toggle { display: none; }
.pq-phone-body { display: grid; gap: var(--sp-3); }
@media (max-width: 760px) {
  .pq-phone-toggle { display: inline-flex; }
  .pq-phone-collapsed .pq-phone-body { display: none; }
}
@media (max-width: 640px) {
  .pq-tiles, .pq-unknown-grid { columns: 1; }
  .pq-row, .pq-acct .pq-row, .pq-sumbox .pq-row { grid-template-columns: 84px minmax(0,1fr) 40px 40px; gap: 7px; }
  #pq-toolbar .ui-seg { flex-wrap: wrap; }
  .pq-section-head .ui-btn { max-width: 100%; }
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
    listShown: 50,
    visibleRows: {},
    unknownOpen: false,
    phoneOpen: { pools: false, routing: false },
    selection: null,
    learned: null,
    pools: null,
    asOfMs: 0,
    accountsStale: false,
  };

  // api() returns a 200 {"error": ...} compute-failure body as data;
  // coercing it to [] rendered a failure as an empty gateway.
  function quotaErrorBody(d) {
    if (!d || typeof d !== 'object' || Array.isArray(d)) return null;
    const e = d.error;
    const msg = typeof e === 'string' ? e : (e && e.message) || (d.ok === false ? d.detail : null) || null;
    return msg ? String(msg) : null;
  }
  const fmtIntOrDash = (n) => n == null || !Number.isFinite(Number(n))
    ? '—' : Number(n).toLocaleString('en-US');

  const SEVERITIES = [['', 'All'], ['critical', 'Critical'], ['warning', 'Warning'], ['healthy', 'Healthy'], ['unavailable', 'Unavailable'], ['unknown', 'Unknown']];
  const TIERS = [['free', 'Free'], ['paid', 'Paid'], ['unknown', 'Unknown']]; // edit-form only
  const SEV_CLS = { critical: 'err', warning: 'warn', healthy: 'ok', unknown: '', disabled: '' };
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

  const SEV_ORDER = { critical: 0, warning: 1, unavailable: 2, unknown: 3, healthy: 4, disabled: 5 };

  // ── cells ────────────────────────────────────────────────────────────────
  function sevChip(s) {
    const cls = SEV_CLS[s] || '';
    const label = s === 'disabled' ? 'disabled / no credential' : (s || 'unknown');
    return `<span class="ui-chip ${cls}"><span class="ui-dot ${cls}"></span>${esc(label)}</span>`;
  }

  // "Reporting" means a remaining amount/percent or a balance was
  // actually reported. A learned ceiling or observed floor is real
  // information but it is not a remaining reading, so it gets its own
  // bucket — "8 reporting · 8 unknown" was self-contradictory.
  const acctExcluded = (r) => r.enabled === false || r.hasKey === false
    || ['disabled', 'no-credential', 'not-connected'].includes(r.providerVerdict)
    || ['disabled', 'no-credential', 'not-connected'].includes(r.verdict);
  // Disabled/keyless accounts cannot spend: like the cutoff sums and
  // the backend severity, their stale windows/balance must not paint
  // health or add capacity to provider totals. Rows with no
  // provider-quotas entry (upstream-only, synthetic) stay eligible.
  const rowEligible = (row) => !acctExcluded(row);
  // A window whose reset instant already passed is history, not a
  // current reading: its percent must not paint health or sum. The
  // anchor trust rule only covers upstream readings (same UTC day,
  // reset at next midnight); subscription/account windows pass
  // through with whatever reset upstream reported. No reset
  // reported = unknown expiry, stays eligible — never invented.
  const windowCurrent = (w) => !(w.resetsAtMs > 0 && w.resetsAtMs <= Date.now());
  const acctHasRemaining = (r) => r.windows.some((w) => windowCurrent(w)
      && (w.remaining != null || w.pct != null))
    || r.balance != null || r.sharedBalance != null;
  const acctLearnedOnly = (r) => !acctHasRemaining(r)
    && r.windows.some(windowCurrent);

  function quotaCounts() {
    const counts = { total: 0, critical: 0, warning: 0, healthy: 0, unknown: 0,
      reporting: 0, learnedOnly: 0, disabled: 0, synthetic: 0 };
    for (const g of buildProvidersCached()) {
      for (const r of g.rows) {
        if (r.synthetic) { counts.synthetic++; continue; }
        counts.total++;
        if (acctExcluded(r)) counts.disabled++;
        else counts[r.health] = (counts[r.health] || 0) + 1;
        if (acctHasRemaining(r)) counts.reporting++;
        else if (acctLearnedOnly(r)) counts.learnedOnly++;
      }
    }
    return counts;
  }

  function summaryHtml() {
    // Same merged rows the cards and severity filter use, so the counts
    // cannot disagree with what is shown below. The provider-quotas summary
    // only measures request hits against the cutoff, not quota left.
    const t = quotaCounts();
    const cell = (val, label, cls) => `<div class="pq-sum ${cls || ''}"><b>${Number(val) || 0}</b>${esc(label)}</div>`;
    return `<div class="pq-summary">
      ${cell(t.total, 'accounts · ' + t.reporting + ' with remaining reported'
        + (t.learnedOnly ? ' · ' + t.learnedOnly + ' learned/observed only' : '')
        + (t.synthetic ? ' · ' + t.synthetic + ' synthetic not counted' : ''))}
      ${cell(t.critical, 'critical', t.critical ? 'critical' : '')}
      ${cell(t.warning, 'warning', t.warning ? 'warning' : '')}
      ${cell(t.healthy, 'healthy', t.healthy ? 'healthy' : '')}
      ${cell(t.unknown, 'unknown')}
      ${t.disabled ? cell(t.disabled, 'disabled / no credential — in the account total, excluded from severity') : ''}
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
        <p>${filtered ? 'No account matches these filters.' : 'No configured providers yet.'}</p>
      </div>
      ${filtered ? '<div class="pq-empty-actions"><button class="ui-btn" data-act="clear-filters">Clear filters</button></div>' : ''}
    </div></div>`;
  }

  function subLine() {
    if (state.loading && !state.asOfMs) return 'Reading quota state…';
    const asOf = state.asOfMs
      ? ' · as of ' + new Date(state.asOfMs).toLocaleTimeString()
        + ' · auto-refresh 30s' : '';
    if (state.error) return (state.detail || state.accounts.length
      ? 'Quota partially unavailable — provider quotas failed to load'
      : 'Quota unavailable') + asOf;
    if (state.detailError) return 'Quota partially unavailable — some sources failed to load' + asOf;
    return 'Provider totals \u2014 amount left of each limit, and percent left' + asOf;
  }

  function resetText(ms) {
    const n = Number(ms) || 0;
    if (!n) return '';
    const d = n - Date.now();
    if (d <= 0) return 'reset due';
    const days = Math.floor(d / 86400e3), h = Math.floor((d % 86400e3) / 3600e3), m = Math.floor((d % 3600e3) / 60e3);
    return 'resets in ' + (days ? days + 'd ' + h + 'h' : (h ? h + 'h ' : '') + m + 'm');
  }

  // Reset line for a limit: slow windows (daily and up) always state
  // their reset — "no reset reported" when the source gave none, so
  // silence never reads as "never resets" or "resets soon". Pace
  // windows refill continuously, so they only show a reported reset.
  const SLOW_KINDS = ['monthly', 'weekly', 'daily', 'rolling'];
  function resetNote(kind, ms) {
    const reset = resetText(ms);
    if (reset) return reset;
    return SLOW_KINDS.includes(kind) ? 'no reset reported' : '';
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
        return lineHtml({ label, sub: 'shared pool', order: 0,
          left: u == null ? null : fmt(Math.max(0, lim - u)),
          tail: '/ ' + fmt(lim) + ' ' + winUnit + (u == null ? ' · usage unknown' : ' left · ' + fmt(u) + ' used'),
          pct: pctLeft });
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
        ${wins ? `<div class="pq-rows">${wins}</div>` : '<div class="ui-muted ui-small">No budgets set.</div>'}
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
    const cell = (label, val) => `<div class="pq-sum"><b>${esc(val)}</b>${esc(label)}</div>`;
    return `<div class="ui-card"><div class="ui-card-head"><h2>Account selection</h2>
      <span class="ui-muted ui-small">mode ${esc(s.mode || 'smart')}</span></div>
      <div class="ui-card-body">
      <div class="pq-summary">
        ${cell('Selections', fmtIntOrDash(s.selections))}
        ${cell('Affinity hit rate', pct == null ? '—' : pct + '%')}
        ${cell('Pinned conversations', fmtIntOrDash(s.pins))}
        ${cell('Reported cache saved', s.estCacheSavedTokens == null ? '—' : fmtTok(s.estCacheSavedTokens) + ' tok')}
        ${cell('Tokens re-read cold', s.coldIngestTokens == null ? '—' : fmtTok(s.coldIngestTokens) + ' tok')}
      </div>
      <div class="ui-small ui-muted">Cache savings are upstream-reported only${s.cacheSavedSource ? ' (' + esc(s.cacheSavedSource) + ')' : ''} — not an estimate. Affinity hits ${fmtIntOrDash(s.affinityHits)} · group hits ${fmtIntOrDash(s.affinityGroupHits)} ·
        pins broken for headroom ${fmtIntOrDash(s.affinityBroken)} · new conversations ${fmtIntOrDash(s.newConversations)} ·
        spreads ${fmtIntOrDash(s.spreads)} · pin TTL ${s.affinityTtlSeconds == null ? '—' : fmtInt(s.affinityTtlSeconds) + 's'} ·
        pin breaks below ${Math.round((Number(s.breakHeadroomThreshold) || 0) * 100)}% left · challenger margin ${esc(s.hysteresis == null || !Number.isFinite(Number(s.hysteresis)) ? '—' : s.hysteresis)}
        ${reasons.length ? ' · reasons: ' + reasons.map(([k, v]) => esc(k) + ' ' + fmtInt(v)).join(', ') : ''}</div>
      ${Number(s.selections) > 0 ? `<div class="ui-small" style="margin-top:6px">${s.balancingReason ? esc(s.balancingReason) + ' — ' : 'Balancing normally — '}affinity share ${s.affinityShare == null ? '—' : Math.round(Number(s.affinityShare) * 100) + '%'} of selections, soft cap ${s.affinityCap ? Math.round(Number(s.affinityCap.shareFor2) * 100) + '% with 2 accounts / ' + Math.round(Number(s.affinityCap.shareFor3) * 100) + '% with 3' : '—'}, capped ${fmtIntOrDash(s.affinityCapped)} times. Example: with 2 accounts one pinned account may take up to that share before new conversations spread to the other.</div>` : ''}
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
    const learnedHead = `<div class="ui-card-head"><h2>Learned rate limits</h2>
      <span class="ui-muted ui-small">estimates from real 429s and rate-limit headers; they never raise a limit you set${l.generatedMs ? ' · as of ' + esc(new Date(Number(l.generatedMs)).toLocaleTimeString()) : ''}</span></div>`;
    if (!models.length && !cooldowns.length) {
      return `<div class="ui-card">${learnedHead}
        <div class="ui-card-body ui-muted">Nothing learned yet. A provider with no quota reading and no learned limit stays unknown — not zero, and not unlimited.</div></div>`;
    }
    const sourceLabel = (src) => ({
      'retry-after': 'Retry-After header',
      'x-ratelimit': 'rate-limit headers',
      'anthropic-ratelimit': 'rate-limit headers',
      unattributed: 'no header named the limit',
    }[src] || src || 'source not reported');
    const dimLabel = { rpm: 'req/min', rpd: 'req/day', tpm: 'tok/min', tpd: 'tok/day', rph: 'req/hour', tph: 'tok/hour' };
    const rows = [];
    for (const m of models) {
      const dims = m.dimensions && typeof m.dimensions === 'object' ? Object.entries(m.dimensions).filter(([, iv]) => iv && typeof iv === 'object') : [];
      if (!dims.length) {
        rows.push(`<tr><td>${esc(m.provider)}</td><td class="mono">${esc(m.model)}</td>
          <td>unknown</td><td class="num">—</td><td class="num">—</td>
          <td class="num">${fmtIntOrDash(m.successes)} ok · ${fmtIntOrDash(m.rateLimited)} × 429${m.last429AtMs ? ' · last 429 ' + esc(relTime(m.last429AtMs)) + ' (' + esc(sourceLabel(m.last429Source)) + ')' : ''}</td></tr>`);
      }
      for (const [dim, iv] of dims) {
        // A zero floor proves nothing: say the floor is unknown rather
        // than printing a fake 0 lower bound.
        const range = iv.upper == null
          ? (Number(iv.lower) > 0 ? '≥ ' + fmtInt(iv.lower) : 'unknown')
          : Number(iv.lower) > 0 ? fmtInt(iv.lower) + '–' + fmtInt(iv.upper)
          : '≤ ' + fmtInt(iv.upper) + ' (floor unknown)';
        rows.push(`<tr><td>${esc(m.provider)}</td><td class="mono">${esc(m.model)}</td>
          <td>${esc(dimLabel[dim] || dim)}</td><td class="num"><b>${esc(range)}</b></td>
          <td class="num">${iv.confidence == null ? '—' : Math.round(Number(iv.confidence) * 100) + '%'}</td>
          <td class="num">${fmtIntOrDash(iv.samples)} samples · ${fmtIntOrDash(iv.attributed429s)} attributed · ${fmtIntOrDash(iv.heuristic429s)} inferred${Number(iv.contradictions) ? ' · ' + fmtInt(iv.contradictions) + ' contradictions' : ''}${m.last429AtMs ? ' · last 429 ' + esc(relTime(m.last429AtMs)) + ' (' + esc(sourceLabel(m.last429Source)) + (m.last429Dimension ? ', ' + esc(dimLabel[m.last429Dimension] || m.last429Dimension) : '') + ')' : ''}</td></tr>`);
      }
    }
    const shown = rows.slice(0, 50);
    return `<div class="ui-card">${learnedHead}
      <div class="ui-card-body">
      ${rows.length ? `<div class="pq-table-wrap" tabindex="0" role="region" aria-label="Learned rate limits table"><table class="ui-tbl"><thead><tr><th scope="col">Provider</th><th scope="col">Model</th><th scope="col">Limit</th>
        <th scope="col" class="num">Estimated range</th><th scope="col" class="num">Confidence</th><th scope="col" class="num">Evidence</th></tr></thead>
        <tbody>${shown.join('')}</tbody>
        </table></div>
        ${rows.length > shown.length ? `<div class="ui-small ui-muted">Showing ${shown.length} of ${rows.length} learned intervals.</div>` : ''}` : ''}
      ${cooldowns.length ? `<h3>Blocked by cooldown now (${cooldowns.length})</h3>
        <div class="ui-small ui-muted">These accounts are parked after a 429. When the wait ends, one half-open probe request may test the water before normal traffic resumes.</div>
        <div class="pq-table-wrap" tabindex="0" role="region" aria-label="Cooling down table"><table class="ui-tbl"><thead><tr><th scope="col">Provider</th><th scope="col">Model</th><th scope="col">Account</th>
        <th scope="col" class="num">Remaining</th><th scope="col">Reason</th></tr></thead><tbody>
        ${cooldowns.slice(0, 50).map((c) => `<tr><td>${esc(c.provider)}</td><td class="mono">${esc(c.model)}</td>
          <td class="mono">${esc(c.account)}</td>
          <td class="num">${c.probeClaimed ? 'half-open probe claimed'
            : c.cooldownRemainingMs == null ? 'unknown'
            : 'resets in ' + Math.ceil(Number(c.cooldownRemainingMs) / 1000) + 's'}</td>
          <td>${esc(c.reason ? (dimLabel[c.reason] || c.reason) : 'limit not named')}${Number(c.level) ? ' · level ' + fmtInt(c.level) : ''}${c.blockedByEstimate ? ' · blocked by estimate' + (c.estimateConfidence != null ? ', confidence ' + Math.round(Number(c.estimateConfidence) * 100) + '%' : '') : ''}</td></tr>`).join('')}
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
  // Slow limits first, pace last: a monthly cap decides the month, a
  // per-minute cap refills before you finish reading the card.
  const SLOW_ORDER = { monthly: 0, weekly: 10, daily: 20, rolling: 30,
    'per hour': 40, 'per minute': 50, 'per second': 60 };
  const slowOf = (kind) => SLOW_ORDER[kind] ?? 35;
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
    // Seam: remaining/remainingPercent null means unknown — never
    // derive them from used against a learned/provider-model ceiling
    // (that ceiling is not this account's remaining budget, and a
    // floor is not a ceiling). Only a reported remaining may pair
    // with a reported limit to give a percent.
    let remaining = finiteOrNull(w.remaining);
    const remainingReported = remaining != null;
    if (remaining != null) remaining = Math.max(0, remaining);
    let pct = finiteOrNull(w.remainingPercent);
    if (pct == null && limit && remainingReported) pct = remaining / limit * 100;
    if (pct != null) pct = Math.min(100, Math.max(0, pct));
    const limitLower = finiteOrNull(w.limitLower);
    const limitUpper = finiteOrNull(w.limitUpper);
    // A floor is keyed by shape, not by the learned flag: backend
    // floor-only windows arrive learned=false/source=observed with
    // limitLower set and no ceiling (limit and limitUpper both null).
    const floorOnly = limitLower != null && limit == null && limitUpper == null;
    if (floorOnly) { pct = null; remaining = null; }
    const learned = floorOnly || !!w.learned || w.source === 'learned' || w.kind === 'learned';
    const NAME_KIND = { rps: 'per second', tps: 'per second', rpm: 'per minute',
      tpm: 'per minute', rph: 'per hour', tph: 'per hour', rpd: 'daily',
      tpd: 'daily', rpw: 'weekly', tpw: 'weekly', rp_month: 'monthly',
      tp_month: 'monthly' };
    return { name: w.name || '',
      kind: (w.kind === 'learned' || w.kind === 'observed')
        ? (NAME_KIND[w.name] || 'window') : (w.kind || 'window'),
      unit: w.unit || '',
      used, limit, remaining, pct, resetsAtMs: finiteOrNull(w.resetsAtMs || w.resetAtMs),
      status: w.status || '', source: w.source || source, sharedKey: w.sharedKey || null,
      estimated: !!w.estimated || learned, learned, floorOnly, remainingReported,
      limitScope: w.limitScope || null, usedScope: w.usedScope || null,
      intervalScope: w.intervalScope || null,
      limitLower, limitUpper,
      confidence: finiteOrNull(w.confidence), samples: finiteOrNull(w.samples) };
  }

  function windowSource(a) {
    // Plain labels, never raw fetcher/probe ids: an upstream reading
    // is an upstream reading whichever fetcher produced it.
    if (a.upstreamReading) return 'upstream reading';
    const raw = String(a.source || a.groupSource || 'upstream');
    if (raw === 'upstream') return 'upstream';
    if (raw === 'local') return 'local';
    if (raw === 'error' || raw === 'unknown') return raw === 'error' ? 'upstream (read failed)' : 'upstream (no reading)';
    if (raw === 'header' || raw === 'headers' || raw === 'x-ratelimit'
      || raw === 'anthropic-ratelimit') return 'upstream headers';
    if (raw === 'learned') return 'learned estimate';
    return raw;
  }
  const isUpstreamSource = (src) => /^upstream/.test(String(src || ''));

  function addWindows(row, wins, source) {
    const keyOf = (w) => [w.name || '', w.kind, w.unit].join('\u0000');
    for (const raw of (Array.isArray(wins) ? wins : [])) {
      if (!raw || typeof raw !== 'object') continue;
      const w = normWindow(raw, source);
      const key = keyOf(w);
      // A floor dedupes against an upstream reading of the same
      // dimension (kind+unit) even when names differ (rpd vs daily):
      // one budget, contract fields merge into the numeric row.
      const at = row.windows.findIndex((x) => keyOf(x) === key
        || (w.floorOnly && x.limit != null && x.kind === w.kind && x.unit === w.unit)
        || (x.floorOnly && w.limit != null && x.kind === w.kind && x.unit === w.unit));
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
      // Learned contract fields survive whichever source wins the row.
      for (const f of ['limitLower', 'limitUpper', 'confidence', 'samples',
        'limitScope', 'usedScope', 'intervalScope']) {
        if (row.windows[at][f] == null && w[f] != null) row.windows[at][f] = w[f];
      }
      const merged = row.windows[at];
      merged.floorOnly = merged.limitLower != null && merged.limit == null
        && merged.limitUpper == null;
      if (merged.floorOnly) { merged.learned = true; merged.estimated = true; }
      else if (w.learned && merged.limit == null) merged.learned = true;
    }
    row.windows.sort((a, b) => slowOf(a.kind) - slowOf(b.kind)
      || (a.name || '').localeCompare(b.name || '')
      || a.unit.localeCompare(b.unit) || a.source.localeCompare(b.source));
  }

  function rowHealth(row) {
    // Disabled / no-credential / not-connected accounts cannot route:
    // they are excluded from severity entirely — no critical/healthy
    // chip from a stale window, no severity-filter match, no worst-%
    // driving the tile. Their own chip says why.
    if (!rowEligible(row) || row.severity === 'disabled') {
      row.worst = null;
      row.health = 'disabled';
      return row.health;
    }
    // B seam: unavailable = cannot route now (cooldown/no reading
    // basis) — backend verdict stands, pct never upgrades it.
    if (row.severity === 'unavailable') {
      row.health = 'unavailable';
      return row.health;
    }
    // Learned windows are estimates with possibly no ceiling: they
    // never mint critical/warning/healthy on their own.
    const pcts = row.windows.filter((w) => !w.learned && windowCurrent(w)).map((w) => w.pct != null ? w.pct
      : w.remaining === 0 ? 0 : null).filter((v) => v != null);
    row.worst = pcts.length ? Math.min(...pcts) : null;
    let sev = row.severity && row.severity !== 'unknown' ? row.severity : null;
    // A cutoff-only "healthy" with no cutoff set and no window is no basis.
    // A balance reading is a basis: balance-only providers are not
    // "unknown" just because they report no windows.
    const bal = row.balance != null ? Number(row.balance)
      : row.sharedBalance != null ? Number(row.sharedBalance) : null;
    if (sev === 'healthy' && !row.windows.some(windowCurrent) && !(Number(row.cutoff) > 0)
      && !(bal != null && Number.isFinite(bal))) sev = null;
    if (!sev && bal != null && Number.isFinite(bal)) {
      sev = bal <= 0 ? 'critical' : 'healthy';
    }
    const fromPct = row.worst == null ? null
      : row.worst <= 10 ? 'critical' : row.worst <= 25 ? 'warning' : 'healthy';
    if (fromPct && (!sev || SEV_ORDER[fromPct] < SEV_ORDER[sev])) sev = fromPct;
    if (row.verdict && row.verdict.indexOf('exhausted') === 0) sev = 'critical';
    // Temporarily unroutable is a warning even when the windows look
    // healthy: circuit cooldown, a learned/header cooldown
    // (learned-cooling) and concurrency-full (busy) all park the
    // account. Chip and severity filter read health, so both follow.
    const parked = ['cooldown', 'learned-cooling', 'busy'].includes(row.providerVerdict)
      || ['cooldown', 'learned-cooling', 'busy'].includes(row.verdict)
      || Number(row.cooldownMs) > 0;
    if (parked && (!sev || sev === 'healthy')) sev = 'warning';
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
      Object.assign(row, { severity: a.severity, tier: a.tier || row.tier,
        quotaStatus: typeof a.quotaStatus === 'string' ? a.quotaStatus : row.quotaStatus,
        concurrent: a.concurrent,
        cooldownMs: a.cooldownMs, format: a.format, authKind: a.authKind,
        hasKey: a.hasKey, enabled: a.enabled, note: a.note, providerVerdict: a.verdict || row.providerVerdict,
        overrideBalance: a.balance, currency: a.currency || row.currency, cutoff: Number(a.cutoff) || 0,
        statedRemaining: Array.isArray(a.statedRemaining) ? a.statedRemaining : row.statedRemaining,
        cooldownReason: a.cooldownReason || row.cooldownReason,
        balanceScope: a.balanceScope || row.balanceScope,
        sharedAccountCount: a.sharedAccountCount != null ? a.sharedAccountCount : row.sharedAccountCount,
        comboUsage: a.comboUsage || row.comboUsage,
        quotaAvailable: a.quotaAvailable != null ? a.quotaAvailable : row.quotaAvailable });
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
        const trusted = (!!Number(r.anchorFetchedAtMs)
            || (r.localOnly && !!r.estimatedFresh))
          && (r.estimatedRemainingToday == null || !!r.estimatedFresh);
        const shared = (r.credential && connsByCredential.get(r.credential)) || null;
        upstream.push({ accounts: shared && shared.length
            ? shared.slice()
            : [{ account: r.connectionName || r.connectionId,
                connectionId: r.connectionId, provider: r.provider }],
          providers: [r.provider].filter(Boolean), probe: r.fetcher || 'upstream',
          upstreamReading: true, credential: r.credential || null,
          source: 'upstream', fetchedAtMs: r.fetchedAtMs,
          error: !trusted ? (r.error || 'no trusted reading (anchor over 6h old)')
            : (r.localOnly ? (r.error || r.note || null) : null),
          windows: trusted ? [{ kind: 'daily', unit: r.unit || 'units', estimated: true,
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
        source: 'subscription' + (gated0 > 0 ? ' · gated ' + Math.ceil(gated0 / 60000) + ' min' : ''),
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
    const balanceCredOwner = new Map();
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
      // Key-info style rows carry flat fields beside windows[]
      // (freeRequests, limit/limitRemaining). Synthesize only the
      // budget windows[] did not already report.
      const rawWins = (Array.isArray(a.windows) ? a.windows : []).slice();
      const hasRaw = (pred) => rawWins.some((w) => w && pred(w));
      if (a.freeRequests && typeof a.freeRequests === 'object'
          && !hasRaw((w) => w.unit === 'requests'
            && (w.kind === 'daily' || /free/.test(String(w.name || ''))))) {
        rawWins.push({ kind: 'daily', unit: 'requests', name: 'free models',
          used: a.freeRequests.used, limit: a.freeRequests.limit,
          remaining: a.freeRequests.remaining });
      }
      if ((a.limit != null || a.limitRemaining != null)
          && !hasRaw((w) => ['usd', 'credits', 'credit']
            .includes(String(w.unit || '').toLowerCase()))) {
        const capLim = finiteOrNull(a.limit);
        const capRem = finiteOrNull(a.limitRemaining);
        rawWins.push({ kind: String(a.limitReset || 'cap'),
          unit: String(a.currency || 'usd').toLowerCase(), name: 'key limit',
          limit: capLim, remaining: capRem,
          used: capLim != null && capRem != null
            ? Math.max(0, capLim - capRem) : null });
      }
      // One credential is one quota even when it arrives as separate
      // rows: sharedKey by credential makes the combined sum count
      // it once while every account row still shows it.
      const wins = rawWins.map((w) => (shared || a.credential)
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
        if (a.isFreeTier != null) row.isFreeTier = !!a.isFreeTier;
        if (a.balance != null) {
          // Sum-owner gets balance; other rows on the same credential
          // get sharedBalance for display only, so the provider sum
          // counts the money once. The owner must be an account that
          // can spend it: a disabled/keyless owner would drop shared
          // money from the sum while an enabled sibling can use it,
          // so ownership moves to an eligible row when one appears.
          const owner = rows.find(rowEligible) || rows[0];
          const prevOwner = a.credential
            ? balanceCredOwner.get(a.credential) : null;
          if (row === owner && !prevOwner) {
            row.balance = a.balance;
            if (a.credential) balanceCredOwner.set(a.credential, row);
          } else if (row === owner && prevOwner && prevOwner !== row
              && !rowEligible(prevOwner) && rowEligible(row)) {
            prevOwner.sharedBalance = prevOwner.balance;
            delete prevOwner.balance;
            row.balance = a.balance;
            balanceCredOwner.set(a.credential, row);
          } else row.sharedBalance = a.balance;
        }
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

    // B seam: learnedReadings are provider-level header readings
    // (floor-only = observed here, not unknown); unknownProviders
    // lists only providers where nothing is known. Attach readings
    // to the provider group for display — never as a fake account,
    // and never summed per account.
    const up = d.upstreamQuota || {};
    for (const lr of (Array.isArray(up.learnedReadings) ? up.learnedReadings : [])) {
      if (!lr || !lr.provider) continue;
      const g = groupOf(lr.provider);
      g.learnedWindows = (Array.isArray(lr.windows) ? lr.windows : [])
        .filter((w) => w && typeof w === 'object')
        .map((w) => normWindow(w, lr.source || 'learned'));
      g.learnedSource = lr.source || 'learned';
      if (!g.rows.length) {
        // Provider with a reading but no account row: one clearly
        // labelled provider-level row, synthetic for counting so the
        // account denominator stays honest.
        g.rows.push({ provider: lr.provider, name: lr.provider,
          connectionId: null, aliases: [], otherProviders: [],
          sources: [lr.source || 'learned'], windows: [],
          synthetic: true, providerLevel: true });
      }
    }
    const unknownSet = new Set((Array.isArray(up.unknownProviders)
      ? up.unknownProviders : []).map((u) => u && u.provider).filter(Boolean));
    for (const g of groups.values()) {
      g.nothingKnown = unknownSet.has(g.provider)
        && !(g.learnedWindows && g.learnedWindows.length)
        && !g.rows.some((r) => r.windows.length || r.balance != null);
    }

    const list = [...groups.values()].filter((g) => g.rows.length);
    for (const g of list) {
      g.counts = { critical: 0, warning: 0, healthy: 0, unknown: 0 };
      g.flight = 0; g.cooling = 0; g.maxCooldown = 0; g.flightKnown = false;
      const combined = new Map();
      const combinedShared = new Set();
      for (const row of g.rows) {
        const h = rowHealth(row);
        if (!acctExcluded(row)) g.counts[h]++;
        if (row.concurrent != null) { g.flightKnown = true; g.flight += Number(row.concurrent) || 0; }
        if (Number(row.cooldownMs) > 0) {
          g.cooling++;
          g.maxCooldown = Math.max(g.maxCooldown, Number(row.cooldownMs));
        }
        // Disabled/keyless windows are not spendable capacity; a
        // shared credential still sums once via its eligible rows.
        if (!rowEligible(row)) continue;
        for (const w of row.windows.filter(windowCurrent)) {
          // Free and paid never sum together: the bucket is part of the
          // combined key, so a free lane and a paid balance/window on the
          // same provider stay separate lines. Bucket is per window,
          // not per account: one key can carry a free daily allowance
          // and a paid USD cap at once, and the account tier alone
          // would file both under the same word.
          const wName = String(w.name || '').toLowerCase();
          const bucket = /^free lane/.test(w.source) || /free/.test(wName)
              || (row.isFreeTier && w.kind === 'daily' && w.unit === 'requests')
            ? 'free'
            : ['usd', 'credits', 'credit'].includes(String(w.unit).toLowerCase())
              || /paid|credit|balance|key limit/.test(wName) ? 'paid'
            : row.tier === 'free' ? 'free'
            : row.tier === 'paid' ? 'paid' : '';
          const floorOnly = w.limitLower != null && w.limit == null && w.limitUpper == null;
          // Window kind is part of the floor key: a per-minute floor
          // and a daily floor (both requests, both floor-only) are
          // different dimensions and must stay separate lines, never
          // min/max-merged under whichever kind inserted first. Kind
          // is canonical by here (normWindow maps rpm->per minute,
          // rpd->daily), so same-dimension floors still combine.
          const key = floorOnly
            ? [bucket, 'learned-floor', w.kind, w.unit].join('\u0000')
            : [bucket, w.name || '', w.kind, w.unit, w.source].join('\u0000');
          // Shared-credential window shown on several rows: count the
          // accounts, sum the numbers once.
          const sharedSeen = w.sharedKey && combinedShared.has(w.sharedKey);
          if (w.sharedKey) combinedShared.add(w.sharedKey);
          if (!combined.has(key)) {
            combined.set(key, { name: w.name || '', kind: w.kind, unit: w.unit,
              source: w.source, bucket, used: 0, limit: 0, remaining: 0, numeric: 0,
              estimated: 0, pcts: [], accounts: 0, lowest: null, earliestReset: null });
          }
          const c = combined.get(key);
          c.accounts++;
          if (floorOnly) {
            c.learnedFloor = c.learnedFloor == null ? w.limitLower
              : Math.min(c.learnedFloor, w.limitLower);
            c.floorAccounts = (c.floorAccounts || 0) + 1;
            if (w.confidence != null) {
              c.floorConfidence = c.floorConfidence == null ? w.confidence
                : Math.min(c.floorConfidence, w.confidence);
            }
            if (w.used != null) c.floorUsed = Math.max(c.floorUsed || 0, w.used);
            c.learned = true;
            continue;
          }
          if (w.learned) c.learned = true;
          if (sharedSeen) { c.sharedAccounts = (c.sharedAccounts || 1) + 1; continue; }
          // Reported ceiling with no reported remaining: the ceiling
          // is provider/model-scoped, so summing it per account
          // invents budget. Keep the binding (smallest) ceiling and
          // sum only account-scoped used, once per account.
          if (w.limit != null && w.remaining == null && w.pct == null) {
            c.ceiling = c.ceiling == null ? w.limit : Math.min(c.ceiling, w.limit);
            c.ceilingAccounts = (c.ceilingAccounts || 0) + 1;
            if (w.used != null && w.usedScope !== 'provider') {
              c.ceilingUsed = (c.ceilingUsed || 0) + w.used;
              c.ceilingUsedKnown = true;
            } else if (w.used != null) {
              c.ceilingUsed = Math.max(c.ceilingUsed || 0, w.used);
              c.ceilingUsedKnown = true;
            }
            if (w.confidence != null) {
              c.ceilingConfidence = c.ceilingConfidence == null
                ? w.confidence : Math.min(c.ceilingConfidence, w.confidence);
            }
            continue;
          }
          if (w.sharedKey) c.sharedAccounts = c.sharedAccounts || 1;
          if (w.pct != null) {
            c.lowest = c.lowest == null ? w.pct : Math.min(c.lowest, w.pct);
          }
          // Remaining + limit is numeric even when used was not
          // reported (a USD cap reports remaining, not spend); used
          // derives from the two. Remaining alone (zero included)
          // still sums — it is a reading, not a missing window.
          if (w.remaining != null && w.limit != null) {
            c.numeric++;
            if (w.estimated) c.estimated++;
            c.used += w.used != null ? w.used : Math.max(0, w.limit - w.remaining);
            c.limit += w.limit;
            c.remaining += w.remaining;
          } else if (w.remaining != null) {
            c.remOnly = (c.remOnly || 0) + w.remaining;
            c.remOnlyCount = (c.remOnlyCount || 0) + 1;
            if (w.estimated) c.estimated++;
          } else if (w.limit != null) {
            c.unknownNums = (c.unknownNums || 0) + 1;
            c.unknownLimit = (c.unknownLimit || 0) + w.limit;
          }
          else if (w.pct != null) c.pcts.push(w.pct);
          const reset = Number(w.resetsAtMs) || 0;
          if (reset > Date.now() && (!c.earliestReset || reset < c.earliestReset)) {
            c.earliestReset = reset;
          }
        }
      }
      g.combined = [...combined.values()].sort((a, b) =>
        slowOf(a.kind) - slowOf(b.kind)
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

  // ── one line per limit ───────────────────────────────────────────────────
  // A line is {label, sub, left, tail, pct, tone, est, order, bucket}.
  // left is the bold number (null renders a dash); pct is % left or null
  // for unknown — a hatched bar and a dash, never 0%.
  const KIND_LABEL = { monthly: 'Monthly', weekly: 'Weekly', daily: 'Daily',
    rolling: 'Rolling window', 'per hour': 'Hourly', 'per minute': 'Per minute',
    'per second': 'Per second', window: 'Window' };
  const NAME_CODES = new Set(['rps', 'tps', 'rpm', 'tpm', 'rph', 'tph',
    'rpd', 'tpd', 'rpw', 'tpw', 'rp_month', 'tp_month']);

  function sourcePlain(source) {
    const raw = String(source || '');
    if (raw === 'upstream reading') return 'upstream';
    if (raw === 'observed') return 'learned';
    if (raw === 'upstream (no reading)') return 'upstream · no reading';
    if (raw === 'upstream (read failed)') return 'upstream · read failed';
    return raw;
  }

  function windowLabel(kind, name, unit) {
    if (name === 'free models') return 'Free requests today';
    if (name === 'key limit') return 'Key limit';
    if (name && !NAME_CODES.has(name) && name !== kind) {
      return name.charAt(0).toUpperCase() + name.slice(1);
    }
    const base = KIND_LABEL[kind] || kind;
    const pace = kind === 'per minute' || kind === 'per second';
    return unit && !pace && kind !== 'rolling' ? base + ' ' + unit : base;
  }

  function lineHtml(line) {
    const pct = line.pct == null ? null : Math.min(100, Math.max(0, line.pct));
    const tone = line.tone || toneOf(pct);
    const barCls = pct == null ? 'unknown' : (line.est ? 'est' : tone);
    const width = pct == null ? 100 : pct;
    return `<div class="pq-row">
      <div class="pq-label">${esc(line.label)}${line.sub ? `<small>${esc(line.sub)}</small>` : ''}</div>
      <div class="pq-nums">${line.left == null ? '—' : esc((line.est ? '≈' : '') + line.left)}${line.tail ? ` <span>${esc(line.tail)}</span>` : ''}</div>
      <span class="pq-bar ${barCls}" aria-hidden="true"><span style="width:${width}%"></span></span>
      <div class="pq-pct ${tone}">${pct == null ? '—' : Math.round(pct) + '%'}<small>${pct == null ? 'UNKNOWN' : 'LEFT'}</small></div>
    </div>`;
  }

  const isMoneyUnit = (unit, name) => ['usd', 'credits', 'credit']
    .includes(String(unit || '').toLowerCase())
    || (/^[a-z]{3}$/i.test(String(unit || '')) && name === 'key limit');
  const fmtUnit = (v, unit, name) => isMoneyUnit(unit, name)
    ? fmtMoney(v, unit) : fmtNum(v);

  function combinedLine(c, g) {
    const numeric = c.numeric > 0;
    const remOnly = c.remOnlyCount > 0;
    const pct = numeric && !remOnly
      ? (c.limit ? c.remaining / c.limit * 100 : null)
      : (!numeric && c.pcts.length ? Math.min(...c.pcts) : null); // lowest, never an average that hides an empty account
    const est = c.estimated > 0;
    const reset = resetNote(c.kind, c.earliestReset);
    const pace = c.kind === 'per minute' || c.kind === 'per second';
    const summed = c.numeric + (c.remOnlyCount || 0);
    const sub = [est ? '≈ estimate' : null, sourcePlain(c.source),
      pace && c.unit ? c.unit : null,
      summed > 1 ? 'sum of ' + summed : null,
      c.sharedAccounts > 1 ? 'shared credential' : null]
      .filter(Boolean).join(' · ');
    let noReading = c.accounts - Math.max(0, (c.sharedAccounts || 1) - 1)
      - summed - c.pcts.length - (c.unknownNums || 0) - (c.floorAccounts || 0)
      - (c.ceilingAccounts || 0);
    // Upstream readings name only reporting accounts; the rest of the
    // provider is no-reading, not zero (Cloudflare: 6 of 30 reporting).
    if (g && c.source === 'upstream reading') {
      noReading += Math.max(0, g.rows.filter((r) => !r.synthetic && rowEligible(r)).length - c.accounts);
    }
    const notes = [
      c.accounts > 1 && c.lowest != null && numeric && Math.round(c.lowest) !== Math.round(pct ?? -1)
        ? 'lowest ' + Math.round(c.lowest) + '%' : null,
      c.pcts.length && numeric ? '+' + c.pcts.length + ' percent-only' : null,
      c.unknownNums ? c.unknownNums + ' usage unknown, not summed' : null,
      c.ceiling != null && (numeric || remOnly || c.pcts.length)
        ? 'upstream ceiling ' + fmtUnit(c.ceiling, c.unit, c.name) + ' also reported' : null,
      noReading > 0 ? '+' + noReading + ' no reading, not counted as 0' : null,
      reset ? (c.accounts > 1 && c.earliestReset ? 'earliest ' : '') + reset : null,
    ].filter(Boolean).join(' · ');
    let left = null; let tail;
    const unitTail = isMoneyUnit(c.unit, c.name) ? '' : c.unit ? ' ' + c.unit : '';
    if (c.ceiling != null && !numeric && !remOnly && !c.pcts.length) {
      left = c.ceilingUsedKnown ? fmtUnit(c.ceilingUsed, c.unit, c.name) : null;
      tail = '/ ' + fmtUnit(c.ceiling, c.unit, c.name) + unitTail
        + ' used · ceiling reported upstream · remaining not reported'
        + (c.ceilingAccounts > 1 ? ' · ceiling not summed across ' + c.ceilingAccounts + ' accounts' : '')
        + (c.ceilingConfidence != null ? ' · ' + Math.round(c.ceilingConfidence * 100) + '% confidence' : '')
        + (notes ? ' · ' + notes : '');
    } else if (c.learnedFloor != null && !numeric && !remOnly && !c.pcts.length) {
      left = '≥' + fmtUnit(c.learnedFloor, c.unit, c.name);
      tail = 'learned' + unitTail + ' · no ceiling known'
        + (c.floorUsed != null ? ' · ' + fmtUnit(c.floorUsed, c.unit, c.name) + ' used' : '')
        + (c.floorConfidence != null ? ' · ' + Math.round(c.floorConfidence * 100) + '% confidence' : '')
        + (c.floorAccounts > 1 ? ' · ' + c.floorAccounts + ' accounts, floor not summed' : '')
        + (notes ? ' · ' + notes : '');
    } else if (numeric || remOnly) {
      left = fmtUnit(c.remaining + (c.remOnly || 0), c.unit, c.name);
      tail = (numeric && !remOnly
        ? '/ ' + fmtUnit(c.limit, c.unit, c.name) + unitTail + ' left'
        : numeric
          ? (unitTail.trim() ? unitTail.trim() + ' ' : '')
            + 'left · capped total ' + fmtUnit(c.limit, c.unit, c.name) + unitTail
          : unitTail.trim() ? unitTail.trim() + ' left · no total reported'
          : 'left · no total reported')
        + (notes ? ' · ' + notes : '');
    } else if (c.pcts.length) {
      tail = 'percent only' + (c.pcts.length > 1 ? ' · lowest of ' + c.pcts.length + ' accounts' : '')
        + (notes ? ' · ' + notes : '');
    } else {
      tail = (c.unknownNums
        ? 'usage unknown · limit ' + fmtUnit(c.unknownLimit || 0, c.unit, c.name) + unitTail
        : 'no reading') + (notes ? ' · ' + notes : '');
    }
    return { label: windowLabel(c.kind, c.name, c.unit), sub, left, tail, pct,
      tone: toneOf(pct),
      est, order: slowOf(c.kind), bucket: c.bucket || '' };
  }

  const fmtMoney = (v, currency) => {
    const cur = String(currency || '').toUpperCase();
    const amt = (Number(v) || 0).toLocaleString('en-US',
      { minimumFractionDigits: 2, maximumFractionDigits: 2 });
    return cur === 'USD' || !cur ? '$' + amt : amt + ' ' + cur;
  };

  // A money cap window already shows the balance beside it (balance
  // is the cap's remaining): showing both doubles the same money.
  const rowCapCovers = (r, cur) => r.windows.some((w) => windowCurrent(w) && isMoneyUnit(w.unit, w.name)
    && (String(w.unit).toUpperCase() === cur
      || (['CREDITS', 'CREDIT'].includes(String(w.unit).toUpperCase())
        && cur === 'USD')));

  // Every limit line for a provider card / drawer sum, slow first.
  // Balances are their own lines and never merge with free windows.
  function limitLines(g) {
    const lines = g.combined.map((c) => combinedLine(c, g));
    // Provider-level learned/observed readings (learnedReadings)
    // that no account row already shows: render ceiling/floor as-is.
    for (const w of (g.learnedWindows || [])) {
      const covered = g.combined.some((c) => c.kind === w.kind && c.unit === w.unit
        && (c.ceiling != null || c.learnedFloor != null || c.numeric > 0 || c.pcts.length));
      if (covered) continue;
      const line = acctLine(w);
      line.sub = [line.sub, 'provider-level'].filter(Boolean).join(' · ');
      lines.push(line);
    }
    // Your per-minute cutoff, unless the local per-minute window already
    // shows the same cap (the cutoff is that window's limit).
    const hasLocalPace = g.combined.some((c) => c.kind === 'per minute'
      && c.unit === 'requests' && c.source === 'local');
    if (g.cutoff > 0 && !hasLocalPace) {
      const left = Math.max(0, g.cutoff - g.hits);
      lines.push({ label: 'Local cutoff',
        sub: 'your limit · requests in the last minute · ' + g.cutoffAccounts + ' account'
          + (g.cutoffAccounts === 1 ? '' : 's') + ' · ' + fmtNum(g.cutoffPerAccount) + '/account',
        left: fmtNum(left),
        tail: '/ ' + fmtNum(g.cutoff) + ' requests before cutoff · ' + fmtNum(g.hits) + ' used in the last minute',
        pct: g.cutoff ? left / g.cutoff * 100 : null,
        order: SLOW_ORDER['per minute'], bucket: '' });
    }
    // Upstream balances, summed per currency across reporting accounts.
    const balances = new Map();
    let balanceRows = 0;
    for (const r of g.rows) {
      if (!rowEligible(r)) continue;
      if (r.balance == null || !Number.isFinite(Number(r.balance))) continue;
      const cur = String(r.currency || 'USD').toUpperCase();
      if (rowCapCovers(r, cur)) continue;
      balances.set(cur, (balances.get(cur) || 0) + Number(r.balance));
      balanceRows++;
    }
    const tier = (g.rows.find((r) => rowEligible(r)
      && (r.tier === 'free' || r.tier === 'paid')) || {}).tier || '';
    for (const [cur, total] of balances) {
      lines.push({ label: 'Balance', sub: 'reporting · no total',
        left: fmtMoney(total, cur),
        tail: 'left' + (balanceRows > 1 ? ' · sum of ' + balanceRows + ' accounts' : ''),
        pct: null, order: 35, bucket: tier === 'free' ? 'free' : 'paid', balance: true });
    }
    const manualRow = g.rows.find((r) => rowEligible(r)
      && (r.manualBalance != null ? r.manualBalance : r.overrideBalance) != null);
    const manualVal = manualRow
      ? Number(manualRow.manualBalance != null ? manualRow.manualBalance : manualRow.overrideBalance) : null;
    const upstreamTotal = [...balances.values()].reduce((a, b) => a + b, 0)
      + g.combined.filter((c) => isMoneyUnit(c.unit, c.name))
        .reduce((a, c) => a + c.remaining + (c.remOnly || 0), 0);
    const hasUpstreamMoney = balances.size > 0
      || g.combined.some((c) => isMoneyUnit(c.unit, c.name));
    if (manualVal != null && Number.isFinite(manualVal)
        && (!hasUpstreamMoney || manualVal !== upstreamTotal)) {
      lines.push({ label: 'Manual balance', sub: 'set by you · no total',
        left: fmtMoney(manualVal, manualRow.currency), tail: 'left',
        pct: null, order: 36, bucket: tier === 'free' ? 'free' : 'paid', balance: true });
    }
    if (balances.size) {
      const unknownBal = g.rows.filter((r) => rowEligible(r) && r.balance == null
        && r.sharedBalance == null && !r.windows.length && !r.synthetic).length;
      if (unknownBal) {
        lines.push({ label: 'Balance unknown', sub: 'no reading',
          left: null, tail: unknownBal + ' account' + (unknownBal === 1 ? '' : 's') + ', not $0',
          pct: null, order: 37, bucket: tier === 'free' ? 'free' : 'paid', balance: true });
      }
    }
    // Free is always named; Paid is named when free is also on the card,
    // so the split is explicit exactly where it could be confused.
    const buckets = new Set(lines.map((l) => l.bucket).filter(Boolean));
    if (buckets.has('free')) {
      for (const l of lines) {
        if (!l.bucket) continue;
        const word = l.bucket === 'free' ? 'Free' : 'Paid';
        if (l.balance && l.label === 'Balance') l.label = word + ' credits';
        else if (!l.label.toLowerCase().startsWith(word.toLowerCase())) {
          l.label = word + ' ' + l.label.charAt(0).toLowerCase() + l.label.slice(1);
        }
      }
    }
    lines.sort((a, b) => a.order - b.order
      || (a.bucket === 'free' ? 0 : 1) - (b.bucket === 'free' ? 0 : 1)
      || ((a.pct ?? 101) - (b.pct ?? 101)) || a.label.localeCompare(b.label));
    return lines;
  }

  function rowsHtml(g, cap) {
    const lines = limitLines(g);
    if (!lines.length) {
      return '<div class="pq-rows">' + lineHtml({ label: 'Quota', sub: 'no reading',
        left: null, tail: 'no reading yet', pct: null, order: 0, bucket: '' }) + '</div>';
    }
    const shown = cap ? lines.slice(0, cap) : lines;
    const hidden = lines.length - shown.length;
    return '<div class="pq-rows">' + shown.map(lineHtml).join('')
      + (hidden > 0
        ? `<div class="pq-row"><div class="pq-label">+${hidden} more limit${hidden === 1 ? '' : 's'}<small>in Accounts</small></div><div></div><div></div><div></div></div>`
        : '')
      + '</div>';
  }

  function acctLine(w) {
    const reset = resetNote(w.kind, w.resetsAtMs);
    const pace = w.kind === 'per minute' || w.kind === 'per second';
    const sub = [w.estimated ? '≈ estimate' : null, sourcePlain(w.source),
      pace && w.unit ? w.unit : null, w.status || null].filter(Boolean).join(' · ');
    let left = null; let tail;
    const unitTail = isMoneyUnit(w.unit, w.name) ? '' : w.unit ? ' ' + w.unit : '';
    if (w.limitLower != null && w.limit == null && w.limitUpper == null) {
      left = '≥' + fmtUnit(w.limitLower, w.unit, w.name);
      tail = 'learned' + unitTail + ' · no ceiling known'
        + (w.used != null ? ' · ' + fmtUnit(w.used, w.unit, w.name) + ' used' : '')
        + (w.confidence != null ? ' · ' + Math.round(w.confidence * 100) + '% confidence' : '')
        + (reset ? ' · ' + reset : '');
    } else if (w.limit != null && w.remaining != null) {
      left = fmtUnit(w.remaining, w.unit, w.name);
      tail = '/ ' + fmtUnit(w.limit, w.unit, w.name) + unitTail + ' left'
        + (w.used != null ? ' · ' + fmtUnit(w.used, w.unit, w.name) + ' used' : '')
        + (reset ? ' · ' + reset : '');
    } else if (w.limit != null && w.used != null) {
      // Real upstream ceiling, remaining not reported: show used
      // against the ceiling, never a derived remaining/percent.
      left = fmtUnit(w.used, w.unit, w.name);
      tail = '/ ' + fmtUnit(w.limit, w.unit, w.name) + unitTail
        + ' used · ceiling reported upstream · remaining not reported'
        + (w.limitLower != null && w.limitLower !== w.limit
          ? ' · floor ≥' + fmtUnit(w.limitLower, w.unit, w.name) : '')
        + (w.confidence != null ? ' · ' + Math.round(w.confidence * 100) + '% confidence' : '')
        + (reset ? ' · ' + reset : '');
    } else if (w.remaining != null) {
      left = fmtUnit(w.remaining, w.unit, w.name);
      tail = (unitTail.trim() ? unitTail.trim() + ' ' : '')
        + 'left · no total reported' + (reset ? ' · ' + reset : '');
    } else if (w.pct != null) {
      tail = 'percent only' + (reset ? ' · ' + reset : '');
    } else if (w.limit != null) {
      tail = 'usage unknown · ceiling ' + fmtUnit(w.limit, w.unit, w.name) + unitTail + ' · remaining not reported'
        + (reset ? ' · ' + reset : '');
    } else {
      tail = 'no reading' + (reset ? ' · ' + reset : '');
    }
    return { label: windowLabel(w.kind, w.name, w.unit), sub, left, tail,
      pct: w.pct, est: !!w.estimated, order: slowOf(w.kind), bucket: '' };
  }

  const acctReporting = (r) => r.windows.length > 0 || r.balance != null
    || (Array.isArray(r.statedRemaining) && r.statedRemaining.length > 0)
    || r.sharedBalance != null
    || r.manualBalance != null || r.overrideBalance != null;

  function acctRowHtml(r) {
    const meta = [r.format, r.authKind, r.sources.join(', ') || null,
      r.fetchedAtMs ? 'read ' + relTime(r.fetchedAtMs) : null,
      r.aliases.length ? 'also ' + r.aliases.join(', ') : null,
      r.otherProviders.length ? 'also under ' + r.otherProviders.join(', ') : null,
      Number(r.concurrent) > 0 ? r.concurrent + ' in flight' : null,
      Number(r.cooldownMs) > 0 ? 'cooling ' + Math.round(r.cooldownMs / 1000) + 's' + (r.cooldownReason ? ' (' + r.cooldownReason + ')' : '') : (r.cooldownReason ? 'cooling (' + r.cooldownReason + ')' : null),
      (() => {
        const v = r.verdict && r.verdict !== 'allowed' ? r.verdict
          : ['busy', 'learned-cooling', 'cooldown'].includes(r.providerVerdict)
            ? r.providerVerdict : null;
        if (!v) return null;
        const plain = { 'learned-cooling': 'cooling (learned limit)',
          busy: 'busy (concurrency full)', cooldown: 'cooling' }[v] || v;
        return plain + (Number(r.retryAfterMs) > 0
          ? ' · retry ' + Math.ceil(r.retryAfterMs / 1000) + 's' : '');
      })(),
      r.hasKey === false ? 'no key' : null,
      r.enabled === false ? 'disabled' : null,
      r.note || null].filter(Boolean).join(' · ');
    const lines = r.windows.filter(windowCurrent).map(acctLine);
    const balShown = r.balance != null ? r.balance : r.sharedBalance;
    if (balShown != null && Number.isFinite(Number(balShown))
        && !rowCapCovers(r, String(r.currency || 'USD').toUpperCase())) {
      lines.push({ label: 'Balance',
        sub: r.balanceScope === 'provider'
          ? 'shared across ' + (Number(r.sharedAccountCount) > 1 ? r.sharedAccountCount + ' accounts' : 'accounts') + ' · counted once'
          : r.balance != null ? 'reporting · no total' : 'shared credential · no total',
        left: fmtMoney(balShown, r.currency), tail: 'left', pct: null, order: 35, bucket: '' });
    }
    const manualVal = r.manualBalance != null ? r.manualBalance : r.overrideBalance;
    const capRem = r.windows.find((w) => windowCurrent(w) && isMoneyUnit(w.unit, w.name)
      && w.remaining != null);
    if (manualVal != null && manualVal !== balShown
        && (!capRem || Number(manualVal) !== capRem.remaining)) {
      lines.push({ label: 'Manual balance', sub: 'set by you',
        left: fmtMoney(manualVal, r.currency), tail: 'left', pct: null, order: 36, bucket: '' });
    }
    // Provider-stated remaining (fraction left per model/dimension,
    // tightest first from the backend) — a stated fraction, never
    // converted into invented absolute numbers.
    for (const sr of (Array.isArray(r.statedRemaining) ? r.statedRemaining : [])) {
      if (!sr || sr.fraction == null || !Number.isFinite(Number(sr.fraction))) continue;
      const pct = Math.min(100, Math.max(0, Math.round(Number(sr.fraction) * 100)));
      const until = Number(sr.expiresAtMs) > Date.now()
        ? ' · stated until ' + new Date(Number(sr.expiresAtMs)).toLocaleTimeString() : '';
      lines.push({ label: sr.model || 'Model', sub: 'provider stated'
          + (sr.dimension ? ' · ' + sr.dimension : ''),
        left: pct + '%', tail: 'left' + until, pct, order: 34, bucket: '' });
    }
    lines.sort((a, b) => a.order - b.order || ((a.pct ?? 101) - (b.pct ?? 101)));
    const shown = lines.slice(0, 4);
    const hidden = lines.slice(4);
    return `<div class="pq-acct">
      <div class="pq-acct-head"><b>${esc(r.name)}</b>${sevChip(r.health)}</div>
      ${meta ? `<div class="ui-small ui-muted">${esc(meta)}</div>` : ''}
      ${r.error ? `<div class="ui-error ui-small">${esc(r.error)}</div>` : ''}
      ${shown.length ? `<div class="pq-rows">${shown.map(lineHtml).join('')}</div>`
        : '<div class="ui-muted ui-small">No quota windows reported — unknown, not zero.</div>'}
      ${r.quotaStatus ? `<div class="ui-small ui-muted">${esc(r.quotaStatus)}</div>` : ''}
      ${hidden.length ? `<div class="pq-rows" hidden data-acct-more>${hidden.map(lineHtml).join('')}</div>
        <div><button class="ui-btn ghost sm" data-act="acct-more" aria-expanded="false">+${hidden.length} more limit${hidden.length === 1 ? '' : 's'}</button></div>` : ''}
    </div>`;
  }

  function providerHtml(g, shownRows) {
    const realRows = g.rows.filter((r) => !r.synthetic);
    const countRows = realRows.length ? realRows : g.rows;
    const excluded = countRows.filter(acctExcluded).length;
    const counts = { critical: 0, warning: 0, healthy: 0, unavailable: 0, unknown: 0 };
    for (const r of countRows) {
      if (!acctExcluded(r)) counts[r.health] = (counts[r.health] || 0) + 1;
    }
    const chips = ['critical', 'warning', 'healthy', 'unavailable', 'unknown'].filter((k) => counts[k])
      .map((k) => `<span class="ui-chip ${SEV_CLS[k] || ''}"><span class="ui-dot ${SEV_CLS[k] || ''}"></span>${counts[k]} ${k}</span>`).join('')
      + (excluded ? `<span class="ui-chip">${excluded} disabled/no credential</span>` : '');
    const freshest = Math.max(0, ...g.rows.map((r) => Number(r.fetchedAtMs) || 0));
    const reporting = countRows.filter(acctHasRemaining).length;
    const learnedOnly = countRows.filter(acctLearnedOnly).length;
    const slug = g.provider.replace(/^anthropic-compatible-cc-|^anthropic-compatible-|^openai-compatible-/, '');
    const syntheticOnly = !realRows.length && g.rows.some((r) => r.synthetic);
    const meta = [syntheticOnly ? 'built-in lane — not a configured provider' : null,
      slug !== g.provider ? g.provider : null,
      g.rows.some((r) => r.providerLevel) && !realRows.length
        ? 'provider-level reading — not an account'
        : countRows.length + ' account' + (countRows.length === 1 ? '' : 's'),
      reporting ? reporting + ' with remaining reported' : null,
      learnedOnly ? learnedOnly + ' learned/observed only' : null,
      countRows.length - reporting - learnedOnly > 0
        ? (countRows.length - reporting - learnedOnly) + ' no reading' : null,
      excluded ? excluded + ' disabled/no credential (excluded from severity)' : null,
      g.flightKnown && g.flight ? g.flight + ' in flight' : null,
      g.cooling ? g.cooling + ' cooling · max ' + Math.round(g.maxCooldown / 1000) + 's' : null,
      freshest ? 'read ' + relTime(freshest) : null,
      shownRows.filter((r) => !r.synthetic).length !== countRows.length
        ? 'showing ' + shownRows.filter((r) => !r.synthetic).length + ' of ' + countRows.length + ' accounts' : null,
    ].filter(Boolean).join(' · ');
    const acts = `<span class="pq-acts">
          <button class="ui-btn ghost sm" data-act="accounts" data-group="${esc(g.provider)}">Accounts</button>
          ${g.editable ? `<button class="ui-btn ghost sm" data-act="edit" data-p="${esc(g.provider)}"
            title="Edit per-account cutoff / balance override">${icon('edit')}Cutoffs</button>` : ''}
        </span>`;
    return `<section class="pq-tile ${esc(g.sev)}" aria-label="${esc(g.provider)} quota">
      <div class="pq-tile-head">
        <span class="pq-provider-mark" aria-hidden="true">${esc(slug.slice(0, 2))}</span>
        <span style="min-width:0"><h3 title="${esc(g.provider)}">${esc(slug)}</h3>
          <span class="pq-meta">${esc(meta)}</span></span>
        ${acts}
      </div>
      <div class="pq-health">${chips}</div>
      ${rowsHtml(g, 4)}
    </section>`;
  }

  function providersHtml() {
    const tools = `<div class="pq-acct-tools">
        <div class="ui-seg" role="group" aria-label="Account sort">
          <button data-act="acct-sort" data-sort="critical" aria-pressed="${state.acctSort === 'critical'}">Critical first</button>
          <button data-act="acct-sort" data-sort="name" aria-pressed="${state.acctSort === 'name'}">Name</button>
        </div>
        ${!state.detail && !state.detailError ? '<span class="ui-muted ui-small">Reading quota…</span>' : ''}
      </div>`;
    const shell = (inner) => `<section class="pq-section" aria-labelledby="pq-providers-title">
      <div class="pq-section-head"><h2 id="pq-providers-title">Providers</h2>
        <span class="ui-spacer"></span>
        <button class="ui-btn ghost" data-act="refresh-usage" ${state.detailBusy ? 'disabled' : ''}>${icon('refresh')}Refresh subscription</button>
        <button class="ui-btn ghost" data-act="refresh-free" ${state.detailBusy ? 'disabled' : ''}>${icon('refresh')}Refresh free-lane list</button>
      </div>
      ${state.error ? `<div class="ui-error" role="alert">Provider quotas could not be read — ${esc(state.error)}. ${state.accountsStale ? 'Showing the last good provider list; it may be stale.' : 'Showing partial data from other sources only; cutoff editing is unavailable until this loads.'} <button class="ui-btn ghost sm" data-act="retry">${icon('refresh')}Retry</button></div>` : ''}
      ${state.detailError ? `<div class="ui-error" role="alert">${esc(state.detailError)} <button class="ui-btn ghost sm" data-act="retry">${icon('refresh')}Retry</button></div>` : ''}
      ${tools}
      <div style="display:grid;gap:var(--sp-3)">${inner}</div>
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
    const totalRows = groups.reduce((x, g) => x + g.rows.filter((r) => !r.synthetic).length, 0);
    const shownRows = visibleGroups.reduce((x, v) => x + v.rows.filter((r) => !r.synthetic).length, 0);
    const hasSignal = (g) => limitLines(g).length > 0 || g.counts.critical || g.counts.warning
      || (g.learnedWindows && g.learnedWindows.length > 0)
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
        ${unknownOpen ? `<div class="pq-unknown-list">${unknown.map(({ g, rows }) => {
          const slug = g.provider.replace(/^anthropic-compatible-cc-|^anthropic-compatible-|^openai-compatible-/, '');
          const n = rows.filter((r) => !r.synthetic).length || rows.length;
          return `<div class="pq-unknown-row"><span class="pq-provider-mark" aria-hidden="true">${esc(slug.slice(0, 2))}</span>
            <span style="min-width:0"><b title="${esc(g.provider)}">${esc(slug)}</b>
            <span class="pq-meta">${slug !== g.provider ? esc(g.provider) + ' · ' : ''}${n} account${n === 1 ? '' : 's'} · ${g.nothingKnown ? 'nothing known — no reading, no learned limit' : 'no quota reading reported'}</span></span>
            <span class="pq-acts"><button class="ui-btn ghost sm" data-act="accounts" data-group="${esc(g.provider)}">Accounts</button></span></div>`;
        }).join('')}</div>` : ''}
      </section>` : '';
    state.visibleRows = {};
    for (const { g, rows } of visibleGroups) state.visibleRows[g.provider] = rows;
    return shell(
      (shownKnown.length ? `<div class="pq-tiles">${shownKnown.map(({ g, rows }) => providerHtml(g, rows)).join('')}</div>` : '')
      + unknownHtml
      + `<p class="pq-foot">Every row: <b>left / total</b>, bar, <b>% left</b> — same columns on every provider. Slow limits first, per-minute pace last. Unknown is —, never 0%. Striped ≈ is an estimate. Free and paid are never added together.</p>`
      + `<div class="ui-small ui-muted">${visibleGroups.length} of ${groups.length} providers · `
      + `${shownRows} of ${totalRows} accounts (synthetic/free-lane rows not counted)</div>`
      + (known.length > shownKnown.length
        ? `<div><button class="ui-btn ghost" data-act="list-more">Show ${Math.min(50, known.length - shownKnown.length)} more providers</button></div>`
        : ''));
  }

  function detailHtml() {
    const pools = poolsHtml();
    return `<div class="pq-detail">
      ${providersHtml()}
      ${pools ? `<section class="pq-section${state.phoneOpen.pools ? '' : ' pq-phone-collapsed'}" aria-labelledby="pq-pools-title">
        <div class="pq-section-head"><h2 id="pq-pools-title">Shared pools</h2>
          <button class="ui-btn ghost sm pq-phone-toggle" data-act="phone-toggle" data-section="pools" aria-expanded="${state.phoneOpen.pools}">${state.phoneOpen.pools ? 'Hide' : 'Show'}</button></div>
        <div class="pq-phone-body">${pools}</div></section>` : ''}
      ${(state.selection || state.learned) ? `<section class="pq-section${state.phoneOpen.routing ? '' : ' pq-phone-collapsed'}" aria-labelledby="pq-routing-title">
        <div class="pq-section-head"><h2 id="pq-routing-title">Routing</h2>
          <button class="ui-btn ghost sm pq-phone-toggle" data-act="phone-toggle" data-section="routing" aria-expanded="${state.phoneOpen.routing}">${state.phoneOpen.routing ? 'Hide' : 'Show'}</button></div>
        <div class="pq-phone-body">${selectionHtml()}${learnedHtml()}</div></section>` : ''}
    </div>`;
  }

  let detailSeq = 0; let loadSeq = 0; let refreshInFlight = false;
  async function loadDetail() {
    const seq = ++detailSeq;
    const failed = [];
    const isObj = (d) => !!d && typeof d === 'object' && !Array.isArray(d);
    const shapes = {
      '/v1/account-quotas': (d) => isObj(d) && Array.isArray(d.groups),
      '/v1/quota/usage': (d) => isObj(d) && Array.isArray(d.accounts),
      '/v1/quota/learned': (d) => isObj(d)
        && (Array.isArray(d.models) || Array.isArray(d.cooldowns)),
      '/v1/quota/pools': (d) => isObj(d) && Array.isArray(d.pools),
    };
    const grab = (label, path) => api(path, { cache: false }).then((d) => {
      const err = quotaErrorBody(d);
      if (err) throw new Error(err);
      const shape = shapes[path] || isObj;
      if (!shape(d)) throw new Error(label + ' returned an unexpected shape');
      return d;
    }).catch(() => { failed.push(label); return null; });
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
    // A failed source keeps its last good value (labelled by the error
    // banner) instead of vanishing as if it were empty.
    const prev = state.detail || {};
    if (pools) state.pools = pools.pools;
    if (selection) state.selection = selection;
    if (learned) state.learned = learned;
    state.detail = {
      accountQuotas: accountQuotas || prev.accountQuotas || null,
      usage: usage || prev.usage || null,
      opencodeUsage: opencodeUsage || prev.opencodeUsage || null,
      opencodeFree: opencodeFree || prev.opencodeFree || null,
      upstreamQuota: upstreamQuota || prev.upstreamQuota || null,
    };
    state.detailError = failed.length
      ? 'Could not read ' + failed.join(', ')
        + '. Those sections are unknown or showing the last good read, not empty.'
      : null;
    if (failed.length < 8) state.asOfMs = Date.now();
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
    const summaryEl = document.getElementById('pq-summary-wrap');
    if (summaryEl && !state.loading) summaryEl.innerHTML = state.error && !state.accounts.length ? '' : summaryHtml();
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
      const res = await api('/v1/provider-quotas', { cache: false });
      if (seq !== loadSeq) return;
      const err = quotaErrorBody(res);
      if (err) throw new Error(err);
      if (!res || !Array.isArray(res.accounts)) {
        throw new Error('provider quotas returned an unexpected shape');
      }
      state.accounts = res.accounts.filter((a) => a && typeof a === 'object');
      state.totals = res.summary || res.totals || { total: state.accounts.length };
      state.error = null;
      state.accountsStale = false;
      state.asOfMs = Date.now();
    } catch (e) {
      if (seq !== loadSeq) return;
      state.error = (e && e.message) || 'Could not read provider quotas';
      // Keep the last good list, labelled stale, instead of emptying it.
      state.accountsStale = state.accounts.length > 0;
      if (!state.accountsStale) state.accounts = [];
    } finally {
      if (seq === loadSeq) state.loading = false;
      paint();
    }
  }

  async function refresh(quiet) {
    if (refreshInFlight) return;
    refreshInFlight = true;
    try {
      if (!quiet || !state.accounts.length) { state.loading = true; paint(); }
      await Promise.all([load(), loadDetail()]);
    } finally { refreshInFlight = false; }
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

  // Accounts drawer: the provider sum first, then reporting accounts one
  // line per limit, then no-reading accounts grouped so they do not bury
  // the reporting ones. Unknown accounts are not counted as 0.
  function openAccountsDrawer(provider) {
    const g = buildProvidersCached().find((x) => x.provider === provider);
    if (!g) return;
    const rows = state.visibleRows[provider] || g.rows;
    const reporting = rows.filter(acctReporting);
    const unknown = rows.filter((r) => !acctReporting(r));
    const statusReasons = [...new Set(rows.map((r) => r.quotaStatus).filter(Boolean))];
    const body = `
      <div class="ui-small ui-muted">${rows.length} account${rows.length === 1 ? '' : 's'} · accounts with readings first (remaining reported, or learned ceiling/floor)${rows.length !== g.rows.length ? ' · filtered from ' + g.rows.length : ''}</div>
      <div class="pq-sumbox">${rowsHtml(g, 0)}</div>
      ${statusReasons.map((r) => `<div class="ui-small ui-muted">${esc(r)}</div>`).join('')}
      ${reporting.length ? `<div>${reporting.map(acctRowHtml).join('')}</div>`
        : '<div class="ui-muted ui-small">No account has a quota reading.</div>'}
      ${unknown.length ? `<div class="pq-group">
        <div class="pq-group-head"><b>${unknown.length} account${unknown.length === 1 ? '' : 's'} · no reading</b>
          <button class="ui-btn ghost sm" data-act="unknown-accts" aria-expanded="false">Show ${unknown.length}</button></div>
        <div class="ui-small ui-muted">Unknown — not counted as 0, still route. Grouped so they do not bury the reporting accounts.</div>
        <div hidden data-unknown-accts>${unknown.map(acctRowHtml).join('')}</div>
      </div>` : ''}
      <p class="pq-foot">The card shows the sum only. Per-account numbers live here, one line each.</p>`;
    const foot = `<button class="ui-btn ghost" data-act="close">Close</button>
      <button class="ui-btn primary" data-act="open-provider" data-p="${esc(g.provider)}">Open provider accounts</button>`;
    openDrawer({ title: g.provider.replace(/^anthropic-compatible-cc-|^anthropic-compatible-|^openai-compatible-/, '') + ' — accounts', body, foot });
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
    'open-provider': (el) => { location.pathname = '/dashboard/providers/' + encodeURIComponent(el.dataset.p); },
    'unknown-accts': (el, root) => {
      const box = root.querySelector('[data-unknown-accts]');
      if (!box) return;
      box.hidden = !box.hidden;
      el.setAttribute('aria-expanded', String(!box.hidden));
      el.textContent = box.hidden ? el.textContent.replace('Hide', 'Show') : el.textContent.replace('Show', 'Hide');
    },
    'acct-more': (el) => {
      const box = el.closest('.pq-acct') && el.closest('.pq-acct').querySelector('[data-acct-more]');
      if (!box) return;
      box.hidden = !box.hidden;
      el.setAttribute('aria-expanded', String(!box.hidden));
      el.textContent = box.hidden ? el.textContent.replace('Show fewer limits', el.dataset.more || 'More limits')
        : (el.dataset.more = el.textContent, 'Show fewer limits');
    },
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
    accounts: (el) => openAccountsDrawer(el.dataset.group),
    'list-more': () => { state.listShown += 50; paint(); },
    'unknown-toggle': () => { state.unknownOpen = !state.unknownOpen; paint(); },
    'phone-toggle': (el) => { const s = el.dataset.section;
      if (s in state.phoneOpen) { state.phoneOpen[s] = !state.phoneOpen[s]; paint(); } },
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
        const r = await api('/v1/quota/reset', { method: 'POST', headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ pool_id: el.dataset.pool }) });
        const n = r && (r.reset ?? r.cleared ?? r.count ?? r.resetCount);
        say(n == null ? 'Pool usage reset (gateway returned no count)'
          : 'Pool usage reset (' + n + ' counter' + (n === 1 ? '' : 's') + ')');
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
            <input id="pq-q" type="search" aria-label="Search provider, account or note" placeholder="Search provider, account or note" value="${esc(state.q)}" autocomplete="off" spellcheck="false">
          </label>
          <div class="ui-seg" role="group" aria-label="Severity">
            ${SEVERITIES.map(([id, label]) => sevBtn(id, label)).join('')}
          </div>
          <span class="ui-spacer"></span>
          <button class="ui-btn ghost" data-act="clear-filters">${icon('filter_alt_off')}Clear</button>
          <button class="ui-btn primary" data-act="clear">${icon('refresh')}Refresh</button>
        </div>
        <div id="pq-summary-wrap">${state.loading && !state.accounts.length ? '' : summaryHtml()}</div>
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
        // Every revisit refetches provider quotas AND detail; cached
        // rows paint first so the page never blanks, and the as-of
        // stamp only advances when a read actually settles.
        paint();
        await refresh(true);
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
      // Live page: poll every 30s while visible so countdowns and
      // readings do not freeze. Cleanup runs on SPA navigation away;
      // the presence check also stops a leaked timer from painting
      // over another page.
      const poll = setInterval(() => {
        if (document.hidden || qtab !== 'overview') return;
        if (!document.getElementById('pq-page')) return;
        refresh(true);
      }, 30000);
      (window.__pageCleanups = window.__pageCleanups || [])
        .push(() => clearInterval(poll));
    },
  };

  if (typeof window.registerPage === 'function') {
    window.registerPage('quota', page);
  } else if (typeof PAGES !== 'undefined') {
    PAGES.quota = page;
  }
})();
