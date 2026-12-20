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
  // Descriptions match src/router/combo.rs order_candidates exactly.
  // Redundant strategies (failover = priority alias; fill-first/auto =
  // declared order today) are not offered; existing combos using them get
  // a migration warning. New strategies are Rust-core work — flagged for
  // the backend, never faked as frontend-only names the backend ignores.
  const STRATEGIES = [
    ['priority', 'Priority', 'Declared order: first reachable target serves, the rest are fallbacks. Best when you have a clear favorite.'],
    ['round-robin', 'Round robin', 'Rotates the head of the chain each request, spreading load evenly. Note: the cursor is shared across combos.'],
    ['weighted', 'Weighted', 'Picks the head by weight (90/10 = canary); remaining targets keep declared order as fallbacks.'],
    ['random', 'Random', 'Shuffles the chain each request. Even spread, no memory.'],
    ['least-used', 'Least busy', 'Fewest in-flight requests right now first — live load, not historical totals.'],
    ['p2c', 'Power of two', 'Samples two targets at random and puts the less busy one first. Cheap load balancing.'],
    ['cost-optimized', 'Cheapest first', 'Sorts by a coarse provider cost tier (local < budget < premium), not real per-model prices.'],
    ['lkgp', 'Last known good', 'Provider that succeeded most recently goes first; never-succeeded providers go last.'],
    ['context-optimized', 'Largest context', 'Prefer the target with the largest context window.'],
    ['smart', 'Smart', 'Scores cache affinity, quota headroom, load and latency.'],
    ['decision', 'Decision', 'Reads each request locally (code, tools, vision/PDF, reasoning, length) and prefers targets that fit it; no extra model call. No signal falls back to Smart.'],
    ['cache-optimized', 'Cache optimized (Smart)', 'Alias of Smart: cache affinity, quota headroom, load and latency scored together.'],
    ['quota-weighted', 'Quota weighted (Smart)', 'Alias of Smart: cache affinity, quota headroom, load and latency scored together.'],
    ['reset-aware', 'Reset aware (Smart)', 'Alias of Smart: quota headroom stands in for reset-window order.'],
  ];
  const REDUNDANT = { failover: 'Priority', 'fill-first': 'Priority', auto: 'Priority' };
  const stratLabel = (id) => { const f = STRATEGIES.find((s) => s[0] === id);
    return f ? f[1] : REDUNDANT[id] ? `${id} (redundant — use ${REDUNDANT[id]})` : (id || 'priority'); };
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
    if (meta.supportsVision) parts.push('vision');
    if (meta.supportsPdf) parts.push('pdf');
    if (meta.supportsReasoning || meta.reasoning || meta.supportsThinking) {
      const levels = Array.isArray(meta.thinkingLevels) && meta.thinkingLevels.length
        ? meta.thinkingLevels
        : (meta.reasoningEfforts && typeof meta.reasoningEfforts === 'object'
          ? Object.keys(meta.reasoningEfforts) : []);
      parts.push(levels.length ? 'reasoning: ' + levels.join('/') : 'reasoning');
    }
    if (window.modelTags) for (const t of window.modelTags(meta)) {
      const label = t.inferred ? t.label + ' (inferred)' : t.label;
      if (!parts.includes(label) && !parts.includes(t.label)) parts.push(label);
    }
    if (meta.isCombo) parts.push('combo');
    if (meta.free || meta.freeLane) parts.push('free lane');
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
      msg: `Combo ${name} ${verb} — resolves to ${resolved.length} target${resolved.length === 1 ? '' : 's'}: ${resolvedNames(resolved)}`,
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
        allowedConnectionIds: Array.isArray(t && (t.allowed_connection_ids || t.allowedConnectionIds))
          ? (t.allowed_connection_ids || t.allowedConnectionIds).map(String).filter(Boolean) : [],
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
  // virtual combo. Backend expands it, but today only the outermost
  // strategy orders the flattened leaves — the nested strategy is ignored
  // until hierarchical unit ordering lands.
  // UI must say so honestly instead of implying inner routing applies.
  const nestedNameOf = (target) => {
    const t = String(target || '').trim();
    if (!t) return '';
    if (t.startsWith('combo/')) return t.slice(6);
    if (/^auto\//.test(t)) return t;
    return C.combos.some((c) => c.name === t) ? t : '';
  };
  const nestedComboByName = (name) => C.combos.find((c) => c.name === name) || null;
  const nestedOf = (target) => {
    const name = nestedNameOf(target);
    if (!name) return null;
    const combo = nestedComboByName(name);
    return { name, combo, strategy: combo ? (combo.strategy || 'priority') : 'auto',
      members: combo ? targetsOf(combo) : [], virtual: !combo };
  };
  // Cycle path through the combo graph with the edited combo's steps
  // substituted, e.g. ['a','b','a']; null when acyclic. Self-reference is
  // the length-2 case. Backend silently skips cyclic steps at dispatch,
  // so blocking at save is the honest UX (backend validation still owed).
  let cycleGraphFor = null;
  let cycleGraphBase = null;
  function cyclePath(editedName, editedTargets) {
    if (cycleGraphFor !== C.combos) {
      cycleGraphFor = C.combos;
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
    return editedName ? dfs(editedName) : null;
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
      .cb-stat span { display: block; font-size: 10px; letter-spacing: .04em; text-transform: uppercase; color: var(--color-text-muted); }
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
      .cb-form-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(240px, 1fr)); gap: var(--sp-3); }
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
  const C = { status: 'loading', error: '', combos: [], presets: [], models: [], modelMeta: new Map(), connections: [], lastUsed: new Map(), q: '', filter: 'all', sort: 'last', dir: -1, page: 0, sampled: 0 };
  let COMBO_HEALTH = new Map();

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
    const providers = new Set(targets.map((t) => String(t.target).split('/')[0]).filter(Boolean));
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
    return `<article class="cb-card${c.enabled === false ? ' is-off' : ''}" data-id="${esc(c.id)}">
      <div class="cb-card-head">
        <div class="cb-card-title">
          <button type="button" class="cb-name-btn" data-act="open" title="Open live cascade for ${esc(c.name)}">${esc(c.name)}</button>
          <div class="cb-card-sub">
            <span class="ui-chip accent">${esc(stratLabel(c.strategy))}</span>
            <span class="ui-chip">${targets.length} step${targets.length === 1 ? '' : 's'}</span>
            <span class="ui-chip">${providers.size} provider${providers.size === 1 ? '' : 's'}</span>
            ${pinned ? `<span class="ui-chip">${pinned} pinned</span>` : ''}
            ${subset ? `<span class="ui-chip">${subset} subset</span>` : ''}
            ${nested ? `<span class="ui-chip">${nested} nested</span>` : ''}
            ${ro ? '<span class="ui-chip">config</span>' : ''}
            ${tags.slice(0, 3).map((t) => `<span class="ui-chip">${esc(t)}</span>`).join('')}
          </div>
        </div>
        <label class="cb-switch-wrap" title="${ro ? 'Config combos are read-only' : (c.enabled === false ? 'Enable combo' : 'Disable combo')}">
          <span>${c.enabled === false ? 'Off' : 'On'}</span>
          <span class="ui-switch"><input type="checkbox" data-act="toggle" role="switch" ${c.enabled === false ? '' : 'checked'} ${ro ? 'disabled' : ''}
            aria-label="${c.enabled === false ? 'Enable' : 'Disable'} ${esc(c.name)}" /></span>
        </label>
      </div>
      <div class="cb-strategy-line"><b>${esc(stratLabel(c.strategy))}.</b> ${esc(stratDesc(c.strategy) || 'Strategy reported by the gateway.')}</div>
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
          <span class="ui-chip ${chipClass(h)}">${dot(h)}${esc(h.label)}${h.total ? ` ${h.reach}/${h.total}` : ''}</span>
          <span>${resolved == null ? 'Resolved chain not reported' : `Resolves to ${resolved} target${resolved === 1 ? '' : 's'} now`}</span>
        </div>
        ${h.total ? `<div class="cb-health-bar ${chipClass(h)}" role="img" aria-label="${h.reach} of ${h.total} targets reachable"><span style="width:${reachPct}%"></span></div>` : ''}
      </div>
      <div class="cb-stats" aria-label="Usage for ${esc(c.name)}">
        <div class="cb-stat"><span>Requests</span><b>${requests == null ? '—' : nf(requests)}</b></div>
        <div class="cb-stat"><span>Success</span><b>${esc(success)}</b></div>
        <div class="cb-stat"><span>Avg latency</span><b>${esc(latency)}</b></div>
        <div class="cb-stat"><span>Last used</span><b>${esc(ago(C.lastUsed.get(c.name)))}</b></div>
      </div>
      <div class="ui-small ui-muted">${health ? `${errors} error${Number(health.errors) === 1 ? '' : 's'} in the health sample${C.sampled ? ` (${nf(C.sampled)} recent requests)` : ''}` : 'No health sample for this combo yet'}</div>
      <div class="cb-card-foot">
        <button type="button" class="ui-btn ghost cb-test-btn" data-act="test" aria-label="Test cascade for ${esc(c.name)}">${ICON('bolt')}Test cascade</button>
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

  function renderCombosBody() {
    const host = $('cb-body');
    if (!host) return;
    if (C.status === 'loading' && !C.combos.length) { host.innerHTML = skeletonCards(6); return; }
    if (C.status === 'error' && !C.combos.length) {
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
    const win = window.ui.window(rows, C.page, 24);
    C.page = win.page;
    host.innerHTML = `<div class="cb-grid">${win.rows.map(cardHtml).join('')}</div>` + window.ui.pager(win, 'Combo pages');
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
    const [health, trace, models, presets, conns] = await Promise.all([
      api('/v1/combo-health').catch(() => null),
      api('/v1/routing/trace?limit=200').catch(() => null),
      api('/v1/models').catch(() => null),
      api('/v1/combo-presets').catch(() => null),
      api('/v1/provider-connections').catch(() => null),
    ]);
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
  let drawerOpener = null;
  function closeDrawer() {
    const node = document.getElementById('cb-drawer');
    if (node) node.remove();
    if (drawerAbort) { drawerAbort.abort(); drawerAbort = null; }
    if (drawerOpener && document.contains(drawerOpener)) drawerOpener.focus();
    drawerOpener = null;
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
    drawerOpener = document.activeElement;
    const closeBtn = wrap.querySelector('[data-close="1"]');
    if (closeBtn) closeBtn.focus();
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
      host.innerHTML = `<div class="ui-page"><div class="ui-error">Editor failed to load — ${esc((e && e.message) || e)}</div></div>`;
      return;
    }
    const { html, useState, useEffect, useRef, PageHeader, Card, Button, Badge, Empty, ErrorBox, Icon, ShareBar, SwitchField } = kit;
    const isNew = !(existing && existing.id && !String(existing.id).startsWith('config:'));
    const initial = {
      id: isNew ? '' : existing.id,
      name: existing ? existing.name : '',
      strategy: (existing && existing.strategy) || 'priority',
      enabled: existing ? existing.enabled !== false : true,
      // Raw text while editing; split into tags only on save, so typing a
      // comma (or a trailing space) is not eaten by a re-render.
      tagsText: existing ? (existing.tags || []).join(', ') : '',
      description: (existing && existing.description) || '',
      maxRetries: Number(existing && (existing.max_retries ?? existing.maxRetries)) || 0,
      retryDelayMs: Number(existing && (existing.retry_delay_ms ?? existing.retryDelayMs)) || 0,
      failoverOn429: !existing || (existing.failover_on_429 ?? existing.failoverOn429) !== false,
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

    const initialJson = JSON.stringify(initial);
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
      const dirty = JSON.stringify(st) !== initialJson;
      const dragUid = useRef(null);
      const patch = (p) => { setSaveWarn(null); setSt((s) => ({ ...s, ...p })); };
      const patchTarget = (uid, p) => { setSaveWarn(null); setSt((s) => ({ ...s, targets: s.targets.map((t) => (t.uid === uid ? { ...t, ...p } : t)) })); };
      const connById = (id) => C.connections.find((c) => String(c.id) === String(id)) || null;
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
      const unsupported = !STRATEGIES.some(([id]) => id === st.strategy);
      const weightTotal = st.targets.reduce((a, t) => a + (Number(t.weight) || 0), 0);
      const enabledCount = st.targets.filter((t) => t.enabled !== false).length;
      const activeNow = st.targets.filter((t) => t.enabled !== false && scheduleActiveNow(t.schedule)).length;

      const validate = () => {
        const name = st.name.trim();
        if (!/^[A-Za-z0-9_\-./]+$/.test(name)) return 'Use letters, numbers and - _ . / for the combo name.';
        if (name.length > 120) return 'Combo name is longer than 120 characters.';
        if (/^(combo\/)?auto(\/|$)/.test(name)) return 'Names starting with auto are reserved by the built-in router.';
        if (unsupported) return REDUNDANT[st.strategy]
          ? `Strategy “${st.strategy}” is redundant (it routes exactly like Priority) and was removed. Switch to Priority to save.`
          : `Strategy “${st.strategy}” is not supported by this gateway (it silently routes as priority). Pick a supported strategy.`;
        if (!st.targets.length) return 'Add at least one target before saving.';
        if (st.targets.some((t) => nestedNameOf(t.target) === name))
          return `“${name}” cannot contain itself as a step — remove the self-reference.`;
        const cycle = cyclePath(name, st.targets);
        if (cycle) return `Nested combo cycle: ${cycle.join(' → ')}. The gateway silently skips cyclic steps, so remove one link before saving.`;
        const seen = new Set();
        for (const t of st.targets) {
          const key = [t.target.trim().toLowerCase(), t.connectionId || '', (t.allowedConnectionIds || []).join(','), t.quota ? 'quota' : '',
            t.schedule ? JSON.stringify(t.schedule) : ''].join('|');
          if (seen.has(key)) return `Duplicate step “${t.target.trim()}” — same target, pinned account, quota flag and schedule as an earlier step. Pin a different account, or vary the schedule or quota flag, to split it.`;
          seen.add(key);
        }
        if (st.targets.length > 1024) return 'A combo accepts at most 1024 steps.';
        if ((st.description || '').length > 500) return 'Description is longer than 500 characters.';
        if (!(Number(st.maxRetries) >= 0 && Number(st.maxRetries) <= 5)) return 'Retries must be between 0 and 5.';
        if (!(Number(st.retryDelayMs) >= 0 && Number(st.retryDelayMs) <= 30000)) return 'Retry delay must be between 0 and 30000 ms.';
        if (C.combos.some((c) => c.name.toLowerCase() === name.toLowerCase() && String(c.id) !== String(st.id)))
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
      // cascade resolves exactly what Save would store.
      const comboPayload = () => ({
        id: st.id,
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
      const save = async () => {
        const problem = validate();
        if (problem) { setErr(problem); return; }
        setErr(''); setSaveWarn(null); setSaving(true);
        const name = st.name.trim();
        const payload = comboPayload();
        try {
          const res = await api('/v1/combos/managed', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(payload) });
          const outcome = saveOutcome(name, st.id ? 'saved' : 'created', res);
          if (outcome.dead) {
            /* Saved but routes to nothing: stay in the editor with a
               prominent warning instead of a plain success toast + exit.
               Adopt the saved id so fixing and re-saving updates this
               combo rather than creating a second one. */
            if (res && res.combo && res.combo.id) {
              setSt((s) => ({ ...s, id: res.combo.id }));
            }
            setSaving(false);
            setSaveWarn(outcome.msg);
            toast(outcome.msg, false);
            setTimeout(() => {
              const el = document.getElementById('cb-save-warn');
              if (el) el.focus();
            }, 0);
            return;
          }
          toast(outcome.msg);
          setPage('combos');
        } catch (e) {
          setErr((e && e.message) || 'Save failed');
          setSaving(false);
        }
      };

      const runTest = async () => {
        setTesting(true); setTest(null);
        try {
          const r = await api('/v1/combos/test', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ combo: comboPayload() }) });
          setTest({ candidates: (r && r.candidates) || [], skipReasons: (r && r.skipReasons) || [] });
        } catch (e) { setTest({ error: (e && e.message) || 'Resolve failed' }); }
        setTesting(false);
      };

      const runProbe = async () => {
        if (!await window.uiConfirmDialog('Probe targets', 'Probe sends a 1-token request to each candidate account. Continue?', 'Probe')) return;
        setTesting(true); setProbe(null);
        try {
          const r = await api('/v1/combos/test', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ combo: comboPayload(), execute: true }) });
          setProbe({ candidates: (r && r.candidates) || [] });
        } catch (e) { setProbe({ error: (e && e.message) || 'Probe failed' }); }
        setTesting(false);
      };
      useEffect(() => {
        const onKey = (e) => { if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') { e.preventDefault(); save(); } };
        document.addEventListener('keydown', onKey);
        return () => document.removeEventListener('keydown', onKey);
      });
      const move = (uid, dir) => { setSaveWarn(null); setSt((s) => {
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
        if (from == null || from === uid) return;
        setSaveWarn(null);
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
        const seenIds = new Set(st.targets.map((t) => t.target));
        const fresh = norm.filter((it) => it.id && !seenIds.has(it.id) && seenIds.add(it.id));
        if (!fresh.length) { setErr('Nothing new to add — those targets are already steps.'); return 0; }
        if (st.targets.length + fresh.length > 1024) { setErr('A combo accepts at most 1024 steps.'); return 0; }
        setErr('');
        patch({ targets: [...st.targets, ...fresh.map((it) => ({ uid: ++editorSeq, target: it.id, weight: Number(it.weight) || 0, quota: false, hidden: false, label: '', enabled: true, schedule: null, connectionId: '', allowedConnectionIds: [] }))] });
        setStepQ(''); setStepShow((n) => Math.max(n, st.targets.length + fresh.length));
        if (fresh.length < norm.filter((it) => it.id).length) setErr(`Added ${fresh.length}; duplicates were skipped.`);
        return fresh.length;
      };
      const addBulk = () => {
        const lines = bulk.split(/\n+/).map((l) => l.trim()).filter(Boolean);
        const ids = []; const errs = [];
        lines.forEach((line, i) => {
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
      const warnings = [
        ...(['p2c', 'random', 'least-used'].includes(st.strategy) && enabledCount < 3
          ? [`${stratLabel(st.strategy)} needs at least 3 enabled targets to mean anything (you have ${enabledCount}).`] : []),
        ...(st.strategy === 'weighted' && weightTotal === 0
          ? ['All weights are 0 — every step gets the tiny floor share, effectively equal. Set weights or pick Round robin.'] : []),
        ...(st.strategy === 'round-robin' && st.targets.some((t) => t.quota)
          ? ['Round robin with quota-only steps: the cursor still lands on them; they only serve after quota exhaustion.'] : []),
        ...(dirty && !isNew ? ['Unsaved changes — Test cascade and Probe dry-run these edits; nothing is saved until you press Save.'] : []),
        ...[...new Map(st.targets.map((t) => nestedOf(t.target)).filter((n) => n && !n.virtual && n.strategy !== 'priority')
          .map((n) => [n.name, n])).values()]
          .map((n) => `Nested combo “${n.name}” uses ${stratLabel(n.strategy)}, and applies its own strategy to its members when this combo reaches it.`),
        ...(() => { const c = cyclePath(st.name.trim(), st.targets);
          return c ? [`Nested combo cycle: ${c.join(' → ')} — saving is blocked.`] : []; })(),
      ];
      // Context fallback honesty: steps may advertise different context
      // windows. A request larger than a step's window skips that step;
      // if it exceeds the larger window too the request fails — there is
      // no truncation or compression escalation to make it fit. Label the
      // assumed window from catalogue data where available.
      const ctxOf = (id, seen) => {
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
        .filter(({ t }) => !stepFilter || t.target.toLowerCase().includes(stepFilter)
          || (t.label || '').toLowerCase().includes(stepFilter));
      const shownSteps = stepRows.slice(0, stepShow);

      return html`
      <div class="ui-page" id="cb-editor">
        <${PageHeader} crumbs=${[{ label: 'Combos', href: '/dashboard/combos' }, { label: isNew ? 'New combo' : `Edit ${initial.name}` }]}
          title=${isNew ? 'New combo' : `Edit ${initial.name}`}
          sub="One name callers send as the model id; the strategy picks which step serves each request. Only settings the gateway honours are editable here."
          actions=${html`
            <${Button} variant="ghost" onClick=${(e) => { if (!dirty || window.uiArmConfirm(e.currentTarget, 'Confirm discard')) setPage('combos'); }}>Cancel<//>
            ${dirty ? html`<${Badge} tone="warn">unsaved changes<//>` : null}
            <${Button} variant="ghost" icon="bolt" disabled=${testing || !st.name.trim()} onClick=${runTest}>${testing ? 'Testing…' : 'Test cascade'}<//>
            <${Button} variant="ghost" icon="send" disabled=${testing || !st.name.trim()} onClick=${runProbe}>Probe targets (1 token each)<//>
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
          ${REDUNDANT[st.strategy]
            ? `This combo uses “${st.strategy}”, which routes exactly like Priority and was removed from the picker. Switch to Priority — behaviour does not change.`
            : `This combo uses “${st.strategy}”, which this gateway does not implement — it silently routes as priority. Pick a supported strategy before saving.`}
          <${Button} variant="ghost" sm onClick=${() => patch({ strategy: 'priority' })}>Switch to Priority<//>
        </div>` : null}

        ${warnings.length ? html`<div class="ui-error" role="status"><ul>${warnings.map((w) => html`<li>${w}</li>`)}</ul></div>` : null}
        ${ctxDistinct.length > 1 ? html`<div class="ui-error" role="status">
          Mixed context windows across ${ctxSteps.length} step${ctxSteps.length === 1 ? '' : 's'}: ${ctxDistinct.map((v) => `${fmtCtx(v)} ctx ×${ctxSteps.filter((x) => x.ctx === v).length}`).join(' · ')}
          (smallest first: ${ctxSteps.slice().sort((a, b) => a.ctx - b.ctx).slice(0, 3).map((x) => `step ${x.i + 1} (${shortTarget(x.target)}) ${fmtCtx(x.ctx)}`).join(' · ')}${ctxSteps.length > 3 ? ` · +${ctxSteps.length - 3} more` : ''}).
          Requests larger than the smaller window (${fmtCtx(ctxDistinct[0])}) skip that step; if a request also exceeds the larger window (${fmtCtx(ctxDistinct[ctxDistinct.length - 1])}) it fails — there is no truncation or compression escalation to make it fit.
        </div>` : ctxSteps.length ? html`<div class="ui-small ui-muted" role="status">
          Assumed context window ${fmtCtx(ctxDistinct[0])} ctx on ${ctxSteps.length} step${ctxSteps.length === 1 ? '' : 's'}.
          Requests larger than a step's window skip that step; beyond every step's window the request fails — no truncation or compression escalation.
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
              <span id="cb-f-strategy-label">Strategy — how the head of the chain is picked</span>
              ${unsupported ? html`<div class="ui-error" role="alert">“${st.strategy}” ${REDUNDANT[st.strategy] ? 'is redundant (same as Priority)' : 'is not supported'}; pick one below.</div>` : null}
              <div class="cb-strategies" role="radiogroup" aria-labelledby="cb-f-strategy-label">
                ${STRATEGIES.map(([id, label, desc]) => html`
                <label class=${'cb-strategy' + (st.strategy === id ? ' is-on' : '')} key=${id}>
                  <input type="radio" name="cb-strategy" value=${id} checked=${st.strategy === id}
                    onChange=${() => patch({ strategy: id })} />
                  <span><b>${label}</b><span class="ui-help">${desc}</span></span>
                </label>`)}
              </div>
              <span class="ui-help">Strategy orders the steps (provider/model targets), not accounts. Which account serves a step is separate: smart selection pins a conversation to one account for prompt-cache warmth and spreads new conversations by quota headroom, skipping any cooling down or out of quota, and retries the same step on a sibling account if one key refuses — unless the step pins one account below, in which case only that account serves it.</span>
            </div>
            <div class="ui-field">
              <label for="cb-f-tags">Tags (labels for grouping)</label>
              <input class="ui-input" id="cb-f-tags" value=${st.tagsText} placeholder="team, coding" autocomplete="off" spellcheck="false"
                onInput=${(e) => patch({ tagsText: e.currentTarget.value })} />
              <span class="ui-help">Comma separated, for grouping related chains.</span>
            </div>
            <div class="ui-field">
              <label for="cb-f-description">Description (optional)</label>
              <input class="ui-input" id="cb-f-description" value=${st.description} maxlength="500" placeholder="What this chain is for" autocomplete="off"
                onInput=${(e) => patch({ description: e.currentTarget.value })} />
              <span class="ui-help">Shown on the combo card. Display only — routing never reads it.</span>
            </div>
            <div class="ui-field">
              <label for="cb-f-retries">Retries per step</label>
              <input class="ui-input" id="cb-f-retries" type="number" min="0" max="5" step="1" value=${st.maxRetries}
                onInput=${(e) => patch({ maxRetries: Number(e.currentTarget.value) })} />
              <span class="ui-help">Extra attempts on the same step after a 429, timeout or 5xx, before failing over. 0 = fail over immediately. Client errors (other 4xx) are never retried.</span>
            </div>
            <div class="ui-field">
              <label for="cb-f-retry-delay">Retry delay (ms)</label>
              <input class="ui-input" id="cb-f-retry-delay" type="number" min="0" max="30000" step="50" value=${st.retryDelayMs}
                onInput=${(e) => patch({ retryDelayMs: Number(e.currentTarget.value) })} />
              <span class="ui-help">Pause before each retry of the same step.</span>
            </div>
            <div class="ui-field">
              <${SwitchField} id="cb-f-failover-429" label="Fail over on 429" checked=${st.failoverOn429 !== false}
                onChange=${(v) => patch({ failoverOn429: v })} />
              <span class="ui-help">On: a rate-limited step hands over to the next step. Off: after retries, the 429 is returned to the caller instead. Sibling-account rotation inside a step happens either way.</span>
            </div>
            <div class="ui-field">
              <span>When a caller names this combo</span>
              <span class="ui-help">Callers send the combo name as the model id. There is no separate default model: the strategy picks a step, that step's model serves the request, and the response and logs report the actual provider/model that answered. If that step fails, the next step in the chain is tried.</span>
            </div>
          </div>
          <div class="ui-small ui-muted">${isNew
            ? 'New combos are created enabled. Enable/disable lives on the combos list.'
            : `This combo is currently ${st.enabled ? 'enabled' : 'disabled'} — toggle it from the combos list. Saving here preserves that state.`}</div>
        <//>


        <${Card} title=${`Steps (${st.targets.length})`} sub="Each step is a provider, provider/model, or another combo. Drag to reorder, or use the arrows. Expand a step for its display name, on/off, and active hours.">
          ${st.targets.length > 50 || stepQ ? html`<div class="cb-steps-bar">
            <label class="sr-only" for="cb-step-q">Filter steps</label>
            <input class="ui-input" id="cb-step-q" type="search" value=${stepQ} placeholder="Filter steps by target or display name…"
              autocomplete="off" spellcheck="false"
              onInput=${(e) => { setStepQ(e.currentTarget.value); setStepShow(50); }} />
            <span class="ui-small ui-muted" role="status">Showing ${shownSteps.length} of ${stepRows.length}${stepFilter ? ` matching (of ${st.targets.length} steps)` : ' steps'}</span>
          </div>` : null}
          ${st.targets.length ? html`<ol class="cb-steps">
            ${shownSteps.map(({ t, i }) => html`
            <li class=${'cb-step' + (t.enabled === false ? ' is-off' : '')} key=${t.uid}
              draggable="true"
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
                ${t.connectionId ? html`<${Badge} tone=${connById(t.connectionId) ? 'ok' : 'err'}>pinned: ${connById(t.connectionId) ? (connById(t.connectionId).name || t.connectionId) : t.connectionId + ' (missing)'}<//>` : null}
                ${t.allowedConnectionIds && t.allowedConnectionIds.length ? html`<${Badge} tone=${t.allowedConnectionIds.some((id) => connById(id)) ? 'ok' : 'err'}>subset: ${t.allowedConnectionIds.length} account${t.allowedConnectionIds.length === 1 ? '' : 's'}<//>` : null}
                ${st.strategy === 'weighted' ? html`<label class="cb-weight"><span class="sr-only">Weight for step ${i + 1}</span>
                  <input type="number" min="0" max="100" step="0.5" value=${t.weight} aria-label=${`Weight for step ${i + 1}`}
                    onInput=${(e) => patchTarget(t.uid, { weight: Number(e.currentTarget.value) })} />
                  <span class="ui-small ui-muted">${weightTotal ? Math.round(((Number(t.weight) || 0) / weightTotal) * 100) : 0}%</span></label>` : null}
                <span class="cb-tacts">
                  <button type="button" class="ui-iconbtn" aria-label=${`Move step ${i + 1} up`} disabled=${i === 0} onClick=${() => move(t.uid, -1)}><${Icon} name="arrow_upward" /></button>
                  <button type="button" class="ui-iconbtn" aria-label=${`Move step ${i + 1} down`} disabled=${i === st.targets.length - 1} onClick=${() => move(t.uid, 1)}><${Icon} name="arrow_downward" /></button>
                  <button type="button" class="ui-iconbtn" aria-label=${`${openUid === t.uid ? 'Collapse' : 'Expand'} step ${i + 1} settings`} aria-expanded=${openUid === t.uid}
                    onClick=${() => setOpenUid(openUid === t.uid ? null : t.uid)}><${Icon} name=${openUid === t.uid ? 'expand_less' : 'expand_more'} /></button>
                  <button type="button" class="ui-iconbtn" aria-label=${`Duplicate step ${i + 1}`}
                    onClick=${() => { const uid = ++editorSeq;
                      const copy = { ...t, uid, label: ((t.label || t.target) + ' copy').slice(0, 120),
                        schedule: t.schedule ? JSON.parse(JSON.stringify(t.schedule)) : null };
                      patch({ targets: [...st.targets.slice(0, i + 1), copy, ...st.targets.slice(i + 1)] });
                      setOpenUid(uid); setStepQ(''); setStepShow((n) => Math.max(n, i + 2)); setErr('Duplicated step — change its target before saving (duplicate targets are blocked).'); }}>
                    <${Icon} name="content_copy" /></button>
                  <button type="button" class="ui-iconbtn" aria-label=${`Remove step ${i + 1}`} onClick=${() => patch({ targets: st.targets.filter((x) => x.uid !== t.uid) })}><${Icon} name="close" /></button>
                </span>
              </div>
              ${(() => { const n = nestedOf(t.target);
                if (!n || !n.combo || !openNested.includes(t.uid)) return null;
                return html`<div class="cb-nested-members">
                  <div class="ui-small"><b>${n.name}</b> · ${stratLabel(n.strategy)} · ${n.combo.enabled === false ? 'disabled (does not resolve as a step)' : 'enabled'}</div>
                  ${n.strategy !== 'priority' ? html`<div class="cb-nested-warn" role="status">“${n.name}” routes its own members by ${stratLabel(n.strategy)} when this combo reaches it.</div>` : null}
                  ${n.members.length ? html`<ol>${n.members.slice(0, 50).map((m) => html`<li><code title=${m.target}>${stepTitle(m)}</code>${m.enabled === false ? ' (disabled)' : ''}${nestedOf(m.target) ? ` — nested combo, ${stratLabel(nestedOf(m.target).strategy)}` : ''}</li>`)}</ol>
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
                <div class="ui-field">
                  <label for=${`cb-pin-${t.uid}`}>Pinned account (optional)</label>
                  <select class="ui-select" id=${`cb-pin-${t.uid}`} value=${t.connectionId || ''}
                    onChange=${(e) => patchTarget(t.uid, { connectionId: e.currentTarget.value, allowedConnectionIds: e.currentTarget.value ? [] : (t.allowedConnectionIds || []) })}>
                    <option value="">Any account — smart selection</option>
                    ${t.connectionId && !connById(t.connectionId) ? html`<option value=${t.connectionId}>${t.connectionId} (missing — step will be skipped)</option>` : null}
                    ${pinOptions(t).map((c) => html`<option value=${c.id} key=${c.id}>${connLabel(c)}</option>`)}
                  </select>
                  ${pinFallback(t) ? html`<span class="ui-help">No accounts are registered under “${String(t.target).split('/')[0]}”, so every account is listed — only pin one if its provider really serves this target, otherwise the step is skipped.</span>` : null}
                  <span class="ui-help">Only this account may serve the step; if it is disabled, cooling down or out of quota the step is skipped and the chain falls over — a sibling account is never substituted. Same model pinned to different accounts makes separate steps.</span>
                </div>
                <div class="ui-field">
                  <span id=${`cb-subset-${t.uid}-label`}>Allowed accounts — subset (optional)</span>
                  <div role="group" aria-labelledby=${`cb-subset-${t.uid}-label`}>
                    ${pinOptions(t).length ? pinOptions(t).map((c) => html`<label class="ui-check" key=${c.id}><input type="checkbox"
                      checked=${(t.allowedConnectionIds || []).includes(String(c.id))}
                      onChange=${(e) => { const cur = t.allowedConnectionIds || [];
                        const next = e.currentTarget.checked ? [...cur, String(c.id)] : cur.filter((id) => id !== String(c.id));
                        patchTarget(t.uid, { allowedConnectionIds: next, connectionId: next.length ? '' : (t.connectionId || '') }); }} /> ${connLabel(c)}</label>`)
                      : html`<span class="ui-help">No connections for this provider yet — add one under Providers first.</span>`}
                    ${(t.allowedConnectionIds || []).filter((id) => !connById(id)).map((id) => html`<label class="ui-check" key=${id}><input type="checkbox" checked
                      onChange=${() => patchTarget(t.uid, { allowedConnectionIds: (t.allowedConnectionIds || []).filter((x) => x !== id) })} /> ${id} (missing — ignored until it exists)</label>`)}
                  </div>
                  <span class="ui-help">Tick accounts to restrict this step to that subset; smart selection (cache affinity, quota headroom, load) chooses among them, and an account outside the subset is never substituted. None ticked = any account. A subset and a pinned account are alternatives — choosing one clears the other.</span>
                </div>
                <div class="cb-flags">
                  <${SwitchField} id=${`cb-en-${t.uid}`} label="Step on" checked=${t.enabled !== false}
                    onChange=${(v) => patchTarget(t.uid, { enabled: v })} />
                  <label class="ui-check"><input type="checkbox" checked=${!!t.hidden}
                    onChange=${(e) => patchTarget(t.uid, { hidden: e.currentTarget.checked })} /> Hide from model list (/v1/models)</label>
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
            <span>${stepRows.length - shownSteps.length} more step${stepRows.length - shownSteps.length === 1 ? '' : 's'} not shown — rendering hundreds of rows at once slows every edit.</span>
            <button type="button" class="ui-btn ghost sm" onClick=${() => setStepShow(stepShow + 50)}>Show 50 more</button>
            <button type="button" class="ui-btn ghost sm" onClick=${() => setStepShow(stepRows.length)}>Show all ${stepRows.length}</button>
          </div>` : null}
          ${stepFilter && !stepRows.length ? html`<div class="ui-small ui-muted">No step matches “${stepQ.trim()}”.</div>` : null}`
            : html`<${Empty} icon="account_tree" text="No targets yet — add one below." />`}
          ${st.strategy === 'weighted' && st.targets.length ? html`
            <div class="cb-weightbar"><${ShareBar} label=${`Weight total ${weightTotal}`} value=${weightTotal} pct=${Math.min(100, weightTotal)} /></div>` : null}
          <div class="cb-add">
            <label class="sr-only" for="cb-add-q">Add a target</label>
            <input class="ui-input" id="cb-add-q" value=${addQ} list="cb-models" placeholder="Search provider/model or combo name, or type a manual id…"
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
                  const off = inCombo || blocked;
                  return html`<label class="ui-check" key=${id}><input type="checkbox" disabled=${off}
                    checked=${picked.includes(id)}
                    onChange=${(e) => setPicked(e.currentTarget.checked ? [...picked, id] : picked.filter((x) => x !== id))} />
                    <code>${id}</code>${note ? ` ${note}` : ''}${inCombo ? ' (already a step)' : ''}</label>`;
                };
                return html`
                  <div class="cb-pick-group" id="cb-pick-models">Models</div>
                  ${modelIds.length ? modelIds.map((id) => row(id, capLabel(modelMetaOf(id)), false))
                    : html`<div class="ui-small ui-muted">No models match.</div>`}
                  <div class="cb-pick-group" id="cb-pick-combos">Combos (nested steps)</div>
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
            : html`<div class="ui-small ui-muted">These edits resolve to ${test.candidates.length} candidate${test.candidates.length === 1 ? '' : 's'} (dry-run — nothing saved):</div>
              <ol class="cs-chain">${test.candidates.slice(0, 50).map((c, i) => html`<li class="cs-node"><span class="cs-ord">${i + 1}</span>
                <span class="cs-tmain"><code>${c.provider}${c.model ? '/' + c.model : ''}</code>${c.skipReason ? ` · ${c.skipReason}` : ''}</span>
                <span class="cs-chips"><${Badge} tone=${c.skipReason ? 'warn' : 'ok'}>${c.skipReason ? 'would skip' : 'reachable'}<//></span></li>`)}</ol>
              ${test.candidates.length > 50 ? html`<div class="ui-small ui-muted">+${test.candidates.length - 50} more candidates not shown.</div>` : null}
              ${test.skipReasons && test.skipReasons.length ? html`<div class="ui-small ui-muted">Skipped steps: ${test.skipReasons.slice(0, 20).map((r) => `${r.target} — ${r.reason}`).join(' · ')}${test.skipReasons.length > 20 ? ` · +${test.skipReasons.length - 20} more` : ''}</div>` : null}`)
            : html`<div class="ui-small ui-muted">Test cascade dry-runs the edits above against live circuit state, with a reason for every skipped step. Nothing is saved.</div>`}
          ${probe ? (probe.error
            ? html`<${ErrorBox} message=${`Probe failed — ${probe.error}`} />`
            : html`<div class="ui-small ui-muted">Probe results (1-token request per candidate):</div>
              <ol class="cs-chain">${probe.candidates.slice(0, 50).map((c, i) => html`<li class="cs-node"><span class="cs-ord">${i + 1}</span>
                <span class="cs-tmain"><code>${c.provider}${c.model ? '/' + c.model : ''}</code>
                ${c.latency_ms != null ? ` · ${c.latency_ms} ms` : ''}${c.detail ? ` · ${c.detail}` : ''}</span>
                <span class="cs-chips"><${Badge} tone=${c.ok === false || c.available === false ? 'err' : 'ok'}>${c.ok === false || c.available === false ? 'failed' : 'ok'}<//></span></li>`)}</ol>`) : null}
          <div class="ui-small ui-muted">Retries, retry delay, failover-on-429, description and per-step account subsets are honoured by the gateway. Concurrency limits, stickiness and per-step timeouts are not implemented and are not shown as fake controls — sending them is rejected (400). Unknown strategy names are also rejected instead of silently becoming Priority.</div>
        <//>
        <div class="cb-editor-foot">
          <${Button} variant="ghost" onClick=${(e) => { if (!dirty || window.uiArmConfirm(e.currentTarget, 'Confirm discard')) setPage('combos'); }}>Cancel<//>
          <${Button} variant="primary" disabled=${saving} onClick=${save}>${saving ? 'Saving…' : st.id ? 'Save combo' : 'Create combo'}<//>
        </div>
      </div>`;
    }
    render(html`<${Editor} />`, host);
    const nameInput = host.querySelector('#cb-f-name');
    if (nameInput) nameInput.focus();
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
      <ol class="cs-chain">${chain.slice(0, 50).map((c, i) => {
        const ok = c.available !== false && !c.modelBanned;
        return `<li class="cs-node${i === 0 && ok ? ' is-sel' : ''}">
          <span class="cs-ord">${i + 1}</span>
          <span class="cs-tmain"><code>${esc(c.provider)}${c.model ? '/' + esc(c.model) : ''}</code>
            <span class="ui-small ui-muted">${i === 0 && ok ? 'first reachable' : 'fallback'}</span></span>
          <span class="cs-chips"><span class="ui-chip ${ok ? 'ok' : 'err'}"><span class="ui-dot"></span>${esc(c.modelBanned ? 'model banned' : ok ? 'reachable' : 'unavailable')}</span></span>
        </li>`;
      }).join('')}</ol>${chain.length > 50 ? `<div class="ui-small ui-muted">+${chain.length - 50} more candidates not shown.</div>` : ''}`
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
    const shown = cands.slice(0, 50);
    if (chosen && !shown.includes(chosen)) shown.push(chosen);
    const meta = [
      sel.contextLength ? `Context ${nf(sel.contextLength)} tokens` : '',
      Array.isArray(sel.modalities) && sel.modalities.length ? sel.modalities.join(' + ') : '',
      h && h.resolved ? `resolves to ${h.resolved.length} target${h.resolved.length === 1 ? '' : 's'}` : '',
    ].filter(Boolean).join(' · ');
    return head + `<ol class="cs-chain">${shown.map((c) => { const i = cands.indexOf(c); return `<li class="cs-node${c === chosen ? ' is-sel' : ''}">
        <span class="cs-ord">${i + 1}</span>
        <span class="cs-tmain">
          <code title="${esc(c.model ? `${c.provider}/${c.model}` : c.provider)}">${esc(c.model ? `${c.provider}/${c.model}` : c.provider)}</code>
          <span class="ui-small ui-muted">${c === chosen ? 'serving now' : 'fallback'}</span>
        </span>
        <span class="cs-chips">${candidateChip(c)}${c.supportsVision ? ICON('image', 'font-size:14px;opacity:.45') : ''}</span>
      </li>`; }).join('')}</ol>
      ${cands.length > shown.length ? `<div class="ui-small ui-muted">Showing ${shown.length} of ${cands.length} candidates${chosen && cands.indexOf(chosen) >= 50 ? ' (including the one serving now)' : ''}.</div>` : ''}
      ${meta ? `<div class="ui-small ui-muted">${esc(meta)}</div>` : ''}`;
  }

  function studioSide(sel) {
    if (!sel) return `<h3>Requests</h3><div class="ui-small ui-muted">No combo selected.</div>`;
    const h = healthRow(sel.combo);
    const rows = h ? [
      ['Requests', nf(h.requests)],
      ['Success', h.requests ? pct(h.success_rate) : '—'],
      ['Latency', h.requests ? `${nf(h.avg_latency_ms)} ms` : '—'],
      ['Members ready', `${h.members_available || 0} / ${(h.model_status || []).length || (h.members || []).length}`],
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
        <ol class="cs-chain">${dry.candidates.slice(0, 6).map((c, i) => `<li class="cs-node">
          <span class="cs-ord">${i + 1}</span>
          <span class="cs-tmain"><code>${esc(c.provider)}${c.model ? '/' + esc(c.model) : ''}</code></span>
          <span class="cs-chips"><span class="ui-chip ${c.available === false || c.modelBanned ? 'err' : 'ok'}"><span class="ui-dot"></span>${esc(c.available === false || c.modelBanned ? 'unavailable' : 'reachable')}</span></span>
        </li>`).join('')}</ol>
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
            <div class="ui-phead-sub">A combo is one model id backed by ordered targets. The strategy picks who serves first; the rest are fallbacks. Edit here; watch the live resolved chain in the cascade view.</div>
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
            <label class="cb-sort-wrap"><span class="ui-small ui-muted">Sort</span>
              <select class="ui-input" id="cb-sort" aria-label="Sort combos">
                <option value="last" selected>Last used</option>
                <option value="name">Name</option>
                <option value="targets">Steps</option>
                <option value="strategy">Strategy</option>
                <option value="status">Health</option>
              </select>
              <button type="button" class="ui-iconbtn" id="cb-sort-dir" title="Reverse sort" aria-label="Reverse sort">${ICON('arrow_downward')}</button>
            </label>
            <span class="ui-spacer"></span>
            <button type="button" class="ui-btn ghost" id="cb-live">${ICON('account_tree')}Live cascade</button>
            <button type="button" class="ui-btn ghost" id="cb-export">${ICON('download')}Export</button>
            <button type="button" class="ui-btn ghost" id="cb-import">${ICON('upload')}Import</button>
            <input type="file" id="cb-import-file" accept="application/json,.json" hidden aria-label="Import combos JSON">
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
              if (!window.uiArmConfirm(btn)) return;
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
              if (!chain.length) { toast(`Nothing connected resolves ${id}`, false); b.disabled = false; return; }
              const providers = [...new Set(chain.map((c) => (c.model ? `${c.provider}/${c.model}` : c.provider)))];
              const baseName = `${id.replace(/^auto\//, '')}-snapshot`;
              let name = baseName;
              for (let n = 2; C.combos.some((c) => c.name.toLowerCase() === name.toLowerCase()); n++) name = `${baseName}-${n}`;
              const res = await api('/v1/combos/managed', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ name, strategy: b.dataset.strategy || 'priority', providers, models: [], enabled: true }) });
              const outcome = saveOutcome(name, 'created', res);
              toast(outcome.dead ? outcome.msg : `${outcome.msg} (from ${id})`, !outcome.dead);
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
        if (newBtn) newBtn.addEventListener('click', () => openEditor(null));

        const exportBtn = $('cb-export');
        if (exportBtn) exportBtn.addEventListener('click', () => {
          const data = { combos: C.combos.filter((c) => c.source !== 'config').map(({ source, ...rest }) => rest) };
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
          importBtn.addEventListener('click', () => importFile.click());
          importFile.addEventListener('change', async () => {
            const file = importFile.files && importFile.files[0];
            importFile.value = '';
            if (!file) return;
            try {
              const parsed = JSON.parse(await file.text());
              const list = Array.isArray(parsed) ? parsed : (Array.isArray(parsed.combos) ? parsed.combos : [parsed]);
              const existingNames = new Set(C.combos.map((c) => c.name.toLowerCase()));
              let downgraded = 0;
              let ok = 0; const failures = []; const dead = [];
              for (const raw of list) {
                if (!raw || typeof raw !== 'object' || !raw.name) { failures.push('entry without a name'); continue; }
                let name = String(raw.name);
                if (existingNames.has(name.toLowerCase())) { let n = 1; while (existingNames.has(`${name}-import${n > 1 ? '-' + n : ''}`.toLowerCase())) n++; name = `${name}-import${n > 1 ? '-' + n : ''}`; }
                existingNames.add(name.toLowerCase());
                if (raw.strategy && !STRATEGIES.some(([id]) => id === raw.strategy)) downgraded++;
                const targets = targetsOf(raw);
                const payload = {
                  id: '', name,
                  strategy: STRATEGIES.some(([id]) => id === raw.strategy) ? raw.strategy : 'priority',
                  enabled: raw.enabled !== false,
                  tags: Array.isArray(raw.tags) ? raw.tags : [],
                  ...(raw.description ? { description: raw.description } : {}),
                  max_retries: Number(raw.max_retries ?? raw.maxRetries) || 0,
                  retry_delay_ms: Number(raw.retry_delay_ms ?? raw.retryDelayMs) || 0,
                  failover_on_429: (raw.failover_on_429 ?? raw.failoverOn429) !== false,
                  providers: targets.filter((t) => t.enabled !== false).map((t) => t.target), models: [],
                  targets: targets.map((t) => ({ target: t.target, weight: Number(t.weight) || 0, hidden: !!t.hidden,
                    fallback_only_on_quota_exhaustion: !!t.quota, enabled: t.enabled !== false,
                    ...(t.label ? { label: t.label } : {}), ...(t.schedule ? { schedule: t.schedule } : {}),
                    ...(t.connectionId ? { connection_id: t.connectionId } : {}),
                    ...(t.allowedConnectionIds && t.allowedConnectionIds.length ? { allowed_connection_ids: t.allowedConnectionIds } : {}) })),
                };
                try {
                  const res = await api('/v1/combos/managed', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(payload) });
                  ok++;
                  if (saveOutcome(name, 'imported', res).dead) dead.push(name);
                }
                catch (e) { failures.push(`${name}: ${(e && e.message) || 'failed'}`); }
              }
              toast(`Imported ${ok} combo${ok === 1 ? '' : 's'}${failures.length ? `, ${failures.length} failed` : ''}${downgraded ? ` — ${downgraded} had an unsupported strategy and were imported as Priority` : ''}${dead.length ? ` — warning: ${dead.join(', ')} resolve${dead.length === 1 ? 's' : ''} to nothing right now` : ''}`, !failures.length && !dead.length && !downgraded);
              if (failures.length) console.warn('combo import failures', failures);
              if (dead.length) console.warn('combo import: saved but resolves to nothing', dead);
              loadCombos();
            } catch (e) { toast(`Import failed — ${(e && e.message) || 'invalid JSON'}`, false); }
          });
        }

        syncFilter();
        loadCombos();
      } catch (e) {
        const host = $('cb-body');
        if (host) host.innerHTML = `<div style="padding:var(--sp-4)"><div class="ui-error">Combos page failed to start — ${esc((e && e.message) || e)}</div></div>`;
      }
    },
  };

  PAGES.combostudio = {
    title: 'Combos · Live cascade',
    body() {
      pageCss();
      return `<div class="ui-page" id="cs-page">
        <div class="ui-phead">
          <div class="ui-phead-main">
            <h1>Live cascade</h1>
            <div class="ui-phead-sub">Read-only live view: what each combo resolves to right now (health, cooldowns, counters). To change a combo, edit it on the Combos page — this view never edits.</div>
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
