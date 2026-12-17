/* omniroute-rust dashboard — sidebar mirroring the original
 * src/shared/constants/sidebarVisibility/sections.ts (v3.8.x). */
const $ = (id) => document.getElementById(id);
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
// Payload guards: API responses are not trusted to match the documented
// shape (the preview harness answers {} for unknown endpoints, and a
// partial/error payload must render an empty state, not throw a TypeError
// that blanks the page). arr()/obj() coerce anything unexpected to the
// empty value the renderers already handle.
const arr = (v) => (Array.isArray(v) ? v : []);
const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});
// Catalog colours land inside style="..." attributes, where esc() is not
// enough: a value like `red;position:fixed;inset:0` would inject extra CSS
// declarations. Only plain hex colours pass; anything else gets the accent.
const safeColor = (v, fallback = 'var(--color-primary)') =>
  (typeof v === 'string' && /^#(?:[0-9a-f]{3}|[0-9a-f]{6}|[0-9a-f]{8})$/i.test(v.trim()) ? v.trim() : fallback);
// Catalog website URLs land in href="...", where esc() does not stop a
// javascript: URL. Only http(s) links render.
const safeHttpUrl = (v) => {
  try { const u = new URL(String(v || '')); return (u.protocol === 'http:' || u.protocol === 'https:') ? u.href : ''; }
  catch { return ''; }
};
// Server/upstream error text is operator-useful but untrusted: it can echo
// filesystem paths, IPs, or credential-shaped strings. Scrub those shapes
// before any detail string reaches the page (esc() still applies on top).
const scrubDetail = (v) => String(v ?? '')
  .replace(/\bBearer\s+\S+/gi, 'Bearer ••••')
  .replace(/\bsk-[A-Za-z0-9_-]{8,}\b/g, 'sk-••••')
  .replace(/\b(?:\d{1,3}\.){3}\d{1,3}(?::\d+)?\b/g, '•••.•••.•••.•••')
  .replace(/[A-Za-z]:\\(?:[^\\\s]+\\)+[^\\\s]*/g, '•••')
  .replace(/(?:\/[\w.@~-]+){2,}/g, '/•••');
// ApiError renders {error:{message,type,code}}; some handlers return
// {detail}/{message}. Pull whichever detail exists instead of "HTTP 400".
const errorDetailFrom = (j, status) => {
  const o = obj(j);
  const detail = obj(o.error).message || o.detail || o.message || (typeof o.error === 'string' ? o.error : '');
  const clean = scrubDetail(detail).trim();
  return clean ? `${clean} (HTTP ${status})` : `HTTP ${status}`;
};
// Like api(), but preserves the server's error detail. api() throws only
// "path: HTTP n", which discards exactly the reason an operator needs.
async function apiDetailed(path, opts = {}) {
  const token = localStorage.getItem('omniroute_session');
  const headers = Object.assign({}, opts.headers || {});
  if (token && !headers.authorization) headers.authorization = 'Bearer ' + token;
  const r = await fetch(path, { ...opts, headers });
  const text = await r.text().catch(() => '');
  let j = null;
  try { j = text ? JSON.parse(text) : null; } catch { /* plain-text body */ }
  if (!r.ok) {
    if (r.status === 401) showLogin(true);
    throw new Error(j ? errorDetailFrom(j, r.status) : scrubDetail(text).trim().slice(0, 300) || ('HTTP ' + r.status));
  }
  return j;
}

// ── i18n: original messages pack lookup ──
// BASE_PACK holds the English pack and acts as the fallback for every locale:
// a key missing from a translation falls back to English instead of vanishing.
let PACK = null;
let BASE_PACK = null;
async function loadPack(code) {
  PACK = null;
  try {
    const r = await fetch('/dashboard/locales/' + code + '.json');
    if (r.ok) PACK = await r.json();
  } catch {}
}
function lookup(pack, key) {
  if (!pack) return null;
  let cur = pack;
  for (const seg of key.split('.')) {
    cur = cur && cur[seg];
    if (!cur) return null;
  }
  return cur;
}
// The pack generator leaves this marker on a value it has not translated yet.
// It signals "needs work" to anyone grepping the locales; it is not a
// translation, so it must never reach the page (the traffic-inspector page
// rendered the literal `__MISSING__:Inspect request…`).
const MISSING_MARK = '__MISSING__:';
const isTranslated = (v) => typeof v === 'string' && v && !v.startsWith(MISSING_MARK);
// Last resort: show the wording without the marker rather than the marker.
const withoutMark = (v) => {
  if (typeof v !== 'string' || !v.startsWith(MISSING_MARK)) return v || null;
  const rest = v.slice(MISSING_MARK.length).replace(/^\s+/, '');
  return rest || null;
};
function T(key) {
  const v = lookup(PACK, key);
  if (isTranslated(v)) return v;
  // Untranslated (or absent) in this locale: the English base pack is the
  // source of truth, same as if the key were simply missing.
  const b = lookup(BASE_PACK, key);
  if (isTranslated(b)) return b;
  return withoutMark(b) || withoutMark(v);
}
const label = (k, fallback) => T('sidebar.' + k) || fallback;
const subLabel = (k, fallback, keyOverride) =>
  (keyOverride ? T(keyOverride) : null) || (k ? T('sidebar.' + k + 'Subtitle') || fallback : fallback);

// ── durable history first ──
// Every request is appended to $DATA_DIR/history/YYYY-MM-DD.jsonl; /v1/history
// reads those files and survives a restart, while /v1/logs is a 500-entry ring
// that forgets everything on boot. Anything that shows request rows goes
// through here, so a restart no longer empties KPIs, combo detail or export.
// An empty history is not proof of an idle gateway (the writer flushes on an
// interval), so fall back to the ring rather than showing a blank page.
async function readLogs({ limit = 200, days = 1, qs = '' } = {}) {
  const extra = qs ? '&' + qs : '';
  try {
    const h = await api('/v1/history?limit=' + limit + '&days=' + days + extra);
    const rows = arr(obj(h).entries);
    if (rows.length) return { logs: rows, source: 'durable', total: h.total ?? rows.length };
  } catch { /* fall through to the ring */ }
  const r = await api('/v1/logs?limit=' + limit + extra);
  const rows = arr(obj(r).logs);
  return { logs: rows, source: 'ring', total: rows.length };
}

async function api(path, opts = {}) {
  const token = localStorage.getItem('omniroute_session');
  const headers = Object.assign({}, opts.headers || {});
  if (token) headers.authorization = 'Bearer ' + token;
  const r = await fetch(path, { ...opts, headers });
  if (r.status === 401) {
    const tok = localStorage.getItem('omniroute_session') || '';
    const me = await fetch('/v1/auth/me', tok ? { headers: { authorization: 'Bearer ' + tok } } : {}).then((x) => x.json());
    if (!me.authenticated) {
      if (tok) localStorage.removeItem('omniroute_session');
      showLogin(true); throw new Error(path + ': 401');
    }
    const retry = await fetch(path, { ...opts, headers });
    if (!retry.ok) throw new Error(path + ': HTTP ' + retry.status);
    return retry.json();
  }
  if (!r.ok) throw new Error(path + ': HTTP ' + r.status);
  return r.json();
}


// ── provider logo: material symbol, or a colored initials badge when the
// catalog icon has no subset glyph (parity: ProviderIcon's textIcon fallback,
// which never renders raw text). ──
function provIcon(p, box = 34, font = 19) {
  const color = safeColor(p && p.color);
  // Alpha suffix only works on a 6-digit hex; the var() fallback uses the
  // shared accent-surface token instead.
  const bg = /^#[0-9a-f]{6}$/i.test(color)
    ? `color:${color};background:${color}15;border-radius:8px;width:${box}px;height:${box}px`
    : `color:${color};background:var(--ci-color-accent-surface-subtle);border-radius:8px;width:${box}px;height:${box}px`;
  if (p && p.iconText) return `<span class="plogo2 icon-text" style="${bg}">${esc(p.iconText)}</span>`;
  return `<span class="plogo2" style="${bg}"><span class="material-symbols-outlined" style="font-size:${font}px">${esc((p && p.icon) || 'cloud')}</span></span>`;
}

// ── icon accents: one accent only (UI-PLAN design contract). The old
// deterministic rainbow hash gave every sidebar/combo/key icon its own hue,
// which read as confetti and failed contrast in the light theme. The
// signature stays so call sites do not change.
function iconAccent(_itemId) {
  return 'var(--color-primary)';
}

// ── accent theme ── apply the stored accent choice before paint so there is no flash.
try {
  const accent = localStorage.getItem('omniroute_accent');
  if (accent === 'copper' || accent === 'red') {
    document.documentElement.dataset.accent = accent === 'red' ? '' : 'copper';
  }
} catch (e) { /* storage blocked: keep the default red */ }

function setAccent(accent) {
  const root = document.documentElement;
  if (accent === 'copper') root.dataset.accent = 'copper';
  else delete root.dataset.accent;
  try { localStorage.setItem('omniroute_accent', accent); } catch (e) {}
}

// ── state ──
let modelsCache = [];

// ── sidebar tree: 1:1 port of src/shared/constants/sidebarVisibility/sections.ts ──
const NAV = [
  { hideTitle: true, items: [
    { id: 'home', p: 'home', k: 'home', icon: 'home', label: 'Home', sub: 'Gateway status' },
  ]},
  { title: 'OmniProxy', k: 'omniProxySection', items: [
    { id: 'endpoints', p: 'endpoints', k: 'endpoints', icon: 'api', label: 'Endpoints', sub: 'Served AI surface' },
    { id: 'api-manager', p: 'apikeys', k: 'apiManager', icon: 'vpn_key', label: 'API Manager', sub: 'Client API keys' },
    { id: 'providers', p: 'providers', k: 'providers', icon: 'dns', label: 'Providers', sub: 'Connections & catalog' },
    { id: 'proxies', p: 'proxies', k: 'proxies', icon: 'lan', label: 'Proxies', sub: 'Egress pool' },
    { id: 'embedded-services', p: 'embeddedservices', k: 'embeddedServices', icon: 'deployed_code', label: 'Embedded services', sub: 'Local executors' },
    { id: 'combos', p: 'combos', k: 'combos', icon: 'layers', label: 'Combos', sub: 'Routing chains' },
    { id: 'combos-live', p: 'combostudio', k: 'combosLive', icon: 'account_tree', label: 'Combo Studio', sub: 'Live routing cascade' },
    { id: 'quota', p: 'quota', k: 'providerQuota', icon: 'tune', label: 'Provider Quota', sub: 'Rate-limit state' },
    { id: 'limits', p: 'limits', k: 'limits', icon: 'speed', label: 'Limits', sub: 'Budgets & enforcement' },
    { id: 'costs-quota-share', p: 'quotashare', k: 'costsQuotaShare', icon: 'pie_chart', label: 'Quota share', sub: 'Budget across keys' },
    { title: 'Compression Context', k: 'compressionContextGroup', grp: true },
    { id: 'context-settings', p: 'compression', k: 'contextSettings', icon: 'settings', label: 'Compression Settings', sub: 'Global defaults' },
    { id: 'context-combos', p: 'compression', k: 'contextCombos', icon: 'hub', label: 'Engine stacks', sub: 'Compression chains' },
    { id: 'context-caveman', p: 'compression', k: 'contextCaveman', icon: 'compress', label: 'Caveman', sub: 'Rule engine' },
    { id: 'context-rtk', p: 'compression', k: 'contextRtk', icon: 'filter_alt', label: 'RTK', sub: 'Output filters' },
    { id: 'context-headroom', p: 'compression', k: 'contextHeadroom', icon: 'table_rows', label: 'Headroom', sub: 'Tabular compaction' },
    { id: 'context-session-dedup', p: 'compression', k: 'contextSessionDedup', icon: 'content_copy', label: 'Session Dedup', sub: 'Cross-turn dedup' },
    { id: 'context-ccr', p: 'compression', k: 'contextCcr', icon: 'archive', label: 'CCR', sub: 'Retrieve markers' },
    { id: 'context-llmlingua', p: 'compression', k: 'contextLlmlingua', icon: 'psychology', label: 'LLMLingua', sub: 'Semantic pruning' },
    { id: 'context-lite', p: 'compression', k: 'contextLite', icon: 'compress', label: 'Lite', sub: 'Fast whitespace cleanup' },
    { id: 'context-aggressive', p: 'compression', k: 'contextAggressive', icon: 'speed', label: 'Aggressive', sub: 'Summary + aging' },
    { id: 'context-ultra', p: 'compression', k: 'contextUltra', icon: 'bolt', label: 'Ultra', sub: 'Heuristic pruning' },
    { id: 'context-omniglyph', p: 'compression', k: 'contextOmniglyph', icon: 'grain', label: 'OmniGlyph', sub: 'Context-as-image' },
    { id: 'compression-studio', p: 'compression', k: 'compressionStudio', icon: 'monitoring', label: 'Compression Studio', sub: 'Live engine cascade' },
    { id: 'compression-exclusions', p: 'compression', k: 'compressionExclusions', icon: 'block', label: 'Exclusions', sub: 'Per-model/endpoint bypass' },
    { title: 'Tools', k: 'toolsGroup', grp: true },
    { id: 'cli-code', p: 'clicode', k: 'cliCode', icon: 'terminal', label: 'CLI Code', sub: 'Connect coding CLIs' },
    { id: 'traffic-inspector', p: 'logs', k: 'trafficInspector', icon: 'network_check', label: 'Traffic inspector', sub: 'Request details' },
    { title: 'Integrations', k: 'integrationsGroup', grp: true },
    { id: 'log-export', p: 'logexport', k: 'logExport', icon: 'cloud_upload', label: 'Log export', sub: 'Ship call logs out' },
  ]},
  { title: 'Analytics', k: 'analyticsSection', items: [
    { id: 'analytics', p: 'usage', k: 'usage', icon: 'analytics', label: 'Usage', sub: 'Analytics · providers · combos · cache' },
  ]},
  { title: 'Costs', k: 'costsSection', pending: true, items: [
    { id: 'costs-free-tiers', p: 'freetiers', k: 'costsFreeTiers', icon: 'request_quote', label: 'Free tiers', sub: 'Free-tier catalog', pending: true },
    { id: 'radar', p: 'routingtrace', k: 'radar', icon: 'radar', label: 'Radar', sub: 'Routing decisions', pending: true },
  ]},
  { title: 'Monitoring', k: 'monitoringSection', items: [
    { id: 'activity', p: 'logs', k: 'activity', icon: 'timeline', label: 'Activity', sub: 'Recent traffic' },
    { title: 'Logs', k: 'logsGroup', grp: true },
    { id: 'logs', p: 'logs', k: 'logs', icon: 'description', label: 'Logs', sub: 'Request ring' },
    { title: 'Audit', k: 'auditGroup', grp: true, pending: true },
    { id: 'audit', p: 'audit', k: 'auditLog', icon: 'policy', label: 'Audit log', sub: 'Management actions', pending: true },
    { title: 'System', k: 'systemGroup', grp: true },
    { id: 'health', p: 'health', k: 'health', icon: 'health_and_safety', label: 'Health', sub: 'Probes' },
    { id: 'runtime', p: 'runtime', k: 'runtime', icon: 'bolt', label: 'Runtime', sub: 'Process & RSS' },
    { id: 'resilience-connections', p: 'resilience', k: 'resilienceConnections', icon: 'shield', label: 'Resilience', sub: 'Cooldowns' },
  ]},
  { title: 'Dev Tools', k: 'devtoolsSection', items: [
    { id: 'translator', p: 'translator', k: 'translator', icon: 'translate', label: 'Translator', sub: 'Format conversion' },
    { id: 'playground', p: 'playground', k: 'playground', icon: 'science', label: 'Playground', sub: 'Send a chat request' },
  ]},
  { title: 'Other Features', k: 'otherFeaturesSection', items: [
    { title: 'Batch', k: 'batchGroup', grp: true },
    { id: 'batch', p: 'batch', k: 'batch', icon: 'view_list', label: 'Batch', sub: 'Batch API status' },
    { id: 'batch-files', p: 'batchfiles', k: 'batchFiles', icon: 'folder', label: 'Batch files', sub: 'Files API passthrough' },
  ]},
  { title: 'Configuration', k: 'configurationSection', items: [
    { id: 'settings-general', p: 'settings', k: 'settingsGeneral', icon: 'tune', label: 'Settings · General', sub: 'Limits & auth', subKey: 'sidebar.settingsGeneralSubtitle' },
    { id: 'settings-storage', p: 'backup', k: 'settingsBackup', icon: 'backup', label: 'Settings · Backup & Restore', sub: 'Snapshots, export & restore' },
    { id: 'settings-appearance', p: 'appearance', k: 'settingsAppearance', icon: 'palette', label: 'Settings · Appearance', sub: 'Theme & language' },
    { id: 'settings-resilience', p: 'resilience', k: 'settingsResilience', icon: 'health_and_safety', label: 'Settings · Resilience', sub: 'Cooldown profiles' },
    { id: 'settings-security', p: 'security', k: 'settingsSecurity', icon: 'shield', label: 'Settings · Security', sub: 'Password & auth' },
    { id: 'settings-sidebar', p: 'sidebarsettings', k: 'settingsSidebar', icon: 'view_sidebar', label: 'Settings · Sidebar', sub: 'Visible sections' },
  ]},
  { title: 'Help', k: 'helpSection', items: [
    { id: 'docs', label: 'Docs', k: 'docs', icon: 'menu_book', sub: 'Upstream docs', href: 'https://github.com/diegosouzapw/OmniRoute' },
    { id: 'issues', label: 'Issues', k: 'issues', icon: 'bug_report', sub: 'Report a bug', href: 'https://github.com/diegosouzapw/OmniRoute/issues' },
    { id: 'changelog', p: 'changelog', k: 'changelog', icon: 'campaign', label: 'Changelog', sub: 'Release notes' },
  ]},
];

// Entries flagged `pending` are built-but-not-implemented features: the route
// and handler exist, but the feature behind them does not yet. They stay out of
// the sidebar, search and quick-jump until the feature ships — drop the flag to
// reveal one. Keeping them here (rather than deleting) is deliberate: the NAV
// entry is the reminder that the work is outstanding.
const navVisible = (it) => !it.pending;
const visibleItems = (sec) => (sec.pending ? [] : sec.items.filter(navVisible));

const EXPANDED_KEY = 'sidebar-expanded-sections';
let expandedSections = null;
function loadExpanded() {
  if (expandedSections) return expandedSections;
  try { expandedSections = new Set(JSON.parse(localStorage.getItem(EXPANDED_KEY) || '[]')); } catch { expandedSections = new Set(); }
  // the original defaults every section to expanded
  if (!localStorage.getItem(EXPANDED_KEY)) NAV.forEach((sec, i) => { if (sec.title) expandedSections.add(i); });
  return expandedSections;
}
function saveExpanded() {
  try { localStorage.setItem(EXPANDED_KEY, JSON.stringify([...expandedSections])); } catch {}
}

function buildSidebar(filter) {
  const nav = $('sidebar-nav');
  const q = (filter ?? '').toLowerCase().trim();
  nav.innerHTML = '';
  const expanded = loadExpanded();
  let hiddenIds = [];
  try { hiddenIds = JSON.parse(localStorage.getItem('omniroute_hidden_nav') || '[]'); } catch {}
  NAV.forEach((sec, si) => {
    const items = visibleItems(sec)
      .filter((it) => it.id === 'home' || !hiddenIds.includes(it.id))
      .filter((it) => !q || (it.label + ' ' + (it.sub || '') + ' ' + (label(it.k, ''))).toLowerCase().includes(q));
    if (!items.length) return;
    const isExp = q ? true : (sec.hideTitle ? true : expanded.has(si));
    if (sec.title) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'grp-toggle';
      btn.setAttribute('aria-expanded', isExp ? 'true' : 'false');
      btn.setAttribute('aria-controls', 'grp-items-' + si);
      btn.innerHTML = `<span class="dotmark"></span><span>${esc(label(sec.k, sec.title))}</span><span class="material-symbols-outlined">${isExp ? 'keyboard_arrow_up' : 'keyboard_arrow_down'}</span>`;
      btn.addEventListener('click', () => {
        if (isExp) expanded.delete(si); else expanded.add(si);
        saveExpanded();
        buildSidebar($('nav-search').value);
      });
      nav.appendChild(btn);
    }
    const wrap = document.createElement('div');
    wrap.id = 'grp-items-' + si;
    wrap.className = 'grp-items' + (isExp ? '' : ' collapsed');
    for (const it of items) {
      if (it.grp) {
        // in-section group caption (styled by the existing #sidebar-nav .grp rule)
        const gh = document.createElement('div');
        gh.className = 'grp';
        gh.textContent = label(it.k, it.title) || it.title || '';
        wrap.appendChild(gh);
        continue;
      }
      const a = document.createElement('a');
      if (it.href) { a.target = '_blank'; a.rel = 'noopener noreferrer'; a.href = it.href; }
      else { a.href = itemPath(it.id); a.dataset.page = it.p; a.dataset.itemId = it.id; }
      const l = label(it.k, it.label);
      const sub = subLabel(it.k, it.sub) || it.sub;
      const icon = it.icon ? `<span class="material-symbols-outlined" style="color:${iconAccent(it.id)}">${esc(it.icon)}</span>` : '';
      a.innerHTML = icon + `<span class="txt"><div>${esc(l)}</div>` + (it.href ? '' : `<span>${esc(sub)}</span>`) + '</span>';
      if (!it.href) {
        if (CURRENT_ITEM ? it.id === CURRENT_ITEM : it.p === CURRENT_PAGE) {
          a.classList.add('active');
          a.setAttribute('aria-current', 'page');
        }
        a.addEventListener('click', (e) => {
          e.preventDefault();
          nav.querySelectorAll('a').forEach((x) => { x.classList.remove('active'); x.removeAttribute('aria-current'); });
          a.classList.add('active');
          a.setAttribute('aria-current', 'page');
          CURRENT_ITEM = it.id;
          setPage(it.p, { itemId: it.id, push: true });
        });
      }
      wrap.appendChild(a);
    }
    nav.appendChild(wrap);
  });
}


// Upstream path for every sidebar entry, matching Next.js's file tree so a URL
// copied from the original OmniRoute works here. Keyed by nav item id.
const ITEM_PATH = {
  home: '/home',
  endpoints: '/dashboard/endpoint',
  'api-manager': '/dashboard/api-manager',
  providers: '/dashboard/providers',
  proxies: '/dashboard/proxies',
  'embedded-services': '/dashboard/providers/services',
  combos: '/dashboard/combos',
  'combos-live': '/dashboard/combos/live',
  quota: '/dashboard/quota',
  limits: '/dashboard/limits',
  'costs-quota-share': '/dashboard/costs/quota-share',
  'context-settings': '/dashboard/context/settings',
  'context-combos': '/dashboard/context/combos',
  'context-caveman': '/dashboard/context/caveman',
  'context-rtk': '/dashboard/context/rtk',
  'context-headroom': '/dashboard/context/headroom',
  'context-session-dedup': '/dashboard/context/session-dedup',
  'context-ccr': '/dashboard/context/ccr',
  'context-llmlingua': '/dashboard/context/llmlingua',
  'context-lite': '/dashboard/context/lite',
  'context-aggressive': '/dashboard/context/aggressive',
  'context-ultra': '/dashboard/context/ultra',
  'context-omniglyph': '/dashboard/context/omniglyph',
  'compression-studio': '/dashboard/compression/studio',
  'compression-exclusions': '/dashboard/compression/exclusions',
  'cli-code': '/dashboard/cli-code',
  'traffic-inspector': '/dashboard/logs/traffic-inspector',
  'log-export': '/dashboard/log-export',
  analytics: '/dashboard/analytics',
  'analytics-combo-health': '/dashboard/analytics/combo-health',
  'analytics-utilization': '/dashboard/analytics/utilization',
  cache: '/dashboard/cache',
  'analytics-compression': '/dashboard/analytics/compression',
  'provider-stats': '/dashboard/provider-stats',
  'costs-free-tiers': '/dashboard/free-tiers',
  radar: '/dashboard/radar',
  activity: '/dashboard/logs/activity',
  logs: '/dashboard/logs',
  audit: '/dashboard/audit',
  health: '/dashboard/health',
  runtime: '/dashboard/runtime',
  'resilience-connections': '/dashboard/resilience/connections',
  translator: '/dashboard/translator',
  playground: '/dashboard/playground',
  batch: '/dashboard/batch',
  'batch-files': '/dashboard/batch/files',
  'settings-general': '/dashboard/settings/general',
  'settings-storage': '/dashboard/backup',
  backup: '/dashboard/backup',
  'settings-appearance': '/dashboard/settings/appearance',
  'settings-resilience': '/dashboard/settings/resilience',
  'settings-security': '/dashboard/settings/security',
  'settings-sidebar': '/dashboard/settings/sidebar',
  changelog: '/dashboard/changelog',
};
// Path for a nav item, falling back to `/dashboard/<id>`.
function itemPath(id) {
  return ITEM_PATH[id] || ('/dashboard/' + id);
}
// Analytics consolidation: the five thin analytics pages are sections of
// Usage now (in-page tabs), not sidebar entries. Old page ids and deep
// links alias to the matching section so bookmarks keep working. Hidden-nav
// ids for the removed entries stay harmless: sidebar settings preserves
// unknown ids, and buildSidebar simply never matches them.
const ANALYTICS_SECTION_BY_PAGE = {
  combohealth: 'combos', providerstats: 'providers',
  compressionstats: 'compression-cache', cachehealth: 'compression-cache',
  utilization: 'utilization',
};
const ANALYTICS_SECTION_BY_PATH = {
  '/dashboard/analytics/combo-health': 'combos',
  '/dashboard/provider-stats': 'providers',
  '/dashboard/analytics/compression': 'compression-cache',
  '/dashboard/cache': 'compression-cache',
  '/dashboard/analytics/utilization': 'utilization',
};
const ANALYTICS_SECTION_PATH = {
  overview: '/dashboard/analytics', providers: '/dashboard/provider-stats',
  combos: '/dashboard/analytics/combo-health',
  'compression-cache': '/dashboard/analytics/compression',
  utilization: '/dashboard/analytics/utilization',
};

// Reverse lookup: which nav item owns this path?
function itemFromPath(pathname) {
  const clean = pathname.replace(/\/+$/, '') || '/home';
  // Upstream splits cooldowns into its own page; this fork folds it into the
  // single Resilience page, so that upstream URL resolves to the Resilience
  // entry instead of falling through to Home.
  if (clean === '/dashboard/resilience/cooldowns') {
    for (const sec of NAV) for (const it of sec.items) if (it.id === 'resilience-connections') return it;
  }
  for (const sec of NAV) {
    for (const it of sec.items) {
      if (it.href) continue;
      if (ITEM_PATH[it.id] === clean) return it;
    }
  }
  // Fall back to segment matching so extra trailing segments still resolve.
  for (const sec of NAV) {
    for (const it of sec.items) {
      if (it.href) continue;
      const p = ITEM_PATH[it.id];
      if (p && clean.startsWith(p + '/')) return it;
    }
  }
  return null;
}

// ── page registry ──
// The Backup & Restore page shipped as PAGES.storage; /dashboard/backup is the
// route this fork's nav exposes for it, so alias rather than duplicate ~290 lines.
const PAGES = {};
let CURRENT_PAGE = 'home';
// The specific sidebar entry the user landed on, when one is known. Needed
// because several entries share one page (three '#logs' items); highlighting by
// page id alone lights up all of them.
let CURRENT_ITEM = null;
let HOME_TIMER = null;
function stopHomePolling() {
  if (HOME_TIMER) { clearInterval(HOME_TIMER); HOME_TIMER = null; }
}
function navItemFor(pageId, preferId) {
  // Several sidebar entries can share one page (three 'logs' items: traffic
  // inspector, activity, logs). Prefer the entry whose own id matches the hash
  // that was navigated to, so the title/sub match what the user clicked.
  let firstMatch = null;
  for (const sec of NAV) {
    for (const it of sec.items) {
      if (it.p !== pageId) continue;
      if (preferId && it.id === preferId) return it;
      if (!firstMatch) firstMatch = it;
    }
  }
  return firstMatch;
}
// ── page URL sync ────────────────────────────────────────────────────────
// Pages are client-side views of one document, so the URL must carry the
// current page or a refresh/deep-link always boots to 'home'. Log pages and
// the like are reached by opening the sidebar link, so the hash is the
// natural target: /dashboard#logs, /dashboard#traffic-inspector.
// Real paths instead of fragments: `/dashboard/<section>[/<item>]` mirrors
// upstream's Next.js file tree (`dashboard/logs/activity/page.tsx`). The path
// segment IS the sidebar entry, so three 'logs' pages stay distinguishable.
//
// NOTE: `setPage` takes the page id, not the item id. The URL is derived from
// the item the user clicked, then the path is parsed back on refresh/deep link.
function pageFromPath() {
  if (location.pathname === '/home' || location.pathname === '/dashboard' || location.pathname === '/dashboard/') return 'home';
  const section = ANALYTICS_SECTION_BY_PATH[location.pathname.replace(/\/+$/, '')];
  if (section) { window.__analyticsSection = section; return 'usage'; }
  const it = itemFromPath(location.pathname);
  if (it) return it.p;
  // Unknown route: the server already 404s unknown sections, so land on Home
  // rather than rendering a blank page.
  return 'home';
}

