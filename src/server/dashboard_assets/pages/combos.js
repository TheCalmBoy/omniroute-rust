// pages/combos.js — Lane 2: the Combos list with its ordered-target editor, and
// Combo Studio (the live routing). Self-contained: it registers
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
  // Descriptions match src/router/combo.rs order_candidates.
  const STRATEGIES = [
    ['priority', 'Priority', 'First reachable step serves; the rest are fallbacks.'],
    ['round-robin', 'Round robin', 'Rotates the whole order each request; fallbacks wrap around.'],
    ['weighted', 'Weighted', 'Picks the first step by weight; the rest follow in declared order, wrapping past the pick.'],
    ['random', 'Random', 'Shuffles the steps each request.'],
    ['least-used', 'Least busy', 'Fewest in-flight requests first.'],
    ['p2c', 'Power of two', 'Picks two steps at random; the less busy goes first.'],
    ['cost-optimized', 'Cheapest first', 'Lowest provider cost tier first.'],
    ['lkgp', 'Last known good', 'Provider that succeeded most recently first.'],
    ['context-optimized', 'Largest context', 'Largest context window first.'],
    ['smart', 'Smart', 'Scores cache affinity, quota headroom, load and latency.'],
  ];
  // Backend legacy aliases: never offered, rejected on write. An
  // existing combo opens on the canonical name it already behaves as,
  // with a notice naming the old spelling — no silent rewrite, no 400.
  const STRATEGY_ALIASES = {
    failover: 'priority', 'fill-first': 'priority', auto: 'priority',
    roundrobin: 'round-robin', rr: 'round-robin', usage: 'least-used',
    cost: 'cost-optimized', context: 'context-optimized', 'last-known-good': 'lkgp',
    'cache-optimized': 'smart', 'quota-weighted': 'smart', 'reset-aware': 'smart',
    'reset-window': 'smart', 'weekly-reset': 'smart', 'reset-window-order': 'smart',
    'strict-random': 'random', 'quota-share': 'smart', decision: 'smart',
  };
  const canonicalStrategy = (id) => {
    const key = String(id || 'priority').trim().toLowerCase();
    return STRATEGIES.some(([x]) => x === key) ? key : (STRATEGY_ALIASES[key] || key);
  };
  // Backend-supported spellings the editor does not offer for new combos
  // (router::combo::STRATEGIES carries fill-first/auto; aliases above).
  const KNOWN_STRATEGIES = new Set([...STRATEGIES.map(([x]) => x),
    'fill-first', 'auto', ...Object.keys(STRATEGY_ALIASES)]);
  const isKnownStrategy = (id) => KNOWN_STRATEGIES.has(String(id || '').trim().toLowerCase());
  // The exact saved spelling, normalised only for case/whitespace.
  const savedStrategy = (id) => String(id || 'priority').trim().toLowerCase() || 'priority';
  const stratLabel = (id) => { const key = savedStrategy(id);
    const f = STRATEGIES.find((x) => x[0] === key);
    return f ? f[1] : key; };
  const stratDesc = (id) => { const f = STRATEGIES.find((x) => x[0] === canonicalStrategy(id)); return f ? f[2] : ''; };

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

  // ── /v1/models capability metadata ──────────────────────────────────
  // Rows carry contextWindow/contextLength, maxOutputTokens/maxTokens,
  // supportsVision/Pdf/Reasoning, thinkingLevels[] (reasoningEfforts is an
  // object keyed by level), modalities/input, isCombo, free/freeLane.
  // Keep the whole row keyed by id; the picker used to throw all but id away.
  const fmtCtx = (n) => {
    const v = Number(n) || 0;
    if (!v) return '';
    const cut = (x) => x.toFixed(x >= 100 ? 0 : 1).replace(/\.0$/, '');
    if (v >= 1048576) return cut(v / 1048576) + 'M';
    if (v >= 1024) return cut(v / 1024) + 'K';
    return String(v);
  };
  function capParts(meta) {
    if (!meta || typeof meta !== 'object') return [];
    const parts = [];
    const ctx = fmtCtx(meta.contextWindow || meta.contextLength);
    if (ctx) parts.push(ctx + ' ctx');
    const out = fmtCtx(meta.maxOutputTokens || meta.maxTokens);
    if (out) parts.push(out + ' out');
    if (meta.supportsVision) parts.push('Vision');
    if (meta.supportsPdf) parts.push('PDF');
    if (meta.supportsReasoning || meta.reasoning || meta.supportsThinking) {
      const levels = Array.isArray(meta.thinkingLevels) && meta.thinkingLevels.length
        ? meta.thinkingLevels
        : (meta.reasoningEfforts && typeof meta.reasoningEfforts === 'object'
          ? Object.keys(meta.reasoningEfforts) : []);
      parts.push(levels.length ? 'Reasoning: ' + levels.join('/') : 'Reasoning');
    }
    if (window.modelTags) for (const t of window.modelTags(meta)) {
      const label = t.inferred ? t.label + ' (inferred)' : t.label;
      if (!parts.includes(label) && !parts.includes(t.label)) parts.push(label);
    }
    if (meta.isCombo) parts.push('Combo');
    if (meta.free || meta.freeLane) parts.push('Free');
    return parts;
  }
  const capLabel = (meta) => capParts(meta).join(' · ');
  const modelMetaOf = (id) => (id && C.modelMeta.get(String(id).trim())) || null;

  // ── save-time truth: POST /v1/combos/managed → { combo, resolved[] } ──
  // resolved[] is the expanded provider/model chain right now; empty means
  // the saved combo routes to nothing (unknown/hidden/disabled steps, a
  // disabled combo, or every step out of schedule). Never toast plain
  // success for that.
  const resolvedOf = (res) => (res && Array.isArray(res.resolved)
    ? res.resolved.filter((r) => typeof r === 'string' && r) : null);
  function resolvedNames(resolved, max) {
    const shown = resolved.slice(0, max || 3).join(' → ');
    return resolved.length > (max || 3) ? `${shown} → +${resolved.length - (max || 3)} more` : shown;
  }
  function saveOutcome(name, verb, res) {
    const resolved = resolvedOf(res);
    if (!resolved) return { dead: false, resolved: null, msg: `Combo ${name} ${verb}` };
    if (!resolved.length) {
      return {
        dead: true, resolved,
        msg: `Combo ${name} ${verb}, but it resolves to nothing right now — requests naming it will fail. Check for unknown, hidden or disabled targets, a disabled combo, or steps outside their active hours.`,
      };
    }
    return {
      dead: false, resolved,
      msg: `Combo ${name} ${verb} — resolves to ${resolved.length} step${resolved.length === 1 ? '' : 's'}: ${resolvedNames(resolved)}`,
    };
  }

  function cloneSchedule(s) {
    if (!s || typeof s !== 'object') return null;
    return {
      timezone: String(s.timezone || ''),
      ...(s.mode ? { mode: String(s.mode) } : {}),
      windows: (Array.isArray(s.windows) ? s.windows : []).map((w) => ({
        days: Array.isArray(w && w.days) ? w.days.filter((d) => ['Sun','Mon','Tue','Wed','Thu','Fri','Sat'].includes(d)) : [],
        start: String((w && w.start) || '09:00'),
        end: String((w && w.end) || '17:00'),
      })),
    };
  }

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
        enabled: !t || t.enabled !== false,
        schedule: cloneSchedule(t && t.schedule),
        connectionId: String((t && (t.connection_id || t.connectionId || t.account_id || t.accountId)) || ''),
        allowedConnectionIds: Array.isArray(t && (t.allowed_connection_ids || t.allowedConnectionIds || t.allowed_account_ids || t.allowedAccountIds))
          ? (t.allowed_connection_ids || t.allowedConnectionIds || t.allowed_account_ids || t.allowedAccountIds).map(String).filter(Boolean) : [],
      })).filter((t) => t.target);
    }
    const flat = [];
    (combo.providers || []).forEach((p) => flat.push(String(p)));
    (combo.models || []).forEach((m) => flat.push(String(m)));
    return flat.filter(Boolean).map((target) => ({ target, weight: 0, quota: false, hidden: false, label: '', enabled: true, schedule: null, connectionId: '', allowedConnectionIds: [] }));
  }

  // Display-only shortening: imported targets can embed scaffolding like
  // "dpsk-b-model-1-dpsk-deepseek-v4-1-flash-free-<uuid>". Show the short
  // provider/model form; the full target stays in the tooltip and in the
  // expanded step editor, and routing/saving always use the raw target.
  function shortTarget(target) {
    let t = String(target || '').trim()
      .replace(/[-_/][0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i, '');
    if (!t.includes('/')) {
      const m = t.match(/^(.+?)-model-\d+-(.+)$/);
      if (m) {
        let model = m[2];
        const head = m[1].split('-')[0];
        if (head && model.startsWith(head + '-')) model = model.slice(head.length + 1);
        t = `${m[1]}/${model}`;
      }
    }
    return t;
  }
  const stepTitle = (t) => (t.label ? `${t.label} · ` : '') + shortTarget(t.target);

  // ── nested combos ───────────────────────────────────────────────────
  // A step may name another combo (bare name or combo/<name>) or an auto/*
  // virtual combo. The nested combo's own strategy orders its members.
  const nestedNameOf = (target) => {
    const t = String(target || '').trim();
    if (!t) return '';
    if (t.startsWith('combo/')) return t.slice(6);
    if (/^auto\//.test(t)) return t === 'auto/free' ? t : 'auto/best';
    return C.combos.some((c) => c.name === t) ? t : '';
  };
  const nestedComboByName = (name) => C.combos.find((c) => c.name === name) || null;
  let nestedCacheFor = null;
  let nestedCache = new Map();
  const nestedOf = (target) => {
    if (nestedCacheFor !== C.combos) { nestedCacheFor = C.combos; nestedCache = new Map(); }
    const key = String(target || '');
    if (nestedCache.has(key)) return nestedCache.get(key);
    const name = nestedNameOf(target);
    let out = null;
    if (name) {
      const combo = nestedComboByName(name);
      out = { name, combo, strategy: combo ? canonicalStrategy(combo.strategy) : 'smart',
        members: combo ? targetsOf(combo) : [], virtual: !combo };
    }
    nestedCache.set(key, out);
    return out;
  };
  // Combos that nest `name` as a step. Renaming, disabling or deleting the
  // nested combo breaks these parents: their steps point at the old name
  // (or at a combo that no longer resolves), so every such action names
  // them first instead of succeeding silently.
  const referrersOf = (name, excludeId) => C.combos.filter((c) =>
    String(c.id) !== String(excludeId == null ? '' : excludeId)
    && targetsOf(c).some((t) => nestedNameOf(t.target) === name));
  const referrerText = (refs) => refs.slice(0, 6).map((c) => c.name).join(', ')
    + (refs.length > 6 ? ` and ${refs.length - 6} more` : '');
  // Longest nested chain starting at `name` (1 = a direct nested step).
  // Dispatch allows 3 nested references; a fourth is skipped.
  function comboDepth(name, seen) {
    const combo = nestedComboByName(name);
    if (!combo || (seen && seen.has(name))) return 0;
    const next = new Set(seen || []); next.add(name);
    let best = 0;
    for (const t of targetsOf(combo)) {
      const n = nestedNameOf(t.target);
      if (n && nestedComboByName(n)) best = Math.max(best, 1 + comboDepth(n, next));
    }
    return best;
  }
  const MAX_SUBSET = 64;
  // One plain line for everything restricting a step, so nested members
  // and dry-run candidates never look unrestricted when they are not.
  function restrictionText(t) {
    if (!t) return '';
    const parts = [];
    if (t.enabled === false) parts.push('off');
    if (t.connectionId) parts.push(`pinned to ${t.connectionId}`);
    if (t.allowedConnectionIds && t.allowedConnectionIds.length)
      parts.push(`subset of ${t.allowedConnectionIds.length}/${MAX_SUBSET} accounts`);
    if (t.quota) parts.push('quota-only backup');
    if (t.hidden) parts.push('hidden');
    if (t.schedule) parts.push('set hours');
    if (Number(t.weight) > 0) parts.push(`weight ${t.weight}`);
    if (t.label) parts.push(`label “${t.label}”`);
    return parts.join(' · ');
  }
  // Dry-run candidate metadata the backend already sends; rendering only
  // provider/model hid pin/subset/quota/weight behind a plain chain.
  function candidateText(c) {
    const parts = [];
    if (c.label) parts.push(`label “${c.label}”`);
    if (c.combo) parts.push(`via ${c.combo}`);
    if (c.pinnedConnectionId) parts.push(`pinned to ${c.pinnedConnectionId}`);
    if (Array.isArray(c.allowedConnectionIds) && c.allowedConnectionIds.length)
      parts.push(`subset of ${c.allowedConnectionIds.length} accounts`);
    if (c.quotaOnly) parts.push('quota-only backup');
    if (c.hidden) parts.push('hidden');
    if (Number(c.weight) > 0) parts.push(`weight ${c.weight}`);
    return parts.join(' · ');
  }
  // Backend skipReason misses some impossible restrictions (pin outside
  // its subset, pin on another provider's account): cross-check the
  // candidate's own restriction fields so dry-run never calls a
  // never-serving candidate reachable. Account existence/enabled is only
  // judged when the connections list actually loaded.
  function uiSkipReason(c) {
    if (!c) return '';
    if (c.skipReason) return c.skipReason;
    const pin = c.pinnedConnectionId || '';
    const subset = Array.isArray(c.allowedConnectionIds) ? c.allowedConnectionIds.map(String) : [];
    if (pin && subset.length && !subset.includes(String(pin)))
      return 'pinned account is outside the allowed subset — this step can never serve';
    if (C.connectionsLoaded) {
      const byId = (id) => C.connections.find((x) => String(x.id) === String(id));
      if (pin) {
        const conn = byId(pin);
        if (!conn) return `pinned account “${pin}” does not exist`;
        if (conn.enabled === false) return `pinned account “${conn.name || pin}” is disabled`;
        if (c.provider && conn.provider !== c.provider)
          return `pinned account “${conn.name || pin}” belongs to ${conn.provider}, not ${c.provider} — this step can never serve`;
      } else if (subset.length) {
        const usable = subset.some((id) => { const conn = byId(id); return conn && conn.enabled !== false && (!c.provider || conn.provider === c.provider); });
        if (!usable) return 'no allowed-subset account exists, is enabled and belongs to this provider — this step can never serve';
      }
    }
    if (c.quotaOnly) return 'quota-only fallback held until an earlier candidate exhausts quota';
    return '';
  }
  const candidateReachable = (c) => !uiSkipReason(c) && c.available !== false && !c.modelBanned;
  const STOCHASTIC = ['random', 'weighted', 'round-robin', 'p2c', 'least-used', 'smart'];
  // Cycle path through the combo graph with the edited combo's steps
  // substituted, e.g. ['a','b','a']; null when acyclic.
  let cycleGraphFor = null;
  let cycleGraphBase = null;
  let cycleCache = new Map();
  function cyclePath(editedName, editedTargets) {
    if (cycleGraphFor !== C.combos) {
      cycleGraphFor = C.combos;
      cycleCache = new Map();
      cycleGraphBase = new Map();
      for (const c of C.combos) {
        cycleGraphBase.set(c.name, targetsOf(c).filter((t) => t.enabled !== false).map((t) => nestedNameOf(t.target)).filter(Boolean));
      }
    }
    const graph = new Map(cycleGraphBase);
    if (editedName) graph.set(editedName, editedTargets.filter((t) => t.enabled !== false).map((t) => nestedNameOf(t.target)).filter(Boolean));
    const stack = []; const seen = new Set();
    const dfs = (node) => {
      const at = stack.indexOf(node);
      if (at >= 0) return [...stack.slice(at), node];
      if (seen.has(node) || !graph.has(node)) return null;
      stack.push(node);
      for (const next of graph.get(node)) {
        const hit = dfs(next);
        if (hit) return hit;
      }
      stack.pop(); seen.add(node);
      return null;
    };
    if (!editedName) return null;
    const cacheKey = editedName + '\u0000' + editedTargets.map((t) => t.target + (t.enabled === false ? '\u0001off' : '')).join('\u0000');
    if (cycleCache.has(cacheKey)) return cycleCache.get(cacheKey);
    const hit = dfs(editedName);
    cycleCache.set(cacheKey, hit);
    return hit;
  }

  function healthOf(combo) {
    const h = COMBO_HEALTH.get(combo.name);
    if (combo.enabled === false) return { kind: 'off', label: 'Disabled', reach: 0, total: 0 };
    if (!h) return { kind: 'unknown', label: 'Untracked', reach: 0, total: 0 };
    const states = Array.isArray(h.model_status) ? h.model_status : [];
    const total = states.length || (Array.isArray(h.members) ? h.members.length : 0);
    const reach = states.filter((s) => s && s.reachable).length;
    if (!total) return { kind: 'unknown', label: 'No targets', reach: 0, total: 0 };
    if (reach === total) {
      // Reachable only means the provider circuit is closed — an
      // always-500 target is reachable and still never serves. Green is
      // earned by recent success, not by reachability alone.
      const reqs = Number(h.requests) || 0;
      const rate = h.success_rate == null ? null : Number(h.success_rate);
      if (reqs > 0 && rate != null && rate < 90) {
        return { kind: 'warn', label: 'Reachable · failing', reach, total };
      }
      return { kind: 'ok', label: 'Reachable', reach, total };
    }
    if (reach === 0) return { kind: 'err', label: 'Down', reach, total };
    return { kind: 'warn', label: 'Degraded', reach, total };
  }
  const chipClass = (h) => (h.kind === 'ok' ? 'ok' : h.kind === 'warn' ? 'warn' : h.kind === 'err' ? 'err' : '');
  const dot = (h) => (['ok', 'warn', 'err'].includes(h.kind) ? '<span class="ui-dot" aria-hidden="true"></span>' : '');

  // ── page CSS ────────────────────────────────────────────────────────
  function pageCss() {
    if (typeof window.uiStyle !== 'function') return;
    window.uiStyle('combos', `
      /* combos list: grid cards, aggregate first */
      .cb-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(min(360px, 100%), 1fr)); gap: var(--sp-3); padding: var(--sp-3); }
      .cb-card { display: flex; flex-direction: column; gap: var(--sp-3); min-width: 0; padding: var(--sp-4);
        border: 1px solid var(--color-border); border-radius: var(--r-2, 10px); background: var(--color-bg-alt); }
      .cb-card:hover { border-color: var(--color-text-muted); }
      .cb-card.is-off { border-style: dashed; }
      .cb-card-head { display: flex; align-items: flex-start; gap: var(--sp-2); min-width: 0; }
      .cb-card-title { flex: 1 1 auto; min-width: 0; }
      .cb-name-btn { display: block; max-width: 100%; background: none; border: 0; padding: 0; font: inherit; font-size: var(--fs-4);
        font-weight: 650; color: var(--color-text-main); cursor: pointer; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; text-align: left; }
      .cb-name-btn:hover { color: var(--color-primary); }
      .cb-card-sub { display: flex; flex-wrap: wrap; gap: 4px; margin-top: 5px; }
      .cb-switch-wrap { display: inline-flex; align-items: center; gap: 6px; flex: 0 0 auto; font-size: var(--fs-2); color: var(--color-text-muted); }
      .cb-strategy-line { font-size: var(--fs-2); line-height: 1.5; color: var(--color-text-muted); }
      .cb-strategy-line b { color: var(--color-text-main); font-weight: 600; }
      .cb-steps-preview { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; }
      .cb-steps-preview li { display: flex; align-items: center; gap: var(--sp-2); min-height: 28px; padding: 3px 0;
        border-bottom: 1px solid var(--table-cell-border); font-size: var(--fs-2); min-width: 0; }
      .cb-steps-preview li:last-child { border-bottom: 0; }
      .cb-step-no { flex: 0 0 18px; text-align: right; color: var(--color-text-muted); font-variant-numeric: tabular-nums; }
      .cb-step-target { flex: 1 1 auto; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
        font-family: ui-monospace, SFMono-Regular, Menlo, monospace; color: var(--color-text-main); }
      .cb-step-more { color: var(--color-text-muted); padding-left: 26px !important; }
      .cb-health { display: flex; flex-direction: column; gap: 5px; }
      .cb-health-row { display: flex; align-items: center; gap: var(--sp-2); font-size: var(--fs-2); color: var(--color-text-muted); }
      .cb-health-row .ui-chip { flex: 0 0 auto; }
      .cb-health-bar { height: 5px; border-radius: 999px; background: var(--color-border); overflow: hidden; }
      .cb-health-bar span { display: block; height: 100%; border-radius: inherit; background: var(--color-primary); }
      .cb-health-bar.ok span { background: var(--ui-ok); }
      .cb-health-bar.warn span { background: var(--ui-warn); }
      .cb-health-bar.err span { background: var(--ui-err); }
      .cb-stats { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: var(--sp-2); }
      .cb-stat { min-width: 0; }
      .cb-stat span { display: block; font-size: 11px; letter-spacing: .04em; text-transform: uppercase; color: var(--color-text-muted); }
      .cb-stat b { display: block; margin-top: 2px; font-size: var(--fs-3); font-variant-numeric: tabular-nums;
        overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
      .cb-card-foot { display: flex; align-items: center; gap: 4px; margin-top: auto; padding-top: var(--sp-2);
        border-top: 1px solid var(--table-cell-border); }
      .cb-test-btn { min-height: 32px; padding: 0 var(--sp-3); gap: 6px; font-weight: 600; }
      .cb-test-btn .material-symbols-outlined { font-size: 17px; }
      .cb-card-foot .ui-spacer { flex: 1 1 auto; }
      .cb-skel-card { min-height: 250px; }
      .cb-sort-wrap { display: inline-flex; align-items: center; gap: 4px; }
      .cb-sort-wrap select { height: 32px; }
      @media (max-width: 560px) {
        .cb-grid { padding: var(--sp-2); }
        .cb-stats { grid-template-columns: repeat(2, minmax(0, 1fr)); }
      }

      #cb-page .ui-toolbar .ui-seg { flex-wrap: wrap; }
      #cb-page .ui-toolbar .ui-seg button { white-space: nowrap; }
      .cb-health-row { flex-wrap: wrap; }
      .cb-steps-preview li { min-width: 0; overflow: hidden; }
      .cb-steps-preview .ui-chip { min-width: 0; }
      #cb-page .ui-toolbar .ui-search { flex: 0 1 220px; min-width: 140px; }
      /* toolbar: one row on desktop, two on a phone */
      @media (max-width: 640px) {
        #cb-page .ui-toolbar, #cs-page .ui-toolbar { flex-wrap: wrap; overflow: visible; row-gap: var(--sp-2); }
        #cb-page .ui-toolbar .ui-search, #cs-page .ui-toolbar .ui-search { flex: 1 1 100%; min-width: 0; }
      }

      /* editor rows (shared bits the Preact editor still uses) */
      .cb-grip { display: flex; align-items: center; gap: 1px; cursor: grab; }
      .cb-grip .material-symbols-outlined { font-size: 14px; opacity: .4; }
      .cb-ord { font-variant-numeric: tabular-nums; font-weight: 650; font-size: var(--fs-2); width: 13px; text-align: right; }
      .cb-target { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: var(--fs-2); color: var(--color-text-main); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
      .cb-weight { display: flex; justify-content: flex-end; align-items: center; gap: 6px; }
      .cb-weight input { width: 64px; height: 26px; text-align: right; font: inherit; font-size: var(--fs-2); font-variant-numeric: tabular-nums; background: var(--color-bg-alt); border: 1px solid var(--color-border); border-radius: var(--r-1); color: var(--color-text-main); padding: 0 6px; }
      .cb-tacts { display: flex; gap: 2px; justify-content: flex-end; }
      .cb-add { display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: var(--sp-2); align-items: center; }
      .cb-scroll { overflow-x: auto; }
      .cb-scroll .ui-tbl { min-width: 560px; }
      .cb-steps-preview .ui-chip { max-width: 48%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; flex: 0 1 auto; }
      .cb-steps-bar { display: flex; flex-wrap: wrap; gap: var(--sp-2); align-items: center; margin: var(--sp-2) 0; }
      .cb-steps-bar .ui-input { flex: 1 1 200px; min-width: 0; }
      .cb-more-row { display: flex; flex-wrap: wrap; gap: var(--sp-2); align-items: center; padding: var(--sp-2); font-size: var(--fs-2); color: var(--color-text-muted); }

      /* combos editor (Preact) */
      .cb-form-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(240px, 100%), 1fr)); gap: var(--sp-3); }
      /* Grid items default to min-width:auto, so a number input's intrinsic
         width overflowed its column and overlapped the next field. */
      .cb-form-grid > .ui-field { min-width: 0; }
      .cb-form-grid .ui-input { width: 100%; min-width: 0; box-sizing: border-box; }
      .cb-strategy-field { grid-column: 1 / -1; }
      .cb-strategies { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(250px, 100%), 1fr)); gap: var(--sp-2); }
      .cb-strategy { display: flex; gap: var(--sp-2); align-items: flex-start; border: 1px solid var(--color-border);
        border-radius: var(--radius-control); padding: var(--sp-3); cursor: pointer; background: var(--color-bg-alt); }
      .cb-strategy:hover { border-color: var(--color-text-muted); }
      .cb-strategy.is-on { border-color: var(--color-primary); box-shadow: 0 0 0 1px var(--color-primary); }
      .cb-strategy input { margin-top: 2px; flex: 0 0 18px; width: 18px; height: 18px; }
      .cb-strategy .ui-help { display: block; }
      .cb-picklist { display: grid; gap: 4px; max-height: 220px; overflow: auto; margin: var(--sp-2) 0; }
      .cb-bulk textarea { width: 100%; margin: var(--sp-2) 0; }
      .cb-steps { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; }
      .cb-step { border-bottom: 1px solid var(--table-cell-border); padding: var(--sp-2); }
      .cb-step.is-off .cb-target { color: var(--color-text-muted); }
      .cb-step-head { display: flex; align-items: center; gap: var(--sp-2); min-height: 40px; flex-wrap: wrap; }
      .cb-step-head .cb-target { flex: 1 1 180px; }
      .cb-step-body { display: flex; flex-direction: column; gap: var(--sp-3); padding: var(--sp-3) var(--sp-2); }
      .cb-flags { display: flex; flex-wrap: wrap; gap: var(--sp-4); align-items: center; }
      .cb-schedule { display: flex; flex-direction: column; gap: var(--sp-2); }
      .cb-window { display: flex; flex-wrap: wrap; gap: var(--sp-3); align-items: center; }
      .cb-days { display: flex; flex-wrap: wrap; gap: var(--sp-2); }
      .cb-time { width: 96px; }
      .cb-weightbar { margin: var(--sp-3) 0; }
      .cb-checklist { list-style: none; margin: 0 0 var(--sp-3); padding: 0; display: flex; flex-direction: column; gap: 4px; font-size: var(--fs-3); }
      .cb-checklist .material-symbols-outlined { font-size: 16px; vertical-align: -3px; color: var(--color-primary); }
      .cb-editor-foot { display: flex; gap: var(--sp-2); justify-content: flex-end; padding: var(--sp-3) 0; position: sticky; bottom: 0; background: var(--color-bg); }
      .cb-caps { display: inline-flex; flex-wrap: wrap; gap: 4px; align-items: center; min-width: 0; }
      .cb-add-hint { grid-column: 1 / -1; display: flex; flex-wrap: wrap; gap: var(--sp-2); align-items: center; font-size: var(--fs-2); color: var(--color-text-muted); }
      .cb-dead { border: 1px solid var(--ui-err); background: var(--ui-err-bg); border-radius: var(--r-1); padding: var(--sp-3) var(--sp-4); display: flex; flex-direction: column; gap: var(--sp-2); }
      .cb-dead:focus-visible { outline: var(--ui-focus-ring); outline-offset: 2px; }
      .cb-dead h3 { margin: 0; font-size: var(--fs-3); font-weight: 650; display: flex; align-items: center; gap: 6px; }
      .cb-dead p { margin: 0; font-size: var(--fs-2); line-height: 1.55; }
      .cb-dead-acts { display: flex; flex-wrap: wrap; gap: var(--sp-2); }
      @media (max-width: 560px) { .cb-step-head .cb-weight { order: 3; } }
      .cb-nested { display: flex; flex-wrap: wrap; gap: 4px; align-items: center; }
      .cb-nested-members { margin: var(--sp-2) 0 0; padding: var(--sp-2) var(--sp-3); border: 1px solid var(--table-cell-border);
        border-radius: var(--r-1); background: var(--color-bg-alt); display: flex; flex-direction: column; gap: 4px; }
      .cb-nested-members ol { margin: 0; padding-left: 20px; display: flex; flex-direction: column; gap: 2px; font-size: var(--fs-2); }
      .cb-nested-warn { color: var(--ui-warn); font-size: var(--fs-2); line-height: 1.5; }
      .cb-pick-group { font-size: var(--fs-1); font-weight: 650; letter-spacing: .04em; text-transform: uppercase;
        color: var(--color-text-muted); margin-top: var(--sp-2); }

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
      .cs-node { display: grid; grid-template-columns: 26px minmax(0, 1fr) auto; align-items: start; gap: var(--sp-2); min-height: 40px; padding: var(--sp-2); border-bottom: 1px solid var(--table-cell-border); box-sizing: border-box; }
      .cs-node.is-sel { background: var(--ci-color-accent-surface-subtle); }
      .cs-ord { font-variant-numeric: tabular-nums; color: var(--color-text-muted); font-size: var(--fs-2); text-align: right; padding-top: 2px; }
      .cs-tmain { display: flex; flex-direction: column; min-width: 0; line-height: 1.35; gap: 2px; }
      .cs-tmain code { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: var(--fs-2); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
      .cs-tmain .ui-small { overflow-wrap: anywhere; }
      .cs-chips { display: flex; gap: 4px; align-items: center; padding-top: 1px; }
      .cb-wrap-anywhere { overflow-wrap: anywhere; }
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
  const C = { status: 'loading', error: '', combos: [], presets: [], models: [], modelMeta: new Map(), connections: [], connectionsLoaded: false, loadErrors: [], lastUsed: new Map(), q: '', filter: 'all', sort: 'last', dir: -1, page: 0, sampled: 0 };
  let loadGen = 0;
  function syncToolbar() {
    const ready = C.status === 'ready';
    ['cb-new', 'cb-import', 'cb-export'].forEach((id) => { const b = $(id); if (b) { b.disabled = !ready; b.title = ready ? '' : 'Waiting for combos to load'; } });
  }
  let COMBO_HEALTH = new Map();

  function visibleCombos() {
    const q = C.q.trim().toLowerCase();
    let rows = C.combos.filter((c) => {
      if (q && !String(c.name || '').toLowerCase().includes(q)
        && !String(c.description || '').toLowerCase().includes(q)
        && !stratLabel(c.strategy).toLowerCase().includes(q)
        && !(Array.isArray(c.tags) && c.tags.some((t) => String(t).toLowerCase().includes(q)))
        && !targetsOf(c).some((t) => t.target.toLowerCase().includes(q))) return false;
      if (C.filter === 'all') return true;
      const h = healthOf(c);
      if (C.filter === 'healthy') return h.kind === 'ok';
      if (C.filter === 'degraded') return h.kind === 'warn' || h.kind === 'err';
      return h.kind === 'unknown' || h.kind === 'off';
    });
    rows = rows.slice().sort((a, b) => {
      let d = 0;
      if (C.sort === 'name') d = String(a.name).localeCompare(String(b.name));
      else if (C.sort === 'targets') d = targetsOf(a).length - targetsOf(b).length;
      else if (C.sort === 'strategy') d = stratLabel(a.strategy).localeCompare(stratLabel(b.strategy));
      else if (C.sort === 'status') { const rank = { err: 0, warn: 1, unknown: 2, off: 3, ok: 4 }; d = rank[healthOf(a).kind] - rank[healthOf(b).kind]; }
      else d = (C.lastUsed.get(a.name) || 0) - (C.lastUsed.get(b.name) || 0);
      return d * C.dir || String(a.name).localeCompare(String(b.name));
    });
    return rows;
  }

  function stepFlags(t) {
    const flags = [];
    if (t.enabled === false) flags.push('off');
    if (t.connectionId) flags.push('pinned account');
    if (t.allowedConnectionIds && t.allowedConnectionIds.length) flags.push(`${t.allowedConnectionIds.length}-account subset`);
    if (nestedNameOf(t.target)) flags.push('nested combo');
    if (t.quota) flags.push('backup only');
    if (t.hidden) flags.push('hidden');
    if (t.schedule) flags.push('set hours');
    if (Number(t.weight) > 0) flags.push(`weight ${t.weight}`);
    return flags;
  }

  function cardHtml(c) {
    const h = healthOf(c);
    const health = COMBO_HEALTH.get(c.name) || null;
    const targets = targetsOf(c);
    const enabled = targets.filter((t) => t.enabled !== false);
    const providers = new Set(targets.filter((t) => !nestedNameOf(t.target)).map((t) => String(t.target).split('/')[0]).filter(Boolean));
    const pinned = targets.filter((t) => t.connectionId).length;
    const subset = targets.filter((t) => t.allowedConnectionIds && t.allowedConnectionIds.length).length;
    const nested = targets.filter((t) => nestedNameOf(t.target)).length;
    const ro = c.source === 'config';
    const tags = Array.isArray(c.tags) ? c.tags.filter(Boolean) : [];
    const preview = targets.slice(0, 4);
    const resolved = health && Array.isArray(health.resolved) ? health.resolved.length : null;
    const requests = health ? Number(health.requests) || 0 : null;
    const success = health && requests ? pct(health.success_rate) : '—';
    const latency = health && requests ? `${nf(health.avg_latency_ms)} ms` : '—';
    const errors = health ? nf(health.errors) : '—';
    const reachPct = h.total ? Math.round((h.reach / h.total) * 100) : 0;
    const refs = referrersOf(c.name, c.id);
    return `<article class="cb-card${c.enabled === false ? ' is-off' : ''}" data-id="${esc(c.id)}">
      <div class="cb-card-head">
        <div class="cb-card-title">
          <button type="button" class="cb-name-btn" data-act="open" title="Open live routing for ${esc(c.name)}">${esc(c.name)}</button>
          <div class="cb-card-sub">
            <span class="ui-chip accent">${esc(stratLabel(c.strategy))}</span>
            <span class="ui-chip">${targets.length} step${targets.length === 1 ? '' : 's'}</span>
            <span class="ui-chip">${providers.size} provider${providers.size === 1 ? '' : 's'}</span>
            ${pinned ? `<span class="ui-chip">${pinned} pinned</span>` : ''}
            ${subset ? `<span class="ui-chip">${subset} subset</span>` : ''}
            ${nested ? `<span class="ui-chip">${nested} nested</span>` : ''}
            ${refs.length ? `<span class="ui-chip" title="Nested as a step in: ${esc(referrerText(refs))}">nested in ${refs.length}</span>` : ''}
            ${ro ? '<span class="ui-chip">config</span>' : ''}
            ${tags.slice(0, 3).map((t) => `<span class="ui-chip">${esc(t)}</span>`).join('')}${tags.length > 3 ? `<span class="ui-chip" title="${esc(tags.slice(3).join(', '))}">+${tags.length - 3} tags</span>` : ''}
          </div>
        </div>
        <label class="cb-switch-wrap" title="${ro ? 'Config combos are read-only' : (c.enabled === false ? 'Enable combo' : 'Disable combo')}">
          <span>${c.enabled === false ? 'Off' : 'On'}</span>
          <span class="ui-switch"><input type="checkbox" data-act="toggle" role="switch" ${c.enabled === false ? '' : 'checked'} ${ro ? 'disabled' : ''}
            aria-label="${c.enabled === false ? 'Enable' : 'Disable'} ${esc(c.name)}" /></span>
        </label>
      </div>
      ${c.description ? `<div class="ui-small ui-muted">${esc(c.description)}</div>` : ''}
      ${targets.length ? `<ol class="cb-steps-preview">${preview.map((t, i) => {
        const flags = stepFlags(t);
        return `<li><span class="cb-step-no">${i + 1}</span>
          <span class="cb-step-target" title="${esc(t.target)}">${esc(stepTitle(t))}</span>
          ${flags.length ? `<span class="ui-chip">${esc(flags.join(' · '))}</span>` : ''}</li>`;
      }).join('')}${targets.length > preview.length ? `<li class="cb-step-more">+${targets.length - preview.length} more steps${enabled.length !== targets.length ? ` · ${enabled.length} on` : ''}</li>` : ''}</ol>`
        : '<div class="ui-small ui-muted">No steps yet — this combo routes to nothing.</div>'}
      <div class="cb-health">
        <div class="cb-health-row">
          <span class="ui-chip ${chipClass(h)}" title="Provider-circuit reachable out of resolved candidates (nested combos expand, so this can differ from the step count). Account pin/subset and quota gates are not counted here — Test routing shows those skip reasons.">${dot(h)}${esc(h.label)}${h.total ? ` ${h.reach}/${h.total} resolved` : ''}</span>
          <span>${resolved == null ? '—' : resolved >= 12 ? 'Resolves to at least 12 steps now (health check lists the first 12)' : `Resolves to ${resolved} step${resolved === 1 ? '' : 's'} now`}</span>
        </div>
        ${h.total ? `<div class="cb-health-bar ${chipClass(h)}" role="img" aria-label="${h.reach} of ${h.total} resolved candidates provider-reachable; account and quota gates not included"><span style="width:${reachPct}%"></span></div>` : ''}
      </div>
      <div class="cb-stats" aria-label="Usage for ${esc(c.name)}">
        <div class="cb-stat"><span>Requests</span><b>${requests == null ? '—' : nf(requests)}</b></div>
        <div class="cb-stat"><span>Success</span><b>${esc(success)}</b></div>
        <div class="cb-stat"><span>Avg latency</span><b>${esc(latency)}</b></div>
        <div class="cb-stat" title="Newest use in the last 200 trace entries; older use is not shown"><span>Last used*</span><b>${esc(ago(C.lastUsed.get(c.name)))}</b></div>
      </div>
      ${health ? `<div class="ui-small ui-muted">${errors} error${Number(health.errors) === 1 ? '' : 's'} all-time (cumulative counters, not a recent window)</div>` : ''}
      <div class="cb-card-foot">
        <button type="button" class="ui-btn ghost cb-test-btn" data-act="test" aria-label="Test routing for ${esc(c.name)}">${ICON('bolt')}Test routing</button>
        <button type="button" class="ui-btn ghost sm" data-act="open">Live</button>
        <span class="ui-spacer"></span>
        <button type="button" class="ui-iconbtn" data-act="dup" title="Duplicate" aria-label="Duplicate ${esc(c.name)}">${ICON('content_copy')}</button>
        <button type="button" class="ui-iconbtn" data-act="edit" title="${ro ? 'Config combos are read-only' : 'Edit'}" aria-label="Edit ${esc(c.name)}" ${ro ? 'disabled' : ''}>${ICON('edit')}</button>
        <button type="button" class="ui-iconbtn" data-act="del" title="${ro ? 'Config combos are read-only' : 'Delete'}" aria-label="Delete ${esc(c.name)}" ${ro ? 'disabled' : ''}>${ICON('delete')}</button>
      </div>
    </article>`;
  }

  function skeletonCards(n) {
    return `<div class="cb-grid" aria-hidden="true">${Array.from({ length: n }, () => `<div class="cb-card cb-skel-card">
      <div class="ui-skel" style="width:55%"></div><div class="ui-skel" style="width:80%"></div>
      <div class="ui-skel" style="width:100%"></div><div class="ui-skel" style="width:90%"></div>
      <div class="ui-skel" style="width:65%"></div></div>`).join('')}</div>`;
  }

  function loadErrorHtml() {
    if (!C.loadErrors.length) return '';
    return `<div class="ui-error" role="alert" style="margin:var(--sp-3)">Some combo data failed to load, so parts of this page may be empty or stale: ${esc(C.loadErrors.join(' · '))}
      <button type="button" class="ui-btn ghost sm" id="cb-retry">Retry</button></div>`;
  }
  function renderCombosBody() {
    const host = $('cb-body');
    if (!host) return;
    if (C.status === 'loading' && !C.combos.length) { host.innerHTML = skeletonCards(6); return; }
    if (C.status === 'error' && !C.combos.length) {
      host.innerHTML = `<div style="padding:var(--sp-4)">
        <div class="ui-error" role="alert">Could not load combos — ${esc(C.error)}</div>
        <div style="margin-top:var(--sp-3)"><button type="button" class="ui-btn" id="cb-retry">${ICON('refresh')}Retry</button></div>
      </div>`;
      return;
    }
    if (!C.combos.length) {
      host.innerHTML = `<div class="ui-empty">${ICON('account_tree')}
        <div>No combos yet.</div>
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
    const win = window.ui.window(rows, C.page, 24);
    C.page = win.page;
    host.innerHTML = loadErrorHtml()
      + `<div class="ui-small ui-muted" style="padding:var(--sp-3) var(--sp-3) 0">Health counts resolved candidates, not steps. *Last used comes from the newest 200 trace entries.</div>`
      + `<div class="cb-grid">${win.rows.map(cardHtml).join('')}</div>` + window.ui.pager(win, 'Combo pages');
  }

  function renderPresets() {
    const body = $('cb-tpl-body');
    if (!body) return;
    const count = $('cb-tpl-count');
    if (count) count.textContent = String(C.presets.length || 0);
    if (!C.presets.length) {
      body.innerHTML = `<div class="ui-empty ui-small">No auto-routing templates.</div>`;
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
          <button type="button" class="ui-iconbtn" data-tpl="${esc(t.id)}" data-strategy="${esc(t.strategy || 'weighted')}" title="Create combo from template" aria-label="Create combo from ${esc(t.id)}">${ICON('content_copy')}</button>
        </div></td>
      </tr>`).join('')}</tbody></table></div>`;
  }

  async function loadCombos() {
    const gen = ++loadGen;
    C.status = 'loading';
    syncToolbar();
    renderCombosBody();
    let managed = null;
    try {
      managed = await api('/v1/combos/managed');
    } catch (e) {
      if (gen !== loadGen) return;
      C.status = 'error';
      C.error = (e && e.message) || 'request failed';
      syncToolbar();
      renderCombosBody();
      return;
    }
    // Secondary failures are named, not swallowed into "empty": a failed
    // connections load must not look like "no accounts exist" when the
    // editor validates pins against it.
    const secondary = async (label, path) => {
      try { return { value: await api(path), error: '' }; }
      catch (e) { return { value: null, error: `${label} (${(e && e.message) || 'request failed'})` }; }
    };
    const [healthR, traceR, modelsR, presetsR, connsR] = await Promise.all([
      secondary('health', '/v1/combo-health'),
      secondary('recent trace', '/v1/routing/trace?limit=200'),
      secondary('models', '/v1/models'),
      secondary('templates', '/v1/combo-presets'),
      secondary('accounts', '/v1/provider-connections'),
    ]);
    if (gen !== loadGen) return;
    const health = healthR.value; const trace = traceR.value; const models = modelsR.value;
    const presets = presetsR.value; const conns = connsR.value;
    C.loadErrors = [healthR, traceR, modelsR, presetsR, connsR].map((r) => r.error).filter(Boolean);
    C.connectionsLoaded = !connsR.error;
    C.connections = Array.isArray(conns) ? conns : ((conns && conns.connections) || []);
    C.combos = Array.isArray(managed && managed.combos) ? managed.combos : [];
    COMBO_HEALTH = new Map(((health && health.combos) || []).map((h) => [h.combo, h]));
    C.sampled = Number(health && health.sampled) || 0;
    C.lastUsed = lastUsedFrom(trace);
    C.modelMeta = new Map(((models && models.data) || [])
      .filter((m) => m && m.id)
      .map((m) => [String(m.id), m]));
    C.models = [...C.modelMeta.keys()].sort();
    C.presets = (presets && presets.templates) || [];
    C.status = 'ready';
    C.error = '';
    syncToolbar();
    syncFilter();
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

  // ── drawer shell (shared by the editor and the test routing) ─────────
  // Registered in the shared overlay stack and closed on SPA navigation:
  // previously the document keydown listener survived navigation, so
  // Escape on the next page was swallowed restoring focus to a detached
  // opener, and initial focus landed on Close.
  let drawerAbort = null;
  let drawerOpener = null;
  let drawerOverlay = null;
  let drawerPrevOverflow = '';

  function drawerFocusables(root) {
    const items = [...root.querySelectorAll(
      'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]),'
      + ' textarea:not([disabled]), summary, [contenteditable="true"], [tabindex]:not([tabindex="-1"])')]
      .filter((el) => !el.hidden && !el.closest('[aria-hidden="true"]')
        && el.getClientRects().length && getComputedStyle(el).visibility !== 'hidden');
    const seenRadio = new Set();
    return items.filter((el) => {
      if (el.type !== 'radio' || !el.name) return true;
      if (seenRadio.has(el.name)) return el.checked;
      seenRadio.add(el.name);
      return true;
    });
  }

  function closeDrawer(opts) {
    const node = document.getElementById('cb-drawer');
    const wasOpen = !!node;
    if (node) node.remove();
    if (drawerAbort) { drawerAbort.abort(); drawerAbort = null; }
    if (drawerOverlay) { drawerOverlay.release(); drawerOverlay = null; }
    if (wasOpen) document.documentElement.style.overflow = drawerPrevOverflow || '';
    if (window.uiCloseSelects) window.uiCloseSelects();
    const restore = !opts || opts.restoreFocus !== false;
    const opener = drawerOpener;
    drawerOpener = null;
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

  function openDrawer(title, bodyHtml, footHtml) {
    closeDrawer({ restoreFocus: false });
    const host = document.getElementById('page') || document.body;
    const wrap = document.createElement('div');
    wrap.className = 'ui-scrim';
    wrap.id = 'cb-drawer';
    wrap.innerHTML = `<div class="ui-drawer" role="dialog" aria-modal="true" aria-labelledby="cb-drawer-title" tabindex="-1">
      <div class="ui-drawer-head"><h2 id="cb-drawer-title">${esc(title)}</h2>
        <button type="button" class="ui-iconbtn" data-close="1" aria-label="Close" style="margin-left:auto">${ICON('close')}</button>
      </div>
      <div class="ui-drawer-body">${bodyHtml}</div>
      <div class="ui-drawer-foot">${footHtml}</div>
    </div>`;
    host.appendChild(wrap);
    drawerOpener = document.activeElement;
    drawerOverlay = window.uiOverlay ? window.uiOverlay.push(wrap, 'drawer') : null;
    drawerPrevOverflow = document.documentElement.style.overflow;
    document.documentElement.style.overflow = 'hidden';
    (window.__pageCleanups = window.__pageCleanups || []).push(() => {
      if (document.getElementById('cb-drawer') === wrap) closeDrawer({ restoreFocus: false });
    });
    drawerAbort = new AbortController();
    const ac = drawerAbort.signal;
    wrap.addEventListener('click', (e) => { if (e.target === wrap) closeDrawer(); }, { signal: ac });
    wrap.querySelectorAll('[data-close="1"]').forEach((b) => b.addEventListener('click', () => closeDrawer(), { signal: ac }));
    document.addEventListener('keydown', (e) => {
      if (drawerOverlay && !drawerOverlay.isTop()) return;
      if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); closeDrawer(); return; }
      if (e.key !== 'Tab') return;
      const items = drawerFocusables(wrap);
      if (!items.length) { e.preventDefault(); wrap.querySelector('.ui-drawer').focus(); return; }
      const first = items[0];
      const last = items[items.length - 1];
      if (e.shiftKey && (document.activeElement === first || !wrap.contains(document.activeElement))) {
        e.preventDefault(); last.focus();
      } else if (!e.shiftKey && (document.activeElement === last || !wrap.contains(document.activeElement))) {
        e.preventDefault(); first.focus();
      }
    }, { signal: ac, capture: true });
    const initial = wrap.querySelector('.ui-drawer-body input, .ui-drawer-body select, .ui-drawer-body textarea')
      || drawerFocusables(wrap).find((el) => el.dataset.close !== '1')
      || wrap.querySelector('.ui-drawer');
    try { initial.focus(); } catch (e) { /* noop */ }
    return wrap;
  }

  // ── combo editor (Preact, slice 5) ───────────────────────────────────
  // Full-page editor mounted from this already-embedded classic file via
  // dynamic import (same pattern as logs) — no new page file, so no
  // dashboard.rs embed trap. Fixes the data-loss bugs from the audit:
  // per-target label/enabled/schedule are read, editable, and sent back;
  // unsupported strategies are no longer offered. Wire format unchanged:
  // POST /v1/combos/managed with providers mirror + structured targets.
  const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
  let editorSeq = 0;

  function editorTargets(existing) {
    return targetsOf(existing).map((t) => ({ ...t, uid: ++editorSeq }));
  }

  async function openEditor(existing) {
    // The editor is a destination: push an entry so mouse/browser Back
    // returns to the combos list instead of the previous page entirely.
    try { history.pushState(null, '', location.pathname + '?edit='
      + encodeURIComponent(existing && existing.name ? existing.name : 'new')); } catch (e) {}
    pageCss();
    const host = document.getElementById('cb-page') || document.getElementById('page');
    if (!host) return;
    host.innerHTML = '<div class="ui-page"><div class="ui-skel" style="height:22px;width:40%"></div></div>';
    let kit, render;
    try {
      kit = await import('../ui/kit.js');
      ({ render } = await import('preact'));
    } catch (e) {
      host.innerHTML = `<div class="ui-page"><div class="ui-error" role="alert">Editor failed to load — ${esc((e && e.message) || e)} <button type="button" class="ui-btn ghost" onclick="location.reload()">Retry</button></div></div>`;
      return;
    }
    const { html, useState, useEffect, useRef, PageHeader, Card, Button, Badge, Empty, ErrorBox, Icon, ShareBar, SwitchField } = kit;
    const isNew = !(existing && existing.id && !String(existing.id).startsWith('config:'));
    const initial = {
      id: isNew ? '' : existing.id,
      name: existing ? existing.name : '',
      strategy: canonicalStrategy(existing && existing.strategy),
      migratedFrom: existing && savedStrategy(existing.strategy) !== canonicalStrategy(existing.strategy) ? savedStrategy(existing.strategy) : '',
      enabled: existing ? existing.enabled !== false : true,
      // Raw text while editing; split into tags only on save, so typing a
      // comma (or a trailing space) is not eaten by a re-render.
      tagsText: existing && Array.isArray(existing.tags) ? existing.tags.map(String).filter(Boolean).join(', ') : '',
      description: (existing && existing.description) || '',
      maxRetries: Number(existing && (existing.max_retries ?? existing.maxRetries)) || 0,
      retryDelayMs: Number(existing && (existing.retry_delay_ms ?? existing.retryDelayMs)) || 0,
      failoverOn429: !existing || (existing.failover_on_429 ?? existing.failoverOn429) !== false,
      createdAtMs: Number(existing && (existing.created_at_ms ?? existing.createdAtMs)) || 0,
      targets: editorTargets(existing),
    };
    const zones = (() => {
      try { return Intl.supportedValuesOf('timeZone'); } catch (_) {
        return ['UTC', 'Europe/London', 'Europe/Berlin', 'America/New_York', 'America/Chicago', 'America/Los_Angeles', 'Asia/Tehran', 'Asia/Dubai', 'Asia/Tokyo', 'Australia/Sydney'];
      }
    })();
    const localZone = (() => { try { return Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC'; } catch (_) { return 'UTC'; } })();

    const tzFormatters = new Map();
    function scheduleActiveNow(s) {
      if (!s) return true;
      try {
        if (!tzFormatters.has(s.timezone)) {
          tzFormatters.set(s.timezone, new Intl.DateTimeFormat('en-US', { timeZone: s.timezone, weekday: 'short', hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }));
        }
        const parts = tzFormatters.get(s.timezone).formatToParts(new Date());
        const get = (t) => (parts.find((p) => p.type === t) || {}).value || '';
        const today = get('weekday');
        const time = `${get('hour').padStart(2, '0')}:${get('minute').padStart(2, '0')}`;
        const yesterday = DAYS[(DAYS.indexOf(today) + 6) % 7];
        return s.windows.some((w) => w.start < w.end
          ? w.days.includes(today) && time >= w.start && time < w.end
          : (w.days.includes(today) && time >= w.start) || (w.days.includes(yesterday) && time < w.end));
      } catch (_) { return false; }
    }

    function Editor() {
      const [st, setSt] = useState(initial);
      const [err, setErr] = useState('');
      const [saveWarn, setSaveWarn] = useState(null);
      const [saving, setSaving] = useState(false);
      const [addQ, setAddQ] = useState('');
      const [openUid, setOpenUid] = useState(null);
      const [test, setTest] = useState(null);
      const [testing, setTesting] = useState(false);
      const [probe, setProbe] = useState(null);
      const [picked, setPicked] = useState([]);
      const [bulk, setBulk] = useState('');
      const [bulkErr, setBulkErr] = useState('');
      const [openNested, setOpenNested] = useState([]);
      const [stepShow, setStepShow] = useState(50);
      const [stepQ, setStepQ] = useState('');
      const [acctQ, setAcctQ] = useState({});
      const [dirty, setDirty] = useState(false);
      const [probeInfo, setProbeInfo] = useState('');
      const probeAbort = useRef(null);
      const dragUid = useRef(null);
      // Any edit invalidates dry-run/probe results: they described the
      // previous draft, not this one.
      const touched = () => { setSaveWarn(null); setDirty(true); setTest(null); setProbe(null); };
      const patch = (p) => { touched(); setSt((s) => ({ ...s, ...p })); };
      const patchTarget = (uid, p) => { touched(); setSt((s) => ({ ...s, targets: s.targets.map((t) => (t.uid === uid ? { ...t, ...p } : t)) })); };
      const connMap = new Map(C.connections.map((c) => [String(c.id), c]));
      const connById = (id) => connMap.get(String(id)) || null;
      const connLabel = (c) => `${c.name || c.id} · ${c.provider}${c.enabled === false ? ' (disabled)' : ''}`;
      const pinOptions = (t) => {
        const prov = String(t.target || '').split('/')[0];
        const same = C.connections.filter((c) => c.provider === prov);
        return same.length ? same : C.connections;
      };
      // Target prefixes can differ from the provider id accounts carry, so
      // the all-accounts fallback stays — but say so instead of silently
      // offering other providers' accounts as if they belonged here.
      const pinFallback = (t) => {
        const prov = String(t.target || '').split('/')[0];
        return !!prov && C.connections.length > 0 && !C.connections.some((c) => c.provider === prov);
      };
      // Why a pin/subset would be rejected on save, in plain words, or ''.
      // Mirrors the backend write check: unknown accounts always block;
      // a wrong-provider account blocks when the step's provider has
      // accounts of its own (a prefix-only target may legitimately pin
      // an account whose provider id differs from the prefix).
      const restrictionProblem = (t) => {
        const ids = t.connectionId ? [t.connectionId] : (t.allowedConnectionIds || []);
        if (!ids.length) return '';
        if ((t.allowedConnectionIds || []).length > MAX_SUBSET)
          return `subset has ${t.allowedConnectionIds.length} accounts — at most ${MAX_SUBSET} are accepted`;
        if (!C.connectionsLoaded) return 'accounts failed to load, so this pin/subset cannot be checked';
        const prov = String(t.target || '').split('/')[0];
        const scoped = C.connections.some((c) => c.provider === prov);
        for (const id of ids) {
          const conn = connById(id);
          if (!conn) return `account “${id}” does not exist`;
          if (scoped && !nestedNameOf(t.target) && conn.provider !== prov)
            return `account “${conn.name || id}” belongs to ${conn.provider}, not ${prov}`;
        }
        return '';
      };
      const unsupported = !isKnownStrategy(st.strategy);
      const weightTotal = st.targets.reduce((a, t) => a + (Number(t.weight) || 0), 0);
      const enabledCount = st.targets.filter((t) => t.enabled !== false).length;
      const activeNow = st.targets.filter((t) => t.enabled !== false && scheduleActiveNow(t.schedule)).length;

      const validate = () => {
        const name = st.name.trim();
        if (!/^[A-Za-z0-9_\-./]+$/.test(name)) return 'Use letters, numbers and - _ . / for the combo name.';
        if (name.length > 120) return 'Combo name is longer than 120 characters.';
        if (/^(combo\/)?auto(\/|$)/.test(name)) return 'Names starting with auto are reserved by the built-in router.';
        if (unsupported) return `Strategy “${st.strategy}” is not supported. Pick a supported strategy.`;
        if (!st.targets.length) return 'Add at least one target before saving.';
        if (st.targets.some((t) => nestedNameOf(t.target) === name))
          return `“${name}” cannot contain itself as a step — remove the self-reference.`;
        const cycle = cyclePath(name, st.targets);
        if (cycle) return `Nested combo cycle: ${cycle.join(' → ')}. Remove one link before saving.`;
        const seen = new Set();
        for (const t of st.targets) {
          // Effective routing identity: order inside a subset/schedule
          // does not matter, and a variant that differs in weight,
          // on/off or hidden is a real variant, not a duplicate.
          const schedKey = t.schedule ? JSON.stringify({ tz: t.schedule.timezone, mode: t.schedule.mode || '',
            windows: t.schedule.windows.map((w) => `${[...w.days].sort().join('')}${w.start}-${w.end}`).sort() }) : '';
          const key = [t.target.trim().toLowerCase(), t.connectionId || '',
            [...(t.allowedConnectionIds || [])].sort().join(','), t.quota ? 'quota' : '', schedKey,
            Number(t.weight) || 0, t.enabled === false ? 'off' : 'on', t.hidden ? 'hidden' : ''].join('|');
          if (seen.has(key)) return `Duplicate step “${t.target.trim()}” — identical to an earlier step in target, account restriction, quota flag, schedule, weight and on/off. Vary one of those, or remove it.`;
          seen.add(key);
        }
        if (st.targets.length > 1024) return 'A combo accepts at most 1024 steps.';
        if ((st.description || '').length > 500) return 'Description is longer than 500 characters.';
        if (!(Number(st.maxRetries) >= 0 && Number(st.maxRetries) <= 5)) return 'Retries must be between 0 and 5.';
        if (!(Number(st.retryDelayMs) >= 0 && Number(st.retryDelayMs) <= 30000)) return 'Retry delay must be between 0 and 30000 ms.';
        // A managed combo may shadow a same-name config combo (dispatch
        // prefers the enabled managed one); only another managed combo
        // with the same name blocks saving. Without this, a shadowed
        // managed combo could never be edited at all.
        if (C.combos.some((c) => c.source !== 'config' && c.name.toLowerCase() === name.toLowerCase() && String(c.id) !== String(st.id)))
          return `A combo named “${name}” already exists — pick another name.`;
        if (st.targets[0] && st.targets[0].quota)
          return 'First step is quota-only, so it can never trigger — move it after a normal step.';
        for (let i = 0; i < st.targets.length; i++) {
          const t = st.targets[i];
          if (!t.target.trim() || t.target.trim().length > 200) return `Step ${i + 1} target is empty or longer than 200 characters.`;
          if (!(Number(t.weight) >= 0 && Number(t.weight) <= 100)) return `Step ${i + 1} weight must be between 0 and 100.`;
          if ((t.label || '').length > 120) return `Step ${i + 1} label is longer than 120 characters.`;
          if ((t.connectionId || '').length > 200) return `Step ${i + 1} pinned account id is longer than 200 characters.`;
          if (t.connectionId && t.allowedConnectionIds && t.allowedConnectionIds.length)
            return `Step ${i + 1} sets both a pinned account and an account subset — keep only one.`;
          if (new Set(t.allowedConnectionIds || []).size !== (t.allowedConnectionIds || []).length)
            return `Step ${i + 1} lists the same account twice in its subset.`;
          const rp = restrictionProblem(t);
          if (rp) return `Step ${i + 1} (${t.target.trim()}): ${rp}. Saving is blocked until you clear or fix that pin/subset — it is not skipped quietly.`;
          if (t.schedule) {
            const s = t.schedule;
            if (!s.timezone.trim() || s.timezone.trim().length > 80) return `Step ${i + 1}: active hours need a time zone (max 80 characters).`;
            try { new Intl.DateTimeFormat('en-US', { timeZone: s.timezone.trim() }); } catch (_) { return `Step ${i + 1}: unknown time zone “${s.timezone}”.`; }
            if (!s.windows.length || s.windows.length > 32) return `Step ${i + 1}: active hours need 1–32 windows.`;
            for (let j = 0; j < s.windows.length; j++) {
              const w = s.windows[j];
              if (!w.days.length) return `Step ${i + 1}, window ${j + 1} has no days.`;
              if (!/^([01]\d|2[0-3]):[0-5]\d$/.test(w.start)) return `Step ${i + 1}, window ${j + 1} start must be HH:mm.`;
              if (w.end !== '24:00' && !/^([01]\d|2[0-3]):[0-5]\d$/.test(w.end)) return `Step ${i + 1}, window ${j + 1} end must be HH:mm (or 24:00).`;
              if (w.start === w.end) return `Step ${i + 1}, window ${j + 1} end must differ from start.`;
            }
          }
        }
        return '';
      };

      // One payload shape for save and for the unsaved dry-run, so Test
      // routing resolves exactly what Save would store.
      const comboPayload = () => ({
        id: st.id,
        ...(initial.createdAtMs ? { created_at_ms: initial.createdAtMs } : {}),
        name: st.name.trim(),
        strategy: st.strategy,
        enabled: st.enabled,
        tags: st.tagsText.split(',').map((s) => s.trim()).filter(Boolean),
        ...(st.description && st.description.trim() ? { description: st.description.trim() } : {}),
        max_retries: Math.trunc(Number(st.maxRetries) || 0),
        retry_delay_ms: Math.trunc(Number(st.retryDelayMs) || 0),
        failover_on_429: st.failoverOn429 !== false,
        providers: st.targets.filter((t) => t.enabled !== false).map((t) => t.target.trim()),
        models: [],
        targets: st.targets.map((t) => ({
          target: t.target.trim(),
          weight: Number(t.weight) || 0,
          hidden: !!t.hidden,
          fallback_only_on_quota_exhaustion: !!t.quota,
          enabled: t.enabled !== false,
          ...(t.label && t.label.trim() ? { label: t.label.trim() } : {}),
          ...(t.connectionId ? { connection_id: t.connectionId } : {}),
          ...(t.allowedConnectionIds && t.allowedConnectionIds.length
            ? { allowed_connection_ids: [...t.allowedConnectionIds] } : {}),
          ...(t.schedule ? { schedule: { timezone: t.schedule.timezone.trim(), ...(t.schedule.mode ? { mode: t.schedule.mode } : {}), windows: t.schedule.windows.map((w) => ({ days: [...w.days], start: w.start, end: w.end })) } } : {}),
        })),
      });
      const remapParents = async (oldName, newName, refs) => {
        let done = 0; const failed = [];
        for (const parent of refs) {
          const targets = targetsOf(parent).map((t) => {
            const n = nestedNameOf(t.target);
            const target = n === oldName ? (String(t.target).startsWith('combo/') ? `combo/${newName}` : newName) : t.target;
            return { target, weight: Number(t.weight) || 0, hidden: !!t.hidden,
              fallback_only_on_quota_exhaustion: !!t.quota, enabled: t.enabled !== false,
              ...(t.label ? { label: t.label } : {}), ...(t.schedule ? { schedule: t.schedule } : {}),
              ...(t.connectionId ? { connection_id: t.connectionId } : {}),
              ...(t.allowedConnectionIds && t.allowedConnectionIds.length ? { allowed_connection_ids: t.allowedConnectionIds } : {}) };
          });
          try {
            await api('/v1/combos/managed', { method: 'POST', headers: { 'content-type': 'application/json' },
              body: JSON.stringify({ id: parent.id, name: parent.name, strategy: canonicalStrategy(parent.strategy),
                enabled: parent.enabled !== false,
                ...(Array.isArray(parent.tags) ? { tags: parent.tags.map(String).filter(Boolean) } : {}),
                ...(parent.description ? { description: parent.description } : {}),
                max_retries: Number(parent.max_retries ?? parent.maxRetries) || 0,
                retry_delay_ms: Number(parent.retry_delay_ms ?? parent.retryDelayMs) || 0,
                failover_on_429: (parent.failover_on_429 ?? parent.failoverOn429) !== false,
                providers: targets.filter((t) => t.enabled !== false).map((t) => t.target), models: [], targets }) });
            done++;
          } catch (e) { failed.push(`${parent.name}: ${(e && e.message) || 'failed'}`); }
        }
        return { done, failed };
      };
      const save = async () => {
        // Synchronous re-entry guard BEFORE any confirm await: a
        // double-click during the dialog used to POST twice.
        if (save.__busy) return;
        save.__busy = true;
        try { await saveInner(); } finally { save.__busy = false; }
      };
      const saveInner = async () => {
        const problem = validate();
        if (problem) { setErr(problem); return; }
        const renamedFrom = initial.name && st.name.trim() !== initial.name ? initial.name : '';
        const refs = renamedFrom ? referrersOf(renamedFrom, st.id) : [];
        let remap = false;
        if (refs.length) {
          if (!await window.uiConfirmDialog('Rename breaks nested steps',
            `${refs.length} combo${refs.length === 1 ? ' nests' : 's nest'} “${renamedFrom}” as a step: ${referrerText(refs)}. Their steps point at the old name. Continue with the rename?`, 'Rename')) return;
          remap = await window.uiConfirmDialog('Update parent combos?',
            `Update ${refs.length} parent combo${refs.length === 1 ? '' : 's'} to nest “${st.name.trim()}” instead? Choosing Cancel saves the rename only and leaves those steps broken.`, 'Update parents');
        }
        setErr(''); setSaveWarn(null); setSaving(true);
        const name = st.name.trim();
        const payload = comboPayload();
        try {
          const res = await api('/v1/combos/managed', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(payload) });
          const outcome = saveOutcome(name, st.id ? 'saved' : 'created', res);
          if (outcome.dead) {
            // The rename itself saved, so a confirmed parent remap must
            // still run — returning here left parents nesting the old
            // name after the operator explicitly chose to update them.
            let remapNote = '';
            if (remap && refs.length) {
              const r = await remapParents(renamedFrom, name, refs);
              remapNote = r.failed.length
                ? ` Updated ${r.done} parent${r.done === 1 ? '' : 's'} to the new name; failed: ${r.failed.join(' · ')}.`
                : ` Updated ${r.done} parent combo${r.done === 1 ? '' : 's'} to the new name.`;
            } else if (refs.length) {
              remapNote = ` Warning: ${referrerText(refs)} still nest the old name “${renamedFrom}” and will not resolve that step.`;
            }
            if (renamedFrom) initial.name = name;
            /* Saved but routes to nothing: stay in the editor with a
               prominent warning instead of a plain success toast + exit.
               Adopt the saved id so fixing and re-saving updates this
               combo rather than creating a second one. */
            if (res && res.combo && res.combo.id) {
              setSt((s) => ({ ...s, id: res.combo.id }));
            }
            setSaving(false);
            setSaveWarn(outcome.msg + remapNote);
            toast(outcome.msg + remapNote, false);
            setTimeout(() => {
              const el = document.getElementById('cb-save-warn');
              if (el) el.focus();
            }, 0);
            return;
          }
          if (remap && refs.length) {
            const r = await remapParents(renamedFrom, name, refs);
            toast(r.failed.length
              ? `${outcome.msg} — updated ${r.done} parent${r.done === 1 ? '' : 's'}; failed: ${r.failed.join(' · ')}`
              : `${outcome.msg} — updated ${r.done} parent combo${r.done === 1 ? '' : 's'} to the new name`, !r.failed.length);
          } else if (refs.length) {
            toast(`${outcome.msg} — warning: ${referrerText(refs)} still nest the old name “${renamedFrom}” and will not resolve that step`, false);
          } else toast(outcome.msg);
          setPage('combos');
        } catch (e) {
          setErr((e && e.message) || 'Save failed');
          setSaving(false);
        }
      };

      const runTest = async () => {
        const problem = validate();
        if (problem) { setErr(problem); return; }
        setErr(''); setTesting(true); setTest(null); setProbeInfo('Resolving these edits (dry-run)…');
        try {
          const r = await api('/v1/combos/test', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ combo: comboPayload() }) });
          setTest({ candidates: (r && r.candidates) || [], skipReasons: (r && r.skipReasons) || [] });
        } catch (e) { setTest({ error: (e && e.message) || 'Resolve failed' }); }
        setTesting(false); setProbeInfo('');
      };

      const runProbe = async () => {
        const problem = validate();
        if (problem) { setErr(problem); return; }
        setErr('');
        // Count first, so the confirm can state the real fan-out instead
        // of a vague "each candidate account".
        let count = null;
        try {
          const dry = await api('/v1/combos/test', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ combo: comboPayload() }) });
          count = ((dry && dry.candidates) || []).length;
          // Worst case is candidate x eligible sibling accounts, not the
          // candidate count: state it exactly and refuse absurd fan-out
          // from the dashboard (server-side cap is ledgered to backend).
          const worst = ((dry && dry.candidates) || []).reduce((sum, c) => {
            if (c.quotaOnly) return sum;
            const subset = Array.isArray(c.allowedConnectionIds) ? c.allowedConnectionIds.map(String) : [];
            const eligible = C.connections.filter((x) => x.enabled !== false && x.provider === c.provider
              && (!c.pinnedConnectionId || String(x.id) === String(c.pinnedConnectionId))
              && (!subset.length || subset.includes(String(x.id)))).length;
            return sum + Math.max(1, eligible);
          }, 0);
          if (worst > 200) {
            setProbe({ error: `Probe would send up to ${worst} upstream requests (${count} candidates x their eligible accounts). That is over the dashboard limit of 200 — narrow the steps or pin/subset accounts first.` });
            return;
          }
          count = `${count} candidate${count === 1 ? '' : 's'}, up to ${worst} upstream request${worst === 1 ? '' : 's'}`;
        } catch (e) { setProbe({ error: (e && e.message) || 'Resolve failed' }); return; }
        if (!await window.uiConfirmDialog('Probe targets',
          `Probe sends 1-token requests: ${count}. A candidate tries its allowed accounts until one answers, so the upstream total can reach that worst case; quota-only and fully restricted candidates are skipped, not probed. Continue?`, 'Probe')) return;
        setTesting(true); setProbe(null);
        setProbeInfo(`Probing ${count}…`);
        const ctl = typeof AbortController !== 'undefined' ? new AbortController() : null;
        probeAbort.current = ctl;
        try {
          const r = await api('/v1/combos/test', { method: 'POST', headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ combo: comboPayload(), execute: true }), ...(ctl ? { signal: ctl.signal } : {}) });
          setProbe({ candidates: (r && r.candidates) || [], skipReasons: (r && r.skipReasons) || [], summary: (r && r.summary) || null });
        } catch (e) {
          setProbe({ error: ctl && ctl.signal.aborted
            ? 'Probe cancelled from this page. Requests already sent upstream may still finish.'
            : ((e && e.message) || 'Probe failed') });
        }
        probeAbort.current = null;
        setTesting(false); setProbeInfo('');
      };
      useEffect(() => {
        const onKey = (e) => { if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') { e.preventDefault(); save(); } };
        document.addEventListener('keydown', onKey);
        return () => document.removeEventListener('keydown', onKey);
      });
      const move = (uid, dir) => { if (stepQ.trim()) return; touched(); setSt((s) => {
        const i = s.targets.findIndex((t) => t.uid === uid);
        const j = i + dir;
        if (i < 0 || j < 0 || j >= s.targets.length) return s;
        const targets = [...s.targets];
        [targets[i], targets[j]] = [targets[j], targets[i]];
        return { ...s, targets };
      }); };
      const dropOn = (uid) => {
        const from = dragUid.current;
        dragUid.current = null;
        if (from == null || from === uid || stepQ.trim()) return;
        touched();
        setSt((s) => {
          const targets = [...s.targets];
          const fi = targets.findIndex((t) => t.uid === from);
          const ti = targets.findIndex((t) => t.uid === uid);
          if (fi < 0 || ti < 0) return s;
          const [item] = targets.splice(fi, 1);
          targets.splice(ti, 0, item);
          return { ...s, targets };
        });
      };
      const addTarget = () => {
        const id = addQ.trim();
        if (!id) return;
        if (nestedNameOf(id) && nestedNameOf(id) === st.name.trim()) { setErr('A combo cannot contain itself as a step.'); return; }
        if (st.targets.length >= 1024) { setErr('A combo accepts at most 1024 steps.'); return; }
        setErr('');
        const uid = ++editorSeq;
        patch({ targets: [...st.targets, { uid, target: id, weight: 0, quota: false, hidden: false, label: '', enabled: true, schedule: null, connectionId: '', allowedConnectionIds: [] }] });
        setAddQ(''); setOpenUid(uid); setStepQ(''); setStepShow((n) => Math.max(n, st.targets.length + 1));
      };

      const addMany = (items) => {
        const norm = items.map((it) => (typeof it === 'string' ? { id: it, weight: 0 } : it));
        // Same rule as manual Add: a target may repeat as a variant
        // (different account, weight, schedule…). Only exact repeats
        // inside this one batch are dropped.
        const batch = new Set();
        const fresh = norm.filter((it) => {
          if (!it.id) return false;
          const k = `${it.id}|${Number(it.weight) || 0}`;
          if (batch.has(k)) return false;
          batch.add(k); return true;
        });
        if (!fresh.length) { setErr('Nothing new to add.'); return 0; }
        if (st.targets.length + fresh.length > 1024) { setErr('A combo accepts at most 1024 steps.'); return 0; }
        setErr('');
        patch({ targets: [...st.targets, ...fresh.map((it) => ({ uid: ++editorSeq, target: it.id, weight: Number(it.weight) || 0, quota: false, hidden: false, label: '', enabled: true, schedule: null, connectionId: '', allowedConnectionIds: [] }))] });
        setStepQ(''); setStepShow((n) => Math.max(n, st.targets.length + fresh.length));
        if (fresh.length < norm.filter((it) => it.id).length) setErr(`Added ${fresh.length}; exact repeats in the same batch were skipped. A repeated target needs a different account, weight, schedule or quota flag before saving.`);
        return fresh.length;
      };
      const addBulk = () => {
        const lines = bulk.split('\n').map((l, i) => ({ line: l.trim(), no: i + 1 })).filter((x) => x.line);
        const ids = []; const errs = [];
        lines.forEach(({ line, no }) => { const i = no - 1;
          const m = line.match(/^([A-Za-z0-9_\-./:]+)(?:\s*=\s*(\d+(?:\.\d+)?))?$/);
          if (!m) errs.push(`Line ${i + 1}: “${line}” is not provider/model or a combo name`);
          else if (!m[1].includes('/') && !nestedComboByName(m[1]))
            errs.push(`Line ${i + 1}: “${line}” is not provider/model and no combo named “${m[1]}” exists`);
          else if (nestedNameOf(m[1]) && nestedNameOf(m[1]) === st.name.trim())
            errs.push(`Line ${i + 1}: a combo cannot contain itself`);
          else ids.push({ id: m[1], weight: m[2] ? Number(m[2]) : 0 });
        });
        setBulkErr(errs.join(' · '));
        if (ids.length && addMany(ids)) setBulk('');
      };
      const myRefs = initial.name ? referrersOf(initial.name, st.id) : [];
      const shadowed = C.combos.some((c) => c.source === 'config' && c.name.toLowerCase() === st.name.trim().toLowerCase());
      const warnings = [
        ...(myRefs.length ? [`Nested as a step in ${myRefs.length} combo${myRefs.length === 1 ? '' : 's'}: ${referrerText(myRefs)}. Renaming, disabling or deleting this combo breaks that step in each parent.`] : []),
        ...(shadowed ? [`A config combo is also named “${st.name.trim()}”. This managed combo shadows it while enabled; disabling this one lets the config combo serve again.`] : []),
        ...st.targets.map((t, i) => {
          const n = nestedOf(t.target);
          if (!n || !n.combo) return '';
          const depth = 1 + comboDepth(n.name);
          const bits = [];
          if (n.combo.enabled === false) bits.push(`step ${i + 1} nests “${n.name}”, which is disabled — that step resolves to nothing`);
          if (depth > 3) bits.push(`step ${i + 1} nests ${depth} levels deep (“${n.name}” and below) — dispatch only follows 3 nested references, so the deepest steps are skipped (parents nesting this combo add more)`);
          return bits.join('; ');
        }).filter(Boolean),
        ...(['p2c', 'random', 'least-used'].includes(st.strategy) && enabledCount < 3
          ? [`${stratLabel(st.strategy)} needs at least 3 enabled targets to mean anything (you have ${enabledCount}).`] : []),
        ...(st.strategy === 'weighted' && weightTotal === 0
          ? ['All weights are 0 — every step gets the tiny floor share, effectively equal. Set weights or pick Round robin.'] : []),
        ...(st.strategy === 'round-robin' && st.targets.some((t) => t.quota)
          ? ['Round robin with quota-only steps: the cursor still lands on them; they only serve after quota exhaustion.'] : []),
        ...(dirty && !isNew ? ['Unsaved changes — Test routing and Probe use these edits; nothing is saved until you press Save.'] : []),
        ...[...new Map(st.targets.map((t) => nestedOf(t.target)).filter((n) => n && !n.virtual && n.strategy !== 'priority')
          .map((n) => [n.name, n])).values()]
          .map((n) => `Nested combo “${n.name}” orders its steps by ${stratLabel(n.strategy)}.`),
        ...(() => { const c = cyclePath(st.name.trim(), st.targets);
          return c ? [`Nested combo cycle: ${c.join(' → ')} — saving is blocked.`] : []; })(),
      ];
      // Context fallback honesty: steps may advertise different context
      // windows. A request larger than a step's window skips that step;
      // if it exceeds the larger window too the request fails — there is
      // no truncation or compression escalation to make it fit. Label the
      // assumed window from catalogue data where available.
      const ctxMemo = new Map();
      const ctxOf = (id, seen) => {
        if (!seen && ctxMemo.has(id)) return ctxMemo.get(id);
        const out = ctxOfInner(id, seen);
        if (!seen) ctxMemo.set(id, out);
        return out;
      };
      const ctxOfInner = (id, seen) => {
        const meta = modelMetaOf(id);
        const direct = meta ? Number(meta.contextWindow || meta.contextLength) || 0 : 0;
        if (direct) return direct;
        const n = nestedOf(id);
        if (n && n.members.length && !(seen && seen.has(n.name))) {
          const next = new Set(seen || []); next.add(n.name);
          const wins = n.members.filter((m) => m.enabled !== false).map((m) => ctxOf(m.target, next)).filter(Boolean);
          return wins.length ? Math.min(...wins) : 0;
        }
        return 0;
      };
      const ctxSteps = st.targets.map((t, i) => ({ i, target: t.target, ctx: ctxOf(t.target) })).filter((x) => x.ctx);
      const ctxDistinct = [...new Set(ctxSteps.map((x) => x.ctx))].sort((a, b) => a - b);
      const capChips = (id) => {
        const parts = capParts(modelMetaOf(id));
        if (!parts.length) return null;
        return html`<span class="cb-caps" aria-label=${'Capabilities: ' + parts.join(', ')}>
          ${parts.map((p) => html`<${Badge}>${p}<//>`)}
        </span>`;
      };
      const addMeta = modelMetaOf(addQ);


      const checklist = [
        ['Name valid and not reserved', /^[A-Za-z0-9_\-./]+$/.test(st.name.trim()) && !/^(combo\/)?auto(\/|$)/.test(st.name.trim())],
        ['Supported strategy', !unsupported],
        [`${enabledCount} enabled target${enabledCount === 1 ? '' : 's'}`, enabledCount > 0],
        [`${activeNow} active right now (schedules applied)`, activeNow > 0],
        ...(st.strategy === 'weighted' ? [[`Weights total ${weightTotal}${weightTotal === 100 ? '' : ' (not 100 — shares still normalise)'}`, weightTotal > 0]] : []),
      ];

      // Window the step list: a combo may hold 1024 steps, and rendering
      // every row (badges, capability chips, nested lookups) on each
      // keystroke makes the editor unusable long before that.
      const stepFilter = stepQ.trim().toLowerCase();
      const stepRows = st.targets.map((t, i) => ({ t, i }))
        .filter(({ t }) => !stepFilter || [t.target, t.label || '', t.connectionId || '',
          ...(t.allowedConnectionIds || []), restrictionText(t),
          nestedNameOf(t.target) ? 'nested combo' : ''].join(' ').toLowerCase().includes(stepFilter));
      const shownSteps = stepRows.slice(0, stepShow);

      return html`
      <div class="ui-page" id="cb-editor">
        <${PageHeader} crumbs=${[{ label: 'Combos', href: '/dashboard/combos' }, { label: isNew ? 'New combo' : `Edit ${initial.name}` }]}
          title=${isNew ? 'New combo' : `Edit ${initial.name}`}
          actions=${html`
            <${Button} variant="ghost" onClick=${(e) => { if (!dirty || window.uiArmConfirm(e.currentTarget, 'Confirm discard')) setPage('combos'); }}>Cancel<//>
            ${dirty ? html`<${Badge} tone="warn">unsaved changes<//>` : null}
            <${Button} variant="ghost" icon="bolt" disabled=${testing || !st.name.trim()} onClick=${runTest}>${testing ? 'Testing…' : 'Test routing'}<//>
            <${Button} variant="ghost" icon="send" disabled=${testing || !st.name.trim()} onClick=${runProbe}>Probe targets (1 token each)<//>
            ${testing && probeInfo ? html`<span class="ui-small ui-muted" role="status">${probeInfo}</span>
              <${Button} variant="ghost" onClick=${() => { if (probeAbort.current) probeAbort.current.abort(); }}>Cancel probe<//>` : null}
            `} />
        ${err ? html`<div class="ui-error" role="alert">${err}</div>` : null}
        ${saveWarn ? html`
        <div class="cb-dead" id="cb-save-warn" role="alert" tabindex="-1">
          <h3><${Icon} name="warning" /> Saved, but this combo resolves to nothing</h3>
          <p>${saveWarn}</p>
          <div class="cb-dead-acts">
            <${Button} variant="ghost" onClick=${() => setSaveWarn(null)}>Keep editing<//>
            <${Button} variant="ghost" onClick=${() => setPage('combos')}>Back to combos anyway<//>
          </div>
        </div>` : null}
        ${unsupported ? html`<div class="ui-error" role="alert">
          Strategy “${st.strategy}” is not supported. Pick a supported strategy before saving.
          <${Button} variant="ghost" sm onClick=${() => patch({ strategy: 'priority' })}>Switch to Priority<//>
        </div>` : null}

        ${warnings.length ? html`<div class="ui-error" role="alert"><ul>${warnings.map((w) => html`<li>${w}</li>`)}</ul></div>` : null}
        ${ctxDistinct.length > 1 ? html`<div class="ui-error" role="alert">
          Mixed context windows across ${ctxSteps.length} step${ctxSteps.length === 1 ? '' : 's'}: ${ctxDistinct.map((v) => `${fmtCtx(v)} ctx ×${ctxSteps.filter((x) => x.ctx === v).length}`).join(' · ')}
          (smallest first: ${ctxSteps.slice().sort((a, b) => a.ctx - b.ctx).slice(0, 3).map((x) => `step ${x.i + 1} (${shortTarget(x.target)}) ${fmtCtx(x.ctx)}`).join(' · ')}${ctxSteps.length > 3 ? ` · +${ctxSteps.length - 3} more` : ''}).
          Requests over ${fmtCtx(ctxDistinct[0])} skip those steps; over ${fmtCtx(ctxDistinct[ctxDistinct.length - 1])} they fail.
        </div>` : ctxSteps.length ? html`<div class="ui-small ui-muted" role="status">
          Context window ${fmtCtx(ctxDistinct[0])} on ${ctxSteps.length} step${ctxSteps.length === 1 ? '' : 's'}. Larger requests skip the step.
        </div>` : null}
        <${Card} title="Basics">
          <div class="cb-form-grid">
            <div class="ui-field">
              <label for="cb-f-name">Combo name</label>
              <input class="ui-input" id="cb-f-name" value=${st.name} placeholder="my-combo" autocomplete="off" spellcheck="false"
                onInput=${(e) => patch({ name: e.currentTarget.value })} />
              <span class="ui-help">Letters, numbers and <code>- _ . /</code>. Callers send this as the model id.</span>
            </div>
            <div class="ui-field cb-strategy-field">
              <span id="cb-f-strategy-label">Strategy</span>
              <div class="cb-strategies" role="radiogroup" aria-labelledby="cb-f-strategy-label">
                ${STRATEGIES.map(([id, label, desc]) => html`
                <label class=${'cb-strategy' + (st.strategy === id ? ' is-on' : '')} key=${id}>
                  <input type="radio" name="cb-strategy" value=${id} checked=${st.strategy === id}
                    onChange=${() => patch({ strategy: id })} />
                  <span><b>${label}</b><span class="ui-help">${desc}</span></span>
                </label>`)}
              </div>
              ${initial.migratedFrom ? html`<span class="ui-help">Saved as “${initial.migratedFrom}”, which always behaved as ${stratLabel(initial.strategy)}. Saving stores the honest name.</span>` : null}
              <span class="ui-help">Strategy orders steps, not accounts.</span>
            </div>
            <div class="ui-field">
              <label for="cb-f-tags">Tags</label>
              <input class="ui-input" id="cb-f-tags" value=${st.tagsText} placeholder="team, coding" autocomplete="off" spellcheck="false"
                onInput=${(e) => patch({ tagsText: e.currentTarget.value })} />
            </div>
            <div class="ui-field">
              <label for="cb-f-description">Description (optional)</label>
              <input class="ui-input" id="cb-f-description" value=${st.description} maxlength="500" placeholder="What this chain is for" autocomplete="off"
                onInput=${(e) => patch({ description: e.currentTarget.value })} />
            </div>
            <div class="ui-field">
              <label for="cb-f-retries">Retries per step</label>
              <input class="ui-input" id="cb-f-retries" type="number" min="0" max="5" step="1" value=${st.maxRetries}
                onInput=${(e) => patch({ maxRetries: Number(e.currentTarget.value) })} />
              <span class="ui-help">Extra attempts after a rate-limited (429) reply, a timeout or a 5xx. 0 = fail over at once.</span>
            </div>
            <div class="ui-field">
              <label for="cb-f-retry-delay">Retry delay (ms)</label>
              <input class="ui-input" id="cb-f-retry-delay" type="number" min="0" max="30000" step="50" value=${st.retryDelayMs}
                onInput=${(e) => patch({ retryDelayMs: Number(e.currentTarget.value) })} />
            </div>
            <div class="ui-field">
              <${SwitchField} id="cb-f-failover-429" label="Fail over when rate-limited (429)" checked=${st.failoverOn429 !== false}
                onChange=${(v) => patch({ failoverOn429: v })} />
              <span class="ui-help">Off: after retries, the rate-limited (429) reply is returned to the caller.</span>
            </div>
          </div>
        <//>


        <${Card} title=${`Steps (${st.targets.length})`}>
          ${st.targets.length > 50 || stepQ ? html`<div class="cb-steps-bar">
            <label class="sr-only" for="cb-step-q">Filter steps</label>
            <input class="ui-input" id="cb-step-q" type="search" value=${stepQ} placeholder="Filter steps by target, label, account or restriction…"
              autocomplete="off" spellcheck="false"
              onInput=${(e) => { setStepQ(e.currentTarget.value); setStepShow(50); }} />
            <span class="ui-small ui-muted" role="status">Showing ${shownSteps.length} of ${stepRows.length}${stepFilter ? ` matching (of ${st.targets.length} steps) — clear the filter to reorder, so arrows never move steps you cannot see` : ' steps'}</span>
          </div>` : null}
          ${st.targets.length ? html`<ol class="cb-steps">
            ${shownSteps.map(({ t, i }) => html`
            <li class=${'cb-step' + (t.enabled === false ? ' is-off' : '')} key=${t.uid}
              draggable=${stepFilter ? 'false' : 'true'}
              onDragStart=${() => { dragUid.current = t.uid; }}
              onDragOver=${(e) => e.preventDefault()}
              onDrop=${(e) => { e.preventDefault(); dropOn(t.uid); }}>
              <div class="cb-step-head">
                <span class="cb-grip" title="Drag to reorder"><${Icon} name="drag_indicator" /><b class="cb-ord">${i + 1}</b></span>
                <code class="cb-target" title=${t.target}>${stepTitle(t)}</code>
                ${capChips(t.target)}
                ${(() => { const n = nestedOf(t.target); if (!n) return null;
                  return html`<span class="cb-nested">
                    <${Badge} tone="warn">combo step<//>
                    <${Badge}>${stratLabel(n.strategy)}<//>
                    ${n.combo && n.combo.enabled === false ? html`<${Badge} tone="err">nested combo off — step resolves to nothing<//>` : null}
                    ${n.combo && 1 + comboDepth(n.name) > 3 ? html`<${Badge} tone="err">nests ${1 + comboDepth(n.name)} deep — past the 3-level limit<//>` : null}
                    ${n.combo ? html`<${Badge}>${n.members.length} member${n.members.length === 1 ? '' : 's'}<//>
                      <button type="button" class="ui-btn ghost sm" aria-expanded=${openNested.includes(t.uid)}
                        aria-label=${`${openNested.includes(t.uid) ? 'Hide' : 'Show'} members of nested combo ${n.name}`}
                        onClick=${() => setOpenNested(openNested.includes(t.uid) ? openNested.filter((u) => u !== t.uid) : [...openNested, t.uid])}>
                        ${openNested.includes(t.uid) ? 'Hide members' : 'Show members'}</button>
                      ${n.combo.source !== 'config' ? html`<button type="button" class="ui-btn ghost sm"
                        aria-label=${`Edit nested combo ${n.name}`}
                        onClick=${(e) => { if (!dirty || window.uiArmConfirm(e.currentTarget, 'Confirm discard')) openEditor(n.combo); }}>Edit ${n.name}</button>` : null}`
                      : html`<${Badge}>virtual roster<//>`}
                  </span>`; })()}
                ${t.enabled === false ? html`<${Badge}>disabled<//>` : null}
                ${t.schedule ? (() => { const on = scheduleActiveNow(t.schedule);
                  return html`<${Badge} tone=${on ? 'ok' : 'warn'}>schedule ${on ? 'active' : 'inactive'}<//>`; })() : null}
                ${t.hidden ? html`<${Badge}>hidden<//>` : null}
                ${t.quota ? html`<${Badge} tone="warn">quota-only<//>` : null}
                ${t.connectionId ? html`<${Badge} tone=${restrictionProblem(t) ? 'err' : 'ok'}>pinned: ${connById(t.connectionId) ? (connById(t.connectionId).name || t.connectionId) : t.connectionId + ' (missing — save blocked)'}<//>` : null}
                ${t.allowedConnectionIds && t.allowedConnectionIds.length ? html`<${Badge} tone=${restrictionProblem(t) ? 'err' : 'ok'}>subset: ${t.allowedConnectionIds.length}/${MAX_SUBSET} accounts<//>` : null}
                ${(() => { const n = nestedOf(t.target); if (!n || !n.combo) return null;
                  const innerPin = n.members.some((m) => m.connectionId);
                  const innerSubset = n.members.some((m) => (m.allowedConnectionIds || []).length);
                  if (t.connectionId && innerPin) return html`<${Badge} tone="warn">inner pins win over this step’s pin where set<//>`;
                  if ((t.allowedConnectionIds || []).length && innerSubset) return html`<${Badge} tone="warn">inner subsets win over this step’s subset where set<//>`;
                  return null; })()}
                ${st.strategy === 'weighted' ? html`<label class="cb-weight"><span class="sr-only">Weight for step ${i + 1}</span>
                  <input type="number" min="0" max="100" step="0.5" value=${t.weight} aria-label=${`Weight for step ${i + 1}`}
                    onInput=${(e) => patchTarget(t.uid, { weight: Number(e.currentTarget.value) })} />
                  <span class="ui-small ui-muted">${(() => { const eff = st.targets.reduce((a, x) => a + Math.max(Number(x.weight) || 0, 0.001), 0); const share = (Math.max(Number(t.weight) || 0, 0.001) / eff) * 100; return share < 0.5 ? '<1' : Math.round(share); })()}%</span></label>` : null}
                <span class="cb-tacts">
                  <button type="button" class="ui-iconbtn" aria-label=${`Move step ${i + 1} up`} disabled=${i === 0 || !!stepFilter} title=${stepFilter ? 'Clear the step filter to reorder' : ''} onClick=${() => move(t.uid, -1)}><${Icon} name="arrow_upward" /></button>
                  <button type="button" class="ui-iconbtn" aria-label=${`Move step ${i + 1} down`} disabled=${i === st.targets.length - 1 || !!stepFilter} title=${stepFilter ? 'Clear the step filter to reorder' : ''} onClick=${() => move(t.uid, 1)}><${Icon} name="arrow_downward" /></button>
                  <button type="button" class="ui-iconbtn" aria-label=${`${openUid === t.uid ? 'Collapse' : 'Expand'} step ${i + 1} settings`} aria-expanded=${openUid === t.uid}
                    onClick=${() => setOpenUid(openUid === t.uid ? null : t.uid)}><${Icon} name=${openUid === t.uid ? 'expand_less' : 'expand_more'} /></button>
                  <button type="button" class="ui-iconbtn" aria-label=${`Duplicate step ${i + 1}`}
                    onClick=${() => { const uid = ++editorSeq;
                      const copy = { ...t, uid, enabled: false, label: ((t.label || t.target) + ' copy').slice(0, 120),
                        allowedConnectionIds: [...(t.allowedConnectionIds || [])],
                        schedule: t.schedule ? JSON.parse(JSON.stringify(t.schedule)) : null };
                      patch({ targets: [...st.targets.slice(0, i + 1), copy, ...st.targets.slice(i + 1)] });
                      setOpenUid(uid); setStepQ(''); setStepShow((n) => Math.max(n, i + 2));
                      setErr('Duplicated as a disabled step, so it can be saved as-is. Change its target, account, weight, schedule or quota flag, then turn it on.'); }}>
                    <${Icon} name="content_copy" /></button>
                  <button type="button" class="ui-iconbtn" aria-label=${`Remove step ${i + 1}`} onClick=${() => patch({ targets: st.targets.filter((x) => x.uid !== t.uid) })}><${Icon} name="close" /></button>
                </span>
              </div>
              ${(() => { const n = nestedOf(t.target);
                if (!n || !n.combo || !openNested.includes(t.uid)) return null;
                const outer = restrictionText(t);
                const intersect = (m) => {
                  if (t.connectionId && m.connectionId && t.connectionId !== m.connectionId)
                    return 'inner pin wins; this step’s pin is ignored for this member';
                  if ((t.allowedConnectionIds || []).length && (m.allowedConnectionIds || []).length)
                    return 'inner subset wins; this step’s subset is ignored for this member';
                  if (t.connectionId && (m.allowedConnectionIds || []).length)
                    return m.allowedConnectionIds.includes(t.connectionId)
                      ? 'both apply — pinned account is inside the inner subset'
                      : 'never serves — pinned account is outside the inner subset';
                  if ((t.allowedConnectionIds || []).length && m.connectionId)
                    return t.allowedConnectionIds.includes(m.connectionId)
                      ? 'both apply — inner pin is inside this step’s subset'
                      : 'never serves — inner pin is outside this step’s subset';
                  return '';
                };
                return html`<div class="cb-nested-members">
                  <div class="ui-small"><b>${n.name}</b> · ${stratLabel(n.strategy)} · ${n.combo.enabled === false ? 'disabled (does not resolve as a step)' : 'enabled'} · nests ${1 + comboDepth(n.name)} level${1 + comboDepth(n.name) === 1 ? '' : 's'} deep from here (limit 3)</div>
                  ${outer ? html`<div class="cb-nested-warn" role="status">This step also restricts the whole nested block: ${outer}.</div>` : null}
                  ${n.strategy !== 'priority' ? html`<div class="cb-nested-warn" role="status">“${n.name}” orders its steps by ${stratLabel(n.strategy)}.</div>` : null}
                  ${n.members.length ? html`<ol>${n.members.slice(0, 50).map((m) => {
                    const mn = nestedOf(m.target);
                    const note = intersect(m);
                    return html`<li><code title=${m.target}>${stepTitle(m)}</code>
                      ${restrictionText(m) ? ` — ${restrictionText(m)}` : ''}
                      ${mn ? ` — nested combo, ${stratLabel(mn.strategy)}${mn.combo && mn.combo.enabled === false ? ', disabled' : ''}` : ''}
                      ${note ? html` <span class="cb-nested-warn">(${note})</span>` : null}</li>`;
                  })}</ol>
                    ${n.members.length > 50 ? html`<div class="ui-small ui-muted">+${n.members.length - 50} more members — open that combo to see them all.</div>` : null}`
                    : html`<div class="ui-small ui-muted">No members saved on this combo.</div>`}
                </div>`; })()}
              ${openUid === t.uid ? html`
              <div class="cb-step-body">
                <div class="cb-form-grid">
                  <div class="ui-field">
                    <label for=${`cb-label-${t.uid}`}>Display name (optional)</label>
                    <input class="ui-input" id=${`cb-label-${t.uid}`} value=${t.label || ''} maxlength="120" placeholder="Shown in this list instead of the raw target"
                      onInput=${(e) => patchTarget(t.uid, { label: e.currentTarget.value })} />
                  </div>
                  <div class="ui-field">
                    <label for=${`cb-target-${t.uid}`}>Step target</label>
                    <input class="ui-input" id=${`cb-target-${t.uid}`} value=${t.target} spellcheck="false"
                      onInput=${(e) => patchTarget(t.uid, { target: e.currentTarget.value })} />
                    <span class="ui-help">provider, provider/model, or another combo${capLabel(modelMetaOf(t.target)) ? ` · ${capLabel(modelMetaOf(t.target))}` : ''}</span>
                  </div>
                </div>
                ${(() => {
                  const allOpts = pinOptions(t);
                  const q = (acctQ[t.uid] || '').trim().toLowerCase();
                  const selectedIds = new Set([...(t.allowedConnectionIds || []), t.connectionId].filter(Boolean).map(String));
                  const matches = allOpts.filter((c) => !q || connLabel(c).toLowerCase().includes(q) || String(c.id).toLowerCase().includes(q));
                  // Selected accounts always render, even when they belong
                  // to another provider and pinOptions scoped them out —
                  // otherwise the pin select reads "Any account" while
                  // state is pinned and the subset tick is invisible.
                  const selectedConns = [...selectedIds].map((id) => connById(id)).filter(Boolean);
                  const shown = [...selectedConns,
                    ...matches.filter((c) => !selectedIds.has(String(c.id)))].slice(0, 50);
                  const optLabel = (c) => connLabel(c) + (selectedIds.has(String(c.id)) && !allOpts.some((x) => String(x.id) === String(c.id)) ? ' (selected — other provider)' : '');
                  const problem = restrictionProblem(t);
                  const subsetCount = (t.allowedConnectionIds || []).length;
                  return html`
                <div class="ui-field">
                  <label for=${`cb-acct-q-${t.uid}`}>Find an account</label>
                  <input class="ui-input" id=${`cb-acct-q-${t.uid}`} type="search" value=${acctQ[t.uid] || ''}
                    placeholder="Search accounts by name, provider or id…" autocomplete="off" spellcheck="false"
                    onInput=${(e) => setAcctQ({ ...acctQ, [t.uid]: e.currentTarget.value })} />
                  <span class="ui-help" role="status">Showing ${shown.length} of ${q ? matches.length : allOpts.length} account${(q ? matches.length : allOpts.length) === 1 ? '' : 's'}${q ? ` matching “${acctQ[t.uid].trim()}”` : ''}${(q ? matches.length : allOpts.length) > shown.length ? ' — search to narrow; selected accounts always stay listed' : ''}.</span>
                  ${pinFallback(t) ? html`<span class="ui-help">No accounts are registered under “${String(t.target).split('/')[0]}”, so accounts from every provider are listed below. Only pin or subset one if its provider really serves this target — a wrong-provider or missing account blocks saving, it is not skipped quietly.</span>` : null}
                  ${problem ? html`<span class="ui-help" role="alert">This step cannot be saved: ${problem}.
                    <button type="button" class="ui-btn ghost sm" onClick=${() => patchTarget(t.uid, { connectionId: '', allowedConnectionIds: [] })}>Clear pin/subset on this step</button></span>` : null}
                </div>
                <div class="ui-field">
                  <label for=${`cb-pin-${t.uid}`}>Pinned account (optional)</label>
                  <select class="ui-select" id=${`cb-pin-${t.uid}`} value=${t.connectionId || ''}
                    onChange=${(e) => patchTarget(t.uid, { connectionId: e.currentTarget.value, allowedConnectionIds: e.currentTarget.value ? [] : (t.allowedConnectionIds || []) })}>
                    <option value="">Any account — smart selection</option>
                    ${t.connectionId && !connById(t.connectionId) ? html`<option value=${t.connectionId}>${t.connectionId} (missing — saving is blocked)</option>` : null}
                    ${shown.map((c) => html`<option value=${c.id} key=${c.id}>${optLabel(c)}</option>`)}
                  </select>
                  <span class="ui-help">Only this account may serve the step. If it later goes missing, the step is skipped at dispatch — but saving a missing or wrong-provider pin is blocked.</span>
                </div>
                <div class="ui-field">
                  <span id=${`cb-subset-${t.uid}-label`}>Allowed accounts — subset (optional, ${subsetCount}/${MAX_SUBSET})</span>
                  <div role="group" aria-labelledby=${`cb-subset-${t.uid}-label`}>
                    ${shown.length ? shown.map((c) => {
                      const checked = (t.allowedConnectionIds || []).includes(String(c.id));
                      return html`<label class="ui-check" key=${c.id}><input type="checkbox" checked=${checked}
                      disabled=${!checked && subsetCount >= MAX_SUBSET}
                      onChange=${(e) => { const cur = t.allowedConnectionIds || [];
                        const next = e.currentTarget.checked ? [...cur, String(c.id)] : cur.filter((id) => id !== String(c.id));
                        patchTarget(t.uid, { allowedConnectionIds: next, connectionId: next.length ? '' : (t.connectionId || '') }); }} /> ${optLabel(c)}</label>`;
                    }) : html`<span class="ui-help">No accounts match.</span>`}
                    ${(t.allowedConnectionIds || []).filter((id) => !connById(id)).map((id) => html`<label class="ui-check" key=${id}><input type="checkbox" checked
                      onChange=${() => patchTarget(t.uid, { allowedConnectionIds: (t.allowedConnectionIds || []).filter((x) => x !== id) })} /> ${id} (missing — saving is blocked until you untick it)</label>`)}
                  </div>
                  <span class="ui-help">None ticked = any account. At most ${MAX_SUBSET} accounts; choosing a subset clears a pinned account, and the other way round.</span>
                </div>`;
                })()}
                <div class="cb-flags">
                  <${SwitchField} id=${`cb-en-${t.uid}`} label="Step on" checked=${t.enabled !== false}
                    onChange=${(v) => patchTarget(t.uid, { enabled: v })} />
                  <label class="ui-check"><input type="checkbox" checked=${!!t.hidden}
                    onChange=${(e) => patchTarget(t.uid, { hidden: e.currentTarget.checked })} /> Hide from model list</label>
                  <label class="ui-check"><input type="checkbox" checked=${!!t.quota}
                    onChange=${(e) => patchTarget(t.uid, { quota: e.currentTarget.checked })} /> Backup only — use after earlier steps run out of quota</label>
                  <label class="ui-check"><input type="checkbox" checked=${!!t.schedule}
                    onChange=${(e) => patchTarget(t.uid, { schedule: e.currentTarget.checked ? { timezone: localZone, windows: [{ days: ['Mon', 'Tue', 'Wed', 'Thu', 'Fri'], start: '09:00', end: '17:00' }] } : null })} /> Only during set hours</label>
                </div>
                ${t.schedule ? html`
                <div class="cb-schedule">
                  <div class="ui-field">
                    <label for=${`cb-tz-${t.uid}`}>Time zone</label>
                    <input class="ui-input" id=${`cb-tz-${t.uid}`} value=${t.schedule.timezone} list="cb-zones" spellcheck="false"
                      onInput=${(e) => patchTarget(t.uid, { schedule: { ...t.schedule, timezone: e.currentTarget.value } })} />
                    <datalist id="cb-zones">${zones.map((z) => html`<option value=${z}></option>`)}</datalist>
                  </div>
                  ${t.schedule.windows.map((w, wi) => html`
                  <div class="cb-window" key=${wi}>
                    <div class="cb-days" role="group" aria-label=${`Window ${wi + 1} days`}>
                      ${DAYS.map((d) => html`<label class="ui-check cb-day"><input type="checkbox" checked=${w.days.includes(d)}
                        onChange=${(e) => {
                          const days = e.currentTarget.checked ? [...w.days, d] : w.days.filter((x) => x !== d);
                          const windows = t.schedule.windows.map((x, xi) => (xi === wi ? { ...x, days: DAYS.filter((dd) => days.includes(dd)) } : x));
                          patchTarget(t.uid, { schedule: { ...t.schedule, windows } });
                        }} /> ${d}</label>`)}
                    </div>
                    <label>Start <input class="ui-input cb-time" value=${w.start} placeholder="09:00" aria-label=${`Window ${wi + 1} start`}
                      onInput=${(e) => patchTarget(t.uid, { schedule: { ...t.schedule, windows: t.schedule.windows.map((x, xi) => (xi === wi ? { ...x, start: e.currentTarget.value } : x)) } })} /></label>
                    <label>End <input class="ui-input cb-time" value=${w.end} placeholder="17:00 or 24:00" aria-label=${`Window ${wi + 1} end`}
                      onInput=${(e) => patchTarget(t.uid, { schedule: { ...t.schedule, windows: t.schedule.windows.map((x, xi) => (xi === wi ? { ...x, end: e.currentTarget.value } : x)) } })} /></label>
                    <button type="button" class="ui-iconbtn" aria-label=${`Remove window ${wi + 1}`}
                      onClick=${() => patchTarget(t.uid, { schedule: { ...t.schedule, windows: t.schedule.windows.filter((_, xi) => xi !== wi) } })}><${Icon} name="close" /></button>
                  </div>`)}
                  <${Button} variant="ghost" icon="add" disabled=${t.schedule.windows.length >= 32}
                    onClick=${() => patchTarget(t.uid, { schedule: { ...t.schedule, windows: [...t.schedule.windows, { days: ['Mon'], start: '09:00', end: '17:00' }] } })}>Add window<//>
                  <span class="ui-help">Outside every window this step is skipped; overnight windows belong to the day they start.</span>
                </div>` : null}
              </div>` : null}
            </li>`)}
          </ol>
          ${stepRows.length > shownSteps.length ? html`<div class="cb-more-row">
            <span>${stepRows.length - shownSteps.length} more steps not shown.</span>
            <button type="button" class="ui-btn ghost sm" onClick=${() => setStepShow(stepShow + 50)}>Show 50 more</button>
            <button type="button" class="ui-btn ghost sm" onClick=${() => setStepShow(stepRows.length)}>Show all ${stepRows.length}</button>
          </div>` : null}
          ${stepFilter && !stepRows.length ? html`<div class="ui-small ui-muted">No step matches “${stepQ.trim()}”.</div>` : null}`
            : html`<${Empty} icon="account_tree" text="No steps yet." />`}
          ${st.strategy === 'weighted' && st.targets.length ? html`
            <div class="cb-weightbar"><${ShareBar} label=${`Weight total ${weightTotal}`} value=${weightTotal} pct=${Math.min(100, weightTotal)} /></div>` : null}
          <div class="cb-add">
            <label class="sr-only" for="cb-add-q">Add a target</label>
            <input class="ui-input" id="cb-add-q" value=${addQ} list="cb-models" placeholder="Search provider/model or combo name…"
              autocomplete="off" spellcheck="false"
              onInput=${(e) => setAddQ(e.currentTarget.value)}
              onKeyDown=${(e) => { if (e.key === 'Enter') { e.preventDefault(); addTarget(); } }} />
            <datalist id="cb-models">${C.models
              .filter((id) => !addQ.trim() || id.toLowerCase().includes(addQ.trim().toLowerCase()))
              .slice(0, 50).map((id) => {
              const caps = capLabel(modelMetaOf(id));
              return html`<option value=${id} label=${caps}></option>`;
            })}</datalist>
            <${Button} variant="ghost" icon="add" onClick=${addTarget}>Add target<//>
            ${addMeta && capParts(addMeta).length ? html`
            <div class="cb-add-hint" aria-live="polite">
              <span><code>${addQ.trim()}</code></span>${capChips(addQ)}
            </div>` : null}
          </div>
          <div class="cb-picker">
            <div class="ui-small ui-muted">Pick several${addQ.trim() ? ` matching “${addQ.trim()}”` : ''}:</div>
            <div class="cb-picklist" role="group" aria-label="Pick targets to add">
              ${(() => {
                const q = addQ.trim().toLowerCase();
                const match = (id) => !q || id.toLowerCase().includes(q);
                const modelIds = C.models.filter((id) => match(id) && !(modelMetaOf(id) && modelMetaOf(id).isCombo)).slice(0, 12);
                const comboIds = [...new Set([...C.combos.map((c) => c.name),
                  ...C.models.filter((id) => modelMetaOf(id) && modelMetaOf(id).isCombo)])].filter(match).slice(0, 12);
                const row = (id, note, blocked) => {
                  const inCombo = st.targets.some((t) => t.target === id);
                  const off = blocked;
                  return html`<label class="ui-check" key=${id}><input type="checkbox" disabled=${off}
                    checked=${picked.includes(id)}
                    onChange=${(e) => setPicked(e.currentTarget.checked ? [...picked, id] : picked.filter((x) => x !== id))} />
                    <code>${id}</code>${note ? ` ${note}` : ''}${inCombo ? ' (already a step — adding again makes a variant; vary account, weight, schedule or quota flag before saving)' : ''}</label>`;
                };
                return html`
                  <div class="cb-pick-group" id="cb-pick-models">Models</div>
                  ${modelIds.length ? modelIds.map((id) => row(id, capLabel(modelMetaOf(id)), false))
                    : html`<div class="ui-small ui-muted">No models match.</div>`}
                  <div class="cb-pick-group" id="cb-pick-combos">Combos</div>
                  ${comboIds.length ? comboIds.map((id) => {
                    const n = nestedOf(id);
                    const self = nestedNameOf(id) === st.name.trim();
                    const cyc = !self && !!cyclePath(st.name.trim(), [...st.targets, { target: id }]);
                    const note = self ? '(this combo — cannot nest itself)'
                      : cyc ? '(would create a cycle)'
                      : n ? `— ${stratLabel(n.strategy)}${n.combo ? `, ${n.members.length} members` : ''}${n.combo && n.combo.enabled === false ? ', disabled' : ''}` : '';
                    return row(id, note, self || cyc);
                  }) : html`<div class="ui-small ui-muted">No combos match.</div>`}`;
              })()}
            </div>
            <${Button} variant="ghost" icon="add" disabled=${!picked.length}
              onClick=${() => { if (addMany(picked)) setPicked([]); }}>Add ${picked.length || ''} selected<//>
          </div>
          <details class="cb-bulk">
            <summary>Bulk paste targets</summary>
            <label class="sr-only" for="cb-bulk">Bulk paste provider/model or combo name lines</label>
            <textarea class="ui-input" id="cb-bulk" rows="4" value=${bulk} spellcheck="false"
              placeholder=${'provider/model\nprovider/other-model = 20\nmy-nested-combo\ncombo/other-combo = 10'}
              onInput=${(e) => setBulk(e.currentTarget.value)}></textarea>
            ${bulkErr ? html`<div class="ui-error" role="alert">${bulkErr}</div>` : null}
            <${Button} variant="ghost" icon="add" disabled=${!bulk.trim()} onClick=${addBulk}>Add pasted targets<//>
          </details>
        <//>

        <${Card} title="Review">
          <ul class="cb-checklist">
            ${checklist.map(([label, ok]) => html`<li><${Icon} name=${ok ? 'check_circle' : 'error'} /> ${label}</li>`)}
          </ul>
          ${test ? (test.error
            ? html`<${ErrorBox} message=${`Resolve failed — ${test.error}`} />`
            : html`<div class="ui-small ui-muted">These edits resolve to ${test.candidates.length} candidate${test.candidates.length === 1 ? '' : 's'} (dry-run — nothing saved).${STOCHASTIC.includes(st.strategy) ? ` ${stratLabel(st.strategy)} can order steps differently per request, so this is one resolution, not a fixed chain.` : ''}</div>
              <ol class="cs-chain">${test.candidates.slice(0, 50).map((c, i) => {
                const chosen = test.candidates.find(candidateReachable) === c;
                const meta = candidateText(c);
                return html`<li class=${'cs-node' + (chosen ? ' is-sel' : '')}><span class="cs-ord">${i + 1}</span>
                <span class="cs-tmain"><code title=${c.provider + (c.model ? '/' + c.model : '')}>${c.provider}${c.model ? '/' + c.model : ''}</code>
                  <span class="ui-small ui-muted">${chosen ? 'first reachable' : uiSkipReason(c) ? `would skip — ${uiSkipReason(c)}` : 'fallback'}${meta ? ` · ${meta}` : ''}</span></span>
                <span class="cs-chips"><${Badge} tone=${uiSkipReason(c) ? 'warn' : candidateReachable(c) ? 'ok' : 'err'}>${uiSkipReason(c) ? 'would skip' : c.modelBanned ? 'model banned' : candidateReachable(c) ? 'reachable' : 'unavailable'}<//></span></li>`;
              })}</ol>
              ${test.candidates.length > 50 ? html`<div class="ui-small ui-muted">+${test.candidates.length - 50} more candidates not shown.</div>` : null}
              ${test.skipReasons && test.skipReasons.length ? html`<div class="ui-small ui-muted cb-wrap-anywhere">Skipped steps: ${test.skipReasons.slice(0, 20).map((r) => `step ${r.step} (${r.target}) — ${r.reason}`).join(' · ')}${test.skipReasons.length > 20 ? ` · +${test.skipReasons.length - 20} more` : ''}</div>` : null}`)
            : html`<div class="ui-small ui-muted">Test routing checks these edits without saving.</div>`}
          ${probe ? (probe.error
            ? html`<${ErrorBox} message=${`Probe failed — ${probe.error}`} />`
            : html`<div class="ui-small ui-muted">Probe results${probe.summary ? ` — ${probe.summary.passed} passed, ${probe.summary.failed} failed, ${probe.summary.skipped} skipped (not tested)` : ''}:</div>
              <ol class="cs-chain">${probe.candidates.slice(0, 50).map((c, i) => {
                const skipped = c.skipped === true || c.tested === false;
                const meta = candidateText(c);
                const attempts = Array.isArray(c.attempts) ? c.attempts : [];
                return html`<li class="cs-node"><span class="cs-ord">${i + 1}</span>
                <span class="cs-tmain"><code title=${c.provider + (c.model ? '/' + c.model : '')}>${c.provider}${c.model ? '/' + c.model : ''}</code>
                  <span class="ui-small ui-muted">${skipped ? 'skipped, not tested' : c.servedBy ? `served by ${c.servedBy}` : 'tested'}${c.latency_ms != null && !skipped ? ` · ${c.latency_ms} ms` : ''}${c.detail ? ` · ${c.detail}` : ''}${meta ? ` · ${meta}` : ''}${attempts.length > 1 ? ` · ${attempts.length} accounts tried: ${attempts.map((a) => `${a.connection || a.connectionId} ${a.skipped ? 'skipped' : a.ok ? 'ok' : 'failed'}`).join(', ')}` : ''}</span></span>
                <span class="cs-chips"><${Badge} tone=${skipped ? 'warn' : c.ok ? 'ok' : 'err'}>${skipped ? 'skipped' : c.ok ? 'ok' : 'failed'}<//></span></li>`;
              })}</ol>
              ${probe.candidates.length > 50 ? html`<div class="ui-small ui-muted">+${probe.candidates.length - 50} more candidates not shown.</div>` : null}
              ${probe.skipReasons && probe.skipReasons.length ? html`<div class="ui-small ui-muted cb-wrap-anywhere">Skipped steps: ${probe.skipReasons.slice(0, 20).map((r) => `step ${r.step} (${r.target}) — ${r.reason}`).join(' · ')}</div>` : null}`) : null}
        <//>
        <div class="cb-editor-foot">
          <${Button} variant="ghost" onClick=${(e) => { if (!dirty || window.uiArmConfirm(e.currentTarget, 'Confirm discard')) setPage('combos'); }}>Cancel<//>
          <${Button} variant="primary" disabled=${saving} onClick=${save}>${saving ? 'Saving…' : st.id ? 'Save combo' : 'Create combo'}<//>
        </div>
      </div>`;
    }
    render(html`<${Editor} />`, host);
    (window.__pageCleanups = window.__pageCleanups || []).push(() => render(null, host));
    const nameInput = host.querySelector('#cb-f-name');
    if (nameInput) nameInput.focus();
  }

  // ── test routing (read-only; keeps the legacy dry-run action) ─────────
  async function openTest(combo) {
    pageCss();
    const wrap = openDrawer(`Test routing — ${combo.name}`,
      `<div class="ui-small ui-muted">Resolving <code>${esc(combo.name)}</code> against the live circuit state…</div>
       <div class="ui-skel" style="height:14px;width:60%"></div>`,
      `<button type="button" class="ui-btn ghost" data-close="1">Close</button>`);
    const bodyEl = wrap.querySelector('.ui-drawer-body');
    let res = null;
    try {
      res = await api('/v1/combos/test', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ model: combo.name }) });
    } catch (e) {
      bodyEl.innerHTML = `<div class="ui-error" role="alert">Resolve failed — ${esc((e && e.message) || 'request failed')}</div>`;
      return;
    }
    const chain = (res && res.candidates) || [];
    const skipReasons = (res && res.skipReasons) || [];
    const chosen = chain.find(candidateReachable) || null;
    bodyEl.innerHTML = chain.length ? `
      <div class="ui-small ui-muted">Strategy <b>${esc(stratLabel(combo.strategy))}</b>${STOCHASTIC.includes(canonicalStrategy(combo.strategy)) ? ` — ${esc(stratLabel(combo.strategy))} can order steps differently per request, so this is one resolution, not a fixed chain.` : ''}</div>
      <ol class="cs-chain">${chain.slice(0, 50).map((c, i) => {
        const ok = candidateReachable(c);
        const meta = candidateText(c);
        return `<li class="cs-node${c === chosen ? ' is-sel' : ''}">
          <span class="cs-ord">${i + 1}</span>
          <span class="cs-tmain"><code title="${esc(c.provider)}${c.model ? '/' + esc(c.model) : ''}">${esc(c.provider)}${c.model ? '/' + esc(c.model) : ''}</code>
            <span class="ui-small ui-muted">${c === chosen ? 'first reachable' : uiSkipReason(c) ? `would skip — ${esc(uiSkipReason(c))}` : 'fallback'}${meta ? ` · ${esc(meta)}` : ''}</span></span>
          <span class="cs-chips"><span class="ui-chip ${uiSkipReason(c) ? 'warn' : ok ? 'ok' : 'err'}"><span class="ui-dot"></span>${esc(uiSkipReason(c) ? 'would skip' : c.modelBanned ? 'model banned' : ok ? 'reachable' : 'unavailable')}</span></span>
        </li>`;
      }).join('')}</ol>${chain.length > 50 ? `<div class="ui-small ui-muted">+${chain.length - 50} more candidates not shown.</div>` : ''}
      ${skipReasons.length ? `<div class="ui-small ui-muted cb-wrap-anywhere">Skipped steps: ${skipReasons.slice(0, 20).map((r) => `step ${esc(r.step)} (${esc(r.target)}) — ${esc(r.reason)}`).join(' · ')}${skipReasons.length > 20 ? ` · +${skipReasons.length - 20} more` : ''}</div>` : ''}`
      : `<div class="ui-empty">${ICON('block')}<div>No resolved steps.</div></div>
         ${skipReasons.length ? `<div class="ui-small ui-muted cb-wrap-anywhere">Skipped steps: ${skipReasons.map((r) => `step ${esc(r.step)} (${esc(r.target)}) — ${esc(r.reason)}`).join(' · ')}</div>` : ''}`;
  }

  // ════════════════════════════════════════════════════════════════════
  // Combo Studio — three columns: picker, routing, metrics
  // ════════════════════════════════════════════════════════════════════
  const S = { status: 'loading', error: '', combos: [], health: new Map(), q: '', sel: '', dry: null, loadErrors: [] };
  let studioGen = 0;
  let focusCombo = null; // handed over from the Combos list

  const comboByName = (name) => S.combos.find((c) => c.combo === name) || null;
  const healthRow = (name) => S.health.get(name) || null;
  const nCand = (c) => (Array.isArray(c && c.candidates) ? c.candidates : []);
  const isChosen = (c) => !c.skipReason && c.available !== false && !c.modelBanned && !(c.modelCooldownMs > 0) && c.hasKey !== false;

  function candidateChip(c) {
    if (c.modelBanned) return `<span class="ui-chip err"><span class="ui-dot"></span>banned ${wait(c.modelCooldownMs || c.cooldownMs || 0)}</span>`;
    if (c.modelCooldownMs > 0) return `<span class="ui-chip warn"><span class="ui-dot"></span>cooling ${wait(c.modelCooldownMs)}</span>`;
    if (c.available === false) return `<span class="ui-chip err"><span class="ui-dot"></span>provider down${c.cooldownMs ? ' ' + wait(c.cooldownMs) : ''}</span>`;
    if (c.hasKey === false) return `<span class="ui-chip warn"><span class="ui-dot"></span>no key</span>`;
    return `<span class="ui-chip ok"><span class="ui-dot"></span>available</span>`;
  }

  function studioMid(sel) {
    if (!sel) return `<h3>Routing</h3><div class="ui-empty">${ICON('account_tree')}<div>Pick a combo.</div></div>`;
    const cands = nCand(sel);
    const h = healthRow(sel.combo);
    const head = `<h3>${esc(sel.combo)}
      <span class="ui-chip ${sel.healthy ? 'ok' : 'err'}"><span class="ui-dot"></span>${sel.healthy ? 'routing' : 'degraded'}</span></h3>`;
    if (!cands.length) {
      return head + `<div class="ui-empty">${ICON('block')}<div>No resolved steps.</div></div>`;
    }
    const chosen = cands.find(isChosen);
    const shown = cands.slice(0, 50);
    if (chosen && !shown.includes(chosen)) shown.push(chosen);
    const meta = [
      sel.contextLength ? `Context ${nf(sel.contextLength)} tokens` : '',
      Array.isArray(sel.modalities) && sel.modalities.length ? sel.modalities.join(' + ') : '',
      h && h.resolved ? `resolves to ${h.resolved.length >= 12 ? 'at least 12' : h.resolved.length} step${h.resolved.length === 1 ? '' : 's'}` : '',
    ].filter(Boolean).join(' · ');
    return head + `<ol class="cs-chain">${shown.map((c) => { const i = cands.indexOf(c); return `<li class="cs-node${c === chosen ? ' is-sel' : ''}">
        <span class="cs-ord">${i + 1}</span>
        <span class="cs-tmain">
          <code title="${esc(c.model ? `${c.provider}/${c.model}` : c.provider)}">${esc(c.model ? `${c.provider}/${c.model}` : c.provider)}</code>
          <span class="ui-small ui-muted">${c === chosen ? 'first available in this list' : uiSkipReason(c) ? `would skip — ${esc(uiSkipReason(c))}` : 'fallback'}${candidateText(c) ? ` · ${esc(candidateText(c))}` : ''}</span>
        </span>
        <span class="cs-chips">${candidateChip(c)}${c.supportsVision ? ICON('image', 'font-size:14px;opacity:.45') : ''}</span>
      </li>`; }).join('')}</ol>
      ${cands.length > shown.length ? `<div class="ui-small ui-muted">Showing ${shown.length} of ${cands.length} candidates${chosen && cands.indexOf(chosen) >= 50 ? ' (including the first available)' : ''}.</div>` : ''}
      <div class="ui-small ui-muted">This live list does not carry pin, subset, quota-only or skip-reason data yet, so the first available candidate here may still be skipped at dispatch. Use Test routing on the Combos page for the restricted chain.</div>
      ${meta ? `<div class="ui-small ui-muted">${esc(meta)}${h && Array.isArray(h.resolved) && h.resolved.length >= 12 ? ' (health check lists the first 12)' : ''}</div>` : ''}`;
  }

  function studioSide(sel) {
    if (!sel) return `<h3>Requests</h3><div class="ui-small ui-muted">No combo selected.</div>`;
    const h = healthRow(sel.combo);
    const rows = h ? [
      ['Requests', nf(h.requests)],
      ['Success', h.requests ? pct(h.success_rate) : '—'],
      ['Latency', h.requests ? `${nf(h.avg_latency_ms)} ms` : '—'],
      ['Steps ready', `${h.members_available || 0} / ${(h.model_status || []).length || (h.members || []).length}`],
      ['Errors', nf(h.errors)],
      ['Last used', ago(C.lastUsed.get(sel.combo))],
    ] : [['Requests', '—'], ['Success', '—'], ['Latency', '—']];
    const byModel = (h && Array.isArray(h.by_model)) ? h.by_model : [];
    const dry = S.dry && S.dry.name === sel.combo ? S.dry : null;
    return `<h3>Requests</h3>
      ${rows.map(([k, v]) => `<div class="cs-stat"><span class="ui-small ui-muted">${esc(k)}</span><b>${esc(v)}</b></div>`).join('')}
      ${byModel.length ? `<div class="ui-eyebrow" style="margin-top:var(--sp-2)">By model</div>
        <div class="cs-bymodel">${byModel.slice(0, 12).map((m) => `<div>
          <code title="${esc(m.model)}">${esc(m.model)}</code>
          <span class="ui-num">${nf(m.requests)}</span>
          <span class="ui-num ui-muted">${nf(m.avg_latency_ms)}ms</span>
        </div>`).join('')}</div>${byModel.length > 12 ? `<div class="ui-small ui-muted">+${byModel.length - 12} more models not shown.</div>` : ''}` : ''}
      ${dry ? `<div class="cs-dry">
        <div class="ui-eyebrow">Dry run</div>
        <div class="ui-small ui-muted">${dry.candidates.length} candidate${dry.candidates.length === 1 ? '' : 's'} resolved just now.</div>
        <ol class="cs-chain">${dry.candidates.slice(0, 6).map((c, i) => {
          const chosenDry = dry.candidates.find(candidateReachable) === c;
          return `<li class="cs-node${chosenDry ? ' is-sel' : ''}">
          <span class="cs-ord">${i + 1}</span>
          <span class="cs-tmain"><code title="${esc(c.provider)}${c.model ? '/' + esc(c.model) : ''}">${esc(c.provider)}${c.model ? '/' + esc(c.model) : ''}</code>
            <span class="ui-small ui-muted">${chosenDry ? 'first reachable' : uiSkipReason(c) ? `would skip — ${esc(uiSkipReason(c))}` : 'fallback'}${candidateText(c) ? ` · ${esc(candidateText(c))}` : ''}</span></span>
          <span class="cs-chips"><span class="ui-chip ${uiSkipReason(c) ? 'warn' : candidateReachable(c) ? 'ok' : 'err'}"><span class="ui-dot"></span>${esc(uiSkipReason(c) ? 'would skip' : c.modelBanned ? 'model banned' : candidateReachable(c) ? 'reachable' : 'unavailable')}</span></span>
        </li>`; }).join('')}</ol>
        ${dry.skipReasons && dry.skipReasons.length ? `<div class="ui-small ui-muted cb-wrap-anywhere">Skipped steps: ${dry.skipReasons.slice(0, 10).map((r) => `step ${esc(r.step)} (${esc(r.target)}) — ${esc(r.reason)}`).join(' · ')}</div>` : ''}
        ${dry.candidates.length > 6 ? `<div class="ui-small ui-muted">+${dry.candidates.length - 6} more candidates not shown.</div>` : ''}
      </div>` : ''}`;
  }

  function renderStudio() {
    const host = $('cs-cols');
    if (!host) return;
    if (S.status === 'loading' && !S.combos.length) {
      host.innerHTML = ['', '', ''].map(() => `<div class="cs-col">
        <div class="ui-skel" style="width:50%"></div>
        ${Array.from({ length: 4 }, () => '<div class="ui-skel" style="height:22px;width:100%"></div>').join('')}
      </div>`).join('');
      return;
    }
    if (S.status === 'error' && !S.combos.length) {
      host.innerHTML = `<div class="cs-col" style="grid-column:1/-1">
        <div class="ui-error" role="alert">Could not load live routing — ${esc(S.error)}</div>
        <div><button type="button" class="ui-btn" id="cs-retry">${ICON('refresh')}Retry</button></div>
      </div>`;
      return;
    }
    if (!S.combos.length) {
      host.innerHTML = `<div class="cs-col" style="grid-column:1/-1"><div class="ui-empty">${ICON('account_tree')}
        <div>No combos yet.</div>
        <button type="button" class="ui-btn" data-goto="combos">Go to Combos</button>
      </div></div>`;
      return;
    }
    const q = S.q.trim().toLowerCase();
    const picks = S.combos.filter((c) => !q || String(c.combo).toLowerCase().includes(q))
      .slice().sort((a, b) => String(a.combo).localeCompare(String(b.combo)));
    const sel = comboByName(S.sel) || picks[0] || S.combos[0] || null;
    if (sel) S.sel = sel.combo;
    const dupNames = [...new Set(S.combos.map((c) => c.combo).filter((n, i, a) => a.indexOf(n) !== i))];
    const disabledMissing = C.combos.filter((c) => c.enabled === false && !S.combos.some((x) => x.combo === c.name)).map((c) => c.name);
    host.innerHTML = `
      ${S.loadErrors.length ? `<div class="cs-col" style="grid-column:1/-1"><div class="ui-error" role="alert">Some live-routing data failed to load: ${esc(S.loadErrors.join(' · '))} <button type="button" class="ui-btn ghost sm" id="cs-retry">Retry</button></div></div>` : ''}
      <div class="cs-col">
        <h3>Combos <span class="ui-chip">${S.combos.length}</span></h3>
        ${dupNames.length ? `<div class="ui-small ui-muted" role="status">Same-name entries appear more than once (${esc(dupNames.join(', '))}) — config and managed definitions both list; dispatch uses the first enabled managed one.</div>` : ''}
        ${disabledMissing.length ? `<div class="ui-small ui-muted" role="status">Disabled combos are not listed here: ${esc(disabledMissing.slice(0, 8).join(', '))}${disabledMissing.length > 8 ? ` and ${disabledMissing.length - 8} more` : ''}.</div>` : ''}
        <div class="cs-picks">${picks.length ? picks.slice(0, 100).map((c) => `<button type="button" class="cs-pick" data-pick="${esc(c.combo)}" aria-pressed="${c.combo === S.sel}">
          <span class="cs-dot${c.healthy ? ' ok' : ''}" aria-hidden="true"></span>
          <span class="cs-pickname">${esc(c.combo)}</span>
          <span class="ui-small ui-muted ui-num">${nCand(c).length}</span>
        </button>`).join('') + (picks.length > 100 ? `<div class="ui-small ui-muted" style="padding:var(--sp-2)">+${picks.length - 100} more — search to narrow.</div>` : '') : `<div class="ui-small ui-muted" style="padding:var(--sp-2)">No combo matches that search.</div>`}</div>
      </div>
      <div class="cs-col">${studioMid(sel)}</div>
      <div class="cs-col">${studioSide(sel)}</div>`;
  }

  async function loadStudio() {
    const gen = ++studioGen;
    S.status = 'loading';
    renderStudio();
    let studio = null;
    try {
      studio = await api('/v1/combo-studio');
    } catch (e) {
      if (gen !== studioGen) return;
      S.status = 'error';
      S.error = (e && e.message) || 'request failed';
      renderStudio();
      return;
    }
    const secondary = async (label, path) => {
      try { return { value: await api(path), error: '' }; }
      catch (e) { return { value: null, error: `${label} (${(e && e.message) || 'request failed'})` }; }
    };
    const [healthR, traceR] = await Promise.all([
      secondary('health', '/v1/combo-health'),
      secondary('recent trace', '/v1/routing/trace?limit=200'),
    ]);
    if (gen !== studioGen) return;
    const health = healthR.value; const trace = traceR.value;
    S.loadErrors = [healthR, traceR].map((r) => r.error).filter(Boolean);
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
    seg.querySelectorAll('button[data-f]').forEach((b) => {
      b.setAttribute('aria-pressed', String(b.dataset.f === C.filter));
      const kinds = C.combos.map((c) => healthOf(c).kind);
      const n = b.dataset.f === 'all' ? kinds.length
        : b.dataset.f === 'healthy' ? kinds.filter((k) => k === 'ok').length
        : b.dataset.f === 'degraded' ? kinds.filter((k) => k === 'warn' || k === 'err').length
        : kinds.filter((k) => k === 'unknown' || k === 'off').length;
      const label = { all: 'All', healthy: 'Reachable', degraded: 'Degraded', other: 'Other' }[b.dataset.f] || b.dataset.f;
      if (b.dataset.f === 'other') b.title = 'Disabled, untracked, or no resolved targets';
      b.textContent = C.status === 'ready' ? `${label} (${n})` : label;
    });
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
          </div>
        </div>

        <div class="ui-card">
          <div class="ui-toolbar">
            <label class="ui-search">${ICON('search')}<input id="cb-q" type="search" placeholder="Search combos" aria-label="Search combos" autocomplete="off"></label>
            <div class="ui-seg" role="group" aria-label="Filter combos by health" id="cb-filter">
              <button type="button" data-f="all" aria-pressed="true">All</button>
              <button type="button" data-f="healthy" aria-pressed="false">Reachable</button>
              <button type="button" data-f="degraded" aria-pressed="false">Degraded</button>
              <button type="button" data-f="other" aria-pressed="false" title="Disabled, untracked, or no resolved targets">Other</button>
            </div>
            <label class="cb-sort-wrap"><span class="ui-small ui-muted">Sort</span>
              <select class="ui-input" id="cb-sort" aria-label="Sort combos">
                <option value="last" selected>Last used*</option>
                <option value="name">Name</option>
                <option value="targets">Steps</option>
                <option value="strategy">Strategy</option>
                <option value="status">Health</option>
              </select>
              <button type="button" class="ui-iconbtn" id="cb-sort-dir" title="Reverse sort" aria-label="Reverse sort">${ICON('arrow_downward')}</button>
            </label>
            <span class="ui-spacer"></span>
            <button type="button" class="ui-btn ghost" id="cb-live">${ICON('account_tree')}Live routing</button>
            <button type="button" class="ui-btn ghost" id="cb-export" disabled title="Waiting for combos to load">${ICON('download')}Export</button>
            <button type="button" class="ui-btn ghost" id="cb-import" disabled title="Waiting for combos to load">${ICON('upload')}Import</button>
            <input type="file" id="cb-import-file" accept="application/json,.json" hidden aria-label="Import combos JSON">
            <button type="button" class="ui-btn primary" id="cb-new" disabled title="Waiting for combos to load">${ICON('add')}New combo</button>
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
            const pagerBtn = e.target.closest('[data-pager]');
            if (pagerBtn && !pagerBtn.disabled) {
              C.page += pagerBtn.dataset.pager === 'next' ? 1 : -1;
              renderCombosBody();
              return;
            }
            const btn = e.target.closest('[data-act]');
            if (!btn) return;
            const card = btn.closest('[data-id]');
            const combo = card && C.combos.find((c) => c.id === card.dataset.id);
            if (!combo) return;
            const act = btn.dataset.act;
            if (act === 'open') { focusCombo = combo.name; setPage('combostudio', { push: true }); return; }
            if (act === 'edit') { if (combo.source !== 'config') openEditor(combo); return; }
            if (act === 'dup') { openEditor({ ...combo, id: '', name: `${combo.name}-copy`, source: 'managed' }); return; }
            if (act === 'test') { openTest(combo); return; }
            if (act === 'toggle') {
              if (combo.source === 'config') return;
              const next = btn.checked !== undefined ? !!btn.checked : combo.enabled === false;
              if (!next) {
                const refs = referrersOf(combo.name, combo.id);
                if (refs.length && !await window.uiConfirmDialog('Disable nested combo?',
                  `${refs.length} combo${refs.length === 1 ? ' nests' : 's nest'} “${combo.name}” as a step: ${referrerText(refs)}. That step will resolve to nothing in each parent. Disable anyway?`, 'Disable')) {
                  btn.checked = true; return;
                }
              }
              btn.disabled = true;
              try {
                await api(`/v1/combos/managed/${encodeURIComponent(combo.id)}`, { method: 'PATCH', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ enabled: next }) });
                toast(`${combo.name} ${next ? 'enabled' : 'disabled'}`);
                loadCombos();
              } catch (err) { btn.checked = !next; btn.disabled = false; toast((err && err.message) || 'Toggle failed', false); }
              return;
            }
            if (act === 'del') {
              if (combo.source === 'config') return;
              // One confirm only: nested refs get the explanatory dialog,
              // plain deletes get the inline arm — never both in sequence.
              const refs = referrersOf(combo.name, combo.id);
              if (refs.length) {
                if (!await window.uiConfirmDialog('Delete nested combo?',
                  `${refs.length} combo${refs.length === 1 ? ' nests' : 's nest'} “${combo.name}” as a step: ${referrerText(refs)}. That step will break in each parent. Delete anyway?`, 'Delete')) return;
              } else if (!window.uiArmConfirm(btn)) return;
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
            C.filter = b.dataset.f; C.page = 0;
            syncFilter();
            renderCombosBody();
          });
        }

        const q = $('cb-q');
        if (q) { q.value = C.q; q.addEventListener('input', () => { C.q = q.value; C.page = 0; renderCombosBody(); }); }
        const sortSel = $('cb-sort');
        if (sortSel) sortSel.value = C.sort;
        if (sortSel) sortSel.addEventListener('change', () => {
          C.sort = sortSel.value;
          C.dir = C.sort === 'last' || C.sort === 'targets' ? -1 : 1;
          C.page = 0;
          const dirBtn = $('cb-sort-dir');
          if (dirBtn) {
            dirBtn.innerHTML = ICON(C.dir < 0 ? 'arrow_downward' : 'arrow_upward');
            dirBtn.title = C.dir < 0 ? 'Sorted descending — reverse' : 'Sorted ascending — reverse';
            dirBtn.setAttribute('aria-label', dirBtn.title);
          }
          renderCombosBody();
        });
        const sortDir = $('cb-sort-dir');
        const syncSortDir = () => {
          if (!sortDir) return;
          sortDir.innerHTML = ICON(C.dir < 0 ? 'arrow_downward' : 'arrow_upward');
          sortDir.title = C.dir < 0 ? 'Sorted descending — reverse' : 'Sorted ascending — reverse';
          sortDir.setAttribute('aria-label', sortDir.title);
        };
        syncSortDir();
        if (sortDir) sortDir.addEventListener('click', () => { C.dir = -C.dir; C.page = 0; syncSortDir(); renderCombosBody(); });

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
              if (!chain.length) { toast(`Nothing resolves ${id}`, false); b.disabled = false; return; }
              const providers = [...new Set(chain.map((c) => (c.model ? `${c.provider}/${c.model}` : c.provider)))];
              const baseName = `${id.replace(/^auto\//, '')}-snapshot`;
              let name = baseName;
              for (let n = 2; C.combos.some((c) => c.name.toLowerCase() === name.toLowerCase()); n++) name = `${baseName}-${n}`;
              const res = await api('/v1/combos/managed', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ name, strategy: b.dataset.strategy || 'priority', providers, models: [], enabled: true }) });
              const outcome = saveOutcome(name, 'created', res);
              toast(outcome.dead ? outcome.msg : `${outcome.msg} (from ${id}; snapshot keeps provider/model steps only — live-roster pins, subsets, weights and quota flags are not copied)`, !outcome.dead);
              loadCombos();
            } catch (err) {
              toast((err && err.message) || 'Snapshot failed', false);
              b.disabled = false;
            }
          });
        }

        const liveBtn = $('cb-live');
        if (liveBtn) liveBtn.addEventListener('click', () => setPage('combostudio', { push: true }));
        const newBtn = $('cb-new');
        if (newBtn) newBtn.addEventListener('click', () => { if (C.status === 'ready') openEditor(null); });

        const exportBtn = $('cb-export');
        if (exportBtn) exportBtn.addEventListener('click', () => {
          if (C.status !== 'ready') { toast('Combos are still loading — export waits until the list is ready.', false); return; }
          const exported = C.combos.filter((c) => c.source !== 'config');
          const data = { combos: exported.map(({ source, ...rest }) => ({ ...rest, tags: Array.isArray(rest.tags) ? rest.tags : [] })) };
          const blob = new Blob([JSON.stringify(data, null, 2)], { type: 'application/json' });
          const a = document.createElement('a');
          a.href = URL.createObjectURL(blob);
          a.download = 'omniroute-combos.json';
          a.click();
          setTimeout(() => URL.revokeObjectURL(a.href), 1000);
          toast(`Exported ${data.combos.length} combo${data.combos.length === 1 ? '' : 's'}`);
        });
        const importBtn = $('cb-import');
        const importFile = $('cb-import-file');
        if (importBtn && importFile) {
          importBtn.addEventListener('click', () => { if (C.status === 'ready') importFile.click(); });
          importFile.addEventListener('change', async () => {
            const file = importFile.files && importFile.files[0];
            importFile.value = '';
            if (!file) return;
            if (file.size > 5 * 1024 * 1024) { toast('Import failed — file is over 5 MB; split it into smaller files.', false); return; }
            let list;
            try {
              const parsed = JSON.parse(await file.text());
              list = Array.isArray(parsed) ? parsed : (Array.isArray(parsed.combos) ? parsed.combos : [parsed]);
              if (list.length > 500) { toast(`Import failed — ${list.length} entries is over the 500-entry limit; split the file.`, false); return; }
            } catch (e) { toast(`Import failed — ${(e && e.message) || 'invalid JSON'}`, false); return; }

            // Preview first: renames, strategy downgrades, dropped fields,
            // broken nested references and save-blocking problems are all
            // named per combo before anything is written.
            const KNOWN = new Set(['id', 'name', 'strategy', 'enabled', 'tags', 'description',
              'max_retries', 'maxRetries', 'retry_delay_ms', 'retryDelayMs',
              'failover_on_429', 'failoverOn429', 'providers', 'models', 'targets', 'source', 'created_at_ms', 'createdAtMs']);
            const KNOWN_TARGET = new Set(['target', 'weight', 'hidden', 'fallback_only_on_quota_exhaustion',
              'enabled', 'label', 'schedule', 'connection_id', 'connectionId', 'account_id', 'accountId',
              'allowed_connection_ids', 'allowedConnectionIds', 'allowed_account_ids', 'allowedAccountIds']);
            const existingNames = new Set(C.combos.map((c) => c.name.toLowerCase()));
            const renameMap = new Map(); // original imported name -> final name
            const plan = [];
            for (const raw of list) {
              if (!raw || typeof raw !== 'object' || !raw.name) {
                plan.push({ name: '(entry without a name)', notes: [], problems: ['no name — will be skipped'], targets: [] });
                continue;
              }
              const origName = String(raw.name);
              let name = origName;
              if (existingNames.has(name.toLowerCase())) {
                let n = 1;
                while (existingNames.has(`${name}-import${n > 1 ? '-' + n : ''}`.toLowerCase())) n++;
                name = `${name}-import${n > 1 ? '-' + n : ''}`;
              }
              existingNames.add(name.toLowerCase());
              if (!renameMap.has(origName)) renameMap.set(origName, name);
              const notes = []; const problems = [];
              if (name !== origName) notes.push(`renamed to “${name}” because that name already exists`);
              const canon = canonicalStrategy(raw.strategy);
              const knownStrategy = STRATEGIES.some(([id]) => id === canon);
              if (raw.strategy && !knownStrategy) notes.push(`strategy “${raw.strategy}” is not supported — imported as Priority`);
              else if (raw.strategy && canon !== String(raw.strategy).trim().toLowerCase()) notes.push(`strategy “${raw.strategy}” imported as ${stratLabel(canon)}`);
              const dropped = Object.keys(raw).filter((k) => !KNOWN.has(k));
              if (dropped.length) notes.push(`fields not imported: ${dropped.join(', ')}`);
              const rawTargets = Array.isArray(raw.targets) ? raw.targets : [];
              const droppedT = [...new Set(rawTargets.flatMap((t) => (t && typeof t === 'object'
                ? Object.keys(t).filter((k) => !KNOWN_TARGET.has(k)) : [])))];
              if (droppedT.length) notes.push(`step fields not imported: ${droppedT.join(', ')}`);
              if (rawTargets.some((t) => t && (t.allowed_account_ids || t.allowedAccountIds)))
                notes.push('allowed_account_ids converted to the account subset');
              // Mirror the editor/backend save rules so "ready" in the
              // preview does not fail one-by-one at import time.
              if (!/^[A-Za-z0-9_\-./]+$/.test(origName) || origName.length > 120)
                problems.push('name must be 1–120 letters, numbers and - _ . / — will be skipped');
              if (/^(combo\/)?auto(\/|$)/.test(origName))
                problems.push('names starting with auto are reserved — will be skipped');
              if ((raw.description || '').length > 500) problems.push('description over 500 characters — will be skipped');
              const retries = Number(raw.max_retries ?? raw.maxRetries);
              if (raw.max_retries != null || raw.maxRetries != null) {
                if (!(retries >= 0 && retries <= 5)) problems.push('retries must be 0–5 — will be skipped');
              }
              const delay = Number(raw.retry_delay_ms ?? raw.retryDelayMs);
              if (raw.retry_delay_ms != null || raw.retryDelayMs != null) {
                if (!(delay >= 0 && delay <= 30000)) problems.push('retry delay must be 0–30000 ms — will be skipped');
              }
              if (Array.isArray(raw.models) && raw.models.length && Array.isArray(raw.targets) && raw.targets.length)
                notes.push(`declared models (${raw.models.join(', ')}) are not imported alongside structured steps`);
              const targets = targetsOf(raw);
              if (targets.length > 1024) problems.push(`${targets.length} steps is over the 1024-step limit — will be skipped`);
              if (targets[0] && targets[0].quota) problems.push('first step is quota-only, so it can never trigger — will be skipped');
              targets.forEach((t, i) => {
                if (!t.target.trim() || t.target.trim().length > 200) problems.push(`step ${i + 1} target is empty or over 200 characters — will be skipped`);
                if (!(Number(t.weight) >= 0 && Number(t.weight) <= 100)) problems.push(`step ${i + 1} weight must be 0–100 — will be skipped`);
                if ((t.label || '').length > 120) problems.push(`step ${i + 1} label over 120 characters — will be skipped`);
                if (t.schedule && (!t.schedule.timezone || !t.schedule.windows.length))
                  problems.push(`step ${i + 1} active hours need a time zone and 1–32 windows — will be skipped`);
              });
              if (!targets.length) problems.push('no steps — will be skipped');
              targets.forEach((t, i) => {
                if (t.connectionId && t.allowedConnectionIds.length)
                  problems.push(`step ${i + 1} sets both a pin and a subset — will be skipped`);
                if (t.allowedConnectionIds.length > MAX_SUBSET)
                  problems.push(`step ${i + 1} subset has ${t.allowedConnectionIds.length} accounts (max ${MAX_SUBSET}) — will be skipped`);
                if (C.connectionsLoaded) {
                  const ids = t.connectionId ? [t.connectionId] : t.allowedConnectionIds;
                  const prov = String(t.target || '').split('/')[0];
                  const scoped = C.connections.some((c) => c.provider === prov);
                  ids.forEach((id) => {
                    const conn = C.connections.find((c) => String(c.id) === String(id));
                    if (!conn)
                      problems.push(`step ${i + 1} names unknown account “${id}” — will be skipped`);
                    else if (scoped && !nestedNameOf(t.target) && conn.provider !== prov)
                      problems.push(`step ${i + 1} account “${conn.name || id}” belongs to ${conn.provider}, not ${prov} — will be skipped`);
                  });
                }
              });
              const seenSteps = new Set();
              targets.forEach((t) => {
                const k = [t.target, t.connectionId, [...t.allowedConnectionIds].sort().join(','), t.quota, t.weight, t.enabled].join('|');
                if (seenSteps.has(k)) problems.push(`duplicate identical step “${t.target}” — will be skipped`);
                seenSteps.add(k);
              });
              plan.push({ raw, origName, name, strategy: knownStrategy ? canon : 'priority', targets, notes, problems });
            }
            // Remap nested steps that pointed at a renamed imported combo,
            // and flag nested references that resolve to nothing known.
            const finalNames = new Set([...C.combos.map((c) => c.name), ...plan.map((e) => e.name)]);
            for (const entry of plan) {
              if (!entry.raw) continue;
              entry.targets = entry.targets.map((t) => {
                const bare = String(t.target).startsWith('combo/') ? String(t.target).slice(6) : String(t.target);
                if (renameMap.has(bare) && renameMap.get(bare) !== bare) {
                  entry.notes.push(`nested step “${bare}” updated to “${renameMap.get(bare)}”`);
                  return { ...t, target: String(t.target).startsWith('combo/') ? `combo/${renameMap.get(bare)}` : renameMap.get(bare) };
                }
                if (!String(t.target).includes('/') && !finalNames.has(bare) && !/^auto(\/|$)/.test(bare))
                  entry.notes.push(`step “${t.target}” names no known combo or provider/model — it will not resolve`);
                return t;
              });
            }
            // Cycle check across existing + imported combos.
            const graph = new Map();
            for (const c of C.combos) graph.set(c.name, targetsOf(c).map((t) => nestedNameOf(t.target)).filter(Boolean));
            for (const e of plan) if (e.raw) graph.set(e.name, e.targets.map((t) => {
              const bare = String(t.target).startsWith('combo/') ? String(t.target).slice(6) : String(t.target);
              return finalNames.has(bare) ? bare : '';
            }).filter(Boolean));
            for (const e of plan) {
              if (!e.raw) continue;
              const stack = []; const seen = new Set();
              const dfs = (node) => {
                const at = stack.indexOf(node);
                if (at >= 0) return [...stack.slice(at), node];
                if (seen.has(node) || !graph.has(node)) return null;
                stack.push(node);
                for (const next of graph.get(node)) { const hit = dfs(next); if (hit) return hit; }
                stack.pop(); seen.add(node); return null;
              };
              const cycle = dfs(e.name);
              if (cycle) e.problems.push(`nested cycle ${cycle.join(' → ')} — will be skipped`);
            }

            const importable = plan.filter((e) => e.raw && !e.problems.length);
            const wrap = openDrawer('Import combos — preview',
              `<div class="ui-small ui-muted">${plan.length} entr${plan.length === 1 ? 'y' : 'ies'} in the file; ${importable.length} ready to import. Nothing is written until you confirm. Imports run one by one — cancelling stops later entries, and combos already imported stay (there is no rollback).</div>
               <ol class="cs-chain">${plan.slice(0, 200).map((e) => `<li class="cs-node" style="height:auto;padding:var(--sp-2)">
                 <span class="cs-ord">${e.problems.length ? '!' : '✓'}</span>
                 <span class="cs-tmain"><code>${esc(e.name)}</code>
                   <span class="ui-small ui-muted">${e.raw ? `${esc(stratLabel(e.strategy))} · ${e.targets.length} step${e.targets.length === 1 ? '' : 's'}` : ''}${e.notes.length ? ` · ${esc(e.notes.join(' · '))}` : ''}${e.problems.length ? ` · ${esc(e.problems.join(' · '))}` : ''}</span></span>
                 <span class="cs-chips"><span class="ui-chip ${e.problems.length ? 'err' : 'ok'}">${e.problems.length ? 'skipped' : 'ready'}</span></span>
               </li>`).join('')}</ol>
               ${plan.length > 200 ? `<div class="ui-small ui-muted">+${plan.length - 200} more entries not shown; all ${importable.length} ready entries still import.</div>` : ''}
               <div class="ui-small ui-muted" id="cb-import-status" role="status"></div>`,
              `<button type="button" class="ui-btn ghost" data-close="1">Cancel</button>
               <button type="button" class="ui-btn primary" id="cb-import-go" ${importable.length ? '' : 'disabled'}>Import ${importable.length} combo${importable.length === 1 ? '' : 's'}</button>`);
            const goBtn = wrap.querySelector('#cb-import-go');
            if (!goBtn) return;
            let cancelled = false;
            goBtn.addEventListener('click', async () => {
              goBtn.disabled = true;
              goBtn.textContent = 'Cancel remaining';
              goBtn.disabled = false;
              const onCancel = () => { cancelled = true; };
              goBtn.addEventListener('click', onCancel, { once: true });
              const status = wrap.querySelector('#cb-import-status');
              const results = [];
              let done = 0;
              for (const entry of importable) {
                if (cancelled) { results.push(`${entry.name}: not imported (cancelled)`); continue; }
                done++;
                if (status) status.textContent = `Importing ${done} of ${importable.length}: ${entry.name}…`;
                const raw = entry.raw;
                const payload = {
                  id: '', name: entry.name, strategy: entry.strategy,
                  ...(Number(raw.created_at_ms ?? raw.createdAtMs) ? { created_at_ms: Number(raw.created_at_ms ?? raw.createdAtMs) } : {}),
                  enabled: raw.enabled !== false,
                  tags: Array.isArray(raw.tags) ? raw.tags.map(String).map((t) => t.trim()).filter(Boolean) : [],
                  ...(raw.description ? { description: raw.description } : {}),
                  max_retries: Number(raw.max_retries ?? raw.maxRetries) || 0,
                  retry_delay_ms: Number(raw.retry_delay_ms ?? raw.retryDelayMs) || 0,
                  failover_on_429: (raw.failover_on_429 ?? raw.failoverOn429) !== false,
                  providers: entry.targets.filter((t) => t.enabled !== false).map((t) => t.target), models: [],
                  targets: entry.targets.map((t) => ({ target: t.target, weight: Number(t.weight) || 0, hidden: !!t.hidden,
                    fallback_only_on_quota_exhaustion: !!t.quota, enabled: t.enabled !== false,
                    ...(t.label ? { label: t.label } : {}), ...(t.schedule ? { schedule: t.schedule } : {}),
                    ...(t.connectionId ? { connection_id: t.connectionId } : {}),
                    ...(t.allowedConnectionIds && t.allowedConnectionIds.length ? { allowed_connection_ids: t.allowedConnectionIds } : {}) })),
                };
                try {
                  const res = await api('/v1/combos/managed', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(payload) });
                  results.push(saveOutcome(entry.name, 'imported', res).dead
                    ? `${entry.name}: imported, but resolves to nothing right now`
                    : `${entry.name}: imported`);
                } catch (e) { results.push(`${entry.name}: failed — ${(e && e.message) || 'failed'}`); }
              }
              plan.filter((e) => e.problems.length).forEach((e) => results.push(`${e.name}: skipped — ${e.problems.join(' · ')}`));
              if (status) status.innerHTML = results.map((r) => esc(r)).join('<br>');
              goBtn.textContent = 'Done';
              goBtn.disabled = true;
              const okCount = results.filter((r) => r.endsWith(': imported')).length;
              toast(`Imported ${okCount} of ${plan.length} combos — see the import list for each result`, okCount === plan.length);
              loadCombos();
            }, { once: true });
          });
        }

        syncFilter();
        loadCombos();
      } catch (e) {
        const host = $('cb-body');
        if (host) host.innerHTML = `<div style="padding:var(--sp-4)"><div class="ui-error" role="alert">Combos page failed to start — ${esc((e && e.message) || e)} <button type="button" class="ui-btn ghost" onclick="location.reload()">Retry</button></div></div>`;
      }
    },
  };

  PAGES.combostudio = {
    title: 'Combos · Live routing',
    body() {
      pageCss();
      return `<div class="ui-page" id="cs-page">
        <div class="ui-phead">
          <div class="ui-phead-main">
            <h1>Live routing</h1>
          </div>
        </div>

        <div class="ui-card">
          <div class="ui-toolbar">
            <label class="ui-search">${ICON('search')}<input id="cs-q" type="search" placeholder="Search combos" aria-label="Search combos" autocomplete="off"></label>
            <span class="ui-spacer"></span>
            <button type="button" class="ui-btn ghost" id="cs-refresh">${ICON('refresh')}Refresh</button>
            <button type="button" class="ui-btn primary" id="cs-resolve">${ICON('bolt')}Resolve</button>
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
        if (q) { q.value = S.q; q.addEventListener('input', () => { S.q = q.value; renderStudio(); }); }
        const refresh = $('cs-refresh');
        if (refresh) refresh.addEventListener('click', () => loadStudio());
        const resolveBtn = $('cs-resolve');
        if (resolveBtn) resolveBtn.addEventListener('click', async () => {
          const sel = comboByName(S.sel);
          if (!sel) return;
          resolveBtn.disabled = true;
          try {
            const r = await api('/v1/combos/test', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ model: sel.combo }) });
            S.dry = { name: sel.combo, candidates: (r && r.candidates) || [], skipReasons: (r && r.skipReasons) || [] };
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
        if (host) host.innerHTML = `<div class="cs-col" style="grid-column:1/-1"><div class="ui-error" role="alert">Combo Studio failed to start — ${esc((e && e.message) || e)} <button type="button" class="ui-btn ghost" onclick="location.reload()">Retry</button></div></div>`;
      }
    },
  };
})();
