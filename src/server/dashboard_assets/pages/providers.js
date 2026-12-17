// pages/providers.js — Lane 1 (Providers).
//
// Registers PAGES.providers and replaces the legacy renderer in app.js. Every
// action the legacy page offered is preserved, re-homed into the box
// composition of the UI plan:
//
//   toolbar row → search · All/Configured/Errors · Filters (n) · Add provider
//   cards       → one card per provider, each holding a .ui-tbl of connections
//   drawer      → add/edit connection, per-connection models, import, results
//
// `PAGES`, `api`, `esc`, `toast`, `$` are classic-script top-level bindings
// from app.js; `uiStyle` arrives later (ui/boot.js loads after the page
// modules), so the stylesheet is injected here with the same tag id.
(function () {
  'use strict';

  // ── page stylesheet (Lane 0 owns ui/ui.css; this is page-only) ──────────
  const CSS = `
#pv-page { padding: 0 0 var(--sp-6); max-width: none; }
#pv-toolbar { position: relative; overflow: visible; border-bottom: 0; flex-wrap: nowrap; }
.pv-search { flex: 1 1 220px; max-width: 340px; min-width: 0; }
.pv-fwrap { position: relative; display: inline-flex; }
.pv-pop {
  position: absolute; top: calc(100% + 6px); left: 0; z-index: 40;
  width: 296px; max-width: calc(100vw - 40px);
  padding: var(--sp-3); display: grid; gap: var(--sp-3);
  background: var(--color-surface); border: 1px solid var(--color-border);
  border-radius: var(--r-2);
}
.pv-pop[hidden] { display: none; }
.pv-check { display: flex; align-items: center; gap: 6px; font-size: var(--fs-3); color: var(--color-text-main); }
.pv-check input[type="checkbox"] { accent-color: var(--color-primary); }
.pv-pop-foot { display: flex; justify-content: space-between; align-items: center; }

.pv-ghead {
  display: flex; align-items: center; gap: var(--sp-2);
  min-height: 44px; padding: var(--sp-2) var(--sp-4);
  border-bottom: 1px solid var(--table-cell-border);
}
.pv-logo {
  width: 26px; height: 26px; flex: 0 0 auto; border-radius: var(--r-1);
  display: grid; place-items: center; background: var(--color-bg-alt);
  border: 1px solid var(--color-border); color: var(--color-text-muted);
}
.pv-logo .material-symbols-outlined { font-size: 16px; }
.pv-ghead h2 {
  margin: 0; font-size: var(--fs-4); font-weight: 650; letter-spacing: -.01em;
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
}
.pv-chips { display: flex; align-items: center; gap: 6px; min-width: 0; overflow: hidden; }
.pv-gactions { margin-left: auto; display: flex; gap: 2px; opacity: .6; }
.pv-group:hover .pv-gactions, .pv-group:focus-within .pv-gactions { opacity: 1; }

.pv-name { display: block; max-width: 260px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.pv-key { white-space: nowrap; }
.pv-key .ui-mono { font-size: 11.5px; color: var(--color-text-muted); }
.pv-col-status { width: 112px; }
.pv-col-num { width: 76px; text-align: right; }
.pv-col-sync { width: 96px; text-align: right; }
.pv-col-acts { width: 200px; }
.pv-acts { display: flex; justify-content: flex-end; gap: 2px; opacity: .5; }
.ui-tbl tbody tr:hover .pv-acts, .ui-tbl tbody tr:focus-within .pv-acts { opacity: 1; }
.pv-group.pv-hl { outline: 2px solid var(--color-primary); outline-offset: -1px; }

.pv-facts { display: grid; grid-template-columns: 132px minmax(0, 1fr); gap: 4px var(--sp-3); font-size: var(--fs-2); }
.pv-facts dt { color: var(--color-text-muted); }
.pv-facts dd { margin: 0; color: var(--color-text-main); overflow-wrap: anywhere; }
.pv-empty-actions { display: flex; gap: var(--sp-2); justify-content: center; margin-top: var(--sp-1); }
.pv-import-errors { margin: var(--sp-2) 0 0; padding-left: 18px; display: grid; gap: 3px;
  max-height: 220px; overflow: auto; overflow-wrap: anywhere; }
.pv-import-errors .pv-err-idx { color: var(--ui-err); font-weight: 600; white-space: nowrap; }
.pv-avail-foot { display: flex; align-items: center; gap: var(--sp-2); }
.pv-mrow-model { display: flex; align-items: center; gap: 6px; min-width: 0; }
.pv-mrow-model .ui-mono { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.pv-caps { display: flex; flex-wrap: wrap; gap: 4px; margin-top: 3px; }
.pv-xrow { display: grid; grid-template-columns: minmax(110px,1fr) minmax(130px,1.2fr) auto; gap: 6px; align-items: center; margin-bottom: 6px; }
.pv-verdict { border: 1px solid var(--color-border); border-radius: var(--r-2); padding: var(--sp-3); display: grid; gap: 6px; font-size: var(--fs-2); }
@media (max-width: 560px) { .pv-xrow { grid-template-columns: 1fr; } }

.pv-tile { transition: border-color .15s ease, transform .15s ease; }
.pv-tile:hover { transform: translateY(-1px); }
.pv-tile-meta { display: flex; flex-wrap: wrap; gap: 4px; margin-top: 6px; }
.pv-active-filters { display: flex; gap: 6px; align-items: center; flex-wrap: wrap; margin: 0 0 var(--sp-3); }
.pv-advanced { border: 1px solid var(--color-border); border-radius: var(--r-2); padding: var(--sp-3); margin-top: var(--sp-2); }
.pv-advanced summary { cursor: pointer; font-weight: 600; font-size: var(--fs-3); }
@media (max-width: 860px) {
  #pv-toolbar { flex-wrap: wrap; }
  .pv-search { flex: 1 1 100%; max-width: none; }
  .pv-hide-sm { display: none !important; }
  .pv-col-acts { width: auto; }
  .pv-name { max-width: 42vw; }
}
@media (max-width: 560px) {
  .ui-phead-actions .ui-btn span:not(.material-symbols-outlined) { display: none; }
  .pv-logo { display: none; }
}
`;

  function injectCss() {
    if (typeof window.uiStyle === 'function') {
      try { window.uiStyle('providers', CSS); return; } catch (e) { /* fall through */ }
    }
    let el = document.getElementById('ui-style-providers');
    if (!el) {
      el = document.createElement('style');
      el.id = 'ui-style-providers';
      document.head.appendChild(el);
    }
    el.textContent = CSS;
  }
  injectCss();

  // ── vocabulary (mirrors the legacy page so filters mean the same thing) ──
  const CATS = [
    ['', 'All categories'],
    ['oauth', 'OAuth'],
    ['ide', 'IDE'],
    ['free', 'Free tier'],
    ['no-auth', 'No auth'],
    ['upstream-proxy', 'Upstream proxy'],
    ['apikey', 'API key'],
    ['compatible', 'Compatible'],
    ['webcookie', 'Web cookie'],
    ['search', 'Search'],
    ['webfetch', 'Web fetch'],
    ['audio', 'Audio'],
    ['local', 'Local'],
    ['cloudagent', 'Cloud agent'],
  ];
  const MEDIA = [
    ['', 'Any output'],
    ['image', 'Image'],
    ['video', 'Video'],
    ['music', 'Music'],
    ['tts', 'Text → speech'],
    ['stt', 'Speech → text'],
    ['embedding', 'Embedding'],
  ];
  const KIND_LABEL = {
    llm: 'Chat', embedding: 'Embed', image: 'Image', imageToText: 'I→T',
    tts: 'TTS', stt: 'STT', webSearch: 'Search', webFetch: 'Fetch',
    video: 'Video', music: 'Music',
  };
  const COMPAT_PREFIX = {
    openai: 'openai-compatible-',
    anthropic: 'anthropic-compatible-',
    cc: 'anthropic-compatible-cc-',
  };

  // ── state ────────────────────────────────────────────────────────────────
  const state = {
    loading: true,
    error: null,
    catalog: [],
    compat: [],
    conns: [],
    quotas: {},
    live: new Map(),
    modelCount: 0,
    q: '',
    mode: 'all',
    f: { cat: '', media: '', model: '', free: false, flat: false },
  };
  let catalogIdx = new Map();
  let highlight = null;

  const say = (m, ok) => { try { toast(m, ok !== false); } catch (e) { /* headless */ } };
  const num = (v) => (Number.isFinite(Number(v)) ? Number(v) : 0);

  function fmtDur(ms) {
    const s = Math.round(num(ms) / 1000);
    if (!s || s < 0) return '—';
    if (s < 60) return s + 's';
    const m = Math.floor(s / 60);
    if (m < 60) return m + 'm';
    const h = Math.floor(m / 60);
    if (h < 24) return h + 'h';
    return Math.floor(h / 24) + 'd';
  }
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
  const isCompatId = (id) => !!id && (id.indexOf('openai-compatible') === 0 || id.indexOf('anthropic-compatible') === 0);

  // ── derivation ───────────────────────────────────────────────────────────
  function rebuildIdx() {
    catalogIdx = new Map(state.catalog.map((p) => [p.id, p]));
  }
  function meta(id) {
    return catalogIdx.get(id)
      || state.compat.find((n) => n.id === id)
      || { id: id, name: id, icon: 'extension', serviceKinds: [], models: [] };
  }
  function secOf(p) {
    const id = (p && p.id) || '';
    if (isCompatId(id)) return 'compatible';
    if (p && p.ide) return 'ide';
    const c = (p && p.category) || '';
    if (c === 'oauth') return 'oauth';
    if (c === 'web-cookie') return 'webcookie';
    if (c === 'noauth') return 'no-auth';
    if (c === 'upstream-proxy') return 'upstream-proxy';
    if (c === 'cloud-agent') return 'cloudagent';
    if (c === 'local') return 'local';
    if (c === 'search') return 'search';
    if (c === 'audio') return 'audio';
    if (p && (p.aggregator || c === 'aggregator')) return 'aggregators';
    if (p && p.enterprise) return 'enterprise';
    if (p && p.imageOnly) return 'image';
    if (p && p.videoGen) return 'video';
    if (p && p.embeddingRerank) return 'embedding';
    return 'apikey';
  }
  function inCat(p, cat) {
    if (!cat) return true;
    if (cat === 'free') return !!p.freeTier;
    if (cat === 'webfetch') return ((p.serviceKinds || [])).indexOf('webFetch') >= 0;
    return secOf(p) === cat;
  }
  function mediaHit(p, mk) {
    const kinds = p.serviceKinds || [];
    if (mk === 'image') return kinds.indexOf('image') >= 0 || kinds.indexOf('imageToText') >= 0;
    return kinds.indexOf(mk) >= 0;
  }
  function needsKey(p) {
    const sec = secOf(p);
    return sec !== 'no-auth';
  }
  function rowStatus(c, p) {
    const cd = num(p && p.cooldownMs);
    if (!c.enabled) return { k: 'off', label: 'Disabled', cls: '' };
    if (cd > 0) return { k: 'cooldown', label: 'Cooldown', cls: 'warn' };
    if (!c.api_key && !c.baseUrl && needsKey(p)) return { k: 'nokey', label: 'No key', cls: 'err' };
    return { k: 'ok', label: 'Connected', cls: 'ok' };
  }
  function groupStats(conns, p) {
    const out = { ok: 0, err: 0, off: 0, errors: 0, cd: num(p && p.cooldownMs) };
    conns.forEach((c) => {
      const st = rowStatus(c, p);
      if (st.k === 'ok') out.ok += 1;
      else if (st.k === 'off') out.off += 1;
      else out.err += 1;
    });
    out.errors = out.err + (out.cd > 0 ? 1 : 0);
    return out;
  }
  function textHit(p, conns, q) {
    const hay = [p.name, p.id, p.alias].concat((p.models || []).slice(0, 80));
    conns.forEach((c) => { hay.push(c.name, c.id, c.baseUrl, c.apiType); });
    return hay.some((x) => x && String(x).toLowerCase().indexOf(q) >= 0);
  }
  function visibleGroups() {
    const q = state.q.trim().toLowerCase();
    const mq = state.f.model.trim().toLowerCase();
    const byProv = new Map();
    state.conns.forEach((c) => {
      if (!byProv.has(c.provider)) byProv.set(c.provider, []);
      byProv.get(c.provider).push(c);
    });
    const groups = [];
    byProv.forEach((conns, pid) => {
      const p = meta(pid);
      if (!inCat(p, state.f.cat)) return;
      if (state.f.free && !p.freeTier) return;
      if (state.f.media && !mediaHit(p, state.f.media)) return;
      if (mq && (p.models || []).join(' ').toLowerCase().indexOf(mq) < 0) return;
      if (q && !textHit(p, conns, q)) return;
      const st = groupStats(conns, p);
      if (state.mode === 'errors' && !st.errors) return;
      groups.push({ id: pid, p: p, conns: conns, st: st });
    });
    groups.sort((a, b) => (b.st.errors - a.st.errors)
      || (b.conns.length - a.conns.length)
      || String(a.p.name).localeCompare(String(b.p.name)));

    let avail = [];
    if (state.mode === 'all' && !state.f.flat) {
      const have = new Set(Array.from(byProv.keys()));
      avail = state.catalog.filter((p) => {
        if (have.has(p.id)) return false;
        if (!inCat(p, state.f.cat)) return false;
        if (state.f.free && !p.freeTier) return false;
        if (state.f.media && !mediaHit(p, state.f.media)) return false;
        if (mq && (p.models || []).join(' ').toLowerCase().indexOf(mq) < 0) return false;
        if (q && [p.name, p.id, p.alias].concat(p.models || []).every((x) => !x || String(x).toLowerCase().indexOf(q) < 0)) return false;
        return true;
      }).sort((a, b) => String(a.name).localeCompare(String(b.name)));
    }
    return { groups: groups, avail: avail };
  }

  // ── markup ───────────────────────────────────────────────────────────────
  const icon = (name) => `<span class="material-symbols-outlined">${name}</span>`;

  function chip(label, cls, withDot) {
    return `<span class="ui-chip ${cls || ''}">${withDot ? '<span class="ui-dot"></span>' : ''}${esc(label)}</span>`;
  }

  function skeleton() {
    let cards = '';
    for (let i = 0; i < 3; i += 1) {
      cards += `<section class="ui-card pv-group">
        <div class="pv-ghead">
          <span class="ui-skel" style="width:26px;height:26px;border-radius:9px"></span>
          <span class="ui-skel" style="width:${120 + i * 40}px"></span>
        </div>
        <div style="padding:var(--sp-3) var(--sp-4);display:grid;gap:10px">
          <span class="ui-skel" style="width:100%"></span>
          <span class="ui-skel" style="width:92%"></span>
          <span class="ui-skel" style="width:74%"></span>
        </div>
      </section>`;
    }
    return cards;
  }

  function errorState() {
    return `<div class="ui-card"><div class="ui-card-body">
      <div class="ui-error" style="display:flex;align-items:center;gap:var(--sp-2)">
        ${icon('error')}<span style="flex:1">Could not load providers — ${esc(state.error || 'unknown error')}</span>
        <button class="ui-btn ghost" data-act="retry">${icon('refresh')}Retry</button>
      </div>
    </div></div>`;
  }

  function emptyState(kind) {
    if (kind === 'none') {
      return `<div class="ui-card"><div class="ui-empty" style="min-height:118px">
        ${icon('dns')}
        <div>No provider is connected yet — add one to start routing.</div>
        <div class="pv-empty-actions">
          <button class="ui-btn ghost" data-act="add">${icon('add')}Add provider</button>
          <button class="ui-btn ghost" data-act="import">${icon('upload_file')}Import from file</button>
        </div>
      </div></div>`;
    }
    return `<div class="ui-card"><div class="ui-empty" style="min-height:118px">
      ${icon('search_off')}
      <div>Nothing matches these filters${state.q ? ` — “${esc(state.q)}”` : ''}.</div>
      <div class="pv-empty-actions"><button class="ui-btn ghost" data-act="clear-filters">Clear filters</button></div>
    </div></div>`;
  }

  function groupHead(g) {
    const st = g.st;
    const chips = [];
    if (st.ok) chips.push(chip(st.ok + ' connected', 'ok', true));
    if (st.err) chips.push(chip(st.err + (st.err === 1 ? ' error' : ' errors'), 'err', true));
    if (st.off) chips.push(chip(st.off + ' disabled'));
    if (st.cd > 0) chips.push(chip('cooldown ' + fmtDur(st.cd), 'warn', true));
    const q = state.quotas[g.id];
    if (q && (q.severity === 'critical' || q.severity === 'warning')) {
      chips.push(chip('quota ' + q.severity, q.severity === 'critical' ? 'err' : 'warn'));
    }
    const models = (g.p.models || []).length;
    if (models) chips.push(chip(models + ' models'));
    const risk = g.p.risk ? ' — usage caveats (check the provider terms)' : '';
    return `<div class="pv-ghead">
      <span class="pv-logo">${icon(esc(g.p.icon || 'dns'))}</span>
      <h2 title="${esc(g.id)}${esc(risk)}">${esc(g.p.name || g.id)}</h2>
      <div class="pv-chips">${chips.slice(0, 4).join('')}</div>
      <div class="pv-gactions">
        <button class="ui-iconbtn" data-act="testall" data-mode="provider" data-provider="${esc(g.id)}" title="Test every connection of this provider">${icon('play_arrow')}</button>
        <button class="ui-iconbtn" data-act="addconn" data-provider="${esc(g.id)}" title="Add a connection to ${esc(g.p.name || g.id)}">${icon('add')}</button>
      </div>
    </div>`;
  }

  function rowHtml(c, idx, p) {
    const st = rowStatus(c, p);
    const cd = num(p && p.cooldownMs);
    const key = c.api_key
      ? `<span class="ui-mono">${esc(c.api_key)}</span>`
      : (c.baseUrl ? '<span class="ui-small ui-muted">base URL only</span>' : '<span class="ui-muted">—</span>');
    return `<tr data-conn="${esc(c.id)}">
      <td><span class="pv-name" title="${esc(c.name || c.id)}">${esc(c.name || c.id)}</span>
        <div class="pv-tile-meta">${[c.proxyUrl ? chip('via proxy') : '', c.last_error ? chip('last error', 'err') : '', arr(c.models).length ? chip(arr(c.models).length + ' models') : '', c.syncedAtMs ? chip('synced ' + relTime(c.syncedAtMs)) : chip('never synced', 'warn')].filter(Boolean).join('')}</div>
        ${c.last_error ? `<div class="ui-small" style="color:var(--ui-err)" title="${esc(c.last_error)}">${esc(String(c.last_error).slice(0, 90))}</div>` : ''}</td>
      <td class="pv-key">${key}</td>
      <td class="pv-col-status">${chip(st.label, st.cls, !!st.cls)}</td>
      <td class="num pv-col-num pv-hide-sm" title="Position in the provider's account pool">${idx + 1}</td>
      <td class="num pv-col-num pv-hide-sm" title="${cd > 0 ? 'Provider-wide circuit cooldown' : 'No cooldown'}">${cd > 0 ? fmtDur(cd) : '—'}</td>
      <td class="num pv-col-sync pv-hide-sm" title="Last upstream model sync: ${esc(absTime(c.syncedAtMs))}">${c.syncedAtMs ? relTime(c.syncedAtMs) : 'never'}</td>
      <td class="pv-col-acts"><div class="pv-acts">
        <button class="ui-iconbtn" data-act="test" data-id="${esc(c.id)}" title="Send a test message">${icon('chat')}</button>
        <button class="ui-iconbtn" data-act="retest" data-id="${esc(c.id)}" title="Retest connection">${icon('refresh')}</button>
        <button class="ui-iconbtn" data-act="toggle" data-id="${esc(c.id)}" data-on="${c.enabled ? '1' : '0'}" title="${c.enabled ? 'Disable account' : 'Enable account'}">${icon(c.enabled ? 'toggle_on' : 'toggle_off')}</button>
        <button class="ui-iconbtn" data-act="models" data-id="${esc(c.id)}" title="Models">${icon('list')}</button>
        <button class="ui-iconbtn" data-act="edit" data-id="${esc(c.id)}" title="Edit connection">${icon('edit')}</button>
        <button class="ui-iconbtn" data-act="proxy" data-id="${esc(c.id)}" title="Egress proxy">${icon('lan')}</button>
        <button class="ui-iconbtn" data-act="del" data-id="${esc(c.id)}" title="Delete connection">${icon('delete')}</button>
      </div></td>
    </tr>`;
  }

  function groupCard(g) {
    const rows = g.conns.map((c, i) => rowHtml(c, i, g.p)).join('');
    return `<section class="ui-card pv-group" data-group="${esc(g.id)}" tabindex="-1">
      ${groupHead(g)}
      <table class="ui-tbl">
        <thead><tr>
          <th>Account</th>
          <th>Key</th>
          <th class="pv-col-status">Status</th>
          <th class="num pv-col-num pv-hide-sm" title="Position in the provider's account pool">Priority</th>
          <th class="num pv-col-num pv-hide-sm">Cooldown</th>
          <th class="num pv-col-sync pv-hide-sm">Last sync</th>
          <th class="pv-col-acts"><span class="sr-only">Actions</span></th>
        </tr></thead>
        <tbody>${rows}</tbody>
      </table>
    </section>`;
  }

  function availCard(avail) {
    const shown = avail.slice(0, 20);
    const rows = shown.map((p) => {
      const kinds = (p.serviceKinds || []).slice(0, 2).map((k) => KIND_LABEL[k] || k).join(' · ');
      return `<tr>
        <td><span class="pv-name" title="${esc(p.id)}">${esc(p.name || p.id)}</span></td>
        <td class="pv-hide-sm"><span class="ui-small ui-muted">${esc(kinds || '—')}</span></td>
        <td class="num pv-col-num pv-hide-sm">${(p.models || []).length || '—'}</td>
        <td class="pv-col-acts"><div class="pv-acts" style="opacity:1">
          <button class="ui-btn ghost" data-act="addconn" data-provider="${esc(p.id)}" style="height:26px">${icon('add')}Add</button>
        </div></td>
      </tr>`;
    }).join('');
    return `<section class="ui-card pv-group" data-group="__avail">
      <div class="pv-ghead">
        <span class="pv-logo">${icon('hub')}</span>
        <h2>Available providers</h2>
        <div class="pv-chips">${chip(avail.length + ' not connected')}</div>
      </div>
      <table class="ui-tbl">
        <thead><tr><th>Provider</th><th class="pv-hide-sm">Capabilities</th><th class="num pv-col-num pv-hide-sm">Models</th><th class="pv-col-acts"><span class="sr-only">Add</span></th></tr></thead>
        <tbody>${rows}</tbody>
      </table>
      <div class="ui-card-foot pv-avail-foot">
        <span>Showing ${shown.length} of ${avail.length}${avail.length > shown.length ? ' — refine the search to narrow it' : ''}</span>
      </div>
    </section>`;
  }

  function flatCard(groups) {
    let rows = '';
    groups.forEach((g) => {
      g.conns.forEach((c, i) => {
        const st = rowStatus(c, g.p);
        const cd = num(g.p.cooldownMs);
        rows += `<tr data-conn="${esc(c.id)}">
          <td><span class="pv-name" title="${esc(g.p.name || g.id)}">${esc(g.p.name || g.id)}</span></td>
          <td><span class="pv-name" title="${esc(c.name || c.id)}">${esc(c.name || c.id)}</span></td>
          <td class="pv-key pv-hide-sm">${c.api_key ? `<span class="ui-mono">${esc(c.api_key)}</span>` : '<span class="ui-muted">—</span>'}</td>
          <td class="pv-col-status">${chip(st.label, st.cls, !!st.cls)}</td>
          <td class="num pv-col-num pv-hide-sm">${i + 1}</td>
          <td class="num pv-col-num pv-hide-sm">${cd > 0 ? fmtDur(cd) : '—'}</td>
          <td class="num pv-col-sync pv-hide-sm">${c.syncedAtMs ? relTime(c.syncedAtMs) : 'never'}</td>
          <td class="pv-col-acts"><div class="pv-acts">
            <button class="ui-iconbtn" data-act="test" data-id="${esc(c.id)}" title="Send a test message">${icon('chat')}</button>
            <button class="ui-iconbtn" data-act="retest" data-id="${esc(c.id)}" title="Retest connection">${icon('refresh')}</button>
            <button class="ui-iconbtn" data-act="toggle" data-id="${esc(c.id)}" data-on="${c.enabled ? '1' : '0'}" title="${c.enabled ? 'Disable account' : 'Enable account'}">${icon(c.enabled ? 'toggle_on' : 'toggle_off')}</button>
            <button class="ui-iconbtn" data-act="models" data-id="${esc(c.id)}" title="Models">${icon('list')}</button>
            <button class="ui-iconbtn" data-act="edit" data-id="${esc(c.id)}" title="Edit connection">${icon('edit')}</button>
            <button class="ui-iconbtn" data-act="proxy" data-id="${esc(c.id)}" title="Egress proxy">${icon('lan')}</button>
            <button class="ui-iconbtn" data-act="del" data-id="${esc(c.id)}" title="Delete connection">${icon('delete')}</button>
          </div></td>
        </tr>`;
      });
    });
    return `<section class="ui-card pv-group" data-group="__flat">
      <div class="pv-ghead"><span class="pv-logo">${icon('view_agenda')}</span><h2>All connections</h2>
        <div class="pv-chips">${chip(state.conns.length + ' accounts')}</div></div>
      <table class="ui-tbl">
        <thead><tr><th>Provider</th><th>Account</th><th class="pv-hide-sm">Key</th><th class="pv-col-status">Status</th>
        <th class="num pv-col-num pv-hide-sm">Priority</th><th class="num pv-col-num pv-hide-sm">Cooldown</th>
        <th class="num pv-col-sync pv-hide-sm">Last sync</th><th class="pv-col-acts"><span class="sr-only">Actions</span></th></tr></thead>
        <tbody>${rows}</tbody>
      </table>
    </section>`;
  }

  // ── upstream-style index: sectioned tile grid + per-provider page ────────
  // Mirrors OmniRoute's shape: a stats strip, named sections with counts, a
  // 4-up grid of provider tiles, and one stacked-card page per provider.
  // Colour comes from this fork's copper tokens, not upstream's lime.

  // One accent only (UI-PLAN): the old per-provider rainbow tints are gone,
  // so every provider tile carries the same copper accent.
  const TINTS = ['var(--color-primary)'];
  function tintFor(id, offset) {
    let h = 0;
    const s = String(id || '');
    for (let i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) % 9973;
    // offset by position so two providers that hash to the same hue never sit
    // side by side and read as a rendering bug
    return TINTS[(h + (offset || 0)) % TINTS.length];
  }

  function kindLabel(p) {
    const kinds = (p.serviceKinds || []).map((k) => String(k).toLowerCase());
    if (kinds.includes('llm') || kinds.some((k) => /chat|completion/.test(k))) return 'Chat';
    if (kinds.some((k) => /embed/.test(k))) return 'Embed';
    if (kinds.some((k) => /audio|speech|music/.test(k))) return 'Audio';
    if (kinds.some((k) => /fetch|search|cookie/.test(k))) return 'Web';
    if (kinds.some((k) => /image|vision/.test(k))) return 'Vision';
    if (kinds.some((k) => /oauth/.test(k))) return 'OAuth';
    return 'Chat';
  }

  function tileHtml(g, idx) {
    const st = g.st || {};
    const count = (g.conns || []).length;
    const statusLabel = st.err ? (st.err === 1 ? 'error' : st.err + ' errors')
      : st.ok ? count + ' connected'
      : st.off ? 'Disabled' : 'Not tested';
    const dotCls = st.err ? 'err' : st.ok ? 'ok' : st.off ? 'off' : 'warn';
    const models = (g.p.models || []).length;
    const tint = tintFor(g.id, idx);
    const lastErr = (g.conns.find((c) => c.last_error && rowStatus(c, g.p).k === 'err') || {}).last_error || '';
    const kind = kindLabel(g.p);
    const cd = num(g.p.cooldownMs);
    const synced = g.conns.map((c) => num(c.syncedAtMs)).filter(Boolean);
    const lastSync = synced.length ? relTime(Math.max.apply(null, synced)) : 'never';
    const host = String(g.p.baseUrl || '').replace(/^https?:\/\//, '').replace(/\/.*$/, '');
    const quota = state.quotas[g.id] || {};
    const live = state.live.get(g.id) || {};
    const egress = g.conns.filter((c) => c.proxyUrl).length;
    const kinds = (g.p.serviceKinds || []).slice(0, 4).map((k) => chip(KIND_LABEL[k] || k)).join('');
    const metaChips = [
      quota.severity ? chip('quota ' + quota.severity + (quota.windowHits != null ? ' · ' + quota.windowHits + ' hits' : ''), quota.severity === 'critical' ? 'err' : quota.severity === 'warning' ? 'warn' : 'ok') : '',
      live.inFlight ? chip(live.inFlight + ' in flight') : '',
      egress ? chip(egress + ' via proxy') : '',
      kinds,
    ].filter(Boolean).join('');
    return `<article class="pv-tile" data-tile="${esc(g.id)}" tabindex="0" role="link"
        style="--tint:${tint}"
        aria-label="${esc(g.p.name || g.id)} — ${esc(statusLabel)}">
      <div class="pv-tile-top">
        <span class="pv-logo pv-logo-tile">${icon(esc(g.p.icon || 'dns'))}</span>
        <div class="pv-tile-id">
          <h3 title="${esc(g.id)}">${esc(g.p.name || g.id)}</h3>
          <span class="pv-kind">${esc(kind)}${host ? ' · ' + esc(host) : ''}</span>
        </div>
        <span class="pv-status ${dotCls}"><span class="ui-dot ${dotCls}"></span>${esc(statusLabel)}</span>
      </div>
      <dl class="pv-tile-metrics">
        <div><dt>Accounts</dt><dd class="num">${count}</dd></div>
        <div><dt>Models</dt><dd class="num">${models || '—'}</dd></div>
        <div><dt>Errors</dt><dd class="num ${st.err ? 'bad' : ''}">${st.err || 0}</dd></div>
        <div><dt>${cd > 0 ? 'Cooldown' : 'Last sync'}</dt><dd class="num">${cd > 0 ? esc(fmtDur(cd)) : esc(lastSync)}</dd></div>
      </dl>
      ${metaChips ? `<div class="pv-tile-meta">${metaChips}</div>` : ''}
      ${lastErr ? `<div class="pv-tile-err" title="${esc(lastErr)}">${esc(lastErr)}</div>` : ''}
      <div class="pv-tile-foot">
        <span class="ui-small ui-muted">${esc(g.p.freeTier ? 'free tier' : 'paid')}</span>
        <button class="pv-test" data-act="testall" data-mode="provider" data-provider="${esc(g.id)}">Test</button>
      </div>
    </article>`;
  }

  function availTile(p) {
    const kinds = arr(p.serviceKinds).slice(0, 1).map((k) => KIND_LABEL[k] || k).join('');
    return `<article class="pv-tile pv-tile-add" data-act="addconn" data-provider="${esc(p.id)}" tabindex="0" role="button"
        aria-label="${'Add ' + esc(p.name || p.id)}">
      <div class="pv-tile-top">
        <span class="pv-logo pv-logo-tile muted" style="--tint:${safeColor(p.color, 'currentColor')}">${icon(esc(p.icon || 'dns'))}</span>
        <div class="pv-tile-id"><h3 title="${esc(p.id)}">${esc(p.name || p.id)}</h3>
          ${kinds ? `<span class="ui-chip">${esc(kinds)}</span>` : ''}</div>
        <span class="ui-iconbtn" aria-hidden="true">${icon('add')}</span>
      </div>
      <div class="pv-tile-foot"><span class="ui-small ui-muted">${arr(p.models).length || '—'} models</span>
        <span class="ui-small">Add</span></div>
    </article>`;
  }

  function sectionHtml(title, count, blurb, tiles, foot) {
    if (!tiles.length) return '';
    return `<section class="pv-section">
      <div class="pv-sec-head">
        <h2>${esc(title)} <span class="pv-sec-count num">${esc(count)}</span></h2>
        ${foot || ''}
      </div>
      ${blurb ? `<p class="pv-sec-blurb">${esc(blurb)}</p>` : ''}
      <div class="pv-grid">${tiles.join('')}</div>
    </section>`;
  }

  function providerTotal(v) {
    const set = new Set(state.conns.map((c) => c.provider));
    (state.providers || []).forEach((p) => set.add(p.id));
    ((v && v.avail) || []).forEach((p) => set.add(p.id));
    return set.size;
  }

  function legendHtml(v) {
    const total = providerTotal(v);
    const connected = v.groups.length;
    const acc = state.conns.length;
    const bad = state.conns.filter((c) => rowStatus(c, meta(c.provider)).k === 'err').length;
    const all = state.providers || [];
    const has = (p, re) => (p.serviceKinds || []).some((k) => re.test(k));
    const oauth = all.filter((p) => has(p, /oauth/i)).length;
    const key = Math.max(0, total - oauth);
    const free = all.filter((p) => p.freeTier).length;
    const models = new Set();
    v.groups.forEach((g) => (g.p.models || []).forEach((m) => models.add(g.id + '/' + m)));
    const cell = (label, val, cls) => `<span class="pv-leg ${cls || ''}"><b class="num">${val}</b>${esc(label)}</span>`;
    return `<div class="pv-legend">
      ${cell('Total', connected + ' / ' + total)}
      ${cell('API Key', key + ' / ' + total)}
      ${cell('OAuth', oauth + ' / ' + total)}
      ${cell('Free tier', free + ' / ' + total)}
      ${cell('Accounts', acc)}
      ${cell('Models', models.size)}
      ${cell('Errors', bad, bad ? 'bad' : '')}
    </div>`;
  }

  function detailHtml(g) {
    const p = g.p || {};
    const models = p.models || [];
    const chips = [];
    if (g.st.ok) chips.push(chip(g.st.ok + ' connected', 'ok', true));
    if (g.st.err) chips.push(chip(g.st.err + ' error', 'err', true));
    if (g.st.off) chips.push(chip(g.st.off + ' disabled'));
    const modelRows = models.slice(0, 40).map((m) =>
      `<li class="pvd-model"><span class="ui-mono">${esc(m)}</span></li>`).join('');
    return `<div class="pv-detail" data-detail="${esc(g.id)}">
      <div class="pv-dhead">
        <nav class="pvd-crumb"><button class="pvd-back" data-nav="back">${icon('arrow_back')}All providers</button></nav>
        <span class="pv-logo pv-logo-lg" style="--tint:${safeColor(p.color, 'currentColor')}">${icon(esc(p.icon || 'dns'))}</span>
        <div class="pv-dhead-id"><h1>${esc(p.name || g.id)}</h1>
          <div class="pv-sub">${esc(g.conns.length + (g.conns.length === 1 ? ' connection' : ' connections'))}${chips.length ? ' · ' : ''}${chips.join('')}</div></div>
        <div class="pv-dhead-acts">
          <button class="ui-btn ghost" data-act="testall" data-mode="provider" data-provider="${esc(g.id)}">${icon('play_arrow')}Test all</button>
          <button class="ui-btn" data-act="addconn" data-provider="${esc(g.id)}">${icon('add')}Add connection</button>
        </div>
      </div>

      <section class="ui-card pv-block">
        <div class="pv-block-head"><h2>Details</h2>
          <div class="pv-block-acts"><button class="ui-btn ghost" data-act="edit-provider" data-provider="${esc(g.id)}">${icon('edit')}Edit</button></div></div>
        <dl class="pvd-facts">
          <div><dt>Provider ID</dt><dd class="ui-mono">${esc(g.id)}</dd></div>
          <div><dt>Service kind</dt><dd>${esc((p.serviceKinds || []).join(' · ') || '—')}</dd></div>
          <div><dt>Base URL</dt><dd class="ui-mono">${esc(p.baseUrl || '—')}</dd></div>
          <div><dt>Models</dt><dd class="num">${models.length}</dd></div>
          ${p.risk ? `<div><dt>Usage caveat</dt><dd>${esc(p.risk)}</dd></div>` : ''}
        </dl>
      </section>

      <section class="ui-card pv-block">
        <div class="pv-block-head"><h2>Routing</h2></div>
        <div class="pvd-row"><div><b>Account strategy</b>
            <div class="ui-small ui-muted">How requests are spread across this provider's accounts.</div></div>
          <select class="ui-select" aria-label="Account strategy" data-field="strategy" data-provider="${esc(g.id)}">
            <option value="">Inherit global default</option>
            <option value="round_robin">Round robin</option>
            <option value="fill_first">Fill first</option>
            <option value="priority">Priority order</option>
          </select></div>
        <div class="pvd-row"><div><b>Retry delay</b>
            <div class="ui-small ui-muted">Wait before retrying this provider after a failure.</div></div>
          <select class="ui-select" aria-label="Retry delay" data-field="retry" data-provider="${esc(g.id)}">
            <option value="">Auto</option><option value="1000">1 s</option>
            <option value="2000">2 s</option><option value="5000">5 s</option>
          </select></div>
        <div class="pvd-row"><div><b>Egress proxy</b>
            <div class="ui-small ui-muted">Requests for this provider leave through this pool entry, or inherit the global upstream chain. Manage the pool and the chain on the Proxies page.</div></div>
          <select class="ui-select" id="pvd-proxy" data-provider="${esc(g.id)}" aria-label="Egress proxy for ${esc(g.id)}">
            <option value="">None — inherit global</option>
          </select></div>
        <div class="pvd-row" style="border-bottom:0;padding-top:0">
          <span class="ui-small ui-muted" id="pvd-proxy-out" role="status">Reading the pool…</span></div>
      </section>

      <section class="ui-card pv-block">
        <div class="pv-block-head"><h2>Connections <span class="pv-sec-count num">${g.conns.length}</span></h2>
          <div class="pv-block-acts">
            <span class="pv-chips">${chips.join('')}</span>
            <button class="ui-btn ghost" data-act="pv-open-batch">${icon('library_add')}Batch add</button>
            <button class="ui-btn ghost" data-act="pv-open-proxies">${icon('lan')}Distribute proxies</button>
          </div></div>
        <div class="pv-connfilter">
          <input class="ui-input pv-search" id="pv-dsearch" placeholder="Filter accounts…" spellcheck="false">
          <div class="pv-seg" id="pv-dseg">
            <button data-dfilter="all" aria-pressed="true">All</button>
            <button data-dfilter="ok">Active</button>
            <button data-dfilter="err">Error</button>
            <button data-dfilter="off">Disabled</button>
          </div>
        </div>

        <details class="disclose pv-util" id="pv-batch">
          <summary><span class="material-symbols-outlined chev" style="font-size:16px">chevron_right</span>
            Batch add accounts <span class="hint">one API key per line</span></summary>
          <div class="body">
            <textarea class="ui-input pv-ta" id="pv-batch-keys" rows="4" spellcheck="false"
              placeholder="sk-aaa…&#10;sk-bbb…&#10;sk-ccc…"></textarea>
            <div class="pv-util-row">
              <input class="ui-input" id="pv-batch-prefix" value="acct" placeholder="name prefix" spellcheck="false">
              <button class="ui-btn primary" data-act="pv-batch-add" data-provider="${esc(g.id)}">Add accounts</button>
            </div>
            <div class="ui-small ui-muted" id="pv-batch-out" role="status"></div>
          </div>
        </details>

        <details class="disclose pv-util" id="pv-proxies">
          <summary><span class="material-symbols-outlined chev" style="font-size:16px">chevron_right</span>
            Distribute proxies <span class="hint">sticky per account until redistributed — not per-request rotation</span></summary>
          <div class="body">
            <label class="pv-check"><input type="checkbox" id="pv-proxy-pool" checked>Use the proxy pool</label>
            <div class="ui-small ui-muted" id="pv-proxy-poolinfo">Reading the pool…</div>
            <textarea class="ui-input pv-ta" id="pv-proxy-list" rows="3" spellcheck="false" hidden
              placeholder="socks5://host:1080&#10;http://user:pass@host:8080"></textarea>
            <div class="pv-util-row">
              <label class="pv-check"><input type="checkbox" id="pv-proxy-rotate" checked>One proxy per account (otherwise the same proxy for all)</label>
              <button class="ui-btn" data-act="pv-apply-proxies" data-provider="${esc(g.id)}">Distribute</button>
            </div>
            <div class="ui-small ui-muted">Each account keeps its assigned proxy for every request until you redistribute or edit it — assignment is sticky, not rotated per request.</div><div class="ui-small ui-muted" id="pv-proxy-out" role="status"></div>
          </div>
        </details>
        <table class="ui-tbl">
          <thead><tr><th>Account</th><th class="pv-hide-sm">Key</th><th class="pv-col-status">Status</th>
          <th class="num pv-col-num pv-hide-sm">Priority</th><th class="num pv-col-num pv-hide-sm">Cooldown</th>
          <th class="num pv-col-sync pv-hide-sm">Last sync</th><th class="pv-col-acts"><span class="sr-only">Actions</span></th></tr></thead>
          <tbody id="pv-drows">${g.conns.map((c, i) => rowHtml(c, i, p)).join('')}</tbody>
        </table>
        <div class="ui-card-foot"><span class="ui-small ui-muted">${g.conns.length} account${g.conns.length === 1 ? '' : 's'} · order is the failover order — first healthy account wins</span></div>
      </section>

      <section class="ui-card pv-block">
        <div class="pv-block-head"><h2>Available models <span class="pv-sec-count num">${models.length}</span></h2>
          <div class="pv-block-acts"><button class="ui-btn ghost" data-act="models-all" data-provider="${esc(g.id)}">${icon('sync')}Sync</button></div></div>
        ${models.length
          ? `<ul class="pvd-models">${modelRows}</ul>
             ${models.length > 40 ? `<div class="ui-card-foot"><span class="ui-small ui-muted">Showing 40 of ${models.length}</span></div>` : ''}`
          : `<div class="pv-empty-inline">No models synced yet — run Sync to pull the catalogue.</div>`}
      </section>
    </div>`;
  }

  // Upstream exposes two clickable filter rows under the stats strip: provider
  // category (OAuth/IDE/Free tier/...) and media capability. Both map onto
  // state.f.cat / state.f.media, which the list already honours.
  function filterRowsHtml() {
    const cat = CATS.filter(([id]) => id).map(([id, label]) =>
      `<button class="pv-fchip" data-fcat="${esc(id)}" aria-pressed="${state.f.cat === id}">${esc(label)}</button>`).join('');
    const med = MEDIA.filter(([id]) => id).map(([id, label]) =>
      `<button class="pv-fchip" data-fmedia="${esc(id)}" aria-pressed="${state.f.media === id}">${esc(label)}</button>`).join('');
    return `<div class="pv-frows">
      <div class="pv-frow" role="group" aria-label="Filter by provider category">
        <span class="pv-flabel">Type</span>
        <button class="pv-fchip" data-fcat="" aria-pressed="${!state.f.cat}">All</button>${cat}
      </div>
      <div class="pv-frow" role="group" aria-label="Filter by media capability">
        <span class="pv-flabel">Media</span>
        <button class="pv-fchip" data-fmedia="" aria-pressed="${!state.f.media}">Any</button>${med}
      </div>
    </div>`;
  }

  function listHtml() {
    if (state.loading) return skeleton();
    if (state.error) return errorState();
    const v = visibleGroups();
    if (state.detail) {
      const g = v.groups.find((x) => x.id === state.detail)
        || (state.providers || []).filter((p) => p.id === state.detail)
          .map((p) => ({ id: p.id, p, conns: state.conns.filter((c) => c.provider === p.id), st: groupStats(state.conns.filter((c) => c.provider === p.id), p) }))[0];
      if (g) return detailHtml(g);
    }
    if (!v.groups.length && !v.avail.length) {
      return emptyState(state.conns.length ? 'filtered' : 'none');
    }
    if (state.f.flat) return flatCard(v.groups);
    const keyed = v.groups.filter((g) => !(g.p.serviceKinds || []).some((k) => /oauth/i.test(k)));
    const oauth = v.groups.filter((g) => (g.p.serviceKinds || []).some((k) => /oauth/i.test(k)));
    const active = [state.f.cat, state.f.media, state.f.model.trim(), state.f.free ? 'free tier' : ''].filter(Boolean);
    return [
      legendHtml(v),
      active.length ? `<div class="pv-active-filters"><span class="ui-small ui-muted">Filters:</span>${active.map((x) => chip(x)).join('')}<button class="ui-btn ghost" data-act="clear-filters">Clear</button></div>` : '',
      sectionHtml('API Key Compatible Providers', keyed.length + ' / ' + providerTotal(v),
        'Providers you reach with a key you paste in. Same request shape as OpenAI or Anthropic.',
        keyed.map(tileHtml)),
      sectionHtml('OAuth Providers', oauth.length + ' / ' + providerTotal(v),
        'Providers that authorise through a browser sign-in instead of a key.',
        oauth.map(tileHtml)),
      sectionHtml('Add a provider', v.avail.length + ' available',
        'Not configured yet. Pick one to add a key or start an OAuth flow.',
        v.avail.slice(0, 24).map(availTile),
        v.avail.length > 24 ? `<span class="ui-small ui-muted">showing 24 of ${v.avail.length}</span>` : ''),
    ].join('');
  }

  function popHtml() {
    const catOpts = CATS.map(([id, label]) =>
      `<option value="${esc(id)}"${state.f.cat === id ? ' selected' : ''}>${esc(label)}</option>`).join('');
    const mediaOpts = MEDIA.map(([id, label]) =>
      `<option value="${esc(id)}"${state.f.media === id ? ' selected' : ''}>${esc(label)}</option>`).join('');
    return `<div class="ui-field"><label for="pv-f-cat">Category</label>
        <select class="ui-select" id="pv-f-cat">${catOpts}</select></div>
      <div class="ui-field"><label for="pv-f-media">Media</label>
        <select class="ui-select" id="pv-f-media">${mediaOpts}</select></div>
      <div class="ui-field"><label for="pv-f-model">Model contains</label>
        <input class="ui-input" id="pv-f-model" placeholder="e.g. sonnet" value="${esc(state.f.model)}" spellcheck="false"></div>
      <label class="pv-check"><input type="checkbox" id="pv-f-free"${state.f.free ? ' checked' : ''}>Free tier only</label>
      <label class="pv-check"><input type="checkbox" id="pv-f-flat"${state.f.flat ? ' checked' : ''}>Single flat list</label>
      <div class="pv-pop-foot">
        <button class="ui-btn ghost" data-act="clear-filters">Clear</button>
        <button class="ui-btn ghost" data-act="close-filters">Done</button>
      </div>`;
  }

  function subLine() {
    if (state.loading) return 'Loading connections…';
    if (state.error) return 'Connections unavailable';
    const providers = new Set(state.conns.map((c) => c.provider)).size;
    const parts = [
      providers + (providers === 1 ? ' provider' : ' providers'),
      state.conns.length + (state.conns.length === 1 ? ' connection' : ' connections'),
    ];
    if (state.modelCount) parts.push(state.modelCount + ' models routable');
    const bad = state.conns.filter((c) => rowStatus(c, meta(c.provider)).k === 'nokey').length;
    if (bad) parts.push(bad + ' without a credential');
    return parts.join(' · ');
  }

  function filterCount() {
    let n = 0;
    if (state.f.cat) n += 1;
    if (state.f.media) n += 1;
    if (state.f.model.trim()) n += 1;
    if (state.f.free) n += 1;
    if (state.f.flat) n += 1;
    return n;
  }

  // ── provider-page utilities: batch add + proxy distribution ──────────────
  // Both act on the connection list of the provider you are looking at. Batch
  // add goes through the existing bulk import endpoint; proxy distribution is
  // a round of PATCHes because the backend stores one proxy_url per connection
  // (no server-side fan-out exists).
  function detailGroup(root) {
    const id = root.querySelector('[data-detail]')?.dataset.detail;
    if (!id) return null;
    return visibleGroups().groups.find((g) => g.id === id) || null;
  }

  // Import responses carry errors[] as {index, error} per rejected entry;
  // render every one (entry number + raw 0-based index) instead of reducing
  // the batch to a count. Messages may echo pasted input — always esc().
  function importErrorsHtml(errs) {
    if (!errs || !errs.length) return '';
    const rows = errs.map((e) => {
      const idx = e && Number.isFinite(Number(e.index)) ? Number(e.index) : null;
      const msg = (e && (e.error || e.message)) || 'rejected';
      return `<li>${idx === null ? '' : `<span class="pv-err-idx">Entry ${idx + 1} (index ${idx}):</span> `}${esc(msg)}</li>`;
    }).join('');
    return `<ul class="pv-import-errors ui-small" role="alert">${rows}</ul>`;
  }

  async function batchAddAccounts(g, root) {
    const out = root.querySelector('#pv-batch-out');
    const keys = String((root.querySelector('#pv-batch-keys') || {}).value || '')
      .split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
    const prefix = String((root.querySelector('#pv-batch-prefix') || {}).value || 'acct').trim() || 'acct';
    if (!g || !keys.length) { if (out) out.textContent = 'Paste at least one key.'; return; }
    const btn = root.querySelector('[data-act="pv-batch-add"]');
    if (btn) btn.disabled = true;
    if (out) out.textContent = 'Adding ' + keys.length + '…';
    try {
      const res = await api('/v1/provider-connections/import', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          connections: keys.map((k, i) => ({ provider: g.id, name: prefix + ' ' + (i + 1), api_key: k })),
        }),
      });
      const added = num(res && res.imported);
      const errs = (res && res.errors) || [];
      if (out) {
        out.innerHTML = esc(added + ' added'
          + (errs.length ? ' · ' + errs.length + ' rejected' : ''))
          + importErrorsHtml(errs);
      }
      if (added) refresh();
    } catch (e) {
      if (out) out.textContent = (e && e.message) || 'Import failed';
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  // Pull the pool (GET /v1/proxies) and keep only what can be attached to a
  // single connection: enabled tunnels. CfRelay entries are URL prefixes, not
  // tunnels, so they are assigned per provider instead.
  async function poolProxies() {
    try {
      const res = await api('/v1/proxies');
      const list = (res && res.proxies) || [];
      return list.filter((p) => p && p.url && p.enabled !== false
        && String(p.kind || '').toLowerCase() !== 'cf_relay');
    } catch (e) {
      return [];
    }
  }

  function shuffle(list) {
    const out = list.slice();
    for (let i = out.length - 1; i > 0; i--) {
      const j = Math.floor(Math.random() * (i + 1));
      const t = out[i]; out[i] = out[j]; out[j] = t;
    }
    return out;
  }

  async function distributeProxies(g, root) {
    const out = root.querySelector('#pv-proxy-out');
    const usePool = !!(root.querySelector('#pv-proxy-pool') || {}).checked;
    const rotate = !!(root.querySelector('#pv-proxy-rotate') || {}).checked;
    if (!g || !g.conns.length) { if (out) out.textContent = 'No accounts on this provider.'; return; }
    let urls = [];
    if (usePool) {
      const pool = await poolProxies();
      if (!pool.length) {
        if (out) out.textContent = 'Proxy pool is empty — add proxies on the Proxies page, or untick "Use the proxy pool" and paste URLs.';
        return;
      }
      urls = shuffle(pool.map((p) => p.url));
    } else {
      urls = String((root.querySelector('#pv-proxy-list') || {}).value || '')
        .split(/[\s,]+/).map((s) => s.trim()).filter(Boolean);
      if (!urls.length) { if (out) out.textContent = 'Paste at least one proxy URL.'; return; }
    }
    const btn = root.querySelector('[data-act="pv-apply-proxies"]');
    if (btn) btn.disabled = true;
    let ok = 0, fail = 0;
    try {
      for (let i = 0; i < g.conns.length; i++) {
        const url = rotate ? urls[i % urls.length] : urls[0];
        try { await patchConn(g.conns[i].id, { proxy_url: url }); ok += 1; } catch (e) { fail += 1; }
        if (out) out.textContent = 'Applying… ' + (i + 1) + '/' + g.conns.length;
      }
      if (out) {
        out.textContent = ok + ' account' + (ok === 1 ? '' : 's') + ' updated'
          + (fail ? ' · ' + fail + ' failed' : '')
          + (usePool ? ' · picked at random from ' + (rotate ? g.conns.length : 1) + ' of ' + urls.length + ' pool entries' : '');
      }
      refresh();
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  // Provider-level egress: one pool entry per provider (the per-key override is
  // the connection's proxy_url, set from Distribute proxies).
  async function hydrateProviderProxy(sel, root) {
    const provider = sel.dataset.provider;
    const out = root.querySelector('#pvd-proxy-out');
    try {
      const [pool, cur] = await Promise.all([
        api('/v1/proxies'),
        api('/v1/providers/' + encodeURIComponent(provider) + '/proxy'),
      ]);
      const list = (pool && pool.proxies) || [];
      // GET /v1/proxies embeds the global chain, so the empty option can say
      // what "none" actually inherits instead of claiming direct.
      const up = (pool && pool.upstream) || null;
      const upName = up && up.proxy ? (up.proxy.name || up.proxy.id) : null;
      const inheritLabel = up && up.enabled
        ? 'None — inherit global chain' + (upName ? ' (' + upName + ')' : '')
        : 'None — inherit global (chain off — direct)';
      const inheritNote = up && up.enabled
        ? 'No provider proxy — requests inherit the global upstream chain' + (upName ? ' via ' + upName : '') + '.'
        : 'No provider proxy — the global chain is off, so requests go direct.';
      sel.innerHTML = [`<option value="">${esc(inheritLabel)}</option>`].concat(list.map((p) =>
        `<option value="${esc(p.id)}"${p.enabled === false ? ' disabled' : ''}>${esc(p.name || p.id)} · ${esc(p.kind)}${p.enabled === false ? ' (disabled)' : ''}</option>`)).join('');
      sel.value = (cur && cur.proxy_id) || '';
      if (out) out.textContent = sel.value ? '' : inheritNote;
      sel.addEventListener('change', async () => {
        sel.disabled = true;
        if (out) out.textContent = 'Saving…';
        try {
          await api('/v1/providers/' + encodeURIComponent(provider) + '/proxy', {
            method: 'PUT', headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ proxy_id: sel.value || null }),
          });
          if (out) out.textContent = sel.value ? 'Saved.' : 'Proxy cleared — ' + inheritNote;
          toast(sel.value ? 'Proxy assigned' : 'Proxy cleared');
        } catch (e) {
          if (out) out.textContent = (e && e.message) || 'Assignment failed';
          toast((e && e.message) || 'Assignment failed', false);
        } finally {
          sel.disabled = false;
        }
      });
    } catch (e) {
      if (out) out.textContent = 'Pool unavailable: ' + ((e && e.message) || 'error');
    }
  }

  // ── index interactions: tile → provider page ─────────────────────────────
  function wireList(root) {
    if (!root) return;
    root.querySelectorAll('[data-tile]').forEach((el) => {
      el.addEventListener('click', (ev) => {
        if (ev.target.closest('[data-act]')) return;
        openProvider(el.dataset.tile);
      });
      el.addEventListener('keydown', (ev) => {
        if (ev.key === 'Enter' || ev.key === ' ') { ev.preventDefault(); openProvider(el.dataset.tile); }
      });
    });
    const back = root.querySelector('[data-nav="back"]');
    if (back) back.addEventListener('click', () => { state.detail = null; paint(); });
    const proxySel = root.querySelector('#pvd-proxy');
    if (proxySel) hydrateProviderProxy(proxySel, root);
    root.querySelectorAll('[data-fcat]').forEach((el) => {
      el.addEventListener('click', () => {
        state.f.cat = el.dataset.fcat || '';
        paint(); syncUrl();
      });
    });
    root.querySelectorAll('[data-fmedia]').forEach((el) => {
      el.addEventListener('click', () => {
        state.f.media = el.dataset.fmedia || '';
        paint(); syncUrl();
      });
    });

    const openPanel = (sel) => {
      const d = root.querySelector(sel);
      if (!d) return;
      d.open = true;
      const ta = d.querySelector('textarea');
      if (ta) ta.focus();
    };
    const b1 = root.querySelector('[data-act="pv-open-batch"]');
    if (b1) b1.addEventListener('click', () => openPanel('#pv-batch'));
    const b2 = root.querySelector('[data-act="pv-open-proxies"]');
    const poolChk = root.querySelector('#pv-proxy-pool');
    const poolTa = root.querySelector('#pv-proxy-list');
    const poolInfo = root.querySelector('#pv-proxy-poolinfo');
    const syncPoolUi = async () => {
      const usingPool = !!(poolChk && poolChk.checked);
      if (poolTa) poolTa.hidden = usingPool;
      if (!poolInfo) return;
      if (!usingPool) { poolInfo.textContent = 'Manual list — paste one URL per line.'; return; }
      poolInfo.textContent = 'Reading the pool…';
      const pool = await poolProxies();
      poolInfo.textContent = pool.length
        ? pool.length + ' usable prox' + (pool.length === 1 ? 'y' : 'ies') + ' in the pool — picked at random, one per account.'
        : 'Pool is empty — add proxies on the Proxies page, or untick "Use the proxy pool".';
    };
    if (poolChk) poolChk.addEventListener('change', syncPoolUi);
    if (b2) b2.addEventListener('click', () => { openPanel('#pv-proxies'); syncPoolUi(); });
    const b3 = root.querySelector('[data-act="pv-batch-add"]');
    if (b3) b3.addEventListener('click', () => batchAddAccounts(detailGroup(root), root));
    const b4 = root.querySelector('[data-act="pv-apply-proxies"]');
    if (b4) b4.addEventListener('click', () => distributeProxies(detailGroup(root), root));
  }

  function openProvider(id) {
    if (!id) return;
    state.detail = id;
    paint();
    try { history.replaceState(null, '', '/dashboard/providers/' + encodeURIComponent(id)); } catch (e) { /* file:// */ }
    const top = document.getElementById('pv-page');
    if (top && top.scrollIntoView) top.scrollIntoView({ block: 'start' });
  }

  // ── painting ─────────────────────────────────────────────────────────────
  function paint() {
    const root = document.getElementById('pv-page');
    if (!root) return;
    const sub = document.getElementById('pv-sub');
    if (sub) sub.textContent = subLine();
    const list = document.getElementById('pv-list');
    if (list) { list.innerHTML = listHtml(); wireList(list); }
    // The index toolbar (provider search + add provider + test all) has no
    // meaning once you are inside one provider, so it disappears with it.
    const tb = document.getElementById('pv-toolbar');
    if (tb) tb.hidden = !!state.detail;
    const fcount = document.getElementById('pv-fcount');
    if (fcount) {
      const n = filterCount();
      fcount.textContent = n ? ' (' + n + ')' : '';
    }
    root.querySelectorAll('#pv-mode button').forEach((b) => {
      b.setAttribute('aria-pressed', b.dataset.mode === state.mode ? 'true' : 'false');
    });
    if (highlight) {
      const card = Array.from(root.querySelectorAll('[data-group]')).find((el) => el.dataset.group === highlight);
      if (card) {
        card.classList.add('pv-hl');
        try { card.scrollIntoView({ block: 'center' }); } catch (e) { /* jsdom */ }
        setTimeout(() => { card.classList.remove('pv-hl'); }, 2600);
      }
      highlight = null;
    }
  }

  // ── data ─────────────────────────────────────────────────────────────────
  function pickConnections(raw) {
    if (Array.isArray(raw)) return raw;
    return (raw && raw.connections) || [];
  }
  function pickProviders(raw) {
    if (Array.isArray(raw)) return raw;
    return (raw && raw.providers) || [];
  }

  async function load() {
    state.error = null;
    try {
      const [cat, conn, quota, live, models] = await Promise.all([
        api('/v1/provider-catalog'),
        api('/v1/provider-connections'),
        api('/v1/provider-quotas').catch(() => ({ accounts: [] })),
        api('/v1/providers').catch(() => []),
        api('/v1/models').catch(() => ({ data: [] })),
      ]);
      state.catalog = pickProviders(cat);
      state.compat = (cat && cat.compatibleNodes) || [];
      state.conns = pickConnections(conn);
      state.quotas = {};
      ((quota && quota.accounts) || []).forEach((a) => { if (a && a.provider) state.quotas[a.provider] = a; });
      state.live = new Map(pickProviders(live).map((p) => [p.id, p]));
      state.modelCount = ((models && models.data) || []).length;
      rebuildIdx();
    } catch (e) {
      state.error = (e && e.message) || String(e);
    }
    state.loading = false;
  }

  async function refresh() {
    await load();
    paint();
  }

  // ── drawer ───────────────────────────────────────────────────────────────
  const drawerActs = {};
  let lastFocus = null;

  function closeDrawer() {
    const scrim = document.getElementById('pv-scrim');
    if (scrim && scrim.parentNode) scrim.parentNode.removeChild(scrim);
    if (lastFocus && lastFocus.focus) { try { lastFocus.focus(); } catch (e) { /* gone */ } }
    lastFocus = null;
  }

  function openDrawer(opts) {
    closeDrawer();
    lastFocus = document.activeElement;
    const scrim = document.createElement('div');
    scrim.className = 'ui-scrim';
    scrim.id = 'pv-scrim';
    scrim.innerHTML = `<div class="ui-drawer" role="dialog" aria-modal="true" aria-label="${esc(opts.title)}">
      <div class="ui-drawer-head"><h2>${esc(opts.title)}</h2>
        <button class="ui-iconbtn" data-act="close" title="Close" style="margin-left:auto">${icon('close')}</button>
      </div>
      <div class="ui-drawer-body" id="pv-drawer-body">${opts.body || ''}</div>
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
    scrim.addEventListener('change', (e) => {
      const el = e.target;
      if (el && el.id === 'pv-d-kind') syncKindFields(scrim);
    });
    scrim.addEventListener('input', (e) => {
      const el = e.target;
      if (!el) return;
      if (el.id === 'pv-m-q') { mState.q = el.value; paintModels(scrim); }
      if (el.id === 'pv-d-slug') {
        const prev = scrim.querySelector('#pv-d-slugprev');
        if (prev) prev.textContent = COMPAT_PREFIX[scrim.querySelector('#pv-d-kind').value] + slugify(el.value);
      }
    });
    const first = scrim.querySelector('.ui-drawer-body input, .ui-drawer-body select, .ui-drawer-body textarea');
    if (first) setTimeout(() => { try { first.focus(); } catch (e) { /* noop */ } }, 30);
    if (opts.mount) opts.mount(scrim);
    return scrim;
  }

  function syncKindFields(scrim) {
    const kind = scrim.querySelector('#pv-d-kind').value;
    const provRow = scrim.querySelector('#pv-d-provrow');
    const slugRow = scrim.querySelector('#pv-d-slugrow');
    if (provRow) provRow.hidden = kind !== 'catalog';
    if (slugRow) slugRow.hidden = kind === 'catalog';
    const prev = scrim.querySelector('#pv-d-slugprev');
    const slug = scrim.querySelector('#pv-d-slug');
    if (prev && slug) prev.textContent = (COMPAT_PREFIX[kind] || '') + slugify(slug.value);
  }

  function slugify(s) {
    return String(s || '').trim().toLowerCase().replace(/[^a-z0-9-]+/g, '-').replace(/^-+|-+$/g, '');
  }

  function factsHtml(c, p) {
    const models = (c.models || []).length;
    const synced = (c.syncedModels || []).length;
    const hidden = (c.hiddenModels || []).length;
    return `<div class="ui-eyebrow">This connection</div>
      <dl class="pv-facts">
        <dt>Connection id</dt><dd class="ui-mono">${esc(c.id)}</dd>
        <dt>Provider</dt><dd class="ui-mono">${esc(c.provider)}${p && p.name && p.name !== c.provider ? ' · ' + esc(p.name) : ''}</dd>
        <dt>Created</dt><dd>${esc(absTime(c.created_at_ms))}</dd>
        <dt>Last model sync</dt><dd>${esc(absTime(c.syncedAtMs))}</dd>
        <dt>Models</dt><dd>${models} manual · ${synced} synced · ${hidden} hidden</dd>
      </dl>`;
  }

  function providerOptions(selected) {
    return state.catalog
      .slice()
      .sort((a, b) => String(a.name).localeCompare(String(b.name)))
      .map((p) => `<option value="${esc(p.id)}"${p.id === selected ? ' selected' : ''}>${esc(p.name)}</option>`)
      .join('');
  }

  function openConnDrawer(opts) {
    const opts2 = opts || {};
    const c = opts2.conn || null;
    const pid = c ? c.provider : (opts2.provider || (state.catalog[0] && state.catalog[0].id) || '');
    const p = meta(pid);
    const isEdit = !!c;
    const kind = isEdit ? (isCompatId(c.provider)
      ? (c.provider.indexOf('anthropic-compatible-cc-') === 0 ? 'cc'
        : c.provider.indexOf('anthropic-compatible') === 0 ? 'anthropic' : 'openai')
      : 'catalog') : 'catalog';
    const slugGuess = isEdit ? (COMPAT_PREFIX[kind] ? c.provider.slice(COMPAT_PREFIX[kind].length) : '') : '';
    const body = `
      <div class="ui-eyebrow">Identity</div>
      <div class="ui-field"><label for="pv-d-kind">Endpoint type</label>
        <select class="ui-select" id="pv-d-kind"${isEdit ? ' disabled' : ''}>
          <option value="catalog"${kind === 'catalog' ? ' selected' : ''}>Catalogue provider</option>
          <option value="openai"${kind === 'openai' ? ' selected' : ''}>OpenAI-compatible endpoint</option>
          <option value="anthropic"${kind === 'anthropic' ? ' selected' : ''}>Anthropic-compatible endpoint</option>
          <option value="cc"${kind === 'cc' ? ' selected' : ''}>Claude Code-compatible endpoint</option>
        </select></div>
      <div class="ui-field" id="pv-d-provrow"${kind === 'catalog' ? '' : ' hidden'}><label for="pv-d-prov">Provider</label>
        <select class="ui-select" id="pv-d-prov"${isEdit ? ' disabled' : ''}>${providerOptions(pid)}</select>
        <div class="ui-help">${state.catalog.length} providers in the catalogue.</div></div>
      <div class="ui-field" id="pv-d-slugrow"${kind === 'catalog' ? ' hidden' : ''}><label for="pv-d-slug">Endpoint slug</label>
        <input class="ui-input" id="pv-d-slug" value="${esc(slugGuess)}" placeholder="my-gateway" spellcheck="false">
        <div class="ui-help">Gateway id: <span class="ui-mono" id="pv-d-slugprev">${esc((COMPAT_PREFIX[kind] || 'openai-compatible-') + (slugGuess || 'my-gateway'))}</span></div></div>
      <div class="ui-field"><label for="pv-d-name">Account name</label>
        <input class="ui-input" id="pv-d-name" value="${esc(c ? (c.name || '') : (p.name || ''))}" placeholder="main"></div>

      <div class="ui-eyebrow">Credentials</div>
      <div class="ui-field"><label for="pv-d-key">API key</label>
        <input class="ui-input" id="pv-d-key" type="password" autocomplete="off" spellcheck="false"
          placeholder="${isEdit ? 'unchanged — leave blank to keep' : 'sk-…'}">
        <div class="ui-help">Stored 0600 in <span class="ui-mono">provider-connections.json</span>; this list only ever shows a mask.</div></div>
      <div class="ui-field"><label for="pv-d-base">Base URL</label>
        <input class="ui-input" id="pv-d-base" value="${esc(c ? (c.baseUrl || '') : '')}" placeholder="https://api.example.com/v1" spellcheck="false">
        <div class="ui-help">Required for a compatible endpoint; empty means the provider default.</div></div>

      <div class="ui-eyebrow">Routing</div>
      <div class="ui-field"><label for="pv-d-apitype">API type</label>
        <input class="ui-input" id="pv-d-apitype" value="${esc(c ? (c.apiType || '') : '')}" placeholder="optional — e.g. responses" spellcheck="false">
        <div class="ui-help">Forces the upstream wire format for this account alone.</div></div>
      <div class="ui-field"><label for="pv-d-models">Models</label>
        <textarea class="ui-textarea" id="pv-d-models" rows="3" placeholder="comma or newline separated — optional">${esc(c ? (c.models || []).join(', ') : '')}</textarea>
        <div class="ui-help">Manual models win over synced ones. Pull the upstream list from <em>Models</em>.</div></div>

      <div class="ui-eyebrow">Egress</div>
      <div class="ui-field"><label for="pv-d-proxy">Proxy URL</label>
        <input class="ui-input" id="pv-d-proxy" value="" autocomplete="off" spellcheck="false"
          placeholder="${c && c.proxyUrl ? 'configured (' + esc(c.proxyUrl) + ') — leave blank to keep' : 'none — socks5://host:1080'}">
        <div class="ui-help">One proxy per account: every request on this credential leaves from that exit.</div></div>
      ${c && c.proxyUrl ? '<label class="pv-check"><input type="checkbox" id="pv-d-proxy-clear">Remove the proxy from this account</label>' : ''}
      ${isEdit ? `<details class="pv-advanced"><summary>Advanced — headers, timeout, probe</summary><div id="pv-advanced" style="margin-top:var(--sp-3)"><div class="ui-help">Loading headers, timeout and probe…</div></div></details>` : ''}
      ${isEdit ? factsHtml(c, p) : ''}`;
    const foot = `<button class="ui-btn ghost" data-act="close">Cancel</button>
      <button class="ui-btn primary" data-act="conn-save">${isEdit ? 'Save changes' : 'Add connection'}</button>`;
    const scrim = openDrawer({
      title: isEdit ? 'Edit connection' : 'Add connection',
      body: body,
      foot: foot,
      mount: (root) => {
        root.dataset.mode = isEdit ? 'edit' : 'add';
        if (isEdit) root.dataset.conn = c.id;
        root.dataset.provider = pid;
        if (isEdit) loadAdvanced(root, c.id);
      },
    });
    if (scrim) syncKindFields(scrim);
  }

  function readVal(root, id) {
    const el = root.querySelector('#' + id);
    return el ? String(el.value || '') : '';
  }
  function readChecked(root, id) {
    const el = root.querySelector('#' + id);
    return !!(el && el.checked);
  }

  async function saveConn(el, root) {
    const isEdit = root.dataset.mode === 'edit';
    const name = readVal(root, 'pv-d-name').trim();
    const key = readVal(root, 'pv-d-key').trim();
    const base = readVal(root, 'pv-d-base').trim();
    const apitype = readVal(root, 'pv-d-apitype').trim();
    const proxy = readVal(root, 'pv-d-proxy').trim();
    const proxyClear = readChecked(root, 'pv-d-proxy-clear');
    const models = readVal(root, 'pv-d-models').split(/[,\n]/).map((s) => s.trim()).filter(Boolean);
    const btn = el;
    btn.disabled = true;
    try {
      if (isEdit) {
        const c = state.conns.find((x) => x.id === root.dataset.conn);
        if (!c) throw new Error('connection disappeared');
        const body = {};
        if (name && name !== c.name) body.name = name;
        if (base && base !== (c.baseUrl || '')) body.baseUrl = base;
        if (key) body.api_key = key;
        if (apitype && apitype !== (c.apiType || '')) body.api_type = apitype;
        if (models.join('\n') !== (c.models || []).join('\n')) body.models = models;
        if (proxyClear) body.proxy_url = null;
        else if (proxy) body.proxy_url = proxy;
        if (!Object.keys(body).length) { say('Nothing changed'); closeDrawer(); return; }
        await api('/v1/provider-connections/' + encodeURIComponent(c.id), {
          method: 'PATCH', headers: { 'content-type': 'application/json' },
          body: JSON.stringify(body),
        });
        say('Connection saved');
      } else {
        const kind = readVal(root, 'pv-d-kind') || 'catalog';
        let provider = '';
        if (kind === 'catalog') provider = readVal(root, 'pv-d-prov');
        else {
          const slug = slugify(readVal(root, 'pv-d-slug'));
          if (!slug) throw new Error('an endpoint slug is required');
          if (!base) throw new Error('a base URL is required for a compatible endpoint');
          provider = COMPAT_PREFIX[kind] + slug;
        }
        if (!provider) throw new Error('pick a provider first');
        const body = {
          id: 'conn-' + Math.random().toString(36).slice(2, 10),
          provider: provider,
          name: name || provider,
          models: models,
          enabled: true,
        };
        if (key) body.api_key = key;
        if (base) body.base_url = base;
        if (apitype) body.api_type = apitype;
        if (proxy) body.proxy_url = proxy;
        await api('/v1/provider-connections', {
          method: 'POST', headers: { 'content-type': 'application/json' },
          body: JSON.stringify(body),
        });
        say('Connection saved');
      }
      closeDrawer();
      await refresh();
    } catch (e) {
      say((e && e.message) || 'Save failed', false);
    } finally {
      btn.disabled = false;
    }
  }

  // ── advanced: extras (headers/timeout) + probe verdict ─────────────────
  // Extras PUT is replace-all and GET returns masked values, so a blank
  // existing value can never be round-tripped: it would overwrite the real
  // secret with its mask. Blank therefore means "keep" only by refusing to
  // PUT until the operator re-enters the value or explicitly removes the
  // row. A backend merge/preserve-masked guard would lift this (flagged).
  let xState = { id: '', headers: [], timeoutMs: null, error: null, verdict: null, probing: false };

  function advancedHtml() {
    if (xState.error) return `<div class="ui-error" role="alert">${esc(xState.error)}</div>
      <button class="ui-btn ghost" data-act="x-reload">${icon('refresh')}Retry</button>`;
    const rows = xState.headers.map((h, i) => `<div class="pv-xrow" data-xrow="${i}">
      <input class="ui-input" data-xname value="${esc(h.name)}" placeholder="Header name" spellcheck="false" aria-label="Header name ${i + 1}">
      <input class="ui-input" data-xvalue type="password" autocomplete="off" spellcheck="false"
        placeholder="${h.existing ? esc(h.masked) + ' — blank cannot keep on save' : 'value'}" aria-label="Header value ${i + 1}">
      <label class="pv-check"><input type="checkbox" data-xremove>Remove</label>
    </div>`).join('');
    const v = xState.verdict;
    const verdict = v ? `<div class="pv-verdict" role="status">
      <div>${chip(v.reachable ? 'reachable' : 'unreachable', v.reachable ? 'ok' : 'err', true)}
        <span class="ui-muted">${Number(v.latency_ms) || 0} ms · ${Number(v.model_count) || 0} models</span></div>
      ${v.error ? `<div class="ui-error">${esc(v.error)}</div>` : ''}
      ${(v.sample_models || []).length ? `<div class="ui-mono ui-small">${esc((v.sample_models || []).join(', '))}</div>` : ''}
      ${v.chat ? `<div>Chat probe: ${chip(v.chat.ok ? 'ok' : 'failed', v.chat.ok ? 'ok' : 'err', true)}
        <span class="ui-mono ui-small">${esc(v.chat.model || '')}</span>
        <span class="ui-muted">${Number(v.chat.latency_ms) || 0} ms</span>
        <div class="ui-small ui-muted">${esc(v.chat.detail || '')}</div></div>` : ''}
    </div>` : '';
    return `
      <div class="ui-field"><label>Custom upstream headers</label>
        <div id="pv-xrows">${rows || '<div class="ui-help">No custom headers.</div>'}</div>
        <button class="ui-btn ghost" data-act="x-add">${icon('add')}Add header</button>
        <div class="ui-help">Values are write-only and shown masked. The save API replaces the whole list and cannot preserve a masked value, so re-enter each kept header's value before saving, or tick Remove. Nothing is sent while a kept value is blank.</div></div>
      <div class="ui-field"><label for="pv-x-timeout">Request timeout override</label>
        <input class="ui-input" id="pv-x-timeout" type="number" min="0" step="500" value="${xState.timeoutMs == null ? '' : esc(xState.timeoutMs)}" placeholder="inherit global">
        <div class="ui-help">Milliseconds; blank inherits the global ceiling (1s floor applies).</div></div>
      <div style="display:flex;gap:6px;flex-wrap:wrap">
        <button class="ui-btn ghost" data-act="x-sync">${icon('sync')}Sync models</button>
        <button class="ui-btn ghost" data-act="x-save">${icon('save')}Save headers &amp; timeout</button>
      </div>
      <div class="ui-field" style="margin-top:var(--sp-3)"><label>Connection probe</label>
        <label class="pv-check"><input type="checkbox" id="pv-x-chat">Also run a chat probe (costs one upstream completion)</label>
        <div style="display:flex;gap:6px;margin-top:6px">
          <button class="ui-btn ghost" data-act="x-probe" ${xState.probing ? 'disabled' : ''}>${icon('network_check')}${xState.probing ? 'Probing…' : 'Probe connection'}</button>
        </div>
        <div class="ui-help">Models listing first, then the optional chat verdict — distinguishes a dead base URL/key from broken chat.</div></div>
      <div id="pv-x-verdict">${verdict}</div>`;
  }

  function paintAdvanced(root) {
    const box = (root || document).querySelector('#pv-advanced');
    if (box) box.innerHTML = advancedHtml();
  }

  async function loadAdvanced(root, id) {
    xState = { id, headers: [], timeoutMs: null, error: null, verdict: null, probing: false };
    try {
      const v = await api('/v1/provider-connections/' + encodeURIComponent(id) + '/extras');
      xState.headers = ((v && v.headers) || []).map((h) => ({ name: h.name || '', masked: h.value || '••••', existing: true }));
      xState.timeoutMs = v && v.timeoutMs != null ? v.timeoutMs : null;
    } catch (e) {
      xState.error = (e && e.message) || 'Could not load connection extras';
    }
    paintAdvanced(root);
  }

  async function saveExtras(el, root) {
    const rows = Array.from(root.querySelectorAll('[data-xrow]'));
    const headers = [];
    const keptBlank = [];
    for (const row of rows) {
      const i = Number(row.dataset.xrow);
      const orig = xState.headers[i] || {};
      if (row.querySelector('[data-xremove]').checked) continue;
      const name = row.querySelector('[data-xname]').value.trim();
      const value = row.querySelector('[data-xvalue]').value;
      if (!name && !value) continue;
      if (!name) { say('Every header needs a name', false); return; }
      if (value.indexOf('••••') >= 0) { say('Refusing to save a masked value for ' + name, false); return; }
      if (!value) { keptBlank.push(name); continue; }
      headers.push({ name, value });
    }
    if (keptBlank.length) {
      say('Re-enter the value for ' + keptBlank.join(', ') + ' or tick Remove — blank cannot keep a masked secret on a replace-all save', false);
      return;
    }
    const tRaw = readVal(root, 'pv-x-timeout').trim();
    const timeoutMs = tRaw === '' ? null : Math.max(0, Math.round(Number(tRaw) || 0)) || null;
    el.disabled = true;
    try {
      const v = await api('/v1/provider-connections/' + encodeURIComponent(xState.id) + '/extras', {
        method: 'PUT', headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ headers, timeoutMs }),
      });
      xState.headers = ((v && v.headers) || []).map((h) => ({ name: h.name || '', masked: h.value || '••••', existing: true }));
      xState.timeoutMs = v && v.timeoutMs != null ? v.timeoutMs : null;
      say('Headers and timeout saved');
      paintAdvanced(root);
    } catch (e) {
      say((e && e.message) || 'Extras save failed', false);
    } finally { el.disabled = false; }
  }

  async function probeConn(el, root) {
    const chat = readChecked(root, 'pv-x-chat');
    xState.probing = true; paintAdvanced(root);
    try {
      xState.verdict = await api('/v1/provider-connections/' + encodeURIComponent(xState.id) + '/probe', {
        method: 'POST', headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ chat }),
      });
    } catch (e) {
      xState.verdict = { reachable: false, latency_ms: 0, model_count: 0, sample_models: [], error: (e && e.message) || 'Probe failed' };
    } finally {
      xState.probing = false;
      // paintAdvanced would reset the chat checkbox; restore it.
      paintAdvanced(root);
      const box = root.querySelector('#pv-x-chat');
      if (box) box.checked = chat;
    }
  }

  // ── per-connection models ────────────────────────────────────────────────
  let mState = { id: '', q: '', vis: 'all', view: null, error: null };

  function paintModels(scrim) {
    const box = scrim.querySelector('#pv-mbox');
    if (!box) return;
    if (mState.error) {
      box.innerHTML = `<div class="ui-error" style="display:flex;gap:8px;align-items:center">
        ${icon('error')}<span style="flex:1">${esc(mState.error)}</span>
        <button class="ui-btn ghost" data-act="m-reload">${icon('refresh')}Retry</button></div>`;
      return;
    }
    if (!mState.view) { box.innerHTML = `<div class="ui-empty" style="min-height:88px">${icon('hourglass_empty')}<div>Loading models…</div></div>`; return; }
    const view = mState.view;
    const cards = (view.cards || []).filter((c) => {
      if (mState.vis === 'visible' && c.hidden) return false;
      if (mState.vis === 'hidden' && !c.hidden) return false;
      if (mState.q && c.model.toLowerCase().indexOf(mState.q.toLowerCase()) < 0) return false;
      return true;
    });
    const total = (view.cards || []).length;
    const visible = (view.cards || []).filter((c) => !c.hidden).length;
    const rows = cards.map((c) => {
      const caps = c.capabilities || {};
      const ctx = Number(caps.contextWindow);
      const src = c.source === 'registry' ? 'built-in' : c.source;
      const capChips = [
        caps.maxOutputTokens ? 'out ' + (Number(caps.maxOutputTokens) >= 1000 ? Math.round(Number(caps.maxOutputTokens)/1000)+'K' : caps.maxOutputTokens) : '',
        caps.supportsVision ? 'vision' : '', caps.supportsPdf ? 'pdf' : '',
        caps.supportsReasoning ? 'reasoning' : '',
        Array.isArray(caps.input) && caps.input.length ? caps.input.join('+') : '',
        Array.isArray(caps.reasoningEfforts) && caps.reasoningEfforts.length ? 'effort ' + caps.reasoningEfforts.join('/') : '',
      ].filter(Boolean).map((x) => chip(x)).join('');
      return `<tr>
        <td><div class="pv-mrow-model"><span class="ui-mono" title="${esc(mState.view.provider + '/' + c.model)}">${esc(c.model)}</span></div>${capChips ? `<div class="pv-caps">${capChips}</div>` : ''}</td>
        <td class="pv-hide-sm">${chip(src)}</td>
        <td class="num pv-col-num pv-hide-sm" title="Context window">${ctx > 0 ? (ctx >= 1000 ? Math.round(ctx / 1000) + 'K' : String(ctx)) : '—'}</td>
        <td class="pv-col-status">${chip(c.hidden ? 'hidden' : 'routable', c.hidden ? '' : 'ok', !c.hidden)}</td>
        <td class="pv-col-acts"><div class="pv-acts" style="opacity:1">
          <button class="ui-iconbtn" data-act="m-test" data-id="${esc(view.id)}" data-model="${esc(c.model)}" title="Test this model">${icon('play_arrow')}</button>
          <button class="ui-iconbtn" data-act="m-toggle" data-id="${esc(view.id)}" data-model="${esc(c.model)}" data-hidden="${c.hidden ? '1' : '0'}" title="${c.hidden ? 'Route this model again' : 'Hide from routing'}">${icon(c.hidden ? 'visibility_off' : 'visibility')}</button>
          <button class="ui-iconbtn" data-act="m-copy" data-model="${esc(mState.view.provider + '/' + c.model)}" title="Copy gateway id">${icon('content_copy')}</button>
          ${c.source === 'manual' ? `<button class="ui-iconbtn" data-act="m-del" data-id="${esc(view.id)}" data-model="${esc(c.model)}" title="Remove this manual model">${icon('delete')}</button>` : ''}
        </div></td>
      </tr>`;
    }).join('');
    box.innerHTML = `
      <div class="ui-toolbar" style="padding:0 0 var(--sp-2);border-bottom:0;flex-wrap:wrap">
        <label class="ui-search pv-search" style="flex:1 1 160px">
          <span class="material-symbols-outlined">search</span>
          <input id="pv-m-q" type="search" placeholder="Filter models" value="${esc(mState.q)}" spellcheck="false">
        </label>
        <div class="ui-seg" id="pv-m-vis">
          <button data-act="m-vis" data-vis="all" aria-pressed="${mState.vis === 'all'}">All</button>
          <button data-act="m-vis" data-vis="visible" aria-pressed="${mState.vis === 'visible'}">Routable</button>
          <button data-act="m-vis" data-vis="hidden" aria-pressed="${mState.vis === 'hidden'}">Hidden</button>
        </div>
        <button class="ui-btn ghost" data-act="m-sync" data-id="${esc(view.id)}">${icon('sync')}Sync</button>
      </div>
      <table class="ui-tbl">
        <thead><tr><th>Model</th><th class="pv-hide-sm">Source</th><th class="num pv-col-num pv-hide-sm">Context</th>
          <th class="pv-col-status">State</th><th class="pv-col-acts"><span class="sr-only">Actions</span></th></tr></thead>
        <tbody>${rows || `<tr><td colspan="5" style="height:auto"><div class="ui-empty" style="min-height:88px">${icon('search_off')}<div>No model matches this filter.</div></div></td></tr>`}</tbody>
      </table>
      <div class="pv-pop-foot" style="padding-top:var(--sp-3)">
        <span class="ui-small ui-muted">${visible}/${total} routable · synced ${esc(relTime(view.syncedAtMs))}</span>
        <span style="display:flex;gap:6px">
          <button class="ui-btn ghost" data-act="m-showall">${icon('visibility')}Show all</button>
          <button class="ui-btn ghost" data-act="m-hideall">${icon('visibility_off')}Hide all</button>
        </span>
      </div>
      <div class="ui-field" style="margin-top:var(--sp-3)"><label for="pv-m-add">Add a model by id</label>
        <div style="display:flex;gap:6px">
          <input class="ui-input" id="pv-m-add" placeholder="e.g. claude-sonnet-4-5" spellcheck="false">
          <button class="ui-btn ghost" data-act="m-add" data-id="${esc(view.id)}">${icon('add')}Add</button>
        </div>
        <div class="ui-help">Hand-added models survive every sync; delete one with the row action.</div></div>`;
  }

  async function loadModels(id) {
    const scrim = document.getElementById('pv-scrim');
    if (!scrim) return;
    mState.id = id;
    mState.error = null;
    mState.view = null;
    paintModels(scrim);
    try {
      mState.view = await api('/v1/provider-connections/' + encodeURIComponent(id) + '/models');
    } catch (e) {
      mState.error = (e && e.message) || 'Could not load models';
    }
    paintModels(scrim);
  }

  function openModelsDrawer(connId) {
    const c = state.conns.find((x) => x.id === connId);
    if (!c) return;
    mState = { id: connId, q: '', vis: 'all', view: null, error: null };
    openDrawer({
      title: (c.name || c.id) + ' · models',
      body: '<div id="pv-mbox"></div>',
      foot: '<button class="ui-btn ghost" data-act="close">Close</button>',
    });
    loadModels(connId);
  }

  async function patchConn(id, body) {
    await api('/v1/provider-connections/' + encodeURIComponent(id), {
      method: 'PATCH', headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
    });
  }

  async function syncModels(id) {
    const el = document.querySelector('[data-act="m-sync"]');
    if (el) el.disabled = true;
    try {
      const r = await api('/v1/provider-connections/' + encodeURIComponent(id) + '/sync-models', { method: 'POST' });
      say(r && r.ok ? (r.synced || 0) + ' models synced' : ((r && r.detail) || 'Sync failed'), !!(r && r.ok));
    } catch (e) {
      say((e && e.message) || 'Sync failed', false);
    }
    if (el) el.disabled = false;
    await loadModels(id);
    await refresh();
  }

  async function testModel(id, model) {
    try {
      const v = await api('/v1/provider-connections/' + encodeURIComponent(id) + '/test', {
        method: 'POST', headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ model: model }),
      });
      say(v && v.ok ? 'ok · ' + (v.latency_ms || 0) + 'ms' : ((v && v.detail) || 'Test failed'), !!(v && v.ok));
    } catch (e) {
      say((e && e.message) || 'Test failed', false);
    }
  }

  async function toggleModel(id, model, isHidden) {
    const view = mState.view;
    if (!view) return;
    const hidden = new Set(view.hidden || []);
    if (isHidden) hidden.delete(model); else hidden.add(model);
    try {
      await patchConn(id, { hidden_models: Array.from(hidden) });
    } catch (e) {
      say((e && e.message) || 'Update failed', false);
      return;
    }
    await loadModels(id);
    await refresh();
  }

  async function delModel(id, model) {
    if (!window.confirm('Remove the manual model "' + model + '" from this connection?')) return;
    try {
      await api('/v1/provider-connections/' + encodeURIComponent(id) + '/models/' + encodeURIComponent(model), { method: 'DELETE' });
      say('Model removed');
    } catch (e) {
      say((e && e.message) || 'Remove failed', false);
    }
    await loadModels(id);
    await refresh();
  }

  async function addModel(root) {
    const input = root.querySelector('#pv-m-add');
    const model = input ? input.value.trim() : '';
    if (!model) return;
    const view = mState.view;
    if (!view) return;
    const manual = (view.manual || []).slice();
    if (manual.indexOf(model) >= 0) { say('Model already listed'); return; }
    manual.push(model);
    try {
      await patchConn(view.id, { models: manual });
      say('Model added');
    } catch (e) {
      say((e && e.message) || 'Add failed', false);
      return;
    }
    if (input) input.value = '';
    await loadModels(view.id);
    await refresh();
  }

  async function bulkVisible(root, hide) {
    const view = mState.view;
    if (!view) return;
    const all = (view.cards || []).map((c) => c.model);
    try {
      await patchConn(view.id, { hidden_models: hide ? all : [] });
      say(hide ? 'All models hidden' : 'All models routable');
    } catch (e) {
      say((e && e.message) || 'Update failed', false);
    }
    await loadModels(view.id);
    await refresh();
  }

  // ── import ───────────────────────────────────────────────────────────────
  function openImportDrawer() {
    openDrawer({
      title: 'Import providers',
      body: `
        <div class="ui-field"><label for="pv-i-file">File</label>
          <input class="ui-input" id="pv-i-file" type="file" accept=".json,application/json" style="padding:6px 8px;height:auto">
          <div class="ui-help">A JSON array, or an object with a <span class="ui-mono">connections</span> array.</div></div>
        <div class="ui-field"><label for="pv-i-json">JSON</label>
          <textarea class="ui-textarea" id="pv-i-json" rows="10" spellcheck="false" placeholder='[{"provider":"openai","name":"main","api_key":"sk-..."}]'></textarea></div>
        <div style="display:flex;gap:8px">
          <button class="ui-btn ghost" data-act="i-template">${icon('download')}Template</button>
        </div>
        <div class="ui-small" id="pv-i-out" role="status"></div>`,
      foot: `<button class="ui-btn ghost" data-act="close">Cancel</button>
        <button class="ui-btn primary" data-act="i-go">Import</button>`,
      mount: (root) => {
        const file = root.querySelector('#pv-i-file');
        if (file) file.addEventListener('change', async () => {
          const f = file.files && file.files[0];
          if (!f) return;
          try { root.querySelector('#pv-i-json').value = await f.text(); }
          catch (e) { say('Could not read that file', false); }
        });
      },
    });
  }

  async function doImport(el, root) {
    const raw = readVal(root, 'pv-i-json');
    let parsed;
    try { parsed = JSON.parse(raw); } catch (e) { say('That is not valid JSON', false); return; }
    const list = Array.isArray(parsed) ? parsed : (parsed && parsed.connections);
    if (!Array.isArray(list) || !list.length) { say('No connections in that JSON', false); return; }
    el.disabled = true;
    const out = root.querySelector('#pv-i-out');
    if (out) out.textContent = 'Importing ' + list.length + '…';
    try {
      const r = await api('/v1/provider-connections/import', {
        method: 'POST', headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ connections: list }),
      });
      const errs = (r && r.errors) || [];
      const imported = (r && r.imported) || 0;
      say(imported + ' imported' + (errs.length ? ', ' + errs.length + ' errors' : ''), !errs.length);
      if (errs.length) {
        // Keep the drawer open with the full per-entry list; the pasted JSON
        // stays put so the operator can fix the rejected entries and retry.
        if (out) {
          out.innerHTML = esc(imported + ' imported · ' + errs.length
            + ' rejected — fix these entries and import again:')
            + importErrorsHtml(errs);
        }
        await refresh();
      } else {
        closeDrawer();
        await refresh();
      }
    } catch (e) {
      if (out) out.textContent = 'Import failed: ' + ((e && e.message) || 'unknown error');
      say((e && e.message) || 'Import failed', false);
    } finally {
      el.disabled = false;
    }
  }

  // ── test results (parity: ProviderTestResultsView) ───────────────────────
  async function batchTest(mode, providerId) {
    const payload = { mode: mode || 'all' };
    if (providerId) payload.providerId = providerId;
    let data = null;
    try {
      data = await api('/v1/providers/test-batch', {
        method: 'POST', headers: { 'content-type': 'application/json' },
        body: JSON.stringify(payload),
      });
    } catch (e) {
      say((e && e.message) || 'Test failed', false);
      return;
    }
    const results = (data && data.results) || [];
    const s = (data && data.summary) || {};
    say(s.failed ? (s.passed || 0) + ' passed, ' + s.failed + ' failed of ' + (s.total || 0) + ''
      : 'All ' + (s.total || 0) + ' tests passed', !s.failed);
    const rows = results.map((r) => `<tr>
      <td><span class="pv-name" title="${esc(r.provider || '')}">${esc(r.connectionName || r.provider || '—')}</span></td>
      <td class="pv-key pv-hide-sm"><span class="ui-mono">${esc(r.provider || '')}</span></td>
      <td class="pv-col-status">${chip(r.valid ? 'ok' : 'failed', r.valid ? 'ok' : 'err', true)}</td>
      <td class="num pv-col-num">${r.latencyMs ? esc(r.latencyMs) + 'ms' : '—'}</td>
      <td class="pv-hide-sm"><span class="ui-small ui-muted">${esc((r.error || (r.diagnosis && r.diagnosis.type) || '').slice(0, 90))}</span></td>
    </tr>`).join('');
    openDrawer({
      title: 'Test results',
      body: `<div class="ui-small ui-muted" style="margin-bottom:var(--sp-2)">
          ${esc(String(mode || 'all'))} · ${s.total || 0} tested · <span style="color:var(--ui-ok)">${s.passed || 0} passed</span>${s.failed ? ` · <span style="color:var(--ui-err)">${s.failed} failed</span>` : ''}
        </div>
        <table class="ui-tbl"><thead><tr><th>Connection</th><th class="pv-hide-sm">Provider</th><th class="pv-col-status">Verdict</th>
          <th class="num pv-col-num">Latency</th><th class="pv-hide-sm">Detail</th></tr></thead>
          <tbody>${rows || `<tr><td colspan="5" style="height:auto"><div class="ui-empty" style="min-height:88px">${icon('info')}<div>No active connection in this group.</div></div></td></tr>`}</tbody>
        </table>`,
      foot: '<button class="ui-btn ghost" data-act="close">Close</button>',
    });
  }

  async function testConn(id, withModel) {
    const c = state.conns.find((x) => x.id === id);
    const p = c ? meta(c.provider) : null;
    let body;
    if (withModel) {
      const model = p && (p.models || [])[0];
      body = model ? JSON.stringify({ model: model }) : undefined;
    }
    try {
      const v = await api('/v1/provider-connections/' + encodeURIComponent(id) + '/test', {
        method: 'POST', headers: { 'content-type': 'application/json' }, body: body,
      });
      say(v && v.ok ? 'ok · ' + (v.latency_ms || 0) + 'ms' + (v.model ? ' · ' + v.model : '')
        : ((v && v.detail) || 'Test failed'), !!(v && v.ok));
    } catch (e) {
      say((e && e.message) || 'Test failed', false);
    }
  }

  // ── events ───────────────────────────────────────────────────────────────
  const acts = {
    retry: () => { state.loading = true; paint(); refresh(); },
    add: () => openConnDrawer({}),
    addconn: (el) => openConnDrawer({ provider: el.dataset.provider }),
    import: () => openImportDrawer(),
    testall: (el) => batchTest(el.dataset.mode || 'all', el.dataset.provider || null),
    mode: (el) => { state.mode = el.dataset.mode || 'all'; syncUrl(); paint(); },
    filters: () => togglePop(true),
    'close-filters': () => togglePop(false),
    'clear-filters': () => {
      state.f = { cat: '', media: '', model: '', free: false, flat: false };
      state.q = '';
      const q = document.getElementById('pv-q');
      if (q) q.value = '';
      const pop = document.getElementById('pv-pop');
      if (pop) pop.innerHTML = popHtml();
      syncUrl();
      paint();
    },
    test: (el) => testConn(el.dataset.id, true),
    retest: (el) => testConn(el.dataset.id, false),
    toggle: async (el) => {
      const on = el.dataset.on === '1';
      try {
        await patchConn(el.dataset.id, { enabled: !on });
        say(on ? 'Account disabled' : 'Account enabled');
      } catch (e) { say((e && e.message) || 'Update failed', false); }
      await refresh();
    },
    edit: (el) => {
      const c = state.conns.find((x) => x.id === el.dataset.id);
      if (c) openConnDrawer({ conn: c });
    },
    proxy: (el) => {
      const c = state.conns.find((x) => x.id === el.dataset.id);
      if (!c) return;
      const scrim = openConnDrawer({ conn: c });
      const input = scrim && scrim.querySelector('#pv-d-proxy');
      if (input) { try { input.focus(); input.select(); } catch (e) { /* noop */ } }
    },
    models: (el) => openModelsDrawer(el.dataset.id),
    del: async (el) => {
      const c = state.conns.find((x) => x.id === el.dataset.id);
      if (!c) return;
      if (!window.confirm('Delete the connection "' + (c.name || c.id) + '" of ' + c.provider + '?')) return;
      try {
        await api('/v1/provider-connections/' + encodeURIComponent(c.id), { method: 'DELETE' });
        say('Connection deleted');
      } catch (e) { say((e && e.message) || 'Delete failed', false); }
      await refresh();
    },
  };

  function togglePop(open) {
    const pop = document.getElementById('pv-pop');
    const btn = document.getElementById('pv-fbtn');
    if (!pop || !btn) return;
    const want = typeof open === 'boolean' ? open : pop.hidden;
    pop.hidden = !want;
    btn.setAttribute('aria-expanded', want ? 'true' : 'false');
    if (want) {
      const first = pop.querySelector('select, input');
      if (first) setTimeout(() => { try { first.focus(); } catch (e) { /* noop */ } }, 20);
    }
  }

  function syncUrl() {
    try {
      const u = new URL(location.href);
      const set = (k, v) => { if (v) u.searchParams.set(k, v); else u.searchParams.delete(k); };
      set('search', state.q.trim());
      set('model', state.f.model.trim());
      set('mode', state.mode !== 'all' ? state.mode : null);
      set('cat', state.f.cat);
      set('media', state.f.media);
      history.replaceState(history.state, '', u.toString());
    } catch (e) { /* file:// or opaque origin */ }
  }

  function readUrl() {
    try {
      const u = new URL(location.href);
      const q = u.searchParams.get('search');
      const m = u.searchParams.get('model');
      const md = u.searchParams.get('mode');
      const cat = u.searchParams.get('cat');
      const mk = u.searchParams.get('media');
      if (q) state.q = q;
      if (m) state.f.model = m;
      if (md === 'all' || md === 'configured' || md === 'errors') state.mode = md;
      if (cat && CATS.some(([id]) => id === cat)) state.f.cat = cat;
      if (mk && MEDIA.some(([id]) => id === mk)) state.f.media = mk;
      // /dashboard/providers/<id> is a real deep link: a bare id after the
      // section segment opens that provider instead of falling back to the index.
      const m2 = location.pathname.match(/\/dashboard\/providers\/([^/]+)\/?$/);
      if (m2) {
        let id = m2[1];
        try { id = decodeURIComponent(id); } catch (e) { /* keep raw */ }
        if (id && id !== 'services') state.detail = id;
      }
    } catch (e) { /* no url */ }
  }

  function bind(root) {
    if (root.dataset.bound === '1') return;
    root.dataset.bound = '1';

    root.addEventListener('click', (e) => {
      const el = e.target.closest && e.target.closest('[data-act]');
      if (!el) {
        const pop = document.getElementById('pv-pop');
        if (pop && !pop.hidden && !e.target.closest('#pv-pop') && !e.target.closest('#pv-fbtn')) togglePop(false);
        return;
      }
      const fn = acts[el.dataset.act];
      if (!fn) return;
      e.preventDefault();
      fn(el, e);
    });

    root.addEventListener('input', (e) => {
      const el = e.target;
      if (!el) return;
      if (el.id === 'pv-q') { state.q = el.value; paint(); return; }
      if (el.id === 'pv-f-model') { state.f.model = el.value; syncUrl(); paint(); }
    });

    root.addEventListener('change', (e) => {
      const el = e.target;
      if (!el) return;
      if (el.id === 'pv-f-cat') { state.f.cat = el.value; syncUrl(); paint(); }
      if (el.id === 'pv-f-media') { state.f.media = el.value; syncUrl(); paint(); }
      if (el.id === 'pv-f-free') { state.f.free = el.checked; syncUrl(); paint(); }
      if (el.id === 'pv-f-flat') { state.f.flat = el.checked; syncUrl(); paint(); }
    });
  }

  drawerActs.close = () => closeDrawer();
  drawerActs['conn-save'] = (el, root) => saveConn(el, root);
  drawerActs['m-reload'] = () => loadModels(mState.id);
  drawerActs['m-sync'] = (el) => syncModels(el.dataset.id);
  drawerActs['m-test'] = (el) => testModel(el.dataset.id, el.dataset.model);
  drawerActs['m-toggle'] = (el) => toggleModel(el.dataset.id, el.dataset.model, el.dataset.hidden === '1');
  drawerActs['m-del'] = (el) => delModel(el.dataset.id, el.dataset.model);
  drawerActs['m-add'] = (el, root) => addModel(root);
  drawerActs['m-showall'] = (el, root) => bulkVisible(root, false);
  drawerActs['m-hideall'] = (el, root) => bulkVisible(root, true);
  drawerActs['m-vis'] = (el, root) => {
    mState.vis = el.dataset.vis;
    paintModels(root);
  };
  drawerActs['m-copy'] = (el) => {
    const text = el.dataset.model || '';
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(text).then(() => say('Copied ' + text), () => say('Copy failed', false));
    } else say(text);
  };
  drawerActs['i-template'] = () => {
    const blob = new Blob([JSON.stringify([{ provider: 'openai', name: 'main', api_key: 'sk-...', base_url: '', models: [] }], null, 2)], { type: 'application/json' });
    const a = document.createElement('a');
    a.href = URL.createObjectURL(blob);
    a.download = 'providers-template.json';
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 4000);
  };
  drawerActs['i-go'] = (el, root) => doImport(el, root);
  drawerActs['x-reload'] = (el, root) => loadAdvanced(root, xState.id);
  drawerActs['x-add'] = (el, root) => { root.querySelectorAll('[data-xrow]').forEach((r)=>{const i=Number(r.dataset.xrow); if(xState.headers[i]) xState.headers[i].name=r.querySelector('[data-xname]').value;}); xState.headers.push({ name: '', masked: '', existing: false }); paintAdvanced(root); };
  drawerActs['x-save'] = (el, root) => saveExtras(el, root);
  drawerActs['x-probe'] = (el, root) => probeConn(el, root);
  drawerActs['x-sync'] = () => syncModels(xState.id);

  document.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape') return;
    if (!document.getElementById('pv-page')) return;
    if (document.getElementById('pv-scrim')) { closeDrawer(); return; }
    const pop = document.getElementById('pv-pop');
    if (pop && !pop.hidden) togglePop(false);
  });

  // ── page module ──────────────────────────────────────────────────────────
  PAGES.providers = {
    title: 'Providers',
    body() {
      closeDrawer();
      mState = { id: '', q: '', vis: 'all', view: null, error: null };
      readUrl();
      highlight = (function () {
        try {
          if (window.__dashboardProviderDetail) return String(window.__dashboardProviderDetail);
          if (window.history.state && window.history.state.providerId) return String(window.history.state.providerId);
        } catch (e) { /* noop */ }
        return null;
      })();
      try { delete window.__dashboardProviderDetail; } catch (e) { /* noop */ }
      const modeBtn = (id, label) =>
        `<button data-act="mode" data-mode="${id}" aria-pressed="${state.mode === id ? 'true' : 'false'}">${label}</button>`;
      return `<div class="ui-page" id="pv-page">
        <div class="ui-phead">
          <div class="ui-phead-main">
            <h1>Providers</h1>
            <div class="ui-phead-sub" id="pv-sub">${esc(subLine())}</div>
          </div>
          <div class="ui-phead-actions">
            <button class="ui-btn ghost" data-act="testall" data-mode="all">${icon('play_arrow')}<span>Test all</span></button>
            <button class="ui-btn ghost" data-act="import">${icon('upload_file')}<span>Import</span></button>
          </div>
        </div>
        <div class="ui-card ui-toolbar" id="pv-toolbar">
          <label class="ui-search pv-search" for="pv-q">
            <span class="material-symbols-outlined">search</span>
            <input id="pv-q" type="search" placeholder="Search providers, accounts, models" value="${esc(state.q)}" autocomplete="off" spellcheck="false">
          </label>
          <div class="ui-seg" id="pv-mode" role="group" aria-label="Connection state">
            ${modeBtn('all', 'All')}${modeBtn('configured', 'Configured')}${modeBtn('errors', 'Errors')}
          </div>
          <span class="pv-fwrap">
            <button class="ui-btn ghost" id="pv-fbtn" data-act="filters" aria-expanded="false" aria-controls="pv-pop">
              ${icon('tune')}<span>Filters<span id="pv-fcount">${filterCount() ? ' (' + filterCount() + ')' : ''}</span></span>
            </button>
            <div class="pv-pop" id="pv-pop" hidden>${popHtml()}</div>
          </span>
          <span class="ui-spacer"></span>
          <button class="ui-btn primary" data-act="add">${icon('add')}Add provider</button>
        </div>
        <div id="pv-list">${state.loading ? skeleton() : listHtml()}</div>
      </div>`;
    },
    async after() {
      const root = document.getElementById('pv-page');
      if (!root) return;
      bind(root);
      if (!state.catalog.length || state.error || state.loading) {
        state.loading = true;
        paint();
        await refresh();
      } else {
        paint();
      }
    },
  };
})();
