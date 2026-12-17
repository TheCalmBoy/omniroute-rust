// pages/quota.js — Provider quota (limits) page.
//
// Replaces the legacy PAGES.quota renderer in app.js. Same conventions as
// pages/proxies.js: IIFE, page stylesheet through uiStyle, api() for fetches,
// esc() for interpolation, one toolbar row, four states (loading / empty /
// error with retry / populated).
//
// Backend (src/server/dashboard.rs):
//   GET  /v1/provider-quotas              {accounts:[…], totals:{total,critical,warning,healthy}}
//   POST /v1/provider-quotas/{provider}   {cutoff?, balance?, currency?, tier?, auth_kind?, note?}
//
// One row is one connected provider (or one override whose provider has no live
// registration). `windowHits` is the rate-window hit count; `cutoff` is the
// operator's threshold for this provider. severity is computed server-side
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
.pq-acts { display: flex; justify-content: flex-end; gap: 2px; opacity: .5; }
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
.pq-detail { display: grid; gap: var(--sp-3); margin-top: var(--sp-3); }
.pq-win { display: flex; align-items: center; gap: 8px; font-size: var(--fs-2); }
.pq-win .pq-bar { margin-left: 0; flex: 1 1 80px; }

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
    tier: '',
    detail: null,
    detailError: null,
    detailBusy: '',
  };

  const SEVERITIES = [['', 'All'], ['critical', 'Critical'], ['warning', 'Warning'], ['healthy', 'Healthy'], ['unknown', 'Unknown']];
  const TIERS = [['', 'All tiers'], ['free', 'Free'], ['paid', 'Paid'], ['unknown', 'Unknown']];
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

  function visible() {
    const q = state.q.trim().toLowerCase();
    return state.accounts.filter((a) => {
      if (state.severity && (a.severity || 'unknown') !== state.severity) return false;
      if (state.tier && (a.tier || 'unknown') !== state.tier) return false;
      if (!q) return true;
      return [a.provider, a.format, a.tier, a.authKind, a.note]
        .filter(Boolean).join(' ').toLowerCase().indexOf(q) >= 0;
    });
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

  function rowHtml(a) {
    const note = a.note ? ` title="${esc(a.note)}"` : '';
    return `<tr data-p="${esc(a.provider)}">
      <td><span class="pq-name"${note}>${esc(a.provider)}</span>
        <div class="ui-small ui-muted">${esc(a.format || '—')}${a.hasKey ? '' : ' · no key'}</div></td>
      <td class="pq-hide-sm">${esc(a.authKind || 'apikey')}</td>
      <td class="pq-hide-sm">${esc(a.tier || 'unknown')}</td>
      <td class="num pq-col-num">${usageCell(a)}</td>
      <td class="num pq-col-num pq-hide-sm">${Number(a.concurrent) || 0}</td>
      <td class="num pq-col-num pq-hide-sm">${Number(a.cooldownMs) > 0 ? Math.round(Number(a.cooldownMs) / 1000) + 's' : '—'}</td>
      <td class="pq-col-sev">${sevChip(a.severity)}</td>
      <td class="pq-col-acts"><div class="pq-acts">
        <button class="ui-iconbtn" data-act="edit" data-p="${esc(a.provider)}" title="Edit quota override">${icon('edit')}</button>
      </div></td>
    </tr>`;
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
    if (state.loading) return skeleton();
    if (state.error) return errorState();
    const rows = visible();
    if (!rows.length) return emptyState();
    return `<div class="ui-card">
      <table class="ui-tbl">
        <thead><tr>
          <th>Provider</th>
          <th class="pq-hide-sm">Auth</th>
          <th class="pq-hide-sm">Tier</th>
          <th class="num pq-col-num">Window hits</th>
          <th class="num pq-col-num pq-hide-sm">In flight</th>
          <th class="num pq-col-num pq-hide-sm">Cooldown</th>
          <th class="pq-col-sev">Severity</th>
          <th class="pq-col-acts"><span class="sr-only">Actions</span></th>
        </tr></thead>
        <tbody>${rows.map(rowHtml).join('')}</tbody>
      </table>
      <div class="ui-card-foot"><span class="ui-small ui-muted">${rows.length} of ${state.accounts.length} accounts · severity is computed from window hits against the cutoff</span></div>
    </div>`;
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

  function detailHtml() {
    if (state.detailError) return `<div class="ui-card"><div class="ui-card-body"><div class="ui-error" role="alert">${esc(state.detailError)}</div></div></div>`;
    const d = state.detail;
    if (!d) return '<div class="ui-card"><div class="ui-card-body ui-muted">Reading account quotas…</div></div>';
    const groups = (d.accountQuotas && d.accountQuotas.groups) || [];
    const acctRows = [];
    groups.forEach((g) => ((g && g.accounts) || []).forEach((a) => acctRows.push(a)));
    const acct = acctRows.length ? `<div class="ui-card">
      <div class="ui-card-head"><h2>Account quotas</h2><span class="ui-muted ui-small">per credential, upstream-reported</span><span class="ui-spacer"></span>
      <button class="ui-btn ghost" data-act="refresh-usage" ${state.detailBusy ? 'disabled' : ''}>${icon('refresh')}Refresh usage</button></div>
      <div class="ui-card-body" style="display:grid;gap:var(--sp-3)">${acctRows.map((a) => {
        const label = ((a.accounts || []).map((x) => x.account).filter(Boolean).join(', ')) || (a.providers || []).join(', ') || 'account';
        const wins = (a.windows || []).map((w) => `<div class="pq-win"><span style="min-width:64px">${esc(w.kind || '')}</span>
          <span class="pq-bar ${w.remainingPercent != null && w.remainingPercent <= 10 ? 'critical' : w.remainingPercent != null && w.remainingPercent <= 25 ? 'warning' : ''}"><span style="width:${Math.max(0, Math.min(100, Number(w.remainingPercent) || 0))}%"></span></span>
          <span class="num">${w.remainingPercent == null ? '—' : Math.round(w.remainingPercent) + '% left'}</span>
          <span class="ui-muted">${esc(resetText(w.resetsAtMs))}${w.status ? ' · ' + esc(w.status) : ''}</span></div>`).join('');
        const bal = a.balance != null ? `<span class="ui-chip">balance ${esc(a.balance)}${a.currency ? ' ' + esc(a.currency) : ''}</span>` : '';
        const manual = a.manualBalance != null ? `<span class="ui-chip">manual ${esc(a.manualBalance)}</span>` : '';
        return `<div><div style="display:flex;gap:6px;flex-wrap:wrap;align-items:center"><b>${esc(label)}</b>
          <span class="ui-muted ui-small">${esc((a.providers || []).join(', '))}${a.source ? ' · ' + esc(a.source) : ''}${a.fetchedAtMs ? ' · read ' + esc(relTime(a.fetchedAtMs)) : ''}</span>${bal}${manual}</div>
          ${a.error ? `<div class="ui-error">${esc(a.error)}</div>` : wins || '<div class="ui-muted ui-small">No windows reported.</div>'}</div>`;
      }).join('')}</div></div>`
      : `<div class="ui-card"><div class="ui-card-head"><h2>Account quotas</h2><span class="ui-spacer"></span>
        <button class="ui-btn ghost" data-act="refresh-usage" ${state.detailBusy ? 'disabled' : ''}>${icon('refresh')}Refresh usage</button></div>
        <div class="ui-card-body"><div class="ui-empty">${icon('account_balance_wallet')}<div>No per-account quota windows reported yet.</div></div></div></div>`;

    const sub = (d.opencodeUsage && d.opencodeUsage.usage) || null;
    const gated = Number(d.opencodeUsage && d.opencodeUsage.gatedForMs) || 0;
    const subWins = sub ? ['rolling', 'weekly', 'monthly'].map((k) => {
      const w = sub[k]; if (!w) return '';
      const used = w.used_percent != null ? w.used_percent : w.usedPercent;
      const rem = used == null ? null : 100 - Number(used);
      return `<div class="pq-win"><span style="min-width:64px">${k}</span>
        <span class="pq-bar ${rem != null && rem <= 10 ? 'critical' : rem != null && rem <= 25 ? 'warning' : ''}"><span style="width:${Math.max(0, Math.min(100, rem || 0))}%"></span></span>
        <span class="num">${rem == null ? '—' : Math.round(rem) + '% left'}</span>
        <span class="ui-muted">${esc(resetText(w.resets_at_ms || w.resetsAtMs))}${w.status ? ' · ' + esc(w.status) : ''}</span></div>`;
    }).join('') : '';
    const subCard = `<div class="ui-card">
      <div class="ui-card-head"><h2>OpenCode subscription</h2><span class="ui-muted ui-small">${sub && sub.fetchedAt ? 'read ' + esc(relTime(sub.fetchedAt)) : ''}${d.opencodeUsage && d.opencodeUsage.autoUpdate ? ' · auto-update ' + esc(d.opencodeUsage.ttlHours || '') + 'h' : ''}</span></div>
      <div class="ui-card-body" style="display:grid;gap:6px">
        ${gated > 0 ? `<div class="ui-error" role="alert">Lane gated for ${Math.ceil(gated / 60000)} min</div>` : ''}
        ${sub && sub.error ? `<div class="ui-error">${esc(sub.error)}</div>` : subWins || '<div class="ui-muted">No subscription usage reported.</div>'}
      </div></div>`;

    const free = d.opencodeFree || null;
    let freeCard = '';
    if (free) {
      const creds = (free.budget && free.budget.credentials) || [];
      const roster = free.roster || [];
      const denied = roster.filter((r) => !r.allowed);
      const exits = (free.egress && free.egress.exits) || [];
      freeCard = `<div class="ui-card">
        <div class="ui-card-head"><h2>OpenCode free lane</h2><span class="ui-muted ui-small">${esc(free.status || '')}${free.credentialMode ? ' · ' + esc(free.credentialMode) : ''}</span><span class="ui-spacer"></span>
        <button class="ui-btn ghost" data-act="refresh-free" ${state.detailBusy ? 'disabled' : ''}>${icon('refresh')}Refresh directory</button></div>
        <div class="ui-card-body" style="display:grid;gap:var(--sp-3)">
          <div style="display:flex;gap:6px;flex-wrap:wrap">
            <span class="ui-chip">${roster.filter((r) => r.allowed).length} allowed</span>
            <span class="ui-chip ${denied.length ? 'warn' : ''}">${denied.length} denied</span>
            <span class="ui-chip">${exits.length} egress exits</span>
            ${free.totals ? `<span class="ui-chip">${Number(free.totals.successes) || 0} ok · ${Number(free.totals.failures) || 0} failed</span>` : ''}
            ${free.directory ? `<span class="ui-chip">directory ${Number(free.directory.count) || 0} models${free.directory.error ? ' · error' : ''}</span>` : ''}
          </div>
          ${creds.map((c) => {
            const limit = Number(c.effectiveLimit != null ? c.effectiveLimit : c.limit) || 0;
            const used = Number(c.used) || 0;
            const rem = limit ? Math.max(0, Math.round((1 - used / limit) * 100)) : null;
            return `<div class="pq-win"><span style="min-width:120px" class="ui-mono ui-small">${esc(c.label || c.id || 'credential')}</span>
              <span class="pq-bar ${c.exhausted ? 'critical' : rem != null && rem <= 25 ? 'warning' : ''}"><span style="width:${rem == null ? 0 : rem}%"></span></span>
              <span class="num">${used}/${limit || '—'}</span>
              <span class="ui-muted">${c.exhausted ? 'exhausted' : ''}${c.cooldownMs ? ' cooldown ' + Math.ceil(c.cooldownMs / 1000) + 's' : ''}${c.inFlight ? ' · ' + c.inFlight + ' in flight' : ''} ${esc(resetText(c.resetsAtMs || c.resetAtMs))}</span></div>`;
          }).join('') || '<div class="ui-muted">No free-lane credentials.</div>'}
          ${denied.length ? `<div><div class="ui-eyebrow">Denied models</div>${denied.slice(0, 12).map((r) => `<div class="ui-small"><span class="ui-mono">${esc(r.id || r.model || '')}</span> <span class="ui-muted">${esc(r.reason || r.scoreReason || '')}${r.deniedUntil ? ' · until ' + esc(new Date(Number(r.deniedUntil)).toLocaleString()) : ''}</span></div>`).join('')}</div>` : ''}
        </div></div>`;
    }
    return `<div class="pq-detail">${acct}${subCard}${freeCard}</div>`;
  }

  async function loadDetail() {
    try {
      const [accountQuotas, opencodeUsage, opencodeFree] = await Promise.all([
        api('/v1/account-quotas').catch(() => null),
        api('/v1/opencode-usage').catch(() => null),
        api('/v1/opencode-free').catch(() => null),
      ]);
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
        say(r && r.ok === false ? (r.detail || 'Directory refresh failed') : 'Free-lane directory refreshed', !(r && r.ok === false));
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
      tb.querySelectorAll('[data-tier]').forEach((b) => b.setAttribute('aria-pressed', b.dataset.tier === state.tier ? 'true' : 'false'));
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
      state.tier = '';
      const q = document.getElementById('pq-q');
      if (q) q.value = '';
      paint();
    },
    sev: (el) => { state.severity = el.dataset.sev || ''; paint(); },
    tier: (el) => { state.tier = el.dataset.tier || ''; paint(); },
    'refresh-usage': () => refreshDetail('usage'),
    'refresh-free': () => refreshDetail('free'),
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
      if (e.target && e.target.id === 'pq-q') { state.q = e.target.value; paint(); }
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
      const tierBtn = (id, label) =>
        `<button data-act="tier" data-tier="${esc(id)}" aria-pressed="${state.tier === id ? 'true' : 'false'}">${esc(label)}</button>`;
      return `
        <div class="ui-small ui-muted" id="pq-sub" role="status">${esc(subLine())}</div>
        <div class="ui-card ui-toolbar" id="pq-toolbar">
          <label class="ui-search pq-search" for="pq-q">
            <span class="material-symbols-outlined">search</span>
            <input id="pq-q" type="search" placeholder="Search provider, tier, note" value="${esc(state.q)}" autocomplete="off" spellcheck="false">
          </label>
          <div class="ui-seg" role="group" aria-label="Severity">
            ${SEVERITIES.map(([id, label]) => sevBtn(id, label)).join('')}
          </div>
          <div class="ui-seg" role="group" aria-label="Tier">
            ${TIERS.map(([id, label]) => tierBtn(id, label)).join('')}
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
      const renderTab = async () => {
        root.querySelectorAll('[data-qtab]').forEach((b) => {
          b.setAttribute('aria-selected', String(b.dataset.qtab === qtab));
        });
        section.setAttribute('aria-labelledby', 'pq-tab-' + qtab);
        window.__quotaTab = qtab;
        history.replaceState(history.state, '', '/dashboard/quota' + (qtab === 'overview' ? '' : '?tab=' + qtab));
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
        b.addEventListener('click', () => { qtab = b.dataset.qtab; renderTab(); });
        b.addEventListener('keydown', (e) => {
          const ids = QTABS.map(([id]) => id);
          const i = ids.indexOf(qtab);
          let next = null;
          if (e.key === 'ArrowRight') next = ids[(i + 1) % ids.length];
          if (e.key === 'ArrowLeft') next = ids[(i - 1 + ids.length) % ids.length];
          if (e.key === 'Home') next = ids[0];
          if (e.key === 'End') next = ids[ids.length - 1];
          if (next) { e.preventDefault(); qtab = next; renderTab();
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
