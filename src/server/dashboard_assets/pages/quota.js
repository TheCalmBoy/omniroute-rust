// pages/quota.js — Provider quota (limits) page.
//
// Replaces the legacy PAGES.quota renderer in app.js. Same conventions as
// pages/proxies.js: IIFE, page stylesheet through uiStyle, api() for fetches,
// esc() for interpolation, one toolbar row, four states (loading / empty /
// error with retry / populated).
//
// Backends (verified in Rust, not fixtures):
//   GET  /v1/provider-quotas   {accounts:[…], summary:{total,critical,warning,healthy}}
//     per connection; `windowHits`/`cutoff` are provider-wide (usageScope:
//     "provider") requests in the last 60s vs the operator cutoff. No token
//     counts and no reset time exist in this payload — the UI says so
//     instead of inventing them. severity is computed server-side.
//   GET  /v1/account-quotas    {groups:[{probe,providers,accounts:[{accounts,
//     providers,source,error,windows:[{kind,status,usedPercent,
//     remainingPercent,resetsAtMs}],balance,currency,fetchedAtMs,
//     manualBalance}]}]} — upstream windows are percent-only; used/limit
//     numbers appear only where a source reports them (free lane).
//   POST /v1/provider-quotas/{provider}   {cutoff?, balance?, currency?, tier?, auth_kind?, note?}
//
// One card per provider: combined local + upstream bars in the header (one
// bar per distinct window, shown once), compact accounts in the expand.
// Quotas are never combined across providers.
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
.pq-usage { display: grid; gap: 3px; justify-items: end; }
.pq-usage b { font-size: var(--fs-5); font-variant-numeric: tabular-nums; }
.pq-usage .pq-bar { width: 110px; height: 6px; }
.pq-health { display: flex; gap: 4px; flex-wrap: wrap; }
.pq-acct-windows { display: grid; grid-template-columns: repeat(auto-fill,minmax(110px,170px)); gap: 14px; }
.pq-acct-window .pq-bar { width: 100%; margin: 3px 0; }
.pq-acct-left { font-size: var(--fs-6); font-weight: 700; font-variant-numeric: tabular-nums; line-height: 1.15; }
.pq-acct-left small { font-size: var(--fs-2); font-weight: 500; color: var(--color-text-muted); }
.pq-acct-left.critical { color: var(--ui-err); } .pq-acct-left.warning { color: var(--ui-warn); }
.pq-win { display: flex; align-items: center; gap: 8px; font-size: var(--fs-2); }
.pq-win .pq-bar { margin-left: 0; flex: 1 1 80px; }
.pq-group { border: 1px solid var(--color-border); border-radius: 6px; }
.pq-group > summary { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; padding: 10px 12px; cursor: pointer; }
.pq-group > summary:focus-visible { outline: 2px solid var(--color-primary); outline-offset: 2px; }
.pq-group-body { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(320px,100%),1fr)); gap: var(--sp-3); padding: 0 12px 12px; }
.pq-acct-card { border: 1px solid var(--color-border); border-radius: 6px; padding: 10px 12px; display: grid; gap: 6px; align-content: start; min-width: 0; }
.pq-agg { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(260px,100%),1fr)); gap: var(--sp-3); }
.pq-agg-card { border: 1px solid var(--color-border); border-radius: 6px; padding: 10px 12px; display: grid; gap: 6px; }
.pq-agg-card .pq-bar { margin-left: 0; width: 100%; height: 8px; }
.pq-acct-tools { display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }
.pq-acct-tools .ui-search { flex: 1 1 220px; max-width: 340px; }
.pq-density-compact .pq-group-body { gap: 6px; }
.pq-density-compact .pq-win { font-size: 11px; }
.pq-subrow td { background: var(--color-bg-alt); }
.pq-subrow .pq-name { padding-left: 18px; }
.pq-density-compact .ui-tbl td { padding-top: 4px; padding-bottom: 4px; }

.pq-pool { display: grid; gap: 6px; }
.pq-pool .pq-bar { margin-left: 0; width: min(340px,100%); height: 8px; }
.pq-pool-wins { display: grid; grid-template-columns: repeat(auto-fill,minmax(150px,220px)); gap: 14px; }
.pq-pool-win .pq-bar { width: 100%; margin: 3px 0; }
.pq-pool-models { display: grid; gap: 4px; font-size: var(--fs-2); }
.pq-pool-model { display: flex; gap: 8px; flex-wrap: wrap; align-items: baseline; }
.pq-pool-model .num { margin-left: auto; font-variant-numeric: tabular-nums; }

