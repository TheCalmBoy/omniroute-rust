// pages/combos.js — Lane 2: the Combos list with its ordered-target editor, and
// Combo Studio (the live routing cascade). Self-contained: it registers
// PAGES.combos / PAGES.combostudio, ships its own CSS through uiStyle() and
// leans only on the ui-* primitives. Classic script, no build step.
//
// Order is semantic here: for a priority combo the first reachable target
// serves the request, the rest are fallbacks — so the editor numbers its rows
// and the studio shows the resolved chain in position order.
//
// Every dynamic value that reaches innerHTML goes through app.js's esc()
// (attribute context included); markup is built from constant templates.
(function () {
  'use strict';

  // ── vocabulary ──────────────────────────────────────────────────────
  const STRATEGIES = [
    ['priority', 'Priority', 'Try each target in order; the first reachable one serves the request.'],
    ['failover', 'Failover', 'Like priority, but a failed attempt falls through to the next target.'],
    ['round-robin', 'Round robin', 'Rotate the head of the chain after every request.'],
    ['fill-first', 'Fill first', 'Keep draining the first healthy target until it cools down.'],
    ['weighted', 'Weighted', 'Share traffic by weight; the declared order breaks ties.'],
    ['random', 'Random', 'Pick a reachable target at random.'],
    ['least-used', 'Least used', 'Prefer the target with the fewest requests.'],
    ['p2c', 'Power of two', 'Sample two targets, take the faster one.'],
    ['cost-optimized', 'Cost optimised', 'Prefer the cheapest reachable target.'],
    ['context-optimized', 'Context optimised', 'Prefer the target with the largest context window.'],
    ['smart', 'Smart', 'Score cache affinity, quota headroom, load and latency.'],
    ['cache-optimized', 'Cache optimised', 'Smart scoring, keeping conversations on their warm prompt cache.'],
    ['quota-weighted', 'Quota weighted', 'Smart scoring, weighted by remaining quota headroom.'],
    ['reset-aware', 'Reset aware', 'Smart scoring; quota headroom stands in for reset-window order.'],
    ['lkgp', 'Last known good', 'Stay on the provider that answered last.'],
    ['auto', 'Auto', 'Score every connected provider on every request.'],
  ];
  const stratLabel = (id) => { const f = STRATEGIES.find((s) => s[0] === id); return f ? f[1] : (id || 'priority'); };
  const stratDesc = (id) => { const f = STRATEGIES.find((s) => s[0] === id); return f ? f[2] : ''; };

  const ICON = (name, style) => `<span class="material-symbols-outlined" aria-hidden="true"${style ? ` style="${style}"` : ''}>${name}</span>`;
  const nf = (n) => (Number(n) || 0).toLocaleString('en-US');
  const pct = (n) => `${Math.round((Number(n) || 0) * 10) / 10}%`;

  function ago(ms) {
    if (!ms) return '—';
    const s = Math.max(0, (Date.now() - ms) / 1000);
    if (s < 45) return 'just now';
    if (s < 3600) return `${Math.round(s / 60)}m ago`;
    if (s < 86400) return `${Math.round(s / 3600)}h ago`;
    return `${Math.round(s / 86400)}d ago`;
  }
  const wait = (ms) => (ms >= 60000 ? `${Math.round(ms / 60000)}m` : ms >= 1000 ? `${Math.round(ms / 1000)}s` : `${Math.max(0, Math.round(ms))}ms`);

  // Structured members are authoritative; older config combos only carry the
  // flat provider/model lists, so normalise both into one ordered shape.
  function targetsOf(combo) {
    if (!combo) return [];
    const raw = Array.isArray(combo.targets) ? combo.targets : [];
    if (raw.length) {
      return raw.map((t) => ({
        target: String((t && t.target) || ''),
        weight: Number((t && t.weight) || 0) || 0,
        quota: !!(t && t.fallback_only_on_quota_exhaustion),
        hidden: !!(t && t.hidden),
        label: (t && t.label) || '',
      })).filter((t) => t.target);
    }
    const flat = [];
    (combo.providers || []).forEach((p) => flat.push(String(p)));
    (combo.models || []).forEach((m) => flat.push(String(m)));
    return flat.filter(Boolean).map((target) => ({ target, weight: 0, quota: false, hidden: false, label: '' }));
  }

  function healthOf(combo) {
    const h = COMBO_HEALTH.get(combo.name);
    if (combo.enabled === false) return { kind: 'off', label: 'Disabled', reach: 0, total: 0 };
    if (!h) return { kind: 'unknown', label: 'Untracked', reach: 0, total: 0 };
    const states = Array.isArray(h.model_status) ? h.model_status : [];
    const total = states.length || (Array.isArray(h.members) ? h.members.length : 0);
    const reach = states.filter((s) => s && s.reachable).length;
    if (!total) return { kind: 'unknown', label: 'No targets', reach: 0, total: 0 };
    if (reach === total) return { kind: 'ok', label: 'Healthy', reach, total };
    if (reach === 0) return { kind: 'err', label: 'Down', reach, total };
    return { kind: 'warn', label: 'Degraded', reach, total };
  }
  const chipClass = (h) => (h.kind === 'ok' ? 'ok' : h.kind === 'warn' ? 'warn' : h.kind === 'err' ? 'err' : '');
  const dot = (h) => (['ok', 'warn', 'err'].includes(h.kind) ? '<span class="ui-dot" aria-hidden="true"></span>' : '');

  // ── page CSS ────────────────────────────────────────────────────────
  function pageCss() {
    if (typeof window.uiStyle !== 'function') return;
    window.uiStyle('combos', `
      /* combos list */
      .cb-scroll { overflow-x: auto; }
      .cb-tbl { min-width: 420px; }
      .cb-tbl .cb-col-last { width: 96px; }
      .cb-sort { background: none; border: 0; color: inherit; font: inherit; cursor: pointer; padding: 0; display: inline-flex; align-items: center; gap: 3px; }
      .cb-sort .material-symbols-outlined { font-size: 13px; opacity: .55; }
      .cb-sort[data-active="true"] { color: var(--color-text-main); }
      .cb-sort[data-active="true"] .material-symbols-outlined { opacity: 1; color: var(--color-primary); }
      .cb-name { display: flex; align-items: center; gap: 6px; min-width: 0; }
      .cb-name-btn { background: none; border: 0; padding: 0; font: inherit; font-size: var(--fs-3); font-weight: 550; color: var(--color-text-main); cursor: pointer; max-width: 300px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
      .cb-name-btn:hover { color: var(--color-primary); }
      .cb-tbl tbody td { white-space: nowrap; }
      .cb-empty-row { padding: var(--sp-3) var(--sp-2); border: 0; height: auto; }
      @media (max-width: 860px) {
        .cb-tbl .cb-col-strategy, .cb-tbl .cb-col-last { display: none; }
      }
      @media (max-width: 560px) {
        .cb-tbl .cb-col-targets { display: none; }
        .cb-name-btn { max-width: 150px; }
      }

      /* toolbar: one row on desktop, two on a phone */
      @media (max-width: 640px) {
        #cb-page .ui-toolbar, #cs-page .ui-toolbar { flex-wrap: wrap; overflow: visible; row-gap: var(--sp-2); }
        #cb-page .ui-toolbar .ui-search, #cs-page .ui-toolbar .ui-search { flex: 1 1 100%; min-width: 0; }
      }

      /* editor rows */
      .cb-sect { display: flex; flex-direction: column; gap: var(--sp-2); border-top: 1px solid var(--table-cell-border); padding-top: var(--sp-3); }
      .cb-sect-head { display: flex; align-items: center; gap: var(--sp-2); }
      .cb-sect-head .ui-small { margin-left: auto; }
      .cb-thead { display: grid; grid-template-columns: 32px minmax(0, 1fr) 64px 84px; gap: var(--sp-2); padding: 0 var(--sp-2); font-size: var(--fs-1); color: var(--color-text-muted); }
      .cb-thead span:nth-child(3) { text-align: right; }
      .cb-list { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; max-height: 340px; overflow-y: auto; }
      .cb-trow { display: grid; grid-template-columns: 32px minmax(0, 1fr) 64px 84px; grid-template-areas: "ord main weight acts"; align-items: center; gap: var(--sp-2); height: 40px; padding: 0 var(--sp-2); border-bottom: 1px solid var(--table-cell-border); }
      .cb-trow:hover { background: var(--table-row-hover); }
      .cb-trow.is-drag { opacity: .4; }
      .cb-trow.is-over-above { box-shadow: inset 0 2px 0 var(--color-primary); }
      .cb-trow.is-over-below { box-shadow: inset 0 -2px 0 var(--color-primary); }
      .cb-grip { grid-area: ord; display: flex; align-items: center; gap: 1px; cursor: grab; }
      .cb-grip .material-symbols-outlined { font-size: 14px; opacity: .4; }
      .cb-ord { font-variant-numeric: tabular-nums; font-weight: 650; font-size: var(--fs-2); width: 13px; text-align: right; }
      .cb-tmain { grid-area: main; display: flex; align-items: center; gap: 6px; min-width: 0; }
      .cb-target { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: var(--fs-2); color: var(--color-text-main); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
      .cb-badge { height: 18px; padding: 0 6px; border-radius: 999px; border: 1px solid var(--color-border); background: none; color: var(--color-text-muted); font: inherit; font-size: 10px; line-height: 16px; cursor: pointer; white-space: nowrap; }
      .cb-badge[aria-pressed="true"] { color: var(--ui-warn); background: var(--ui-warn-bg); border-color: transparent; }
      .cb-badge.cb-badge-quiet[aria-pressed="true"] { color: var(--color-text-main); background: var(--color-bg-alt); }
      .cb-weight { grid-area: weight; display: flex; justify-content: flex-end; }
      .cb-weight input { width: 100%; height: 26px; text-align: right; font: inherit; font-size: var(--fs-2); font-variant-numeric: tabular-nums; background: var(--color-bg-alt); border: 1px solid var(--color-border); border-radius: var(--r-1); color: var(--color-text-main); padding: 0 6px; }
      .cb-tacts { grid-area: acts; display: flex; gap: 2px; justify-content: flex-end; }
      .cb-add { display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: var(--sp-2); align-items: center; }
      @media (max-width: 560px) {
        .cb-thead { display: none; }
        .cb-trow { grid-template-columns: 26px minmax(0, 1fr) auto; grid-template-areas: "ord main acts" "ord weight acts"; height: auto; min-height: 44px; padding: var(--sp-2); row-gap: 2px; }
        .cb-weight { justify-content: flex-start; }
        .cb-weight input { width: 64px; }
      }

      /* combos: preset catalog */
      .cb-tpl-id { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: var(--fs-2); }

      /* combo studio */
      .cs-cols { display: grid; grid-template-columns: 250px minmax(0, 1fr) 320px; align-items: stretch; }
      .cs-col { min-width: 0; padding: var(--sp-3) var(--sp-4); display: flex; flex-direction: column; gap: var(--sp-2); }
      .cs-col + .cs-col { border-left: 1px solid var(--table-cell-border); }
      .cs-col h3 { margin: 0; font-size: var(--fs-3); font-weight: 650; display: flex; align-items: center; gap: 6px; letter-spacing: -0.01em; }
      .cs-picks { display: flex; flex-direction: column; gap: 2px; }
      .cs-pick { display: flex; align-items: center; gap: var(--sp-2); height: 34px; padding: 0 var(--sp-2); border: 0; border-radius: var(--r-1); background: none; color: var(--color-text-main); font: inherit; font-size: var(--fs-3); cursor: pointer; text-align: left; min-width: 0; }
      .cs-pick:hover { background: var(--table-row-hover); }
      .cs-pick[aria-pressed="true"] { background: var(--color-bg-alt); box-shadow: inset 0 0 0 1px var(--color-border); font-weight: 550; }
      .cs-pick .cs-pickname { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
      .cs-pick .ui-small { margin-left: auto; }
      .cs-dot { width: 6px; height: 6px; border-radius: 999px; background: var(--ui-err); flex: 0 0 auto; }
      .cs-dot.ok { background: var(--ui-ok); }
      .cs-chain { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; }
      .cs-node { display: grid; grid-template-columns: 26px minmax(0, 1fr) auto; align-items: center; gap: var(--sp-2); height: 40px; padding: 0 var(--sp-2); border-bottom: 1px solid var(--table-cell-border); }
      .cs-node.is-sel { background: var(--ci-color-accent-surface-subtle); }
      .cs-ord { font-variant-numeric: tabular-nums; color: var(--color-text-muted); font-size: var(--fs-2); text-align: right; }
      .cs-tmain { display: flex; flex-direction: column; min-width: 0; line-height: 1.3; }
      .cs-tmain code { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: var(--fs-2); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
      .cs-chips { display: flex; gap: 4px; align-items: center; }
      .cs-stat { display: flex; align-items: baseline; justify-content: space-between; gap: var(--sp-2); padding: 6px 0; border-bottom: 1px solid var(--table-cell-border); font-size: var(--fs-3); }
      .cs-stat b { font-variant-numeric: tabular-nums; font-weight: 650; }
      .cs-bymodel { display: flex; flex-direction: column; }
      .cs-bymodel > div { display: grid; grid-template-columns: minmax(0, 1fr) 58px 52px; gap: var(--sp-2); align-items: center; height: 32px; border-bottom: 1px solid var(--table-cell-border); font-size: var(--fs-2); }
      .cs-bymodel code { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; color: var(--color-text-muted); }
      .cs-bymodel .ui-num { text-align: right; }
      .cs-dry { border-top: 1px solid var(--table-cell-border); padding-top: var(--sp-2); display: flex; flex-direction: column; gap: 4px; }
      @media (max-width: 1080px) {
        .cs-cols { grid-template-columns: 1fr; }
        .cs-col + .cs-col { border-left: 0; border-top: 1px solid var(--table-cell-border); }
        .cs-picks { max-height: 240px; overflow-y: auto; }
      }
    `);
  }

  // ════════════════════════════════════════════════════════════════════
  // Combos list
  // ════════════════════════════════════════════════════════════════════
  const C = { status: 'loading', error: '', combos: [], presets: [], models: [], lastUsed: new Map(), q: '', filter: 'all', sort: 'last', dir: -1 };
  let COMBO_HEALTH = new Map();

  function sortTh(key, text, cls) {
    const active = C.sort === key;
    const icon = active ? (C.dir > 0 ? 'arrow_upward' : 'arrow_downward') : 'unfold_more';
    return `<th class="${cls || ''}" aria-sort="${active ? (C.dir > 0 ? 'ascending' : 'descending') : 'none'}"><button type="button" class="cb-sort" data-sort="${key}" data-active="${active}">${text}${ICON(icon)}</button></th>`;
  }

  function visibleCombos() {
    const q = C.q.trim().toLowerCase();
    let rows = C.combos.filter((c) => {
      if (q && !String(c.name || '').toLowerCase().includes(q) && !targetsOf(c).some((t) => t.target.toLowerCase().includes(q))) return false;
      if (C.filter === 'all') return true;
      const h = healthOf(c);
      return C.filter === 'healthy' ? h.kind === 'ok' : (h.kind === 'warn' || h.kind === 'err');
    });
    rows = rows.slice().sort((a, b) => {
      let d = 0;
      if (C.sort === 'name') d = String(a.name).localeCompare(String(b.name));
      else if (C.sort === 'targets') d = targetsOf(a).length - targetsOf(b).length;
      else if (C.sort === 'strategy') d = stratLabel(a.strategy).localeCompare(stratLabel(b.strategy));
      else if (C.sort === 'status') d = healthOf(a).kind.localeCompare(healthOf(b).kind);
      else d = (C.lastUsed.get(a.name) || 0) - (C.lastUsed.get(b.name) || 0);
      return d * C.dir || String(a.name).localeCompare(String(b.name));
    });
    return rows;
  }

  function rowHtml(c) {
    const h = healthOf(c);
    const targets = targetsOf(c);
    const chain = targets.map((t) => t.target).join(' → ');
    const ro = c.source === 'config';
    const nameBtn = `<button type="button" class="cb-name-btn" data-act="open" title="${esc(chain || c.name)}">${esc(c.name)}</button>`;
    return `<tr data-id="${esc(c.id)}">
      <td><div class="cb-name">${nameBtn}${ro ? '<span class="ui-chip">config</span>' : ''}</div></td>
      <td class="num cb-col-targets">${targets.length}</td>
      <td class="cb-col-strategy">${esc(stratLabel(c.strategy))}</td>
      <td><span class="ui-chip ${chipClass(h)}">${dot(h)}${esc(h.label)}${h.total ? ` ${h.reach}/${h.total}` : ''}</span></td>
      <td class="num ui-muted cb-col-last">${esc(ago(C.lastUsed.get(c.name)))}</td>
      <td><div class="ui-row-actions">
        <button type="button" class="ui-iconbtn" data-act="toggle" title="${ro ? 'Config combos are read-only' : (c.enabled === false ? 'Enable combo' : 'Disable combo')}" aria-label="${c.enabled === false ? 'Enable' : 'Disable'} ${esc(c.name)}" ${ro ? 'disabled' : ''}>${ICON(c.enabled === false ? 'toggle_off' : 'toggle_on')}</button>
        <button type="button" class="ui-iconbtn" data-act="test" title="Test cascade" aria-label="Test ${esc(c.name)}">${ICON('bolt')}</button>
        <button type="button" class="ui-iconbtn" data-act="dup" title="Duplicate" aria-label="Duplicate ${esc(c.name)}">${ICON('content_copy')}</button>
        <button type="button" class="ui-iconbtn" data-act="edit" title="${ro ? 'Config combos are read-only' : 'Edit'}" aria-label="Edit ${esc(c.name)}" ${ro ? 'disabled' : ''}>${ICON('edit')}</button>
        <button type="button" class="ui-iconbtn" data-act="del" title="${ro ? 'Config combos are read-only' : 'Delete'}" aria-label="Delete ${esc(c.name)}" ${ro ? 'disabled' : ''}>${ICON('delete')}</button>
      </div></td>
    </tr>`;
  }

  function skeletonRows(n) {
    const bar = (w) => `<div class="ui-skel" style="width:${w}"></div>`;
    return Array.from({ length: n }, () => `<tr>${[70, 24, 60, 54, 44, 60].map((w, i) => `<td class="${i === 1 || i === 4 ? 'num' : ''}">${bar(w + '%')}</td>`).join('')}</tr>`).join('');
  }

  function tableShell(inner) {
    return `<div class="cb-scroll"><table class="ui-tbl cb-tbl">
      <thead><tr>
        ${sortTh('name', 'Name')}
        ${sortTh('targets', 'Targets', 'num cb-col-targets')}
        ${sortTh('strategy', 'Strategy', 'cb-col-strategy')}
        ${sortTh('status', 'Status')}
        ${sortTh('last', 'Last used', 'num cb-col-last')}
        <th class="num"><span class="sr-only">Actions</span></th>
      </tr></thead>
      <tbody>${inner}</tbody>
    </table></div>`;
  }

  function renderCombosBody() {
    const host = $('cb-body');
    if (!host) return;
    if (C.status === 'loading') { host.innerHTML = tableShell(skeletonRows(5)); return; }
    if (C.status === 'error') {
      host.innerHTML = `<div style="padding:var(--sp-4)">
        <div class="ui-error">Could not load combos — ${esc(C.error)}</div>
        <div style="margin-top:var(--sp-3)"><button type="button" class="ui-btn" id="cb-retry">${ICON('refresh')}Retry</button></div>
      </div>`;
      return;
    }
    if (!C.combos.length) {
      host.innerHTML = `<div class="ui-empty">${ICON('account_tree')}
        <div>No combos yet. A combo is an ordered list of targets with a routing strategy.</div>
        <button type="button" class="ui-btn" id="cb-empty-new">${ICON('add')}New combo</button>
      </div>`;
      return;
    }
    const rows = visibleCombos();
    if (!rows.length) {
      host.innerHTML = `<div class="ui-empty">${ICON('filter_alt')}
        <div>No combo matches ${C.q.trim() ? `“${esc(C.q.trim())}”` : 'this filter'}.</div>
        <button type="button" class="ui-btn ghost" id="cb-clear">${ICON('close')}Clear filters</button>
      </div>`;
      return;
    }
    host.innerHTML = tableShell(rows.map(rowHtml).join(''));
  }

  function renderPresets() {
    const body = $('cb-tpl-body');
    if (!body) return;
    const count = $('cb-tpl-count');
    if (count) count.textContent = String(C.presets.length || 0);
    if (!C.presets.length) {
      body.innerHTML = `<div class="ui-empty ui-small">No auto-routing templates reported by this gateway.</div>`;
      return;
    }
    body.innerHTML = `<div class="cb-scroll"><table class="ui-tbl"><thead><tr>
        <th>Template</th><th>Title</th><th>Strategy</th><th>Tags</th><th class="num"><span class="sr-only">Actions</span></th>
      </tr></thead><tbody>${C.presets.map((t) => `<tr>
        <td><code class="cb-tpl-id">${esc(t.id)}</code></td>
        <td>${esc(t.title || t.id)}</td>
        <td class="ui-muted">${esc(stratLabel(t.strategy || 'weighted'))}</td>
        <td class="ui-small ui-muted">${esc((t.tags || []).slice(0, 2).join(' · ') || '—')}</td>
        <td><div class="ui-row-actions">
          <button type="button" class="ui-iconbtn" data-tpl="${esc(t.id)}" data-strategy="${esc(t.strategy || 'weighted')}" title="Snapshot into a static combo" aria-label="Snapshot ${esc(t.id)} into a static combo">${ICON('content_copy')}</button>
        </div></td>
      </tr>`).join('')}</tbody></table></div>`;
  }

  async function loadCombos() {
    C.status = 'loading';
    renderCombosBody();
    let managed = null;
    try {
      managed = await api('/v1/combos/managed');
    } catch (e) {
      C.status = 'error';
      C.error = (e && e.message) || 'request failed';
      renderCombosBody();
      return;
    }
    const [health, trace, models, presets] = await Promise.all([
      api('/v1/combo-health').catch(() => null),
      api('/v1/routing/trace?limit=200').catch(() => null),
      api('/v1/models').catch(() => null),
      api('/v1/combo-presets').catch(() => null),
    ]);
    C.combos = Array.isArray(managed && managed.combos) ? managed.combos : [];
    COMBO_HEALTH = new Map(((health && health.combos) || []).map((h) => [h.combo, h]));
    C.lastUsed = lastUsedFrom(trace);
    C.models = [...new Set(((models && models.data) || []).map((m) => m && m.id).filter(Boolean))].sort();
    C.presets = (presets && presets.templates) || [];
    C.status = 'ready';
    C.error = '';
    renderCombosBody();
    renderPresets();
  }

  // "Last used" has no field of its own on /v1/combo-health; the request trace
  // carries a timestamp per request, so the newest one per model name is the
  // honest answer. A combo that never served simply has no entry.
  function lastUsedFrom(trace) {
    const out = new Map();
    ((trace && trace.traces) || []).forEach((t) => {
      if (!t || !t.model || !t.ts_ms) return;
      if (t.ts_ms > (out.get(t.model) || 0)) out.set(t.model, t.ts_ms);
    });
    return out;
  }

  // ── drawer shell (shared by the editor and the test cascade) ─────────
  let drawerAbort = null;
  function closeDrawer() {
    const node = document.getElementById('cb-drawer');
    if (node) node.remove();
    if (drawerAbort) { drawerAbort.abort(); drawerAbort = null; }
  }

  function openDrawer(title, bodyHtml, footHtml) {
    closeDrawer();
    const host = document.getElementById('page') || document.body;
    const wrap = document.createElement('div');
    wrap.className = 'ui-scrim';
    wrap.id = 'cb-drawer';
    wrap.innerHTML = `<div class="ui-drawer" role="dialog" aria-modal="true" aria-labelledby="cb-drawer-title">
      <div class="ui-drawer-head"><h2 id="cb-drawer-title">${esc(title)}</h2>
        <button type="button" class="ui-iconbtn" data-close="1" aria-label="Close" style="margin-left:auto">${ICON('close')}</button>
      </div>
      <div class="ui-drawer-body">${bodyHtml}</div>
      <div class="ui-drawer-foot">${footHtml}</div>
    </div>`;
    host.appendChild(wrap);
    drawerAbort = new AbortController();
    const ac = drawerAbort.signal;
    wrap.addEventListener('click', (e) => { if (e.target === wrap) closeDrawer(); }, { signal: ac });
    wrap.querySelectorAll('[data-close="1"]').forEach((b) => b.addEventListener('click', closeDrawer, { signal: ac }));
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape') { e.preventDefault(); closeDrawer(); return; }
      if (e.key !== 'Tab') return;
      const items = [...wrap.querySelectorAll('button, input, select, textarea, [tabindex]:not([tabindex="-1"])')]
        .filter((el) => !el.disabled && el.offsetParent !== null);
      if (!items.length) return;
      const first = items[0];
      const last = items[items.length - 1];
      if (e.shiftKey && document.activeElement === first) { e.preventDefault(); last.focus(); }
      else if (!e.shiftKey && document.activeElement === last) { e.preventDefault(); first.focus(); }
    }, { signal: ac });
    return wrap;
  }

  // ── combo editor: name, strategy, ordered targets ───────────────────
  function openEditor(existing) {
    pageCss();
    const st = {
      id: existing && existing.id && !String(existing.id).startsWith('config:') ? existing.id : '',
      name: existing ? existing.name : '',
      strategy: (existing && existing.strategy) || 'priority',
      enabled: existing ? existing.enabled !== false : true,
      tags: existing ? [...(existing.tags || [])] : [],
      defModel: (existing && existing.default_model) || '',
      targets: targetsOf(existing),
    };

    const options = (() => {
      const groups = new Map();
      C.models.forEach((id) => {
        const cut = id.indexOf('/');
        const provider = cut > 0 ? id.slice(0, cut) : id;
        if (!groups.has(provider)) groups.set(provider, []);
        groups.get(provider).push(id);
      });
      return [...groups.keys()].sort().map((p) => `<optgroup label="${esc(p)}">
        ${groups.get(p).map((id) => `<option value="${esc(id)}">${esc(id)}</option>`).join('')}
      </optgroup>`).join('');
    })();

    const bodyHtml = `
      <div class="ui-field">
        <label for="cb-f-name">Combo name</label>
        <input class="ui-input" id="cb-f-name" value="${esc(st.name)}" placeholder="prod-coding" autocomplete="off" spellcheck="false">
        <div class="ui-help">Letters, numbers and <code>- _ . /</code>. Callers send this as the model id.</div>
      </div>
      <div class="ui-field">
        <label for="cb-f-strategy">Strategy</label>
        <select class="ui-select" id="cb-f-strategy">
          ${STRATEGIES.map(([id, label]) => `<option value="${id}"${id === st.strategy ? ' selected' : ''}>${esc(label)}</option>`).join('')}
        </select>
        <div class="ui-help" id="cb-f-strategy-help">${esc(stratDesc(st.strategy))}</div>
      </div>
      <details class="disclose" id="cb-f-adv" ${localStorage.getItem('combo.adv.open') === '1' ? 'open' : ''}>
        <summary>
          <span class="material-symbols-outlined chev" style="font-size:16px">chevron_right</span>
          Advanced
          <span class="hint" style="margin-left:auto">default model, tags</span>
        </summary>
        <div class="body">
          <div class="ui-field">
            <label for="cb-f-defmodel">Default model</label>
            <select class="ui-select" id="cb-f-defmodel">
              <option value="">First reachable target</option>
              ${options}
            </select>
            <div class="ui-help">What a caller receives when it names the combo without picking a member.</div>
          </div>
          <div class="ui-field">
            <label for="cb-f-tags">Tags</label>
            <input class="ui-input" id="cb-f-tags" value="${esc(st.tags.join(', '))}" placeholder="prod, coding" spellcheck="false" autocomplete="off">
            <div class="ui-help">Comma separated. Shown on the combo row to group related chains.</div>
          </div>
        </div>
      </details>
      <div class="cb-sect">
        <div class="cb-sect-head">
          <span class="ui-eyebrow">Ordered targets</span>
          <span class="ui-small ui-muted" id="cb-f-count"></span>
        </div>
        <div class="ui-help">The first reachable target serves the request; the rest are fallbacks. Drag a row or use its arrows to reorder.</div>
        <div class="cb-thead" aria-hidden="true"><span></span><span>Provider / model</span><span>Weight</span><span></span></div>
        <ul class="cb-list" id="cb-f-targets" aria-label="Targets, in routing order"></ul>
        <div class="cb-add">
          <select class="ui-select" id="cb-f-add" aria-label="Add a target from the model catalogue">
            <option value="">Add target…</option>
            ${options}
            <option value="__manual__">Manual model id…</option>
          </select>
          <button type="button" class="ui-btn ghost" id="cb-f-add-manual" hidden>Add</button>
        </div>
        <input class="ui-input" id="cb-f-manual" placeholder="provider/model or provider" aria-label="Manual target id" hidden>
        <div class="ui-small" id="cb-f-err" role="alert" hidden></div>
        <div class="sr-only" role="status" aria-live="polite" id="cb-f-live"></div>
      </div>`;

    const footHtml = `<button type="button" class="ui-btn ghost" data-close="1">Cancel</button>
      <button type="button" class="ui-btn primary" id="cb-f-save">${st.id ? 'Save combo' : 'Create combo'}</button>`;

    const wrap = openDrawer(st.id ? `Edit ${st.name}` : 'New combo', bodyHtml, footHtml);
    const list = wrap.querySelector('#cb-f-targets');
    const errBox = wrap.querySelector('#cb-f-err');
    const live = wrap.querySelector('#cb-f-live');

    const announce = (msg) => { if (live) live.textContent = msg; };
    const showErr = (msg) => {
      if (!errBox) return;
      if (!msg) { errBox.hidden = true; errBox.textContent = ''; return; }
      errBox.hidden = false;
      errBox.style.color = 'var(--ui-err)';
      errBox.textContent = msg;
    };

    function targetRow(t, i, n) {
      return `<li class="cb-trow" data-i="${i}" draggable="true">
        <span class="cb-grip" title="Drag to reorder step ${i + 1}">${ICON('drag_indicator')}<b class="cb-ord">${i + 1}</b></span>
        <span class="cb-tmain">
          <code class="cb-target" title="${esc(t.target)}">${esc(t.target)}</code>
          <button type="button" class="cb-badge" data-act="quota" aria-pressed="${t.quota}" title="Only try this target after a sibling runs out of quota">Fallback</button>
          <button type="button" class="cb-badge cb-badge-quiet" data-act="hidden" aria-pressed="${t.hidden}" title="Keep this target out of /v1/models; the chain still reaches it">Hidden</button>
        </span>
        <label class="cb-weight"><span class="sr-only">Weight for step ${i + 1}</span>
          <input type="number" min="0" max="100" step="0.5" value="${Number(t.weight) || 0}" data-i="${i}" aria-label="Weight for step ${i + 1}"></label>
        <span class="cb-tacts">
          <button type="button" class="ui-iconbtn" data-act="up" aria-label="Move step ${i + 1} up" title="Move up" ${i === 0 ? 'disabled' : ''}>${ICON('arrow_upward')}</button>
          <button type="button" class="ui-iconbtn" data-act="down" aria-label="Move step ${i + 1} down" title="Move down" ${i === n - 1 ? 'disabled' : ''}>${ICON('arrow_downward')}</button>
          <button type="button" class="ui-iconbtn" data-act="rm" aria-label="Remove step ${i + 1}" title="Remove">${ICON('close')}</button>
        </span>
      </li>`;
    }

    function paint(focusIdx) {
      if (!list) return;
      list.innerHTML = st.targets.length
        ? st.targets.map((t, i) => targetRow(t, i, st.targets.length)).join('')
        : `<li class="cb-empty-row ui-small ui-muted">No targets yet — pick one from the catalogue below.</li>`;
      const count = wrap.querySelector('#cb-f-count');
      if (count) count.textContent = `${st.targets.length} target${st.targets.length === 1 ? '' : 's'}`;
      if (typeof focusIdx === 'number' && st.targets.length) {
        const row = list.querySelector(`[data-i="${Math.max(0, Math.min(focusIdx, st.targets.length - 1))}"]`);
        if (row) {
          const up = row.querySelector('[data-act="up"]:not(:disabled)');
          const down = row.querySelector('[data-act="down"]:not(:disabled)');
          const rm = row.querySelector('[data-act="rm"]');
          (up || down || rm).focus();
        }
      }
    }

    function moveTo(from, insertAt) {
      if (from === insertAt || from + 1 === insertAt) return;
      const [item] = st.targets.splice(from, 1);
      const at = insertAt > from ? insertAt - 1 : insertAt;
      st.targets.splice(at, 0, item);
      paint(at);
      announce(`Step ${from + 1} moved to position ${at + 1} of ${st.targets.length}`);
    }

    paint();

    const ac = drawerAbort.signal;
    list.addEventListener('click', (e) => {
      const btn = e.target.closest('button[data-act]');
      if (!btn || !list.contains(btn)) return;
      const row = btn.closest('[data-i]');
      const i = Number(row && row.dataset.i);
      const t = st.targets[i];
      if (!t) return;
      const act = btn.dataset.act;
      if (act === 'quota') { t.quota = !t.quota; paint(i); announce(`Step ${i + 1} ${t.quota ? 'now only tries after quota exhaustion' : 'no longer quota-gated'}`); }
      else if (act === 'hidden') { t.hidden = !t.hidden; paint(i); }
      else if (act === 'up') { if (i > 0) moveTo(i, i - 1); }
      else if (act === 'down') { if (i < st.targets.length - 1) moveTo(i, i + 2); }
      else if (act === 'rm') {
        const label = t.target;
        st.targets.splice(i, 1);
        paint(Math.min(i, st.targets.length - 1));
        announce(`${label} removed`);
      }
    }, { signal: ac });

    list.addEventListener('change', (e) => {
      const input = e.target.closest('input[type="number"]');
      if (!input) return;
      const i = Number(input.dataset.i);
      const t = st.targets[i];
      if (!t) return;
      const v = Number(input.value);
      t.weight = Number.isFinite(v) ? Math.max(0, Math.min(100, v)) : 0;
    }, { signal: ac });

    // Drag-reorder. The up/down buttons are the keyboard path; this is the
    // pointer path, and it has to keep the numbering honest afterwards.
    let dragFrom = null;
    const clearOver = () => list.querySelectorAll('.is-over-above, .is-over-below').forEach((n) => n.classList.remove('is-over-above', 'is-over-below'));
    list.addEventListener('dragstart', (e) => {
      const row = e.target.closest('[data-i]');
      if (!row) return;
      dragFrom = Number(row.dataset.i);
      row.classList.add('is-drag');
      try { e.dataTransfer.setData('text/plain', String(dragFrom)); e.dataTransfer.effectAllowed = 'move'; } catch (_) { /* older engines */ }
    }, { signal: ac });
    list.addEventListener('dragover', (e) => {
      if (dragFrom == null) return;
      const row = e.target.closest('[data-i]');
      if (!row) return;
      e.preventDefault();
      try { e.dataTransfer.dropEffect = 'move'; } catch (_) { /* ignore */ }
      clearOver();
      const r = row.getBoundingClientRect();
      row.classList.add(e.clientY - r.top > r.height / 2 ? 'is-over-below' : 'is-over-above');
    }, { signal: ac });
    list.addEventListener('dragleave', (e) => { if (!list.contains(e.relatedTarget)) clearOver(); }, { signal: ac });
    list.addEventListener('drop', (e) => {
      if (dragFrom == null) return;
      const row = e.target.closest('[data-i]');
      if (!row) return;
      e.preventDefault();
      const over = Number(row.dataset.i);
      const r = row.getBoundingClientRect();
      const insertAt = over + (e.clientY - r.top > r.height / 2 ? 1 : 0);
      const from = dragFrom;
      dragFrom = null;
      clearOver();
      moveTo(from, insertAt);
    }, { signal: ac });
    list.addEventListener('dragend', () => {
      dragFrom = null;
      clearOver();
      list.querySelectorAll('.is-drag').forEach((n) => n.classList.remove('is-drag'));
    }, { signal: ac });

    const addSel = wrap.querySelector('#cb-f-add');
    const manual = wrap.querySelector('#cb-f-manual');
    const addBtn = wrap.querySelector('#cb-f-add-manual');
    const addTarget = (id) => {
      if (st.targets.some((t) => t.target === id)) { showErr(`${id} is already a step.`); return; }
      showErr('');
      st.targets.push({ target: id, weight: 0, quota: false, hidden: false, label: '' });
      paint(st.targets.length - 1);
      announce(`${id} added as step ${st.targets.length}`);
    };
    addSel.addEventListener('change', () => {
      const v = addSel.value;
      if (!v) return;
      if (v === '__manual__') {
        manual.hidden = false;
        addBtn.hidden = false;
        addSel.value = '';
        manual.focus();
        return;
      }
      addTarget(v);
      addSel.value = '';
    }, { signal: ac });
    addBtn.addEventListener('click', () => {
      const v = manual.value.trim();
      if (!v) return;
      addTarget(v);
      manual.value = '';
      manual.hidden = true;
      addBtn.hidden = true;
    }, { signal: ac });

    wrap.querySelector('#cb-f-strategy').addEventListener('change', (e) => {
      st.strategy = e.target.value;
      const help = wrap.querySelector('#cb-f-strategy-help');
      if (help) help.textContent = stratDesc(st.strategy);
    }, { signal: ac });
    wrap.querySelector('#cb-f-name').addEventListener('input', (e) => { st.name = e.target.value; }, { signal: ac });

    const adv = wrap.querySelector('#cb-f-adv');
    if (adv) adv.addEventListener('toggle', () => {
      try { localStorage.setItem('combo.adv.open', adv.open ? '1' : '0'); } catch (e) { /* private mode */ }
    }, { signal: ac });
    const defSel = wrap.querySelector('#cb-f-defmodel');
    if (defSel) {
      defSel.value = st.defModel;
      defSel.addEventListener('change', (e) => { st.defModel = e.target.value; }, { signal: ac });
    }
    const tagsIn = wrap.querySelector('#cb-f-tags');
    if (tagsIn) tagsIn.addEventListener('input', (e) => {
      st.tags = e.target.value.split(',').map((s) => s.trim()).filter(Boolean);
    }, { signal: ac });

    const saveBtn = wrap.querySelector('#cb-f-save');
    saveBtn.addEventListener('click', async () => {
      const name = String(st.name || '').trim();
      if (!/^[A-Za-z0-9_\-./]+$/.test(name)) { showErr('Use letters, numbers and - _ . / for the combo name.'); wrap.querySelector('#cb-f-name').focus(); return; }
      if (!st.targets.length) { showErr('Add at least one target before saving.'); return; }
      if (/^auto(\/|$)/.test(name)) { showErr('Names starting with auto are reserved by the built-in router.'); return; }
      showErr('');
      saveBtn.disabled = true;
      saveBtn.textContent = 'Saving…';
      const payload = {
        id: st.id,
        name,
        strategy: st.strategy,
        enabled: st.enabled,
        tags: st.tags,
        ...(st.defModel ? { default_model: st.defModel } : {}),
        providers: st.targets.map((t) => t.target),
        models: [],
        targets: st.targets.map((t) => ({
          target: t.target,
          weight: Number(t.weight) || 0,
          hidden: !!t.hidden,
          fallback_only_on_quota_exhaustion: !!t.quota,
          enabled: true,
          ...(t.label ? { label: t.label } : {}),
        })),
      };
      try {
        await api('/v1/combos/managed', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(payload) });
        toast(st.id ? `Combo ${name} saved` : `Combo ${name} created`);
        closeDrawer();
        loadCombos();
      } catch (e) {
        showErr((e && e.message) || 'Save failed');
        saveBtn.disabled = false;
        saveBtn.textContent = st.id ? 'Save combo' : 'Create combo';
      }
    }, { signal: ac });

    const nameInput = wrap.querySelector('#cb-f-name');
    if (nameInput) { nameInput.focus(); nameInput.select(); }
  }

  // ── test cascade (read-only; keeps the legacy dry-run action) ─────────
  async function openTest(combo) {
    pageCss();
    const wrap = openDrawer(`Test cascade — ${combo.name}`,
      `<div class="ui-small ui-muted">Resolving <code>${esc(combo.name)}</code> against the live circuit state…</div>
       <div class="ui-skel" style="height:14px;width:60%"></div>`,
      `<button type="button" class="ui-btn ghost" data-close="1">Close</button>`);
    const bodyEl = wrap.querySelector('.ui-drawer-body');
    let res = null;
    try {
      res = await api('/v1/combos/test', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ model: combo.name }) });
    } catch (e) {
      bodyEl.innerHTML = `<div class="ui-error">Resolve failed — ${esc((e && e.message) || 'request failed')}</div>`;
      return;
    }
    const chain = (res && res.candidates) || [];
    bodyEl.innerHTML = chain.length ? `
      <div class="ui-small ui-muted">Strategy <b>${esc(stratLabel(combo.strategy))}</b> · this is the chain a request would walk, in order.</div>
      <ol class="cs-chain">${chain.map((c, i) => {
        const ok = c.available !== false && !c.modelBanned;
        return `<li class="cs-node${i === 0 && ok ? ' is-sel' : ''}">
          <span class="cs-ord">${i + 1}</span>
          <span class="cs-tmain"><code>${esc(c.provider)}${c.model ? '/' + esc(c.model) : ''}</code>
            <span class="ui-small ui-muted">${i === 0 && ok ? 'first reachable' : 'fallback'}</span></span>
          <span class="cs-chips"><span class="ui-chip ${ok ? 'ok' : 'err'}"><span class="ui-dot"></span>${esc(c.modelBanned ? 'model banned' : ok ? 'reachable' : 'unavailable')}</span></span>
        </li>`;
      }).join('')}</ol>`
      : `<div class="ui-empty">${ICON('block')}<div>No resolved candidates — every member is unknown, hidden or cooling down.</div></div>`;
  }

  // ════════════════════════════════════════════════════════════════════
  // Combo Studio — three columns: picker, cascade, metrics
  // ════════════════════════════════════════════════════════════════════
  const S = { status: 'loading', error: '', combos: [], health: new Map(), q: '', sel: '', dry: null };
  let focusCombo = null; // handed over from the Combos list

  const comboByName = (name) => S.combos.find((c) => c.combo === name) || null;
  const healthRow = (name) => S.health.get(name) || null;
  const nCand = (c) => (Array.isArray(c && c.candidates) ? c.candidates : []);
  const isChosen = (c) => c.available !== false && !c.modelBanned && !(c.modelCooldownMs > 0);

  function candidateChip(c) {
    if (c.modelBanned) return `<span class="ui-chip err"><span class="ui-dot"></span>banned ${wait(c.modelCooldownMs || c.cooldownMs || 0)}</span>`;
    if (c.modelCooldownMs > 0) return `<span class="ui-chip warn"><span class="ui-dot"></span>cooling ${wait(c.modelCooldownMs)}</span>`;
    if (c.available === false) return `<span class="ui-chip err"><span class="ui-dot"></span>provider down${c.cooldownMs ? ' ' + wait(c.cooldownMs) : ''}</span>`;
    if (c.hasKey === false) return `<span class="ui-chip warn"><span class="ui-dot"></span>no key</span>`;
    return `<span class="ui-chip ok"><span class="ui-dot"></span>available</span>`;
  }

  function studioMid(sel) {
    if (!sel) return `<h3>Cascade</h3><div class="ui-empty">${ICON('account_tree')}<div>Pick a combo on the left to see its chain.</div></div>`;
    const cands = nCand(sel);
    const h = healthRow(sel.combo);
    const head = `<h3>${esc(sel.combo)}
      <span class="ui-chip ${sel.healthy ? 'ok' : 'err'}"><span class="ui-dot"></span>${sel.healthy ? 'routing' : 'degraded'}</span></h3>
      <div class="ui-small ui-muted">The first reachable member serves; every later member is a fallback.</div>`;
    if (!cands.length) {
      return head + `<div class="ui-empty">${ICON('block')}<div>No resolved candidates — every member is unknown, hidden or cooling down.</div></div>`;
    }
    const chosen = cands.find(isChosen);
    return head + `<ol class="cs-chain">${cands.map((c, i) => `<li class="cs-node${c === chosen ? ' is-sel' : ''}">
        <span class="cs-ord">${i + 1}</span>
        <span class="cs-tmain">
          <code title="${esc(c.provider)}/${esc(c.model)}">${esc(c.provider)}/${esc(c.model)}</code>
          <span class="ui-small ui-muted">${c === chosen ? 'serving now' : 'fallback'}</span>
        </span>
        <span class="cs-chips">${candidateChip(c)}${c.supportsVision ? ICON('image', 'font-size:14px;opacity:.45') : ''}</span>
      </li>`).join('')}</ol>
      <div class="ui-small ui-muted">Context ${nf(sel.contextLength)} tokens · ${esc((sel.modalities || ['text']).join(' + '))}${h && h.resolved ? ` · resolves to ${h.resolved.length} target${h.resolved.length === 1 ? '' : 's'}` : ''}</div>`;
  }

  function studioSide(sel) {
    if (!sel) return `<h3>Requests</h3><div class="ui-small ui-muted">No combo selected.</div>`;
    const h = healthRow(sel.combo);
    const rows = h ? [
      ['Requests', nf(h.requests)],
      ['Success', pct(h.success_rate)],
      ['Latency', `${nf(h.avg_latency_ms)} ms`],
      ['Members ready', `${h.members_available || 0} / ${(h.model_status || []).length || (h.members || []).length}`],
      ['Errors', nf(h.errors)],
      ['Last used', ago(C.lastUsed.get(sel.combo))],
    ] : [['Requests', '—'], ['Success', '—'], ['Latency', '—']];
    const byModel = (h && Array.isArray(h.by_model)) ? h.by_model : [];
    const dry = S.dry && S.dry.name === sel.combo ? S.dry : null;
    return `<h3>Requests</h3>
      ${rows.map(([k, v]) => `<div class="cs-stat"><span class="ui-small ui-muted">${esc(k)}</span><b>${esc(v)}</b></div>`).join('')}
      ${byModel.length ? `<div class="ui-eyebrow" style="margin-top:var(--sp-2)">By model</div>
        <div class="cs-bymodel">${byModel.map((m) => `<div>
          <code title="${esc(m.model)}">${esc(m.model)}</code>
          <span class="ui-num">${nf(m.requests)}</span>
          <span class="ui-num ui-muted">${nf(m.avg_latency_ms)}ms</span>
        </div>`).join('')}</div>` : ''}
      ${dry ? `<div class="cs-dry">
        <div class="ui-eyebrow">Dry run</div>
        <div class="ui-small ui-muted">${dry.candidates.length} candidate${dry.candidates.length === 1 ? '' : 's'} resolved just now.</div>
        <ol class="cs-chain">${dry.candidates.slice(0, 6).map((c, i) => `<li class="cs-node">
          <span class="cs-ord">${i + 1}</span>
          <span class="cs-tmain"><code>${esc(c.provider)}${c.model ? '/' + esc(c.model) : ''}</code></span>
          <span class="cs-chips"><span class="ui-chip ${c.available === false || c.modelBanned ? 'err' : 'ok'}"><span class="ui-dot"></span>${esc(c.available === false || c.modelBanned ? 'unavailable' : 'reachable')}</span></span>
        </li>`).join('')}</ol>
      </div>` : ''}`;
  }

  function renderStudio() {
    const host = $('cs-cols');
    if (!host) return;
    if (S.status === 'loading') {
      host.innerHTML = ['', '', ''].map(() => `<div class="cs-col">
        <div class="ui-skel" style="width:50%"></div>
        ${Array.from({ length: 4 }, () => '<div class="ui-skel" style="height:22px;width:100%"></div>').join('')}
      </div>`).join('');
      return;
    }
    if (S.status === 'error') {
      host.innerHTML = `<div class="cs-col" style="grid-column:1/-1">
        <div class="ui-error">Could not load the live cascade — ${esc(S.error)}</div>
        <div><button type="button" class="ui-btn" id="cs-retry">${ICON('refresh')}Retry</button></div>
      </div>`;
      return;
    }
    if (!S.combos.length) {
      host.innerHTML = `<div class="cs-col" style="grid-column:1/-1"><div class="ui-empty">${ICON('account_tree')}
        <div>No combos to inspect yet. Create one, then watch its cascade here.</div>
        <button type="button" class="ui-btn" data-goto="combos">Go to Combos</button>
      </div></div>`;
      return;
    }
    const q = S.q.trim().toLowerCase();
    const picks = S.combos.filter((c) => !q || String(c.combo).toLowerCase().includes(q))
      .slice().sort((a, b) => String(a.combo).localeCompare(String(b.combo)));
    const sel = comboByName(S.sel) || picks[0] || S.combos[0] || null;
    if (sel) S.sel = sel.combo;
    host.innerHTML = `
      <div class="cs-col">
        <h3>Combos <span class="ui-chip">${S.combos.length}</span></h3>
        <div class="cs-picks">${picks.length ? picks.map((c) => `<button type="button" class="cs-pick" data-pick="${esc(c.combo)}" aria-pressed="${c.combo === S.sel}">
          <span class="cs-dot${c.healthy ? ' ok' : ''}" aria-hidden="true"></span>
          <span class="cs-pickname">${esc(c.combo)}</span>
          <span class="ui-small ui-muted ui-num">${nCand(c).length}</span>
        </button>`).join('') : `<div class="ui-small ui-muted" style="padding:var(--sp-2)">No combo matches that search.</div>`}</div>
      </div>
      <div class="cs-col">${studioMid(sel)}</div>
      <div class="cs-col">${studioSide(sel)}</div>`;
  }

  async function loadStudio() {
    S.status = 'loading';
    renderStudio();
    let studio = null;
    try {
      studio = await api('/v1/combo-studio');
    } catch (e) {
      S.status = 'error';
      S.error = (e && e.message) || 'request failed';
      renderStudio();
      return;
    }
    const [health, trace] = await Promise.all([
      api('/v1/combo-health').catch(() => null),
      api('/v1/routing/trace?limit=200').catch(() => null),
    ]);
    S.combos = Array.isArray(studio && studio.combos) ? studio.combos : [];
    S.health = new Map(((health && health.combos) || []).map((h) => [h.combo, h]));
    C.lastUsed = lastUsedFrom(trace);
    if (focusCombo && S.combos.some((c) => c.combo === focusCombo)) S.sel = focusCombo;
    focusCombo = null;
    if (!S.sel || !S.combos.some((c) => c.combo === S.sel)) S.sel = S.combos.length ? S.combos[0].combo : '';
    S.dry = null;
    S.status = 'ready';
    S.error = '';
    renderStudio();
  }

  function syncFilter() {
    const seg = $('cb-filter');
    if (!seg) return;
    seg.querySelectorAll('button[data-f]').forEach((b) => b.setAttribute('aria-pressed', String(b.dataset.f === C.filter)));
  }

  // ════════════════════════════════════════════════════════════════════
  // registration
  // ════════════════════════════════════════════════════════════════════
  PAGES.combos = {
    title: 'Combos',
    body() {
      pageCss();
      return `<div class="ui-page" id="cb-page">
        <div class="ui-phead">
          <div class="ui-phead-main">
            <h1>Combos</h1>
            <div class="ui-phead-sub">Ordered targets under one model id — the first reachable target serves, the rest are fallbacks.</div>
          </div>
        </div>

        <div class="ui-card">
          <div class="ui-toolbar">
            <label class="ui-search">${ICON('search')}<input id="cb-q" type="search" placeholder="Search combos" aria-label="Search combos" autocomplete="off"></label>
            <div class="ui-seg" role="group" aria-label="Filter combos by health" id="cb-filter">
              <button type="button" data-f="all" aria-pressed="true">All</button>
              <button type="button" data-f="healthy" aria-pressed="false">Healthy</button>
              <button type="button" data-f="degraded" aria-pressed="false">Degraded</button>
            </div>
            <span class="ui-spacer"></span>
            <button type="button" class="ui-btn primary" id="cb-new">${ICON('add')}New combo</button>
          </div>
          <div id="cb-body"></div>
        </div>

        <div class="ui-card" id="cb-tpl-card">
          <div class="ui-card-head">
            <h2>Auto-routing catalog</h2>
            <span class="ui-chip" id="cb-tpl-count">0</span>
            <div class="ui-actions">
              <button type="button" class="ui-btn ghost" id="cb-tpl-toggle" aria-expanded="false" aria-controls="cb-tpl-body">Show templates</button>
            </div>
          </div>
          <div id="cb-tpl-body" hidden></div>
        </div>
      </div>`;
    },
    async after() {
      try {
        const page = $('cb-page');
        if (!page) return;
        const body = $('cb-body');
        const seg = $('cb-filter');

        if (body && body.dataset.wired !== '1') {
          body.dataset.wired = '1';
          body.addEventListener('click', async (e) => {
            if (e.target.closest('#cb-retry')) { loadCombos(); return; }
            if (e.target.closest('#cb-empty-new')) { openEditor(null); return; }
            if (e.target.closest('#cb-clear')) {
              C.q = '';
              C.filter = 'all';
              const q = $('cb-q');
              if (q) q.value = '';
              syncFilter();
              renderCombosBody();
              return;
            }
            const sortBtn = e.target.closest('.cb-sort');
            if (sortBtn) {
              const key = sortBtn.dataset.sort;
              C.dir = C.sort === key ? -C.dir : (key === 'last' ? -1 : 1);
              C.sort = key;
              renderCombosBody();
              return;
            }
            const btn = e.target.closest('button[data-act]');
            if (!btn) return;
            const tr = btn.closest('tr[data-id]');
            const combo = tr && C.combos.find((c) => c.id === tr.dataset.id);
            if (!combo) return;
            const act = btn.dataset.act;
            if (act === 'open') { focusCombo = combo.name; setPage('combostudio'); return; }
            if (act === 'edit') { if (combo.source !== 'config') openEditor(combo); return; }
            if (act === 'dup') { openEditor({ ...combo, id: '', name: `${combo.name}-copy`, source: 'managed' }); return; }
            if (act === 'test') { openTest(combo); return; }
            if (act === 'toggle') {
              if (combo.source === 'config') return;
              const next = combo.enabled === false;
              try {
                await api(`/v1/combos/managed/${encodeURIComponent(combo.id)}`, { method: 'PATCH', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ enabled: next }) });
                toast(`${combo.name} ${next ? 'enabled' : 'disabled'}`);
                loadCombos();
              } catch (err) { toast((err && err.message) || 'Toggle failed', false); }
              return;
            }
            if (act === 'del') {
              if (combo.source === 'config') return;
              if (!confirm(`Delete ${combo.name}? Requests naming it will fall through to the built-in router.`)) return;
              try {
                await api(`/v1/combos/managed/${encodeURIComponent(combo.id)}`, { method: 'DELETE' });
                toast(`${combo.name} deleted`);
                loadCombos();
              } catch (err) { toast((err && err.message) || 'Delete failed', false); }
            }
          });
        }

        if (seg && seg.dataset.wired !== '1') {
          seg.dataset.wired = '1';
          seg.addEventListener('click', (e) => {
            const b = e.target.closest('button[data-f]');
            if (!b) return;
            C.filter = b.dataset.f;
            syncFilter();
            renderCombosBody();
          });
        }

        const q = $('cb-q');
        if (q) q.addEventListener('input', () => { C.q = q.value; renderCombosBody(); });

        const tplToggle = $('cb-tpl-toggle');
        const tplBody = $('cb-tpl-body');
        if (tplToggle && tplBody && tplToggle.dataset.wired !== '1') {
          tplToggle.dataset.wired = '1';
          tplToggle.addEventListener('click', () => {
            const open = tplBody.hidden;
            tplBody.hidden = !open;
            tplToggle.setAttribute('aria-expanded', String(open));
            tplToggle.textContent = open ? 'Hide templates' : 'Show templates';
          });
        }
        if (tplBody && tplBody.dataset.wired !== '1') {
          tplBody.dataset.wired = '1';
          tplBody.addEventListener('click', async (e) => {
            const b = e.target.closest('[data-tpl]');
            if (!b) return;
            const id = b.dataset.tpl;
            b.disabled = true;
            try {
              const probe = await api('/v1/combos/test', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ model: id }) });
              const chain = (probe && probe.candidates) || [];
              if (!chain.length) { toast(`Nothing connected resolves ${id}`, false); b.disabled = false; return; }
              const providers = [...new Set(chain.map((c) => (c.model ? `${c.provider}/${c.model}` : c.provider)))];
              const name = `${id.replace(/^auto\//, '')}-snapshot`;
              await api('/v1/combos/managed', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ name, strategy: b.dataset.strategy || 'priority', providers, models: [], enabled: true }) });
              toast(`Created ${name} from ${id}`);
              loadCombos();
            } catch (err) {
              toast((err && err.message) || 'Snapshot failed', false);
              b.disabled = false;
            }
          });
        }

        const newBtn = $('cb-new');
        if (newBtn) newBtn.addEventListener('click', () => openEditor(null));

        syncFilter();
        loadCombos();
      } catch (e) {
        const host = $('cb-body');
        if (host) host.innerHTML = `<div style="padding:var(--sp-4)"><div class="ui-error">Combos page failed to start — ${esc((e && e.message) || e)}</div></div>`;
      }
    },
  };

  PAGES.combostudio = {
    title: 'Combo Studio',
    body() {
      pageCss();
      return `<div class="ui-page" id="cs-page">
        <div class="ui-phead">
          <div class="ui-phead-main">
            <h1>Combo Studio</h1>
            <div class="ui-phead-sub">Live cascade: what each combo resolves to right now, member by member, with its request counters beside it.</div>
          </div>
        </div>

        <div class="ui-card">
          <div class="ui-toolbar">
            <label class="ui-search">${ICON('search')}<input id="cs-q" type="search" placeholder="Search combos" aria-label="Search combos" autocomplete="off"></label>
            <span class="ui-spacer"></span>
            <button type="button" class="ui-btn ghost" id="cs-refresh">${ICON('refresh')}Refresh</button>
            <button type="button" class="ui-btn primary" id="cs-resolve">${ICON('bolt')}Resolve chain</button>
          </div>
          <div class="cs-cols" id="cs-cols"></div>
        </div>
      </div>`;
    },
    async after() {
      try {
        const host = $('cs-cols');
        if (!host) return;
        if (host.dataset.wired !== '1') {
          host.dataset.wired = '1';
          host.addEventListener('click', (e) => {
            if (e.target.closest('#cs-retry')) { loadStudio(); return; }
            const pick = e.target.closest('[data-pick]');
            if (pick) {
              S.sel = pick.dataset.pick;
              S.dry = null;
              renderStudio();
            }
          });
        }
        const q = $('cs-q');
        if (q) q.addEventListener('input', () => { S.q = q.value; renderStudio(); });
        const refresh = $('cs-refresh');
        if (refresh) refresh.addEventListener('click', () => loadStudio());
        const resolveBtn = $('cs-resolve');
        if (resolveBtn) resolveBtn.addEventListener('click', async () => {
          const sel = comboByName(S.sel);
          if (!sel) return;
          resolveBtn.disabled = true;
          try {
            const r = await api('/v1/combos/test', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ model: sel.combo }) });
            S.dry = { name: sel.combo, candidates: (r && r.candidates) || [] };
            renderStudio();
            toast(`${sel.combo}: ${S.dry.candidates.length} candidates`);
          } catch (err) {
            toast((err && err.message) || 'Resolve failed', false);
          } finally {
            resolveBtn.disabled = false;
          }
        });
        loadStudio();
      } catch (e) {
        const host = $('cs-cols');
        if (host) host.innerHTML = `<div class="cs-col" style="grid-column:1/-1"><div class="ui-error">Combo Studio failed to start — ${esc((e && e.message) || e)}</div></div>`;
      }
    },
  };
})();
