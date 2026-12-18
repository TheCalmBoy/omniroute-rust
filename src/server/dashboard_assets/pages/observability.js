/* pages/observability.js — Logs (Preact, slice 4) + Usage analytics.
 *
 * Registers PAGES.logs and PAGES.usage. Self-contained: page CSS ships from
 * here through uiStyle('observability', …), every chart is inline SVG, no
 * library, no build step. Reads only the classic-script globals app.js already
 * exposes (PAGES, CURRENT_PAGE, api, esc, toast, $, readLogs, uiStyle).
 *
 * Endpoints, and the fields each one really returns:
 *   GET /v1/history?limit&days        { days, limit, total, returned, writer, entries[] }
 *   GET /v1/logs?limit                { logs[] }
 *   GET /v1/usage/analytics           { summary{successRatePct, avgLatencyMs, firstRequest,
 *                                       lastRequest, …}, dailyTrend[], byModel[]/byProvider[]
 *                                       {…, lastUsed}, byServiceTier[], activityMap{},
 *                                       weeklyPattern[]/weeklyTokens[]/weeklyCounts[],
 *                                       errorBreakdown[{errorType, count}] }
 *   GET /v1/stats/providers           { providers[], sampled }
 *   GET /v1/stats                     { pid, uptime_s, requests, failures, … }
 * Request rows are state::RequestLogEntry: ts_ms, model, combo, combo_known,
 * routed_model, provider, account?, requester?, endpoint, status, latency_ms,
 * tokens_saved, compressed, prompt_tokens, completion_tokens, stream.
 */