.pq-cards { display: grid; gap: var(--sp-3); }
.pq-card { border: 1px solid var(--color-border); border-radius: 10px; background: var(--color-surface); padding: 12px 14px; display: grid; gap: 10px; min-width: 0; }
.pq-card-head { display: flex; gap: 10px; align-items: center; flex-wrap: wrap; min-width: 0; }
.pq-card-head .pq-acts { margin-left: auto; }
.pq-tiles { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(240px,100%), 1fr)); gap: 10px; }
.pq-tile { border: 1px solid var(--color-border); border-radius: 6px; padding: 8px 10px; display: grid; gap: 3px; align-content: start; min-width: 0; }
.pq-tile .pq-bar { margin-left: 0; width: 100%; height: 7px; }
.pq-tile-label { font-size: var(--fs-2); color: var(--color-text-muted); display: flex; gap: 6px; flex-wrap: wrap; align-items: baseline; }
.pq-tile-left { font-size: var(--fs-6); font-weight: 700; font-variant-numeric: tabular-nums; line-height: 1.15; }
.pq-tile-left small { font-size: var(--fs-2); font-weight: 500; color: var(--color-text-muted); }
.pq-tile-left.critical { color: var(--ui-err); } .pq-tile-left.warning { color: var(--ui-warn); }
.pq-tile-nums { font-size: var(--fs-2); font-variant-numeric: tabular-nums; overflow-wrap: anywhere; }
.pq-expand { display: grid; gap: var(--sp-3); border-top: 1px solid var(--color-border); padding-top: 10px; }
.pq-conns { display: grid; gap: 4px; }
.pq-conn { display: flex; gap: 8px; flex-wrap: wrap; align-items: center; font-size: var(--fs-2); padding: 4px 0; border-bottom: 1px solid var(--color-border); }
.pq-conn:last-child { border-bottom: 0; }
.pq-density-compact .pq-card { padding: 8px 10px; gap: 6px; }
.pq-density-compact .pq-tile { padding: 6px 8px; }
.pq-density-compact .pq-acct-card { padding: 6px 8px; }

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
    acctQ: '',
    acctSort: 'critical',
    density: 'comfortable',
    acctShown: 25,
    listShown: 50,
    openGroups: {},
    groupShown: {},
    topOpen: {},
    topShown: {},
    selection: null,
    learned: null,
    pools: null,
  };

  const SEVERITIES = [['', 'All'], ['critical', 'Critical'], ['warning', 'Warning'], ['healthy', 'Healthy'], ['unknown', 'Unknown']];
  const TIERS = [['free', 'Free'], ['paid', 'Paid'], ['unknown', 'Unknown']]; // edit-form only
  const SEV_CLS = { critical: 'err', warning: 'warn', healthy: 'ok', unknown: '' };
  const icon = (name) => `<span class="material-symbols-outlined">${name}</span>`;

  function relTime(ms) {
    const n = Number(ms) || 0;
    if (!n) return 'never';
    const d = Math.max(0, Date.now() - n);
    if (d < 60e3) return Math.round(d / 1000) + 's ago';
    if (d < 3600e3) return Math.round(d / 60e3) + 'm ago';
    if (d < 86400e3) return Math.round(d / 3600e3) + 'h ago';
    return Math.round(d / 86400e3) + 'd ago';
  }

  function pctOf(a) {
    const hits = Number(a.windowHits) || 0;
    const cut = Number(a.cutoff) || 0;
    if (!cut) return null;
    return Math.max(0, Math.min(100, Math.round((hits / cut) * 100)));
  }

  const SEV_ORDER = { critical: 0, warning: 1, unknown: 2, healthy: 3 };
  function visible() {
    const q = state.q.trim().toLowerCase();
    return state.accounts.filter((a) => {
      if (state.severity && (a.severity || 'unknown') !== state.severity) return false;
      if (!q) return true;
      return [a.provider, a.format, a.authKind, a.note]
        .filter(Boolean).join(' ').toLowerCase().indexOf(q) >= 0;
    }).sort((a, b) =>
      (SEV_ORDER[a.severity] ?? 2) - (SEV_ORDER[b.severity] ?? 2) ||
      (pctOf(b) ?? -1) - (pctOf(a) ?? -1) ||
      String(a.provider).localeCompare(String(b.provider)));
  }

  // ── cells ────────────────────────────────────────────────────────────────
  function sevChip(s) {
    const cls = SEV_CLS[s] || '';
    return `<span class="ui-chip ${cls}"><span class="ui-dot ${cls}"></span>${esc(s || 'unknown')}</span>`;
  }

  function usageCell(a) {
    const hits = Number(a.windowHits) || 0;
    const pct = pctOf(a);
    if (pct === null) return `<span class="num">${hits}</span>`;
    return `<span class="num" title="${hits} of ${Number(a.cutoff)}">${hits}</span>
      <span class="pq-bar ${SEV_CLS[a.severity] || ''}"><span style="width:${pct}%"></span></span>`;
  }

  // Top table: one aggregate row per provider (accounts summed), expanding
  // to the individual accounts on demand — never one row per account.
  function providerGroups(rows) {
    const by = new Map();
    for (const a of rows) {
      const k = a.provider || 'unknown';
      if (!by.has(k)) by.set(k, []);
      by.get(k).push(a);
    }
    return [...by.entries()].map(([provider, accts]) => {
      // windowHits/cutoff are provider-wide and repeated on every
      // per-connection row (usageScope: "provider"); summing them counted
      // the same window once per account. Take the provider value once.
      const hits = Math.max(0, ...accts.map((a) => Number(a.windowHits) || 0));
      const cutoff = Math.max(0, ...accts.map((a) => Number(a.cutoff) || 0));
      const sev = accts.reduce((w, a) => (SEV_ORDER[a.severity] ?? 2) < (SEV_ORDER[w] ?? 2) ? (a.severity || 'unknown') : w, 'healthy');
      return { provider, accts, hits, cutoff,
        pct: cutoff ? Math.max(0, Math.min(100, Math.round((hits / cutoff) * 100))) : null,
        flight: accts.reduce((x, a) => x + (Number(a.concurrent) || 0), 0),
        cooling: accts.filter((a) => Number(a.cooldownMs) > 0),
        maxCooldown: Math.max(0, ...accts.map((a) => Number(a.cooldownMs) || 0)),
        auths: [...new Set(accts.map((a) => a.authKind || 'apikey'))],
        formats: [...new Set(accts.map((a) => a.format).filter(Boolean))],
        counts: { critical: 0, warning: 0, healthy: 0, unknown: 0 },
        sev };
    }).map((g) => { for (const a of g.accts) g.counts[a.severity in g.counts ? a.severity : 'unknown']++; return g; })
      .sort((a, b) => (SEV_ORDER[a.sev] ?? 2) - (SEV_ORDER[b.sev] ?? 2)
        || (b.pct ?? -1) - (a.pct ?? -1) || a.provider.localeCompare(b.provider));
  }

  // ── unified provider cards ─────────────────────────────────────────────
  // Local window + upstream windows combined per provider, once. Account
  // detail lives in the expand; there is no second aggregate section.
  function upstreamRows() {
    const d = state.detail;
    if (!d) return [];
    const groups = (d.accountQuotas && d.accountQuotas.groups) || [];
    const acctRows = [];
    groups.forEach((g) => ((g && g.accounts) || []).forEach((a) => acctRows.push(a)));
    // Provider-specific quota sources (subscription / free-lane style lanes)
    // are presented as ordinary account rows — no dedicated sections.
    const sub0 = (d.opencodeUsage && d.opencodeUsage.usage) || null;
    if (sub0) {
      const wins = ['rolling', 'weekly', 'monthly'].filter((k) => sub0[k]).map((k) => {
        const w = sub0[k]; const used = w.used_percent != null ? w.used_percent : w.usedPercent;
        return { kind: k, remainingPercent: used == null ? null : 100 - Number(used),
          resetsAtMs: w.resets_at_ms || w.resetsAtMs, status: w.status };
      });
      const gated0 = Number(d.opencodeUsage && d.opencodeUsage.gatedForMs) || 0;
      acctRows.push({ accounts: [{ account: 'subscription' }], providers: ['opencode'],
        source: gated0 > 0 ? 'gated ' + Math.ceil(gated0 / 60000) + ' min' : 'upstream',
        fetchedAtMs: sub0.fetchedAtMs || sub0.fetchedAt, windows: wins, error: sub0.error });
    }
    const free0 = d.opencodeFree || null;
    if (free0) {
      const creds0 = (free0.budget && free0.budget.credentials) || [];
      creds0.forEach((c) => {
        const limit = Number(c.effectiveLimit != null ? c.effectiveLimit : c.limit) || 0;
        const used = Number(c.used) || 0;
        acctRows.push({ accounts: [{ account: c.label || c.id || 'free lane' }], providers: ['opencode'],
          source: 'free lane' + (c.exhausted ? ' · exhausted' : '') + (c.cooldownMs ? ' · cooldown ' + Math.ceil(c.cooldownMs / 1000) + 's' : ''),
          windows: [{ kind: 'daily', unit: 'requests', used, limit: limit || null,
            remaining: limit ? Math.max(0, limit - used) : null,
            remainingPercent: limit ? Math.max(0, Math.round((1 - used / limit) * 100)) : null,
            resetsAtMs: c.resetsAtMs || c.resetAtMs }] });
      });
      const roster0 = free0.roster || []; const denied0 = roster0.filter((r) => !r.allowed);
      const exits0 = (free0.egress && free0.egress.exits) || [];
      if (roster0.length || exits0.length) acctRows.push({ accounts: [{ account: 'free-lane directory' }],
        providers: ['opencode'], source: roster0.filter((r) => r.allowed).length + ' models allowed · '
          + denied0.length + ' denied · ' + exits0.length + ' egress exits'
          + (free0.totals ? ' · ' + (Number(free0.totals.successes) || 0) + ' ok / ' + (Number(free0.totals.failures) || 0) + ' failed' : ''),
        windows: [], error: denied0.length ? 'Denied: ' + denied0.slice(0, 6).map((r) => (r.id || r.model || '') + (r.reason ? ' (' + r.reason + ')' : '')).join(', ') : null });
    }
    return acctRows;
  }

  const worstOf = (a) => {
    const vals = (a.windows || []).map((w) => w.remainingPercent).filter((v) => v != null);
    return vals.length ? Math.min(...vals) : null;
  };
  const labelOf = (a) => ((a.accounts || []).map((x) => x.account).filter(Boolean).join(', '))
    || (a.providers || []).join(', ') || 'account';
  const toneOf = (leftPct) => leftPct != null && leftPct <= 10 ? 'critical'
    : leftPct != null && leftPct <= 25 ? 'warning' : '';

  function barTile(label, source, leftPct, numbers, note) {
    const tone = toneOf(leftPct);
    return `<div class="pq-tile">
      <div class="pq-tile-label"><span>${esc(label)}</span><span class="ui-chip">${esc(source)}</span></div>
      <div class="pq-tile-left ${tone}">${leftPct == null ? '—' : Math.round(leftPct) + '%'}<small> left</small></div>
      <span class="pq-bar ${tone}" role="img" aria-label="${esc(label)}: ${leftPct == null ? 'no reading' : Math.round(leftPct) + '% left'}"><span style="width:${leftPct == null ? 0 : Math.max(0, Math.min(100, leftPct))}%"></span></span>
      <div class="pq-tile-nums">${esc(numbers)}</div>
      ${note ? `<div class="ui-small ui-muted">${esc(note)}</div>` : ''}
    </div>`;
  }

  // One tile per distinct window for this provider: the local 60s request
  // window plus each upstream kind+unit. Counted windows sum real numbers;
  // percent-only windows average the reported percents and say so.
  function combinedTiles(card) {
    const tiles = [];
    const g = card.local;
    if (g) {
      const left = g.cutoff ? Math.max(0, g.cutoff - g.hits) : null;
      const leftPct = g.cutoff ? Math.max(0, 100 - (g.pct || 0)) : null;
      tiles.push(barTile(card.provider + ' · last 60s', 'local', leftPct,
        g.cutoff
          ? fmtInt(g.hits) + ' / ' + fmtInt(g.cutoff) + ' requests used · ' + fmtInt(left) + ' left'
          : fmtInt(g.hits) + ' requests used · no cutoff set (edit to add one)',
        g.flight + ' in flight' + (g.cooling.length ? ' · ' + g.cooling.length + ' cooling, max ' + Math.round(g.maxCooldown / 1000) + 's' : '')
          + ' · token use not reported for the local window'));
    }
    const byKind = new Map();
    for (const a of card.rows) for (const w of (a.windows || [])) {
      const k = (w.kind || 'window') + '\u0000' + (w.unit || '');
      if (!byKind.has(k)) byKind.set(k, { kind: w.kind || 'window', unit: w.unit || '',
        used: 0, limit: 0, remaining: 0, counted: 0, pcts: [], resets: [] });
      const t = byKind.get(k);
      if (w.limit != null) { t.used += Number(w.used || 0); t.limit += Number(w.limit || 0);
        t.remaining += Number(w.remaining || 0); t.counted++; }
      if (w.remainingPercent != null) t.pcts.push(Number(w.remainingPercent));
      if (Number(w.resetsAtMs) > Date.now()) t.resets.push(Number(w.resetsAtMs));
    }
    for (const t of [...byKind.values()].sort((a, b) => a.kind.localeCompare(b.kind))) {
      const n = Math.max(t.counted, t.pcts.length);
      const leftPct = t.counted && t.limit ? (t.remaining / t.limit) * 100
        : t.pcts.length ? t.pcts.reduce((x, y) => x + y, 0) / t.pcts.length : null;
      const range = t.pcts.length > 1
        ? ' · range ' + Math.round(Math.min(...t.pcts)) + '–' + Math.round(Math.max(...t.pcts)) + '% left' : '';
      const reset = t.resets.length ? 'next reset ' + resetText(Math.min(...t.resets)).replace(/^resets /, '') : '';
      tiles.push(barTile(card.provider + ' · ' + t.kind + (t.unit ? ' (' + t.unit + ')' : ''), 'upstream', leftPct,
        t.counted
          ? fmtInt(t.used) + ' / ' + fmtInt(t.limit) + ' ' + (t.unit || 'units') + ' used · ' + fmtInt(t.remaining) + ' left'
          : 'percent only — this provider does not report request/token counts for this window',
        'combined across ' + n + ' account' + (n === 1 ? '' : 's') + range + (reset ? ' · ' + reset : '')));
    }
    return tiles;
  }

  function acctCardHtml(a) {
    const worst = worstOf(a);
    const sev = worst == null ? 'unknown' : worst <= 10 ? 'critical' : worst <= 25 ? 'warning' : 'healthy';
    const wins = (a.windows || []).map((w) => {
      const tone = toneOf(w.remainingPercent);
      return `<div class="pq-acct-window"><div class="ui-small ui-muted">${esc(w.kind || '')}${w.unit ? ' · ' + esc(w.unit) : ''}</div>
      <div class="pq-acct-left ${tone}">${w.remainingPercent == null ? '—' : Math.round(w.remainingPercent) + '%'}<small> left</small></div>
      <span class="pq-bar ${tone}"><span style="width:${Math.max(0, Math.min(100, Number(w.remainingPercent) || 0))}%"></span></span>
      <div class="ui-small ui-muted">${w.limit != null ? fmtInt(w.used) + '/' + fmtInt(w.limit) + ' ' + esc(w.unit || 'units') + ' used · ' + fmtInt(w.remaining) + ' left' : 'percent only'}
      ${resetText(w.resetsAtMs) ? '<br>' + esc(resetText(w.resetsAtMs)) : ''}${w.status ? ' · ' + esc(w.status) : ''}</div></div>`;
    }).join('');
    const bal = a.balance != null ? `<span class="ui-chip">balance ${esc(a.balance)}${a.currency ? ' ' + esc(a.currency) : ''}</span>` : '';
    const manual = a.manualBalance != null ? `<span class="ui-chip">manual balance ${esc(a.manualBalance)}</span>` : '';
    return `<div class="pq-acct-card"><div style="display:flex;gap:6px;flex-wrap:wrap;align-items:center"><b>${esc(labelOf(a))}</b>
      ${sevChip(sev)}
      <span class="ui-muted ui-small">${esc(a.source || '')}${a.fetchedAtMs ? ' · read ' + esc(relTime(a.fetchedAtMs)) : ''}</span>${bal}${manual}</div>
      ${a.error ? `<div class="ui-error">${esc(a.error)}</div>` : wins ? `<div class="pq-acct-windows">${wins}</div>` : '<div class="ui-muted ui-small">No windows reported.</div>'}</div>`;
  }

  function providerCards() {
    const by = new Map();
    for (const g of providerGroups(state.accounts)) {
      by.set(g.provider, { provider: g.provider, local: g, rows: [] });
    }
    for (const a of upstreamRows()) {
      const key = (a.providers && a.providers[0]) || 'other';
      if (!by.has(key)) by.set(key, { provider: key, local: null, rows: [] });
      by.get(key).rows.push(a);
    }
    const cards = [...by.values()].map((card) => {
      const worst = Math.min(...card.rows.map(worstOf).filter((v) => v != null), 101);
      card.worstLeft = worst <= 100 ? worst : null;
      card.localLeft = card.local && card.local.cutoff ? Math.max(0, 100 - (card.local.pct || 0)) : null;
      card.score = Math.min(card.worstLeft ?? 101, card.localLeft ?? 101);
      card.sev = card.local ? card.local.sev
        : card.worstLeft == null ? 'unknown'
        : card.worstLeft <= 10 ? 'critical' : card.worstLeft <= 25 ? 'warning' : 'healthy';
      card.crit = card.rows.filter((a) => { const w = worstOf(a); return w != null && w <= 10; }).length;
      card.warn = card.rows.filter((a) => { const w = worstOf(a); return w != null && w > 10 && w <= 25; }).length;
      return card;
    });
    const q = state.q.trim().toLowerCase();
    return cards.filter((card) => {
      if (state.severity && card.sev !== state.severity) return false;
      if (!q) return true;
      const hay = [card.provider,
        ...(card.local ? card.local.accts.flatMap((a) => [a.name, a.format, a.authKind, a.note]) : []),
        ...card.rows.flatMap((a) => [labelOf(a), a.source]),
      ].filter(Boolean).join(' ').toLowerCase();
      return hay.indexOf(q) >= 0;
    }).sort((a, b) => a.score - b.score || a.provider.localeCompare(b.provider));
  }

  function providerCardHtml(card) {
    const g = card.local;
    const open = state.openGroups[card.provider] !== undefined ? state.openGroups[card.provider]
      : (card.crit > 0 || card.sev === 'critical');
    const tiles = combinedTiles(card);
    const acctCount = Math.max(g ? g.accts.length : 0, card.rows.length);
    const counts = g ? ['critical', 'warning', 'healthy', 'unknown'].filter((k) => g.counts[k])
      .map((k) => `<span class="ui-chip ${SEV_CLS[k] || ''}">${g.counts[k]} ${k}</span>`).join('')
      : sevChip(card.sev);
    let expand = '';
    if (open) {
      const aq = state.acctQ.trim().toLowerCase();
      const rows = card.rows.filter((a) => !aq
        || [labelOf(a), a.source].filter(Boolean).join(' ').toLowerCase().indexOf(aq) >= 0)
        .sort((a, b) => state.acctSort === 'name'
          ? labelOf(a).localeCompare(labelOf(b))
          : (worstOf(a) ?? 101) - (worstOf(b) ?? 101) || labelOf(a).localeCompare(labelOf(b)));
      const shownN = state.groupShown[card.provider] || 25;
      const conns = g ? g.accts : [];
      const connShown = state.topShown[card.provider] || 25;
      expand = `<div class="pq-expand">
        ${card.rows.length ? `<div>
          <div class="ui-small ui-muted" style="margin-bottom:6px">Accounts — upstream quota per account, ${state.acctSort === 'name' ? 'by name' : 'critical first'} (${rows.length} of ${card.rows.length} shown by search)</div>
          ${rows.length ? `<div class="pq-group-body" style="padding:0">${rows.slice(0, shownN).map(acctCardHtml).join('')}</div>
          ${rows.length > shownN ? `<button class="ui-btn ghost" data-act="group-more" data-group="${esc(card.provider)}">Show ${Math.min(50, rows.length - shownN)} more of ${rows.length} accounts</button>` : ''}`
            : '<div class="ui-muted ui-small">No account matches this search.</div>'}
        </div>` : ''}
        ${conns.length ? `<div>
          <div class="ui-small ui-muted" style="margin-bottom:6px">Connections counted locally — the 60s window above is shared by the whole provider, not per connection</div>
          <div class="pq-conns">${conns.slice(0, connShown).map((a, i) => `<div class="pq-conn">
            <b>${esc(a.name || a.account || ('connection ' + (i + 1)))}</b>
            <span class="ui-muted">${esc(a.format || '—')} · ${esc(a.authKind || 'apikey')}${a.enabled === false ? ' · disabled' : ''}${a.hasKey === false ? ' · no key' : ''}</span>
            ${sevChip(a.severity)}
            <span class="ui-muted">${Number(a.concurrent) || 0} in flight${Number(a.cooldownMs) > 0 ? ' · cooling ' + Math.round(Number(a.cooldownMs) / 1000) + 's' : ''}</span>
          </div>`).join('')}</div>
          ${conns.length > connShown ? `<button class="ui-btn ghost" data-act="top-more" data-group="${esc(card.provider)}">Show ${Math.min(50, conns.length - connShown)} more of ${conns.length} connections</button>` : ''}
        </div>` : ''}
        ${!card.rows.length && !conns.length ? '<div class="ui-muted ui-small">No accounts reported for this provider yet.</div>' : ''}
      </div>`;
    }
    return `<article class="pq-card" data-p="${esc(card.provider)}">
      <div class="pq-card-head">
        <span class="pq-provider-mark" aria-hidden="true">${esc(card.provider.slice(0, 2))}</span>
        <span style="min-width:0"><span class="pq-name"><b>${esc(card.provider)}</b></span>
        <span class="ui-small ui-muted">${acctCount} account${acctCount === 1 ? '' : 's'}${g && g.formats.length ? ' · ' + esc(g.formats.join(', ')) : ''}${card.worstLeft != null ? ' · lowest upstream window ' + Math.round(card.worstLeft) + '% left' : ''}</span></span>
        <span class="pq-health">${counts}${card.crit ? `<span class="ui-chip err">${card.crit} upstream critical</span>` : ''}${card.warn ? `<span class="ui-chip warn">${card.warn} upstream warning</span>` : ''}</span>
        <span class="pq-acts">
          <button class="ui-btn ghost sm" data-act="group-toggle" data-group="${esc(card.provider)}" aria-expanded="${open}">${open ? 'Hide accounts' : 'Accounts'}</button>
          ${g ? `<button class="ui-iconbtn" data-act="edit" data-p="${esc(card.provider)}" title="Edit quota cutoff" aria-label="Edit ${esc(card.provider)} quota cutoff">${icon('edit')}</button>` : ''}
        </span>
      </div>
      ${tiles.length ? `<div class="pq-tiles">${tiles.join('')}</div>`
        : '<div class="ui-muted ui-small">No quota windows reported yet — local counting starts with traffic; upstream windows appear after a usage probe.</div>'}
      ${expand}
    </article>`;
  }

  function kpiHtml() {
    const t = state.totals || {};
    const cell = (label, val, cls) => `<dl class="pq-kpi ${cls || ''}"><dt>${esc(label)}</dt><dd class="num">${Number(val) || 0}</dd></dl>`;
    return `<div class="pq-kpis">
      ${cell('Accounts', t.total)}
      ${cell('Critical', t.critical, 'critical')}
      ${cell('Warning', t.warning, 'warning')}
      ${cell('Healthy', t.healthy, 'healthy')}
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
        <span class="material-symbols-outlined">${filtered ? 'filter_alt_off' : 'tune'}</span>
        <p>${filtered ? 'No account matches these filters.' : 'No connected providers yet — add a provider connection first.'}</p>
      </div>
      ${filtered ? '<div class="pq-empty-actions"><button class="ui-btn" data-act="clear-filters">Clear filters</button></div>' : ''}
    </div></div>`;
  }

  function listHtml() {
    if (state.loading && !state.detail) return skeleton();
    const cards = providerCards();
    if (state.error && !cards.length) return errorState();
    if (!cards.length) return emptyState();
    const shown = cards.slice(0, state.listShown);
    const totalAccts = cards.reduce((x, c) => x + Math.max(c.local ? c.local.accts.length : 0, c.rows.length), 0);
    return `<section class="pq-section pq-density-${esc(state.density)}" aria-labelledby="pq-providers-title">
      <div class="pq-section-head"><h2 id="pq-providers-title">Providers</h2>
        <span class="ui-muted">combined quota per provider — local requests (last 60s, vs your cutoff) and upstream account windows together, one bar per window. Numbers beside every percent where the provider reports them; percent-only windows are labelled. Expand a provider for its accounts.</span></div>
      ${state.error ? `<div class="ui-error" role="alert">Local quota unavailable: ${esc(state.error)} — upstream windows below may still be current.</div>` : ''}
      <div class="pq-acct-tools">
        <label class="ui-search" for="pq-acct-q"><span class="material-symbols-outlined">search</span>
          <input id="pq-acct-q" type="search" placeholder="Search accounts inside providers" value="${esc(state.acctQ)}" autocomplete="off" spellcheck="false"></label>
        <div class="ui-seg" role="group" aria-label="Account sort">
          <button data-act="acct-sort" data-sort="critical" aria-pressed="${state.acctSort === 'critical'}">Critical first</button>
          <button data-act="acct-sort" data-sort="name" aria-pressed="${state.acctSort === 'name'}">Name</button>
        </div>
        <div class="ui-seg" role="group" aria-label="Density">
          <button data-act="density" data-density="comfortable" aria-pressed="${state.density === 'comfortable'}">Comfortable</button>
          <button data-act="density" data-density="compact" aria-pressed="${state.density === 'compact'}">Compact</button>
        </div>
        <span class="ui-spacer"></span>
        <button class="ui-btn ghost" data-act="refresh-usage" ${state.detailBusy ? 'disabled' : ''}>${icon('refresh')}Refresh usage</button>
        <button class="ui-btn ghost" data-act="refresh-free" ${state.detailBusy ? 'disabled' : ''}>${icon('refresh')}Refresh directory</button>
      </div>
      <div class="pq-cards">${shown.map(providerCardHtml).join('')}</div>
      <div class="ui-small ui-muted">${cards.length} provider${cards.length === 1 ? '' : 's'} · ${totalAccts} accounts · tightest headroom first · quotas are never combined across providers</div>
      ${cards.length > shown.length ? `<div><button class="ui-btn ghost" data-act="list-more">Show ${Math.min(50, cards.length - shown.length)} more providers</button></div>` : ''}
    </section>`;
  }

  function subLine() {
    if (state.loading) return 'Reading quota state…';
    if (state.error) return 'Quota unavailable';
    const t = state.totals || {};
    const parts = [state.accounts.length + (state.accounts.length === 1 ? ' account' : ' accounts')];
    if (t.critical) parts.push(t.critical + ' critical');
    if (t.warning) parts.push(t.warning + ' warning');
    return parts.join(' · ');
  }

  function resetText(ms) {
    const n = Number(ms) || 0;
    if (!n) return '';
    const d = n - Date.now();
    if (d <= 0) return 'reset due';
    const h = Math.floor(d / 3600e3), m = Math.floor((d % 3600e3) / 60e3);
    return 'resets in ' + (h ? h + 'h ' : '') + m + 'm';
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
    const cards = pools.map((pool) => {
      const members = Array.isArray(pool.members) ? pool.members : [];
      const limits = pool.limits || {};
      const used = pool.used || {};
      const unit = pool.unit || limits.unit || 'tokens';
      const wins = POOL_WINDOWS.filter(([k, , lk]) => limits[lk || k] != null).map(([k, label, lk]) => {
        const lim = Number(limits[lk || k]) || 0;
        const u = Number(used[k]) || 0;
        const pctLeft = lim ? Math.max(0, Math.round((1 - u / lim) * 100)) : null;
        const winUnit = k.startsWith('t') ? unit : 'requests';
        const tone = pctLeft != null && pctLeft <= 10 ? 'critical' : pctLeft != null && pctLeft <= 25 ? 'warning' : '';
        return `<div class="pq-pool-win"><div class="ui-small ui-muted">${esc(label)}</div>
          <div class="pq-acct-left ${tone}">${pctLeft == null ? '—' : pctLeft + '%'}<small> left</small></div>
          <span class="pq-bar ${tone}"><span style="width:${pctLeft == null ? 0 : pctLeft}%"></span></span>
          <div class="ui-small ui-muted num">${fmt(Math.max(0, lim - u))} / ${fmt(lim)} ${esc(winUnit)} left · ${fmt(u)} used</div></div>`;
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
        ${wins ? `<div class="pq-pool-wins">${wins}</div>` : '<div class="ui-muted ui-small">No budgets set — this pool does not limit anything yet.</div>'}
        ${members.length ? `<div class="ui-muted ui-small">Members: ${members.slice(0, 12).map((m) => esc((m.provider ? m.provider + '/' : '') + (m.connection_id || m))).join(', ')}${members.length > 12 ? ' +' + (members.length - 12) + ' more' : ''}</div>` : ''}
      </div>`;
    }).join('');
    return `<div class="ui-card"><div class="ui-card-head"><h2>Shared budget pools</h2>
      <span class="ui-muted ui-small">connections sharing one budget — charged together with each account's own limits; the tightest headroom wins</span></div>
      <div class="ui-card-body">
      ${pools.length ? `<div class="pq-agg">${cards}</div>`
        : '<div class="ui-muted">No pools yet. A pool caps a group of accounts together — e.g. all Cloudflare accounts sharing one Neurons budget.</div>'}
      <details style="margin-top:12px"><summary class="ui-small">Create a pool</summary>
        <div class="pq-acct-tools" style="margin-top:8px">
          <label class="ui-small">Id <input class="ui-input" id="pq-pool-id" placeholder="cf-neurons" autocomplete="off"></label>
          <label class="ui-small">Name <input class="ui-input" id="pq-pool-name" placeholder="Cloudflare Neurons" autocomplete="off"></label>
          <label class="ui-small">Unit <select class="ui-select" id="pq-pool-unit">
            <option value="tokens">tokens</option><option value="requests">requests</option>
            <option value="neurons">neurons</option><option value="usd">usd</option></select></label>
          <label class="ui-small">Units per 1k tokens <input class="ui-input" id="pq-pool-rate" type="number" min="0" step="any" placeholder="neurons/usd only"></label>
          <label class="ui-small">Daily budget (t* unit) <input class="ui-input" id="pq-pool-tpd" type="number" min="0" placeholder="10000"></label>
          <label class="ui-small">Daily requests <input class="ui-input" id="pq-pool-rpd" type="number" min="0" placeholder="optional"></label>
          <label class="ui-small" style="flex:1 1 260px">Member connection ids (comma separated) <input class="ui-input" id="pq-pool-members" placeholder="conn-a1, conn-a2" autocomplete="off"></label>
          <button class="ui-btn primary" data-act="pool-create">Create pool</button>
        </div>
        <div class="ui-muted ui-small">Members may name connections that do not exist yet. Neurons/usd pools need the conversion rate when a daily budget is set.</div>
      </details>
      </div></div>`;
  }

  const fmtInt = (n) => (Number(n) || 0).toLocaleString('en-US');
  const fmtTok = (n) => {
    const v = Number(n) || 0;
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
      <span class="ui-muted ui-small">mode ${esc(s.mode || 'smart')} · conversations stay pinned to one account so its prompt cache stays warm; new ones spread by quota headroom. Change mode/thresholds in Settings.</span></div>
      <div class="ui-card-body">
      <div class="pq-kpis">
        ${cell('Selections', fmtInt(s.selections))}
        ${cell('Affinity hit rate', pct == null ? '—' : pct + '%')}
        ${cell('Pinned conversations', fmtInt(s.pins))}
        ${cell('Est. cache saved', fmtTok(s.estCacheSavedTokens) + ' tok')}
        ${cell('Cold ingest', fmtTok(s.coldIngestTokens) + ' tok')}
      </div>
      <div class="ui-small ui-muted">Affinity hits ${fmtInt(s.affinityHits)} · group hits ${fmtInt(s.affinityGroupHits)} ·
        pins broken for headroom ${fmtInt(s.affinityBroken)} · new conversations ${fmtInt(s.newConversations)} ·
        spreads ${fmtInt(s.spreads)} · pin TTL ${fmtInt(s.affinityTtlSeconds)}s ·
        break below ${Math.round((Number(s.breakHeadroomThreshold) || 0) * 100)}% headroom · hysteresis ${esc(s.hysteresis == null ? '—' : s.hysteresis)}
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
    const models = Array.isArray(l.models) ? l.models : [];
    const cooldowns = Array.isArray(l.cooldowns) ? l.cooldowns : [];
    if (!models.length && !cooldowns.length) {
      return `<div class="ui-card"><div class="ui-card-head"><h2>Learned rate limits</h2></div>
        <div class="ui-card-body ui-muted">Nothing learned yet — intervals appear after the gateway sees rate-limit (429) responses and narrows each provider+model limit from them.</div></div>`;
    }
    const dimLabel = { rpm: 'req/min', rpd: 'req/day', tpm: 'tok/min', tpd: 'tok/day', rph: 'req/hour', tph: 'tok/hour' };
    const rows = [];
    for (const m of models) {
      const dims = m.dimensions && typeof m.dimensions === 'object' ? Object.entries(m.dimensions) : [];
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
    return `<div class="ui-card"><div class="ui-card-head"><h2>Learned rate limits</h2>
      <span class="ui-muted ui-small">estimated from 429s — the true limit sits inside each range; pacing uses these, your own limits always win</span></div>
      <div class="ui-card-body">
      ${rows.length ? `<table class="ui-tbl"><thead><tr><th>Provider</th><th>Model</th><th>Limit</th>
        <th class="num">Estimated range</th><th class="num">Confidence</th><th class="num">Evidence</th></tr></thead>
        <tbody>${shown.join('')}</tbody></table>
        ${rows.length > shown.length ? `<div class="ui-small ui-muted">Showing ${shown.length} of ${rows.length} learned intervals.</div>` : ''}` : ''}
      ${cooldowns.length ? `<h3>Cooling down now (${cooldowns.length})</h3>
        <table class="ui-tbl"><thead><tr><th>Provider</th><th>Model</th><th>Account</th>
        <th class="num">Remaining</th><th>Reason</th></tr></thead><tbody>
        ${cooldowns.slice(0, 50).map((c) => `<tr><td>${esc(c.provider)}</td><td class="mono">${esc(c.model)}</td>
          <td class="mono">${esc(c.account)}</td>
          <td class="num">${c.probeClaimed ? 'probing' : Math.ceil((Number(c.cooldownRemainingMs) || 0) / 1000) + 's'}</td>
          <td>${esc(c.reason || '—')}${Number(c.level) ? ' · level ' + fmtInt(c.level) : ''}</td></tr>`).join('')}
        </tbody></table>` : ''}
      </div></div>`;
  }

  function detailHtml() {
    const pools = poolsHtml();
    const routing = selectionHtml() + learnedHtml();
    if (!pools && !routing && !state.detailError) {
      return state.detail ? '' : '<div class="ui-card"><div class="ui-card-body ui-muted">Reading pools and routing state…</div></div>';
    }
    return `<div class="pq-detail">
      ${state.detailError ? `<div class="ui-card"><div class="ui-card-body"><div class="ui-error" role="alert">${esc(state.detailError)}</div></div></div>` : ''}
      ${pools ? `<section class="pq-section" aria-labelledby="pq-pools-title">
        <div class="pq-section-head"><h2 id="pq-pools-title">Shared pools</h2>
          <span class="ui-muted">one budget drained by many accounts or models, shown together with provider quota because the tightest headroom wins</span>
          <span class="ui-chip pq-source">pools</span></div>${pools}</section>` : ''}
      ${routing ? `<section class="pq-section" aria-labelledby="pq-routing-title">
        <div class="pq-section-head"><h2 id="pq-routing-title">How routing uses quota</h2>
          <span class="ui-muted">account selection and limits learned from rate-limit responses</span></div>
        ${routing}</section>` : ''}
    </div>`;
  }

  async function loadDetail() {
    try {
      const [accountQuotas, opencodeUsage, opencodeFree, selection, learned, pools] = await Promise.all([
        api('/v1/account-quotas').catch(() => null),
        api('/v1/opencode-usage').catch(() => null),
        api('/v1/opencode-free').catch(() => null),
        api('/v1/quota/selection').catch(() => null),
        api('/v1/quota/learned').catch(() => null),
        api('/v1/quota/pools').catch(() => null),
      ]);
      state.pools = pools && Array.isArray(pools.pools) ? pools.pools : null;
      state.selection = selection;
      state.learned = learned;
      state.detail = { accountQuotas, opencodeUsage, opencodeFree };
      state.detailError = null;
    } catch (e) {
      state.detailError = (e && e.message) || 'Could not read account quotas';
    }
    paint();
  }

  async function refreshDetail(kind) {
    state.detailBusy = kind; paint();
    try {
      if (kind === 'usage') {
        const r = await api('/v1/opencode-usage/refresh', { method: 'POST' });
        say(r && r.ok === false ? (r.detail || 'Usage refresh failed') : 'Usage refreshed', !(r && r.ok === false));
      } else {
        const r = await api('/v1/opencode-free/refresh', { method: 'POST' });
        say(r && r.ok === false ? (r.detail || 'Directory refresh failed') : 'Directory refreshed', !(r && r.ok === false));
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
  function paint() {
    const sub = document.getElementById('pq-sub');
    if (sub) sub.textContent = subLine();
    const kpis = document.getElementById('pq-kpis');
    if (kpis) kpis.innerHTML = state.loading || state.error ? '' : kpiHtml();
    const det = document.getElementById('pq-detail');
    if (det) { det.innerHTML = detailHtml(); bind(det); }
    const list = document.getElementById('pq-list');
    if (list) { list.innerHTML = listHtml(); bind(list); }
    const tb = document.getElementById('pq-toolbar');
    if (tb) {
      tb.querySelectorAll('[data-sev]').forEach((b) => b.setAttribute('aria-pressed', b.dataset.sev === state.severity ? 'true' : 'false'));
    }
  }

  // ── data ─────────────────────────────────────────────────────────────────
  async function load() {
    try {
      const res = await api('/v1/provider-quotas');
      state.accounts = (res && res.accounts) || [];
      state.totals = (res && (res.summary || res.totals)) || { total: state.accounts.length };
      state.error = null;
    } catch (e) {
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
    await load();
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
        <button class="ui-iconbtn" data-act="close" title="Close" style="margin-left:auto">${icon('close')}</button>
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
    const first = scrim.querySelector('.ui-drawer-body input, .ui-drawer-body select');
    if (first) setTimeout(() => { try { first.focus(); } catch (e) { /* noop */ } }, 30);
    return scrim;
  }

  function openQuotaDrawer(a) {
    const body = `
      <div class="ui-eyebrow">Identity</div>
      <div class="ui-field"><label>Provider</label>
        <input class="ui-input" value="${esc(a.provider)}" disabled></div>

      <div class="ui-eyebrow">Classification</div>
      <div class="ui-field"><label for="pq-d-tier">Tier</label>
        <select class="ui-select" id="pq-d-tier">
          ${TIERS.map(([id, label]) => `<option value="${esc(id || 'unknown')}"${(a.tier || 'unknown') === (id || 'unknown') ? ' selected' : ''}>${esc(label)}</option>`).join('')}
        </select></div>
      <div class="ui-field"><label for="pq-d-auth">Auth kind</label>
        <select class="ui-select" id="pq-d-auth">
          ${[['apikey', 'API key'], ['oauth', 'OAuth']].map(([id, label]) => `<option value="${id}"${(a.authKind || 'apikey') === id ? ' selected' : ''}>${label}</option>`).join('')}
        </select></div>

      <div class="ui-eyebrow">Limits</div>
      <div class="ui-field"><label for="pq-d-cutoff">Cutoff (window hits)</label>
        <input class="ui-input" id="pq-d-cutoff" type="number" min="0" step="1" value="${a.cutoff == null ? '' : Number(a.cutoff)}" placeholder="empty = no threshold">
        <div class="ui-help">Severity turns warning, then critical, as window hits approach this number. Empty clears the override.</div></div>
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
    el.disabled = true;
    const numOrNull = (v) => (v.trim() === '' ? null : Number(v));
    const body = {
      tier: readVal(root, 'pq-d-tier') || 'unknown',
      auth_kind: readVal(root, 'pq-d-auth') || 'apikey',
      cutoff: numOrNull(readVal(root, 'pq-d-cutoff')),
      balance: numOrNull(readVal(root, 'pq-d-balance')),
      currency: readVal(root, 'pq-d-currency').trim() || null,
      note: readVal(root, 'pq-d-note').trim() || null,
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
    'acct-sort': (el) => { state.acctSort = el.dataset.sort || 'critical'; state.acctShown = 25; paint(); },
    density: (el) => { state.density = el.dataset.density || 'comfortable'; paint(); },
    'group-toggle': (el) => { const g = el.dataset.group;
      state.openGroups[g] = el.getAttribute('aria-expanded') !== 'true';
      paint(); },
    'group-more': (el) => { const g = el.dataset.group;
      state.groupShown[g] = (state.groupShown[g] || 25) + 50; paint(); },
    'list-more': () => { state.listShown += 50; paint(); },
    'top-toggle': (el) => { const g = el.dataset.group; state.topOpen[g] = !state.topOpen[g]; paint(); },
    'top-more': (el) => { const g = el.dataset.group; state.topShown[g] = (state.topShown[g] || 25) + 50; paint(); },
    'refresh-free': () => refreshDetail('free'),
    'pool-toggle': async (el) => {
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
      try {
        await api('/v1/quota/reset', { method: 'POST', headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ pool_id: el.dataset.pool }) });
        say('Pool usage reset');
      } catch (e) { say((e && e.message) || 'Reset failed', false); }
      await loadDetail();
    },
    'pool-delete': async (el) => {
      if (!window.uiArmConfirm(el)) return;
      try {
        await api('/v1/quota/pools/' + encodeURIComponent(el.dataset.pool), { method: 'DELETE' });
        say('Pool deleted');
      } catch (e) { say((e && e.message) || 'Delete failed', false); }
      await loadDetail();
    },
    'pool-create': async () => {
      const v = (id) => { const el = document.getElementById(id); return el ? el.value.trim() : ''; };
      const id = v('pq-pool-id');
      if (!id) { say('Pool id is required', false); return; }
      const limits = {};
      if (v('pq-pool-tpd')) limits.tpd = Number(v('pq-pool-tpd'));
      if (v('pq-pool-rpd')) limits.rpd = Number(v('pq-pool-rpd'));
      const body = { id, name: v('pq-pool-name') || id, enabled: true,
        unit: v('pq-pool-unit') || 'tokens', limits,
        members: v('pq-pool-members').split(',').map((x) => x.trim()).filter(Boolean)
          .map((connection_id) => ({ connection_id })) };
      if (v('pq-pool-rate')) body.units_per_1k_tokens = Number(v('pq-pool-rate'));
      try {
        await api('/v1/quota/pools', { method: 'POST', headers: { 'content-type': 'application/json' },
          body: JSON.stringify(body) });
        say('Pool ' + id + ' created');
      } catch (e) { say((e && e.message) || 'Create failed', false); return; }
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
    root.addEventListener('toggle', (e) => {
      const g = e.target.closest && e.target.closest('[data-group]');
      if (g) state.openGroups[g.dataset.group] = g.open;
    }, true);
    root.addEventListener('input', (e) => {
      if (e.target && e.target.id === 'pq-q') { state.q = e.target.value; state.listShown = 50; paint(); }
      if (e.target && e.target.id === 'pq-acct-q') {
        state.acctQ = e.target.value; state.acctShown = 25; paint();
        const q = document.getElementById('pq-acct-q');
        if (q) { q.focus(); q.setSelectionRange(q.value.length, q.value.length); }
      }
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
    ['overview', 'Provider quota', 'Live rate-window state and cutoffs'],
    ['limits', 'Limits', 'Budgets you configure per provider/account'],
    ['share', 'Sharing', 'How each budget splits across API keys'],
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
            <div class="ui-phead-sub">Provider quota is the live state; Limits are the budgets you set; Sharing is how a budget splits across keys.</div>
          </div>
        </div>
        <div class="ui-tabs" role="tablist" aria-label="Quota sections">
          ${QTABS.map(([id, label, sub]) => `<button type="button" role="tab" id="pq-tab-${id}"
            aria-selected="${qtab === id}" aria-controls="pq-section" data-qtab="${id}"
            title="${esc(sub)}">${esc(label)}</button>`).join('')}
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
            <span class="material-symbols-outlined">search</span>
            <input id="pq-q" type="search" placeholder="Search provider or note" value="${esc(state.q)}" autocomplete="off" spellcheck="false">
          </label>
          <div class="ui-seg" role="group" aria-label="Severity">
            ${SEVERITIES.map(([id, label]) => sevBtn(id, label)).join('')}
          </div>
          <span class="ui-spacer"></span>
          <button class="ui-btn ghost" data-act="clear-filters">${icon('filter_alt_off')}Clear</button>
          <button class="ui-btn primary" data-act="clear">${icon('refresh')}Refresh</button>
        </div>
        <div id="pq-kpis">${state.loading || state.error ? '' : kpiHtml()}</div>
        <div id="pq-list">${listHtml()}</div>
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