// Sync the URL to the entry the user is on, replacing it in place (no history
// bloat from re-renders) and pushing a real entry on actual navigation.
function syncPath(id, itemId, { push = false } = {}) {
  let target = itemId;
  if (!target) {
    const it = navItemFor(id, null);
    target = it ? it.id : id;
  }
  const want = (id === 'usage' && window.__analyticsSection && ANALYTICS_SECTION_PATH[window.__analyticsSection])
    || itemPath(target);
  const current = itemFromPath(location.pathname);
  if (location.pathname !== want && !(current && current.id === target)) {
    if (push) history.pushState(null, '', want);
    else history.replaceState(history.state, '', want);
  }
  return want;
}

function setPage(id, { sync = true, itemId = null, push = false } = {}) {
  if (ANALYTICS_SECTION_BY_PAGE[id]) {
    window.__analyticsSection = ANALYTICS_SECTION_BY_PAGE[id];
    id = 'usage'; itemId = 'analytics';
  }
  const p = PAGES[id];
  if (!p) return;
  if (itemId) CURRENT_ITEM = itemId;
  else if (!itemId && CURRENT_ITEM) {
    // Clicking a different page should drop the old item highlight; a page
    // reached by path without a known item keeps whatever was current.
    const stillThere = NAV.some((s) => s.items.some((i) => i.id === CURRENT_ITEM && i.p === id));
    if (!stillThere) CURRENT_ITEM = null;
  }
  stopHomePolling();
  CURRENT_PAGE = id;
  document.body.classList.remove('page-wide');
  // Resolve the entry from the item we navigated to, else the URL's path
  // segment, else any entry for the page.
  // Exact path lookup first: entries like context-caveman (/dashboard/context/
  // caveman) never match by last segment alone and fell back to the page's
  // first entry, rewriting deep links to it.
  const preferId = itemId || (itemFromPath(location.pathname) || {}).id || (location.pathname.split('/').filter(Boolean).pop() || '');
  const it = navItemFor(id, preferId);
  // The resolved entry is the authority on which sidebar row is current —
  // history restores and deep links never pass an itemId.
  if (it && !it.href) CURRENT_ITEM = it.id;
  $('page-title').textContent = it ? label(it.k, it.label) : p.title;
  $('page-sub').textContent = it ? (subLabel(it.k, it.sub, it.subKey) || it.sub || '') : '';
  $('page-icon').textContent = (it && it.icon) || 'widgets';
  const iconEl = $('page-icon');
  iconEl.style.color = it ? iconAccent(it.id) : 'var(--color-primary)';
  const sectionOf = (() => {
    for (const sec of NAV) for (const it of sec.items) if (it.p === id) return sec;
    return null;
  })();
  const crumb = `<div class="breadcrumb"><a href="/home">${esc(T('sidebar.home') || 'Home')}</a>
    <span class="material-symbols-outlined" style="font-size:14px">chevron_right</span>
    <span>${esc((sectionOf && sectionOf.title) ? label(sectionOf.k, sectionOf.title) : '')}</span>
    <span class="material-symbols-outlined" style="font-size:14px">chevron_right</span>
    <b>${esc(it ? label(it.k, it.label) : p.title)}</b></div>`;
  $('page').innerHTML = crumb + p.body();
  $('page').querySelectorAll('[data-goto]').forEach((el) => {
    el.addEventListener('click', () => setPage(el.dataset.goto));
  });
  if (p.after) p.after();
  // Write the URL from the entry we actually resolved (`it`), not the raw
  // argument — on a deep link like /dashboard/logs/activity the caller passes
  // only the page id, and using that would drop the item segment.
  if (sync) syncPath(id, (it && it.id) || itemId, { push });
  // The active row lives in the sidebar DOM; rebuild it whenever the
  // current item may have changed (Back/Forward, deep links).
  const nav = document.getElementById('sidebar-nav');
  if (nav) nav.querySelectorAll('a[data-item-id]').forEach((a) => {
    a.classList.toggle('active', a.dataset.itemId === CURRENT_ITEM);
  });
  window.scrollTo(0, 0);
}
function statusBadge(s) { return `<span class="${s < 400 ? 's-ok' : 's-err'}">${s}</span>`; }
function fmtUptime(s) { return s < 60 ? s + 's' : s < 3600 ? Math.floor(s / 60) + 'm' : Math.floor(s / 3600) + 'h'; }
function fmtKb(kb) { return kb >= 1048576 ? (kb / 1048576).toFixed(1) + ' GB' : Math.round(kb / 1024) + ' MB'; }
function toast(msg, ok = true) {
  const t = $('toast');
  t.textContent = typeof msg === 'string' ? msg : (msg.detail || (msg.ok ? 'saved ✓' : 'error'));
  t.style.background = ok ? 'var(--ok)' : 'var(--bad)';
  t.style.opacity = 1; setTimeout(() => (t.style.opacity = 0), 2400);
}

// ── pages ──
PAGES.home = {
  title: 'Home',
  body: () => {
    const tw = (k, fb) => T('sidebar.' + k) || fb;
    const hw = (k, fb) => T('home.' + k) || fb;
    const cw = (k, fb) => T('common.' + k) || fb;
    const step = (n, icon, color, target, title, desc) => `
      <button type="button" class="qs-step" data-goto="${esc(target)}">
        <span class="material-symbols-outlined" style="color:${color}">${icon}</span>
        <div><b>${esc(title)}</b><span>${desc}</span></div>
      </button>`;
    const base = location.origin + '/v1/';
    return `
      <div class="qs-card">
        <div class="qs-head">
          <div>
            <h3>${esc(hw('quickStart', 'Quick start'))}</h3>
            <p>${esc(hw('quickStartDesc', 'Four steps to connect providers, route models and watch the gateway.'))}</p>
          </div>
          <a class="docs-btn save" href="https://github.com/diegosouzapw/OmniRoute" target="_blank" style="text-decoration:none">
            <span class="material-symbols-outlined" style="font-size:16px;vertical-align:-3px">menu_book</span> ${esc(hw('fullDocs', 'Full docs'))}
          </a>
        </div>
        <div class="qs-grid">
          ${step(1, 'vpn_key', 'var(--color-accent-light)', 'apikeys', hw('step1Title', '1. Create an API key'), hw('step1Desc', 'Go to <endpoint>API Manager</endpoint> and issue one key per environment.'))}
          ${step(2, 'dns', '#38d39f', 'providers', hw('step2Title', '2. Connect a provider'), hw('step2Desc', 'Add an account under Providers. OAuth, API key and free tiers are supported.'))}
          ${step(3, 'terminal', '#f59e0b', 'endpoints', hw('step3Title', '3. Configure your client'), hw('step3Desc', 'Point your IDE or API client at <code>' + base + '</code>.'))}
          ${step(4, 'monitoring', 'var(--color-primary)', 'logs', hw('step4Title', '4. Monitor &amp; optimise'), hw('step4Desc', 'Track tokens, cost and errors in the request log and analytics.'))}
        </div>
      </div>
      <div class="panels panels-stack">
        <div class="panel home-topology-panel">
          <h3>${esc(hw('providerTopology', 'Provider topology'))}</h3>
          <div class="panel-sub"><span id="topo-count">…</span></div>
          <div class="legend" style="margin-bottom:12px">
            <span class="l-on"><i></i>${esc(cw('active', 'Active'))}</span>
            <span class="l-recent"><i></i>${esc(hw('topologyLegendRecent', 'Recent'))}</span>
            <span class="l-err"><i></i>${esc(cw('errors', 'Errors'))}</span>
          </div>
          <div class="node-list" id="home-providers"><span class="muted small">${esc(T('common.loading') || 'loading…')}</span></div>
        </div>
        <div class="panel home-recent-panel">
          <h3>${esc(hw('recentRequests', 'Recent Requests'))}</h3>
          <div class="home-log-scroll">
            <table>
              <thead><tr><th>${esc(hw('recentRequestsWhen', 'Time'))}</th><th>${esc(hw('recentRequestsModel', 'Model'))}</th><th>${esc(hw('recentRequestsAccount', 'Account'))}</th><th>${esc(hw('recentRequestsRequester', 'Requester'))}</th><th>${esc(hw('recentRequestsReasoning', 'Reasoning'))}</th><th>${esc(hw('recentRequestsEndpoint', 'Endpoint'))}</th><th>${esc(hw('recentRequestsIp', 'IP'))}</th><th>${esc(hw('recentRequestsTokens', 'In / Out'))}</th></tr></thead>
              <tbody id="home-logs"></tbody>
            </table>
          </div>
        </div>
      </div>`;
  },
  after: async () => {
    const cw = (k, fb) => T('common.' + k) || fb;
    const refresh = async () => {
      const [providers, logs] = await Promise.all([
        api('/v1/providers').catch(() => null),
        readLogs({ limit: 60 }).catch(() => null),
      ]);
      if (CURRENT_PAGE !== 'home') return;
      drawHomeProviders(providers, cw);
      drawHomeLogs(logs, cw);
    };
    await refresh();
    if (CURRENT_PAGE === 'home') HOME_TIMER = setInterval(refresh, 3000);
  },
};

function drawHomeProviders(providers, cw) {
  if (providers) {
    const connected = arr(obj(providers).providers).filter((p) => obj(p).connected === true);
    const on = connected.filter((p) => p.cooldownMs === 0 && (p.hasKey || p.isLocal));
    const err = connected.filter((p) => p.cooldownMs > 0 || (!p.hasKey && !p.isLocal));
    const topoCount = $('topo-count');
    if (!topoCount) return;
    topoCount.textContent = `${on.length} ${cw('active', 'active')} · ${err.length} ${cw('errors', 'errors')}`;
    const list = $('home-providers');
    if (!list) return;
    list.innerHTML = connected.length
      ? `<div class="topology-core"><span class="material-symbols-outlined">route</span><b>OmniRoute</b><span>${on.length} active</span></div><div class="topology-links">${connected.map((p) => {
          const ok = p.cooldownMs === 0 && (p.hasKey || p.isLocal);
          return `<div class="topology-node ${ok ? 'is-ok' : 'is-error'}" data-home-provider="${esc(p.id)}" role="button" tabindex="0" title="Open provider details"><span class="material-symbols-outlined">${ok ? 'check_circle' : 'error'}</span><b>${esc(p.id)}</b><small>${esc(p.format)} · ${p.inFlight} in-flight</small></div>`;
        }).join('')}</div>`
      : `<div class="na-note">${esc(cw('providerTopologyEmpty', 'No providers connected yet'))}</div>`;
    list.querySelectorAll('[data-home-provider]').forEach((node) => {
      const open = () => {
        window.__dashboardProviderDetail = node.dataset.homeProvider;
        setPage('providers');
      };
      node.addEventListener('click', open);
      node.addEventListener('keydown', (event) => { if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); open(); } });
    });
  }
}

function drawHomeLogs(logs, cw) {
  const hw = (k, fb) => T('home.' + k) || fb;
  const homeLogs = $('home-logs');
  if (!homeLogs) return;
  if (!logs) {
    // A failed management fetch used to leave the tbody empty with no
    // explanation; surface it instead of looking like "no traffic".
    homeLogs.innerHTML = `<tr><td colspan="8" class="muted small">${esc(T('requestLogger.failedToLoadLogs') || 'failed to load logs')}</td></tr>`;
    return;
  }
  // The cell shows time-of-day only; hover reveals the full date.
  const timeCell = (ts) => `<td class="home-log-time" title="${esc(requestTime(ts, true))}">${esc(requestTime(ts))}</td>`;
  const rows = arr(obj(logs).logs).filter((l) => obj(l).model !== 'connection-test').slice(0, 20);
  homeLogs.innerHTML = rows.length
    ? rows.map((l) => `<tr>
        ${timeCell(l.ts_ms)}
        <td class="home-log-model" title="${esc(l.model)}">${esc(l.model)}</td>
        <td class="home-log-account" title="${esc(l.account || '')}">${esc(l.account || '—')}</td>
        <td class="home-log-requester" title="${esc(l.requester || '')}">${esc(l.requester || '—')}</td>
        <td class="home-log-reasoning">${esc(l.reasoning_effort || '—')}</td>
        <td class="home-log-endpoint"><code>${esc(l.endpoint || '—')}</code></td>
        <td class="home-log-ip">${esc(l.client_ip || '—')}</td>
        <td>${l.prompt_tokens ?? 0} | ${l.completion_tokens ?? 0}</td>
      </tr>`).join('')
    : `<tr><td colspan="8" class="muted small">${esc(hw('recentRequestsEmpty', cw('noData', 'no data')))}</td></tr>`;
}

function requestTime(ts, withDate = false) {
  try {
    const isChinese = String(document.documentElement.lang || navigator.language || '').toLowerCase().startsWith('zh');
    const parts = Object.fromEntries(new Intl.DateTimeFormat('en-CA', {
      timeZone: isChinese ? 'Asia/Shanghai' : 'UTC', year: 'numeric', month: '2-digit', day: '2-digit',
      hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false,
    }).formatToParts(new Date(ts)).map((part) => [part.type, part.value]));
    const time = `${parts.hour}:${parts.minute}:${parts.second}`;
    return withDate ? `${parts.year}-${parts.month}-${parts.day} ${time}` : time;
  } catch {
    const iso = new Date(ts).toISOString();
    return withDate ? `${iso.slice(0, 10)} ${iso.slice(11, 19)}` : iso.slice(11, 19);
  }
}

// Migrated pages (endpoints, apikeys, providers, combos, quota, usage,
// logs, settings, combostudio) are registered by pages/*.js, which load
// after this file and overwrite PAGES.<id> before first render, so their
// legacy renderers were deleted. Legacy PAGES.home above stays: the
// binary does not embed pages/home.js yet, so production falls back to it.

// ── OmniProxy: quota limits (budgets & enforcement) ───────────────────────
// One page over /v1/quota/{limits,usage,reset}. The document is replace-all:
// every Save PUTs the whole thing, assembled from the last GET plus the row
// that changed, so a half-typed edit in another row is never applied by
// accident. Two rules come straight from src/server/quota_admin.rs:
//   * a blank (or 0) budget means "no limit" — never store a 0;
//   * an account entry that exists IS an override (it replaces the provider
//     default wholesale), so an inheriting account must be left out of the PUT
//     or saving any other row would pin it to an empty, unlimited override.
const LIMIT_FIELDS = [
  ['rps', 'Requests / sec', 'second'], ['tps', 'Tokens / sec', 'second'],
  ['rpm', 'Requests / min', 'minute'], ['tpm', 'Tokens / min', 'minute'],
  ['rph', 'Requests / hour', 'hour'], ['tph', 'Tokens / hour', 'hour'],
  ['rpd', 'Requests / day', 'day'], ['tpd', 'Tokens / day', 'day'],
  ['rpw', 'Requests / week', 'week'], ['tpw', 'Tokens / week', 'week'],
  ['rpMonth', 'Requests / month', 'month'], ['tpMonth', 'Tokens / month', 'month'],
];
// 0 = Sunday .. 6 = Saturday, the engine's anchorWeekday.
const WEEKDAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
// Backend success_rate is percent (0-100); some payloads carry a 0-1 fraction.
const pctLabel = (v) => { const n = Number(v) || 0; return (n > 0 && n <= 1 ? n * 100 : n).toFixed(1).replace(/\.0$/, '') + '%'; };
const compactNum = (v) => { const n = Number(v) || 0;
  return Math.abs(n) >= 1000 ? n.toLocaleString('en-US', { notation: 'compact', maximumFractionDigits: 1 }) : String(n); };