(function () {
  'use strict';

  /* ───────────────────────────── style ─────────────────────────────────── */

  const CSS = `
/* the shell already pads main#page; a split pane wants that width back */
.ui-page.obs { max-width: none; padding: 0; gap: var(--sp-3); }
.obs-phead { align-items: center; }
.obs-phead .ui-phead-actions { gap: var(--sp-2); }

/* ── logs: table-first (Preact, slice 4) ──────────────────────────────── */
.ui-page.lg { max-width: none; }
.lg-card { display: flex; flex-direction: column; min-width: 0; }
.lg-toolbar { flex-wrap: wrap; overflow: visible; row-gap: var(--sp-2); }
.lg-toolbar .ui-search { flex: 1 1 220px; max-width: 420px; }
.lg-live-dot { width: 6px; height: 6px; border-radius: 999px; background: var(--color-text-muted); display: inline-block; }
.lg-live[aria-pressed="true"] { color: var(--color-primary); border-color: color-mix(in srgb, var(--color-primary) 40%, transparent); }
.lg-live[aria-pressed="true"] .lg-live-dot { background: var(--color-primary); box-shadow: 0 0 0 3px var(--ci-color-accent-surface-subtle); }
.lg-counters { white-space: nowrap; font-variant-numeric: tabular-nums; }
.lg-counters .ok { color: var(--ui-ok); }
.lg-counters .err { color: #f87171; font-weight: 600; }
html[data-theme="light"] .lg-counters .err { color: var(--ui-err); }
.lg-export-fmt { height: 30px; }
.lg-fmt { display: inline-flex; align-items: center; gap: 6px; }
.lg-filter-wrap .ui-popover { left: auto; right: 0; }
.lg-filter-wrap { position: relative; }
.lg-chips { display: flex; flex-wrap: wrap; gap: var(--sp-2); align-items: center; padding: var(--sp-2) var(--sp-4); border-bottom: 1px solid var(--table-cell-border); }
.lg-chip { display: inline-flex; align-items: center; gap: 4px; height: 24px; padding: 0 4px 0 8px; border: 1px solid var(--color-border); border-radius: 999px; background: var(--color-bg-alt); font-size: var(--fs-2); }
.lg-chip button { display: inline-flex; background: none; border: 0; cursor: pointer; color: var(--color-text-muted); padding: 2px; border-radius: 999px; }
.lg-chip button:hover { color: var(--color-text-main); }
.lg-chip .material-symbols-outlined { font-size: 14px; }
.lg-new { align-self: center; margin: var(--sp-2) auto 0; }
.lg-table-wrap { overflow: auto; max-height: calc(100vh - 330px); min-height: 320px; }
.lg-tbl { width: 100%; }
.lg-tbl thead th { position: sticky; top: 0; z-index: 2; background: var(--table-header-bg); }
.lg-tbl tbody tr { cursor: pointer; height: 36px; }
.lg-tbl tbody tr:hover { background: var(--table-row-hover); }
.lg-tbl tbody tr[aria-current="true"] { background: var(--ci-color-accent-surface-subtle); box-shadow: inset 2px 0 0 var(--color-primary); }
.lg-tbl tbody tr:focus-visible { outline: var(--ui-focus-ring); outline-offset: -2px; }
.lg-tbl td { white-space: nowrap; font-variant-numeric: tabular-nums; }
.lg-tbl .t { color: var(--color-text-muted); font-size: var(--fs-2); }
.lg-tbl .model { font-weight: 550; max-width: 320px; overflow: hidden; text-overflow: ellipsis; }
.lg-tbl .model small { display: block; font-weight: 400; color: var(--color-text-muted); font-size: var(--fs-1); overflow: hidden; text-overflow: ellipsis; }
.lg-tbl .prov, .lg-tbl .lg-combo, .lg-tbl .lg-key, .lg-tbl .lg-acct, .lg-tbl .lg-endpoint { color: var(--color-text-muted); max-width: 160px; overflow: hidden; text-overflow: ellipsis; }
.lg-tbl .lg-key { color: var(--color-text-main); }
.lg-tbl .cache-hit { color: var(--ui-ok); }
.lg-status { display: inline-flex; align-items: center; gap: 6px; font-variant-numeric: tabular-nums; }
.lg-tbl tbody tr { height: 32px; }
.lg-tbl td { padding-top: 3px; padding-bottom: 3px; }
.lg-pill { display:inline-flex; align-items:center; gap:4px; height:20px; padding:0 7px; border-radius:999px; font-size:11px; font-weight:650; border:1px solid var(--color-border); background:var(--color-bg-alt); color:var(--color-text-muted); max-width:170px; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; vertical-align:middle; }
.lg-pill.ok { color:var(--ui-ok); border-color:color-mix(in srgb,var(--ui-ok) 45%,transparent); background:color-mix(in srgb,var(--ui-ok) 10%,transparent); }
.lg-pill.warn { color:#e8b36a; border-color:color-mix(in srgb,#e8b36a 45%,transparent); background:color-mix(in srgb,#e8b36a 10%,transparent); }
.lg-pill.err { color:#f87171; border-color:color-mix(in srgb,#f87171 50%,transparent); background:color-mix(in srgb,#f87171 12%,transparent); }
html[data-theme="light"] .lg-pill.err { color:var(--ui-err); }
.lg-pill.cache { color:#7dd3c8; border-color:color-mix(in srgb,#7dd3c8 40%,transparent); }
.lg-pill.saved { color:var(--color-primary); border-color:color-mix(in srgb,var(--color-primary) 40%,transparent); }
.lg-prov-dot { width:7px; height:7px; border-radius:999px; flex:0 0 auto; }
.lg-lat-fast { color:var(--ui-ok); } .lg-lat-mid { color:#e8b36a; } .lg-lat-slow { color:#f87171; font-weight:600; }
.lg-dtabs { display:flex; gap:2px; flex-wrap:wrap; border-bottom:1px solid var(--color-border); margin-bottom:var(--sp-3); }
.lg-dtabs [role="tab"] { appearance:none; background:none; border:0; border-bottom:2px solid transparent; color:var(--color-text-muted); font:inherit; font-size:var(--fs-2); font-weight:600; padding:6px 10px; cursor:pointer; min-height:32px; }
.lg-dtabs [role="tab"][aria-selected="true"] { color:var(--color-primary); border-bottom-color:var(--color-primary); }
.lg-related { display:grid; gap:4px; }
.lg-related button { display:flex; gap:8px; align-items:center; text-align:left; background:var(--color-bg-alt); border:1px solid var(--color-border); border-radius:var(--r-1); padding:6px 8px; cursor:pointer; color:inherit; font:inherit; font-size:var(--fs-2); min-width:0; }
.lg-related button:hover { border-color:var(--color-primary); }
.lg-exp-grid { display:grid; grid-template-columns:1fr 1fr; gap:var(--sp-3); }
.lg-exp-cols { display:grid; grid-template-columns:repeat(auto-fill,minmax(130px,1fr)); gap:4px; }
@media(max-width:640px){.lg-exp-grid{grid-template-columns:1fr}}
.lg-foot { display: flex; flex-wrap: wrap; gap: var(--sp-2); padding: 6px var(--sp-4); border-top: 1px solid var(--table-cell-border); font-size: var(--fs-1); color: var(--color-text-muted); font-variant-numeric: tabular-nums; }
.lg-foot .sp { margin-left: auto; }
.lg-state { padding: var(--sp-4); }
.lg-filters { display: flex; flex-direction: column; gap: var(--sp-3); }
.lg-filters .ui-search { min-width: 0; width: 100%; }
.lg-facet-grid { display: grid; grid-template-columns: 1fr 1fr; gap: var(--sp-3) var(--sp-4); }
.lg-facet h3 { margin: 0 0 var(--sp-2); font-size: 10px; letter-spacing: .08em; text-transform: uppercase; color: var(--color-text-muted); font-weight: 650; }
.lg-facet-list { display: flex; flex-direction: column; gap: 1px; max-height: 168px; overflow: auto; }
.lg-check { display: flex; align-items: center; gap: 7px; padding: 3px 4px; border-radius: 4px; font-size: var(--fs-2); cursor: pointer; min-height: 24px; }
.lg-check:hover { background: var(--table-row-hover); }
.lg-check .lbl { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.lg-check .n { margin-left: auto; color: var(--color-text-muted); font-variant-numeric: tabular-nums; font-size: var(--fs-1); }
.lg-filters-foot { display: flex; align-items: center; gap: var(--sp-2); border-top: 1px solid var(--table-cell-border); padding-top: var(--sp-3); }
.obs-sec-h { display: flex; align-items: center; gap: 6px; font-size: 10px; letter-spacing: .1em; text-transform: uppercase; color: var(--color-text-muted); margin-top: var(--sp-4); }
.obs-sec-h .ui-iconbtn { margin-left: auto; }
.obs-kv { display: grid; grid-template-columns: minmax(96px, max-content) minmax(0, 1fr); gap: 4px var(--sp-3); font-size: var(--fs-2); }
.obs-kv > span { color: var(--color-text-muted); }
.obs-kv > b { font-weight: 550; min-width: 0; overflow-wrap: anywhere; font-variant-numeric: tabular-nums; }
.obs-rank { position: relative; height: 6px; border-radius: 999px; background: var(--color-bg-alt); border: 1px solid var(--color-border); margin-top: var(--sp-2); }
.obs-rank i { position: absolute; top: -2px; width: 1px; height: 8px; background: var(--color-text-muted); opacity: .7; }
.obs-rank u { position: absolute; top: 50%; width: 8px; height: 8px; margin: -4px 0 0 -4px; border-radius: 999px; background: var(--color-primary); }
.obs-tick { display: flex; justify-content: space-between; font-size: var(--fs-1); color: var(--color-text-muted); font-variant-numeric: tabular-nums; }
.obs-json { display: flex; flex-direction: column; gap: 4px; }
.obs-json pre { margin: 0; padding: var(--sp-2); max-height: 200px; overflow: auto; background: var(--color-bg-alt); border: 1px solid var(--color-border); border-radius: var(--r-1); font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: var(--fs-1); line-height: 1.55; color: var(--color-text-main); }
.obs-note { font-size: var(--fs-1); color: var(--color-text-muted); }
.lg-drawer-actions { display: flex; flex-wrap: wrap; gap: var(--sp-2); margin-top: var(--sp-4); }
@media (max-width: 1280px) {
  .lg-tbl .c-endpoint, .lg-tbl .c-saved { display: none; }
}
@media (max-width: 760px) {
  .lg-tbl .c-combo, .lg-tbl .c-cache, .lg-tbl .c-in, .lg-tbl .c-out, .lg-tbl .prov, .lg-tbl .c-prov, .lg-tbl .c-key, .lg-tbl .c-acct, .lg-tbl .c-endpoint, .lg-tbl .c-saved { display: none; }
  .lg-tbl .model { max-width: 128px; }
  .lg-tbl { min-width: 0; }
  .lg-tbl td, .lg-tbl th { padding-left: 6px; padding-right: 6px; }
  .lg-table-wrap { max-height: 58vh; }
  .lg-facet-grid { grid-template-columns: 1fr; }
  .lg-toolbar .ui-search { max-width: none; flex-basis: 100%; }
}

/* ── analytics consolidation tabs ───────────────────────────────────────── */
.ua-tabs { display:flex; gap:2px; flex-wrap:wrap; border-bottom:1px solid var(--color-border); }
.ua-tabs [role="tab"] { appearance:none; background:none; border:0; border-bottom:2px solid transparent;
  color:var(--color-text-muted); font:inherit; font-size:var(--fs-3); font-weight:550;
  padding:8px 12px; cursor:pointer; min-height:36px; }
.ua-tabs [role="tab"]:hover { color:var(--color-text-main); }
.ua-tabs [role="tab"][aria-selected="true"] { color:var(--color-primary); border-bottom-color:var(--color-primary); }
.ua-tabs [role="tab"]:focus-visible { outline:var(--ui-focus-ring); outline-offset:-2px; }
.ua-section { display:flex; flex-direction:column; gap:var(--sp-3); min-width:0; }
.ua-section h1 { font-size:var(--fs-5); margin:0; }
.ua-section table { width:100%; }
.ua-section .s-err { color:#f87171; }
html[data-theme="light"] .ua-section .s-err { color:var(--ui-err); }
@media (max-width:760px){ .ua-tabs [role="tab"]{ padding:8px; font-size:var(--fs-2);} }

/* ── usage: KPI + chart + table ─────────────────────────────────────────── */
.ua-kpis { display: grid; grid-template-columns: repeat(6, minmax(0, 1fr)); gap: var(--sp-2); }
.ua-kpi { padding: var(--sp-3); display: flex; flex-direction: column; gap: 2px; min-width: 0; }
.ua-kpi-lbl { font-size: 10px; letter-spacing: .1em; text-transform: uppercase; color: var(--color-text-muted); white-space: nowrap; }
.ua-kpi-val { font-size: var(--fs-6); font-weight: 650; letter-spacing: -.01em; line-height: 1.25; font-variant-numeric: tabular-nums; }
.ua-kpi-sub { font-size: var(--fs-1); color: var(--color-text-muted); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; min-height: 14px; }
.ua-spark { width: 100%; height: 26px; margin-top: var(--sp-2); display: block; }
.ua-spark .sp-line { fill: none; stroke: var(--color-primary); stroke-width: 1.4; stroke-linejoin: round; stroke-linecap: round; vector-effect: non-scaling-stroke; }
.ua-spark .sp-area { fill: var(--ci-color-accent-surface-subtle); stroke: none; }
.ua-spark .sp-flat { stroke: var(--color-text-muted); stroke-width: 1; stroke-dasharray: 2 3; vector-effect: non-scaling-stroke; }
.ua-kpi.is-err .sp-line { stroke: var(--ui-err); }
.ua-kpi.is-err .sp-area { fill: var(--ui-err-bg); }

.ua-chart-wrap { position: relative; padding: var(--sp-2) var(--sp-2) 0 0; }
.ua-chart { width: 100%; height: auto; display: block; overflow: visible; }
.ua-chart text { font-size: 10px; fill: var(--color-text-muted); font-variant-numeric: tabular-nums; }
.ua-chart .gl { stroke: var(--table-cell-border); stroke-width: 1; vector-effect: non-scaling-stroke; }
.ua-chart .s-req { fill: none; stroke: var(--color-primary); stroke-width: 1.7; stroke-linejoin: round; stroke-linecap: round; vector-effect: non-scaling-stroke; }
.ua-chart .s-tok { fill: none; stroke: var(--color-text-muted); stroke-width: 1.4; stroke-dasharray: 3 3; vector-effect: non-scaling-stroke; }
.ua-chart .s-err { fill: none; stroke: var(--ui-err); stroke-width: 1.4; vector-effect: non-scaling-stroke; }
.ua-chart .area { fill: var(--ci-color-accent-surface-subtle); }
.ua-chart .cross { stroke: var(--color-text-muted); stroke-width: 1; stroke-dasharray: 2 2; opacity: .65; vector-effect: non-scaling-stroke; }
.ua-chart .dot { stroke: var(--color-surface); stroke-width: 1.5; }
.ua-chart .hit { fill: transparent; }
.ua-readout {
  position: absolute; top: var(--sp-2); right: var(--sp-3); pointer-events: none;
  background: var(--color-bg-alt); border: 1px solid var(--color-border); border-radius: var(--r-1);
  padding: 6px var(--sp-2); font-size: var(--fs-1); min-width: 148px; opacity: 0;
}
.ua-readout.on { opacity: 1; }
.ua-readout b { display: block; font-size: var(--fs-2); font-weight: 550; margin-bottom: 3px; font-variant-numeric: tabular-nums; }
.ua-readout .row { display: flex; align-items: center; gap: 6px; font-variant-numeric: tabular-nums; }
.ua-readout .row .v { margin-left: auto; color: var(--color-text-main); }
.ua-readout i { width: 7px; height: 7px; border-radius: 2px; flex: 0 0 auto; }
.ua-readout i.req { background: var(--color-primary); }
.ua-readout i.tok { background: var(--color-text-muted); }
.ua-readout i.err { background: var(--ui-err); }
.ua-legend { display: flex; gap: 2px; margin-left: auto; flex-wrap: wrap; }
.ua-legend button {
  display: inline-flex; align-items: center; gap: 6px; cursor: pointer;
  background: none; border: 1px solid transparent; border-radius: 999px;
  color: var(--color-text-muted); font: inherit; font-size: var(--fs-1); padding: 2px var(--sp-2);
}
.ua-legend button[aria-pressed="true"] { color: var(--color-text-main); border-color: var(--color-border); background: var(--color-bg-alt); }
.ua-legend i { width: 8px; height: 8px; border-radius: 2px; }
.ua-legend i.req { background: var(--color-primary); }
.ua-legend i.tok { background: var(--color-text-muted); }
.ua-legend i.err { background: var(--ui-err); }
.ua-tbl-wrap { max-height: 340px; overflow: auto; }
.ua-bar { position: relative; height: 4px; border-radius: 999px; background: var(--color-bg-alt); min-width: 56px; }
.ua-bar i { position: absolute; inset: 0 auto 0 0; border-radius: 999px; background: var(--color-primary); }
.ua-foot { display: flex; gap: var(--sp-3); flex-wrap: wrap; }
.ua-body { display: flex; flex-direction: column; gap: var(--sp-3); min-width: 0; }
.ua-body > * { min-width: 0; }
#ua-page .ui-table-wrap { max-width: 100%; }
.ua-pad { padding: var(--sp-3) var(--sp-4); }
.ua-pad > .ui-card { border: 0; }
.ua-kpis .ui-kpi { min-width: 0; }
.ua-two { display: grid; grid-template-columns: minmax(0, 2fr) minmax(0, 1fr); gap: var(--sp-3); align-items: start; }
.ua-share-list { display: flex; flex-direction: column; gap: var(--sp-3); }
.ua-heat-wrap { overflow-x: auto; padding-bottom: var(--sp-1); }
.ua-heat-months { display: grid; grid-auto-flow: column; grid-auto-columns: 12px; gap: 3px; width: max-content; margin-left: 34px; font-size: 10px; color: var(--color-text-muted); }
.ua-heat-row { display: flex; gap: 6px; }
.ua-heat-days { display: grid; grid-template-rows: repeat(7, 12px); gap: 3px; width: 28px; font-size: 10px; color: var(--color-text-muted); text-align: right; }
.ua-heat-legend { display: flex; gap: 4px; align-items: center; font-size: 11px; color: var(--color-text-muted); margin-top: 6px; }
.ua-heat-legend i { width: 12px; height: 12px; border-radius: 3px; border: 1px solid var(--table-cell-border); display: inline-block; }
.ua-heat { display: grid; grid-auto-flow: column; grid-template-rows: repeat(7, 12px); gap: 3px; width: max-content; }
.ua-heat button { width: 12px; height: 12px; padding: 0; border: 1px solid var(--table-cell-border); border-radius: 3px; background: var(--color-bg-alt); cursor: pointer; }
.ua-heat button:focus-visible { outline: var(--ui-focus-ring); outline-offset: 1px; }
.ua-heat .l1 { background: color-mix(in srgb, var(--color-primary) 25%, var(--color-bg-alt)); }
.ua-heat .l2 { background: color-mix(in srgb, var(--color-primary) 45%, var(--color-bg-alt)); }
.ua-heat .l3 { background: color-mix(in srgb, var(--color-primary) 70%, var(--color-bg-alt)); }
.ua-heat .l4 { background: var(--color-primary); }
.ua-week { display: grid; grid-template-columns: repeat(7, minmax(0, 1fr)); gap: var(--sp-1); text-align: center; }
.ua-week .sq { height: 28px; border-radius: var(--r-1); border: 1px solid var(--table-cell-border); background: var(--color-bg-alt); }
.ua-week .l1 { background: color-mix(in srgb, var(--color-primary) 25%, var(--color-bg-alt)); }
.ua-week .l2 { background: color-mix(in srgb, var(--color-primary) 45%, var(--color-bg-alt)); }
.ua-week .l3 { background: color-mix(in srgb, var(--color-primary) 70%, var(--color-bg-alt)); }
.ua-week .l4 { background: var(--color-primary); }
.ua-week span { font-size: var(--fs-1); color: var(--color-text-muted); }
.ua-week .wv { display: block; color: var(--color-text-main); font-variant-numeric: tabular-nums; white-space: nowrap; }
.ua-week .wn { display: block; font-variant-numeric: tabular-nums; white-space: nowrap; }
.ua-week-note { margin-top: var(--sp-2); }
.ua-tier-note { padding: var(--sp-3) var(--sp-4); font-size: var(--fs-2); color: var(--color-text-muted); line-height: 1.55; }
.ua-tier-note b { color: var(--color-text-main); font-weight: 600; }
.ua-last { white-space: nowrap; font-variant-numeric: tabular-nums; }
.ua-last small { display: block; color: var(--color-text-muted); font-size: var(--fs-1); }
@media (max-width: 560px) { .ua-week .wn { display: none; } }
.ua-err-num { color: color-mix(in srgb, var(--ui-err) 55%, white); font-weight: 600; }
.ua-sr { position: absolute; width: 1px; height: 1px; overflow: hidden; clip: rect(0 0 0 0); white-space: nowrap; }
table.ua-sr { table-layout: fixed; } table.ua-sr td, table.ua-sr th { overflow: hidden; }
@media (max-width: 900px) { .ua-two { grid-template-columns: minmax(0, 1fr); } }

/* ── responsive ─────────────────────────────────────────────────────────── */
@media (max-width: 1240px) { .ua-kpis { grid-template-columns: repeat(3, minmax(0, 1fr)); } }

@media (max-width: 760px) {
  #ua-page .ui-phead-actions { flex-wrap: wrap; margin-left: 0; }
  .ua-kpis { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  .ua-kpi-val { font-size: var(--fs-5); }
  .ua-card-head { flex-wrap: wrap; }
  .ua-legend { margin-left: 0; width: 100%; }
}

`;

  function ensureStyle() {
    if (typeof uiStyle === 'function') { uiStyle('observability', CSS); return; }
    let el = document.getElementById('ui-style-observability');
    if (!el) { el = document.createElement('style'); el.id = 'ui-style-observability'; document.head.appendChild(el); }
    el.textContent = CSS;
  }

  /* ───────────────────────────── formatting ────────────────────────────── */

  const N = (v) => { const n = Number(v); return Number.isFinite(n) ? n : 0; };
  const nInt = (v) => N(v).toLocaleString('en-US');

  function nCompact(v) {
    const n = N(v), a = Math.abs(n);
    const cut = (x) => x.toFixed(1).replace(/\.0$/, '');
    if (a >= 1e9) return cut(n / 1e9) + 'B';
    if (a >= 1e6) return cut(n / 1e6) + 'M';
    if (a >= 1e4) return cut(n / 1e3) + 'K';
    return nInt(n);
  }
  const nMs = (v) => (N(v) >= 1000 ? (N(v) / 1000).toFixed(2) + ' s' : Math.round(N(v)) + ' ms');
  const pad2 = (n) => String(n).padStart(2, '0');

  function parts(ms) {
    const d = new Date(N(ms));
    return {
      y: d.getUTCFullYear(), mo: pad2(d.getUTCMonth() + 1), da: pad2(d.getUTCDate()),
      h: pad2(d.getUTCHours()), mi: pad2(d.getUTCMinutes()), s: pad2(d.getUTCSeconds()),
    };
  }
  const dayOf = (ms) => { const p = parts(ms); return p.y + '-' + p.mo + '-' + p.da; };
  const clockOf = (ms) => { const p = parts(ms); return p.h + ':' + p.mi + ':' + p.s; };
  const stampOf = (ms) => dayOf(ms) + ' ' + clockOf(ms);
  function agoOf(ms) {
    const s = Math.max(0, Math.round((Date.now() - N(ms)) / 1000));
    if (s < 60) return s + 's ago';
    if (s < 3600) return Math.round(s / 60) + 'm ago';
    if (s < 86400) return Math.round(s / 3600) + 'h ago';
    return Math.round(s / 86400) + 'd ago';
  }

  /* latency percentiles over a row set — nearest-rank, no interpolation */
  function pctl(sortedAsc, p) {
    if (!sortedAsc.length) return 0;
    const i = Math.min(sortedAsc.length - 1, Math.max(0, Math.round((p / 100) * (sortedAsc.length - 1))));
    return sortedAsc[i];
  }
  function latStats(rows) {
    const a = rows.map((r) => N(r.latency_ms)).sort((x, y) => x - y);
    return { p50: pctl(a, 50), p95: pctl(a, 95), max: a.length ? a[a.length - 1] : 0, n: a.length, sorted: a };
  }

  function niceMax(v) {
    const n = N(v);
    if (n <= 0) return 1;
    const p = Math.pow(10, Math.floor(Math.log10(n)));
    const f = n / p;
    const nf = f <= 1 ? 1 : f <= 2 ? 2 : f <= 2.5 ? 2.5 : f <= 5 ? 5 : 10;
    return nf * p;
  }

  const STATUS_TEXT = {
    200: 'ok', 201: 'created', 202: 'accepted', 204: 'no content',
    400: 'bad request', 401: 'unauthorised', 403: 'forbidden', 404: 'not found',
    422: 'unprocessable', 429: 'rate limited', 499: 'client closed',
    500: 'server error', 502: 'bad gateway', 503: 'unavailable', 504: 'gateway timeout',
  };
  const chipCls = (st) => (st < 300 ? 'ok' : st < 400 ? '' : st < 500 ? 'warn' : 'err');

  /* ───────────────────────────── clipboard ─────────────────────────────── */
  async function copyText(text) {
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(text);
        toast('copied to clipboard', true);
        return;
      }
      throw new Error('no clipboard');
    } catch (e) {
      try {
        const ta = document.createElement('textarea');
        ta.value = text;
        ta.setAttribute('readonly', '');
        ta.style.position = 'fixed';
        ta.style.opacity = '0';
        document.body.appendChild(ta);
        ta.select();
        const ok = document.execCommand('copy');
        ta.remove();
        toast(ok ? 'copied to clipboard' : 'copy failed', ok);
      } catch (e2) {
        toast('copy failed', false);
      }
    }
  }

  /* ══════════════════════════════ LOGS ══════════════════════════════════
   * Preact + htm (slice 4), mounted from this already-embedded classic file
   * via dynamic import — no new page file, so no dashboard.rs embed trap.
   * Table-first: full-width table, filters in a popover, detail in the kit
   * drawer, OK/ERR counters inline. Data contract unchanged: readLogs()
   * (durable history first, ring fallback), 500-row / 1-day sample, export
   * via GET /v1/logs/export. Facets/search/sort are client-side over that
   * sample and labelled as such; pagination/facet counts need eris. */

  const LOG_PAGE = (() => { try {
    const p = JSON.parse(localStorage.getItem('omniroute_ui_prefs') || 'null');
    const n = Number(p && p.log_page_size);
    return [25, 50, 100, 200].includes(n) ? n : 100;
  } catch (e) { return 100; } })(); // rows per page (dashboard preference)
  const SRC_LABEL = { durable: 'durable JSONL', ring: 'in-memory ring' };
  const WINDOW_MS = { '15m': 9e5, '1h': 36e5, '24h': 864e5 };
  const providerOf = (r) => r.provider || '(unrouted)';
  const modelOf = (r) => r.routed_model || r.model || '(none)';
  const comboOf = (r) => r.combo || '(none)';
  const requesterOf = (r) => r.requester || '(no key)';
  const accountOf = (r) => r.account || '(none)';
  const endpointOf = (r) => r.endpoint || '(unknown)';
  const maskIp = (ip) => {
    const s = String(ip || '');
    if (!s) return '—';
    if (s.includes(':')) return s.split(':').slice(0, 2).join(':') + ':…';
    const parts = s.split('.');
    return parts.length === 4 ? parts.slice(0, 3).join('.') + '.*' : s;
  };
  const provHue = (name) => { let h = 0; const s = String(name || '');
    for (let i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) % 360; return h; };
  const keyOf = (r) => String(N(r.ts_ms)) + '|' + modelOf(r) + '|' + N(r.status) + '|' + providerOf(r);

  async function mountLogs(host) {
    const kit = await import('../ui/kit.js');
    const { render } = await import('preact');
    const {
      html, useState, useEffect, useRef,
      PageHeader, Toolbar, Search, Segmented, Popover, Button, IconButton,
      Badge, Empty, ErrorBox, Skeleton, Drawer, Icon, usePaged, Pager,
      fmtCompact, fmtExact,
    } = kit;

    const COLS = [
      { key: 'ts', label: 'Time', sortable: true },
      { key: 'status', label: 'Status', sortable: true },
      { key: 'model', label: 'Model', sortable: true },
      { key: 'provider', label: 'Provider', sortable: true, cls: 'c-prov' },
      { key: 'combo', label: 'Combo', sortable: true, cls: 'c-combo' },
      { key: 'requester', label: 'API key', sortable: true, cls: 'c-key' },
      { key: 'account', label: 'Account', sortable: true, cls: 'c-acct' },
      { key: 'endpoint', label: 'Endpoint', sortable: true, cls: 'c-endpoint' },
      { key: 'in', label: 'In', sortable: true, align: 'right', cls: 'c-in' },
      { key: 'out', label: 'Out', sortable: true, align: 'right', cls: 'c-out' },
      { key: 'cache', label: 'Cache', sortable: true, align: 'right', cls: 'c-cache' },
      { key: 'saved', label: 'Saved', sortable: true, align: 'right', cls: 'c-saved' },
      { key: 'latency', label: 'Latency', sortable: true, align: 'right' },
    ];
    const sortVal = (r, k) => ({
      ts: N(r.ts_ms), status: N(r.status), model: modelOf(r), provider: providerOf(r),
      combo: comboOf(r), requester: requesterOf(r), account: accountOf(r),
      endpoint: endpointOf(r), in: N(r.prompt_tokens), out: N(r.completion_tokens),
      cache: N(r.cache_read_tokens), saved: N(r.tokens_saved), latency: N(r.latency_ms),
    }[k]);

    function LogsApp() {
      const [rows, setRows] = useState([]);
      const [source, setSource] = useState('ring');
      const [total, setTotal] = useState(null);
      const [loadedAt, setLoadedAt] = useState(0);
      const [loading, setLoading] = useState(true);
      const [error, setError] = useState(null);
      const [live, setLive] = useState(false);
      const [pending, setPending] = useState(null);
      const [q, setQ] = useState('');
      const [seg, setSeg] = useState('all');
      const [win, setWin] = useState('all');
      const [filters, setFilters] = useState({ status: [], provider: [], combo: [], model: [],
        requester: [], account: [], endpoint: [], streamOnly: false });
      const [filtersOpen, setFiltersOpen] = useState(false);
      const [facetQ, setFacetQ] = useState('');
      const [sort, setSort] = useState({ key: 'ts', dir: 'desc' });
      const [sel, setSel] = useState(null);
      const [exportOpen, setExportOpen] = useState(false);
      const [detailTab, setDetailTab] = useState('overview');
      const [exp, setExp] = useState({ format:'csv', days:'7', limit:'1000',
        provider:'', model:'', combo:'', cls:'', errors:false, stream:false,
        cols:['ts_ms','model','routed_model','provider','combo','status','latency_ms',
          'prompt_tokens','completion_tokens','cache_read_tokens','tokens_saved','stream'] });
      const seqRef = useRef(0);
      const wrapRef = useRef(null);
      const stateRef = useRef({});
      const facetCount = filters.status.length + filters.provider.length +
        filters.combo.length + filters.model.length + filters.requester.length +
        filters.account.length + filters.endpoint.length + (filters.streamOnly ? 1 : 0);
      const filtersActive = facetCount > 0 || !!q || seg !== 'all' || win !== 'all';
      stateRef.current = { live, filtersActive };

      const applyResult = (res) => {
        const sorted = (res.logs || []).slice().sort((a, b) => N(b.ts_ms) - N(a.ts_ms));
        setRows(sorted);
        setSource(res.source || 'ring');
        setTotal(res.total ?? sorted.length);
        setLoadedAt(Date.now());
        setError(null);
        setPending(null);
      };
      const load = async (quiet) => {
        const seq = ++seqRef.current;
        if (!quiet) { setLoading(true); setError(null); }
        try {
          const res = await readLogs({ limit: 500, days: 1 });
          if (seq !== seqRef.current) return;
          const scrolled = wrapRef.current && wrapRef.current.scrollTop > 40;
          if (quiet && stateRef.current.live && (scrolled || stateRef.current.filtersActive)) {
            const known = new Set(rows.map(keyOf));
            const fresh = (res.logs || []).filter((r) => !known.has(keyOf(r))).length;
            if (fresh) { setPending({ res, fresh }); return; }
          }
          applyResult(res);
        } catch (e) {
          if (seq === seqRef.current) setError((e && e.message) || 'request failed');
        } finally {
          if (seq === seqRef.current) setLoading(false);
        }
      };
      // load identity changes each render; keep the mount effect one-shot.
      const loadRef = useRef(load);
      loadRef.current = load;
      useEffect(() => { loadRef.current(false); }, []);
      useEffect(() => {
        if (!live) return undefined;
        const t = setInterval(() => {
          if (!document.contains(host)) { clearInterval(t); return; }
          if (typeof CURRENT_PAGE === 'string' && CURRENT_PAGE !== 'logs') { clearInterval(t); return; }
          if (!document.hidden) loadRef.current(true);
        }, 3000);
        return () => clearInterval(t);
      }, [live]);
      useEffect(() => {
        const onKey = (e) => {
          if (e.key !== '/' || e.metaKey || e.ctrlKey || e.altKey) return;
          const tag = (e.target && e.target.tagName) || '';
          if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return;
          const input = document.getElementById('lg-q');
          if (input) { e.preventDefault(); input.focus(); }
        };
        document.addEventListener('keydown', onKey);
        return () => document.removeEventListener('keydown', onKey);
      }, []);

      const matches = (r) => {
        if (win !== 'all' && Date.now() - N(r.ts_ms) > WINDOW_MS[win]) return false;
        if (seg === 'errors' && N(r.status) < 400) return false;
        if (seg === 'success' && N(r.status) >= 400) return false;
        if (filters.streamOnly && !r.stream) return false;
        if (filters.status.length && !filters.status.includes(Math.floor(N(r.status) / 100) + 'xx')) return false;
        if (filters.provider.length && !filters.provider.includes(providerOf(r))) return false;
        if (filters.combo.length && !filters.combo.includes(comboOf(r))) return false;
        if (filters.model.length && !filters.model.includes(modelOf(r))) return false;
        if (filters.requester.length && !filters.requester.includes(requesterOf(r))) return false;
        if (filters.account.length && !filters.account.includes(accountOf(r))) return false;
        if (filters.endpoint.length && !filters.endpoint.includes(endpointOf(r))) return false;
        if (q) {
          const hay = [r.model, r.routed_model, r.provider, r.combo, r.endpoint, r.requester, r.account]
            .filter(Boolean).join(' ').toLowerCase();
          if (!hay.includes(q.trim().toLowerCase())) return false;
        }
        return true;
      };
      const view = rows.filter(matches).slice().sort((a, b) => {
        const va = sortVal(a, sort.key), vb = sortVal(b, sort.key);
        const c = typeof va === 'string' ? va.localeCompare(vb) : va - vb;
        return sort.dir === 'asc' ? c : -c;
      });
      const paged = usePaged(view, LOG_PAGE,
        [q, seg, win, sort.key, sort.dir, JSON.stringify(filters)].join('|'));
      const shown = paged.pageRows;
      const okN = view.filter((r) => N(r.status) < 400).length;
      const errN = view.length - okN;
      const selected = sel ? view.find((r) => keyOf(r) === sel) || rows.find((r) => keyOf(r) === sel) : null;

      const facetEntries = (group) => {
        const map = new Map();
        if (group === 'status') ['2xx', '3xx', '4xx', '5xx'].forEach((k) => map.set(k, 0));
        for (const r of rows) {
          const k = group === 'status' ? Math.floor(N(r.status) / 100) + 'xx'
            : group === 'provider' ? providerOf(r)
            : group === 'combo' ? comboOf(r)
            : group === 'requester' ? requesterOf(r)
            : group === 'account' ? accountOf(r)
            : group === 'endpoint' ? endpointOf(r) : modelOf(r);
          map.set(k, (map.get(k) || 0) + 1);
        }
        return [...map.entries()]
          .filter(([k]) => !facetQ || k.toLowerCase().includes(facetQ.trim().toLowerCase()))
          .sort((a, b) => (b[1] - a[1]) || a[0].localeCompare(b[0]));
      };
      const toggleFacet = (group, value, on) => setFilters((f) => ({
        ...f,
        [group]: on ? [...f[group], value] : f[group].filter((v) => v !== value),
      }));
      const clearAll = () => {
        setQ(''); setSeg('all'); setWin('all');
        setFilters({ status: [], provider: [], combo: [], model: [],
          requester: [], account: [], endpoint: [], streamOnly: false });
      };
      const onSort = (key) => setSort((s) => s.key === key
        ? { key, dir: s.dir === 'asc' ? 'desc' : 'asc' }
        : { key, dir: ['model', 'provider', 'combo', 'requester', 'account', 'endpoint'].includes(key) ? 'asc' : 'desc' });

      const openExport = () => { setExp((x) => ({ ...x,
        provider: filters.provider.length === 1 ? filters.provider[0] : x.provider,
        model: q.trim() || x.model,
        combo: filters.combo.length === 1 ? filters.combo[0] : x.combo,
        errors: seg === 'errors' })); setExportOpen(true); };
      const doExport = async () => {
        const p = new URLSearchParams({ limit: exp.limit || '1000', format:'json',
          durable:'1', days: exp.days || '7' });
        if (exp.provider.trim()) p.set('provider', exp.provider.trim());
        if (exp.model.trim()) p.set('model', exp.model.trim());
        if (exp.combo.trim()) p.set('combo', exp.combo.trim());
        if (exp.cls) p.set('class', exp.cls);
        if (exp.errors) p.set('errors', 'true');
        if (exp.stream) p.set('stream', 'true');
        try {
          const r = await fetch('/v1/logs/export?' + p.toString(), {
            headers: { authorization: 'Bearer ' + (localStorage.getItem('omniroute_session') || '') },
          });
          if (!r.ok) throw new Error('HTTP ' + r.status);
          const rows = await r.json();
          const cols = exp.cols.length ? exp.cols : ['ts_ms','model','status'];
          let text, type;
          if (exp.format === 'json') {
            text = JSON.stringify(rows.map((row) => Object.fromEntries(
              cols.map((c) => [c, row[c] ?? null]))), null, 2);
            type = 'application/json';
          } else {
            const cell = (v) => { const t = v == null ? '' : String(v);
              return /[",\n]/.test(t) ? '"' + t.replace(/"/g, '""') + '"' : t; };
            text = [cols.join(',')].concat(rows.map((row) =>
              cols.map((c) => cell(row[c])).join(','))).join('\n') + '\n';
            type = 'text/csv';
          }
          const a = document.createElement('a');
          a.href = URL.createObjectURL(new Blob([text], { type }));
          a.download = 'omniroute-requests.' + exp.format;
          a.click();
          URL.revokeObjectURL(a.href);
          setExportOpen(false);
          if (typeof toast === 'function') toast('export downloaded · ' + rows.length + ' rows');
        } catch (e) {
          if (typeof toast === 'function') toast('export failed: ' + (e.message || e), false);
        }
      };

      const onRowKey = (e, i) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault();
          if (shown[i]) setSel(keyOf(shown[i]));
          return;
        }
        let next = null;
        if (e.key === 'ArrowDown') next = Math.min(shown.length - 1, i + 1);
        else if (e.key === 'ArrowUp') next = Math.max(0, i - 1);
        else if (e.key === 'Home') next = 0;
        else if (e.key === 'End') next = shown.length - 1;
        if (next == null) return;
        e.preventDefault();
        const el = wrapRef.current && wrapRef.current.querySelector(`tbody tr[data-i="${next}"]`);
        if (el) { el.focus(); el.scrollIntoView({ block: 'nearest' }); }
      };

      const facetGroup = (group, label) => html`
        <div class="lg-facet">
          <h3>${label}</h3>
          <div class="lg-facet-list">
            ${facetEntries(group).length
              ? facetEntries(group).map(([k, n]) => html`
                <label class="lg-check" key=${k}>
                  <input type="checkbox" checked=${filters[group].includes(k)}
                    disabled=${n === 0 && !filters[group].includes(k)}
                    onChange=${(e) => toggleFacet(group, k, e.currentTarget.checked)} />
                  <span class="lbl" title=${k}>${k}</span>
                  <span class="n">${fmtExact(n)}</span>
                </label>`)
              : html`<span class="obs-note">no values match</span>`}
          </div>
        </div>`;

      const chips = [
        ...filters.status.map((v) => ['status', v]),
        ...filters.provider.map((v) => ['provider', v]),
        ...filters.combo.map((v) => ['combo', v]),
        ...filters.model.map((v) => ['model', v]),
        ...filters.requester.map((v) => ['requester', v]),
        ...filters.account.map((v) => ['account', v]),
        ...filters.endpoint.map((v) => ['endpoint', v]),
        ...(filters.streamOnly ? [['streamOnly', 'stream only']] : []),
      ];

      const detail = selected ? (() => {
        const r = selected;
        const st = N(r.status), lat = N(r.latency_ms);
        const stats = latStats(view.length ? view : rows);
        const max = Math.max(stats.max, lat, 1);
        const rank = stats.n > 1
          ? Math.round((stats.sorted.filter((v) => v <= lat).length / stats.n) * 100) : 50;
        const ratio = stats.p50 ? lat / stats.p50 : 0;
        const tps = lat > 0 && N(r.completion_tokens)
          ? Math.round(N(r.completion_tokens) / (lat / 1000)) : 0;
        const pos = (v) => Math.max(0, Math.min(100, (N(v) / max) * 100)).toFixed(1) + '%';
        const req = { ts: stampOf(r.ts_ms), model: r.model };
        if (r.combo) req.combo = r.combo;
        if (r.endpoint) req.endpoint = r.endpoint;
        req.stream = !!r.stream;
        if (r.requester) req.requester = r.requester;
        if (r.client_ip) req.client_ip = maskIp(r.client_ip);
        if (r.reasoning_effort) req.reasoning_effort = r.reasoning_effort;
        const res = { status: st, latency_ms: lat };
        if (r.provider) res.provider = r.provider;
        if (r.routed_model) res.routed_model = r.routed_model;
        if (r.account) res.account = r.account;
        res.usage = {
          prompt_tokens: N(r.prompt_tokens), completion_tokens: N(r.completion_tokens),
          cache_read_tokens: N(r.cache_read_tokens), cache_write_tokens: N(r.cache_write_tokens),
          reasoning_tokens: N(r.reasoning_tokens),
        };
        if (N(r.tokens_saved)) res.tokens_saved = N(r.tokens_saved);
        if (r.compressed) res.compressed = true;
        const kv = (label, value) => html`<span>${label}</span><b>${value}</b>`;
        const related = rows.filter((x) => keyOf(x) !== keyOf(r) &&
          (modelOf(x) === modelOf(r) || providerOf(x) === providerOf(r) ||
           (r.requester && x.requester === r.requester))).slice(0, 12);
        const tabs = [['overview','Overview'],['conversation','Conversation'],
          ['payload','Payload'],['related','Related (' + related.length + ')']];
        const tabBar = html`<div class="lg-dtabs" role="tablist" aria-label="Request detail sections">
          ${tabs.map(([k,label]) => html`<button type="button" role="tab" key=${k}
            aria-selected=${String(detailTab === k)} onClick=${() => setDetailTab(k)}>${label}</button>`)}
        </div>`;
        if (detailTab === 'conversation') return html`${tabBar}
          <div class="obs-kv">
            ${kv('Asked for', r.model || '—')}
            ${kv('Served as', r.routed_model || r.model || '—')}
            ${kv('Via', providerOf(r) + (r.account ? ' · ' + r.account : ''))}
            ${kv('Endpoint', r.endpoint || '—')}
            ${kv('Stream', r.stream ? 'streamed reply' : 'single reply')}
            ${kv('Reasoning effort', r.reasoning_effort || '—')}
            ${kv('Tokens', fmtExact(r.prompt_tokens) + ' in → ' + fmtExact(r.completion_tokens) + ' out')}
            ${kv('Outcome', st + ' ' + (STATUS_TEXT[st] || '') + ' · ' + nMs(lat))}
          </div>
          <div class="obs-note" style="margin-top:var(--sp-3)">The log keeps no message bodies, so the conversation itself is not stored — this is everything recorded about the exchange, nothing inferred.</div>`;
        if (detailTab === 'payload') return html`${tabBar}
          <div class="obs-json">
            <div class="obs-sec-h">Request JSON
              <${IconButton} icon="content_copy" title="Copy request"
                onClick=${() => copyText(JSON.stringify(req, null, 2))} /></div>
            <pre tabindex="0" aria-label="Request JSON">${JSON.stringify(req, null, 2)}</pre>
          </div>
          <div class="obs-json">
            <div class="obs-sec-h">Response JSON
              <${IconButton} icon="content_copy" title="Copy response"
                onClick=${() => copyText(JSON.stringify(res, null, 2))} /></div>
            <pre tabindex="0" aria-label="Response JSON">${JSON.stringify(res, null, 2)}</pre>
          </div>
          <div class="obs-note">Record halves only — bodies are never stored.</div>
          <div class="lg-drawer-actions">
            <${Button} icon="content_copy"
              onClick=${() => copyText(JSON.stringify({ request: req, response: res }, null, 2))}>
              Copy as JSON</${Button}>
          </div>`;
        if (detailTab === 'related') return html`${tabBar}
          ${related.length ? html`<div class="lg-related">${related.map((x) => html`
            <button type="button" key=${keyOf(x)} onClick=${() => { setSel(keyOf(x)); setDetailTab('overview'); }}>
              <span class=${'lg-pill ' + chipCls(N(x.status))}>${N(x.status)}</span>
              <span class="ui-mono">${clockOf(x.ts_ms)}</span>
              <span class="lg-pill"><span class="lg-prov-dot" style=${'background:hsl(' + provHue(providerOf(x)) + ' 55% 62%)'}></span>${providerOf(x)}</span>
              <span style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap">${modelOf(x)}</span>
              <span class="ui-spacer"></span><span>${nMs(x.latency_ms)}</span>
            </button>`)}</div>`
          : html`<div class="obs-note">No related requests in the loaded sample — same model, provider or API key.</div>`}`;
        return html`${tabBar}
          <div class="obs-kv">
            ${kv('Status', html`<span class=${'lg-pill ' + chipCls(st)}>${st} ${STATUS_TEXT[st] || ''}</span>`)}
            ${kv('When', clockOf(r.ts_ms) + ' · ' + agoOf(r.ts_ms))}
            ${kv('Endpoint', r.endpoint || '—')}
            ${kv('Model asked', r.model || '—')}
            ${r.routed_model && r.routed_model !== r.model ? kv('Served as', r.routed_model) : null}
            ${kv('Provider', providerOf(r))}
            ${kv('Account', r.account || '—')}
            ${kv('Combo', r.combo || '—')}
            ${kv('API key', r.requester || '—')}
            ${kv('Client IP', maskIp(r.client_ip))}
            ${kv('Reasoning effort', r.reasoning_effort || '—')}
            ${kv('Stream', r.stream ? 'yes' : 'no')}
            ${kv('Tokens in', fmtExact(r.prompt_tokens))}
            ${kv('Tokens out', fmtExact(r.completion_tokens) +
              (N(r.reasoning_tokens) ? ` · ${fmtExact(r.reasoning_tokens)} reasoning` : ''))}
            ${kv('Cache read', N(r.cache_read_tokens) ? fmtExact(r.cache_read_tokens) : 'not reported')}
            ${kv('Cache write', N(r.cache_write_tokens) ? fmtExact(r.cache_write_tokens) : 'not reported')}
            ${kv('Reasoning tokens', N(r.reasoning_tokens) ? fmtExact(r.reasoning_tokens) : 'not reported')}
            ${kv('Tokens saved', N(r.tokens_saved) ? fmtExact(r.tokens_saved) : '—')}
            ${kv('Compressed', r.compressed ? `yes · ${fmtExact(r.tokens_saved)} tokens saved` : 'no')}
          </div>
          <div class="obs-sec-h">Timing <span class="obs-note">across ${fmtExact(stats.n)} filtered requests</span></div>
          <div class="obs-kv">
            ${kv('Total latency', nMs(lat))}
            ${kv('Against p50', ratio ? `${ratio.toFixed(1)}× (${nMs(stats.p50)})` : '—')}
            ${kv('Completion rate', tps ? fmtExact(tps) + ' tok/s' : '—')}
            ${kv('Rank', `${rank}th percentile of ${fmtExact(stats.n)}`)}
          </div>
          <div class="obs-rank" title=${`p50 ${nMs(stats.p50)} · p95 ${nMs(stats.p95)}`}>
            <i style=${`left:${pos(stats.p50)}`}></i><i style=${`left:${pos(stats.p95)}`}></i>
            <u style=${`left:${pos(lat)}`}></u>
          </div>
          <div class="obs-tick"><span>0</span><span>p50 ${Math.round(stats.p50)} ms</span>
            <span>p95 ${Math.round(stats.p95)} ms</span><span>${Math.round(max)} ms</span></div>
          <div class="lg-drawer-actions">
            <${Button} variant="ghost" icon="filter_alt"
              onClick=${() => { setFilters((f) => ({ ...f, provider: [providerOf(r)] })); setSel(null); }}>
              Filter to provider</${Button}>
            <${Button} variant="ghost" icon="filter_alt"
              onClick=${() => { setFilters((f) => ({ ...f, model: [modelOf(r)] })); setSel(null); }}>
              Filter to model</${Button}>
            ${r.requester ? html`<${Button} variant="ghost" icon="key"
              onClick=${() => { setFilters((f) => ({ ...f, requester: [requesterOf(r)] })); setSel(null); }}>
              Filter to API key</${Button}>` : null}
            ${r.account ? html`<${Button} variant="ghost" icon="account_circle"
              onClick=${() => { setFilters((f) => ({ ...f, account: [accountOf(r)] })); setSel(null); }}>
              Filter to account</${Button}>` : null}
          </div>`;
      })() : null;

      return html`
        <div class="ui-page lg" id="lg-page">
          <${PageHeader} title="Logs"
            sub="Every request the gateway recorded, newest first. Filters and facets run over the loaded sample."
            actions=${html`
              <button type="button" class=${'ui-btn lg-live'} aria-pressed=${String(live)}
                onClick=${() => setLive((v) => !v)}>
                <span class="lg-live-dot"></span>Live
              </button>
              <${Button} icon="refresh" onClick=${() => load(false)}>Refresh</${Button}>`} />
          <div class="ui-card lg-card">
            <${Toolbar} label="Log filters" wrap>
              <${Search} id="lg-q" label="Search requests" value=${q} onInput=${setQ}
                placeholder="Model, provider, API key, account, endpoint…  ( / )" />
              <${Segmented} label="Status" value=${seg} onChange=${setSeg} options=${[
                { value: 'all', label: 'All' },
                { value: 'errors', label: 'Errors' },
                { value: 'success', label: 'Success' },
              ]} />
              <${Segmented} label="Time window" value=${win} onChange=${setWin} options=${[
                { value: '15m', label: '15m' }, { value: '1h', label: '1h' },
                { value: '24h', label: '24h' }, { value: 'all', label: 'All' },
              ]} />
              <span class="lg-filter-wrap">
                <button type="button" class="ui-btn ghost" aria-haspopup="dialog"
                  aria-expanded=${String(filtersOpen)}
                  onClick=${() => setFiltersOpen((v) => !v)}>
                  <${Icon} name="filter_alt" />Filters${facetCount ? ` (${facetCount})` : ''}
                </button>
                <${Popover} open=${filtersOpen} onClose=${() => setFiltersOpen(false)}
                  label="Log filters">
                  <div class="lg-filters">
                    <${Search} label="Search filter values" value=${facetQ}
                      onInput=${setFacetQ} placeholder="Search filter values…" />
                    <div class="lg-facet-grid">
                      ${facetGroup('status', 'Status')}
                      ${facetGroup('provider', 'Provider')}
                      ${facetGroup('combo', 'Combo')}
                      ${facetGroup('model', 'Model')}
                      ${facetGroup('requester', 'API key')}
                      ${facetGroup('account', 'Account')}
                      ${facetGroup('endpoint', 'Endpoint')}
                    </div>
                    <label class="lg-check">
                      <input type="checkbox" checked=${filters.streamOnly}
                        onChange=${(e) => setFilters((f) => ({ ...f, streamOnly: e.currentTarget.checked }))} />
                      <span class="lbl">Stream only</span>
                    </label>
                    <div class="lg-filters-foot">
                      <span class="obs-note">Counts are over the loaded sample.</span>
                      <span class="ui-spacer"></span>
                      <${Button} variant="ghost" sm onClick=${clearAll}>Clear all</${Button}>
                      <${Button} variant="primary" sm onClick=${() => setFiltersOpen(false)}>Done</${Button}>
                    </div>
                  </div>
                </${Popover}>
              </span>
              <span class="ui-spacer"></span>
              <span class="lg-counters ui-small ui-muted" aria-live="polite">
                ${loading && !rows.length ? 'loading…'
                  : html`${fmtExact(view.length)} total · <span class="ok">${fmtExact(okN)} OK</span> · <span class="err">${fmtExact(errN)} ERR</span>`}
              </span>
              <${Button} variant="primary" icon="download" onClick=${openExport}>Export</${Button}>
            </${Toolbar}>
            ${chips.length ? html`
              <div class="lg-chips" aria-label="Active filters">
                ${chips.map(([group, value]) => html`
                  <span class="lg-chip" key=${group + ':' + value}>
                    ${group}: ${value}
                    <button type="button" aria-label=${`Remove ${group} filter ${value}`}
                      onClick=${() => group === 'streamOnly'
                        ? setFilters((f) => ({ ...f, streamOnly: false }))
                        : toggleFacet(group, value, false)}>
                      <${Icon} name="close" />
                    </button>
                  </span>`)}
                <${Button} variant="ghost" sm onClick=${clearAll}>Clear all</${Button}>
              </div>` : null}
            ${pending ? html`
              <button type="button" class="ui-btn lg-new"
                onClick=${() => applyResult(pending.res)}>
                ${fmtExact(pending.fresh)} new — resume live tail
              </button>` : null}
            ${error && !rows.length
              ? html`<div class="lg-state"><${ErrorBox}
                  message=${'Could not load requests from /v1/history or /v1/logs — ' + error}
                  onRetry=${() => load(false)} /></div>`
              : loading && !rows.length
                ? html`<div class="lg-state"><${Skeleton} rows=${8} label="Loading requests" /></div>`
                : !rows.length
                  ? html`<div class="lg-state"><${Empty} icon="inbox"
                      text="No traffic recorded yet — send a request through the gateway."
                      action=${html`<${Button} variant="ghost" icon="refresh"
                        onClick=${() => load(false)}>Refresh</${Button}>`} /></div>`
                  : !view.length
                    ? html`<div class="lg-state"><${Empty} icon="filter_alt_off"
                        text="No request matches these filters."
                        action=${html`<${Button} variant="ghost" onClick=${clearAll}>
                          Clear filters</${Button}>`} /></div>`
                    : html`
                      <div class="lg-table-wrap" ref=${wrapRef} tabindex="0" role="region"
                        aria-label="Request log, scrollable">
                        <table class="ui-tbl dense lg-tbl">
                          <caption class="sr-only">Request log</caption>
                          <thead><tr>
                            ${COLS.map((c) => html`
                              <th key=${c.key} scope="col" class=${[c.cls, c.align === 'right' ? 'num' : ''].join(' ')}
                                aria-sort=${sort.key === c.key
                                  ? (sort.dir === 'asc' ? 'ascending' : 'descending') : 'none'}>
                                <button type="button" class="ui-th-sort" onClick=${() => onSort(c.key)}>
                                  ${c.label}${sort.key === c.key ? (sort.dir === 'asc' ? ' ↑' : ' ↓') : ''}
                                </button>
                              </th>`)}
                          </tr></thead>
                          <tbody>
                            ${shown.map((r, i) => {
                              const st = N(r.status);
                              const tin = N(r.prompt_tokens), tout = N(r.completion_tokens);
                              const tcache = N(r.cache_read_tokens);
                              const isSel = keyOf(r) === sel;
                              return html`
                                <tr key=${keyOf(r) + ':' + i} data-i=${i}
                                  aria-current=${isSel ? 'true' : null}
                                  aria-label=${`${clockOf(r.ts_ms)} status ${st} ${providerOf(r)} ${modelOf(r)}`}
                                  tabindex=${isSel || (i === 0 && !sel) ? '0' : '-1'}
                                  onClick=${() => setSel(keyOf(r))}
                                  onKeyDown=${(e) => onRowKey(e, i)}>
                                  <td class="t">${clockOf(r.ts_ms)}</td>
                                  <td><span class=${'lg-pill ' + chipCls(st)} title=${STATUS_TEXT[st] || ''}>${st}${st >= 400 && STATUS_TEXT[st] ? ' ' + STATUS_TEXT[st] : ''}</span></td>
                                  <td class="model" title=${modelOf(r)}>
                                    ${modelOf(r).split('/').pop()}
                                    ${r.routed_model && r.model && r.routed_model.split('/').pop() !== r.model.split('/').pop()
                                      ? html`<small>asked ${r.model}</small>` : null}
                                  </td>
                                  <td class="prov" title=${providerOf(r)}><span class="lg-pill"><span class="lg-prov-dot" style=${'background:hsl(' + provHue(providerOf(r)) + ' 55% 62%)'}></span>${providerOf(r)}</span></td>
                                  <td class="lg-combo c-combo" title=${comboOf(r)}>${r.combo ? html`<span class="lg-pill saved">${r.combo}</span>` : '—'}</td>
                                  <td class="lg-key c-key" title=${requesterOf(r)}>${r.requester ? html`<span class="lg-pill">${r.requester}</span>` : '—'}</td>
                                  <td class="lg-acct c-acct" title=${accountOf(r)}>${r.account || '—'}</td>
                                  <td class="lg-endpoint c-endpoint" title=${endpointOf(r)}>${r.endpoint || '—'}</td>
                                  <td class="num c-in" title=${'input ' + fmtExact(tin)}>
                                    ${tin ? fmtCompact(tin) : '—'}</td>
                                  <td class="num c-out" title=${'output ' + fmtExact(tout) +
                                    (N(r.reasoning_tokens) ? ` · ${fmtExact(r.reasoning_tokens)} reasoning` : '')}>
                                    ${tout ? fmtCompact(tout) : '—'}</td>
                                  <td class=${'num c-cache' + (tcache ? ' cache-hit' : '')}
                                    title=${'cache read ' + (tcache ? fmtExact(tcache) : 'not reported') +
                                      ' · cache write ' + (N(r.cache_write_tokens) ? fmtExact(r.cache_write_tokens) : 'not reported')}>
                                    ${tcache ? html`<span class="lg-pill cache">${fmtCompact(tcache)}</span>` : '—'}</td>
                                  <td class="num c-saved"
                                    title=${'tokens saved by compression ' + (N(r.tokens_saved) ? fmtExact(r.tokens_saved) : '—')}>
                                    ${N(r.tokens_saved) ? html`<span class="lg-pill saved">${fmtCompact(r.tokens_saved)}</span>` : '—'}</td>
                                  <td class=${'num ' + (N(r.latency_ms) < 1000 ? 'lg-lat-fast' : N(r.latency_ms) < 5000 ? 'lg-lat-mid' : 'lg-lat-slow')}>${nMs(r.latency_ms)}</td>
                                </tr>`;
                            })}
                          </tbody>
                        </table>
                      </div>`}
            <div class="lg-foot">
              <span>${fmtExact(shown.length)} of ${fmtExact(view.length)} shown</span>
              <span>· ${fmtExact(rows.length)} loaded from the ${SRC_LABEL[source] || 'log'}${
                total != null && total > rows.length ? ` of ${fmtExact(total)} recorded` : ''}</span>
              <span>· 500-row sample, last 1 day; filters run client-side</span>
              <span class="sp">${loadedAt ? 'updated ' + clockOf(loadedAt) : ''}</span>
            </div>
            <${Pager} paged=${paged} label="Request log pages" />
          </div>
          <${Drawer} open=${exportOpen} title="Export logs" onClose=${() => setExportOpen(false)}
            footer=${html`<${Button} variant="ghost" onClick=${() => setExportOpen(false)}>Cancel</${Button}>
              <${Button} variant="primary" icon="download" onClick=${doExport}>Download</${Button}>`}>
            <div style="display:grid;gap:var(--sp-3)">
              <div class="lg-exp-grid">
                <label class="ui-small">Time range
                  <select class="ui-select" aria-label="Export time range" value=${exp.days}
                    onChange=${(e) => setExp((x) => ({ ...x, days:e.currentTarget.value }))}>
                    <option value="1">Last day</option><option value="7">Last 7 days</option>
                    <option value="30">Last 30 days</option>
                  </select></label>
                <label class="ui-small">Format
                  <select class="ui-select" aria-label="Export format" value=${exp.format}
                    onChange=${(e) => setExp((x) => ({ ...x, format:e.currentTarget.value }))}>
                    <option value="csv">CSV</option><option value="json">JSON</option>
                  </select></label>
                <label class="ui-small">Max rows
                  <select class="ui-select" aria-label="Export max rows" value=${exp.limit}
                    onChange=${(e) => setExp((x) => ({ ...x, limit:e.currentTarget.value }))}>
                    <option value="1000">1,000</option><option value="5000">5,000</option>
                    <option value="10000">10,000</option>
                  </select></label>
                <label class="ui-small">Status class
                  <select class="ui-select" aria-label="Export status class" value=${exp.cls}
                    onChange=${(e) => setExp((x) => ({ ...x, cls:e.currentTarget.value }))}>
                    <option value="">Any status</option><option value="2">2xx success</option>
                    <option value="4">4xx client errors</option><option value="5">5xx server errors</option>
                  </select></label>
                <label class="ui-small">Provider
                  <input class="ui-input" aria-label="Export provider filter" value=${exp.provider}
                    placeholder="any provider" spellcheck="false"
                    onInput=${(e) => setExp((x) => ({ ...x, provider:e.currentTarget.value }))} /></label>
                <label class="ui-small">Model contains
                  <input class="ui-input" aria-label="Export model filter" value=${exp.model}
                    placeholder="any model" spellcheck="false"
                    onInput=${(e) => setExp((x) => ({ ...x, model:e.currentTarget.value }))} /></label>
                <label class="ui-small">Combo
                  <input class="ui-input" aria-label="Export combo filter" value=${exp.combo}
                    placeholder="any combo" spellcheck="false"
                    onInput=${(e) => setExp((x) => ({ ...x, combo:e.currentTarget.value }))} /></label>
              </div>
              <div style="display:flex;gap:var(--sp-4);flex-wrap:wrap">
                <label class="lg-check"><input type="checkbox" checked=${exp.errors}
                  onChange=${(e) => setExp((x) => ({ ...x, errors:e.currentTarget.checked }))} />
                  <span class="lbl">Errors only</span></label>
                <label class="lg-check"><input type="checkbox" checked=${exp.stream}
                  onChange=${(e) => setExp((x) => ({ ...x, stream:e.currentTarget.checked }))} />
                  <span class="lbl">Streamed only</span></label>
              </div>
              <div>
                <div class="obs-sec-h" style="margin-top:0">Columns</div>
                <div class="lg-exp-cols">
                  ${['ts_ms','model','routed_model','provider','combo','account','requester','endpoint',
                     'status','latency_ms','prompt_tokens','completion_tokens','cache_read_tokens',
                     'cache_write_tokens','reasoning_tokens','tokens_saved','compressed','stream']
                    .map((c) => html`<label class="lg-check" key=${c}>
                      <input type="checkbox" checked=${exp.cols.includes(c)}
                        onChange=${(e) => setExp((x) => ({ ...x, cols: e.currentTarget.checked
                          ? [...x.cols, c] : x.cols.filter((v) => v !== c) }))} />
                      <span class="lbl ui-mono">${c}</span></label>`)}
                </div>
                <span class="obs-note">Filters run on the gateway over durable history; columns are applied to the download. Prefilled from your current log filters.</span>
              </div>
            </div>
          </${Drawer}>
          <${Drawer} open=${!!selected} title="Request detail" onClose=${() => setSel(null)}>
            ${detail}
          </${Drawer}>
        </div>`;
    }

    render(html`<${LogsApp} />`, host);
  }

  // One Logs page. Export is the toolbar button + modal on Requests;
  // the old duplicate Export tab is gone (logexport deep links land here).
  PAGES.logs = {
    title: 'Logs',
    body() {
      ensureStyle();
      return '<div id="ui-logs-root"></div>';
    },
    async after() {
      ensureStyle();
      const host = document.getElementById('ui-logs-root');
      if (!host) return;
      try {
        await mountLogs(host);
      } catch (e) {
        host.innerHTML = '<div class="ui-page lg"><div class="ui-error" role="alert">' +
          'Could not load the logs page — ' + esc((e && e.message) || e) + '</div></div>';
      }
    },
  };


  /* ══════════════════════════════ USAGE ═════════════════════════════════ */

  const SERIES = [
    { key: 'requests', label: 'Requests', cls: 's-req', sw: 'req', axis: 'l' },
    { key: 'totalTokens', label: 'Tokens', cls: 's-tok', sw: 'tok', axis: 'r' },
    { key: 'errs', label: 'Errors', cls: 's-err', sw: 'err', axis: 'l' },
  ];

  const U = {
    data: null, provs: null, stats: null, rows: [],
    days: [], loading: true, error: null, seq: 0,
    range: 'all', fmt: 'compact', on: { requests: true, totalTokens: true, errs: true },
    sort: { provider: ['requests', -1], model: ['requests', -1], key: ['requests', -1], error: ['count', -1], tier: ['requests', -1] },
    tab: 'overview',
    wired: false, resizeT: null,
  };

  const rangeCutoff = () => (U.range === 'all' ? 0 : Date.now() - N(U.range) * 864e5);

  function inRange(ms) { const c = rangeCutoff(); return !c || N(ms) >= c; }

  function rangeDays() {
    const all = (U.data && U.data.dailyTrend) || [];
    const cut = rangeCutoff();
    return all.filter((d) => {
      if (!cut) return true;
      const t = Date.parse(d.date + 'T23:59:59Z');
      return Number.isFinite(t) ? t >= cut : true;
    });
  }

  /* per-day error count and p50 from the request sample, keyed by day */
  function perDayFromSample(days) {
    const byDay = new Map();
    for (const r of U.rows) {
      if (!inRange(r.ts_ms)) continue;
      const k = dayOf(r.ts_ms);
      if (!byDay.has(k)) byDay.set(k, []);
      byDay.get(k).push(r);
    }
    return days.map((d) => {
      const list = byDay.get(d.date) || [];
      const lats = list.map((r) => N(r.latency_ms)).sort((a, b) => a - b);
      return {
        errs: list.filter((r) => N(r.status) >= 400).length,
        p50: pctl(lats, 50),
        p95: pctl(lats, 95),
        n: list.length,
      };
    });
  }

  function sparkSvg(values, opts) {
    const o = opts || {};
    const w = 100, h = 26, pad = 2;
    const vals = (values || []).map(N);
    const max = Math.max.apply(null, vals.concat([0]));
    const min = Math.min.apply(null, vals.concat([0]));
    const flat = vals.length < 2 || max === min;
    if (flat) {
      return `<svg class="ua-spark" viewBox="0 0 ${w} ${h}" preserveAspectRatio="none" aria-hidden="true" focusable="false">
        <line class="sp-flat" x1="0" y1="${(h / 2).toFixed(1)}" x2="${w}" y2="${(h / 2).toFixed(1)}"></line></svg>`;
    }
    const x = (i) => (i / (vals.length - 1)) * w;
    const y = (v) => h - pad - ((v - min) / (max - min)) * (h - pad * 2);
    const pts = vals.map((v, i) => `${x(i).toFixed(1)},${y(v).toFixed(1)}`);
    const area = `M0,${h} L${pts.join(' L')} L${w},${h} Z`;
    return `<svg class="ua-spark" viewBox="0 0 ${w} ${h}" preserveAspectRatio="none" aria-hidden="true" focusable="false">
      <path class="sp-area" d="${area}"></path>
      <polyline class="sp-line" points="${pts.join(' ')}"></polyline></svg>`;
  }

  const uiH = () => window.ui || null;
  const fmtN = (v) => (U.fmt === 'exact'
    ? (uiH() ? uiH().fmtExact(v) : nInt(v))
    : (uiH() ? uiH().fmtCompact(v) : nCompact(v)));
  const fmtTitle = (v) => nInt(v);

  function kpiCard(label, value, sub, values, opts) {
    const o = opts || {};
    if (uiH()) {
      return uiH().kpi({
        label, value, sub, icon: o.icon, tone: o.err ? 'err' : '',
        title: o.title || sub, spark: values ? sparkSvg(values) : '',
      });
    }
    return `<div class="ui-card ua-kpi${o.err ? ' is-err' : ''}">
      <div class="ua-kpi-lbl">${esc(label)}</div>
      <div class="ua-kpi-val">${esc(value)}</div>
      <div class="ua-kpi-sub" title="${esc(sub)}">${esc(sub)}</div>
      ${values ? sparkSvg(values) : ''}
    </div>`;
  }

  function sortRows(rows, table) {
    const [key, dir] = U.sort[table] || ['requests', -1];
    return rows.slice().sort((a, b) => {
      const av = a[key], bv = b[key];
      const c = typeof av === 'string' || typeof bv === 'string'
        ? String(av == null ? '' : av).localeCompare(String(bv == null ? '' : bv))
        : N(av) - N(bv);
      return c * dir;
    });
  }
  function sortTh(table, key, label, num) {
    const [cur, dir] = U.sort[table] || [];
    const aria = cur === key ? ` aria-sort="${dir < 0 ? 'descending' : 'ascending'}"` : '';
    return `<th${num ? ' class="num"' : ''}${aria}><button type="button" class="ui-sort" data-sort="${table}:${key}">${esc(label)}</button></th>`;
  }
  /* Analytics timestamps are ISO strings (iso_from_ms); sample rows carry
     ts_ms. Normalise both to ms so last-used sorts and ages the same way. */
  const msOf = (v) => {
    if (v == null || v === '') return 0;
    const n = typeof v === 'number' ? v : Date.parse(String(v));
    return Number.isFinite(n) && n > 0 ? n : 0;
  };
  const stampLabel = (v) => {
    const ms = msOf(v);
    return ms ? stampOf(ms).slice(0, 16) + ' UTC' : '—';
  };
  function lastUsedCell(v) {
    const ms = msOf(v);
    if (!ms) return '<span class="ui-muted">never</span>';
    return `<span class="ua-last" title="${esc(stampOf(ms))} UTC">${esc(agoOf(ms))}<small>${esc(dayOf(ms))}</small></span>`;
  }

  function tblWrap(html, label) {
    return uiH() ? uiH().tableWrap(html, { label }) : `<div class="ua-tbl-wrap">${html}</div>`;
  }
  function cardHtml(title, sub, body, foot, actions) {
    if (uiH()) return uiH().card({ title, sub, body, foot, actions, flush: true });
    return `<div class="ui-card"><div class="ui-card-head"><h2>${esc(title)}</h2></div>${body}${foot ? `<div class="ui-card-foot">${foot}</div>` : ''}</div>`;
  }

  function chartGeom() {
    const wrap = document.querySelector('#ua-page .ua-chart-wrap');
    const W = Math.max(320, Math.round((wrap && wrap.clientWidth) || 720) - 8);
    return { W, H: 232, padL: 46, padR: 54, padT: 14, padB: 30 };
  }

  function chartSvg(days, perDay) {
    const g = chartGeom();
    const { W, H, padL, padR, padT, padB } = g;
    const iw = W - padL - padR, ih = H - padT - padB;
    const pts = days.map((d, i) => ({
      date: d.date,
      requests: N(d.requests),
      totalTokens: N(d.totalTokens),
      errs: perDay[i] ? perDay[i].errs : 0,
      p50: perDay[i] ? perDay[i].p50 : 0,
    }));
    const on = SERIES.filter((s) => U.on[s.key]);
    const leftMax = niceMax(Math.max(1, ...pts.map((p) => Math.max(
      U.on.requests ? p.requests : 0, U.on.errs ? p.errs : 0))));
    const rightMax = niceMax(Math.max(1, ...pts.map((p) => (U.on.totalTokens ? p.totalTokens : 0))));
    const x = (i) => padL + (pts.length <= 1 ? iw / 2 : (i * iw) / (pts.length - 1));
    const yl = (v) => padT + ih - (N(v) / leftMax) * ih;
    const yr = (v) => padT + ih - (N(v) / rightMax) * ih;
    const yOf = (s, v) => (s.axis === 'r' ? yr(v) : yl(v));

    const ticks = [0, 0.25, 0.5, 0.75, 1];
    const grid = ticks.map((f) => {
      const y = padT + ih - f * ih;
      return `<line class="gl" x1="${padL}" y1="${y.toFixed(1)}" x2="${W - padR}" y2="${y.toFixed(1)}"></line>
        <text x="${padL - 6}" y="${(y + 3).toFixed(1)}" text-anchor="end">${nCompact(leftMax * f)}</text>
        <text x="${W - padR + 6}" y="${(y + 3).toFixed(1)}">${nCompact(rightMax * f)}</text>`;
    }).join('');

    const pathFor = (s) => pts.map((p, i) => `${i ? 'L' : 'M'}${x(i).toFixed(1)},${yOf(s, p[s.key]).toFixed(1)}`).join(' ');
    const areas = on.filter((s) => s.key === 'requests').map((s) => {
      if (!pts.length) return '';
      const base = padT + ih;
      return `<path class="area" d="M${x(0).toFixed(1)},${base} ${pathFor(s).replace(/^M/, 'L')} L${x(pts.length - 1).toFixed(1)},${base} Z"></path>`;
    }).join('');

    const lines = on.map((s) => `<path class="${s.cls}" d="${pathFor(s)}"></path>`).join('');
    const dots = on.map((s) => pts.map((p, i) =>
      `<circle class="dot" data-s="${s.key}" data-i="${i}" cx="${x(i).toFixed(1)}" cy="${yOf(s, p[s.key]).toFixed(1)}" r="3" fill="${s.sw === 'req' ? 'var(--color-primary)' : s.sw === 'tok' ? 'var(--color-text-muted)' : 'var(--ui-err)'}" visibility="hidden"></circle>`).join('')).join('');

    const xLabs = (() => {
      if (!pts.length) return '';
      const idx = pts.length <= 2 ? pts.map((_, i) => i) : [0, Math.floor((pts.length - 1) / 2), pts.length - 1];
      return idx.map((i) => `<text x="${x(i).toFixed(1)}" y="${H - 10}" text-anchor="${i === 0 ? 'start' : i === pts.length - 1 ? 'end' : 'middle'}">${esc(pts[i].date.slice(5))}</text>`).join('');
    })();

    const label = pts.length
      ? `Line chart, ${pts[0].date} to ${pts[pts.length - 1].date}: ${on.map((s) => s.label.toLowerCase()).join(', ')}`
      : 'Line chart, no data';

    return `<svg class="ua-chart" viewBox="0 0 ${W} ${H}" width="${W}" height="${H}" role="img" aria-label="${esc(label)}">
      <text x="${padL}" y="${padT - 3}" text-anchor="start">requests</text>
      <text x="${W - padR}" y="${padT - 3}" text-anchor="end">tokens</text>
      ${grid}${areas}${lines}${dots}
      <line class="cross" x1="0" y1="${padT}" x2="0" y2="${padT + ih}" visibility="hidden"></line>
      ${xLabs}
      <rect class="hit" x="${padL}" y="${padT}" width="${iw}" height="${ih}"></rect>
    </svg>`;
  }

  function chartCard() {
    return `<div class="ui-card">
      <div class="ui-card-head ua-card-head">
        <h2>Throughput</h2>
        <span class="ui-chip" id="ua-range-chip">${U.range === 'all' ? 'analytics window' : U.range === 1 ? 'last 24 hours · sample' : 'last ' + U.range + ' days · sample'}</span>
        <div class="ua-legend" role="group" aria-label="Series">
          ${SERIES.map((s) => `<button type="button" data-act="series" data-k="${s.key}" aria-pressed="${!!U.on[s.key]}">
            <i class="${s.sw}"></i>${esc(s.label)}${s.axis === 'r' ? ' (right)' : ''}
          </button>`).join('')}
        </div>
      </div>
      <div class="ua-chart-wrap" id="ua-chart-wrap">
        ${chartSvg(U.days, U.perDay)}
        <div class="ua-readout" id="ua-readout"></div>
      </div>
      <div class="ui-card-foot ua-foot">
        <span id="ua-chart-note">${U.days.length} day${U.days.length === 1 ? '' : 's'} with traffic · daily buckets from <span class="ui-mono">/v1/usage/analytics</span></span>
      </div>
    </div>`;
  }

  function wireChart() {
    const wrap = document.getElementById('ua-chart-wrap');
    if (!wrap) return;
    const svg = wrap.querySelector('svg.ua-chart');
    const readout = document.getElementById('ua-readout');
    if (!svg || !readout) return;
    const g = chartGeom();
    const iw = g.W - g.padL - g.padR;
    const n = U.days.length;
    const cross = svg.querySelector('.cross');
    const dots = [...svg.querySelectorAll('.dot')];

    function place(i) {
      if (!n) return;
      const px = g.padL + (n <= 1 ? iw / 2 : (i * iw) / (n - 1));
      cross.setAttribute('x1', px.toFixed(1));
      cross.setAttribute('x2', px.toFixed(1));
      cross.setAttribute('visibility', 'visible');
      dots.forEach((d) => d.setAttribute('visibility', Number(d.dataset.i) === i ? 'visible' : 'hidden'));
      const day = U.days[i];
      const pd = U.perDay[i] || { errs: 0, p50: 0 };
      const rows = SERIES.filter((s) => U.on[s.key]).map((s) => {
        const v = s.key === 'errs' ? pd.errs : N(day[s.key]);
        return `<div class="row"><i class="${s.sw}"></i><span>${esc(s.label)}</span><span class="v">${nCompact(v)}</span></div>`;
      }).join('');
      readout.innerHTML = `<b>${esc(day.date)}</b>${rows}<div class="row" style="margin-top:2px"><span class="ui-muted">p50</span><span class="v">${pd.p50 ? pd.p50 + ' ms' : '—'}</span></div>`;
      readout.classList.add('on');
      const left = px > g.W * 0.55;
      readout.style.left = left ? '8px' : 'auto';
      readout.style.right = left ? 'auto' : '8px';
    }
    function hide() {
      readout.classList.remove('on');
      cross.setAttribute('visibility', 'hidden');
      dots.forEach((d) => d.setAttribute('visibility', 'hidden'));
    }
    svg.addEventListener('pointermove', (ev) => {
      const pt = svg.createSVGPoint();
      pt.x = ev.clientX; pt.y = ev.clientY;
      const ctm = svg.getScreenCTM();
      if (!ctm) return;
      const loc = pt.matrixTransform(ctm.inverse());
      const raw = n <= 1 ? 0 : ((loc.x - g.padL) / iw) * (n - 1);
      place(Math.max(0, Math.min(n - 1, Math.round(raw))));
    });
    svg.addEventListener('pointerleave', hide);
  }

  function paintChart() {
    const wrap = document.getElementById('ua-chart-wrap');
    if (!wrap || !U.data) return;
    wrap.innerHTML = chartSvg(U.days, U.perDay) + '<div class="ua-readout" id="ua-readout"></div>';
    const chip = document.getElementById('ua-range-chip');
    if (chip) chip.textContent = U.range === 'all' ? 'analytics window' : U.range === 1 ? 'last 24 hours · sample' : 'last ' + U.range + ' days · sample';
    const note = document.getElementById('ua-chart-note');
    if (note) note.innerHTML = `${U.days.length} day${U.days.length === 1 ? '' : 's'} with traffic · daily buckets from <span class="ui-mono">/v1/usage/analytics</span> · errors and p50 from the ${U.rows.length ? nInt(U.rows.length) + '-row' : 'empty'} request sample`;
    wireChart();
  }

  function sampleAgg(sample) {
    const prov = new Map(), model = new Map();
    for (const r of sample) {
      const p = providerOf(r), m = modelOf(r);
      if (!prov.has(p)) prov.set(p, { provider: p, requests: 0, errors: 0, promptTokens: 0, completionTokens: 0, totalTokens: 0, lat: 0, lastUsedMs: 0 });
      const a = prov.get(p);
      a.requests++; if (N(r.status) >= 400) a.errors++;
      a.promptTokens += N(r.prompt_tokens); a.completionTokens += N(r.completion_tokens);
      a.totalTokens += N(r.prompt_tokens) + N(r.completion_tokens); a.lat += N(r.latency_ms);
      a.lastUsedMs = Math.max(a.lastUsedMs, N(r.ts_ms));
      if (!model.has(m)) model.set(m, { model: m, provider: p, requests: 0, promptTokens: 0, completionTokens: 0, totalTokens: 0, lat: 0, lastUsedMs: 0 });
      const b = model.get(m);
      b.requests++; b.promptTokens += N(r.prompt_tokens); b.completionTokens += N(r.completion_tokens);
      b.totalTokens += N(r.prompt_tokens) + N(r.completion_tokens); b.lat += N(r.latency_ms);
      b.lastUsedMs = Math.max(b.lastUsedMs, N(r.ts_ms));
    }
    const fin = (rows) => rows.map((r) => ({ ...r, avgLatencyMs: r.requests ? r.lat / r.requests : 0 }));
    return { providers: fin([...prov.values()]), models: fin([...model.values()]) };
  }

  function providerRows(agg) {
    const circuit = new Map(((U.provs && U.provs.providers) || []).map((p) => [p.provider, p]));
    /* /v1/stats/providers shadows byProvider for the All window but carries
       no lastUsed — merge it back from the analytics rows (sample as fallback). */
    const analyticsLast = new Map(((U.data && U.data.byProvider) || [])
      .map((p) => [p.provider, msOf(p.lastUsed)]));
    const sampleLast = new Map((agg.providers || []).map((p) => [p.provider, N(p.lastUsedMs)]));
    let rows;
    if (U.range === 'all' && U.provs && (U.provs.providers || []).length) {
      rows = U.provs.providers.map((r) => ({
        provider: r.provider, format: r.format, requests: N(r.requests),
        errors: r.errors == null ? null : N(r.errors), avgLatencyMs: N(r.avg_latency_ms),
        promptTokens: N(r.prompt_tokens), completionTokens: N(r.completion_tokens),
        totalTokens: N(r.prompt_tokens) + N(r.completion_tokens),
      }));
    } else if (U.range === 'all') {
      rows = ((U.data && U.data.byProvider) || []).map((p) => ({
        provider: p.provider, requests: N(p.requests), errors: null,
        avgLatencyMs: N(p.avgLatencyMs), promptTokens: N(p.promptTokens),
        completionTokens: N(p.completionTokens), totalTokens: N(p.totalTokens),
        lastUsedMs: msOf(p.lastUsed),
      }));
    } else {
      rows = agg.providers;
    }
    return rows.map((r) => ({
      ...r,
      lastUsedMs: N(r.lastUsedMs) || (U.range === 'all' ? analyticsLast.get(r.provider) : 0) || sampleLast.get(r.provider) || 0,
      circuit: circuit.get(r.provider) || null,
    }));
  }

  function providerTable(agg) {
    const rows = sortRows(providerRows(agg), 'provider');
    if (!rows.length) return `<div class="ui-empty"><span class="material-symbols-outlined">dns</span><div>No provider has served a request in this window.</div></div>`;
    const total = Math.max(1, rows.reduce((s, r) => s + N(r.requests), 0));
    const html = `<table class="ui-tbl"><caption class="ua-sr">Usage by provider</caption>
      <thead><tr>${sortTh('provider', 'provider', 'Provider')}${sortTh('provider', 'requests', 'Requests', 1)}<th class="num">Share</th>${sortTh('provider', 'errors', 'Errors', 1)}${sortTh('provider', 'avgLatencyMs', 'Avg latency', 1)}${sortTh('provider', 'totalTokens', 'Tokens in / out', 1)}${sortTh('provider', 'lastUsedMs', 'Last used', 1)}<th>Circuit</th></tr></thead>
      <tbody>${rows.map((r) => {
        const c = r.circuit, cool = c ? N(c.cooldown_ms) : 0;
        const chip = !c ? '<span class="ui-muted">—</span>'
          : cool > 0 ? (uiH() ? uiH().badge('cooling ' + Math.round(cool / 1000) + 's', 'warn', { dot: true }) : 'cooling')
          : c.has_key === false ? (uiH() ? uiH().badge('no key') : 'no key')
          : (uiH() ? uiH().badge('ready', 'ok', { dot: true }) : 'ready');
        const share = (N(r.requests) / total) * 100;
        return `<tr><td><b>${esc(r.provider)}</b>${r.format && r.format !== 'unknown' ? ` <span class="ui-muted ui-small">${esc(r.format)}</span>` : ''}</td>
          <td class="num" title="${fmtTitle(r.requests)}">${fmtN(r.requests)}</td>
          <td class="num">${uiH() ? uiH().shareBar({ label: r.provider + ' share', pct: share, inline: true }) : ''}<span class="ui-small ui-muted">${share.toFixed(1)}%</span></td>
          <td class="num">${r.errors == null ? '—' : r.errors ? `<span class="ua-err-num">${fmtN(r.errors)}</span>` : '<span class="ui-muted">0</span>'}</td>
          <td class="num">${nMs(r.avgLatencyMs)}</td>
          <td class="num" title="${fmtTitle(r.promptTokens)} in · ${fmtTitle(r.completionTokens)} out">${fmtN(r.promptTokens)} <span class="ui-muted">/</span> ${fmtN(r.completionTokens)}</td>
          <td class="num">${lastUsedCell(r.lastUsedMs)}</td>
          <td>${chip}${c && N(c.in_flight) ? ` <span class="ui-muted ui-small">${N(c.in_flight)} in flight</span>` : ''}</td></tr>`;
      }).join('')}</tbody></table>`;
    return tblWrap(html, 'Usage by provider, scrollable');
  }

  function modelTable(agg) {
    const src = U.range === 'all' ? ((U.data && U.data.byModel) || []) : agg.models;
    const rows = sortRows(src.map((m) => ({
      model: m.model, provider: m.provider, requests: N(m.requests),
      promptTokens: N(m.promptTokens), completionTokens: N(m.completionTokens),
      totalTokens: N(m.totalTokens) || N(m.promptTokens) + N(m.completionTokens),
      avgLatencyMs: N(m.avgLatencyMs),
      lastUsedMs: N(m.lastUsedMs) || msOf(m.lastUsed),
    })), 'model');
    if (!rows.length) return `<div class="ui-empty"><span class="material-symbols-outlined">model_training</span><div>No model usage in this window.</div></div>`;
    const total = Math.max(1, rows.reduce((s, r) => s + N(r.totalTokens), 0));
    const html = `<table class="ui-tbl"><caption class="ua-sr">Usage by model</caption>
      <thead><tr>${sortTh('model', 'model', 'Model')}${sortTh('model', 'provider', 'Provider')}${sortTh('model', 'requests', 'Requests', 1)}${sortTh('model', 'promptTokens', 'Input', 1)}${sortTh('model', 'completionTokens', 'Output', 1)}${sortTh('model', 'totalTokens', 'Total', 1)}<th class="num">Share</th>${sortTh('model', 'avgLatencyMs', 'Avg latency', 1)}${sortTh('model', 'lastUsedMs', 'Last used', 1)}</tr></thead>
      <tbody>${rows.map((r) => {
        const share = (N(r.totalTokens) / total) * 100;
        return `<tr><td><b>${esc(r.model)}</b></td><td>${esc(r.provider || '—')}</td>
          <td class="num" title="${fmtTitle(r.requests)}">${fmtN(r.requests)}</td>
          <td class="num" title="${fmtTitle(r.promptTokens)}">${fmtN(r.promptTokens)}</td>
          <td class="num" title="${fmtTitle(r.completionTokens)}">${fmtN(r.completionTokens)}</td>
          <td class="num" title="${fmtTitle(r.totalTokens)}">${fmtN(r.totalTokens)}</td>
          <td class="num">${uiH() ? uiH().shareBar({ label: r.model + ' token share', pct: share, inline: true }) : ''}<span class="ui-small ui-muted">${share.toFixed(1)}%</span></td>
          <td class="num">${r.avgLatencyMs ? nMs(r.avgLatencyMs) : '—'}</td>
          <td class="num">${lastUsedCell(r.lastUsedMs)}</td></tr>`;
      }).join('')}</tbody></table>`;
    return tblWrap(html, 'Usage by model, scrollable');
  }

  function keyTable() {
    const rows = sortRows(((U.data && U.data.byApiKey) || []).map((k) => ({
      name: k.name || k.apiKeyId || '(unnamed)', requests: N(k.requests),
      cost: k.cost == null ? null : N(k.cost), lastUsed: k.lastUsed || '',
    })), 'key');
    if (!rows.length) return `<div class="ui-empty"><span class="material-symbols-outlined">key</span><div>No API keys reported by the gateway.</div></div>`;
    const html = `<table class="ui-tbl"><caption class="ua-sr">Usage by API key, lifetime totals</caption>
      <thead><tr>${sortTh('key', 'name', 'API key')}${sortTh('key', 'requests', 'Requests (lifetime)', 1)}${sortTh('key', 'cost', 'Cost', 1)}${sortTh('key', 'lastUsed', 'Last used')}</tr></thead>
      <tbody>${rows.map((r) => `<tr><td><b>${esc(r.name)}</b></td>
        <td class="num" title="${fmtTitle(r.requests)}">${fmtN(r.requests)}</td>
        <td class="num">${r.cost > 0 ? '$' + r.cost.toFixed(2) : '<span class="ui-muted">not tracked</span>'}</td>
        <td>${r.lastUsed ? esc(String(r.lastUsed).slice(0, 10)) : '<span class="ui-muted">never</span>'}</td></tr>`).join('')}</tbody></table>`;
    return tblWrap(html, 'Usage by API key, scrollable');
  }

  /* errorBreakdown: [{ errorType: 'http_429' | 'unclassified', count }] over
     the analytics window (not the 1D/7D sample), so label it as such. */
  function errorCard() {
    const raw = ((U.data && U.data.errorBreakdown) || []).filter((e) => e && N(e.count) > 0);
    const totalErrs = raw.reduce((a, e) => a + N(e.count), 0);
    const totalReqs = N(U.data && U.data.summary && U.data.summary.totalRequests);
    const labelOf = (t) => {
      const m = /^http_(\d{3})$/.exec(String(t || ''));
      if (m) return 'HTTP ' + m[1] + (STATUS_TEXT[N(m[1])] ? ' · ' + STATUS_TEXT[N(m[1])] : '');
      return t === 'unclassified' ? 'Unclassified (non-4xx)' : String(t || 'unknown');
    };
    if (!raw.length) {
      return cardHtml('Errors by type', 'Analytics window · not range-scoped',
        `<div class="ua-pad"><div class="ui-empty"><span class="material-symbols-outlined">check_circle</span><div>No errors in the analytics window.</div></div></div>`);
    }
    const rows = sortRows(raw.map((e) => ({
      errorType: String(e.errorType || 'unknown'), count: N(e.count),
      share: totalErrs ? (N(e.count) / totalErrs) * 100 : 0,
      ofReqs: totalReqs ? (N(e.count) / totalReqs) * 100 : null,
    })), 'error');
    const html = `<table class="ui-tbl"><caption class="ua-sr">Errors by type, analytics window</caption>
      <thead><tr>${sortTh('error', 'errorType', 'Error type')}${sortTh('error', 'count', 'Count', 1)}${sortTh('error', 'share', 'Share of errors', 1)}<th class="num">Of requests</th></tr></thead>
      <tbody>${rows.map((r) => `<tr>
        <td><b>${esc(labelOf(r.errorType))}</b> <span class="ui-muted ui-small ui-mono">${esc(r.errorType)}</span></td>
        <td class="num" title="${fmtTitle(r.count)}"><span class="ua-err-num">${fmtN(r.count)}</span></td>
        <td class="num">${uiH() ? uiH().shareBar({ label: labelOf(r.errorType) + ' share of errors', pct: r.share, inline: true }) : ''}<span class="ui-small ui-muted">${r.share.toFixed(1)}%</span></td>
        <td class="num">${r.ofReqs == null ? '—' : r.ofReqs.toFixed(2) + '%'}</td>
      </tr>`).join('')}</tbody></table>`;
    return cardHtml('Errors by type',
      `${fmtN(totalErrs)} errors · analytics window · not range-scoped`,
      tblWrap(html, 'Errors by type, scrollable'));
  }

  /* byServiceTier is currently one hard-coded standard/0 row in the backend.
     Show that honestly instead of inventing a tier split or savings figure;
     if real tiers ever arrive, render them as a table. */
  function serviceTierCard() {
    const rows = ((U.data && U.data.byServiceTier) || []).filter((t) => t && typeof t === 'object');
    const nameOf = (t) => String(t.label || t.serviceTier || 'unknown');
    const anySavings = rows.some((t) => N(t.savings) > 0 || N(t.usageSavingsTokens) > 0);
    const onlyStandard = rows.length <= 1 &&
      rows.every((t) => String(t.serviceTier || t.label || 'standard').toLowerCase() === 'standard');
    if (!rows.length || (onlyStandard && !anySavings)) {
      const reqs = rows.length ? N(rows[0].requests) : 0;
      return cardHtml('Service tier', 'Analytics window',
        `<div class="ua-tier-note"><b>Not tracked.</b> The gateway reports a single
          “standard” bucket${reqs ? ` (${fmtN(reqs)} requests)` : ''} with no per-tier
          breakdown, so there is no tier split or savings figure to show.</div>`);
    }
    const total = Math.max(1, rows.reduce((a, t) => a + N(t.requests), 0));
    const sorted = sortRows(rows.map((t) => ({
      name: nameOf(t), requests: N(t.requests),
      share: (N(t.requests) / total) * 100,
      savings: N(t.savings), savedTokens: N(t.usageSavingsTokens),
    })), 'tier');
    const html = `<table class="ui-tbl"><caption class="ua-sr">Usage by service tier, analytics window</caption>
      <thead><tr>${sortTh('tier', 'name', 'Tier')}${sortTh('tier', 'requests', 'Requests', 1)}<th class="num">Share</th>${anySavings ? `${sortTh('tier', 'savings', 'Savings', 1)}${sortTh('tier', 'savedTokens', 'Tokens saved', 1)}` : ''}</tr></thead>
      <tbody>${sorted.map((r) => `<tr>
        <td><b>${esc(r.name)}</b></td>
        <td class="num" title="${fmtTitle(r.requests)}">${fmtN(r.requests)}</td>
        <td class="num">${uiH() ? uiH().shareBar({ label: r.name + ' share', pct: r.share, inline: true }) : ''}<span class="ui-small ui-muted">${r.share.toFixed(1)}%</span></td>
        ${anySavings ? `<td class="num">${r.savings > 0 ? '$' + r.savings.toFixed(2) : '—'}</td><td class="num">${r.savedTokens > 0 ? fmtN(r.savedTokens) : '—'}</td>` : ''}
      </tr>`).join('')}</tbody></table>`;
    return cardHtml('Service tier', 'Analytics window · not range-scoped',
      tblWrap(html, 'Usage by service tier, scrollable'),
      anySavings ? '' : 'Savings are not tracked by the gateway.');
  }

  function heatLevel(v, max) {
    if (!v || !max) return '';
    const f = v / max;
    return f > 0.75 ? 'l4' : f > 0.5 ? 'l3' : f > 0.25 ? 'l2' : 'l1';
  }

  function heatmapCard() {
    const map = (U.data && U.data.activityMap) || {};
    const entries = Object.keys(map).length
      ? Object.entries(map).map(([date, tokens]) => ({ date, tokens: N(tokens) }))
      : (U.data && U.data.dailyTrend || []).map((d) => ({ date: d.date, tokens: N(d.totalTokens) }));
    entries.sort((a, b) => a.date.localeCompare(b.date));
    const recent = entries.slice(-182);
    if (!recent.length) return cardHtml('Activity', 'Tokens per day', `<div class="ua-pad"><div class="ui-empty"><span class="material-symbols-outlined">calendar_month</span><div>No daily activity yet.</div></div></div>`);
    // Pad to whole weeks (columns), Sunday-first rows.
    const first = new Date(recent[0].date + 'T00:00:00Z');
    const pad = Number.isFinite(first.getTime()) ? first.getUTCDay() : 0;
    const cells = new Array(pad).fill(null).concat(recent);
    const max = Math.max(1, ...recent.map((e) => e.tokens));
    const busiest = recent.reduce((m, e) => (e.tokens > m.tokens ? e : m), recent[0]);
    /* weeklyPattern[{day, avgTokens, totalTokens}] plus the parallel
       weeklyTokens[] / weeklyCounts[] arrays (Sun-first, analytics window). */
    const pattern = (U.data && U.data.weeklyPattern) || [];
    const wTokens = (U.data && U.data.weeklyTokens) || [];
    const wCounts = (U.data && U.data.weeklyCounts) || [];
    const DAY_NAMES = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
    // Backend arrays are Sun-first; pattern entries may carry day as a name
    // ("Mon") or a number (1). Derive from dailyTrend when tokens are absent
    // (older/demo payloads) so bars and averages are never silently zero.
    const trendByDay = DAY_NAMES.map(() => ({ totalTokens: 0, count: 0 }));
    for (const d of (U.data && U.data.dailyTrend || [])) {
      const dt = new Date(String(d.date) + 'T00:00:00Z');
      if (!Number.isFinite(dt.getTime())) continue;
      const slot = trendByDay[dt.getUTCDay()];
      slot.totalTokens += N(d.totalTokens);
      slot.count += N(d.requests);
    }
    const byDay = DAY_NAMES.map((day, i) => {
      const w = pattern.find((x) => x && (x.day === day || Number(x.day) === i)) || pattern[i] || {};
      let totalTokens = wTokens[i] != null ? N(wTokens[i]) : N(w.totalTokens);
      let count = wCounts[i] != null ? N(wCounts[i]) : N(w.requests);
      if (!totalTokens && trendByDay[i].totalTokens) {
        totalTokens = trendByDay[i].totalTokens;
        if (!count) count = trendByDay[i].count;
      }
      const avgTokens = count ? Math.round(totalTokens / count)
        : (w.avgTokens != null ? N(w.avgTokens) : 0);
      return { day, totalTokens, count, avgTokens };
    });
    const weekly = [1, 2, 3, 4, 5, 6, 0].map((i) => byDay[i]); // Mon..Sun
    const hasWeekly = weekly.some((w) => w.totalTokens > 0 || w.count > 0);
    const wMax = Math.max(1, ...weekly.map((w) => w.totalTokens));
    const wTotalTokens = weekly.reduce((a, w) => a + w.totalTokens, 0);
    const wTotalCount = weekly.reduce((a, w) => a + w.count, 0);
    const reqByDate = {};
    for (const d of (U.data && U.data.dailyTrend || [])) reqByDate[d.date] = N(d.requests);
    const MONTHS = ['Jan','Feb','Mar','Apr','May','Jun','Jul','Aug','Sep','Oct','Nov','Dec'];
    const cols = Math.ceil(cells.length / 7);
    const monthLabels = Array.from({ length: cols }, (_, col) => {
      const e = cells.slice(col * 7, col * 7 + 7).find(Boolean);
      if (!e) return '';
      const d = new Date(e.date + 'T00:00:00Z');
      const prev = col ? cells.slice((col - 1) * 7, col * 7).find(Boolean) : null;
      const pm = prev ? new Date(prev.date + 'T00:00:00Z').getUTCMonth() : -1;
      return d.getUTCMonth() !== pm ? MONTHS[d.getUTCMonth()] : '';
    });
    const totalTok = recent.reduce((a, e) => a + e.tokens, 0);
    const activeDays = recent.filter((e) => e.tokens > 0).length;
    const body = `<div class="ua-pad">
      <div class="ua-heat-wrap" tabindex="0" role="region" aria-label="Activity heatmap, tokens per day, scrollable">
        <div class="ua-heat-months" aria-hidden="true">${monthLabels.map((m) => `<span>${esc(m)}</span>`).join('')}</div>
        <div class="ua-heat-row">
          <div class="ua-heat-days" aria-hidden="true"><span></span><span>Mon</span><span></span><span>Wed</span><span></span><span>Fri</span><span></span></div>
          <div class="ua-heat">${cells.map((e) => e
            ? `<button type="button" class="${heatLevel(e.tokens, max)}" title="${esc(e.date)} · ${fmtTitle(e.tokens)} tokens${reqByDate[e.date] != null ? ' · ' + fmtTitle(reqByDate[e.date]) + ' requests' : ''}" aria-label="${esc(e.date)}, ${fmtTitle(e.tokens)} tokens${reqByDate[e.date] != null ? ', ' + fmtTitle(reqByDate[e.date]) + ' requests' : ''}"></button>`
            : '<span></span>').join('')}</div>
        </div>
        <div class="ua-heat-legend" aria-label="Legend: darker means more tokens, scale relative to busiest day ${fmtTitle(max)} tokens">
          <span>Less</span><i></i><i class="l1" style="background:color-mix(in srgb, var(--color-primary) 25%, var(--color-bg-alt))"></i><i style="background:color-mix(in srgb, var(--color-primary) 45%, var(--color-bg-alt))"></i><i style="background:color-mix(in srgb, var(--color-primary) 70%, var(--color-bg-alt))"></i><i style="background:var(--color-primary)"></i><span>More</span>
          <span>· scale relative to busiest day (${fmtN(max)} tokens)</span>
        </div>
      </div>
      <div class="ui-small ui-muted" style="margin-top:8px">${recent.length} days · ${activeDays} active · ${fmtN(totalTok)} tokens total · ${fmtN(Math.round(totalTok / Math.max(1, activeDays)))} avg/active day · Most active: <b>${esc(busiest.date)}</b> · ${fmtN(busiest.tokens)} tokens</div>
      ${hasWeekly ? `<div class="ua-week" style="margin-top:12px" role="group" aria-label="Weekly pattern by weekday, analytics window">${weekly.map((w) => `
        <div title="${esc(w.day)} · ${fmtTitle(w.totalTokens)} tokens · ${fmtTitle(w.count)} requests · ${fmtTitle(w.avgTokens)} avg tokens/request">
          <div class="sq ${heatLevel(w.totalTokens, wMax)}"></div>
          <span>${esc(w.day)}</span>
          <span class="wv">${w.count ? fmtN(w.avgTokens) + ' avg' : '—'}</span>
          <span class="wn">${w.count ? fmtN(w.count) + ' req' : 'no requests'}</span>
        </div>`).join('')}</div>
      <div class="ui-small ui-muted ua-week-note">Weekday pattern (analytics window): ${fmtN(wTotalTokens)} tokens over ${fmtN(wTotalCount)} requests${wTotalCount ? ` · ${fmtN(Math.round(wTotalTokens / wTotalCount))} avg tokens/request` : ''}. Cell shading is total tokens; “avg” is tokens per request that weekday.</div>` : ''}
    </div>`;
    return cardHtml('Activity', 'Tokens per day · copper scale', body);
  }

  function shareCard(agg) {
    const rows = providerRows(agg).slice().sort((a, b) => N(b.totalTokens) - N(a.totalTokens)).slice(0, 7);
    if (!rows.length) return cardHtml('Share by provider', 'Token share', `<div class="ua-pad"><div class="ui-empty"><div>No provider traffic yet.</div></div></div>`);
    const total = Math.max(1, rows.reduce((s, r) => s + N(r.totalTokens), 0));
    const body = `<div class="ua-pad ua-share-list">${rows.map((r) => {
      const pct = (N(r.totalTokens) / total) * 100;
      return uiH() ? uiH().shareBar({ label: r.provider, value: fmtN(r.totalTokens) + ' · ' + pct.toFixed(1) + '%', pct })
        : `<div>${esc(r.provider)} ${pct.toFixed(1)}%</div>`;
    }).join('')}</div>`;
    return cardHtml('Share by provider', 'Token share, top providers', body);
  }

  function statSection(title, items) {
    return `<section class="ui-stat-section"><h3>${esc(title)}</h3>${items.map((it) =>
      uiH() ? uiH().compactStat(it) : `<div class="ui-stat-item"><span class="ui-stat-label">${esc(it.label)}</span><span class="ui-stat-value">${esc(it.value)}</span></div>`
    ).join('')}</section>`;
  }


  function usageSkeleton() {
    return `<div class="ua-kpis">${new Array(6).fill(0).map(() => `
      <div class="ui-card ua-kpi">
        <span class="ui-skel" style="width:52px;height:8px"></span>
        <span class="ui-skel" style="width:72px;height:20px;margin-top:6px"></span>
        <span class="ui-skel" style="width:90%;height:8px"></span>
        <span class="ui-skel" style="height:26px;margin-top:10px"></span>
      </div>`).join('')}</div>
      <div class="ui-card"><div class="ui-card-head"><h2>Throughput</h2></div>
        <div class="ui-card-body"><span class="ui-skel" style="height:200px"></span></div></div>
      <div class="ui-card"><div class="ui-card-head"><h2>By provider</h2></div>
        <div class="ui-card-body">${new Array(5).fill('<span class="ui-skel" style="height:14px;margin:8px 0"></span>').join('')}</div></div>`;
  }

  function paintUsage() {
    const host = document.getElementById('ua-body');
    if (!host) return;
    const sub = document.getElementById('ua-sub');

    if (U.loading && !U.data) {
      host.innerHTML = usageSkeleton();
      if (sub) sub.textContent = 'reading the analytics aggregate…';
      return;
    }
    if (U.error) {
      host.innerHTML = `<div class="ui-card"><div class="ui-card-body">
        <div class="ui-error" role="alert">Could not load analytics from /v1/usage/analytics — ${esc(U.error)}
        <button type="button" class="ui-btn" data-act="reload"><span class="material-symbols-outlined">refresh</span>Retry</button></div>
      </div></div>`;
      if (sub) sub.textContent = 'analytics unavailable';
      return;
    }

    const A = U.data || {};
    const s = A.summary || {};
    U.days = rangeDays();
    U.perDay = perDayFromSample(U.days);
    const sample = U.rows.filter((r) => inRange(r.ts_ms));
    const agg = sampleAgg(sample);
    const ranged = U.range !== 'all';

    // All = analytics aggregate over the gateway ring window. 1D/7D are
    // client-filtered from the fetched request sample — labelled as such,
    // because the backend has no range parameter yet (flagged for eris).
    const sumDay = (k) => U.days.reduce((acc, d) => acc + N(d[k]), 0);
    const reqs = ranged ? sample.length : (N(s.totalRequests) || sumDay('requests'));
    const prompt = ranged ? sample.reduce((a, r) => a + N(r.prompt_tokens), 0) : (N(s.promptTokens) || sumDay('promptTokens'));
    const completion = ranged ? sample.reduce((a, r) => a + N(r.completion_tokens), 0) : (N(s.completionTokens) || sumDay('completionTokens'));
    const toks = ranged ? prompt + completion : (N(s.totalTokens) || sumDay('totalTokens'));
    const cache = sample.reduce((a, r) => a + N(r.cache_read_tokens), 0);
    const cost = ranged ? 0 : (N(s.totalCost) || sumDay('cost'));
    const breakdownErrs = (A.errorBreakdown || []).reduce((a, e) => a + N(e.count), 0);
    const errs = ranged
      ? sample.filter((r) => N(r.status) >= 400).length
      : s.successfulRequests != null ? Math.max(0, reqs - N(s.successfulRequests))
      : breakdownErrs || sample.filter((r) => N(r.status) >= 400).length;
    const errRate = reqs ? (errs / reqs) * 100 : 0;
    const st = latStats(sample);
    const peak = U.days.reduce((mx, d) => (N(d.requests) > N(mx.requests) ? d : mx), { requests: 0, date: '—' });
    const windowLabel = ranged
      ? `last ${U.range === 1 ? '24 hours' : U.range + ' days'} · client-filtered from ${nInt(U.rows.length)} sampled requests`
      : 'analytics window · last 1,000-request ring (backend range support pending)';

    if (!reqs && !U.days.length) {
      host.innerHTML = `<div class="ui-card"><div class="ui-card-body">${
        window.uiPrimitives
          ? window.uiPrimitives.stateEmpty('monitoring', 'No usage recorded yet — send a request through the gateway, then refresh.',
              uiH() ? uiH().btn('Refresh', { icon: 'refresh', attrs: ' data-act="reload"' }) : '')
          : '<div class="ui-empty"><div>No usage recorded yet.</div></div>'
      }</div></div>`;
      if (sub) sub.textContent = windowLabel;
      return;
    }

    if (sub) {
      sub.textContent = `${fmtN(reqs)} requests · ${fmtN(toks)} tokens · ${nInt(s.uniqueModels)} models · ${nInt(s.uniqueAccounts)} providers · ${windowLabel}`;
    }

    const spark = (k) => U.days.map((d) => N(d[k]));
    const io = completion ? (prompt / completion) : 0;
    const provRows = providerRows(agg);
    const modelSrc = ranged ? agg.models : (A.byModel || []);
    const topModel = modelSrc.slice().sort((a, b) => N(b.requests) - N(a.requests))[0];
    const topProv = provRows.slice().sort((a, b) => N(b.requests) - N(a.requests))[0];
    const totalProvReq = Math.max(1, provRows.reduce((a, r) => a + N(r.requests), 0));
    let entropy = 0;
    for (const r of provRows) { const p = N(r.requests) / totalProvReq; if (p > 0) entropy -= p * Math.log(p); }
    const diversity = provRows.length > 1 ? (entropy / Math.log(provRows.length)) * 100 : (provRows.length ? 100 : 0);
    const fallback = ranged ? errs : (s.fallbackCount != null ? N(s.fallbackCount) : breakdownErrs);
    const fallbackRate = reqs ? (fallback / reqs) * 100 : 0;
    const busiest = U.days.slice().sort((a, b) => N(b.totalTokens) - N(a.totalTokens))[0];

    const statsBody = `<div class="ua-pad"><div class="ui-stat-grid">
      ${statSection('Used in period', [
        { icon: 'dns', label: 'Providers', value: nInt(ranged ? agg.providers.length : s.uniqueAccounts) },
        { icon: 'model_training', label: 'Models', value: nInt(ranged ? agg.models.length : s.uniqueModels) },
        { icon: 'key', label: 'API keys (enabled)', value: nInt(s.uniqueApiKeys != null ? s.uniqueApiKeys : (A.byApiKey || []).length) },
        { icon: 'receipt_long', label: 'Requests', value: fmtN(reqs), title: fmtTitle(reqs) },
        { icon: 'schedule', label: 'First request (analytics)', value: stampLabel(s.firstRequest), title: s.firstRequest ? String(s.firstRequest) : 'no requests in the analytics window' },
        { icon: 'schedule', label: 'Last request (analytics)', value: stampLabel(s.lastRequest), title: s.lastRequest ? String(s.lastRequest) : 'no requests in the analytics window' },
      ])}
      ${statSection('Performance', [
        { icon: 'check_circle', label: 'Success rate (analytics)', value: s.successRatePct != null && N(s.totalRequests) ? N(s.successRatePct).toFixed(1) + '%' : '—', title: s.successfulRequests != null ? fmtTitle(s.successfulRequests) + ' of ' + fmtTitle(s.totalRequests) + ' requests succeeded' : '' },
        { icon: 'timer', label: 'Avg latency (analytics)', value: s.avgLatencyMs != null && N(s.totalRequests) ? nMs(s.avgLatencyMs) : '—', title: 'mean latency over the analytics window' },
        { icon: 'token', label: 'Avg tokens / request', value: reqs ? fmtN(Math.round(toks / reqs)) : '—' },
        { icon: 'compare_arrows', label: 'Input / output', value: io ? io.toFixed(1) + '×' : '—' },
        { icon: 'speed', label: 'Latency p50 · p95', value: st.n ? nMs(st.p50) + ' · ' + nMs(st.p95) : '—', title: st.n ? 'from ' + nInt(st.n) + ' sampled requests' : '' },
        { icon: 'payments', label: 'Cost / request', value: cost > 0 && reqs ? '$' + (cost / reqs).toFixed(4) : 'not tracked' },
      ])}
      ${statSection('Highlights', [
        { icon: 'star', label: 'Top model', value: topModel ? topModel.model : '—', title: topModel ? fmtTitle(topModel.requests) + ' requests' : '' },
        { icon: 'dns', label: 'Top provider', value: topProv ? topProv.provider : '—', title: topProv ? fmtTitle(topProv.requests) + ' requests' : '' },
        { icon: 'calendar_month', label: 'Busiest day', value: busiest ? busiest.date : '—', title: busiest ? fmtTitle(busiest.totalTokens) + ' tokens' : '' },
        { icon: 'groups', label: 'Provider diversity', value: diversity.toFixed(0) + '%' },
        { icon: 'alt_route', label: 'Fallback rate', value: fallbackRate.toFixed(1) + '%', title: fmtTitle(fallback) + ' fallback/error requests' },
      ])}
    </div></div>`;

    const srTable = `<table class="ua-sr"><caption>Daily throughput data</caption>
      <thead><tr><th>Date</th><th>Requests</th><th>Tokens</th><th>Errors (sample)</th></tr></thead>
      <tbody>${U.days.map((d, i) => `<tr><td>${esc(d.date)}</td><td>${nInt(d.requests)}</td><td>${nInt(d.totalTokens)}</td><td>${nInt(U.perDay[i] ? U.perDay[i].errs : 0)}</td></tr>`).join('')}</tbody></table>`;

    host.innerHTML = `
      <div class="ua-kpis">
        ${kpiCard('Total tokens', fmtN(toks), fmtN(reqs) + ' requests', spark('totalTokens'), { icon: 'token', title: fmtTitle(toks) + ' tokens' })}
        ${kpiCard('Input', fmtN(prompt), toks ? (prompt / toks * 100).toFixed(0) + '% of total' : '—', spark('promptTokens'), { icon: 'input', title: fmtTitle(prompt) })}
        ${kpiCard('Cached input', cache ? fmtN(cache) : '—', cache ? (prompt ? (cache / prompt * 100).toFixed(0) + '% of input · sample' : 'sample') : 'not reported in sample', null, { icon: 'cached', title: cache ? fmtTitle(cache) : 'cache tokens are not in the analytics aggregate yet' })}
        ${kpiCard('Output', fmtN(completion), io ? 'I/O ' + io.toFixed(1) + '×' : '—', spark('completionTokens'), { icon: 'output', title: fmtTitle(completion) })}
        ${kpiCard('Est. cost', cost > 0 ? '$' + cost.toFixed(2) : '—', cost > 0 ? 'reported by gateway' : 'not tracked · no price table', spark('cost'), { icon: 'payments', title: cost > 0 ? 'gateway-reported cost' : 'totalCost is 0 in the backend; cost is not priced yet' })}
        ${kpiCard('Error rate', reqs ? errRate.toFixed(1) + '%' : '—',
          fmtN(errs) + ' errors' + (!ranged && s.successRatePct != null && N(s.totalRequests)
            ? ' · ' + N(s.successRatePct).toFixed(1) + '% success' : ''),
          U.perDay.map((d) => d.errs),
          { icon: 'error', err: errRate > 0, title: fmtTitle(errs) + ' errors' +
            (!ranged && s.successfulRequests != null ? ' · ' + fmtTitle(s.successfulRequests) + ' successful' : '') })}
      </div>
      ${cardHtml('At a glance', windowLabel, statsBody)}
      <div class="ua-two">${heatmapCard()}${shareCard(agg)}</div>
      <div id="ua-chart-card">${chartCard()}${srTable}</div>
      <div class="ua-two">${errorCard()}${serviceTierCard()}</div>
      ${cardHtml('By provider', ranged ? 'Client-filtered sample' : 'Analytics window', providerTable(agg),
          U.provs && N(U.provs.sampled) ? `${nInt(U.provs.sampled)} sampled requests for circuit state` : '')}
      ${cardHtml('By model', ranged ? 'Client-filtered sample' : 'Analytics window', modelTable(agg))}
      ${cardHtml('By API key', 'Lifetime totals from the gateway; not range-scoped', keyTable())}
      <div class="ui-card"><div class="ui-card-foot ua-foot">
        <span>Gateway since boot: ${U.stats ? nInt(U.stats.requests) + ' requests · ' + nInt(U.stats.failures) + ' failures · ' + nInt(U.stats.providers_with_keys) + ' providers · ' + nInt(U.stats.models) + ' models' : 'runtime stats unavailable'}</span>
        <span class="ui-muted">${esc(windowLabel)} · peak ${fmtN(peak.requests)} requests on ${esc(peak.date)}</span>
      </div></div>`;
    paintChart();
  }


  async function loadUsage(quiet) {
    const seq = ++U.seq;
    if (!quiet) { U.loading = true; U.error = null; paintUsage(); }
    try {
      const [A, P, S, rows] = await Promise.all([
        api('/v1/usage/analytics'),
        api('/v1/stats/providers').catch(() => null),
        api('/v1/stats').catch(() => null),
        readLogs({ limit: 1000, days: 14 }).catch(() => null),
      ]);
      if (seq !== U.seq) return;
      U.data = A;
      U.provs = P;
      U.stats = S;
      U.rows = (rows && rows.logs) || [];
      U.error = null;
    } catch (e) {
      if (seq !== U.seq) return;
      U.error = (e && e.message) || 'request failed';
    } finally {
      if (seq === U.seq) { U.loading = false; paintUsage(); }
    }
  }

  function onUsageClick(ev) {
    const tabBtn = ev.target.closest('[data-tab]');
    if (tabBtn) { activateTab(tabBtn.dataset.tab); return; }
    const t = ev.target.closest('[data-act],[data-k],[data-range],[data-fmt],[data-sort]');
    if (!t) return;
    if (t.dataset.sort) {
      const [table, key] = t.dataset.sort.split(':');
      const cur = U.sort[table] || [key, -1];
      U.sort[table] = cur[0] === key ? [key, -cur[1]] : [key, ['provider', 'model', 'name', 'errorType'].includes(key) ? 1 : -1];
      paintUsage();
      const btn = document.querySelector(`#ua-page [data-sort="${t.dataset.sort}"]`);
      if (btn) btn.focus();
      return;
    }
    if (t.dataset.fmt) {
      U.fmt = t.dataset.fmt;
      document.querySelectorAll('#ua-page [data-fmt]').forEach((b) => {
        b.setAttribute('aria-pressed', String(b.dataset.fmt === U.fmt));
      });
      paintUsage();
      return;
    }
    if (t.dataset.range) {
      U.range = t.dataset.range === 'all' ? 'all' : N(t.dataset.range);
      document.querySelectorAll('#ua-page [data-range]').forEach((b) => {
        b.setAttribute('aria-pressed', String(b.dataset.range === String(U.range)));
      });
      paintUsage();
      if (window.uiPrimitives) window.uiPrimitives.announce('Usage window: ' + (U.range === 'all' ? 'analytics window' : 'last ' + U.range + ' days, client-filtered sample'));
      return;
    }
    switch (t.dataset.act) {
      case 'series': {
        const k = t.dataset.k;
        const shown = SERIES.filter((s) => U.on[s.key]).length;
        if (U.on[k] && shown === 1) return;      // never hide the last series
        U.on[k] = !U.on[k];
        t.setAttribute('aria-pressed', String(U.on[k]));
        paintChart();
        break;
      }
      case 'reload':
        if (U.tab !== 'overview') loadSection(U.tab); else loadUsage(false);
        break;
      default: break;
    }
  }

  function wireUsage() {
    const page = document.getElementById('ua-page');
    if (!page || page.dataset.wired === '1') return;
    page.dataset.wired = '1';
    page.addEventListener('click', onUsageClick);
    page.addEventListener('keydown', (ev) => {
      const tabBtn = ev.target.closest && ev.target.closest('[data-tab]');
      if (!tabBtn) return;
      const ids = UA_TABS.map(([id]) => id);
      const i = ids.indexOf(tabBtn.dataset.tab);
      let next = null;
      if (ev.key === 'ArrowRight') next = ids[(i + 1) % ids.length];
      else if (ev.key === 'ArrowLeft') next = ids[(i - 1 + ids.length) % ids.length];
      else if (ev.key === 'Home') next = ids[0];
      else if (ev.key === 'End') next = ids[ids.length - 1];
      if (next) { ev.preventDefault(); activateTab(next, { focus: true }); }
    });
  }

  if (!U.resized) {
    U.resized = true;
    window.addEventListener('resize', () => {
      if (U.resizeT) clearTimeout(U.resizeT);
      U.resizeT = setTimeout(() => { if (document.getElementById('ua-chart-wrap')) paintChart(); }, 150);
    });
  }

  /* Analytics consolidation: Combo Health / Provider Stats / Compression /
   * Cache / Utilization are sections of this page, not sidebar tabs. Their
   * renderers still live in app.js (PAGES.*) and mount into the section
   * host; old deep links alias here via ANALYTICS_SECTION_BY_PATH. */
  const UA_TABS = [
    ['overview', 'Overview'], ['providers', 'Providers'], ['combos', 'Combos'],
    ['compression-cache', 'Compression & cache'], ['utilization', 'Utilization'],
  ];
  const UA_SECTION_PAGES = {
    providers: ['providerstats'], combos: ['combohealth'],
    'compression-cache': ['compressionstats', 'cachehealth'],
    utilization: ['utilization'],
  };
  const UA_SECTION_PATH = {
    overview: '/dashboard/analytics', providers: '/dashboard/provider-stats',
    combos: '/dashboard/analytics/combo-health',
    'compression-cache': '/dashboard/analytics/compression',
    utilization: '/dashboard/analytics/utilization',
  };

  async function loadSection(tab) {
    const host = document.getElementById('ua-section');
    if (!host) return;
    const pages = UA_SECTION_PAGES[tab] || [];
    host.innerHTML = pages.map((id) =>
      `<section class="ua-section" aria-label="${esc((PAGES[id] || {}).title || id)}">${(PAGES[id] || { body: () => '' }).body()}</section>`
    ).join('');
    for (const id of pages) {
      try { if (PAGES[id] && PAGES[id].after) await PAGES[id].after(); }
      catch (e) {
        host.insertAdjacentHTML('beforeend',
          `<div class="ui-error" role="alert">Could not load ${esc((PAGES[id] || {}).title || id)} — ${esc(e && e.message || 'request failed')}</div>`);
      }
      if (U.tab !== tab) return; // user switched away mid-load
    }
  }

  function activateTab(tab, { focus = false, pushUrl = true } = {}) {
    if (!UA_TABS.some(([id]) => id === tab)) tab = 'overview';
    U.tab = tab;
    window.__analyticsSection = tab;
    document.querySelectorAll('#ua-tabs [role="tab"]').forEach((b) => {
      const on = b.dataset.tab === tab;
      b.setAttribute('aria-selected', String(on));
      b.tabIndex = on ? 0 : -1;
      if (on && focus) b.focus();
    });
    const body = document.getElementById('ua-body');
    const section = document.getElementById('ua-section');
    const actions = document.getElementById('ua-actions');
    if (body) body.hidden = tab !== 'overview';
    if (section) section.hidden = tab === 'overview';
    if (actions) actions.hidden = tab !== 'overview';
    if (pushUrl && UA_SECTION_PATH[tab] && location.pathname !== UA_SECTION_PATH[tab]) {
      history.pushState(null, '', UA_SECTION_PATH[tab]);
    }
    if (window.uiPrimitives) {
      const label = (UA_TABS.find(([id]) => id === tab) || [])[1] || tab;
      window.uiPrimitives.announce('Analytics section: ' + label);
    }
    if (tab !== 'overview') loadSection(tab);
  }

  PAGES.usage = {
    title: 'Usage',
    body() {
      ensureStyle();
      const seg = (attr, items, label) => `<div class="ui-seg" role="group" aria-label="${label}">${
        items.map(([v, text, pressed]) => `<button type="button" data-${attr}="${v}" aria-pressed="${pressed}">${text}</button>`).join('')
      }</div>`;
      return `<div class="ui-page obs" id="ua-page">
        <div class="ui-phead obs-phead">
          <div class="ui-phead-main">
            <h2>Usage analytics</h2>
            <div class="ui-phead-sub" id="ua-sub">reading the analytics aggregate…</div>
          </div>
          <div class="ui-phead-actions" id="ua-actions">
            ${seg('fmt', [['compact', 'Compact', U.fmt === 'compact'], ['exact', 'Exact', U.fmt === 'exact']], 'Number format')}
            ${seg('range', [['1', '1D', String(U.range) === '1'], ['7', '7D', String(U.range) === '7'], ['all', 'All', U.range === 'all']], 'Window: 1D and 7D are client-filtered from the request sample; All is the analytics ring window')}
            ${window.ui ? window.ui.btn('Refresh', { kind: 'primary', icon: 'refresh', attrs: ' data-act="reload"' })
              : '<button type="button" class="ui-btn primary" data-act="reload"><span class="material-symbols-outlined">refresh</span>Refresh</button>'}
          </div>
        </div>
        <div class="ua-tabs" id="ua-tabs" role="tablist" aria-label="Analytics sections">
          ${UA_TABS.map(([id, label]) => `<button type="button" role="tab" id="ua-tab-${id}" data-tab="${id}" aria-selected="${U.tab === id}" tabindex="${U.tab === id ? 0 : -1}">${label}</button>`).join('')}
        </div>
        <div class="ua-body" id="ua-body" role="tabpanel" aria-labelledby="ua-tab-overview"></div>
        <div class="ua-section" id="ua-section" role="tabpanel" hidden></div>
      </div>`;
    },
    async after() {
      ensureStyle();
      U.tab = window.__analyticsSection || 'overview';
      U.seq += 1;
      U.loading = !U.data;
      U.error = null;
      wireUsage();
      paintUsage();
      activateTab(U.tab, { pushUrl: false });
      await loadUsage(!U.data);
    },
  };
})();