PAGES.limits = {
  title: 'Limits',
  body: () => {
    // Design-system helpers (ui/boot.js); literal fallbacks keep a cached
    // shell without the newer boot.js rendering identically.
    const U = window.ui || {};
    const addBtn = U.btn ? U.btn('Add provider', { kind: 'primary', icon: 'add', id: 'lm-add-btn' })
      : '<button type="button" class="ui-btn primary" id="lm-add-btn"><span class="material-symbols-outlined" aria-hidden="true">add</span> Add provider</button>';
    const refreshBtn = U.btn ? U.btn('Refresh', { kind: 'ghost', icon: 'refresh', id: 'lm-refresh' })
      : '<button type="button" class="ui-btn ghost" id="lm-refresh"><span class="material-symbols-outlined" aria-hidden="true">refresh</span> Refresh</button>';
    return `
    <div class="lm-page">
    <div class="section-title">
      <h2 style="margin:0">Quota limits</h2>
      <span class="muted small" id="lm-summary" role="status" aria-live="polite">—</span>
    </div>
    <p class="muted small lm-intro">Provider defaults apply to every account that has no override of its own. A blank input means no limit on that window; <b>rolling</b> is a trailing window ending now, <b>fixed</b> snaps to a calendar bucket at the given UTC start. Monthly buckets anchor on a day of month (1–28).</p>
    <div class="lm-toolbar" role="toolbar" aria-label="Quota limits actions">
      <div class="search-wrap lm-add-wrap"><span class="material-symbols-outlined" aria-hidden="true">search</span>
        <input type="search" id="lm-add" list="lm-add-ids" aria-label="Provider id to add a row for" placeholder="Provider id to add a row for" autocomplete="off"></div>
      <datalist id="lm-add-ids"></datalist>
      ${addBtn}
      ${refreshBtn}
    </div>
    <p class="muted small lm-intro">Providers with accounts already have a row; adding one is for a provider you have not connected yet.</p>
    <details class="lm-defaults">
      <summary id="lm-providers-h" class="lm-h">Provider defaults <span class="muted small">— collapsed; expand to edit per-provider budgets</span></summary>
      <div id="lm-providers"></div>
    </details>
    <section aria-labelledby="lm-accounts-h">
      <h3 id="lm-accounts-h" class="lm-h">Accounts</h3>
      <p class="muted small lm-intro">Live counters and the verdict the tracker gives right now. A limit that is not configured has no counter, so it reports 0 rather than invented traffic.</p>
      <div id="lm-accounts"></div>
    </section>
    </div>`;
  },
  after: async () => {
    let DOC = { provider_defaults: {}, windows: {}, accounts: {}, queue_wait_ms: 5000 };
    let USAGE = [];
    // Providers the operator added a blank row for in this visit. A row that is
    // saved blank is dropped by the server (nothing to enforce), so keeping it
    // here is what lets "blank input = no limit" stay visible after a save.
    const ADDED = [];
    // Shared primitives (ui/boot.js). Fallbacks keep the page working if a
    // cached shell ever loads app.js without the newer boot.js.
    const prim = window.uiPrimitives || {};
    const say = (msg, ok) => (prim.toast ? prim.toast(msg, ok !== false) : toast(msg, ok !== false));
    const loadingHTML = (label) => (prim.stateLoading ? prim.stateLoading(label) : '<div class="na-note">loading…</div>');
    const emptyHTML = (icon, text) => (prim.stateEmpty ? prim.stateEmpty(icon, text) : '<div class="na-note">' + esc(text) + '</div>');
    const errorHTML = (text) => (prim.stateError ? prim.stateError(text, 'data-act="retry"') : '<div class="na-note">' + esc(text) + '</div>');
    const idPart = (v) => String(v == null ? '' : v).replace(/[^A-Za-z0-9_-]+/g, '-');

    const hhmm = (m) => {
      const n = Number.isFinite(Number(m)) ? ((Number(m) % 1440) + 1440) % 1440 : 540;
      return String(Math.floor(n / 60)).padStart(2, '0') + ':' + String(n % 60).padStart(2, '0');
    };
    const minuteOf = (v) => {
      const m = /^(\d{1,2}):(\d{2})/.exec(String(v || ''));
      if (!m) return 540;
      return Math.min(1439, Math.max(0, Number(m[1]) * 60 + Number(m[2])));
    };
    const hasBudget = (set) => !!set && Object.keys(set).some((k) => k !== 'windows' && set[k] != null);

    // Twelve cells for one limit set. The anchor control follows the window the
    // engine actually reads: minutes-of-day for s/m/h/d/w buckets, a day of
    // month for monthly ones (anchorMinute.clamp(1,28) in router/quota.rs), and
    // a weekday picker for the weekly pair only.
    const gridHTML = (set, windows, idPrefix) => LIMIT_FIELDS.map(([f, label, kind]) => {
      const win = windows && windows[f] ? windows[f] : null;
      // `typeof` guard: a rolling window is the string "rolling", and
      // `"rolling".fixed` is String.prototype.fixed — a truthy function that
      // would otherwise mark every cell as fixed.
      const fixed = win && typeof win === 'object' && win.fixed ? win.fixed : null;
      const mode = fixed ? 'fixed' : 'rolling';
      const value = set && set[f] != null ? String(set[f]) : '';
      const anchor = fixed && fixed.anchorMinute != null ? Number(fixed.anchorMinute) : 540;
      const numId = 'lm-' + idPart(idPrefix) + '-' + f;
      let anchorInput = '';
      if (kind === 'month') {
        anchorInput = `<label class="lm-anchor-label">Day of month (UTC)<input type="number" class="lm-anchor lm-day" min="1" max="28" value="${Math.min(28, Math.max(1, anchor))}"></label>`;
      } else {
        anchorInput = `<label class="lm-anchor-label">Bucket start (UTC)<input type="time" class="lm-anchor lm-time" value="${hhmm(anchor)}"></label>`;
        if (kind === 'week') {
          anchorInput += `<label class="lm-anchor-label">Weekday<select class="lm-anchor lm-wd">${WEEKDAYS.map((d, i) => `<option value="${i}"${fixed && Number(fixed.anchorWeekday) === i ? ' selected' : ''}>${d}</option>`).join('')}</select></label>`;
        }
      }
      return `
        <div class="lm-cell${fixed ? ' is-fixed' : ''}" data-f="${esc(f)}" data-kind="${esc(kind)}" data-label="${esc(label)}">
          <div class="lm-cell-head">
            <label class="lm-k" for="${esc(numId)}">${label}</label>
            <button type="button" class="lm-mode" data-mode="${esc(mode)}" aria-pressed="${fixed ? 'true' : 'false'}" aria-label="${esc(label)} window mode: ${esc(mode)}. Activate to switch to ${fixed ? 'rolling' : 'fixed'}." title="rolling = trailing window ending now; fixed = calendar bucket">${mode}</button>
          </div>
          <input type="number" id="${esc(numId)}" class="lm-num" min="0" step="1" inputmode="numeric" placeholder="No limit" aria-describedby="${esc(numId)}-help" value="${esc(value)}">
          <span class="sr-only" id="${esc(numId)}-help">Blank means no limit on this window.</span>
          <div class="lm-fixed${fixed ? '' : ' hidden'}">${anchorInput}</div>
        </div>`;
    }).join('');

    // Read a rendered grid back into the document's two parallel halves.
    const collect = (root) => {
      const set = {};
      const windows = {};
      const bad = [];
      root.querySelectorAll('.lm-cell').forEach((cell) => {
        const f = cell.dataset.f;
        const raw = (cell.querySelector('.lm-num').value || '').trim();
        if (!raw) return;
        const n = Number(raw);
        if (!Number.isFinite(n) || n < 0 || Math.floor(n) !== n) { bad.push(cell.dataset.label); return; }
        if (n === 0) return; // 0 is the document's own spelling for "no limit"
        set[f] = n;
        if (cell.querySelector('.lm-mode').dataset.mode !== 'fixed') return;
        const anchorEl = cell.querySelector('.lm-anchor');
        const fixed = {};
        fixed.anchorMinute = cell.dataset.kind === 'month'
          ? Math.min(28, Math.max(1, Number(anchorEl.value) || 1))
          : minuteOf(anchorEl.value);
        if (cell.dataset.kind === 'week') {
          const wd = cell.querySelector('.lm-wd');
          if (wd && wd.value !== '') fixed.anchorWeekday = Number(wd.value);
        }
        windows[f] = { fixed };
      });
      return { set, windows, bad };
    };

    const toggleMode = (btn) => {
      const on = btn.dataset.mode !== 'fixed';
      btn.dataset.mode = on ? 'fixed' : 'rolling';
      btn.textContent = btn.dataset.mode;
      btn.setAttribute('aria-pressed', on ? 'true' : 'false');
      const cellLabel = btn.closest('.lm-cell').dataset.label;
      btn.setAttribute('aria-label', cellLabel + ' window mode: ' + btn.dataset.mode + '. Activate to switch to ' + (on ? 'rolling' : 'fixed') + '.');
      const cell = btn.closest('.lm-cell');
      cell.classList.toggle('is-fixed', on);
      cell.querySelector('.lm-fixed').classList.toggle('hidden', !on);
    };

    const reloadUsage = async () => {
      const use = await api('/v1/quota/usage').catch(() => null);
      USAGE = arr(obj(use).accounts).map(obj);
    };

    // Replace-all save: rebuild the document from state, let the caller mutate
    // the row it owns, PUT, then adopt the server's own view of the result.
    const putDoc = async (mutate) => {
      const next = {
        provider_defaults: JSON.parse(JSON.stringify(obj(DOC.provider_defaults))),
        windows: JSON.parse(JSON.stringify(obj(DOC.windows))),
        accounts: {},
        queue_wait_ms: DOC.queue_wait_ms || 5000,
      };
      Object.entries(obj(DOC.accounts)).forEach(([conn, raw]) => { const a = obj(raw);
        // Omitted means "inherits"; an empty override means "unlimited here".
        if (a.inherits) return;
        next.accounts[conn] = { provider: a.provider || '', limits: a.limits || {}, windows: a.windows || null };
      });
      mutate(next);
      let saved;
      try {
        saved = await api('/v1/quota/limits', { method: 'PUT', headers: { 'content-type': 'application/json' }, body: JSON.stringify(next) });
      } catch (err) {
        say(String((err && err.message) || err), false);
        return false;
      }
      DOC = obj(saved); DOC.provider_defaults = obj(DOC.provider_defaults); DOC.windows = obj(DOC.windows); DOC.accounts = obj(DOC.accounts);
      await reloadUsage();
      drawProviders();
      drawAccounts();
      return true;
    };

    const usageOf = (conn) => USAGE.find((u) => u.connection_id === conn) || null;
    const providerIds = () => {
      const out = [];
      const push = (p) => { if (p && !out.includes(p)) out.push(p); };
      Object.keys(obj(DOC.provider_defaults)).forEach(push);
      Object.values(obj(DOC.accounts)).forEach((a) => push(obj(a).provider));
      USAGE.forEach((u) => push(u.provider));
      ADDED.forEach(push);
      return out.sort();
    };

    const verdictChip = (u) => {
      if (!u) return '<span class="muted small">—</span>';
      const v = String(u.verdict || 'allowed');
      const cls = v === 'allowed' ? 'healthy' : v === 'busy' ? 'warning' : 'critical';
      const text = v.startsWith('exhausted:') ? 'exhausted: ' + v.slice('exhausted:'.length) : v;
      const wait = Number(u.retry_after_ms || 0);
      const title = wait > 0 ? ` title="retry after ${(wait / 1000).toFixed(wait % 1000 ? 1 : 0)}s"` : '';
      return `<span class="status-pill ${cls}"${title}><i aria-hidden="true"></i>${esc(text)}</span>`;
    };

    const drawProviders = () => {
      const box = $('lm-providers');
      const ids = providerIds();
      const configured = Object.keys(obj(DOC.provider_defaults)).length;
      const overrides = Object.values(obj(DOC.accounts)).filter((a) => !obj(a).inherits).length;
      $('lm-summary').textContent = `${configured} provider ${configured === 1 ? 'default' : 'defaults'} · ${overrides} account ${overrides === 1 ? 'override' : 'overrides'} · queue wait ${DOC.queue_wait_ms == null ? 5000 : DOC.queue_wait_ms} ms`;
      const note = configured === 0
        ? `<div class="na-note lm-note"><b>No limits configured — every account is unlimited</b><div class="muted small">A provider row with blank inputs means the same thing: no budget. Nothing is charged against a window until a number is saved.</div></div>`
        : '';
      box.innerHTML = note + (ids.length ? ids.map((p) => {
        const set = obj(DOC.provider_defaults)[p] || null;
        const win = obj(DOC.windows)[p] || null;
        const rows = USAGE.filter((u) => u.provider === p);
        const perMin = rows.reduce((n, u) => n + ((u.requests && u.requests.m) || 0), 0);
        const tokMin = rows.reduce((n, u) => n + ((u.tokens && u.tokens.m) || 0), 0);
        return `
        <article class="lm-row" data-provider="${esc(p)}" aria-label="${esc(p)} provider default limits">
          <div class="lm-row-head">
            <span class="material-symbols-outlined" aria-hidden="true" style="color:${iconAccent(p)}">dns</span>
            <b>${esc(p)}</b>
            ${hasBudget(set) ? '<span class="tag">default</span>' : '<span class="muted small">unconfigured — no limit</span>'}
            ${hasBudget(set) ? `<span class="muted small">${LIMIT_FIELDS.filter(([f]) => set[f] != null).map(([f, label]) => `${esc(label)} ${Number(set[f]).toLocaleString('en-US')}`).join(' · ')}</span>` : ''}
            <span class="muted small">${rows.length} ${rows.length === 1 ? 'account' : 'accounts'} · ${perMin} req/min · ${tokMin} tok/min</span>
            <div class="row-actions">
              <button type="button" class="ui-btn ghost" data-act="reset-provider" aria-label="Reset counters for ${esc(p)}"><span class="material-symbols-outlined" aria-hidden="true">restart_alt</span> Reset counters</button>
              <button type="button" class="ui-btn" data-act="save-provider" aria-label="Save ${esc(p)} provider default limits">Save</button>
            </div>
          </div>
          <div class="lm-grid">${gridHTML(set, win, 'provider-' + p)}</div>
        </article>`;
      }).join('') : emptyHTML('dns', 'No provider accounts yet — add a provider above to give its accounts a budget, or connect one under Providers first.'));
    };

    const drawAccounts = () => {
      const box = $('lm-accounts');
      const conns = Object.keys(obj(DOC.accounts)).sort((a, b) => {
        const pa = obj(obj(DOC.accounts)[a]).provider || '~';
        const pb = obj(obj(DOC.accounts)[b]).provider || '~';
        return pa === pb ? a.localeCompare(b) : pa.localeCompare(pb);
      });
      if (!conns.length) {
        box.innerHTML = emptyHTML('account_circle', 'No provider accounts yet — the provider defaults above apply as soon as one is connected.');
        return;
      }
      box.innerHTML = `<div class="ui-table-wrap" tabindex="0" role="region" aria-label="Account limits table, scrollable">
      <table class="lm-table ui-tbl"><caption class="sr-only">Per-account quota limits, live counters and verdicts</caption><thead><tr>
        <th scope="col">Provider</th><th scope="col">Account</th><th scope="col">Limits</th><th scope="col" class="num">Req/min</th><th scope="col" class="num">Tok/min</th><th scope="col" class="num">Req/month</th><th scope="col">Verdict</th><th scope="col"><span class="sr-only">Actions</span></th>
      </tr></thead><tbody>${conns.map((conn) => {
        const a = obj(obj(DOC.accounts)[conn]);
        const u = usageOf(conn);
        const own = !a.inherits;
        const name = a.name || conn;
        return `
        <tr class="lm-acc-row" data-conn="${esc(conn)}">
          <td>${a.provider ? esc(a.provider) : '<span class="muted small">unknown</span>'}</td>
          <th scope="row"><b>${esc(name)}</b><div class="muted small">${esc(conn)}</div></th>
          <td>${own ? '<span class="tag warn">override</span>' : '<span class="tag">inherits</span>'}</td>
          <td class="num">${u ? (u.requests && u.requests.m) || 0 : '—'}</td>
          <td class="num">${u ? (u.tokens && u.tokens.m) || 0 : '—'}</td>
          <td class="num">${u ? (u.requests && u.requests.month) || 0 : '—'}</td>
          <td>${verdictChip(u)}</td>
          <td class="row-actions lm-acc-actions">
            <button type="button" class="ui-btn ghost" data-act="edit" aria-label="Edit limits for ${esc(name)}">Edit</button>
            <button type="button" class="ui-btn ghost" data-act="reset" aria-label="Reset counters for ${esc(name)}">Reset</button>
          </td>
        </tr>`;
      }).join('')}</tbody></table></div>`;
    };

    // Confirm through the shared modal primitive; falls back to confirm()
    // only if a cached shell predates uiPrimitives.
    const confirmAction = (title, text, actionLabel) => new Promise((resolve) => {
      if (!prim.openModal) { resolve(window.confirm(text)); return; }
      let settled = false;
      const done = (v) => { if (!settled) { settled = true; resolve(v); } };
      const dlg = prim.openModal({
        title,
        body: `<p class="lm-confirm-text">${esc(text)}</p>`,
        foot: `<button type="button" class="ui-btn ghost" data-confirm="cancel">Cancel</button>
               <button type="button" class="ui-btn danger" data-confirm="ok">${esc(actionLabel)}</button>`,
        initialFocus: '[data-confirm="cancel"]',
        onClose: () => done(false),
        mount: (root) => {
          root.querySelector('[data-confirm="cancel"]').addEventListener('click', () => prim.closeDialog());
          root.querySelector('[data-confirm="ok"]').addEventListener('click', () => { done(true); prim.closeDialog(); });
        },
      });
      return dlg;
    });

    // Account override editor in the shared drawer primitive, replacing the
    // legacy inline edit row (which expanded an 8-column table cell and was
    // unusable at 390px).
    const openAccountDrawer = (conn) => {
      const a = obj(obj(DOC.accounts)[conn]);
      if (!a || !prim.openDrawer) return;
      const own = !a.inherits;
      const dflt = obj(DOC.provider_defaults)[a.provider] || null;
      const name = a.name || conn;
      prim.openDrawer({
        title: 'Limits — ' + name,
        body: `
          <p class="muted small lm-intro">${own
            ? `<b>Own limits.</b> An override replaces ${esc(a.provider || 'the provider')}'s default wholesale — a field left blank here means this account is unlimited on that window, not inherited.`
            : `<b>Inheriting.</b> No override — this account follows ${esc(a.provider || 'the provider')}'s default; fill anything in and Save to create one.`}</p>
          <div class="lm-drawer-actions">
            <button type="button" class="ui-btn ghost" data-act="copy"${hasBudget(dflt) ? '' : ' disabled title="the provider has no default to copy"'}>Copy from provider default</button>
            <button type="button" class="ui-btn ghost" data-act="clear"${own ? '' : ' disabled title="this account already inherits"'}>Inherit provider default</button>
          </div>
          <div class="lm-grid lm-grid-drawer">${gridHTML(a.limits, a.windows, 'account-' + conn)}</div>`,
        foot: `<button type="button" class="ui-btn ghost" data-act="cancel">Cancel</button>
               <button type="button" class="ui-btn primary" data-act="save-account">Save</button>`,
        initialFocus: '.lm-grid .lm-num',
        mount: (root) => {
          root.addEventListener('click', async (e) => {
            const modeBtn = e.target.closest('.lm-mode');
            if (modeBtn) { toggleMode(modeBtn); return; }
            const btn = e.target.closest('[data-act]');
            if (!btn || btn.disabled) return;
            if (btn.dataset.act === 'cancel') { prim.closeDialog(); return; }
            if (btn.dataset.act === 'copy') {
              if (!dflt) return;
              root.querySelector('.lm-grid').innerHTML = gridHTML(dflt, obj(DOC.windows)[a.provider] || null, 'account-' + conn);
              say('copied — Save to make it this account\'s override');
              return;
            }
            if (btn.dataset.act === 'clear') {
              if (!(await confirmAction('Inherit provider default?', 'Remove this account\'s override and go back to the provider default?', 'Inherit default'))) return;
              const ok = await putDoc((next) => { delete next.accounts[conn]; });
              if (ok) { prim.closeDialog(); say('override removed — back to the provider default'); }
              return;
            }
            if (btn.dataset.act === 'save-account') {
              const { set, windows, bad } = collect(root);
              if (bad.length) { say('not a whole number: ' + bad.join(', '), false); return; }
              btn.disabled = true;
              const ok = await putDoc((next) => {
                next.accounts[conn] = { provider: a.provider || '', limits: set, windows: Object.keys(windows).length ? windows : null };
              });
              btn.disabled = false;
              if (ok) { prim.closeDialog(); say(`saved ${name}`); }
            }
          });
        },
      });
    };

    const refresh = async () => {
      $('lm-providers').innerHTML = loadingHTML('Loading provider defaults');
      $('lm-accounts').innerHTML = loadingHTML('Loading accounts');
      const lim = await api('/v1/quota/limits').catch(() => null);
      if (!lim) {
        $('lm-providers').innerHTML = errorHTML('Quota limits unavailable — check the dashboard session.');
        $('lm-accounts').innerHTML = '';
        $('lm-summary').textContent = 'unavailable';
        return;
      }
      DOC = obj(lim); DOC.provider_defaults = obj(DOC.provider_defaults); DOC.windows = obj(DOC.windows); DOC.accounts = obj(DOC.accounts);
      await reloadUsage();
      drawProviders();
      drawAccounts();
    };

    // ── provider rows ──
    $('lm-providers').addEventListener('click', async (e) => {
      const modeBtn = e.target.closest('.lm-mode');
      if (modeBtn) { toggleMode(modeBtn); return; }
      const btn = e.target.closest('[data-act]');
      if (!btn) return;
      const row = btn.closest('.lm-row');
      if (!row) return;
      const provider = row.dataset.provider;
      const act = btn.dataset.act;
      if (act === 'reset-provider') {
        if (!(await confirmAction('Reset counters?', `Zero the recorded quota counters for ${provider}? Limits themselves are unchanged.`, 'Reset counters'))) return;
        btn.disabled = true;
        try {
          const r = await api('/v1/quota/reset', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ provider }) });
          say(`reset ${r.reset == null ? 0 : r.reset} counter${r.reset === 1 ? '' : 's'} for ${provider}`);
          await reloadUsage();
          drawProviders();
          drawAccounts();
        } catch (err) { say(String((err && err.message) || err), false); }
        finally { btn.disabled = false; }
        return;
      }
      if (act === 'save-provider') {
        const { set, windows, bad } = collect(row);
        if (bad.length) { say('not a whole number: ' + bad.join(', '), false); return; }
        const ok = await putDoc((next) => {
          if (Object.keys(set).length) next.provider_defaults[provider] = set;
          else delete next.provider_defaults[provider];
          if (Object.keys(windows).length) next.windows[provider] = windows;
          else delete next.windows[provider];
        });
        if (ok) say(`saved ${provider}${Object.keys(set).length ? '' : ' — no limits, unlimited'}`);
      }
    });

    // ── account rows ──
    $('lm-accounts').addEventListener('click', async (e) => {
      const btn = e.target.closest('[data-act]');
      if (!btn || btn.disabled) return;
      if (btn.dataset.act === 'retry') { refresh(); return; }
      const row = btn.closest('tr');
      const conn = row && row.dataset.conn;
      if (!conn) return;
      const a = obj(DOC.accounts)[conn];
      if (!a) return;
      if (btn.dataset.act === 'edit') { openAccountDrawer(conn); return; }
      if (btn.dataset.act === 'reset') {
        const name = a.name || conn;
        if (!(await confirmAction('Reset counters?', `Zero the recorded quota counters for ${name}? Limits themselves are unchanged.`, 'Reset counters'))) return;
        btn.disabled = true;
        try {
          const r = await api('/v1/quota/reset', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ connection_id: conn }) });
          say(`reset ${r.reset == null ? 0 : r.reset} counter${r.reset === 1 ? '' : 's'}`);
          await reloadUsage();
          drawProviders();
          drawAccounts();
        } catch (err) { say(String((err && err.message) || err), false); }
        finally { btn.disabled = false; }
      }
    });
    // Retry button in the providers error state.
    $('lm-providers').addEventListener('click', (e) => {
      const btn = e.target.closest('[data-act="retry"]');
      if (btn) refresh();
    });

    // ── chrome ──
    $('lm-refresh').addEventListener('click', () => { refresh(); });
    const addProvider = () => {
      const id = ($('lm-add').value || '').trim();
      if (!id) return;
      if (!ADDED.includes(id)) ADDED.push(id);
      $('lm-add').value = '';
      drawProviders();
      say('added a blank row for ' + id);
      const row = document.querySelector('.lm-row[data-provider="' + CSS.escape(id) + '"] .lm-num');
      if (row) row.focus();
    };
    $('lm-add-btn').addEventListener('click', addProvider);
    $('lm-add').addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); addProvider(); } });
    // The catalog is the only place that knows provider ids before a connection
    // exists; a datalist keeps the 350-odd entries out of the page until typed.
    fetch('/dashboard/providers.json').then((r) => (r.ok ? r.json() : [])).then((list) => {
      const dl = $('lm-add-ids');
      if (dl && Array.isArray(list)) dl.innerHTML = list.map((p) => `<option value="${esc(p.id)}">${esc(p.name || p.id)}</option>`).join('');
    }).catch(() => {});

    await refresh();
  },
};

PAGES.health = {
  title: 'System Health',
  body: () => {
    const hw = (k, fb) => T('health.' + k) || fb;
    const cw = (k, fb) => T('common.' + k) || fb;
    return `
    <h1>${esc(hw('title', 'System health'))}</h1>
    <table><thead><tr><th>${esc(hw('probe', 'probe'))}</th><th>${esc(cw('status', 'status'))}</th></tr></thead><tbody id="health-rows"></tbody></table>`;
  },
  after: async () => {
    const hw = (k, fb) => T('health.' + k) || fb;
    const rows = [];
    for (const probe of ['healthz', 'readyz', 'livez']) {
      try { const r = await fetch('/' + probe); rows.push([probe, r.ok ? '<span class="s-ok">ok</span>' : '<span class="s-err">HTTP ' + r.status + '</span>']); }
      catch { rows.push([probe, `<span class="s-err">${esc(hw('unreachable', 'unreachable'))}</span>`]); }
    }
    const c = obj(await api('/v1/compression').catch(() => null));
    rows.push([hw('compressionEngine', 'compression engine'), `<span class="badge">${esc(c.default_mode || '—')}</span> enabled=${esc(c.enabled)}`]);
    rows.push([hw('authMode', 'auth mode'), 'session + managed keys']);
    $('health-rows').innerHTML = rows.map(([p, s]) => `<tr><td>${esc(p)}</td><td>${s}</td></tr>`).join('');
  },
};

PAGES.runtime = {
  title: 'Runtime',
  body: () => {
    const rw = (k, fb) => T('runtime.' + k) || fb;
    return `
    <h1>${esc(rw('title', 'Runtime'))}</h1>
    <table><thead><tr><th>${esc(rw('metric', 'metric'))}</th><th>${esc(rw('value', 'value'))}</th></tr></thead><tbody id="rt-rows"></tbody></table>`;
  },
  after: async () => {
    const cw = (k, fb) => T('common.' + k) || fb;
    const rw = (k, fb) => T('runtime.' + k) || fb;
    const v = obj(await api('/v1/stats').catch(() => null));
    $('rt-rows').innerHTML = [
      ['pid', v.pid], [cw('uptime', 'uptime'), fmtUptime(v.uptime_s ?? 0)], [cw('requests', 'requests'), v.requests],
      [cw('errors', 'failures'), v.failures], [T('health.memoryRss') || 'gateway RSS', fmtKb(v.memory_kb ?? 0)],
      [rw('providersConfigured', 'providers configured'), v.providers_with_keys], [cw('models', 'models'), v.models],
    ].map(([k, val]) => `<tr><td>${esc(k)}</td><td>${esc(val)}</td></tr>`).join('');
  },
};

// ── Compression settings ──
// Migrated onto the shared primitives (ui/boot.js): one toolbar row with
// Save as the sole primary (the LRC save is ghost), h2 -> h3 -> h4 heading
// order, labelled switches/selects/inputs, and loading / empty / error
// states. Endpoints, posted bodies, and settings values are unchanged.
// Fourteen sidebar entries route to this one page (shell.js collapses them
// into a group); the entry the user arrived from highlights its engine row
// or section instead of every entry landing on an identical page top.
// Per-engine switches were display-only in the legacy page (no handler, and
// POST /v1/compression has no per-engine field), so they are disabled with
// a note rather than pretending to persist — flagged for eris in the PR.
PAGES.compression = {
  title: 'Compression Settings',
  body: () => {
    const pw = (k, fb) => T('sidebar.' + k) || fb;
    const cw = (k, fb) => T('common.' + k) || fb;
    const prim = window.uiPrimitives;
    return `
    <div class="cp-page">
    <div class="section-title">
      <h2 style="margin:0">${esc(pw('contextSettings', 'Prompt compression'))}</h2>
      <span class="muted small" id="cp-summary" role="status" aria-live="polite">—</span>
    </div>
    <p class="muted small cp-intro">${esc(pw('contextSettingsSubtitle', 'Compress prompts before they reach the provider to cut token usage'))}
      <a href="https://github.com/diegosouzapw/OmniRoute" target="_blank" rel="noopener noreferrer" aria-label="${esc(cw('fullDocs', 'Full compression guide'))} (opens in new tab)">${esc(cw('fullDocs', 'Full compression guide'))} <span aria-hidden="true">↗</span></a></p>
    <div class="cp-toolbar" role="toolbar" aria-label="${esc(pw('contextSettings', 'Prompt compression'))}">
      <label class="switch cp-switch"><input type="checkbox" id="c-enabled"> <span>${esc(cw('enabled', 'Compression enabled'))}</span></label>
      <span id="c-msg" class="small" role="status" aria-live="polite"></span>
      <button type="button" class="ui-btn primary" id="c-save">${esc(cw('save', 'Save'))}</button>
    </div>
    <div id="cp-state">${prim ? prim.stateLoading('Loading compression settings') : ''}</div>
    <div id="cp-content" hidden>
    <section class="section-card cp-card" id="cp-pipeline-card" aria-labelledby="cp-pipeline-h">
      <h3 id="cp-pipeline-h">${esc(cw('activePipeline', 'Effective pipeline'))}</h3>
      <div class="info-strip" id="c-pipeline">—</div>
      <div class="info-strip" id="c-autobudget">—</div>
    </section>
    <section class="section-card cp-card" id="cp-engines-card" aria-labelledby="cp-engines-h">
      <h3 id="cp-engines-h">${esc(cw('engines', 'Engines'))}</h3>
      <p class="muted small cp-note">${esc(cw('engineTogglesNote', 'Per-engine switches show the current pipeline only — the compression API does not persist them. Use the global switch above and the default mode.'))}</p>
      <div id="c-engines"></div>
    </section>
    <section class="section-card cp-card" id="c-lrc" aria-labelledby="cp-lrc-h">
      <h3 id="cp-lrc-h">LRC <span class="muted small">${esc(T('compression.lrcSubtitle') || 'Layered Reversible Compression')}</span></h3>
      <p class="muted small cp-note">${esc(T('compression.lrcHint') || 'Bucket-aware, fail-open pipeline: protect → lossless → lossy-reversible → gate → ledger. Targets historical reasoning, tool-call arguments, tool results and tools schema — the payload the text-level engines never touch.')}</p>
      <div class="engine-row">
        <div class="engine-main">
          <h4 class="engine-title">LRC <span class="muted small">${esc(T('compression.lrcEngine') || 'engine')}</span></h4>
          <div class="muted small">${esc(T('compression.lrcEngineDesc') || 'Reversible compression with 100% protected-fragment fidelity')}</div>
        </div>
        <div class="engine-controls">
          <label class="cp-field-label" for="cp-lrc-profile">${esc(T('compression.lrcFieldProfile') || 'profile')}
            <select id="cp-lrc-profile" data-lrc="lrc_profile">
              ${['conservative', 'balanced', 'aggressive', 'extreme'].map((x) => `<option value="${x}">${esc(T('compression.lrcProfile_' + x) || x)}</option>`).join('')}
            </select></label>
          <label class="switch cp-switch"><input type="checkbox" id="c-lrc-on"> <span>${esc(cw('useLrc', 'Use LRC'))}</span></label>
        </div>
      </div>
      <div class="metric-grid cp-grid" id="c-lrc-values"></div>
      <div class="cp-actions"><button type="button" class="ui-btn ghost" id="c-lrc-save">${esc(cw('saveLrc', 'Save LRC settings'))}</button>
        <span id="c-lrc-msg" class="small" role="status" aria-live="polite"></span></div>
    </section>
    <section class="section-card cp-card" id="cp-runtime-card" aria-labelledby="cp-runtime-h">
      <h3 id="cp-runtime-h">${esc(cw('manualConfig', 'Runtime values'))}</h3>
      <dl class="metric-grid cp-grid" id="c-values"></dl>
    </section>
    </div>
    </div>`;
  },
  after: async () => {
    const cw = (k, fb) => T('common.' + k) || fb;
    const prim = window.uiPrimitives;
    const notify = (msg, ok = true) => { if (prim) prim.toast(msg, ok); else toast(msg, ok); };
    let c = null;

    const summary = () => {
      if (!c) return;
      $('cp-summary').textContent = `${c.enabled ? cw('enabled', 'enabled') : cw('disabled', 'disabled')} · ${cw('mode', 'mode')} ${c.default_mode || '—'}`;
    };

    const render = () => {
      const ENGINES = [
        ['session-dedup', 'SESSION-DEDUP', T('compression.sessionDedup') || 'Cross-turn block deduplication', 'safe', false],
        ['ccr', 'CCR', T('compression.ccr') || 'Content-addressed retrieval markers', 'safe', false],
        ['lite', 'LITE', T('compression.lite') || 'Whitespace and formatting cleanup', 'safe', false],
        ['rtk', 'RTK', T('compression.rtk') || 'Command-output filtering', null, true],
        ['codex-responses', 'CODEX-RESPONSES', T('compression.codexResponses') || 'Conservative compaction of supported Responses tool output', null, false],
        ['headroom', 'HEADROOM', T('compression.headroom') || 'Tabular JSON compaction', 'safe', false],
        ['caveman', 'CAVEMAN', T('compression.caveman') || 'Rule-engine prompt compression', 'safe', false],
        ['aggressive', 'AGGRESSIVE', T('compression.aggressive') || 'Summary + aging of old turns', null, false],
        ['ultra', 'ULTRA', T('compression.ultra') || 'Heuristic score pruning', null, false],
      ];
      const active = c.enabled;
      $('c-enabled').checked = active;
      summary();
      $('c-pipeline').innerHTML = `<b>${esc(cw('activePipeline', 'Effective pipeline'))}</b>: ${esc(cw('mode', 'mode'))}: <code>${esc(c.default_mode || '—')}</code>`;
      $('c-autobudget').innerHTML = `<b>${esc(cw('adaptiveBudget', 'Adaptive context budget'))}</b>: ${Number(c.auto_trigger_tokens) > 0 ? `${esc(String(c.auto_trigger_tokens))} tokens → ${esc(c.auto_trigger_mode || '—')}` : esc(cw('disabled', 'off'))}`;
      $('c-engines').innerHTML = ENGINES.map(([id, label, desc, safety, hasIntensity]) => `
      <div class="engine-row" id="cp-engine-${esc(id)}">
        <div class="engine-main">
          <h4 class="engine-title">${esc(label)} <span class="muted small">${esc(id.toUpperCase())}</span></h4>
          <div class="muted small">${esc(desc)}</div>
          <div class="engine-badges">
            ${safety ? `<span class="tag">${esc(cw('safeDefault', 'safe default'))}</span>` : ''}
            <button type="button" class="cp-detail" data-detail="${esc(id)}" aria-label="${esc(label)} ${esc(cw('details', 'details'))}">${esc(cw('details', 'details'))}</button>
          </div>
        </div>
        <div class="engine-controls">
          ${hasIntensity ? `<label class="cp-field-label" for="cp-rtk-intensity">${esc(cw('rtkIntensity', 'RTK intensity'))}
            <select id="cp-rtk-intensity" data-intensity="${esc(id)}">${['minimal', 'standard', 'aggressive'].map((x) => `<option ${x === (c.rtk_intensity || 'standard') ? 'selected' : ''}>${x}</option>`).join('')}</select></label>` : ''}
          <label class="switch cp-switch"><input type="checkbox" data-engine="${esc(id)}" disabled ${active && ['lite', 'caveman'].includes(id) ? 'checked' : ''} aria-label="${esc(label)} ${esc(cw('engineDisplayOnly', 'engine, display only'))}"> <span>${esc(cw('displayOnly', 'display only'))}</span></label>
        </div>
      </div>`).join('');
      $('c-engines').querySelectorAll('[data-detail]').forEach((b) => b.addEventListener('click', () => {
        notify(`${b.dataset.detail}: ${cw('detailsInDocs', 'see the compression guide for the full rule set')}`);
      }));
      $('c-values').innerHTML = Object.entries({
        default_mode: c.default_mode,
        auto_trigger_tokens: c.auto_trigger_tokens,
        auto_trigger_mode: c.auto_trigger_mode,
        caveman_intensity: c.caveman_intensity,
        preserve_system_prompt: c.preserve_system_prompt,
        compress_roles: arr(c.compress_roles).join(','),
        min_message_length: c.min_message_length,
        ultra_compression_rate: c.ultra_compression_rate,
        ultra_min_score: c.ultra_min_score,
        aggressive_max_tokens_per_message: c.aggressive_max_tokens_per_message,
        aggressive_min_savings: c.aggressive_min_savings,
        rtk_max_lines: c.rtk_max_lines,
      }).map(([k, v]) => `<div><dt class="muted small">${esc(k)}</dt><dd><b>${esc(v === undefined || v === null || v === '' ? '—' : String(v))}</b></dd></div>`).join('');
      // ---- LRC block -------------------------------------------------------
      const lrcProfile = (c.lrc_profile || 'balanced');
      const lrcSel = $('cp-lrc-profile');
      if (lrcSel) lrcSel.value = lrcProfile;
      $('c-lrc-on').checked = active && (c.default_mode === 'lrc' || c.lrc_profile !== undefined);
      const LRC_FIELDS = [
        ['lrc_schema', c.lrc_schema || 'preset', ['preset', 'off', 'spec', 'stub', 'prune'], 'lrcFieldSchema'],
        ['lrc_reasoning', c.lrc_reasoning || 'preset', ['preset', 'off', 'auto', 'on'], 'lrcFieldReasoning'],
        ['lrc_filter', c.lrc_filter || 'preset', ['preset', 'off', 'light', 'full'], 'lrcFieldFilter'],
      ];
      const LRC_NUM = [
        ['lrc_recent_turns', c.lrc_recent_turns, 0, 50, 'lrcFieldRecentTurns'],
        ['lrc_args_min_tokens', c.lrc_args_min_tokens, 0, 4096, 'lrcFieldArgsMinTokens'],
        ['lrc_text_min_tokens', c.lrc_text_min_tokens, 0, 8192, 'lrcFieldTextMinTokens'],
        ['lrc_head_lines', c.lrc_head_lines, 0, 500, 'lrcFieldHeadLines'],
        ['lrc_tail_lines', c.lrc_tail_lines, 0, 500, 'lrcFieldTailLines'],
        ['lrc_dump_max_files', c.lrc_dump_max_files, 0, 100000, 'lrcFieldDumpMaxFiles'],
      ];
      $('c-lrc-values').innerHTML = [
        ...LRC_FIELDS.map(([k, v, opts, lk]) => `<div class="cp-field"><label for="cp-${esc(k)}">${esc(T('compression.' + lk) || k)}</label><select id="cp-${esc(k)}" data-lrc="${esc(k)}">${opts.map((o) => `<option value="${esc(o)}" ${o === v ? 'selected' : ''}>${esc(o)}</option>`).join('')}</select></div>`),
        ...LRC_NUM.map(([k, v, lo, hi, lk]) => `<div class="cp-field"><label for="cp-${esc(k)}">${esc(T('compression.' + lk) || k)}</label><input type="number" id="cp-${esc(k)}" data-lrc="${esc(k)}" min="${lo}" max="${hi}" inputmode="numeric" value="${v === undefined || v === null ? '' : esc(String(v))}"></div>`),
        `<div class="cp-field"><label class="switch cp-switch"><input type="checkbox" data-lrc-bool="lrc_retire_args" ${c.lrc_retire_args ? 'checked' : ''}> <span>${esc(T('compression.lrcFieldRetireArgs') || 'lrc_retire_args')}</span></label></div>`,
        `<div class="cp-field"><label class="switch cp-switch"><input type="checkbox" data-lrc-bool="lrc_dedupe_results" ${c.lrc_dedupe_results ? 'checked' : ''}> <span>${esc(T('compression.lrcFieldDedupeResults') || 'lrc_dedupe_results')}</span></label></div>`,
        `<div class="cp-field"><label class="switch cp-switch"><input type="checkbox" data-lrc-bool="lrc_trim_assistant_text" ${c.lrc_trim_assistant_text ? 'checked' : ''}> <span>${esc(T('compression.lrcFieldTrimAssistantText') || 'lrc_trim_assistant_text')}</span></label></div>`,
        `<div class="cp-field"><label class="switch cp-switch"><input type="checkbox" data-lrc-bool="lrc_dump" ${c.lrc_dump ? 'checked' : ''}> <span>${esc(T('compression.lrcFieldDump') || 'lrc_dump')}</span></label></div>`,
        `<div class="cp-field"><label for="cp-lrc_dump_dir">${esc(T('compression.lrcFieldDumpDir') || 'lrc_dump_dir')}</label><input type="text" id="cp-lrc_dump_dir" data-lrc="lrc_dump_dir" value="${esc(c.lrc_dump_dir || '')}"></div>`,
      ].join('');
      // Highlight where the sidebar entry the user came from points.
      const ENTRY_TARGET = {
        'context-settings': 'cp-pipeline-card',
        'context-combos': 'cp-engines-card',
        'compression-studio': 'cp-engines-card',
        'compression-exclusions': 'cp-runtime-card',
        'context-caveman': 'cp-engine-caveman',
        'context-rtk': 'cp-engine-rtk',
        'context-headroom': 'cp-engine-headroom',
        'context-session-dedup': 'cp-engine-session-dedup',
        'context-ccr': 'cp-engine-ccr',
        'context-lite': 'cp-engine-lite',
        'context-aggressive': 'cp-engine-aggressive',
        'context-ultra': 'cp-engine-ultra',
      };
      const target = document.getElementById(ENTRY_TARGET[CURRENT_ITEM] || '');
      if (target && CURRENT_ITEM !== 'context-settings') {
        target.classList.add('cp-current');
        target.scrollIntoView({ block: 'nearest' });
      }
    };

    const load = async () => {
      const state = $('cp-state');
      const content = $('cp-content');
      state.innerHTML = prim ? prim.stateLoading('Loading compression settings') : '';
      content.hidden = true;
      let data;
      try {
        data = obj(await api('/v1/compression'));
      } catch (e) {
        c = null;
        $('cp-summary').textContent = cw('unavailable', 'unavailable');
        state.innerHTML = prim
          ? prim.stateError(cw('compressionUnavailable', 'Compression settings unavailable.'), 'id="cp-retry"')
          : `<div class="ui-error" role="alert">${esc(cw('compressionUnavailable', 'Compression settings unavailable.'))}</div>`;
        const retry = $('cp-retry');
        if (retry) retry.addEventListener('click', load);
        return;
      }
      if (!Object.keys(data).length) {
        c = null;
        $('cp-summary').textContent = cw('unavailable', 'unavailable');
        state.innerHTML = prim
          ? prim.stateEmpty('compress', cw('compressionEmpty', 'No compression settings returned.'), '<button type="button" class="ui-btn ghost" id="cp-retry">Retry</button>')
          : '';
        const retry = $('cp-retry');
        if (retry) retry.addEventListener('click', load);
        return;
      }
      c = data;
      state.innerHTML = '';
      content.hidden = false;
      render();
    };

    $('c-enabled').addEventListener('change', async () => {
      const box = $('c-enabled');
      try {
        await api('/v1/compression', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ enabled: box.checked }) });
        if (c) { c.enabled = box.checked; summary(); }
        notify(box.checked ? cw('enabled', 'enabled') : cw('disabled', 'disabled'));
      } catch (e) {
        box.checked = !box.checked;
        notify(cw('saveFailed', 'save failed'), false);
      }
    });
    $('c-save').addEventListener('click', async () => {
      if (!c) return;
      const body = {
        enabled: $('c-enabled').checked,
        default_mode: c.default_mode,
        rtk_intensity: (($('c-engines').querySelector('[data-intensity]') || {}).value) || 'standard',
      };
      try {
        await api('/v1/compression', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
        c.enabled = body.enabled;
        summary();
        $('c-msg').innerHTML = `<span class="s-ok">${esc(cw('saved', 'saved'))}</span> <span class="muted small">${esc(cw('persistedTo', 'persisted to'))} <code>${esc((c.persisted_path || 'omniroute.toml'))}</code></span>`;
        if (prim) prim.announce(cw('saved', 'saved'));
      } catch (e) {
        $('c-msg').innerHTML = `<span class="s-err">${esc(cw('saveFailed', 'save failed'))}</span>`;
        notify(cw('saveFailed', 'save failed'), false);
      }
    });
    $('c-lrc-save').addEventListener('click', async () => {
      if (!c) return;
      const lrcSel = $('cp-lrc-profile');
      const body = { lrc_profile: lrcSel ? lrcSel.value : (c.lrc_profile || 'balanced') };
      $('c-lrc').querySelectorAll('[data-lrc]').forEach((el) => {
        if (el === lrcSel) return;
        const k = el.dataset.lrc;
        if (typeof el.value === 'string' && /^lrc_(schema|reasoning|filter)$/.test(k)) {
          if (el.value !== 'preset') body[k] = el.value;
          return;
        }
        if (el.type === 'number') { if (el.value !== '') body[k] = Number(el.value); return; }
        if (k === 'lrc_dump_dir') { if (el.value) body[k] = el.value; return; }
        body[k] = el.value;
      });
      $('c-lrc').querySelectorAll('[data-lrc-bool]').forEach((el) => { body[el.dataset.lrcBool] = el.checked; });
      // The switch next to the profile selector drives the global compression
      // switch plus the default mode, so the whole page stays consistent.
      if ($('c-lrc-on').checked) {
        body.enabled = true;
        body.default_mode = 'lrc';
      } else if (c.default_mode === 'lrc') {
        body.default_mode = 'off';
      }
      try {
        const r = await api('/v1/compression', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
        const where = (r && r.persisted_path) || c.persisted_path || 'omniroute.toml';
        if (body.enabled !== undefined) { c.enabled = body.enabled; $('c-enabled').checked = body.enabled; }
        if (body.default_mode) c.default_mode = body.default_mode;
        summary();
        $('c-lrc-msg').innerHTML = `<span class="s-ok">${esc(cw('saved', 'saved'))}</span> <span class="muted small">${esc(cw('persistedTo', 'persisted to'))} <code>${esc(where)}</code></span>`;
        if (prim) prim.announce(cw('saved', 'saved'));
      } catch (e) {
        $('c-lrc-msg').innerHTML = `<span class="s-err">${esc(cw('saveFailed', 'save failed'))}</span>`;
        notify(cw('saveFailed', 'save failed'), false);
      }
    });

    await load();
  },
};


// ── Storage: import / export / backup ──
//
// Mirrors upstream's Storage tab (export, import with dry-run + confirm, saved
// snapshots, maintenance) using the /v1/backup surface. Deliberately built here
// rather than in Settings: the document set (7 JSON files, 0600, $DATA_DIR/
// backups) is a data-safety concern, and restoring it rewrites live state, so it
// wants to sit where a change is a visible, scoped action rather than buried
// among rate limits and theme picks.
PAGES.storage = {
  title: 'Settings · Storage',
  body: () => {
    const sw = (k, fb) => T('settings.' + k) || fb;
    const cw = (k, fb) => T('common.' + k) || fb;
    return `
    <div class="st-page">
    <div class="section-title">
      <h2 style="margin:0">${esc(T('sidebar.settingsStorage') || sw('storageTitle', 'Settings · Storage'))}</h2>
      <span class="muted small" id="st2-summary-line" role="status" aria-live="polite">—</span>
    </div>
    <p class="muted small st-intro">${esc(sw('storageIntro', 'Back up every document this server holds, or restore one. Export is redacted by default — set secrets back with an explicit "include secrets".'))}</p>
    <div class="st-toolbar" role="toolbar" aria-label="${esc(sw('backupActions', 'Backup actions'))}">
      <button type="button" class="ui-btn ghost" id="st2-snap-refresh" aria-label="${esc(sw('refreshSnapshots', 'Refresh snapshots'))}"><span class="material-symbols-outlined" aria-hidden="true">refresh</span> ${esc(sw('refresh', 'Refresh'))}</button>
      <button type="button" class="ui-btn primary" id="st2-snap-create"><span class="material-symbols-outlined" aria-hidden="true">backup</span> ${esc(sw('snapshotNow', 'Snapshot now'))}</button>
    </div>

    <div id="st2-status"></div>
    <div id="st2-result" aria-live="polite"></div>

    <section class="ui-card st-card" aria-labelledby="st2-export-h">
      <div class="ui-card-head"><h2 id="st2-export-h">${esc(sw('exportBackup', 'Export'))}</h2></div>
      <div class="ui-card-body">
        <p class="muted small st-note">${esc(sw('exportNote', 'Exports include every document except the model catalog, which is regenerated on boot. Redacted exports keep your shapes but replace credentials with placeholders.'))}</p>
        <div class="st-actions">
          <button type="button" class="ui-btn ghost" id="st2-dl-redacted"><span class="material-symbols-outlined" aria-hidden="true">download</span> ${esc(sw('exportRedacted', 'Download redacted'))}</button>
          <button type="button" class="ui-btn danger" id="st2-dl-full"><span class="material-symbols-outlined" aria-hidden="true">key</span> ${esc(sw('exportFull', 'Download full (includes secrets)'))}</button>
        </div>
      </div>
    </section>

    <section class="ui-card st-card" aria-labelledby="st2-import-h">
      <div class="ui-card-head"><h2 id="st2-import-h">${esc(sw('importBackup', 'Restore from file'))}</h2></div>
      <div class="ui-card-body">
        <div class="ui-field">
          <label for="st2-file">${esc(sw('backupFile', 'Backup file'))}</label>
          <input type="file" id="st2-file" class="st-file" accept=".json,application/json" aria-describedby="st2-import-note">
          <span class="ui-help" id="st2-import-note">${esc(sw('importNote', 'Pick a file to inspect it. Nothing is written until you confirm, and a redacted file is refused unless you allow it.'))}</span>
        </div>
        <div id="st2-summary" class="small st-summary" aria-live="polite"></div>
        <div id="st2-actions" class="st-actions" hidden>
          <button type="button" class="ui-btn ghost" id="st2-dry">${esc(sw('importDryRun', 'Preview (dry run)'))}</button>
          <button type="button" class="ui-btn danger" id="st2-apply">${esc(sw('importConfirm', 'Restore now'))}</button>
          <button type="button" class="ui-btn ghost" id="st2-cancel">${esc(cw('cancel', 'Cancel'))}</button>
        </div>
        <div id="st2-restart" class="ui-error st-restart" role="alert" hidden>${esc(sw('restartRequired', 'Restore applied. Restart the service for running connections to pick up the new configuration.'))}</div>
      </div>
    </section>

    <section class="ui-card st-card" aria-labelledby="st2-snapshots-h">
      <div class="ui-card-head"><h2 id="st2-snapshots-h">${esc(sw('snapshots', 'Saved snapshots'))}</h2></div>
      <div class="ui-card-body">
        <p class="muted small st-note">${esc(sw('snapshotsNote', 'Snapshots are full backups kept on disk alongside the documents. They are the safe way to test a restore before touching live state.'))}</p>
        <div id="st2-snap-list"></div>
        <p class="muted small st-note st-keep">${esc(sw('snapshotKeepNote', 'Older snapshots age out once the store is past its keep limit.'))}</p>
      </div>
    </section>

    <section class="ui-card st-card" aria-labelledby="st2-maintenance-h">
      <div class="ui-card-head"><h2 id="st2-maintenance-h">${esc(sw('maintenance', 'Maintenance'))}</h2></div>
      <div class="ui-card-body">
        <label class="st-check" for="st2-allow-redacted"><input type="checkbox" id="st2-allow-redacted" aria-describedby="st2-maintenance-note"> ${esc(sw('allowRedacted', 'Allow restoring redacted backups'))}</label>
        <p class="muted small st-note" id="st2-maintenance-note">${esc(sw('maintenanceNote', 'Do not enable this unless the file you are restoring is a full backup. Redacted values are placeholders, not secrets.'))}</p>
        <div class="st-actions"><button type="button" class="ui-btn danger" id="st2-quit">${esc(sw('stop', 'Stop service'))}</button></div>
      </div>
    </section>
    <div id="st2-msg" class="small st-msg" aria-live="polite"></div>
    </div>`;
  },
  after: async () => {
    const sw = (k, fb) => T('settings.' + k) || fb;
    const cw = (k, fb) => T('common.' + k) || fb;
    // Shared primitives (ui/boot.js), with legacy fallbacks for a cached
    // shell that predates them — same pattern as the limits page.
    const prim = window.uiPrimitives || {};
    const say = (msg, ok) => (prim.toast ? prim.toast(msg, ok !== false) : toast(msg, ok !== false));
    const loadingHTML = (label) => (prim.stateLoading ? prim.stateLoading(label) : '<div class="na-note">loading…</div>');
    const emptyHTML = (icon, text) => (prim.stateEmpty ? prim.stateEmpty(icon, text) : '<div class="na-note">' + esc(text) + '</div>');
    const errorHTML = (text, act) => (prim.stateError ? prim.stateError(text, 'data-act="' + act + '"') : '<div class="na-note">' + esc(text) + '</div>');
    const fmtBytes = (b) => {
      const n = Number(b);
      if (!Number.isFinite(n) || n <= 0) return '0 B';
      if (n < 1024) return n + ' B';
      if (n < 1048576) return (n / 1024).toFixed(1) + ' KB';
      return (n / 1048576).toFixed(2) + ' MB';
    };
    const fmtWhen = (ms) => {
      const n = Number(ms);
      if (!Number.isFinite(n) || n <= 0) return '—';
      const s = new Date(n).toLocaleString();
      const age = Date.now() - n;
      if (age < 60000) return s + ' (just now)';
      if (age < 86400000) return s + ` (${Math.round(age / 60000)}m ago)`;
      return s + ` (${Math.round(age / 86400000)}d ago)`;
    };

    // Confirm through the shared modal primitive; falls back to confirm()
    // only if a cached shell predates uiPrimitives.
    const confirmAction = (title, text, actionLabel) => new Promise((resolve) => {
      if (!prim.openModal) { resolve(window.confirm(text)); return; }
      let settled = false;
      const done = (v) => { if (!settled) { settled = true; resolve(v); } };
      prim.openModal({
        title,
        body: `<p class="st-confirm-text">${esc(text)}</p>`,
        foot: `<button type="button" class="ui-btn ghost" data-confirm="cancel">${esc(cw('cancel', 'Cancel'))}</button>
               <button type="button" class="ui-btn danger" data-confirm="ok">${esc(actionLabel)}</button>`,
        initialFocus: '[data-confirm="cancel"]',
        onClose: () => done(false),
        mount: (root) => {
          root.querySelector('[data-confirm="cancel"]').addEventListener('click', () => prim.closeDialog());
          root.querySelector('[data-confirm="ok"]').addEventListener('click', () => { done(true); prim.closeDialog(); });
        },
      });
    });

    // `allow_redacted` is a UI-only preference for this page: it gates the
    // restore call, not the endpoint. A redacted restore over live secrets is
    // the one destructive accident here, so the checkbox must be explicit.
    let allowRedacted = false;
    const setAllowRedacted = (v) => {
      allowRedacted = !!v;
      $('st2-allow-redacted').checked = allowRedacted;
    };
    setAllowRedacted(false);
    $('st2-allow-redacted').addEventListener('change', () => setAllowRedacted($('st2-allow-redacted').checked));

    const msg = (kind, text) => {
      const el = $('st2-msg');
      if (el) el.innerHTML = `<span class="${kind === 'ok' ? 's-ok' : 's-err'}">${esc(text)}</span>`;
      say(text, kind === 'ok');
    };

    const authHeader = () => ({ authorization: 'Bearer ' + (localStorage.getItem('omniroute_session') || '') });

    // fetch() variant that keeps the server's error detail ({error:{message}})
    // instead of collapsing every failure to a bare "HTTP n".
    const fetchChecked = async (url, opts = {}) => {
      const r = await fetch(url, opts);
      if (!r.ok) {
        let j = null;
        try { j = await r.clone().json(); } catch { /* non-JSON error body */ }
        throw new Error(errorDetailFrom(j, r.status));
      }
      return r;
    };

    // Restore/dry-run truth from backup_admin: a real restore returns
    // {ok, restart_required, report:{written[], skipped_absent[], unchanged[]}};
    // a dry run returns {dry_run, would_restore|mode, format_version?,
    // created_at_ms, documents} (upload) or {dry_run, id, mode, ...} (saved).
    // Render whichever arrived — never invent fields the payload lacks.
    const docNames = (v) => arr(v).map((x) => String(x)).filter(Boolean);
    const reportSummary = (j) => {
      const rep = obj(obj(j).report);
      return `${docNames(rep.written).length} written · ${docNames(rep.skipped_absent).length} skipped (absent) · ${docNames(rep.unchanged).length} unchanged`;
    };
    const showBackupResult = (title, j, dry) => {
      const box = $('st2-result');
      if (!box) return;
      const o = obj(j);
      let rows = '';
      if (dry || o.dry_run) {
        const mode = o.would_restore || o.mode;
        const facts = [
          mode ? `${sw('importSummaryMode', 'mode')}: ${mode}` : '',
          o.format_version != null ? `format v${o.format_version}` : '',
          o.created_at_ms ? `${sw('when', 'when')}: ${fmtWhen(o.created_at_ms)}` : '',
          o.documents != null ? `${o.documents} ${cw('documents', 'documents')}` : '',
        ].filter(Boolean);
        rows = `<p class="muted small st-note">${esc(sw('dryRunNote', 'Preview only — nothing was written.'))}</p>`
          + (facts.length ? `<p class="small">${esc(facts.join(' · '))}</p>` : '');
      } else {
        const rep = obj(o.report);
        const group = (label, names) => `
          <div class="small"><b>${esc(label)} (${names.length})</b>${names.length
            ? `<ul class="small st-doc-list">${names.map((n) => `<li>${esc(n)}</li>`).join('')}</ul>`
            : ` <span class="muted">—</span>`}</div>`;
        rows = group(sw('restoreWritten', 'written'), docNames(rep.written))
          + group(sw('restoreSkippedAbsent', 'skipped (absent in backup)'), docNames(rep.skipped_absent))
          + group(sw('restoreUnchanged', 'unchanged'), docNames(rep.unchanged))
          + (o.restart_required ? `<p class="muted small st-note">${esc(sw('restartRequired', 'Restore applied. Restart the service for running connections to pick up the new configuration.'))}</p>` : '');
      }
      box.innerHTML = `<section class="ui-card st-card" aria-label="${esc(title)}">
        <div class="ui-card-head"><h2>${esc(title)}</h2></div>
        <div class="ui-card-body">${rows}</div></section>`;
    };

    // ── snapshot list ──
    const loadSnapshots = async () => {
      const box = $('st2-snap-list');
      box.innerHTML = loadingHTML(sw('storageLoading', 'loading…'));
      try {
        const v = await apiDetailed('/v1/backup');
        const snaps = arr(obj(v).snapshots).map(obj);
        if (!snaps.length) {
          box.innerHTML = emptyHTML('backup', sw('noSnapshots', 'no snapshots yet'));
          return;
        }
        const rows = snaps.map((s) => {
          const when = fmtWhen(s.created_at_ms);
          const label = s.id || when;
          return `
          <tr data-snap="${esc(s.id)}" data-mode="${esc(s.mode)}" data-redacted="${s.redacted ? '1' : '0'}">
            <th scope="row"><b>${esc(when)}</b></th>
            <td>${window.ui && window.ui.badge ? window.ui.badge(s.mode, s.mode === 'redacted' ? 'warn' : '') : `<span class="ui-chip${s.mode === 'redacted' ? ' warn' : ''}">${esc(s.mode)}</span>`}</td>
            <td class="num">${esc(s.documents)} docs</td>
            <td class="num">${esc(fmtBytes(s.bytes))}</td>
            <td><span class="muted small">${esc(s.app_version)}</span></td>
            <td><div class="st-row-actions">
              <button type="button" class="ui-btn ghost" data-act="restore" aria-label="${esc(sw('restore', 'Restore'))} ${esc(label)}">${esc(sw('restore', 'Restore'))}</button>
              <button type="button" class="ui-btn ghost" data-act="restore-dry" aria-label="${esc(sw('dryRun', 'Preview'))} ${esc(label)}">${esc(sw('dryRun', 'Preview'))}</button>
              <button type="button" class="ui-btn ghost" data-act="download" aria-label="${esc(sw('download', 'Download'))} ${esc(label)}">${esc(sw('download', 'Download'))}</button>
              <button type="button" class="ui-btn danger" data-act="delete" aria-label="${esc(cw('delete', 'Delete'))} ${esc(label)}">${esc(cw('delete', 'Delete'))}</button>
            </div></td>
          </tr>`;
        });
        box.innerHTML = `<div class="ui-table-wrap" tabindex="0" role="region" aria-label="${esc(sw('snapshotsTable', 'Saved snapshots table, scrollable'))}">
          <table class="ui-tbl st-table"><caption class="sr-only">${esc(sw('snapshots', 'Saved snapshots'))}</caption>
          <thead><tr><th scope="col">${esc(sw('when', 'when'))}</th><th scope="col">${esc(sw('mode', 'mode'))}</th>
          <th scope="col" class="num">${esc(sw('docs', 'docs'))}</th><th scope="col" class="num">${esc(sw('size', 'size'))}</th><th scope="col">${esc(sw('version', 'version'))}</th><th scope="col"><span class="sr-only">${esc(sw('actions', 'actions'))}</span></th></tr></thead>
          <tbody>${rows.join('')}</tbody></table></div>`;
        box.querySelectorAll('tr[data-snap]').forEach((tr) => {
          const id = tr.dataset.snap;
          tr.querySelectorAll('button[data-act]').forEach((b) =>
            b.addEventListener('click', async () => {
              const act = b.dataset.act;
              try {
                if (act === 'delete') {
                  if (!(await confirmAction(cw('delete', 'Delete'), cw('confirmDeleteSnapshot', 'Delete this snapshot? This cannot be undone.'), cw('delete', 'Delete')))) return;
                  b.disabled = true;
                  await fetchChecked('/v1/backup/' + encodeURIComponent(id), { method: 'DELETE', headers: authHeader() });
                  msg('ok', sw('snapshotDeleted', 'snapshot deleted'));
                  await loadSnapshots();
                  await loadStatus();
                  return;
                }
                // Only a redacted snapshot needs the opt-in; a full one
                // restores without it (the server refuses redacted
                // restores unless allow_redacted=1 is sent).
                if (act === 'restore' && tr.dataset.redacted === '1' && !allowRedacted) {
                  msg('err', sw('allowRedactedNeeded', 'tick "allow restoring redacted backups" to restore a redacted file'));
                  return;
                }
                if (act === 'restore' && !(await confirmAction(sw('restore', 'Restore'), sw('confirmRestoreSnapshot', 'Restore this snapshot over the live documents? This rewrites current state.'), sw('restore', 'Restore')))) return;
                b.disabled = true;
                if (act === 'download') {
                  const r = await fetchChecked('/v1/backup/' + encodeURIComponent(id), { headers: authHeader() });
                  const blob = await r.blob();
                  const a = document.createElement('a');
                  a.href = URL.createObjectURL(blob);
                  a.download = id;
                  a.click();
                  URL.revokeObjectURL(a.href);
                  b.disabled = false;
                  return;
                }
                const dry = act === 'restore-dry';
                const q = dry ? '?dry_run=1' : (allowRedacted ? '?allow_redacted=1' : '');
                const r = await fetchChecked('/v1/backup/' + encodeURIComponent(id) + '/restore' + q, {
                  method: 'POST', headers: authHeader(),
                });
                const j = await r.json().catch(() => ({}));
                if (obj(j).restart_required) $('st2-restart').hidden = false;
                showBackupResult(dry ? sw('dryRunResult', 'Restore preview') : sw('restoreResult', 'Restore report'), j, dry);
                msg('ok', dry
                  ? `${sw('dryRunOk', 'preview — nothing was written')}${obj(j).documents != null ? ` · ${obj(j).documents} ${cw('documents', 'documents')}` : ''}${obj(j).mode ? ` · ${obj(j).mode}` : ''}`
                  : `${sw('restored', 'restored')} — ${reportSummary(j)}`);
                if (!dry) await loadSnapshots();
              } catch (err) {
                msg('err', String(err.message || err));
              } finally {
                if (b.isConnected) b.disabled = false;
              }
            })
          );
        });
      } catch (e) {
        box.innerHTML = errorHTML(String(e.message || e), 'retry-snapshots');
      }
    };
    $('st2-snap-list').addEventListener('click', (e) => {
      if (e.target.closest('[data-act="retry-snapshots"]')) loadSnapshots();
    });

    // ── status + export ──
    const loadStatus = async () => {
      const box = $('st2-status');
      box.innerHTML = loadingHTML(sw('storageLoading', 'loading…'));
      try {
        const v = await apiDetailed('/v1/backup');
        const s = arr(obj(v).snapshots).map(obj);
        const redacted = s.filter((x) => x.redacted || x.mode === 'redacted').length;
        $('st2-summary-line').textContent = `${s.length} ${sw('snapshots', 'Snapshots')} · ${fmtBytes(obj(v).total_bytes || 0)}${obj(v).format_version != null ? ` · format v${obj(v).format_version}` : ''}`;
        box.innerHTML = `
          <dl class="st-stats">
            <div class="st-stat"><dt>${esc(sw('snapshots', 'Snapshots'))}</dt><dd>${s.length}</dd></div>
            <div class="st-stat"><dt>${esc(sw('stored', 'Stored'))}</dt><dd>${fmtBytes(obj(v).total_bytes || 0)}</dd></div>
            <div class="st-stat"><dt>${esc(sw('snapshotModes', 'full / redacted'))}</dt><dd>${s.length - redacted} / ${redacted}</dd></div>
            <div class="st-stat"><dt>${esc(sw('dataDir', 'data dir'))}</dt><dd class="st-stat-path" aria-label="${esc(sw('dataDirHidden', 'configured data directory, path hidden'))}">••••</dd></div>
            <div class="st-stat"><dt>${esc(sw('formatVersion', 'format'))}</dt><dd>v${esc(obj(v).format_version)}</dd></div>
          </dl>`;
      } catch (e) {
        $('st2-summary-line').textContent = sw('unavailable', 'unavailable');
        box.innerHTML = errorHTML(String(e.message || e), 'retry-status');
      }
    };
    $('st2-status').addEventListener('click', (e) => {
      if (e.target.closest('[data-act="retry-status"]')) loadStatus();
    });

    const download = async (url, name) => {
      const r = await fetchChecked(url, { headers: authHeader() });
      const blob = await r.blob();
      const a = document.createElement('a');
      a.href = URL.createObjectURL(blob);
      a.download = name;
      a.click();
      URL.revokeObjectURL(a.href);
    };

    $('st2-dl-redacted').addEventListener('click', async (e) => {
      const btn = e.currentTarget;
      btn.disabled = true;
      try { await download('/v1/backup/export', 'omniroute-backup-redacted.json'); msg('ok', sw('exportDownloaded', 'export downloaded')); }
      catch (err) { msg('err', String(err.message || err)); }
      finally { btn.disabled = false; }
    });
    $('st2-dl-full').addEventListener('click', async (e) => {
      if (!(await confirmAction(sw('exportFull', 'Download full (includes secrets)'), sw('confirmFullExport', 'This file contains every provider credential and the dashboard password. Store it accordingly?'), sw('download', 'Download')))) return;
      const btn = e.currentTarget;
      btn.disabled = true;
      try { await download('/v1/backup/export?full=1', 'omniroute-backup-full.json'); msg('ok', sw('exportDownloaded', 'export downloaded')); }
      catch (err) { msg('err', String(err.message || err)); }
      finally { btn.disabled = false; }
    });

    // ── import / restore ──
    let pending = null; // { name, text, value }
    const clearRestore = () => {
      pending = null;
      const s = $('st2-summary');
      const a = $('st2-actions');
      const f = $('st2-file');
      if (s) s.innerHTML = '';
      if (a) a.hidden = true;
      if (f) f.value = '';
    };

    const showSummary = (name, text, value) => {
      pending = { name, text, value };
      $('st2-restart').hidden = true;
      $('st2-actions').hidden = false;
      try {
        const j = JSON.parse(text);
        const docs = arr(obj(j).documents).map(obj);
        const present = docs.filter((d) => d.present);
        const absent = docs.length - present.length;
        const facts = [
          fmtWhen(j.created_at_ms || 0),
          j.format_version ? 'format v' + j.format_version : '',
          j.app_version ? 'app ' + j.app_version : '',
          `${present.length} ${cw('documents', 'documents')}${absent ? ` (${absent} absent)` : ''}`,
          j.total_bytes != null ? fmtBytes(j.total_bytes) : '',
        ].filter(Boolean);
        $('st2-summary').innerHTML = `
          <div><b>${esc(name)}</b> <span class="muted small">${esc(facts.join(' · '))}</span></div>
          <div class="small muted st-summary-mode">
            ${esc(sw('importSummaryMode', 'mode'))}: <span class="ui-chip${j.mode === 'redacted' ? ' warn' : ''}">${esc(j.mode)}</span>${j.mode === 'redacted' ? ' — redacted, will be refused unless allowed' : ''}
          </div>
          <ul class="small st-doc-list">
            ${docs.map((d) => `<li>${esc(d.name)} ${d.present ? esc(fmtBytes(d.bytes)) : '— absent'}</li>`).join('')}
          </ul>`;
      } catch {
        $('st2-summary').innerHTML = `<b>${esc(name)}</b>`;
      }
    };

    $('st2-file').addEventListener('change', async () => {
      const f = $('st2-file').files[0];
      if (!f) return;
      const text = await f.text();
      clearRestore();
      if ($('st2-result')) $('st2-result').innerHTML = '';
      $('st2-summary').innerHTML = loadingHTML(sw('inspecting', 'Inspecting backup file'));
      try {
        const r = await fetchChecked('/v1/backup/inspect', {
          method: 'POST', headers: { ...authHeader(), 'content-type': 'application/json' }, body: text,
        });
        const j = await r.json();
        showSummary(f.name, JSON.stringify(j), text);
      } catch (e) {
        $('st2-summary').innerHTML = `<span class="s-err">${esc(String(e.message || e))}</span>`;
        $('st2-actions').hidden = true;
      }
    });

    const doRestore = async (dry, btn) => {
      if (!pending) return;
      if (btn) btn.disabled = true;
      try {
        const r = await fetchChecked('/v1/backup/restore?dry_run=' + (dry ? '1' : '0') + '&allow_redacted=' + (allowRedacted ? '1' : '0'), {
          method: 'POST', headers: { ...authHeader(), 'content-type': 'application/json' }, body: pending.value,
        });
        const j = await r.json().catch(() => ({}));
        showBackupResult(dry ? sw('dryRunResult', 'Restore preview') : sw('restoreResult', 'Restore report'), j, dry);
        if (dry) {
          msg('ok', `${sw('dryRunOk', 'preview — nothing was written')}${obj(j).documents != null ? ` · ${obj(j).documents} ${cw('documents', 'documents')}` : ''}${obj(j).would_restore ? ` · ${obj(j).would_restore}` : ''}`);
          return;
        }
        $('st2-restart').hidden = false;
        $('st2-actions').hidden = true;
        clearRestore();
        msg('ok', `${sw('restored', 'restored — restart to apply')} · ${reportSummary(j)}`);
        await loadSnapshots();
        await loadStatus();
      } catch (e) {
        msg('err', String(e.message || e));
      } finally {
        if (btn && btn.isConnected) btn.disabled = false;
      }
    };
    $('st2-dry').addEventListener('click', (e) => doRestore(true, e.currentTarget));
    $('st2-apply').addEventListener('click', async (e) => {
      if (!pending) return;
      const redacted = !allowRedacted && /redacted/i.test(pending.text || '');
      const text = redacted
        ? sw('confirmRedactedRestore', 'This backup is redacted. Restoring it will write placeholders over live credentials. Continue?')
        : sw('confirmRestore', 'Restore this backup over the live documents? This rewrites current state.');
      if (!(await confirmAction(sw('importConfirm', 'Restore now'), text, sw('importConfirm', 'Restore now')))) return;
      doRestore(false, e.currentTarget);
    });
    $('st2-cancel').addEventListener('click', clearRestore);

    // ── stop ──
    $('st2-quit').addEventListener('click', async (e) => {
      if (!(await confirmAction(sw('stop', 'Stop service'), sw('confirmStop', 'Stop this gateway? The service will exit.'), sw('stop', 'Stop service')))) return;
      const btn = e.currentTarget;
      btn.disabled = true;
      try {
        const r = await api('/v1/admin/service/stop', { method: 'POST' });
        msg('ok', sw('stopped', 'stopping…'));
        if (r && r.restart_required) $('st2-restart').hidden = false;
      } catch (err) {
        msg('err', String(err.message || err));
        btn.disabled = false;
      }
    });

    // Creating a snapshot was API-only, so the page could list and restore
    // snapshots but never make one. Redacted by default, matching the export
    // section: a redacted restore is refused unless the operator opts in.
    $('st2-snap-create').addEventListener('click', async () => {
      const btn = $('st2-snap-create');
      btn.disabled = true;
      try {
        const snap = obj(await apiDetailed('/v1/backup', { method: 'PUT' }));
        const facts = [
          snap.mode || '',
          snap.documents != null ? `${snap.documents} ${cw('documents', 'documents')}` : '',
          snap.bytes != null ? fmtBytes(snap.bytes) : '',
          snap.app_version ? 'app ' + snap.app_version : '',
          snap.created_at_ms ? fmtWhen(snap.created_at_ms) : '',
        ].filter(Boolean);
        msg('ok', sw('snapshotCreated', 'snapshot created') + (facts.length ? ' — ' + facts.join(' · ') : ''));
        await loadSnapshots();
        await loadStatus();
      } catch (e) {
        msg('err', String(e.message || e));
      } finally {
        btn.disabled = false;
      }
    });
    $('st2-snap-refresh').addEventListener('click', async () => { await loadSnapshots(); await loadStatus(); });
    await loadSnapshots();
    await loadStatus();
  },
};
// The nav entry for this page is `{ id: 'settings-storage', p: 'backup' }` and its
// path is /dashboard/backup, but the page object above is registered as `storage`.
// Without this alias setPage('backup') finds no PAGES entry and returns before
// rendering, so the sidebar row and the deep link both land on a blank page.
PAGES.backup = Object.assign({}, PAGES.storage, { title: 'Settings · Backup & Restore' });

// ── Analytics: combo health ──
PAGES.combohealth = {
  title: 'Combo Health',
  body: () => {
    const aw = (k, fb) => T('analytics.' + k) || fb;
    const prim = window.uiPrimitives;
    return `
    <div class="ch-page">
    <div class="section-title">
      <h2 style="margin:0">${esc(T('sidebar.analyticsComboHealth') || aw('comboHealthTitle', 'Combo Health'))}</h2>
      <span class="muted small" id="ch-summary" role="status" aria-live="polite">—</span>
    </div>
    <p class="muted small ch-intro">${esc(aw('comboHealthSubtitle', 'Success rate and latency per routing chain, from the durable request history'))}</p>
    <div class="ch-toolbar" role="toolbar" aria-label="${esc(aw('comboHealthTitle', 'Combo Health'))}">
      <label for="ch-select">${esc(aw('comboHealthSelect', 'combo'))}</label>
      <select id="ch-select" disabled></select>
      <span id="ch-hint" class="muted small">${esc(aw('comboHealthSelectHint', 'pick a combo to break its traffic down'))}</span>
      <button type="button" class="ui-btn primary" id="ch-refresh">${esc(T('common.refresh') || 'Refresh')}</button>
    </div>
    <div id="ch-state">${prim ? prim.stateLoading('Loading combo health') : ''}</div>
    <div id="ch-content" hidden>
      <section class="section-card ch-card" aria-labelledby="ch-overview-h">
        <h3 id="ch-overview-h">${esc(aw('comboHealthOverview', 'All combos'))}</h3>
        <div class="ch-tbl-wrap" tabindex="0" role="region" aria-label="${esc(aw('comboHealthOverview', 'All combos'))}">
        <table class="ui-tbl"><caption class="ch-caption">${esc(aw('comboHealthSubtitle', 'Success rate and latency per routing chain, from the durable request history'))}</caption>
        <thead><tr><th scope="col">${esc(aw('comboHealthCombo', 'combo'))}</th><th scope="col">${esc(aw('comboHealthStrategy', 'strategy'))}</th><th scope="col">${esc(aw('comboHealthMembers', 'members'))}</th><th scope="col" class="num">${esc(aw('comboHealthRequests', 'requests'))}</th><th scope="col" class="num">${esc(aw('comboHealthErrors', 'errors'))}</th><th scope="col" class="num">${esc(aw('comboHealthSuccess', 'success'))}</th><th scope="col" class="num">${esc(aw('comboHealthAvgMs', 'avg ms'))}</th></tr></thead>
        <tbody id="ch-rows"></tbody></table>
        </div>
      </section>
      <div id="ch-detail" hidden>
        <section class="section-card ch-card" aria-labelledby="ch-detail-h">
          <h3 id="ch-detail-h"></h3>
          <dl class="metric-grid ch-grid" id="ch-cards"></dl>
        </section>
        <div id="ch-status"></div>
        <div id="ch-bymodel"></div>
        <div id="ch-recent"></div>
      </div>
    </div>
    </div>`;
  },
  after: async () => {
    const aw = (k, fb) => T('analytics.' + k) || fb;
    const lw = (k, fb) => T('logs.' + k) || fb;
    const cw = (k, fb) => T('common.' + k) || fb;
    const prim = window.uiPrimitives;
    const num = (v) => (Number.isFinite(+v) ? +v : 0);
    let combos = [];
    let renderGen = 0;

    const tblWrap = (label, head, rows) => `
      <div class="ch-tbl-wrap" tabindex="0" role="region" aria-label="${esc(label)}">
      <table class="ui-tbl"><caption class="ch-caption">${esc(label)}</caption>
      <thead><tr>${head}</tr></thead><tbody>${rows}</tbody></table></div>`;
    const th = (label, numeric) => `<th scope="col"${numeric ? ' class="num"' : ''}>${esc(label)}</th>`;

    async function render(name) {
      const mine = ++renderGen;
      const combo = combos.find((c) => c.combo === name);
      if (!combo || !$('ch-detail')) return;
      $('ch-detail').hidden = false;
      $('ch-hint').textContent = '';
      $('ch-detail-h').textContent = combo.combo;
      $('ch-rows').querySelectorAll('[data-ch-pick]').forEach((b) => {
        const active = b.dataset.chPick === name;
        b.toggleAttribute('aria-current', active);
        if (active) b.setAttribute('aria-current', 'true');
        b.closest('tr').classList.toggle('ch-selected', active);
      });

      const reachable = combo.members_available == null ? null : combo.members_available;
      const status = arr(combo.model_status).map(obj);
      const nReach = reachable == null ? status.filter((m) => m.reachable).length : reachable;
      const kpis = [
        [num(combo.requests), aw('comboHealthTotalRequests', 'combo requests')],
        [arr(combo.by_model).length || arr(combo.resolved).length || arr(combo.members).length, aw('comboHealthRoutedModels', 'routed models')],
        [`${nReach}/${status.length || nReach}`, aw('comboHealthMembersAvailable', 'reachable models')],
        [num(combo.errors), aw('comboHealthErrors', 'errors')],
        [pctLabel(combo.success_rate), aw('comboHealthSuccess', 'success')],
        [`${num(combo.avg_latency_ms)}ms`, aw('comboHealthAvgMs', 'avg ms')],
      ];
      $('ch-cards').innerHTML = kpis.map(([v, l]) =>
        `<div><dt class="muted small">${esc(l)}</dt><dd class="ch-kpi">${esc(String(v))}</dd></div>`).join('')
        + (arr(combo.resolved).length
          ? `<div><dt class="muted small">${esc(aw('comboHealthResolved', 'resolved chain'))}</dt><dd class="muted small">${esc(arr(combo.resolved).join(' → '))}</dd></div>` : '')
        + (combo.sampled != null
          ? `<div><dt class="muted small">${esc(aw('comboHealthSampled', 'sampled requests'))}</dt><dd class="ch-kpi">${compactNum(combo.sampled)}</dd></div>` : '');

      // model state — the answer to "can this combo still land anywhere"
      $('ch-status').innerHTML = status.length ? `
        <section class="section-card ch-card" aria-labelledby="ch-status-h">
        <h3 id="ch-status-h">${esc(aw('comboHealthModelStatus', 'model status'))}</h3>
        ${tblWrap(aw('comboHealthModelStatus', 'model status'),
          th(aw('comboHealthModel', 'model')) + th(aw('comboHealthState', 'state')) + th(aw('comboHealthRemaining', 'retry in')),
          status.map((m) => {
            const cls = m.state === 'available' ? 's-ok' : m.state === 'cooldown' ? 'badge' : 's-err';
            const rm = m.remaining_ms > 0 ? Math.ceil(m.remaining_ms / 1000) + 's' : '—';
            return `<tr><td>${esc(m.model)}</td><td><span class="${cls}">${esc(m.state)}</span></td><td class="muted small">${rm}</td></tr>`;
          }).join(''))}
        </section>` : '';

      const byModel = arr(combo.by_model).map(obj);
      const maxN = Math.max(1, ...byModel.map((m) => num(m.requests)));
      $('ch-bymodel').innerHTML = byModel.length ? `
        <section class="section-card ch-card" aria-labelledby="ch-bymodel-h">
        <h3 id="ch-bymodel-h">${esc(aw('comboHealthByModel', 'requests by routed model'))}</h3>
        ${tblWrap(aw('comboHealthByModel', 'requests by routed model'),
          th(aw('comboHealthModel', 'model')) + th(aw('comboHealthRequests', 'requests'), 1) + th(aw('comboHealthErrors', 'errors'), 1) + th(aw('comboHealthAvgMs', 'avg ms'), 1),
          byModel.map((m) => `<tr>
            <td>${esc(m.model)}</td>
            <td class="num">${num(m.requests)}<span class="ch-bar" aria-hidden="true"><span style="width:${Math.round((num(m.requests) / maxN) * 100)}%"></span></span></td>
            <td class="num ${num(m.errors) ? 's-err' : ''}">${num(m.errors)}</td>
            <td class="num">${num(m.avg_latency_ms)}</td></tr>`).join(''))}
        </section>` : '';

      // recent requests for exactly this combo
      let recent = [];
      try {
        // Narrow by combo on the server: taking the newest rows gateway-wide
        // and filtering in the browser let unrelated traffic push this combo's
        // rows out of the window, so a combo with traffic read "no requests
        // recorded yet" while its own KPIs counted them.
        const logs = (await readLogs({ limit: 200, qs: 'combo=' + encodeURIComponent(name) })).logs;
        recent = logs.filter((l) => l.combo === name);
      } catch { recent = []; }
      if (mine !== renderGen || !$('ch-recent')) return; // a newer selection superseded this one
      const recentLabel = aw('comboHealthRecentLog', 'recent requests');
      $('ch-recent').innerHTML = `
        <section class="section-card ch-card" aria-labelledby="ch-recent-h">
        <h3 id="ch-recent-h">${esc(recentLabel)}</h3>
        ${recent.length ? tblWrap(recentLabel,
          th(lw('time', 'time')) + th(lw('model', 'model')) + th(lw('provider', 'provider')) +
          th(lw('account', 'account')) + th(aw('comboHealthRequester', 'requester')) +
          th(cw('status', 'status')) + th(T('health.latency') || 'ms', 1) + th(T('cache.tokensSaved') || 'saved', 1),
          recent.map((l) => `<tr><td>${new Date(l.ts_ms).toLocaleTimeString()}</td>
            <td>${esc(l.routed_model || l.model)}</td><td>${esc(l.provider || '-')}</td>
            <td title="${esc(l.account || '')}">${esc(l.account || '-')}</td>
            <td title="${esc(l.requester || '')}">${esc(l.requester || '-')}</td>
            <td>${statusBadge(l.status)}</td><td class="num">${num(l.latency_ms)}</td><td class="num">${num(l.tokens_saved)}</td></tr>`).join(''))
        : (prim ? prim.stateEmpty('inbox', T('requestLogger.noLogs', 'no requests recorded yet')) : `<p class="muted small">${esc(T('requestLogger.noLogs', 'no requests recorded yet'))}</p>`)}
        </section>`;
    }

    async function load() {
      const state = $('ch-state');
      if (!state) return;
      state.innerHTML = prim ? prim.stateLoading('Loading combo health') : '';
      $('ch-content').hidden = true;
      let v;
      try {
        v = await api('/v1/combo-health');
      } catch (e) {
        if (!$('ch-state')) return;
        state.innerHTML = prim
          ? prim.stateError('Could not load combo health. ' + (e && e.message ? e.message : ''), 'id="ch-retry"')
          : '';
        const retry = $('ch-retry');
        if (retry) retry.addEventListener('click', load);
        $('ch-summary').textContent = '—';
        return;
      }
      if (!$('ch-state')) return;
      combos = arr(obj(v).combos).map(obj);
      const sel = $('ch-select');
      sel.innerHTML = combos.map((c) => `<option value="${esc(c.combo)}">${esc(c.combo)}</option>`).join('');
      sel.disabled = !combos.length;
      $('ch-summary').textContent = combos.length
        ? `${combos.length} ${aw('comboHealthCombo', 'combo')}${combos.length === 1 ? '' : 's'} · ${compactNum(combos.reduce((a, c) => a + num(c.requests), 0))} ${aw('comboHealthRequests', 'requests')}`
        : '—';
      if (!combos.length) {
        state.innerHTML = prim
          ? prim.stateEmpty('monitor_heart', T('combos.noCombosYet', 'no combos configured'))
          : `<p class="muted small">${esc(T('combos.noCombosYet', 'no combos configured'))}</p>`;
        return;
      }
      state.innerHTML = '';
      $('ch-content').hidden = false;
      $('ch-rows').innerHTML = combos.map((c) => `<tr>
          <td><button type="button" class="ch-pick" data-ch-pick="${esc(c.combo)}" aria-label="${esc(c.combo)} — ${esc(aw('comboHealthSelectHint', 'pick a combo to break its traffic down'))}">${esc(c.combo)}</button></td>
          <td><span class="badge">${esc(c.strategy)}</span></td>
          <td class="muted small">${esc(arr(c.members).join(' → '))}</td>
          <td class="num">${num(c.requests)}</td><td class="num ${num(c.errors) ? 's-err' : ''}">${num(c.errors)}</td>
          <td class="num ${num(c.success_rate) >= 99 ? 's-ok' : num(c.success_rate) > 0 ? '' : 'muted'}">${pctLabel(c.success_rate)}</td>
          <td class="num">${num(c.avg_latency_ms)}</td></tr>`).join('');
      $('ch-rows').querySelectorAll('[data-ch-pick]').forEach((b) => b.addEventListener('click', () => {
        sel.value = b.dataset.chPick;
        render(sel.value);
      }));
      render(sel.value || combos[0].combo);
    }

    $('ch-select').addEventListener('change', (e) => render(e.target.value));
    $('ch-refresh').addEventListener('click', load);
    await load();
  },
};

// ── Analytics: utilization (rate-limit windows) ──
PAGES.utilization = {
  title: 'Utilization',
  body: () => {
    const aw = (k, fb) => T('analytics.' + k) || fb;
    return `
    <h1>${esc(T('sidebar.analyticsUtilization') || aw('utilization', 'Utilization'))}</h1>
    <p class="muted small">${esc(aw('utilizationSubtitle', 'Per-provider rate-limit window usage and concurrency'))}</p>
    <div class="ch-tbl-wrap" tabindex="0" role="region" aria-label="${esc(aw('utilization', 'Utilization'))}"><table class="ui-tbl"><thead><tr><th scope="col">${esc(T('logs.provider') || 'provider')}</th><th scope="col" class="num">${esc(aw('utilizationWindowHits', 'window hits'))}</th><th scope="col" class="num">${esc(aw('utilizationBudget', 'budget / min'))}</th><th scope="col">${esc(aw('utilizationUsed', 'used'))}</th><th scope="col" class="num">${esc(aw('utilizationInFlight', 'in-flight'))}</th><th scope="col" class="num">${esc(T('providers.cooldown') || 'cooldown')}</th></tr></thead><tbody id="ut-rows"></tbody></table></div>
    <p class="muted small" id="ut-note"></p>`;
  },
  after: async () => {
    const rowsEl = $('ut-rows'); if (!rowsEl) return;
    let v;
    try { v = obj(await api('/v1/quotas')); }
    catch (e) {
      rowsEl.innerHTML = `<tr><td colspan="6" class="s-err">${esc(T('common.unavailable') || 'unavailable')} — ${esc(e && e.message || '')}</td></tr>`;
      return;
    }
    const quotas = arr(v.quotas).map(obj).sort((a, b) =>
      ((b.rpmBudget ? b.rpmWindowHits / b.rpmBudget : 0) - (a.rpmBudget ? a.rpmWindowHits / a.rpmBudget : 0)));
    rowsEl.innerHTML = quotas.length ? quotas.map((q) => {
      const pct = q.rpmBudget ? Math.min(100, Math.round((q.rpmWindowHits / q.rpmBudget) * 100)) : 0;
      return `<tr><td>${esc(q.provider)}</td><td class="num" title="${q.rpmWindowHits}">${compactNum(q.rpmWindowHits)}</td><td class="num" title="${q.rpmBudget}">${compactNum(q.rpmBudget)}</td>
        <td><div style="background:var(--color-bg-alt);border-radius:4px;height:7px;width:130px;display:inline-block;vertical-align:middle" role="img" aria-label="${pct}% of budget used">
          <div style="height:7px;border-radius:4px;width:${pct}%;background:${pct > 80 ? 'var(--bad)' : 'var(--color-accent)'}"></div></div>
        <span class="muted small"> ${pct}%</span></td>
        <td class="num">${compactNum(q.concurrent)}</td>
        <td class="num">${q.cooldownMs > 0 ? `<span class="s-err">${Math.ceil(q.cooldownMs / 1000)}s</span>` : '—'}</td></tr>`;
    }).join('') : `<tr><td colspan="6" class="muted small">${esc(T('usage.noDataYet', 'no requests recorded yet'))}</td></tr>`;
    const note = $('ut-note');
    if (note) note.textContent = quotas.length
      ? `${quotas.length} providers · ${compactNum(quotas.reduce((a, q) => a + (q.concurrent || 0), 0))} in-flight now · sorted by budget used`
      : '';
  },
};

// ── Analytics: compression savings ──
PAGES.compressionstats = {
  title: 'Compression Analytics',
  body: () => {
    const aw = (k, fb) => T('analytics.' + k) || fb;
    return `
    <h1>${esc(T('sidebar.analyticsCompression') || aw('compressionAnalyticsTitle', 'Compression'))}</h1>
    <p class="muted small">${esc(aw('compressionSubtitle', 'Tokens saved by the compression engines over the request ring'))}</p>
    <div class="cards" id="cs-cards"></div>
    <table><thead><tr><th>${esc(aw('compressionEngineCol', 'model'))}</th><th>${esc(aw('compressionAnalyticsTotalRequests', 'requests'))}</th><th>${esc(aw('compressionSaved', 'saved'))}</th></tr></thead><tbody id="cs-rows"></tbody></table>`;
  },
  after: async () => {
    const aw = (k, fb) => T('analytics.' + k) || fb;
    const logs = (await readLogs({ limit: 500 })).logs;
    const compressed = logs.filter((l) => l.compressed);
    const saved = logs.reduce((a, l) => a + (l.tokens_saved || 0), 0);
    const cfg = obj(await api('/v1/compression').catch(() => null));
    $('cs-cards').innerHTML = [
      [compressed.length, aw('compressionRequestsWith', 'requests with compression')],
      [logs.length, aw('compressionSampled', 'requests sampled')],
      [compactNum(saved), aw('compressionSaved', 'tokens saved')],
      [compressed.length ? compactNum(Math.round(saved / compressed.length)) : '—', aw('compressionAvgSaved', 'avg saved / request')],
      [logs.length ? Math.round((compressed.length / logs.length) * 100) + '%' : '—', aw('compressionShare', 'requests compressed')],
      [cfg.default_mode || '—', aw('compressionCurrentEngine', 'current default engine')],
    ].map(([n, l]) => `<div class="card"><div class="n">${esc(String(n))}</div><div class="l">${esc(l)}</div></div>`).join('');
    const byModel = {};
    compressed.forEach((l) => { const m = l.routed_model || l.model || '(unknown)';
      byModel[m] = byModel[m] || { n: 0, saved: 0 }; byModel[m].n += 1; byModel[m].saved += l.tokens_saved || 0; });
    $('cs-rows').innerHTML = compressed.length
      ? Object.entries(byModel).sort((a, b) => b[1].saved - a[1].saved)
          .map(([m, v]) => `<tr><td>${esc(m)}</td><td title="${v.n}">${compactNum(v.n)}</td><td title="${v.saved}">${compactNum(v.saved)}</td></tr>`).join('')
      : `<tr><td colspan="3" class="muted small">${esc(aw('compressionNoCompressed', 'no compressed requests yet'))}</td></tr>`;
  },
};

// ── Analytics: provider stats (backend aggregates) ──
PAGES.providerstats = {
  title: 'Provider Stats',
  body: () => {
    const pw = (k, fb) => T('providerStats.' + k) || fb;
    const aw2 = (k, fb) => T('analytics.' + k) || fb;
    return `
    <h1>${esc(T('sidebar.providerStats') || 'Provider Stats')}</h1>
    <p class="muted small">${esc(pw('subtitle', 'Latency, errors and tokens per provider, from the durable request history'))}</p>
    <table><thead><tr><th>${esc(pw('provider', 'provider'))}</th><th>${esc(pw('format', 'format'))}</th><th>${esc(pw('requests', 'requests'))}</th><th>${esc(T('common.errors') || pw('success', 'errors'))}</th><th>${esc(pw('rate', 'success'))}</th><th>${esc(pw('avgLatency', 'avg ms'))}</th><th>${esc(pw('tokensIn', 'tokens in'))} / ${esc(pw('tokensOut', 'out'))}</th><th class="num">${esc(aw2('utilizationInFlight', 'in-flight'))}</th><th>${esc(T('providers.cooldown') || 'cooldown')}</th></tr></thead><tbody id="ps-rows"></tbody></table>
    <p class="muted small" id="ps-note"></p>`;
  },
  after: async () => {
    const v = obj(await api('/v1/stats/providers').catch(() => null));
    const providers = arr(v.providers).map(obj);
    $('ps-rows').innerHTML = providers.length
      ? providers.map((p) => `<tr>
          <td>${esc(p.provider)}${p.has_key ? '' : ` <span class="badge">${esc(T('common.noKey', 'no key'))}</span>`}</td>
          <td class="muted small">${esc(p.format)}</td><td title="${p.requests}">${compactNum(p.requests)}</td>
          <td class="num ${p.errors ? 's-err' : ''}" title="${p.errors}">${compactNum(p.errors)}</td>
          <td class="${p.success_rate >= 99 ? 's-ok' : ''}">${pctLabel(p.success_rate)}</td>
          <td class="num" title="${p.avg_latency_ms}ms">${compactNum(p.avg_latency_ms)}ms</td>
          <td class="muted small" title="${p.prompt_tokens} / ${p.completion_tokens}">${compactNum(p.prompt_tokens)} / ${compactNum(p.completion_tokens)}</td>
          <td class="num">${compactNum(p.in_flight)}</td>
          <td class="num">${p.cooldown_ms > 0 ? `<span class="s-err">${Math.ceil(p.cooldown_ms / 1000)}s</span>` : '—'}</td></tr>`).join('')
      : `<tr><td colspan="9" class="muted small">${esc(T('providerStats.noProviderData', 'no requests recorded yet'))}</td></tr>`;
    const note = $('ps-note');
    if (note) note.textContent = providers.length
      ? `${providers.length} providers${v.sampled != null ? ` · ${compactNum(v.sampled)} sampled requests` : ''} · ${compactNum(providers.reduce((a, p) => a + (p.in_flight || 0), 0))} in-flight now`
      : '';
  },
};

// ── Analytics: free tiers (parity: /dashboard/free-tiers) ──
PAGES.freetiers = {
  title: 'Free tiers',
  body: () => {
    const pw = (k, fb) => T('providers.' + k) || fb;
    const cw = (k, fb) => T('common.' + k) || fb;
    return `
    <h1>${esc(T('sidebar.costsFreeTiers') || 'Free tiers')}</h1>
    <p class="muted small">${esc(pw('freeAggregated', 'Providers with a free tier, from the gateway catalog — connected ones first'))}</p>
    <div class="filter-card"><div class="filter-row">
      <div class="search-wrap"><span class="material-symbols-outlined">search</span>
        <input type="search" id="ft-q" placeholder="${esc(pw('searchProviders', 'Search free providers'))}" autocomplete="off"></div>
      <div class="chip-row" id="ft-cats" style="margin-top:0"></div>
    </div></div>
    <div id="ft-summary" class="muted small" style="margin:10px 0"></div>
    <div id="ft-grid" class="card-grid4"><span class="muted">${esc(cw('loading', 'loading…'))}</span></div>
    <section class="section-card" aria-labelledby="ft-disc-h" style="margin-top:18px">
      <div style="display:flex;align-items:center;gap:10px;flex-wrap:wrap">
        <h2 id="ft-disc-h" style="margin:0">${esc(pw('discoveredCandidates', 'Discovered candidates'))}</h2>
        <span class="muted small" id="ft-disc-summary" role="status" aria-live="polite">—</span>
        <span style="margin-left:auto">
          <button type="button" class="ui-btn ghost" id="ft-disc-refresh" aria-label="${esc(pw('refreshDiscovery', 'Refresh discovered candidates from catalogs'))}"><span class="material-symbols-outlined" aria-hidden="true">refresh</span> ${esc(cw('refresh', 'Refresh'))}</button>
        </span>
      </div>
      <p class="muted small">${esc(pw('discoveredNote', 'Free providers found in external catalogs. Candidates only — never auto-enabled; probe one, then create a provider connection to use it. Refresh re-pulls the catalogs.'))}</p>
      <div id="ft-disc-note" aria-live="polite"></div>
      <div id="ft-disc"><span class="muted">${esc(cw('loading', 'loading…'))}</span></div>
    </section>`;
  },
  after: async () => {
    const pw = (k, fb) => T('providers.' + k) || fb;
    const cw = (k, fb) => T('common.' + k) || fb;

    // ── discovered candidates (/v1/discovery/candidates + /probe) ──
    // Independent of the catalog grid above: a discovery failure must not
    // blank the free-tiers page, and vice versa.
    const prim = window.uiPrimitives || {};
    const discBox = $('ft-disc');
    let candidates = [];
    let discMeta = {};
    let discBusy = false;
    const discLoading = (label) => (prim.stateLoading ? prim.stateLoading(label) : `<div class="na-note" role="status">${esc(label)}</div>`);
    const discEmpty = (text) => (prim.stateEmpty ? prim.stateEmpty('travel_explore', text) : `<div class="na-note">${esc(text)}</div>`);
    const discError = (text) => (prim.stateError
      ? prim.stateError(text, 'data-disc-retry="1"')
      : `<div class="na-note" role="alert">${esc(text)} <button type="button" class="ui-btn ghost" data-disc-retry="1">Retry</button></div>`);
    const fmtWhenDisc = (ms) => {
      const n = Number(ms);
      return Number.isFinite(n) && n > 0 ? new Date(n).toLocaleString() : '';
    };
    const chip = (text, tone) => `<span class="ui-chip${tone ? ' ' + tone : ''}">${esc(text)}</span>`;
    // Link labels show the host only (paths/IPs stay out of the rendered
    // text); the href itself is the catalog URL, http(s)-checked.
    const hostLabel = (url) => {
      try {
        const h = new URL(url).hostname;
        return /^(?:\d{1,3}\.){3}\d{1,3}$/.test(h) ? '•••.•••.•••.•••' : h;
      } catch { return ''; }
    };
    const extLink = (url, label) => {
      const href = safeHttpUrl(url);
      return href ? `<a class="mini" href="${esc(href)}" target="_blank" rel="noreferrer" aria-label="${esc(label)} (${esc(hostLabel(href))})">${esc(label)}</a>` : '';
    };
    const quotaText = (q) => {
      const o = obj(q);
      const parts = [
        ['rpm', 'req/min'], ['rpd', 'req/day'], ['tpm', 'tok/min'],
        ['tpd', 'tok/day'], ['monthly_token_budget', 'tok/month'],
      ].filter(([k]) => o[k] != null && Number.isFinite(Number(o[k])))
        .map(([k, unit]) => `${Number(o[k]).toLocaleString('en-US')} ${unit}`);
      return parts.length ? parts.join(' · ') : '—';
    };
    const verdictTone = (v) => (v === 'free' ? 'ok' : v === 'paid_or_invalid' ? 'err' : 'warn');

    const drawDiscovery = () => {
      if (!discBox || $('ft-disc') !== discBox) return;
      const summary = $('ft-disc-summary');
      if (summary) {
        summary.textContent = `${discMeta.total ?? candidates.length} candidates · ${discMeta.auto_free_eligible ?? candidates.filter((c) => c.auto_free_eligible).length} auto-free eligible`;
      }
      const note = $('ft-disc-note');
      if (note) {
        note.innerHTML = discMeta.refresh_error
          ? `<div class="ui-error" role="alert">${esc(pw('discoveryRefreshFailed', 'Catalog refresh failed — showing the last saved list.'))} ${esc(scrubDetail(discMeta.refresh_error))}</div>`
          : (discMeta.refreshed ? `<p class="muted small" role="status">${esc(pw('discoveryRefreshed', 'Catalogs refreshed.'))}</p>` : '');
      }
      if (!candidates.length) {
        discBox.innerHTML = discEmpty(pw('noCandidates', 'No discovered candidates yet — Refresh pulls the external catalogs.'));
        return;
      }
      const rows = candidates.map((c, i) => {
        const guard = obj(c.guard);
        const reasons = arr(guard.reasons).map(String).filter(Boolean);
        const probe = obj(c.last_probe);
        const models = arr(c.models).map(String).filter(Boolean);
        const sources = arr(c.sources).map(String).filter(Boolean);
        const verifiedBits = [
          c.verified_by ? `verified: ${c.verified_by}` : '',
          fmtWhenDisc(c.verified_at_ms),
          c.catalog_verified_at ? `catalog: ${c.catalog_verified_at}` : '',
        ].filter(Boolean);
        return `<tr>
          <th scope="row"><b>${esc(c.name || c.id)}</b> ${chip(c.category || '—', 'accent')}
            ${c.offering ? `<div class="muted small">${esc(c.offering)}</div>` : ''}
            ${c.limits ? `<div class="muted small">${esc(c.limits)}</div>` : ''}
            ${verifiedBits.length ? `<div class="muted small">${esc(verifiedBits.join(' · '))}</div>` : ''}
          </th>
          <td>${guard.blocked ? chip('guard blocked', 'err') : chip('guard clear', 'ok')}
            ${reasons.length ? `<div class="small">${reasons.map((r) => esc(r)).join('<br>')}</div>` : ''}</td>
          <td><div class="small">trains on data: ${c.trains_on_data == null ? chip('unknown', 'warn') : c.trains_on_data ? chip('yes', 'err') : chip('no', 'ok')}</div>
            <div class="small">card required: ${c.card_required ? chip('yes', 'warn') : chip('no', 'ok')}</div></td>
          <td class="small">${esc(quotaText(c.quota))}</td>
          <td class="small">${models.length
            ? `<details><summary aria-label="${esc(models.length + ' models for ' + (c.name || c.id))}">${models.length} ${esc(cw('models', 'models'))}</summary><ul class="st-doc-list">${models.slice(0, 12).map((m) => `<li>${esc(m)}</li>`).join('')}${models.length > 12 ? `<li class="muted">+${models.length - 12} more</li>` : ''}</ul></details>`
            : '—'}</td>
          <td><div>${c.auto_free_eligible ? chip('auto-free eligible', 'ok') : chip('not auto-free eligible', '')}</div>
            <div>${c.enabled ? chip('enabled', 'ok') : chip('disabled', '')}</div>
            ${c.source ? `<div class="muted small">source: ${esc(c.source)}${sources.length ? ` (${sources.length})` : ''}</div>` : ''}</td>
          <td class="small">${c.last_probe
            ? `${chip(probe.verdict || 'unknown', verdictTone(probe.verdict))}${probe.status != null ? ` <span class="muted">HTTP ${esc(probe.status)}</span>` : ''}${fmtWhenDisc(probe.at_ms) ? `<div class="muted">${esc(fmtWhenDisc(probe.at_ms))}</div>` : ''}${probe.detail ? `<div class="muted" title="${esc(scrubDetail(probe.detail))}">${esc(scrubDetail(probe.detail).slice(0, 120))}</div>` : ''}`
            : '<span class="muted">not probed</span>'}</td>
          <td><div style="display:flex;gap:6px;flex-wrap:wrap">
            ${extLink(c.key_url, pw('getKey', 'get key'))}
            ${extLink(c.url, pw('siteLabel', 'site'))}
            ${extLink(c.api_base_url, 'API')}
            ${sources.slice(0, 2).map((s, n) => extLink(s, 'source ' + (n + 1))).join('')}
          </div></td>
          <td><button type="button" class="ui-btn ghost" data-disc-probe="${i}" aria-label="${esc(pw('probeCandidate', 'Probe'))} ${esc(c.name || c.id)}">${esc(pw('probe', 'Probe'))}</button></td>
        </tr>`;
      }).join('');
      discBox.innerHTML = `<div class="ui-table-wrap" tabindex="0" role="region" aria-label="${esc(pw('candidatesTable', 'Discovered candidates table, scrollable'))}">
        <table class="ui-tbl"><caption class="sr-only">${esc(pw('discoveredCandidates', 'Discovered candidates'))}</caption>
        <thead><tr>
          <th scope="col">candidate</th><th scope="col">guard</th><th scope="col">data / card</th>
          <th scope="col">quota</th><th scope="col">models</th><th scope="col">eligibility</th>
          <th scope="col">last probe</th><th scope="col">links</th>
          <th scope="col"><span class="sr-only">actions</span></th>
        </tr></thead><tbody>${rows}</tbody></table></div>`;
    };

    const loadDiscovery = async (refresh) => {
      if (discBusy || !discBox) return;
      discBusy = true;
      const btn = $('ft-disc-refresh');
      if (btn) { btn.disabled = true; btn.setAttribute('aria-busy', 'true'); }
      if (!candidates.length) discBox.innerHTML = discLoading(pw('loadingCandidates', 'Loading discovered candidates'));
      else if ($('ft-disc-summary')) $('ft-disc-summary').textContent = pw('refreshingDiscovery', 'Refreshing catalogs…');
      try {
        const j = obj(await apiDetailed('/v1/discovery/candidates' + (refresh ? '?refresh=1' : '')));
        if ($('ft-disc') !== discBox) return;
        candidates = arr(j.candidates).map(obj);
        discMeta = j;
        drawDiscovery();
      } catch (e) {
        if ($('ft-disc') !== discBox) return;
        if ($('ft-disc-summary')) $('ft-disc-summary').textContent = pw('discoveryUnavailable', 'discovery unavailable');
        discBox.innerHTML = discError(`${pw('candidatesFailed', 'Could not load discovered candidates.')} ${e && e.message ? e.message : ''}`);
      } finally {
        discBusy = false;
        const b = $('ft-disc-refresh');
        if (b && $('ft-disc') === discBox) { b.disabled = false; b.removeAttribute('aria-busy'); }
      }
    };

    // Probe dialog: optional write-only API key (password input, cleared
    // before the request is even sent, never stored/logged/echoed) and an
    // optional model. The server records the verdict; it never enables.
    const openProbe = (c) => {
      const models = arr(c.models).map(String).filter(Boolean);
      const body = `
        <p class="muted small">${esc(pw('probeNote', 'Sends one 1-token chat request to this candidate and records whether it answers for free. Probing never enables the candidate.'))}</p>
        <div class="ui-field">
          <label for="ft-probe-model">${esc(pw('probeModel', 'model (optional)'))}</label>
          <input type="text" id="ft-probe-model" list="ft-probe-models" value="${esc(models[0] || '')}" autocomplete="off" aria-describedby="ft-probe-model-help">
          <datalist id="ft-probe-models">${models.map((m) => `<option value="${esc(m)}"></option>`).join('')}</datalist>
          <span class="ui-help" id="ft-probe-model-help">${esc(pw('probeModelHelp', 'Defaults to the first listed model.'))}</span>
        </div>
        <div class="ui-field">
          <label for="ft-probe-key">${esc(pw('probeKey', 'API key (optional)'))}</label>
          <input type="password" id="ft-probe-key" autocomplete="off" aria-describedby="ft-probe-key-help">
          <span class="ui-help" id="ft-probe-key-help">${esc(pw('probeKeyHelp', 'Leave blank to probe unauthenticated. The key is sent only to this candidate (https only), never stored, logged, or shown back.'))}</span>
        </div>
        <div id="ft-probe-result" aria-live="polite"></div>`;
      const foot = `<button type="button" class="ui-btn ghost" data-probe-act="cancel">${esc(cw('cancel', 'Cancel'))}</button>
        <button type="button" class="ui-btn primary" data-probe-act="run">${esc(pw('probe', 'Probe'))}</button>`;
      let rootEl = null;
      let legacyModal = false;
      const clearKey = () => { const k = rootEl && rootEl.querySelector('#ft-probe-key'); if (k) k.value = ''; };
      const close = () => {
        clearKey();
        if (legacyModal) { if ($('modal')) $('modal').style.display = 'none'; }
        else if (prim.closeDialog) prim.closeDialog();
      };
      const mount = (root) => {
        rootEl = root;
        root.querySelector('[data-probe-act="cancel"]').addEventListener('click', close);
        root.querySelector('[data-probe-act="run"]').addEventListener('click', async (e) => {
          const btn = e.currentTarget;
          const keyInput = root.querySelector('#ft-probe-key');
          const modelInput = root.querySelector('#ft-probe-model');
          const result = root.querySelector('#ft-probe-result');
          let key = keyInput.value.trim();
          const model = modelInput.value.trim();
          keyInput.value = '';
          btn.disabled = true;
          result.innerHTML = discLoading(pw('probing', 'Probing candidate'));
          const scrubKey = (s) => scrubDetail(key ? String(s ?? '').split(key).join('••••') : s);
          try {
            const payload = { id: c.id };
            if (key) payload.api_key = key;
            if (model) payload.model = model;
            const j = obj(await apiDetailed('/v1/discovery/probe', {
              method: 'POST',
              headers: { 'content-type': 'application/json' },
              body: JSON.stringify(payload),
            }));
            const probe = obj(j.probe);
            result.innerHTML = `<div class="small" role="status">
              ${chip(probe.verdict || 'unknown', verdictTone(probe.verdict))}
              ${probe.status != null ? `<span class="muted">HTTP ${esc(probe.status)}</span>` : ''}
              <div>${j.auto_free_eligible ? chip('auto-free eligible', 'ok') : chip('not auto-free eligible', '')}
              ${j.cached ? chip('cached verdict', '') : ''}</div>
              ${probe.detail ? `<div class="muted">${esc(scrubKey(probe.detail))}</div>` : ''}
              ${j.note ? `<div class="muted">${esc(scrubKey(j.note))}</div>` : ''}
            </div>`;
            // Reflect the persisted verdict in the table behind the dialog.
            c.last_probe = probe;
            if (typeof j.auto_free_eligible === 'boolean') c.auto_free_eligible = j.auto_free_eligible;
            // Only a definitive verdict sets verified_by=probe server-side;
            // an unknown one must not mask the previous verification.
            if (probe.verdict === 'free' || probe.verdict === 'paid_or_invalid') {
              c.verified_by = 'probe';
              c.verified_at_ms = probe.at_ms || Date.now();
            }
            drawDiscovery();
          } catch (err) {
            result.innerHTML = `<div class="ui-error" role="alert">${esc(pw('probeFailed', 'Probe failed.'))} ${esc(scrubKey(err && err.message ? err.message : err))}</div>`;
          } finally {
            key = '';
            clearKey();
            btn.disabled = false;
          }
        });
      };
      if (prim.openModal) {
        prim.openModal({
          title: `${pw('probe', 'Probe')} — ${c.name || c.id}`,
          body, foot,
          initialFocus: '#ft-probe-model',
          onClose: clearKey,
          mount,
        });
      } else if ($('modal') && $('modal-card')) {
        legacyModal = true;
        // Legacy modal shell (same pattern as the language picker).
        $('modal-card').innerHTML = `<h2 style="text-transform:none;letter-spacing:0;font-size:15px">${esc(pw('probe', 'Probe'))} — ${esc(c.name || c.id)}</h2>${body}<div style="display:flex;gap:8px;justify-content:flex-end;margin-top:12px">${foot}</div>`;
        $('modal').style.display = 'flex';
        mount($('modal-card'));
        const m = $('modal-card').querySelector('#ft-probe-model');
        if (m) m.focus();
      }
    };

    if (discBox) {
      discBox.addEventListener('click', (e) => {
        if (e.target.closest('[data-disc-retry]')) { loadDiscovery(false); return; }
        const b = e.target.closest('[data-disc-probe]');
        if (b && candidates[Number(b.dataset.discProbe)]) openProbe(candidates[Number(b.dataset.discProbe)]);
      });
      const refreshBtn = $('ft-disc-refresh');
      if (refreshBtn) refreshBtn.addEventListener('click', () => loadDiscovery(true));
      loadDiscovery(false);
    }

    const v = await api('/v1/free-tiers').catch(() => ({ summary: {}, tiers: [] }));
    const tiers = arr(obj(v).tiers).map(obj);
    const s = obj(obj(v).summary);
    let cat = 'all';
    const draw = () => {
      const q = ($('ft-q').value || '').toLowerCase().trim();
      const cats = ['all', ...Object.keys(obj(s.byCategory))];
      $('ft-cats').innerHTML = cats.map((c) => {
        const n = c === 'all' ? tiers.length : obj(s.byCategory)[c];
        return `<button class="chip ${c === cat ? 'active' : ''}" data-cat="${esc(c)}">${esc(c)} <b>${n}</b></button>`;
      }).join('');
      $('ft-cats').querySelectorAll('button').forEach((b) => b.addEventListener('click', () => { cat = b.dataset.cat; draw(); }));
      $('ft-summary').textContent = `${s.freeProviders || tiers.length} ${pw('freeTierProviders', 'free-tier providers')} · ${s.connected || 0} ${pw('connected', 'connected')}`;
      const list = tiers.filter((t) => (cat === 'all' || t.category === cat)
        && (!q || ((t.name || '') + ' ' + t.provider).toLowerCase().includes(q)));
      $('ft-grid').innerHTML = list.length ? list.map((t) => `
        <div class="pcard2 ${t.connected ? 'connected' : ''}">
          <div class="pcard2-head">
            ${provIcon(t)}
            <div class="pcard2-name" title="${esc(t.name || t.provider)}">${esc(t.name || t.provider)}</div>
            <div class="pcard2-dots">${t.connected ? '<span class="cdot" style="background:var(--ok)"></span>' : ''}</div>
          </div>
          <div class="muted small">${esc(t.freeNote || T('common.freeTierLabel') || 'Free tier available — see the provider site for current quotas.')}</div>
          <div class="pcard2-tags"><span class="tag info">${esc(t.category || 'apikey')}</span>
            ${arr(t.models).length ? `<span class="tag">${arr(t.models).length} ${esc(cw('models', 'models'))}</span>` : ''}</div>
          <div class="pcard2-foot">
            <span class="small ${t.connected ? 's-ok' : 'muted'}">${t.connected ? esc(pw('connected', 'connected')) : esc(pw('notConnected', 'not connected'))}</span>
            <span style="margin-left:auto;display:flex;gap:6px">
              ${safeHttpUrl(t.website) ? `<a class="mini" href="${esc(safeHttpUrl(t.website))}" target="_blank" rel="noreferrer">${esc(pw('siteLabel', 'site'))}</a>` : ''}
              <button class="mini" data-open="${esc(t.provider)}">${esc(pw('openInProviders', 'open in Providers'))}</button>
            </span>
          </div>
        </div>`).join('') : `<div class="na-note">${esc(pw('noProvidersMatch', 'no free-tier providers match'))}</div>`;
      $('ft-grid').querySelectorAll('[data-open]').forEach((b) => b.addEventListener('click', () => {
        try {
          const u = new URL(location.href);
          u.searchParams.set('search', b.dataset.open);
          history.replaceState(history.state, '', u.toString());
        } catch {}
        setPage('providers');
      }));
    };
    $('ft-q').addEventListener('input', draw);
    draw();
  },
};

// ── Monitoring: audit log ──
PAGES.audit = {
  title: 'Audit Log',
  body: () => {
    const aw = (k, fb) => T('auditLog.' + k) || fb;
    const cw = (k, fb) => T('common.' + k) || fb;
    return `
    <h1>${esc(aw('title', 'Audit log'))}</h1>
    <p class="muted small">${esc(aw('description', 'Management actions (login, keys, providers, password, service)'))}</p>
    <table><thead><tr><th>${esc(aw('timestamp', 'time'))}</th><th>${esc(aw('action', 'action'))}</th><th>${esc(aw('details', 'detail'))}</th><th>${esc(cw('status', 'result'))}</th></tr></thead><tbody id="au-rows"></tbody></table>`;
  },
  after: async () => {
    const aw = (k, fb) => T('auditLog.' + k) || fb;
    const v = obj(await api('/v1/audit?limit=200').catch(() => null));
    const audit = arr(v.audit).map(obj);
    $('au-rows').innerHTML = audit.length
      ? audit.map((a) => `<tr><td>${new Date(a.ts_ms).toLocaleString()}</td><td><b>${esc(a.action)}</b></td>
          <td class="muted small">${esc(a.detail)}</td>
          <td>${a.ok ? `<span class="s-ok">${esc(T('common.success') || 'ok')}</span>` : `<span class="s-err">${esc(aw('denied', 'denied'))}</span>`}</td></tr>`).join('')
      : `<tr><td colspan="4" class="muted small">${esc(aw('noEntries', 'no management actions recorded yet'))}</td></tr>`;
  },
};

// ── Monitoring: log export ──
PAGES.logexport = {
  title: 'Log Export',
  body: () => {
    const ew = (k, fb) => T('logExport.' + k) || fb;
    const cw = (k, fb) => T('common.' + k) || fb;
    return `
    <h1>${esc(T('sidebar.logExport') || 'Log export')}</h1>
    <p class="muted small">${esc(ew('description', 'Filter the request ring and download it'))}</p>
    <div class="combo">
      <label>${esc(cw('provider', 'provider'))}</label><input type="text" id="ex-provider" placeholder="(any)">
      <label>${esc(ew('modelContains', 'model contains'))}</label><input type="text" id="ex-model" placeholder="(any)">
      <label>${esc(ew('errorsOnly', 'errors only'))}</label><select id="ex-errors"><option value="false">${esc(T('common.no') || 'no')}</option><option value="true">${esc(T('common.yes') || 'yes')}</option></select>
      <label>${esc(ew('format', 'format'))}</label><select id="ex-format"><option value="csv">csv</option><option value="json">json</option></select>
      <div style="margin-top:10px"><button class="save" id="ex-download">${esc(cw('download', 'Download'))}</button>
      <span id="ex-count" class="muted small" style="margin-left:10px"></span></div>
    </div>
    <h2>${esc(ew('preview', 'Preview'))}</h2>
    <table><thead><tr><th>${esc(cw('time', 'time'))}</th><th>${esc(cw('model', 'model'))}</th><th>${esc(cw('provider', 'provider'))}</th><th>${esc(cw('status', 'status'))}</th><th>in/out</th></tr></thead><tbody id="ex-rows"></tbody></table>`;
  },
  after: async () => {
    const ew = (k, fb) => T('logExport.' + k) || fb;
    const qs = () => {
      const p = [];
      if ($('ex-provider').value) p.push('provider=' + encodeURIComponent($('ex-provider').value));
      if ($('ex-model').value) p.push('model=' + encodeURIComponent($('ex-model').value));
      if ($('ex-errors').value === 'true') p.push('errors=true');
      return p.join('&');
    };
    const preview = async () => {
      const v = await readLogs({ limit: 50, qs: qs() });
      $('ex-count').textContent = ew('rowsPreview', '{n} rows (limit 50 preview)').replace('{n}', v.logs.length);
      $('ex-rows').innerHTML = v.logs.map((l) => `<tr><td>${new Date(l.ts_ms).toLocaleTimeString()}</td><td>${esc(l.model)}</td>
        <td>${esc(l.provider || '-')}</td><td>${statusBadge(l.status)}</td><td class="muted small">${l.prompt_tokens} / ${l.completion_tokens}</td></tr>`).join('');
    };
    ['ex-provider', 'ex-model', 'ex-errors'].forEach((id) => $(id).addEventListener('change', preview));
    $('ex-download').addEventListener('click', async () => {
      const url = '/v1/logs/export?limit=1000&format=' + $('ex-format').value + (qs() ? '&' + qs() : '') + '&durable=1';
      const r = await fetch(url, { headers: { authorization: 'Bearer ' + (localStorage.getItem('omniroute_session') || '') } });
      if (!r.ok) { toast(ew('exportFailed', 'export failed: HTTP {status}').replace('{status}', r.status), false); return; }
      const blob = await r.blob();
      const a = document.createElement('a');
      a.href = URL.createObjectURL(blob);
      a.download = 'omniroute-requests.' + $('ex-format').value;
      a.click();
      URL.revokeObjectURL(a.href);
      toast(ew('exportDownloaded', 'export downloaded'));
    });
    preview();
  },
};

// ── Tools: playground (real chat call through the gateway) ──
// Migrated onto the shared primitives (ui/boot.js). The wire behaviour is
// unchanged: GET /v1/models fills the picker, POST /v1/chat/completions
// sends {model, messages:[system?, user], stream} with the session bearer
// and the optional x-omniroute-compression header, exactly as legacy did.
// What changed is presentation: streamed SSE frames are parsed into the
// assistant text (raw frames only as a fallback when nothing parses),
// status is announced instead of the output region spamming a live region
// per token, and the model list gets loading/empty/error states instead of
// silently collapsing every failure into "no models".
PAGES.playground = {
  title: 'Playground',
  body: () => {
    const gw = (k, fb) => T('playground.' + k) || fb;
    const prim = window.uiPrimitives;
    return `
    <div class="pg-page">
    <div class="section-title">
      <h2 style="margin:0">${esc(gw('title', 'Playground'))}</h2>
      <span class="muted small" id="pg-summary" role="status" aria-live="polite">—</span>
    </div>
    <p class="muted small pg-intro">${esc(gw('description', 'Send a real request through this gateway (uses your configured providers)'))}</p>
    <div id="pg-state">${prim ? prim.stateLoading('Loading models') : ''}</div>
    <div class="pg-toolbar" role="toolbar" aria-label="${esc(gw('title', 'Playground'))}">
      <label for="pg-model">${esc(gw('model', 'model'))}</label>
      <select id="pg-model" disabled></select>
      <label for="pg-stream">${esc(gw('stream', 'stream'))}</label>
      <select id="pg-stream"><option value="false">${esc(T('common.no') || 'no')}</option><option value="true">${esc(T('common.yes') || 'yes')}</option></select>
      <label for="pg-comp">${esc(gw('compressionLabel', 'compression'))}</label>
      <select id="pg-comp"><option value="">default</option><option value="off">off</option><option value="standard">standard</option><option value="aggressive">aggressive</option><option value="ultra">ultra</option><option value="rtk">rtk</option></select>
      <button type="button" class="ui-btn primary" id="pg-send" disabled><span class="material-symbols-outlined" aria-hidden="true">send</span> ${esc(gw('send', 'Send'))}</button>
    </div>
    <p class="muted small pg-caps" id="pg-caps" aria-live="polite" aria-label="${esc(gw('modelCapabilities', 'Selected model capabilities'))}"></p>
    <section class="section-card pg-card" aria-labelledby="pg-request-h">
      <h3 id="pg-request-h">${esc(gw('request', 'Request'))}</h3>
      <div class="pg-field">
        <label for="pg-system">${esc(gw('systemPrompt', 'system'))}</label>
        <input type="text" id="pg-system" placeholder="${esc(gw('systemPromptPlaceholder', '(optional)'))}" autocomplete="off">
      </div>
      <div class="pg-field">
        <label for="pg-prompt">${esc(gw('promptLabel', 'prompt'))}</label>
        <textarea id="pg-prompt" rows="5" aria-describedby="pg-hint"></textarea>
        <p class="muted small pg-hint" id="pg-hint">Ctrl+Enter (or Cmd+Enter) sends. Enter adds a new line.</p>
      </div>
    </section>
    <section class="section-card pg-card" aria-labelledby="pg-response-h">
      <div class="pg-response-head">
        <h3 id="pg-response-h">${esc(gw('response', 'Response'))}</h3>
        <span class="muted small" id="pg-status" role="status" aria-live="polite"></span>
        <button type="button" class="ui-btn ghost" id="pg-clear" disabled>${esc(T('common.clear') || 'Clear')}</button>
      </div>
      <pre id="pg-out" class="pg-out" tabindex="0" role="region" aria-label="${esc(gw('response', 'Response'))}" aria-busy="false">—</pre>
      <p class="muted small pg-meta" id="pg-meta"></p>
    </section>
    </div>`;
  },
  after: async () => {
    const gw = (k, fb) => T('playground.' + k) || fb;
    const prim = window.uiPrimitives;
    const modelSel = $('pg-model');
    const sendBtn = $('pg-send');
    const out = $('pg-out');
    const status = $('pg-status');
    const meta = $('pg-meta');
    let busy = false;
    let models = [];

    $('pg-prompt').value = 'Reply with exactly: pong';

    function setStatus(text) {
      status.textContent = text || '';
      if (prim && text) prim.announce(text);
    }
    function setBusy(on) {
      busy = on;
      sendBtn.disabled = on || !models.length;
      out.setAttribute('aria-busy', on ? 'true' : 'false');
    }

    // Capability line for the selected model, from the full /v1/models row
    // (models.rs): contextLength/contextWindow, maxOutputTokens/maxTokens,
    // supportsReasoning + thinkingLevels/reasoningEfforts + compat,
    // supportsVision/supportsPdf, modalities/input, free/freeLane, isCombo.
    // Only fields actually present render — combos lack free/freeLane/api,
    // plain models lack isCombo.
    function capabilityText(m) {
      if (!m) return '';
      const parts = [];
      const num = (v) => (Number.isFinite(Number(v)) && Number(v) > 0 ? Number(v).toLocaleString('en-US') : '');
      const ctx = num(m.contextLength ?? m.contextWindow);
      if (ctx) parts.push(`context ${ctx}`);
      const maxOut = num(m.maxOutputTokens ?? m.maxTokens);
      if (maxOut) parts.push(`max output ${maxOut}`);
      const reasoning = m.supportsReasoning ?? m.reasoning ?? m.supportsThinking;
      if (typeof reasoning === 'boolean') {
        const efforts = arr(m.thinkingLevels).map(String).filter(Boolean);
        const effortKeys = efforts.length ? efforts : Object.keys(obj(m.reasoningEfforts));
        const compat = obj(m.compat);
        parts.push(reasoning
          ? `reasoning${effortKeys.length ? ' (' + effortKeys.join('/') + ')' : ''}${compat.thinkingFormat ? ' · ' + compat.thinkingFormat : ''}`
          : 'no reasoning');
      }
      if (typeof m.supportsVision === 'boolean') parts.push(m.supportsVision ? 'vision' : 'no vision');
      if (typeof m.supportsPdf === 'boolean') parts.push(m.supportsPdf ? 'pdf' : 'no pdf');
      const mods = arr(m.modalities).length ? arr(m.modalities) : arr(m.input);
      if (mods.length) parts.push('input: ' + mods.map(String).join('+'));
      if (m.free || m.freeLane) parts.push('free lane');
      if (m.isCombo) parts.push('combo');
      if (m.api) parts.push(String(m.api) + ' format');
      return parts.join(' · ');
    }
    function drawCaps() {
      const el = $('pg-caps');
      if (!el) return;
      const row = models.find((m) => m.id === modelSel.value) || null;
      el.textContent = row ? capabilityText(row) : '';
    }
    modelSel.addEventListener('change', drawCaps);

    async function loadModels() {
      const state = $('pg-state');
      if (!state) return;
      state.innerHTML = prim ? prim.stateLoading('Loading models') : '';
      modelSel.disabled = true;
      sendBtn.disabled = true;
      let v;
      try {
        v = await api('/v1/models');
      } catch (e) {
        if (!$('pg-state')) return;
        models = [];
        modelSel.innerHTML = `<option value="">${esc(gw('noModels', 'no models'))}</option>`;
        drawCaps();
        $('pg-summary').textContent = '—';
        state.innerHTML = prim
          ? prim.stateError('Could not load models. ' + (e && e.message ? e.message : ''), 'id="pg-retry"')
          : '';
        const retry = $('pg-retry');
        if (retry) retry.addEventListener('click', loadModels);
        return;
      }
      if (!$('pg-state')) return;
      // Keep the full rows: the capability line reads context/reasoning/
      // vision/modalities off the selected row, not just its id.
      models = arr(obj(v).data).map(obj).filter((m) => m.id);
      modelSel.innerHTML = models.map((m) => `<option value="${esc(m.id)}">${esc(m.id)}</option>`).join('')
        || `<option value="">${esc(gw('noModels', 'no models'))}</option>`;
      modelSel.disabled = !models.length;
      drawCaps();
      sendBtn.disabled = busy || !models.length;
      $('pg-summary').textContent = models.length
        ? `${models.length} ${gw('model', 'model')}${models.length === 1 ? '' : 's'}`
        : '—';
      state.innerHTML = models.length ? '' : (prim
        ? prim.stateEmpty('science', gw('noModels', 'no models') + ' — connect a provider first.')
        : `<p class="muted small">${esc(gw('noModels', 'no models'))}</p>`);
    }

    // Extract assistant text from one parsed SSE chunk, in the shapes the
    // gateway emits: OpenAI delta, final message, or plain text parts.
    function chunkText(j) {
      const c = obj(arr(obj(j).choices)[0]);
      const delta = obj(c.delta);
      const msg = obj(c.message);
      const part = delta.content != null ? delta.content : (msg.content != null ? msg.content : c.text);
      if (typeof part === 'string') return part;
      if (Array.isArray(part)) return part.map((p) => obj(p).text || '').join('');
      return '';
    }

    async function send() {
      if (busy || !modelSel.value) return;
      const body = {
        model: modelSel.value,
        messages: [
          ...($('pg-system').value ? [{ role: 'system', content: $('pg-system').value }] : []),
          { role: 'user', content: $('pg-prompt').value },
        ],
        stream: $('pg-stream').value === 'true',
      };
      const headers = { 'content-type': 'application/json', authorization: 'Bearer ' + (localStorage.getItem('omniroute_session') || '') };
      if ($('pg-comp').value) headers['x-omniroute-compression'] = $('pg-comp').value;
      setBusy(true);
      $('pg-clear').disabled = true;
      out.textContent = '…';
      meta.textContent = '';
      setStatus(body.stream ? 'Streaming response…' : 'Sending…');
      const t0 = performance.now();
      const finishMeta = (usage, comp) => {
        meta.textContent = `— ${Math.round(performance.now() - t0)}ms · usage ${JSON.stringify(usage || {})} · compression ${comp || 'n/a'}`;
      };
      try {
        const r = await fetch('/v1/chat/completions', { method: 'POST', headers, body: JSON.stringify(body) });
        if (body.stream && r.ok && r.body) {
          const reader = r.body.getReader();
          const dec = new TextDecoder();
          let raw = '';
          let text = '';
          let usage = null;
          let pending = '';
          const feed = (chunk) => {
            raw += chunk;
            pending += chunk;
            const lines = pending.split('\n');
            pending = lines.pop();
            for (const line of lines) {
              const t = line.trim();
              if (!t.startsWith('data:')) continue;
              const payload = t.slice(5).trim();
              if (!payload || payload === '[DONE]') continue;
              try {
                const j = JSON.parse(payload);
                if (obj(j).usage) usage = j.usage;
                text += chunkText(j);
              } catch { /* non-JSON frame: raw fallback below */ }
            }
            // Parsed text once any arrives; raw frames until then, capped
            // at the same tail legacy showed.
            out.textContent = text || raw.slice(-4000);
          };
          for (;;) {
            const { done, value } = await reader.read();
            if (done) break;
            feed(dec.decode(value, { stream: true }));
          }
          feed(dec.decode());
          if (pending.trim()) feed('\n');
          out.textContent = text || raw.slice(-4000) || '—';
          finishMeta(usage, r.headers.get('x-omniroute-compression'));
          setStatus('Response complete.');
        } else {
          const rawText = await r.text();
          let j = null;
          try { j = JSON.parse(rawText); } catch { /* plain-text body */ }
          if (!r.ok) {
            out.textContent = `HTTP ${r.status}\n` + (j ? JSON.stringify(j, null, 2) : rawText.slice(0, 4000));
            setStatus(`Request failed: HTTP ${r.status}.`);
            if (prim) prim.toast(`HTTP ${r.status}`, false);
          } else if (j) {
            const txt = j?.choices?.[0]?.message?.content ?? JSON.stringify(j, null, 2);
            out.textContent = txt;
            finishMeta(j.usage, r.headers.get('x-omniroute-compression'));
            setStatus('Response complete.');
          } else {
            out.textContent = rawText || '—';
            finishMeta(null, r.headers.get('x-omniroute-compression'));
            setStatus('Response complete.');
          }
        }
      } catch (e) {
        out.textContent = 'error: ' + e;
        setStatus('Request failed.');
        if (prim) prim.toast(String(e && e.message ? e.message : e), false);
      } finally {
        setBusy(false);
        $('pg-clear').disabled = false;
      }
    }

    sendBtn.addEventListener('click', send);
    for (const id of ['pg-prompt', 'pg-system']) {
      $(id).addEventListener('keydown', (e) => {
        if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) { e.preventDefault(); send(); }
      });
    }
    $('pg-clear').addEventListener('click', () => {
      out.textContent = '—';
      meta.textContent = '';
      status.textContent = '';
      $('pg-clear').disabled = true;
      $('pg-prompt').focus();
    });

    await loadModels();
  },
};

// ── Tools: translator (format docs + live conversion check) ──
PAGES.translator = {
  title: 'Translator',
  body: () => `
    <h1>Translator</h1>
    <p class="muted small">The gateway translates between wire formats automatically; the table below shows the matrix it serves</p>
    <table><thead><tr><th>inbound</th><th>anthropic</th><th>openai</th><th>gemini</th><th>responses</th></tr></thead><tbody id="tr-rows"></tbody></table>
    <h2>Probe</h2>
    <div class="combo">
      <label>send a claude-shaped request</label>
      <div><button class="save" id="tr-probe">POST /v1/messages</button></div>
      <pre id="tr-out" style="white-space:pre-wrap;font-size:12px;margin-top:10px">—</pre>
    </div>`,
  after: async () => {
    const cells = ['✓', '✓', '✓', '✓'];
    $('tr-rows').innerHTML = ['anthropic /v1/messages', 'openai /v1/chat/completions', 'gemini generateContent', 'openai /v1/responses']
      .map((r) => `<tr><td>${esc(r)}</td>${cells.map((c) => `<td class="s-ok">${c}</td>`).join('')}</tr>`).join('');
    $('tr-probe').addEventListener('click', async () => {
      const model = obj(arr(obj(await api('/v1/models').catch(() => ({ data: [] }))).data)[0]).id || '';
      const r = await fetch('/v1/messages', {
        method: 'POST',
        headers: { 'content-type': 'application/json', authorization: 'Bearer ' + (localStorage.getItem('omniroute_session') || '') },
        body: JSON.stringify({ model, max_tokens: 16, messages: [{ role: 'user', content: 'ping' }] }),
      });
      $('tr-out').textContent = `HTTP ${r.status}\n` + (await r.text()).slice(0, 1200);
    });
  },
};

// ── Tools: batch ──
PAGES.batch = {
  title: 'Batch',
  body: () => {
    const bw = (k, fb) => T('batch.' + k) || fb;
    return `
    <h1>${esc(bw('title', 'Batch'))}</h1>
    <p class="muted small">${bw('description', 'Batch API passthrough: create with POST /v1/batches (provider chosen via the <code>x-omniroute-provider</code> header), then poll by id')}</p>
    <div class="combo">
      <label>${esc(bw('batchId', 'batch id'))}</label><input type="text" id="bt-id" placeholder="batch_...">
      <div><button class="save" id="bt-get">${esc(bw('fetchStatus', 'Fetch status'))}</button></div>
      <pre id="bt-out" style="white-space:pre-wrap;font-size:12px;margin-top:10px">—</pre>
    </div>`;
  },
  after: async () => {
    $('bt-get').addEventListener('click', async () => {
      try {
        const v = await api('/v1/batches/' + encodeURIComponent($('bt-id').value));
        $('bt-out').textContent = JSON.stringify(v, null, 2);
      } catch (e) { $('bt-out').textContent = String(e); }
    });
  },
};

// ── Configuration: appearance ──
PAGES.appearance = {
  title: 'Settings · Appearance',
  body: () => {
    const sw = (k, fb) => T('settings.' + k) || fb;
    return `
    <h1>${esc(T('sidebar.settingsAppearance') || 'Settings · Appearance')}</h1>
    <h2>${esc(sw('theme', 'Theme'))}</h2>
    <div class="combo">
      <label>${esc(sw('theme', 'theme'))}</label><select id="ap-theme"><option value="dark">${esc(sw('themeDark', 'dark'))}</option><option value="light">${esc(sw('themeLight', 'light'))}</option></select>
      <div class="muted small" style="margin-top:6px">${esc(sw('topbarNote', 'Also available from the topbar sun/moon button.'))}</div>
    </div>
    <h2>${esc(sw('language', 'Language'))}</h2>
    <div class="combo">
      <label>${esc(sw('language', 'locale'))}</label><select id="ap-locale"></select>
      <div class="muted small" style="margin-top:6px">${sw('localesNote', '66 locales, message packs copied from the upstream <code>src/i18n/messages</code>.')}</div>
    </div>`;
  },
  after: async () => {
    $('ap-theme').value = document.documentElement.dataset.theme || 'dark';
    $('ap-theme').addEventListener('change', () => {
      $('theme-toggle').click();
      $('ap-theme').value = document.documentElement.dataset.theme;
    });
    const langs = await (await fetch('/dashboard/languages.json')).json();
    $('ap-locale').innerHTML = arr(langs).map((l) => `<option value="${esc(obj(l).code)}">${esc(obj(l).flag || '')} ${esc(obj(l).native || obj(l).name)}</option>`).join('');
    $('ap-locale').value = localStorage.getItem('omniroute_locale') || 'en';
    $('ap-locale').addEventListener('change', async () => {
      await loadPack($('ap-locale').value);
      localStorage.setItem('omniroute_locale', $('ap-locale').value);
      document.cookie = 'omniroute_locale=' + $('ap-locale').value + '; Path=/dashboard; Max-Age=31536000; SameSite=Lax';
      buildSidebar($('nav-search').value);
      setPage('appearance');
    });
  },
};

// ── Configuration: sidebar visibility ──
// Migrated onto the shared primitives (ui/boot.js). Persistence is
// unchanged: localStorage 'omniroute_hidden_nav' holds a JSON array of
// hidden nav item ids, exactly as buildSidebar() reads it. Unknown ids in
// a stored array are preserved on toggle; only "Show all" clears the list.
// Home is always shown by buildSidebar(), so its toggle is disabled rather
// than pretending to hide it.
PAGES.sidebarsettings = {
  title: 'Settings · Sidebar',
  body: () => {
    const sw = (k, fb) => T('settings.' + k) || fb;
    const prim = window.uiPrimitives;
    return `
    <div class="sv-page">
    <div class="section-title">
      <h2 style="margin:0">${esc(T('sidebar.settingsSidebar') || 'Settings · Sidebar')}</h2>
      <span class="muted small" id="sv-summary" role="status" aria-live="polite">—</span>
    </div>
    <p class="muted small sv-intro">${esc(sw('sidebarDesc', 'Sections and items shown in the navigation (persisted per browser)'))}</p>
    <div class="sv-toolbar" role="toolbar" aria-label="Sidebar visibility actions">
      <div class="search-wrap sv-search-wrap"><span class="material-symbols-outlined" aria-hidden="true">search</span>
        <input type="search" id="sv-filter" aria-label="Filter navigation items" placeholder="Filter items" autocomplete="off"></div>
      <button type="button" class="ui-btn primary" id="sv-show-all"><span class="material-symbols-outlined" aria-hidden="true">visibility</span> Show all</button>
    </div>
    <div id="sv-toggles">${prim ? prim.stateLoading('Loading navigation items') : ''}</div>
    </div>`;
  },
  after: async () => {
    const prim = window.uiPrimitives;
    const box = $('sv-toggles');
    const summary = $('sv-summary');
    const readHidden = () => {
      // Throws only when storage itself is unavailable; malformed JSON
      // (or a non-array payload) degrades to "nothing hidden", matching
      // the hardening guards elsewhere.
      let raw = null;
      try { raw = localStorage.getItem('omniroute_hidden_nav'); }
      catch (e) { throw e; }
      try { return new Set(arr(JSON.parse(raw || '[]'))); } catch { return new Set(); }
    };
    const writeHidden = (set) => {
      localStorage.setItem('omniroute_hidden_nav', JSON.stringify([...set]));
    };
    const notify = (msg) => { if (prim) prim.toast(msg); else toast(msg); };

    const render = () => {
      let hidden;
      try {
        hidden = readHidden();
      } catch {
        summary.textContent = 'unavailable';
        box.innerHTML = prim
          ? prim.stateError('Sidebar preferences unavailable — browser storage is blocked.', 'id="sv-retry"')
          : '<div class="ui-error" role="alert">Sidebar preferences unavailable.</div>';
        const retry = $('sv-retry');
        if (retry) retry.addEventListener('click', render);
        return;
      }
      const sections = [];
      let total = 0;
      let shown = 0;
      NAV.forEach((sec) => {
        if (sec.grp || sec.pending) return;
        const items = sec.items.filter((it) => it.grp || (it.p && !it.pending));
        if (!items.some((it) => !it.grp)) return;
        const rows = [];
        let secTotal = 0;
        let secShown = 0;
        items.forEach((it) => {
          if (it.grp) {
            rows.push(`<h3 class="sv-group">${esc(label(it.k, it.title) || it.title || '')}</h3>`);
            return;
          }
          const always = it.id === 'home';
          const on = always || !hidden.has(it.id);
          secTotal += 1;
          if (on) secShown += 1;
          const name = label(it.k, it.label);
          const sub = subLabel(it.k, it.sub) || it.sub || '';
          const inputId = 'sv-nav-' + it.id;
          rows.push(`<div class="sv-item" data-search="${esc((name + ' ' + sub + ' ' + it.id).toLowerCase())}">
            <input type="checkbox" id="${esc(inputId)}" data-nav-id="${esc(it.id)}" ${on ? 'checked' : ''}${always ? ' disabled aria-describedby="' + esc(inputId) + '-note"' : ''}>
            <label for="${esc(inputId)}">${esc(name)}${sub ? `<span class="muted small sv-sub">${esc(sub)}</span>` : ''}${always ? `<span class="muted small sv-sub" id="${esc(inputId)}-note">Always shown</span>` : ''}</label>
          </div>`);
        });
        total += secTotal;
        shown += secShown;
        const secName = label(sec.k, sec.title) || 'Main';
        sections.push(`<fieldset class="ui-card sv-card" data-section>
          <legend class="sv-legend">${esc(secName)} <span class="muted small" data-sec-count>${secShown}/${secTotal} shown</span></legend>
          <div class="sv-grid">${rows.join('')}</div>
        </fieldset>`);
      });
      box.innerHTML = sections.join('') +
        `<div id="sv-empty" hidden>${prim ? prim.stateEmpty('search_off', 'No navigation items match the filter.', '<button type="button" class="ui-btn ghost" id="sv-clear-filter">Clear filter</button>') : ''}</div>`;
      const updateSummary = () => {
        summary.textContent = `${shown} of ${total} items shown${total - shown ? ` · ${total - shown} hidden` : ''}`;
      };
      updateSummary();

      box.querySelectorAll('input[data-nav-id]').forEach((cb) => cb.addEventListener('change', () => {
        try {
          const h = readHidden();
          if (cb.checked) h.delete(cb.dataset.navId); else h.add(cb.dataset.navId);
          writeHidden(h);
        } catch {
          cb.checked = !cb.checked;
          if (prim) prim.toast('sidebar preferences unavailable — browser storage is blocked', false);
          else toast('sidebar preferences unavailable', false);
          return;
        }
        shown += cb.checked ? 1 : -1;
        const card = cb.closest('[data-section]');
        if (card) {
          const boxes = [...card.querySelectorAll('input[data-nav-id]')];
          card.querySelector('[data-sec-count]').textContent =
            `${boxes.filter((b) => b.checked).length}/${boxes.length} shown`;
        }
        updateSummary();
        buildSidebar($('nav-search') ? $('nav-search').value : '');
        notify('sidebar updated');
      }));

      const filter = $('sv-filter');
      const applyFilter = () => {
        const q = filter.value.toLowerCase().trim();
        let anyVisible = false;
        box.querySelectorAll('[data-section]').forEach((card) => {
          let cardVisible = false;
          card.querySelectorAll('.sv-item').forEach((row) => {
            const match = !q || row.dataset.search.includes(q);
            row.hidden = !match;
            if (match) cardVisible = true;
          });
          card.querySelectorAll('.sv-group').forEach((g) => { g.hidden = !cardVisible; });
          card.hidden = !cardVisible;
          if (cardVisible) anyVisible = true;
        });
        $('sv-empty').hidden = anyVisible;
      };
      filter.addEventListener('input', applyFilter);
      const clear = $('sv-clear-filter');
      if (clear) clear.addEventListener('click', () => { filter.value = ''; applyFilter(); filter.focus(); });
      if (filter.value) applyFilter();
    };

    $('sv-show-all').addEventListener('click', () => {
      try {
        writeHidden(new Set());
      } catch {
        if (prim) prim.toast('sidebar preferences unavailable — browser storage is blocked', false);
        else toast('sidebar preferences unavailable', false);
        return;
      }
      buildSidebar($('nav-search') ? $('nav-search').value : '');
      render();
      notify('sidebar updated');
    });
    render();
  },
};

// ── Configuration: resilience (live rate limits) ──
PAGES.resilience = {
  title: 'Settings · Resilience',
  body: () => {
    const rw = (k, fb) => T('resilienceConnections.' + k) || fb;
    return `
    <h1>${esc(T('sidebar.settingsResilience') || 'Settings · Resilience')}</h1>
    <p class="muted small">${esc(rw('liveDescription', 'Cooldown state and live rate-limit settings'))}</p>
    <table><thead><tr><th>${esc(rw('table.provider', 'provider'))}</th><th>${esc(rw('table.cooldown', 'cooldown'))}</th><th>${esc(T('common.inFlight') || 'in-flight')}</th><th>${esc(rw('windowHits', 'window hits'))}</th></tr></thead><tbody id="rs-rows"></tbody></table>
    <h2>${esc(rw('rateLimitsTitle', 'Rate limits (read from config)'))}</h2>
    <table><thead><tr><th>${esc(T('runtime.metric') || 'metric')}</th><th>${esc(T('runtime.value') || 'value')}</th></tr></thead><tbody id="rs-limits"></tbody></table>`;
  },
  after: async () => {
    const sw = (k, fb) => T('settings.' + k) || fb;
    const q = obj(await api('/v1/quotas').catch(() => null));
    $('rs-rows').innerHTML = arr(q.quotas).map(obj).map((x) => `<tr><td>${esc(x.provider)}</td>
      <td>${x.cooldownMs > 0 ? `<span class="s-err">${x.cooldownMs}ms</span>` : '<span class="s-ok">0</span>'}</td>
      <td>${x.concurrent}</td><td>${x.rpmWindowHits}/${x.rpmBudget}</td></tr>`).join('');
    const s = obj(await api('/v1/settings').catch(() => null));
    $('rs-limits').innerHTML = [
      [sw('requestsPerMinute', 'requests per minute'), s.rate_rpm],
      [sw('minIntervalMs', 'min interval ms'), s.rate_min_interval_ms],
      [sw('maxConcurrentPerProvider', 'max concurrent per provider'), s.rate_concurrent_requests],
      [sw('maxQueueWaitMs', 'max queue wait ms'), s.rate_max_wait_ms],
    ].map(([k, v]) => `<tr><td>${esc(k)}</td><td>${esc(String(v))}</td></tr>`).join('');
  },
};

// ── Configuration: security ──
PAGES.security = {
  title: 'Settings · Security',
  body: () => {
    const sw = (k, fb) => T('settings.' + k) || fb;
    return `
    <h1>${esc(T('sidebar.settingsSecurity') || 'Settings · Security')}</h1>
    <h2>${esc(sw('adminPassword', 'Admin password'))}</h2>
    <div class="combo">
      <label>${esc(sw('currentPassword', 'current password'))}</label><input type="password" id="sec-cur" style="width:280px">
      <label>${esc(sw('newPasswordMin8', 'new password (min 8)'))}</label><input type="password" id="sec-new" style="width:280px">
      <div style="margin-top:8px"><button class="save" id="sec-save">${esc(sw('changePassword', 'Change password'))}</button> <span id="sec-msg" class="small"></span></div>
      <div class="muted small" style="margin-top:8px">${sw('resetPasswordHint', "Forgot it? Run <code>omniroute reset-password --password '&lt;new&gt;'</code> — applies immediately, no restart.")}</div>
    </div>
    <h2>${esc(sw('authentication', 'Authentication'))}</h2>
    <table><thead><tr><th>${esc(T('runtime.metric') || 'item')}</th><th>${esc(T('runtime.value') || 'value')}</th></tr></thead><tbody id="sec-rows"></tbody></table>`;
  },
  after: async () => {
    const sw = (k, fb) => T('settings.' + k) || fb;
    const [meRaw, sRaw] = await Promise.all([api('/v1/auth/me').catch(() => null), api('/v1/settings').catch(() => null)]);
    const me = obj(meRaw); const s = obj(sRaw);
    $('sec-rows').innerHTML = [
      [sw('authenticated', 'authenticated'), String(me.authenticated)],
      [sw('sessionMethod', 'session method'), me.method],
      [sw('usingDefaultPassword', 'using default password'), String(me.using_default_password)],
      [sw('inferenceAuthMode', 'inference auth mode'), s.api_auth],
      [sw('manageSessionsKeys', 'manage sessions/keys'), sw('apiManagerTab', 'API Manager tab')],
    ].map(([k, v]) => `<tr><td>${esc(k)}</td><td>${esc(String(v))}</td></tr>`).join('');
    $('sec-save').addEventListener('click', async () => {
      try {
        await api('/v1/auth/change-password', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ current_password: $('sec-cur').value, new_password: $('sec-new').value }) });
        $('sec-msg').innerHTML = `<span class="s-ok">${esc(sw('passwordUpdated', 'updated'))}</span>`;
        toast(sw('passwordUpdated', 'password changed'));
      } catch (e) {
        $('sec-msg').innerHTML = `<span class="s-err">${esc(sw('failedUpdatePassword', 'failed — check the current password'))}</span>`;
      }
    });
  },
};


// ── Embedded services ──
PAGES.embeddedservices = {
  title: 'Embedded Services',
  body: () => {
    const ew = (k, fb) => T('embeddedServices.' + k) || fb;
    const cw = (k, fb) => T('common.' + k) || fb;
    return `
    <h1>${esc(ew('title', 'Embedded services'))}</h1>
    <p class="muted small">${esc(ew('description', 'Local execution surfaces bundled with the gateway'))}</p>
    <h2>${esc(ew('localInference', 'Local inference providers'))}</h2>
    <div id="es-local" class="card-grid"></div>
    <h2>${esc(ew('bundledExecutors', 'Bundled executors'))}</h2>
    <table><thead><tr><th>${esc(ew('executorCol', 'executor'))}</th><th>${esc(cw('description', 'description'))}</th><th>${esc(cw('status', 'status'))}</th></tr></thead><tbody id="es-exec"></tbody></table>`;
  },
  after: async () => {
    const ew = (k, fb) => T('embeddedServices.' + k) || fb;
    let v = await api('/v1/embedded-services').catch(() => null);
    if (!v) { $('es-local').innerHTML = `<div class="na-note">${esc(T('common.unavailable') || 'unavailable')}</div>`; return; }
    v = obj(v);
    $('es-local').innerHTML = arr(v.localProviders).length
      ? arr(v.localProviders).map(obj).map((p) => `<div class="pcard">
          <div class="pcard-head"><span class="plogo" style="background:var(--ci-color-accent-surface-subtle);color:var(--color-primary)"><span class="material-symbols-outlined">memory</span></span>
            <div class="pcard-name">${esc(p.id)}</div>
            <div class="pcard-flags"><span class="dot ${p.cooldownMs > 0 ? '' : 'ok'}"></span></div></div>
          <div class="chain">${esc(p.baseUrl || ew('registryDefault', 'registry default'))}</div>
          <div class="pcard-foot"><span class="muted small">${p.hasKey ? esc(ew('keySet', 'key set')) : esc(T('common.noKey') || 'no key')} · ${p.inFlight} ${esc(T('common.inFlight') || 'in-flight')}</span></div>
        </div>`).join('')
      : `<div class="na-note">${esc(ew('noLocalProviders', 'no local providers registered — add ollama/lmstudio to your config'))}</div>`;
    $('es-exec').innerHTML = arr(v.bundledExecutors).map(obj).map((e) => `<tr>
      <td>${esc(e.id)}</td><td class="muted small">${esc(e.description)}</td>
      <td>${e.available ? `<span class="s-ok">${esc(ew('available', 'available'))}</span>` : `<span class="muted small">${esc(e.reason || T('common.unavailable') || 'not available')}</span>`}</td></tr>`).join('');
  },
};

// ── Quota share ──
PAGES.quotashare = {
  title: 'Quota Share',
  body: () => {
    const sw = (k, fb) => T('quotaShare.' + k) || fb;
    return `
    <h1>${esc(sw('title', 'Quota share'))}</h1>
    <p class="muted small">${esc(sw('description', "How each provider's budget is shared across your API keys"))}</p>
    <div class="cards" id="qs-cards"></div>
    <table><thead><tr><th>${esc(T('logs.provider') || 'provider')}</th><th>${esc(sw('sharedRpm', 'shared rpm'))}</th><th>${esc(sw('keysInPool', 'keys in pool'))}</th><th>${esc(sw('perKeyRpm', 'advisory per-key rpm'))}</th><th>${esc(sw('windowHits', 'window hits'))}</th><th>${esc(sw('concurrent', 'concurrent'))}</th><th>${esc(sw('tierColumn', 'tier'))}</th></tr></thead><tbody id="qs-rows"></tbody></table>
    <div id="qs-note" class="na-note" style="margin-top:12px"></div>`;
  },
  after: async () => {
    const sw = (k, fb) => T('quotaShare.' + k) || fb;
    let v = await api('/v1/quota-share').catch(() => null);
    if (!v) { $('qs-rows').innerHTML = `<tr><td colspan="7" class="muted small">${esc(T('common.unavailable') || 'unavailable')}</td></tr>`; return; }
    v = obj(v);
    $('qs-cards').innerHTML = [
      [v.totalKeys, T('apiManager.registeredKeys') || 'registered keys'], [v.enabledKeys, T('apiManager.enabledKeys') || 'enabled keys'], [arr(v.shares).length, sw('sharedProviders', 'shared providers')],
    ].map(([n, l]) => `<div class="card"><div class="n">${n}</div><div class="l">${esc(l)}</div></div>`).join('');
    $('qs-rows').innerHTML = arr(v.shares).length ? arr(v.shares).map(obj).map((s) => `<tr>
      <td>${esc(s.provider)}</td><td>${s.sharedRpm}</td><td>${s.keysInPool}</td><td>${s.perKeyRpm}</td>
      <td>${s.windowHits}</td><td>${s.inFlight}/${s.concurrent}</td><td><span class="tag">${esc(s.tier)}</span></td></tr>`).join('')
      : `<tr><td colspan="7" class="muted small">${esc(sw('noOverridesYet', 'no quota overrides yet — set one on the Provider quota page'))}</td></tr>`;
    $('qs-note').textContent = v.note || '';
  },
};

// ── Route tracing ──
PAGES.routingtrace = {
  title: 'Route Tracing',
  body: () => {
    const rw = (k, fb) => T('radarPage.' + k) || fb;
    return `
    <h1>${esc(T('sidebar.radar') || 'Route tracing')}</h1>
    <p class="muted small">${esc(rw('routeTraceDesc', 'Recent requests with the candidate chain that was resolved for them'))}</p>
    <table><thead><tr><th>${esc(T('common.time') || 'time')}</th><th>${esc(T('logs.model') || 'model')}</th><th>${esc(rw('servedBy', 'served by'))}</th><th>${esc(rw('position', 'position'))}</th><th>${esc(rw('chain', 'chain'))}</th><th>${esc(T('common.status') || 'status')}</th><th>${esc(T('health.latency') || 'ms')}</th></tr></thead><tbody id="rt2-rows"></tbody></table>`;
  },
  after: async () => {
    const rw = (k, fb) => T('radarPage.' + k) || fb;
    const v = await api('/v1/routing/trace?limit=100').catch(() => ({ traces: [] }));
    $('rt2-rows').innerHTML = arr(obj(v).traces).length ? arr(obj(v).traces).map(obj).map((t) => `<tr>
      <td>${new Date(t.ts_ms).toLocaleTimeString()}</td>
      <td>${esc(t.model)}</td>
      <td>${esc(t.provider || '-')}${t.fallback ? ` <span class="tag warn">${esc(rw('fallback', 'fallback'))}</span>` : ''}</td>
      <td>${t.served_position ? t.served_position + '/' + t.chain_len : '—'}</td>
      <td class="muted small">${esc(arr(t.candidate_chain).map((c) => obj(c).provider).join(' → ') || rw('direct', 'direct'))}</td>
      <td>${statusBadge(t.status)}</td><td>${t.latency_ms}</td></tr>`).join('')
      : `<tr><td colspan="7" class="muted small">${esc(T('usage.noDataYet', 'no requests recorded yet'))}</td></tr>`;
  },
};

// ── Cache health ──
PAGES.cachehealth = {
  title: 'Cache Health',
  body: () => {
    const cw2 = (k, fb) => T('cache.' + k) || fb;
    return `
    <h1>${esc(T('sidebar.cache') || 'Cache health')}</h1>
    <p class="muted small">${esc(cw2('description', 'Semantic cache and dedup/compression effectiveness'))}</p>
    <div class="cards" id="ch2-cards"></div>
    <div id="ch2-note" class="na-note" style="margin-top:12px"></div>`;
  },
  after: async () => {
    let v = await api('/v1/cache/health').catch(() => null);
    if (!v) { $('ch2-cards').innerHTML = `<div class="na-note">${esc(T('common.unavailable') || 'unavailable')}</div>`; return; }
    v = obj(v);
    const hits = v.semanticCache?.hits ?? 0, misses = v.semanticCache?.misses ?? 0;
    $('ch2-cards').innerHTML = [
      [compactNum(hits), T('cache.cacheHits') || 'cache hits'],
      [compactNum(misses), T('cache.misses') || 'cache misses'],
      [(hits + misses) ? Math.round((hits / (hits + misses)) * 100) + '%' : '—', T('cache.hitRate') || 'hit rate'],
      [compactNum(v.dedup?.requestsCompressed ?? 0), T('cache.requestsCompressed') || 'requests compressed'],
      [compactNum(v.dedup?.tokensSaved ?? 0), T('cache.tokensSaved') || 'tokens saved by dedup'],
      [v.semanticCache?.enabled ? compactNum(v.semanticCache?.entries ?? 0) : 'off', T('cache.entries') || 'semantic cache entries'],
    ].map(([n, l]) => `<div class="card"><div class="n">${esc(String(n))}</div><div class="l">${esc(l)}</div></div>`).join('');
    $('ch2-note').textContent = (v.semanticCache?.reason || '')
      + (v.dedup ? ` · ${v.dedup.savedRatioPct ?? 0}% of sampled prompt tokens saved` : '')
      + (v.sampled != null ? ` · ${compactNum(v.sampled)} requests sampled` : '');
  },
};


// ── Tools: CLI Code (static parity of the original cli-code page — the
// upstream CLI tool catalog, filtered to code tools with base-URL support;
// detection/profile-sync hooks are upstream-only) ──
// Migrated onto the shared primitives (ui/boot.js): one toolbar row with
// filter + copy-base-URL as the sole primary, heading order h2 -> h3, one
// copper accent for every tool icon, and loading / empty / error states.
// The catalog is static, so there is no endpoint; copy failures surface as
// an announced error toast. No keys are shown or copied here — only the
// gateway base URL, exactly as the legacy page displayed it.
PAGES.clicode = {
  title: 'CLI Code',
  body: () => {
    const base = location.origin + '/v1';
    const prim = window.uiPrimitives;
    return `
    <div class="cc-page">
    <div class="section-title">
      <h2 style="margin:0">CLI Code</h2>
      <span class="muted small" id="cc-summary" role="status" aria-live="polite">—</span>
    </div>
    <p class="muted small cc-intro">Point any OpenAI- or Anthropic-compatible coding CLI at this gateway's base URL and authenticate with a key from the API Manager tab. Exact env vars differ per tool — each card below links the vendor docs.</p>
    <div class="cc-toolbar" role="toolbar" aria-label="CLI code actions">
      <div class="search-wrap cc-search-wrap"><span class="material-symbols-outlined" aria-hidden="true">search</span>
        <input type="search" id="cc-filter" aria-label="Filter coding tools" placeholder="Filter tools" autocomplete="off"></div>
      <code class="cc-base" id="cc-base">${esc(base)}</code>
      <button type="button" class="ui-btn primary" id="cc-copy-base"><span class="material-symbols-outlined" aria-hidden="true">content_copy</span> Copy base URL</button>
    </div>
    <div id="cc-tools">${prim ? prim.stateLoading('Loading coding tools') : ''}</div>
    </div>`;
  },
  after: async () => {
    const prim = window.uiPrimitives;
    const box = $('cc-tools');
    const summary = $('cc-summary');
    const base = location.origin + '/v1';
    // code-category tools with baseUrlSupport !== 'none' (upstream CLI_TOOLS catalog)
    const tools = [
      ['Claude Code', 'Anthropic', 'full', 'ANTHROPIC_BASE_URL points at the gateway', 'https://docs.anthropic.com/en/docs/claude-code/overview'],
      ['OpenAI Codex CLI', 'OpenAI', 'full', 'OpenAI-compatible base URL targets the gateway', 'https://github.com/openai/codex'],
      ['Factory Droid', 'Factory AI', 'partial', 'BYOK assistant with configurable endpoint', 'https://docs.factory.ai'],
      ['Cline', 'OSS', 'full', 'VS Code coding agent with OpenAI-compatible base URL', 'https://docs.cline.bot/'],
      ['Kilo Code', 'Kilo-Org', 'full', 'VS Code AI assistant with custom base URL support', 'https://github.com/Kilo-Org/kilocode'],
      ['Continue', 'continue.dev', 'full', 'Open-source AI coding assistant with full provider config', 'https://docs.continue.dev/'],
      ['GitHub Copilot', 'GitHub / Microsoft', 'full', 'COPILOT_PROVIDER_BASE_URL support in Chat', 'https://code.visualstudio.com/docs/copilot/overview'],
      ['OpenCode', 'Anomaly', 'full', 'Terminal coding agent, multi-provider', 'https://github.com/anomalyco/opencode'],
      ['Qwen Code', 'Alibaba', 'full', 'OpenAI-compatible model provider via the gateway', 'https://qwenlm.github.io/qwen-code-docs/en/users/configuration/model-providers/'],
    ];
    const notify = (msg, ok = true) => { if (prim) prim.toast(msg, ok); else toast(msg, ok); };

    // Clipboard with a non-secure-context fallback (same pattern as
    // pages/keys.js); failure is announced, never thrown into the console.
    const copyBase = async () => {
      try {
        if (navigator.clipboard && navigator.clipboard.writeText) {
          await navigator.clipboard.writeText(base);
          notify('Base URL copied');
          return;
        }
        throw new Error('no clipboard');
      } catch (e) { /* denied or unavailable: try the legacy path */ }
      try {
        const ta = document.createElement('textarea');
        ta.value = base;
        ta.setAttribute('readonly', '');
        ta.style.position = 'fixed';
        ta.style.top = '-1000px';
        ta.style.opacity = '0';
        document.body.appendChild(ta);
        ta.focus();
        ta.select();
        const ok = document.execCommand('copy');
        ta.remove();
        if (ok) { notify('Base URL copied'); return; }
      } catch (e) { /* fall through to the error toast */ }
      notify('Copy failed — select the base URL and copy it manually', false);
      const code = $('cc-base');
      if (code) {
        const range = document.createRange();
        range.selectNodeContents(code);
        const sel = window.getSelection();
        sel.removeAllRanges();
        sel.addRange(range);
      }
    };
    $('cc-copy-base').addEventListener('click', copyBase);

    const card = ([name, vendor, support, desc, docs]) => `
      <article class="ui-card cc-card" data-search="${esc((name + ' ' + vendor + ' ' + support + ' ' + desc).toLowerCase())}">
        <div class="ui-card-body cc-card-body">
          <div class="cc-card-head">
            <span class="plogo cc-icon"><span class="material-symbols-outlined" aria-hidden="true">terminal</span></span>
            <div class="cc-card-title">
              <h3>${esc(name)}</h3>
              <div class="muted small">vendor: ${esc(vendor)}</div>
            </div>
            <span class="tag${support === 'full' ? '' : ' warn'}">base URL: ${esc(support)}</span>
          </div>
          <p class="muted small cc-desc">${esc(desc)}</p>
          <a class="ui-btn ghost cc-docs" href="${esc(docs)}" target="_blank" rel="noopener noreferrer" aria-label="${esc(name)} docs (opens in new tab)">docs <span aria-hidden="true">↗</span></a>
        </div>
      </article>`;

    const render = () => {
      try {
        box.innerHTML = `<div class="cc-grid">${tools.map(card).join('')}</div>` +
          `<div id="cc-empty" hidden>${prim ? prim.stateEmpty('search_off', 'No coding tools match the filter.', '<button type="button" class="ui-btn ghost" id="cc-clear-filter">Clear filter</button>') : ''}</div>`;
      } catch (e) {
        summary.textContent = 'unavailable';
        box.innerHTML = prim
          ? prim.stateError('Coding tool catalog unavailable.', 'id="cc-retry"')
          : '<div class="ui-error" role="alert">Coding tool catalog unavailable.</div>';
        const retry = $('cc-retry');
        if (retry) retry.addEventListener('click', render);
        return;
      }
      const filter = $('cc-filter');
      const applyFilter = () => {
        const q = filter.value.toLowerCase().trim();
        let visible = 0;
        box.querySelectorAll('.cc-card').forEach((el) => {
          const match = !q || el.dataset.search.includes(q);
          el.hidden = !match;
          if (match) visible += 1;
        });
        $('cc-empty').hidden = visible > 0;
        summary.textContent = q
          ? `${visible} of ${tools.length} tools match`
          : `${tools.length} coding tools`;
      };
      filter.addEventListener('input', applyFilter);
      const clear = $('cc-clear-filter');
      if (clear) clear.addEventListener('click', () => { filter.value = ''; applyFilter(); filter.focus(); });
      applyFilter();
    };
    render();
  },
};

// ── Batch: files (Files API passthrough — no local file registry) ──
PAGES.batchfiles = {
  title: 'Batch Files',
  body: () => `
    <h1>Batch files</h1>
    <p class="muted small">OpenAI-compatible Files API passthrough for batch inputs</p>
    <div class="section-card">
      <div class="section-head">
        <span class="plogo" style="background:rgba(245,158,11,.16);color:#f59e0b"><span class="material-symbols-outlined">folder</span></span>
        <div>
          <h3>Files API passthrough</h3>
          <div class="muted small">Uploads are proxied straight to the target provider</div>
        </div>
      </div>
      <div class="info-strip">POST <code>/v1/files</code> (multipart, choose the provider with the <code>x-omniroute-provider</code> header). The Rust gateway keeps no local file registry, so there is no list to show here — query the provider's Files API for file status.</div>
    </div>
    <h2>Example</h2>
    <div class="panel"><pre style="white-space:pre-wrap;margin:0;font-size:12px">curl ${esc(location.origin)}/v1/files \\
  -H "Authorization: Bearer $OMNIROUTE_KEY" \\
  -H "x-omniroute-provider: openai" \\
  -F purpose=batch \\
  -F file=@input.jsonl</pre></div>`,
};

// ── Help: changelog (no CHANGELOG.md is shipped in this repo — release notes
// live in the upstream git history) ──
PAGES.changelog = {
  title: 'Changelog',
  body: () => `
    <div class="section-card">
      <div class="section-head">
        <span class="plogo" style="background:rgba(229,172,130,.16);color:var(--color-accent-light)"><span class="material-symbols-outlined">campaign</span></span>
        <div>
          <h3>Changelog</h3>
          <div class="muted small">Release notes</div>
        </div>
      </div>
      <div class="info-strip">This repository ships no CHANGELOG file. Release notes live in the upstream git history — see the <a href="https://github.com/diegosouzapw/OmniRoute/releases" target="_blank" rel="noreferrer">upstream releases page ↗</a>.</div>
    </div>`,
};

// ── health polling ──
async function pollHealth() {
  try {
    const r = await fetch('/healthz');
    $('health-dot').className = 'dot' + (r.ok ? ' ok' : '');
    $('health-dot').title = r.ok ? 'healthy' : 'HTTP ' + r.status;
  } catch {
    $('health-dot').className = 'dot';
    $('health-dot').title = 'unreachable';
  }
}

function showLogin(need) {
  $('login-screen').style.display = need ? 'flex' : 'none';
  $('app').style.display = need ? 'none' : 'flex';
  $('logout').classList.toggle('hidden', need);
}
function showDefaultBanner(need) { $('default-pw-banner').style.display = need ? 'flex' : 'none'; }

// ── auth boot (single writer of the login overlay) ──
// The session cookie (Path=/) rides along automatically; the stored Bearer
// token is sent as well so a refresh keeps the login (original parity).
async function bootAuth() {
  try {
    const tok = localStorage.getItem('omniroute_session') || '';
    const r = await fetch('/v1/auth/me', tok ? { headers: { authorization: 'Bearer ' + tok } } : {});
    const me = await r.json();
    if (!me.authenticated && tok) localStorage.removeItem('omniroute_session');
    showLogin(me.login_required === true);
    showDefaultBanner(me.using_default_password === true);
    return me.authenticated === true;
  } catch { showLogin(true); return false; }
}

(async () => {
  try {
    const hw = await fetch('/dashboard/languages.json');
    PACK = await (await fetch('/dashboard/locales/en.json')).json();
    BASE_PACK = PACK;
    LANGSGLOBAL = await hw.json();
  } catch {}
  // login handlers
  $('login-btn').addEventListener('click', async () => {
    try {
      const r = await fetch('/v1/auth/login', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ password: $('login-password').value }) });
      if (r.ok) {
        const v = await r.json();
        localStorage.setItem('omniroute_session', v.token);
        $('login-error').textContent = '';
        showLogin(false);
        // Land on the page the URL asked for, not always Home.
        setPage(pageFromPath() || 'home', { sync: false });
      } else $('login-error').textContent = r.status === 401 ? 'invalid password' : 'HTTP ' + r.status;
    } catch (e) { $('login-error').textContent = String(e); }
  });
  $('login-password').addEventListener('keydown', (e) => { if (e.key === 'Enter') $('login-btn').click(); });
  $('logout').classList.add('hidden');
  $('logout').addEventListener('click', async () => {
    try { await fetch('/v1/auth/logout', { method: 'POST' }); } catch {}
    localStorage.removeItem('omniroute_session');
    showLogin(true);
  });
  $('sidebar-toggle').addEventListener('click', () => { $('sidebar').classList.toggle('hidden'); });
  $('pw-change').addEventListener('click', async () => {
    const np = $('new-pw').value;
    if (np.length < 8) { $('pw-msg').innerHTML = '<span class="s-err">min 8 chars</span>'; return; }
    const tok = localStorage.getItem('omniroute_session') || '';
    // The server checks the *current* password before accepting a change
    // (admin::change_password validates it against the stored hash), so the
    // form must send what was actually typed. Hardcoding 'CHANGEME' here made
    // the button untestable by design: it could only ever fail with 401.
    const cur = ($('cur-pw') && $('cur-pw').value) || '';
    const r = await fetch('/v1/auth/change-password', {
      method: 'POST',
      headers: { 'content-type': 'application/json', authorization: 'Bearer ' + tok },
      body: JSON.stringify({ current_password: cur, new_password: np }),
    });
    if (r.ok) { showDefaultBanner(false); toast('admin password changed'); $('new-pw').value = ''; }
    else { $('pw-msg').innerHTML = '<span class="s-err">change failed (HTTP ' + r.status + ')</span>'; }
  });
  // language selector (flag + native name picks, LanguageSelector parity)
  const RTL = ['ar', 'fa', 'he', 'ur'];
  const setLang = async (code) => {
    await loadPack(code);
    localStorage.setItem('omniroute_locale', code);
    document.cookie = 'omniroute_locale=' + code + '; Path=/dashboard; Max-Age=31536000; SameSite=Lax';
    document.documentElement.lang = code;
    document.documentElement.dir = RTL.includes(code) ? 'rtl' : 'ltr';
    const cur = langs.find((l) => l.code === code) || {};
    $('lang-flag').textContent = cur.flag || '🌐';
    $('lang-label').textContent = (cur.code || code).toUpperCase();
    try {
      $('svc-restart-label').textContent = T('sidebar.restart') || 'Restart';
      $('svc-stop-label').textContent = T('sidebar.shutdown') || 'Stop';
      $('quick-nav-label').textContent = T('common.quickNavigation') || 'Quick navigation';
      $('nav-search').placeholder = T('common.search') || 'Search';
    } catch {}
    buildSidebar($('nav-search') ? $('nav-search').value : '');
    setPage(CURRENT_PAGE || 'home');
  };
  const langs = await (await fetch('/dashboard/languages.json')).json();
  const current_page = 'home';

  $('lang-selector').style.display = '';
  $('lang-selector').addEventListener('click', async () => {
    // open picker modal (flag/native/english rows)
    $('modal-card').innerHTML = '<h2>Language</h2>';
    const box = document.createElement('div');
    box.style.maxHeight = '400px'; box.style.overflowY = 'auto';
    for (const l of langs) {
      const item = document.createElement('a');
      item.dataset.l = l.code;
      item.style.cssText = 'display:flex;gap:10px;padding:6px 12px;cursor:pointer';
      item.innerHTML = `<span>${esc(l.flag || '')}</span><b>${esc(l.native || l.name || l.code)}</b><span class="muted small">${esc(l.english || '')}</span>`;
      item.addEventListener('click', () => {
        $('modal').style.display = 'none';
        setLang(l.code);
      });
      box.appendChild(item);
    }
    $('modal-card').appendChild(box);
    $('modal').style.display = 'flex';
  });
  // ── chrome wiring: sidebar search, theme, quick nav, service actions ──
  $('nav-search').addEventListener('input', () => buildSidebar($('nav-search').value));
  const applyTheme = (t) => {
    document.documentElement.dataset.theme = t;
    $('theme-icon').textContent = t === 'light' ? 'dark_mode' : 'light_mode';
    localStorage.setItem('omniroute_theme', t);
  };
  applyTheme(localStorage.getItem('omniroute_theme') || 'dark');
  $('theme-toggle').addEventListener('click', () => {
    applyTheme(document.documentElement.dataset.theme === 'light' ? 'dark' : 'light');
  });
  const openPalette = () => {
    $('modal-card').innerHTML = `<h2 style="text-transform:none;letter-spacing:0;font-size:15px;color:var(--color-text-main)">${esc(T('common.quickNavigation') || 'Quick navigation')}</h2>`;
    const inp = document.createElement('input');
    inp.type = 'text';
    inp.placeholder = T('common.search') || 'Search';
    inp.style.width = '100%';
    const box = document.createElement('div');
    box.style.cssText = 'max-height:60vh;overflow:auto;margin-top:10px';
    const items = [];
    for (const sec of NAV) for (const it of visibleItems(sec)) if (!it.grp && !it.href) items.push({ it, sec });
    const render = (q) => {
      box.innerHTML = '';
      for (const { it, sec } of items) {
        const l = label(it.k, it.label);
        if (q && !(l + ' ' + (it.sub || '')).toLowerCase().includes(q)) continue;
        const row = document.createElement('a');
        row.style.cssText = 'display:flex;gap:10px;align-items:center;padding:7px 10px;border-radius:8px;cursor:pointer';
        row.innerHTML = `<span class="material-symbols-outlined" style="font-size:17px;color:${iconAccent(it.id)}">${esc(it.icon || 'widgets')}</span>` +
          `<b style="font-weight:500">${esc(l)}</b><span class="muted small" style="margin-left:auto">${esc(sec.title ? label(sec.k, sec.title) : '')}</span>`;
        row.addEventListener('click', () => { $('modal').style.display = 'none'; setPage(it.p); });
        box.appendChild(row);
      }
    };
    inp.addEventListener('input', () => render(inp.value.toLowerCase().trim()));
    $('modal-card').appendChild(inp);
    $('modal-card').appendChild(box);
    render('');
    $('modal').style.display = 'flex';
    inp.focus();
  };
  $('quick-nav').addEventListener('click', openPalette);
  document.addEventListener('keydown', (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') { e.preventDefault(); openPalette(); }
    if (e.key === 'Escape') $('modal').style.display = 'none';
  });
  const serviceAction = async (action) => {
    const which = action === 'restart' ? (T('sidebar.restart') || 'Restart service') : (T('sidebar.shutdown') || 'Stop service');
    if (!confirm(which + '?')) return;
    try {
      const r = await fetch('/v1/admin/service/' + action, {
        method: 'POST',
        headers: { authorization: 'Bearer ' + (localStorage.getItem('omniroute_session') || '') },
      });
      toast(r.ok ? which + ' …' : 'HTTP ' + r.status, r.ok);
    } catch (e) { toast(String(e), false); }
  };
  $('svc-restart').addEventListener('click', () => serviceAction('restart'));
  $('svc-stop').addEventListener('click', () => serviceAction('stop'));
  $('power-btn').addEventListener('click', () => serviceAction('restart'));

  // auth boot decides login screen.
  // Parity: the original LanguageSelector detects the browser locale on first
  // visit (exact code match, then language-prefix match; zh* resolves to the
  // zh-CN pack). A stored preference always wins.
  const detectLocale = () => {
    const stored = localStorage.getItem('omniroute_locale');
    if (stored) return stored;
    const codes = (typeof LANGSGLOBAL !== 'undefined' && Array.isArray(LANGSGLOBAL) ? LANGSGLOBAL : []).map((l) => l.code);
    const wanted = (navigator.languages && navigator.languages.length ? navigator.languages : [navigator.language || 'en']).filter(Boolean);
    for (const raw of wanted) {
      const tag = String(raw).toLowerCase().replace(/_/g, '-');
      const exact = codes.find((c) => String(c).toLowerCase() === tag);
      if (exact) return exact;
      const base = tag.split('-')[0];
      const byPrefix = codes.find((c) => String(c).toLowerCase().replace('_', '-').split('-')[0] === base);
      if (byPrefix) return byPrefix;
    }
    return 'en';
  };
  const target = pageFromPath() || 'home';
  // Remember the exact entry the path names (/dashboard/logs/activity) so the
  // sidebar highlights that one, not the page's first entry.
  CURRENT_ITEM = (() => {
    const seg = (location.pathname.match(/^\/dashboard\/(.+)$/) || [])[1];
    const last = seg ? seg.split('/').filter(Boolean).pop() : '';
    const exact = itemFromPath(location.pathname);
    if (exact && exact.p === target) return exact.id;
    for (const sec of NAV) for (const it of sec.items) if (it.p === target && it.id === last) return it.id;
    // A section path (/dashboard/settings, /dashboard/logs) has no last-segment
    // item; land on that section's first entry so the sidebar highlights a real
    // row instead of nothing.
    if (last) {
      for (const sec of NAV) for (const it of sec.items) if (it.p === target && it.id !== 'home') return it.id;
    }
    return null;
  })();
  // Resolve the page before the language re-render: setLang() ends by calling
  // setPage(CURRENT_PAGE || 'home'), which would otherwise force a boot to 'home'
  // and overwrite the deep-linked hash. Seed CURRENT_PAGE so the re-render keeps it.
  CURRENT_PAGE = target;
  await setLang(detectLocale());
  const authed = await bootAuth();
  pollHealth();
  setInterval(pollHealth, 5000);
  if (authed) setPage(CURRENT_PAGE);
  // Back/forward re-resolves the page from the path. `/dashboard` itself is a
  // client route now, so refresh and deep links land exactly where intended.
  window.addEventListener('popstate', () => {
    const target = pageFromPath();
    if (target) setPage(target, { sync: false });
  });
  try { const h = await api('/api/health'); $('sidebar-ver').textContent = 'v' + (h.version || '?'); } catch {}
  if ('serviceWorker' in navigator) navigator.serviceWorker.register('/dashboard/sw.js').catch(() => {});
})();
