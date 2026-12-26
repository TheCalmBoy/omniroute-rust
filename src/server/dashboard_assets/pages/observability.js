/* pages/observability.js — Logs (Preact, slice 4) + Usage analytics.
 *
 * Registers PAGES.logs and PAGES.usage. Self-contained: page CSS ships from
 * here through uiStyle('observability', …), every chart is inline SVG, no
 * library, no build step. Reads only the classic-script globals app.js already
 * exposes (PAGES, CURRENT_PAGE, api, esc, toast, $, readLogs, uiStyle).
 *
 * Endpoints, and the fields each one really returns:
 *   GET /v1/logs?limit&cursor&q&provider&combo&endpoint&account&api_key
 *        &model_exact&class&errors&stream&since_ms&facet_q&facet_dim
 *        { logs[], total, returned, cursor, next_cursor, has_more,
 *        next_offset (offset fallback), facets{provider|combo|endpoint|
 *        status_class|stream|model|account|api_key:
 *        {values[{value,count}],distinct,matched}}, scanned, ring_entries,
 *        ring_capacity, scan_truncated }
 *   GET /v1/usage/analytics?range=1|7|all
 *                                      { summary{…no totalCost}, dailyTrend[],
 *                                       byModel[]/byProvider[], byApiKey[]
 *                                       (lifetime cost), range, windowStart,
 *                                       windowEnd, source{durable,ringOnly,
 *                                       retentionDays}, byApiKeyScope }
 *   GET /v1/stats/providers?range=    { providers[], sampled, range }
 *   GET /v1/stats                     { pid, uptime_s, requests, failures,
 *                                       routes[], latency{}, circuits{},
 *                                       request_log{}, audit{} }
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
.lg-card { display: flex; flex-direction: column; min-width: 0; overflow: visible; }
.lg-card > .ui-toolbar { border-radius: var(--r-2) var(--r-2) 0 0; }
.lg-card > .lg-table-wrap, .lg-card > .lg-state { border-radius: 0 0 var(--r-2) var(--r-2); }
.lg-quick { display: flex; flex-wrap: wrap; align-items: center; gap: 6px var(--sp-3); padding: var(--sp-2) var(--sp-4); border-bottom: 1px solid var(--table-cell-border); }
.lg-qgroup { display: inline-flex; flex-wrap: wrap; align-items: center; gap: 4px; min-width: 0; }
.lg-qlabel { font-size: 11px; letter-spacing: .08em; text-transform: uppercase; color: var(--color-text-muted); font-weight: 650; margin-right: 2px; }
.lg-qchip { display: inline-flex; align-items: center; gap: 5px; min-height: 26px; padding: 2px 9px; border: 1px solid var(--color-border); border-radius: 999px; background: var(--color-bg-alt); color: var(--color-text-muted); font: inherit; font-size: var(--fs-2); cursor: pointer; max-width: 190px; }
.lg-qchip .lbl { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.lg-qchip .n { font-size: var(--fs-1); font-variant-numeric: tabular-nums; opacity: .75; }
.lg-qchip:hover:not(:disabled) { color: var(--color-text-main); border-color: var(--color-text-muted); }
.lg-qchip[aria-pressed="true"] { color: var(--color-primary); border-color: color-mix(in srgb, var(--color-primary) 55%, transparent); background: color-mix(in srgb, var(--color-primary) 12%, transparent); font-weight: 600; }
.lg-qchip:disabled { opacity: 1; color: var(--color-text-muted); border-style: dashed; cursor: not-allowed; }
.lg-qchip:focus-visible { outline: var(--ui-focus-ring); outline-offset: 2px; }
.lg-qmore { background: none; border: 0; color: var(--color-text-muted); font: inherit; font-size: var(--fs-2); cursor: pointer; padding: 2px 4px; text-decoration: underline; text-underline-offset: 3px; }
.lg-qmore:hover { color: var(--color-primary); }
.lg-live-dot { width: 6px; height: 6px; border-radius: 999px; background: var(--color-text-muted); display: inline-block; }
.lg-live[aria-pressed="true"] { color: var(--color-primary); border-color: color-mix(in srgb, var(--color-primary) 40%, transparent); }
.lg-live[aria-pressed="true"] .lg-live-dot { background: var(--color-primary); box-shadow: 0 0 0 3px var(--ci-color-accent-surface-subtle); }
.lg-counters { white-space: nowrap; font-variant-numeric: tabular-nums; }
.lg-counters .ok { color: var(--ui-ok); }
.lg-counters .err { color: var(--ui-err); font-weight: 600; }
.lg-filter-wrap .ui-popover { left: auto; right: 0; }
.lg-filter-wrap { position: relative; }
.lg-chips { display: flex; flex-wrap: wrap; gap: var(--sp-2); align-items: center; padding: var(--sp-2) var(--sp-4); border-bottom: 1px solid var(--table-cell-border); }
.lg-chip { display: inline-flex; align-items: center; gap: 4px; min-height: 24px; max-width: 100%; padding: 2px 4px 2px 8px; border: 1px solid var(--color-border); border-radius: 999px; background: var(--color-bg-alt); font-size: var(--fs-2); }
.lg-chip > span { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.lg-chip button { flex: 0 0 auto; }
.lg-chip button { min-width:24px;min-height:24px;align-items:center;justify-content:center;display: inline-flex; background: none; border: 0; cursor: pointer; color: var(--color-text-muted); padding: 2px; border-radius: 999px; }
.lg-chip button:hover { color: var(--color-text-main); }
.lg-chip .material-symbols-outlined { font-size: 14px; }
.lg-new { align-self: center; margin: var(--sp-2) auto 0; }
.lg-live-paused { font-size: var(--fs-1); color: var(--color-text-muted); white-space: nowrap; }
.lg-facet-note { font-size: var(--fs-1); color: var(--color-text-muted); padding: 2px 4px; }
.lg-table-wrap { overflow: auto; max-height: calc(100vh - 330px); min-height: 320px;
  background:
    linear-gradient(to right, var(--color-surface) 30%, transparent),
    linear-gradient(to left, var(--color-surface) 30%, transparent) 100% 0,
    radial-gradient(farthest-side at 0 50%, rgba(0,0,0,.35), transparent),
    radial-gradient(farthest-side at 100% 50%, rgba(0,0,0,.35), transparent) 100% 0;
  background-repeat: no-repeat; background-size: 40px 100%, 40px 100%, 14px 100%, 14px 100%;
  background-attachment: local, local, scroll, scroll; }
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
.lg-tbl tbody tr { height: 32px; }
.lg-tbl td { padding-top: 3px; padding-bottom: 3px; }
.lg-pill { display:inline-flex; align-items:center; gap:4px; height:20px; padding:0 7px; border-radius:999px; font-size:11px; font-weight:650; border:1px solid var(--color-border); background:var(--color-bg-alt); color:var(--color-text-muted); max-width:170px; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; vertical-align:middle; }
.lg-pill.ok { color:var(--ui-ok); border-color:color-mix(in srgb,var(--ui-ok) 45%,transparent); background:color-mix(in srgb,var(--ui-ok) 10%,transparent); }
.lg-pill.warn { color:var(--ui-warn); border-color:color-mix(in srgb,var(--ui-warn) 45%,transparent); background:color-mix(in srgb,var(--ui-warn) 10%,transparent); }
.lg-pill.err { color:var(--ui-err); border-color:color-mix(in srgb,var(--ui-err) 50%,transparent); background:color-mix(in srgb,var(--ui-err) 12%,transparent); }
.lg-pill.cache { color:var(--ui-info); border-color:color-mix(in srgb,var(--ui-info) 40%,transparent); }
.lg-pill.saved { color:var(--color-primary); border-color:color-mix(in srgb,var(--color-primary) 40%,transparent); }
.lg-prov-dot { width:7px; height:7px; border-radius:999px; flex:0 0 auto; }
.lg-lat-fast { color:var(--ui-ok); } .lg-lat-mid { color:var(--ui-warn); } .lg-lat-slow { color:var(--ui-err); font-weight:600; }
.lg-dtabs { display:flex; gap:2px; flex-wrap:wrap; border-bottom:1px solid var(--color-border); margin-bottom:var(--sp-3); }
.lg-dtabs [role="tab"] { appearance:none; background:none; border:0; border-bottom:2px solid transparent; color:var(--color-text-muted); font:inherit; font-size:var(--fs-2); font-weight:600; padding:6px 10px; cursor:pointer; min-height:32px; }
.lg-dtabs [role="tab"][aria-selected="true"] { color:var(--color-primary); border-bottom-color:var(--color-primary); }
.lg-related { display:grid; gap:4px; }
.lg-related button { display:flex; gap:8px; align-items:center; text-align:left; background:var(--color-bg-alt); border:1px solid var(--color-border); border-radius:var(--r-1); padding:6px 8px; cursor:pointer; color:inherit; font:inherit; font-size:var(--fs-2); min-width:0; }
.lg-related button:hover { border-color:var(--color-primary); }
.lg-exp-grid { display:grid; grid-template-columns:1fr 1fr; gap:var(--sp-3); }
.lg-exp-cols { display:grid; grid-template-columns:repeat(auto-fill,minmax(min(130px,100%),1fr)); gap:4px; }
@media(max-width:640px){.lg-exp-grid{grid-template-columns:1fr}}
.lg-foot { display: flex; flex-wrap: wrap; gap: var(--sp-2); padding: 6px var(--sp-4); border-top: 1px solid var(--table-cell-border); font-size: var(--fs-1); color: var(--color-text-muted); font-variant-numeric: tabular-nums; }
.lg-foot .sp { margin-left: auto; }
.lg-state { padding: var(--sp-4); }
.lg-filters { display: flex; flex-direction: column; gap: var(--sp-3); }
.lg-filters .ui-search { min-width: 0; width: 100%; }
.lg-facet-grid { display: grid; grid-template-columns: 1fr 1fr; gap: var(--sp-3) var(--sp-4); }
.lg-facet-search { width: 100%; min-height: 28px; padding: 2px 8px; font-size: var(--fs-2); margin-bottom: var(--sp-2); }
.lg-facet h3 { margin: 0 0 var(--sp-2); font-size: 11px; letter-spacing: .08em; text-transform: uppercase; color: var(--color-text-muted); font-weight: 650; }
.lg-facet-list { display: flex; flex-direction: column; gap: 1px; max-height: 168px; overflow: auto; }
.lg-check { display: flex; align-items: center; gap: 7px; padding: 3px 4px; border-radius: 4px; font-size: var(--fs-2); cursor: pointer; min-height: 24px; }
.lg-check:hover { background: var(--table-row-hover); }
.lg-check .lbl { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.lg-check .n { margin-left: auto; color: var(--color-text-muted); font-variant-numeric: tabular-nums; font-size: var(--fs-1); }
.lg-filters-foot { display: flex; align-items: center; gap: var(--sp-2); border-top: 1px solid var(--table-cell-border); padding-top: var(--sp-3); }
.obs-sec-h { display: flex; align-items: center; gap: 6px; font-size: 11px; letter-spacing: .1em; text-transform: uppercase; color: var(--color-text-muted); margin-top: var(--sp-4); }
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
  .lg-tbl .model { max-width: 42vw; }
  .lg-tbl { min-width: 0; }
  .lg-tbl td, .lg-tbl th { padding-left: 6px; padding-right: 6px; }
  .lg-table-wrap { max-height: 58vh; }
  .lg-facet-grid { grid-template-columns: 1fr; }
  /* anchor the filter popover to the toolbar, not the button: right-aligned
     to a left-side button it hung off the left edge of the viewport */
  .lg-filter-wrap { position: static; }
  .lg-filter-wrap .ui-popover { left: 0; right: 0; width: auto; }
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
.ua-section .s-err { color:var(--ui-err); }
@media (max-width:760px){ .ua-tabs [role="tab"]{ padding:8px; font-size:var(--fs-2);} }

/* ── usage: KPI + chart + table ─────────────────────────────────────────── */
.ua-kpis { display: grid; grid-template-columns: repeat(6, minmax(0, 1fr)); gap: var(--sp-2); }
.ua-kpi { padding: var(--sp-3); display: flex; flex-direction: column; gap: 2px; min-width: 0; }
.ua-kpi-lbl { font-size: 11px; letter-spacing: .1em; text-transform: uppercase; color: var(--color-text-muted); white-space: nowrap; }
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
.ua-heat > span { width: 12px; height: 12px; }
.ua-heat .ua-heat-cell { display: block; border: 1px solid var(--table-cell-border); border-radius: 3px; background: var(--color-bg-alt); }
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
.ua-last { white-space: nowrap; font-variant-numeric: tabular-nums; }
.ua-last small { display: block; color: var(--color-text-muted); font-size: var(--fs-1); }
@media (max-width: 560px) { .ua-week .wn { display: none; } }
.ua-err-num { color: var(--ui-err); font-weight: 600; }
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
  /* Log rows show local time with the date: a bare UTC clock reads hours
     off for most users and hides which day a row belongs to. */
  const localParts = (ms) => { const d = new Date(N(ms)); return {
    y: d.getFullYear(), mo: pad2(d.getMonth() + 1), da: pad2(d.getDate()),
    h: pad2(d.getHours()), mi: pad2(d.getMinutes()), s: pad2(d.getSeconds()) }; };
  const localClockOf = (ms) => { const p = localParts(ms);
    return p.mo + '-' + p.da + ' ' + p.h + ':' + p.mi + ':' + p.s; };
  const localStampOf = (ms) => { const p = localParts(ms);
    const off = -new Date(N(ms)).getTimezoneOffset();
    const sign = off < 0 ? '-' : '+', a = Math.abs(off);
    return p.y + '-' + p.mo + '-' + p.da + ' ' + p.h + ':' + p.mi + ':' + p.s +
      ' (UTC' + sign + pad2(Math.floor(a / 60)) + ':' + pad2(a % 60) + ')'; };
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
        toast('copied', true);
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
        toast(ok ? 'copied' : 'copy failed', ok);
      } catch (e2) {
        toast('copy failed', false);
      }
    }
  }

  /* ══════════════════════════════ LOGS ══════════════════════════════════
   * Preact + htm (slice 4), mounted from this already-embedded classic file
   * via dynamic import — no new page file, so no dashboard.rs embed trap.
   * Table-first: full-width table, filters in a popover, detail in the kit
   * drawer, OK/ERR counters inline. Search/filters/facets/pagination are
   * server-side: one page per fetch, facet
   * counts and totals over the whole matched set. Column sort is within
   * the loaded page only (the endpoint is newest-first, no sort param).
   * Export via GET /v1/logs/export with the same filters. */

  // Backend-owned dashboard preferences (settings.ui), loaded at mount.
  let LOG_PAGE = 100;
  let SHOW_TOKEN_BREAKDOWN = true;
  const WINDOW_MS = { '15m': 9e5, '1h': 36e5, '24h': 864e5 };
  // routing_info (when present) names who actually served; the flat
  // provider/is_fallback log fields are the same truth older rows carry.
  const providerOf = (r) => (r.routing_info && r.routing_info.provider)
    || r.provider || '(unrouted)';
  const fallbackOf = (r) => {
    const v = r.is_fallback != null ? r.is_fallback
      : (r.routing_info ? r.routing_info.is_fallback : null);
    return typeof v === 'boolean' ? v : null;
  };
  const modelOf = (r) => r.routed_model || r.model || '(none)';
  const comboOf = (r) => r.combo || '(none)';
  const requesterOf = (r) => r.requester || '(no key)';
  const accountOf = (r) => r.account || '(none)';
  const endpointOf = (r) => r.endpoint || '(unknown)';
  /* Legacy rows carry raw resource ids in endpoint/model labels;
     facet grouping uses the templated label (mirrors the server's
     route_label/model_label) so ids do not mint one group each. */
  const routeLabel = (s) => {
    const v = String(s || '');
    const prefix = v.startsWith('/v1/') ? '/v1/' : '';
    const parts = v.slice(prefix.length).split('/');
    const [res, id, suffix] = parts;
    if (!['batches', 'files', 'videos', 'uploads'].includes(res) || !id) return v;
    /* Only videos/generations is a literal route; a files/batches/
       uploads id that happens to read "generations" still templates. */
    if (res === 'videos' && id === 'generations') return v;
    const keep = parts.length === 3 &&
      ['content', 'cancel', 'parts', 'complete'].includes(suffix) ? '/' + suffix : '';
    return prefix + res + '/{id}' + keep;
  };
  const modelLabel = (s) => {
    const v = String(s || '');
    const i = v.indexOf('/');
    return i < 0 ? v : v.slice(0, i + 1) + routeLabel(v.slice(i + 1));
  };
  const maskIp = (ip) => {
    const s = String(ip || '');
    if (!s) return '—';
    if (s.includes(':')) return s.split(':').slice(0, 2).join(':') + ':…';
    const parts = s.split('.');
    return parts.length === 4 ? parts.slice(0, 3).join('.') + '.*' : s;
  };
  const provHue = (name) => { let h = 0; const s = String(name || '');
    for (let i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) % 360; return h; };
  const keyOf = (r) => (r.id != null && r.id !== '' ? 'id:' + r.id
    : [N(r.ts_ms), modelOf(r), N(r.status), providerOf(r), accountOf(r),
       requesterOf(r), N(r.latency_ms)].join('|'));

  async function mountLogs(host) {
    const uiPrefs = window.__backendUi
      ? await window.__backendUi.load().catch(() => null) : null;
    if (uiPrefs) {
      LOG_PAGE = [25, 50, 100, 200].includes(Number(uiPrefs.log_page_size))
        ? Number(uiPrefs.log_page_size) : 100;
      SHOW_TOKEN_BREAKDOWN = uiPrefs.show_token_breakdown !== false;
    }
    const kit = await import('../ui/kit.js');
    const { render } = await import('preact');
    const {
      html, useState, useEffect, useRef,
      PageHeader, Toolbar, Search, Segmented, Popover, Button, IconButton,
      Badge, Empty, ErrorBox, Skeleton, Drawer, Icon, Pager,
      fmtCompact, fmtExact,
    } = kit;

    const COLS = [
      { key: 'ts', label: 'Time (local)', sortable: true },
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
    ].filter((c) => SHOW_TOKEN_BREAKDOWN || !['in', 'out', 'cache'].includes(c.key));
    const sortVal = (r, k) => ({
      ts: N(r.ts_ms), status: N(r.status), model: modelOf(r), provider: providerOf(r),
      combo: comboOf(r), requester: requesterOf(r), account: accountOf(r),
      endpoint: endpointOf(r), in: N(r.prompt_tokens), out: N(r.completion_tokens),
      cache: N(r.cache_read_tokens), saved: N(r.tokens_saved), latency: N(r.latency_ms),
    }[k]);

    function LogsApp() {
      const [rows, setRows] = useState([]);
      const [meta, setMeta] = useState(null); // #138 page meta; null until first load
      const [loadedAt, setLoadedAt] = useState(0);
      const [loading, setLoading] = useState(true);
      const [error, setError] = useState(null);
      const [live, setLive] = useState(false);
      const [pending, setPending] = useState(false);
      const [qInput, setQInput] = useState('');
      const [q, setQ] = useState('');
      const [seg, setSeg] = useState('all');
      const [win, setWin] = useState('all');
      const [filters, setFilters] = useState({ status: [], provider: [], combo: [], model: [],
        requester: [], account: [], endpoint: [], streamOnly: false });
      const [filtersOpen, setFiltersOpen] = useState(false);
      /* Per-dimension facet search text; only one dimension searches at a
         time (facet_dim scopes the server search to that dimension). */
      const [facetInputs, setFacetInputs] = useState({ provider: '', combo: '',
        model: '', account: '', requester: '', endpoint: '' });
      const [facetSearch, setFacetSearch] = useState({ group: '', q: '' });
      const [sort, setSort] = useState({ key: 'ts', dir: 'desc' });
      const [page, setPage] = useState(0);
      /* Cursor stack: cursors[i] is the cursor that fetches page i
         (cursors[0] is null — the first page needs none). Next pushes the
         response's next_cursor; Previous reuses the stack. A gateway
         without cursor fields falls back to offset (see goPage/fetch). */
      const [cursors, setCursors] = useState([null]);
      const [nonce, setNonce] = useState(0);
      const [sel, setSel] = useState(null);
      const [exportOpen, setExportOpen] = useState(false);
      const [detailTab, setDetailTab] = useState('overview');
      const [exp, setExp] = useState({ format:'csv', days:'7', limit:'1000',
        provider:'', model:'', combo:'', cls:'', errors:false, stream:false,
        cols:['ts_ms','model','routed_model','provider','is_fallback','combo','status','latency_ms',
          'prompt_tokens','completion_tokens','cache_read_tokens','tokens_saved','stream'] });
      const seqRef = useRef(0);
      const failRef = useRef(0);
      const wrapRef = useRef(null);
      const stateRef = useRef({});
      const facetCount = filters.status.length + filters.provider.length +
        filters.combo.length + filters.model.length + filters.requester.length +
        filters.account.length + filters.endpoint.length + (filters.streamOnly ? 1 : 0);
      const filtersActive = facetCount > 0 || !!q.trim() || seg !== 'all' || win !== 'all';
      /* Live tail only auto-refreshes the unfiltered first page; anywhere
         else it pauses (labelled) instead of fighting pagination/filters. */
      const liveEligible = page === 0 && !filtersActive;
      stateRef.current = { live, liveEligible };
      /* UI group -> backend facet dimension / filter parameter names. */
      const FACET_KEY = { status: 'status_class', provider: 'provider',
        combo: 'combo', endpoint: 'endpoint', model: 'model',
        account: 'account', requester: 'api_key' };
      /* Every filter change returns to the first page and drops the
         cursor stack — cursors are only valid for the matched set and
         ordering they were minted under. */
      const resetPage = () => { setPage(0); setCursors([null]); };

      /* One query builder for the page fetch and the export, so both
         describe the same matched set. Absent-value buckets ((unrouted) /
         (none) / (unknown)) are sent as-is: the server matches them
         against rows with no value recorded. */
      const filterParams = () => {
        const p = new URLSearchParams();
        if (q.trim()) p.set('q', q.trim());
        if (filters.provider.length) p.set('provider', filters.provider.join(','));
        if (filters.combo.length) p.set('combo', filters.combo.join(','));
        if (filters.endpoint.length) p.set('endpoint', filters.endpoint.join(','));
        if (filters.account.length) p.set('account', filters.account.join(','));
        if (filters.requester.length) p.set('api_key', filters.requester.join(','));
        if (filters.model.length) p.set('model_exact', filters.model.join(','));
        let classes = filters.status.map((v) => v.replace('xx', ''));
        if (seg === 'success') {
          classes = classes.length ? classes.filter((c) => c === '2' || c === '3') : ['2', '3'];
          if (!classes.length) classes = ['9']; // success ∩ 4xx/5xx facet = empty set
        }
        if (classes.length) p.set('class', classes.join(','));
        if (seg === 'errors') p.set('errors', '1');
        if (filters.streamOnly) p.set('stream', 'true');
        if (win !== 'all') p.set('since_ms', String(Date.now() - WINDOW_MS[win]));
        return p;
      };

      useEffect(() => {
        const seq = ++seqRef.current;
        setLoading(true);
        const p = filterParams();
        p.set('limit', String(LOG_PAGE));
        const cursor = cursors[page] || null;
        if (cursor) p.set('cursor', cursor);
        else if (page > 0) p.set('offset', String(page * LOG_PAGE)); // older gateway, no cursors
        if (facetSearch.q) {
          p.set('facet_q', facetSearch.q);
          p.set('facet_dim', FACET_KEY[facetSearch.group]);
          p.set('facet_limit', '50');
        }
        (() => { const url = '/v1/logs?' + p.toString();
          /* Bypass the 10s client GET cache so Live/Refresh are real.
             (api()'s {cache:false} leaks into fetch() as an invalid
             RequestCache in app.js — shared-file ask; evict + no-store
             achieves the same from this file.) */
          if (window.__apiCache) window.__apiCache.delete(url);
          return api(url, { cache: 'no-store' }); })().then((res) => {
          if (seq !== seqRef.current) return;
          const o = (res && typeof res === 'object') ? res : {};
          if (typeof o.error === 'string' && o.error) {
            failRef.current += 1;
            setError(o.error);
            setPending(false);
            return;
          }
          const logs = Array.isArray(o.logs) ? o.logs : [];
          if (typeof o.total === 'number' && o.facets) {
            setMeta({ server: true, total: o.total, returned: o.returned ?? logs.length,
              offset: o.offset ?? page * LOG_PAGE, hasMore: !!o.has_more,
              cursorMode: 'next_cursor' in o || 'cursor' in o,
              nextCursor: o.next_cursor ?? null,
              nextOffset: o.next_offset ?? null, facets: o.facets,
              scanned: o.scanned, ringEntries: o.ring_entries,
              ringCapacity: o.ring_capacity, scanTruncated: !!o.scan_truncated,
              durableTotal: o.durable_total ?? null, ringMatched: o.ring_matched ?? null,
              durableAvailable: o.durable_available, source: o.source || null });
          } else {
            setMeta({ server: false, total: logs.length, returned: logs.length,
              offset: 0, hasMore: false, cursorMode: false, nextCursor: null,
              nextOffset: null, facets: null,
              scanned: logs.length, ringEntries: null, ringCapacity: null,
              scanTruncated: false });
          }
          setRows(logs.slice().sort((a, b) => N(b.ts_ms) - N(a.ts_ms)));
          setLoadedAt(Date.now());
          failRef.current = 0;
          setError(null);
          setPending(false);
        }).catch((e) => {
          if (seq !== seqRef.current) return;
          const msg = (e && e.message) || 'request failed';
          if (cursor && /invalid cursor/i.test(msg)) {
            resetPage();
            if (typeof toast === 'function') {
              toast('That page link expired — back to the first page', false);
            }
            return;
          }
          failRef.current += 1;
          setError(msg);
        }).finally(() => {
          if (seq === seqRef.current) setLoading(false);
        });
      }, [q, seg, win, filters, page, cursors, facetSearch, nonce]);
      const load = () => setNonce((n) => n + 1);
      /* Debounce search; every filter change returns to the first page. */
      useEffect(() => {
        const t = setTimeout(() => { resetPage(); setQ(qInput); }, 350);
        return () => clearTimeout(t);
      }, [qInput]);
      /* Debounce facet search: typing refetches with facet_q+facet_dim so
         values past the top 50 are findable (search runs before the cap). */
      useEffect(() => {
        const entry = Object.entries(facetInputs).find(([, v]) => v.trim());
        const group = entry ? entry[0] : '';
        const qv = entry ? entry[1].trim() : '';
        const t = setTimeout(() => setFacetSearch((prev) =>
          prev.group === group && prev.q === qv ? prev : { group, q: qv }), 300);
        return () => clearTimeout(t);
      }, [facetInputs]);
      useEffect(() => {
        if (!live) return undefined;
        let tick = 0;
        const t = setInterval(() => {
          tick += 1;
          const backoff = Math.min(16, 2 ** Math.min(4, failRef.current));
          if (failRef.current && tick % backoff !== 0) return;
          if (!document.contains(host)) { clearInterval(t); return; }
          if (typeof CURRENT_PAGE === 'string' && CURRENT_PAGE !== 'logs') { clearInterval(t); return; }
          if (document.hidden || !stateRef.current.liveEligible) return;
          if (wrapRef.current && wrapRef.current.scrollTop > 40) { setPending(true); return; }
          load();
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

      const server = !!(meta && meta.server);
      const total = meta ? meta.total : 0;
      /* Sort is within the loaded page (server order is newest-first). */
      const shown = rows.slice().sort((a, b) => {
        const va = sortVal(a, sort.key), vb = sortVal(b, sort.key);
        const c = typeof va === 'string' ? va.localeCompare(vb) : va - vb;
        return sort.dir === 'asc' ? c : -c;
      });
      const cursorMode = !!(meta && meta.cursorMode);
      const totalPages = Math.max(1, Math.ceil(total / LOG_PAGE));
      /* has_more is the truth for Next in cursor mode; total only sizes
         the "Page x of y" label. Offset fallback keeps total paging. */
      const pages = cursorMode
        ? (meta.hasMore ? Math.max(totalPages, page + 2) : Math.max(1, page + 1))
        : totalPages;
      const goPage = (n) => {
        if (n === page || n < 0) return;
        if (!cursorMode || n < page) { setPage(Math.min(n, pages - 1)); return; }
        if (n !== page + 1 || !meta.nextCursor) return; // cursors only step forward one page
        setCursors((c) => { const next = c.slice(0, page + 1); next[page + 1] = meta.nextCursor; return next; });
        setPage(page + 1);
      };
      const effPage = Math.min(page, pages - 1);
      const paged = { page: effPage, pages,
        setPage: goPage,
        from: total && shown.length ? effPage * LOG_PAGE + 1 : 0,
        to: Math.min(total, effPage * LOG_PAGE + shown.length), total };
      /* Total shrank under the current page: step back to the last real
         page instead of showing a false empty state. */
      useEffect(() => {
        if (meta && !loading && total > 0 && page > pages - 1) setPage(pages - 1);
      }, [meta, loading, total, page, pages]);
      /* OK/ERR over the matched set. The status-class facet excludes its
         own dimension, so under a status filter it counts rows the filter
         removed — deriving OK from it lied (90 OK shown for 10 errors).
         When status filtering is active the split is known from the
         filter itself; otherwise the facet split is the matched split.
         Backend ask (eris): return matched ok/err totals so mixed class
         selections need no client derivation. */
      const classFacet = server && meta.facets ? (meta.facets.status_class || {}) : null;
      const facetCountFor = (pred) => (classFacet
        ? (classFacet.values || []).filter((v) => pred(String(v.value)))
            .reduce((a, v) => a + N(v.count), 0) : null);
      let okN, errN;
      if (seg === 'errors') { okN = 0; errN = total; }
      else if (seg === 'success') { okN = total; errN = 0; }
      else if (filters.status.length) {
        const sel = new Set(filters.status);
        okN = facetCountFor((v) => sel.has(v) && N(v.charAt(0)) < 4);
        errN = facetCountFor((v) => sel.has(v) && N(v.charAt(0)) >= 4);
        if (okN == null || errN == null) { okN = rows.filter((r) => N(r.status) < 400).length; errN = Math.max(0, total - okN); }
      } else {
        okN = facetCountFor((v) => N(v.charAt(0)) < 4);
        if (okN == null) okN = rows.filter((r) => N(r.status) < 400).length;
        okN = Math.min(okN, total);
        errN = Math.max(0, total - okN);
      }
      const selected = sel ? rows.find((r) => keyOf(r) === sel) : null;

      const facetEntries = (group) => {
        let entries;
        if (server && meta.facets && meta.facets[FACET_KEY[group]]) {
          entries = (meta.facets[FACET_KEY[group]].values || [])
            .map((v) => [String(v.value), N(v.count)]);
        } else {
          const map = new Map();
          if (group === 'status') ['2xx', '3xx', '4xx', '5xx'].forEach((k) => map.set(k, 0));
          for (const r of rows) {
            const k = group === 'status' ? Math.floor(N(r.status) / 100) + 'xx'
              : group === 'provider' ? providerOf(r)
              : group === 'combo' ? comboOf(r)
              : group === 'model' ? modelLabel(modelOf(r))
              : group === 'account' ? accountOf(r)
              : group === 'requester' ? requesterOf(r) : routeLabel(endpointOf(r));
            map.set(k, (map.get(k) || 0) + 1);
          }
          entries = [...map.entries()].sort((a, b) => (b[1] - a[1]) || a[0].localeCompare(b[0]));
        }
        /* Selected values stay visible even when capped out of the top-50
           facet list or absent from the current matched set — except while
           searching this dimension, where only matches belong in the list
           (the server already applied facet_q before the cap). */
        const searching = facetSearch.group === group && !!facetSearch.q;
        for (const v of filters[group]) {
          if (searching && !v.toLowerCase().includes(facetSearch.q.toLowerCase())) continue;
          if (!entries.some(([k]) => k === v)) entries.unshift([v, 0]);
        }
        return entries;
      };
      const facetMeta = (group) => (server && meta.facets ? meta.facets[FACET_KEY[group]] : null);
      const facetDistinct = (group) => { const f = facetMeta(group); return f ? N(f.distinct) : 0; };
      const facetMatched = (group) => { const f = facetMeta(group);
        return f ? N(f.matched != null ? f.matched : f.distinct) : 0; };
      const streamCount = server && meta.facets && meta.facets.stream
        ? N(((meta.facets.stream.values || []).find((v) => v.value === 'true') || {}).count)
        : null;
      const toggleFacet = (group, value, on) => { resetPage(); setFilters((f) => ({
        ...f,
        [group]: on ? [...f[group], value] : f[group].filter((v) => v !== value),
      })); };
      const clearAll = () => {
        setQInput(''); setQ(''); setSeg('all'); setWin('all'); resetPage();
        setFacetInputs({ provider: '', combo: '', model: '', account: '', requester: '', endpoint: '' });
        setFilters({ status: [], provider: [], combo: [], model: [],
          requester: [], account: [], endpoint: [], streamOnly: false });
      };
      const onSort = (key) => setSort((s) => s.key === key
        ? { key, dir: s.dir === 'asc' ? 'desc' : 'asc' }
        : { key, dir: ['model', 'provider', 'combo', 'requester', 'account', 'endpoint'].includes(key) ? 'asc' : 'desc' });

      const openExport = () => {
        /* Initialise from the page every open — stale modal values from a
           previous open must not silently widen/narrow the export. The
           status select must name the page's effective classes exactly:
           Success segment = 2,3 and multi-class facets stay combined
           (previously both showed "Any status" while the export silently
           kept the page class filter). */
        let classes = filters.status.map((v) => v.replace('xx', ''));
        if (seg === 'success') {
          classes = classes.length ? classes.filter((c) => c === '2' || c === '3') : ['2', '3'];
          if (!classes.length) classes = ['9']; // success ∩ 4xx/5xx facet = empty set
        }
        if (seg === 'errors') classes = [];
        setExp((x) => ({ ...x,
          provider: filters.provider.join(','),
          model: filters.model.join(','),
          combo: filters.combo.join(','),
          cls: classes.join(','),
          errors: seg === 'errors',
          stream: filters.streamOnly }));
        setExportOpen(true);
      };
      const doExport = async () => {
        /* Same matched set as the page: start from the live filter params
           (search, endpoint, account, API key, status class, window), then
           let the modal fields override provider/model/combo/class. */
        const p = filterParams();
        p.set('limit', exp.limit || '1000');
        p.set('format', 'json');
        p.set('days', exp.days || '7');
        if (exp.provider.trim()) p.set('provider', exp.provider.trim()); else p.delete('provider');
        if (exp.model.trim()) p.set('model_exact', exp.model.trim()); else p.delete('model_exact');
        if (exp.combo.trim()) p.set('combo', exp.combo.trim()); else p.delete('combo');
        if (exp.cls) p.set('class', exp.cls); else p.delete('class');
        if (exp.errors) p.set('errors', 'true'); else p.delete('errors');
        if (exp.stream) p.set('stream', 'true'); else p.delete('stream');
        if (!exp.cols.length) {
          if (typeof toast === 'function') toast('pick at least one column to export', false);
          return;
        }
        try {
          const ctl = typeof AbortController !== 'undefined' ? new AbortController() : null;
          const timer = ctl ? setTimeout(() => ctl.abort(), 60000) : null;
          const r = await fetch('/v1/logs/export?' + p.toString(), {
            signal: ctl ? ctl.signal : undefined,
          }).finally(() => { if (timer) clearTimeout(timer); });
          if (r.status === 401) throw new Error('session expired — sign in again');
          if (!r.ok) throw new Error('HTTP ' + r.status);
          const rows = await r.json();
          if (!Array.isArray(rows)) {
            throw new Error((rows && rows.error) || 'export returned no rows');
          }
          const cols = exp.cols;
          let text, type;
          if (exp.format === 'json') {
            text = JSON.stringify(rows.map((row) => Object.fromEntries(
              cols.map((c) => [c, row[c] ?? null]))), null, 2);
            type = 'application/json';
          } else {
            const cell = (v) => { let t = v == null ? '' : String(v);
              if (/^[=+\-@\t\r]/.test(t)) t = "'" + t; // spreadsheet formula guard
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
          if (typeof toast === 'function') toast('export downloaded · ' + rows.length + ' rows' +
              (rows.length >= N(exp.limit || 1000)
                ? ' (hit the ' + fmtExact(N(exp.limit || 1000)) +
                  '-row cap — narrow the range or filters for the rest)' : ''));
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

      const BUCKETS = ['(unrouted)', '(none)', '(unknown)', '(no key)'];
      const facetGroup = (group, label) => {
        const entries = facetEntries(group);
        const distinct = facetDistinct(group);
        const matched = facetMatched(group);
        const searching = facetSearch.group === group && !!facetSearch.q;
        const f = facetMeta(group);
        const shownCount = f && Array.isArray(f.values) ? f.values.length : entries.length;
        return html`
        <div class="lg-facet">
          <h3>${label}</h3>
          ${group !== 'status' ? html`<input type="search" class="ui-input lg-facet-search"
            aria-label=${'Search ' + label.toLowerCase() + ' values'}
            placeholder=${'Search ' + label.toLowerCase() + '…'}
            value=${facetInputs[group] || ''} spellcheck="false"
            onInput=${(e) => { const v = e.currentTarget.value;
              setFacetInputs({ provider: '', combo: '', model: '', account: '',
                requester: '', endpoint: '', [group]: v }); }} />` : null}
          <div class="lg-facet-list">
            ${entries.length
              ? entries.map(([k, n]) => {
                  const bucket = BUCKETS.includes(k);
                  return html`
                <label class="lg-check" key=${k}
                  title=${bucket ? 'Rows with no ' + label.toLowerCase() + ' recorded' : k}>
                  <input type="checkbox" checked=${filters[group].includes(k)}
                    disabled=${n === 0 && !filters[group].includes(k)}
                    onChange=${(e) => toggleFacet(group, k, e.currentTarget.checked)} />
                  <span class="lbl" title=${k}>${k}</span>
                  <span class="n">${fmtExact(n)}</span>
                </label>`; })
              : html`<span class="obs-note">${searching
                  ? 'no ' + label.toLowerCase() + ' values match “' + facetSearch.q + '”'
                  : 'no values'}</span>`}
            ${searching && matched > shownCount
              ? html`<span class="lg-facet-note">showing ${fmtExact(shownCount)} of ${fmtExact(matched)} matching values — narrow the search</span>`
              : !searching && distinct > shownCount && shownCount > 0
                ? html`<span class="lg-facet-note">top ${fmtExact(shownCount)} of ${fmtExact(distinct)} values — search to find the rest</span>`
                : null}
          </div>
        </div>`;
      };

      /* Quick filters: the values people reach for most, inline as toggle
         chips instead of buried in the Filters popover (which keeps the
         full searchable lists + endpoint). Top values by count; selected
         values always stay visible. */
      const quickGroup = (group, label, cap) => {
        /* While this dimension is being searched in the popover its facet
           list is the search results, not the top values — quick chips
           then show only the selected values rather than lying. */
        const searching = facetSearch.group === group && !!facetSearch.q;
        const all = facetEntries(group)
          .filter(([k]) => !BUCKETS.includes(k) && (!searching || filters[group].includes(k)));
        const shownQ = all.slice(0, cap);
        for (const v of filters[group]) {
          if (!shownQ.some(([k]) => k === v)) {
            shownQ.push(all.find(([k]) => k === v) || [v, 0]);
          }
        }
        if (!shownQ.length) return null;
        const more = Math.max(0, facetDistinct(group) - shownQ.length,
          all.length - shownQ.length);
        return html`<span class="lg-qgroup" role="group" aria-label=${label + ' quick filter'}>
          <span class="lg-qlabel">${label}</span>
          ${shownQ.map(([k, n]) => html`
            <button type="button" class="lg-qchip" key=${k} title=${k}
              aria-pressed=${String(filters[group].includes(k))}
              disabled=${n === 0 && !filters[group].includes(k)}
              onClick=${() => toggleFacet(group, k, !filters[group].includes(k))}>
              <span class="lbl">${k}</span><span class="n">${fmtExact(n)}</span>
            </button>`)}
          ${more > 0 ? html`<button type="button" class="lg-qmore"
            onClick=${() => setFiltersOpen(true)}>+${fmtExact(more)} more</button>` : null}
        </span>`;
      };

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
        const stats = latStats(rows);
        const max = Math.max(stats.max, lat, 1);
        const rank = stats.n > 1
          ? Math.round((stats.sorted.filter((v) => v <= lat).length / stats.n) * 100) : 50;
        const ratio = stats.p50 ? lat / stats.p50 : 0;
        const tps = lat > 0 && N(r.completion_tokens)
          ? Math.round(N(r.completion_tokens) / (lat / 1000)) : 0;
        const pos = (v) => Math.max(0, Math.min(100, (N(v) / max) * 100)).toFixed(1) + '%';
        const req = { ts: stampOf(r.ts_ms), model: r.model };
        if (r.id != null) req.id = r.id;
        if (r.api_key_id != null) req.api_key_id = r.api_key_id;
        if (r.combo) req.combo = r.combo;
        if (r.endpoint) req.endpoint = r.endpoint;
        req.stream = !!r.stream;
        if (r.requester) req.requester = r.requester;
        if (r.client_ip) req.client_ip = maskIp(r.client_ip);
        if (r.reasoning_effort) req.reasoning_effort = r.reasoning_effort;
        const res = { status: st, latency_ms: lat };
        if (providerOf(r) !== '(unrouted)') res.provider = providerOf(r);
        if (fallbackOf(r) != null) res.is_fallback = fallbackOf(r);
        if (r.routing_info) res.routing_info = r.routing_info;
        if (r.routed_model) res.routed_model = r.routed_model;
        if (r.account) res.account = r.account;
        res.usage = {
          prompt_tokens: N(r.prompt_tokens), completion_tokens: N(r.completion_tokens),
          cache_read_tokens: N(r.cache_read_tokens), cache_write_tokens: N(r.cache_write_tokens),
          reasoning_tokens: N(r.reasoning_tokens),
        };
        if (N(r.tokens_saved)) res.tokens_saved = N(r.tokens_saved);
        if (r.selection_reason) res.selection_reason = r.selection_reason;
        if (r.neurons != null) res.neurons = r.neurons;
        if (r.compressed) res.compressed = true;
        const kv = (label, value) => html`<span>${label}</span><b>${value}</b>`;
        const related = rows.filter((x) => keyOf(x) !== keyOf(r) &&
          (modelOf(x) === modelOf(r) || providerOf(x) === providerOf(r) ||
           (r.requester && x.requester === r.requester))).slice(0, 12);
        const tabs = [['overview','Overview'],
          ['payload','Payload'],['related','Related (' + related.length + ')']];
        const onDetailTabKey = (e, k) => {
          const ids = tabs.map(([id]) => id);
          const i = ids.indexOf(k);
          let next = null;
          if (e.key === 'ArrowRight') next = ids[(i + 1) % ids.length];
          else if (e.key === 'ArrowLeft') next = ids[(i - 1 + ids.length) % ids.length];
          else if (e.key === 'Home') next = ids[0];
          else if (e.key === 'End') next = ids[ids.length - 1];
          if (!next) return;
          e.preventDefault();
          setDetailTab(next);
          requestAnimationFrame(() => {
            const el = document.getElementById('lg-dtab-' + next);
            if (el) el.focus();
          });
        };
        const tabBar = html`<div class="lg-dtabs" role="tablist" aria-label="Request detail sections">
          ${tabs.map(([k,label]) => html`<button type="button" role="tab" key=${k} id=${'lg-dtab-' + k}
            aria-selected=${String(detailTab === k)} aria-controls="lg-dpanel"
            tabindex=${detailTab === k ? '0' : '-1'}
            onClick=${() => setDetailTab(k)} onKeyDown=${(e) => onDetailTabKey(e, k)}>${label}</button>`)}
        </div>`;
        const panel = (content) => html`<div role="tabpanel" id="lg-dpanel" tabindex="0"
          aria-labelledby=${'lg-dtab-' + detailTab}>${content}</div>`;
        if (detailTab === 'payload') return html`${tabBar}${panel(html`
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
          <div class="lg-drawer-actions">
            <${Button} icon="content_copy"
              onClick=${() => copyText(JSON.stringify({ request: req, response: res }, null, 2))}>
              Copy as JSON</${Button}>
          </div>`)})}`;
        if (detailTab === 'related') return html`${tabBar}${panel(html`
          ${related.length ? html`<div class="lg-related">${related.map((x) => html`
            <button type="button" key=${keyOf(x)} onClick=${() => { setSel(keyOf(x)); setDetailTab('overview'); }}>
              <span class=${'lg-pill ' + chipCls(N(x.status))}>${N(x.status)}</span>
              <span class="ui-mono">${localClockOf(x.ts_ms)}</span>
              <span class="lg-pill"><span class="lg-prov-dot" style=${'background:hsl(' + provHue(providerOf(x)) + ' 55% 62%)'}></span>${providerOf(x)}</span>
              <span style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap">${modelOf(x)}</span>
              <span class="ui-spacer"></span><span>${nMs(x.latency_ms)}</span>
            </button>`)}</div>`
          : html`<div class="obs-note">No related requests on this page — same model, provider or API key.</div>`}`)}`;
        return html`${tabBar}${panel(html`
          <div class="obs-kv">
            ${kv('Status', html`<span class=${'lg-pill ' + chipCls(st)}>${st} ${STATUS_TEXT[st] || ''}</span>`)}
            ${kv('When', localStampOf(r.ts_ms) + ' · ' + agoOf(r.ts_ms))}
            ${kv('Endpoint', r.endpoint || '—')}
            ${kv('Model asked', r.model || '—')}
            ${r.routed_model && r.routed_model !== r.model ? kv('Served as', r.routed_model) : null}
            ${kv('Served by provider', providerOf(r))}
            ${kv('Fallback', fallbackOf(r) == null ? 'not recorded'
              : fallbackOf(r) ? 'yes — a later candidate served after an earlier one failed or was skipped'
              : 'no — first candidate served')}
            ${kv('Account', r.account || '—')}
            ${kv('Combo', r.combo || '—')}
            ${kv('API key', r.requester || 'no key recorded for this request')}
            ${r.id != null ? kv('Request id', String(r.id)) : null}
            ${r.api_key_id != null ? kv('API key id', String(r.api_key_id)) : null}
            ${r.selection_reason ? kv('Why this account', String(r.selection_reason)) : null}
            ${r.neurons != null ? kv('Neurons', fmtExact(r.neurons)) : null}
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
          <div class="obs-note" style="margin-top:var(--sp-3)">Message bodies are not stored.</div>
          <div class="obs-sec-h">Timing <span class="obs-note">across ${fmtExact(stats.n)} requests on this page</span></div>
          <div class="obs-kv">
            ${kv('Total latency', nMs(lat))}
            ${kv('Against p50', ratio ? `${ratio.toFixed(1)}× (${nMs(stats.p50)})` : '—')}
            ${kv('Completion rate', tps ? fmtExact(tps) + ' tok/s' : '—')}
            ${kv('Rank', `${rank}th percentile of ${fmtExact(stats.n)} on this page`)}
          </div>
          <div class="obs-rank" title=${`p50 ${nMs(stats.p50)} · p95 ${nMs(stats.p95)}`}>
            <i style=${`left:${pos(stats.p50)}`}></i><i style=${`left:${pos(stats.p95)}`}></i>
            <u style=${`left:${pos(lat)}`}></u>
          </div>
          <div class="obs-tick"><span>0</span><span>p50 ${Math.round(stats.p50)} ms</span>
            <span>p95 ${Math.round(stats.p95)} ms</span><span>${Math.round(max)} ms</span></div>
          <div class="lg-drawer-actions">
            <${Button} variant="ghost" icon="filter_alt"
              onClick=${() => { resetPage(); setFilters((f) => ({ ...f, provider: [providerOf(r)] })); setSel(null); }}>
              Filter to provider</${Button}>
            <${Button} variant="ghost" icon="filter_alt"
              onClick=${() => { resetPage(); setFilters((f) => ({ ...f, model: [modelLabel(modelOf(r))] })); setSel(null); }}>
              Filter to model</${Button}>
            <${Button} variant="ghost" icon="key"
              onClick=${() => { resetPage(); setFilters((f) => ({ ...f, requester: [requesterOf(r)] })); setSel(null); }}>
              Filter to API key</${Button}>
            <${Button} variant="ghost" icon="account_circle"
              onClick=${() => { resetPage(); setFilters((f) => ({ ...f, account: [accountOf(r)] })); setSel(null); }}>
              Filter to account</${Button}>
          </div>`)})}`;
      })() : null;

      return html`
        <div class="ui-page lg" id="lg-page">
          <${PageHeader} title="Logs"
            actions=${html`
              <button type="button" class=${'ui-btn lg-live'} aria-pressed=${String(live)}
                title="Auto-refresh the unfiltered first page every 3s; pauses while filters or paging are active"
                onClick=${() => setLive((v) => !v)}>
                <span class="lg-live-dot"></span>Live
              </button>
              ${live && !liveEligible
                ? html`<span class="lg-live-paused" role="status">live paused — filters/page active</span>` : null}
              <${Button} icon="refresh" onClick=${load}>Refresh</${Button}>`} />
          <div class="ui-card lg-card">
            <${Toolbar} label="Log filters" wrap>
              <${Search} id="lg-q" label="Search requests" value=${qInput} onInput=${setQInput}
                placeholder="Model, provider, API key, account, endpoint…  ( / )" />
              <${Segmented} label="Status" value=${seg} onChange=${(v) => { resetPage(); setSeg(v); }} options=${[
                { value: 'all', label: 'All' },
                { value: 'errors', label: 'Errors' },
                { value: 'success', label: 'Success' },
              ]} />
              <${Segmented} label="Time window" value=${win} onChange=${(v) => { resetPage(); setWin(v); }} options=${[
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
                    <div class="lg-facet-grid">
                      ${facetGroup('status', 'Status')}
                      ${facetGroup('provider', 'Provider')}
                      ${facetGroup('model', 'Model')}
                      ${facetGroup('account', 'Account')}
                      ${facetGroup('requester', 'API key')}
                      ${facetGroup('combo', 'Combo')}
                      ${facetGroup('endpoint', 'Endpoint')}
                    </div>
                    <label class="lg-check">
                      <input type="checkbox" checked=${filters.streamOnly}
                        onChange=${(e) => { resetPage(); setFilters((f) => ({ ...f, streamOnly: e.currentTarget.checked })); }} />
                      <span class="lbl">Stream only</span>
                      ${streamCount != null ? html`<span class="n">${fmtExact(streamCount)}</span>` : null}
                    </label>
                    <div class="lg-filters-foot">
                      <span class="ui-spacer"></span>
                      <${Button} variant="ghost" sm onClick=${clearAll}>Clear all</${Button}>
                      <${Button} variant="primary" sm onClick=${() => setFiltersOpen(false)}>Done</${Button}>
                    </div>
                  </div>
                </${Popover}>
              </span>
              <span class="ui-spacer"></span>
              <span class="lg-counters ui-small ui-muted" aria-live="polite">
                ${error && !meta ? 'unavailable'
                  : loading && !meta ? 'loading…'
                  : html`${fmtExact(total)} matching · <span class="ok">${fmtExact(okN)} OK</span> · <span class="err">${fmtExact(errN)} ERR</span>${loading ? ' · updating…' : ''}`}
              </span>
              <${Button} variant="primary" icon="download" onClick=${openExport}>Export</${Button}>
            </${Toolbar}>
            <div class="lg-quick" aria-label="Quick filters">
              ${quickGroup('status', 'Status', 4)}
              ${quickGroup('provider', 'Provider', 6)}
              ${quickGroup('combo', 'Combo', 4)}
              <span class="lg-qgroup" role="group" aria-label="Stream quick filter">
                <button type="button" class="lg-qchip"
                  aria-pressed=${String(filters.streamOnly)}
                  onClick=${() => { resetPage(); setFilters((f) => ({ ...f, streamOnly: !f.streamOnly })); }}>
                  <span class="lbl">Stream only</span>
                  ${streamCount != null ? html`<span class="n">${fmtExact(streamCount)}</span>` : null}
                </button>
              </span>
            </div>
            ${chips.length ? html`
              <div class="lg-chips" aria-label="Active filters">
                ${chips.map(([group, value]) => html`
                  <span class="lg-chip" key=${group + ':' + value} title=${`${group === 'requester' ? 'api key' : group}: ${value}`}>
                    <span>${group === 'requester' ? 'api key' : group}: ${value}</span>
                    <button type="button" aria-label=${`Remove ${group === 'requester' ? 'api key' : group} filter ${value}`}
                      onClick=${() => group === 'streamOnly'
                        ? (resetPage(), setFilters((f) => ({ ...f, streamOnly: false })))
                        : toggleFacet(group, value, false)}>
                      <${Icon} name="close" />
                    </button>
                  </span>`)}
                <${Button} variant="ghost" sm onClick=${clearAll}>Clear all</${Button}>
              </div>` : null}
            ${pending ? html`
              <button type="button" class="ui-btn lg-new"
                onClick=${() => { if (wrapRef.current) wrapRef.current.scrollTop = 0; setPending(false); load(); }}>
                Live tail paused while scrolled — back to top and resume
              </button>` : null}
            ${error && meta
              ? html`<div class="lg-state" role="alert"><${ErrorBox}
                  message=${'Showing the last loaded rows — refresh failed: ' + error}
                  onRetry=${load} /></div>` : null}
            ${error && !meta
              ? html`<div class="lg-state"><${ErrorBox}
                  message=${'Could not load requests — ' + error}
                  onRetry=${load} /></div>`
              : loading && !meta
                ? html`<div class="lg-state"><${Skeleton} rows=${8} label="Loading requests" /></div>`
                : !shown.length && total > 0
                  ? html`<div class="lg-state"><${Empty} icon="last_page"
                      text="This page is past the end of the matching requests."
                      action=${html`<${Button} variant="ghost"
                        onClick=${() => cursorMode ? resetPage() : setPage(Math.max(0, pages - 1))}>
                        ${cursorMode ? 'Back to first page' : 'Go to last page'}</${Button}>`} /></div>`
                  : !shown.length && filtersActive
                  ? html`<div class="lg-state"><${Empty} icon="filter_alt_off"
                      text="No request matches these filters."
                      action=${html`<${Button} variant="ghost" onClick=${clearAll}>
                        Clear filters</${Button}>`} /></div>`
                  : !shown.length
                    ? html`<div class="lg-state"><${Empty} icon="inbox"
                        text="No requests recorded yet."
                        action=${html`<${Button} variant="ghost" icon="refresh"
                          onClick=${load}>Refresh</${Button}>`} /></div>`
                    : html`
                      <div class="lg-table-wrap" ref=${wrapRef} tabindex="0" role="region"
                        aria-label="Request log, scrollable. Arrow keys move between rows, Enter opens the request detail.">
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
                                  tabindex=${isSel || (i === 0 && !shown.some((x) => keyOf(x) === sel)) ? '0' : '-1'}
                                  onClick=${() => setSel(keyOf(r))}
                                  onKeyDown=${(e) => onRowKey(e, i)}>
                                  <td class="t" title=${localStampOf(r.ts_ms)}>${localClockOf(r.ts_ms)}</td>
                                  <td><span class=${'lg-pill ' + chipCls(st)} title=${STATUS_TEXT[st] || ''}>${st}${st >= 400 && STATUS_TEXT[st] ? ' ' + STATUS_TEXT[st] : ''}</span></td>
                                  <td class="model" title=${modelOf(r)}>
                                    ${modelOf(r)}
                                    ${r.routed_model && r.model && r.routed_model !== r.model
                                      ? html`<small>asked ${r.model}</small>` : null}
                                  </td>
                                  <td class="prov" title=${providerOf(r) + (fallbackOf(r) ? ' (fallback)' : '')}><span class="lg-pill"><span class="lg-prov-dot" style=${'background:hsl(' + provHue(providerOf(r)) + ' 55% 62%)'}></span>${providerOf(r)}</span>${fallbackOf(r) ? html` <span class="lg-pill saved" title="Served by a fallback candidate">fallback</span>` : null}</td>
                                  <td class="lg-combo c-combo" title=${comboOf(r)}>${r.combo ? html`<span class="lg-pill saved">${r.combo}</span>` : '—'}</td>
                                  <td class="lg-key c-key" title=${r.requester ? requesterOf(r) : 'No API key was recorded for this request — it may predate key attribution, or no key was presented'}>${r.requester ? html`<span class="lg-pill">${r.requester}</span>` : html`<span class="ui-muted">no key recorded</span>`}</td>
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
              <span>${total ? fmtExact(paged.from) + '–' + fmtExact(paged.to) + ' of ' + fmtExact(total) + ' matching' : '0 matching'}</span>
              <span>· table scrolls sideways for more columns</span>
              ${server && meta.durableAvailable === false
                ? html`<span>· durable history unavailable — ring only</span>` : null}
              ${server && meta.scanTruncated
                ? html`<span>· ring scan covered the newest ${fmtExact(meta.scanned)} of ${fmtExact(meta.ringEntries)} ring entries; durable history still counted in full</span>` : null}
              ${(sort.key !== 'ts' || sort.dir !== 'desc')
                ? html`<span>· sorted within this page</span>` : null}
              <span class="sp">${loadedAt ? 'updated ' + localClockOf(loadedAt) : ''}</span>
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
                    disabled=${win !== 'all'} title=${win !== 'all'
                      ? 'The page time window already limits this export' : ''}
                    onChange=${(e) => setExp((x) => ({ ...x, days:e.currentTarget.value }))}>
                    <option value="1">Last day</option><option value="7">Last 7 days</option>
                    <option value="30">Last 30 days</option>
                  </select></label>
                ${win !== 'all' ? html`<span class="ui-small ui-muted">
                  Page window (${win}) limits this export; time range is ignored.</span>` : null}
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
                    onChange=${(e) => setExp((x) => ({ ...x, cls:e.currentTarget.value,
                      errors: e.currentTarget.value ? false : x.errors }))}>
                    <option value="">Any status</option><option value="2">2xx success</option>
                    <option value="3">3xx redirects</option>
                    <option value="4">4xx client errors</option><option value="5">5xx server errors</option>
                    ${exp.cls && !['2', '3', '4', '5'].includes(exp.cls)
                      ? html`<option value=${exp.cls}>${exp.cls === '9'
                          ? 'No status matches the page filters'
                          : exp.cls.split(',').map((c) => c + 'xx').join(' + ') + ' (page filter)'}</option>`
                      : null}
                  </select></label>
                <label class="ui-small">Provider
                  <input class="ui-input" aria-label="Export provider filter" value=${exp.provider}
                    placeholder="any provider" spellcheck="false"
                    onInput=${(e) => setExp((x) => ({ ...x, provider:e.currentTarget.value }))} /></label>
                <label class="ui-small">Model (exact, comma-separated)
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
                  onChange=${(e) => setExp((x) => ({ ...x, errors:e.currentTarget.checked,
                    cls: e.currentTarget.checked ? '' : x.cls }))} />
                  <span class="lbl">Errors only</span></label>
                <label class="lg-check"><input type="checkbox" checked=${exp.stream}
                  onChange=${(e) => setExp((x) => ({ ...x, stream:e.currentTarget.checked }))} />
                  <span class="lbl">Streamed only</span></label>
              </div>
              <div>
                <div class="obs-sec-h" style="margin-top:0">Columns</div>
                <div class="lg-exp-cols">
                  ${['id','ts_ms','model','routed_model','provider','is_fallback','combo','account','requester','api_key_id','endpoint',
                     'status','latency_ms','prompt_tokens','completion_tokens','cache_read_tokens',
                     'cache_write_tokens','reasoning_tokens','tokens_saved','compressed','stream',
                     'selection_reason','neurons']
                    .map((c) => html`<label class="lg-check" key=${c}>
                      <input type="checkbox" checked=${exp.cols.includes(c)}
                        onChange=${(e) => setExp((x) => ({ ...x, cols: e.currentTarget.checked
                          ? [...x.cols, c] : x.cols.filter((v) => v !== c) }))} />
                      <span class="lbl ui-mono">${c}</span></label>`)}
                </div>
              </div>
            </div>
          </${Drawer}>
          <${Drawer} open=${!!selected} title="Request detail" onClose=${() => setSel(null)}>
            ${detail}
          </${Drawer}>
        </div>`;
    }

    render(html`<${LogsApp} />`, host);
    (window.__pageCleanups = window.__pageCleanups || []).push(() => render(null, host));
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
          'Could not load the logs page — ' + esc((e && e.message) || e) +
          ' <button type="button" class="ui-btn ghost" onclick="location.reload()">Retry</button></div></div>';
      }
    },
  };


  /* ══════════════════════════════ USAGE ═════════════════════════════════ */

  /* Daily buckets carry requests/tokens only — no per-day errors in the
     analytics aggregate, so there is no errors series to invent. */
  const SERIES = [
    { key: 'requests', label: 'Requests', cls: 's-req', sw: 'req', axis: 'l' },
    { key: 'totalTokens', label: 'Tokens', cls: 's-tok', sw: 'tok', axis: 'r' },
  ];

  const U = {
    data: null, provs: null, stats: null,
    days: [], loading: true, error: null, seq: 0,
    range: 'all', fmt: 'compact', on: { requests: true, totalTokens: true },
    sort: { provider: ['requests', -1], model: ['requests', -1], key: ['requests', -1], error: ['count', -1] },
    /* Rendered-row caps: sorting and share denominators always cover all
       rows; only the DOM is windowed (thousands of provider+model pairs
       at scale made every repaint build a multi-thousand-row table). */
    caps: { provider: 50, model: 50, key: 50, error: 50 },
    tab: 'overview',
    wired: false, resizeT: null,
  };

  /* Window label straight from the analytics response (#137): range is
     server-applied (1 = rolling 24h, 7 = 7 days, all = everything still
     retained), so the label names the returned window/source instead of
     guessing from the selector. */
  function windowLabel() {
    const A = U.data || {};
    const src = A.source || {};
    const range = A.range || (U.range === 'all' ? 'all' : U.range + 'd');
    const span = A.windowStart && A.windowEnd
      ? ` · ${String(A.windowStart).slice(0, 16).replace('T', ' ')} → ${String(A.windowEnd).slice(0, 16).replace('T', ' ')} UTC`
      : '';
    if (range === 'all') {
      return `all retained${src.retentionDays ? ` · ${nInt(src.retentionDays)}d retention` : ''}`;
    }
    const m = /^(\d+)d$/.exec(range);
    const human = range === '1d' || range === '24h' ? 'last 24 hours'
      : m ? 'last ' + m[1] + ' days' : 'range ' + range;
    return human + span;
  }
  const rangeChip = () => {
    const A = U.data || {};
    const range = A.range || (U.range === 'all' ? 'all' : U.range + 'd');
    return range === 'all' ? 'all retained' : range === '1d' ? 'last 24h' : 'last ' + range;
  };

  /* dailyTrend only carries days with traffic; plotting it raw squeezes
     a month-long gap into one step. Zero-fill calendar days (bounded). */
  function zeroFillDays(days) {
    const rows = (days || []).filter((d) => d && d.date)
      .slice().sort((a, b) => String(a.date).localeCompare(String(b.date)));
    if (rows.length < 2) return rows;
    const byDate = new Map(rows.map((d) => [String(d.date), d]));
    const start = Date.parse(rows[0].date + 'T00:00:00Z');
    const end = Date.parse(rows[rows.length - 1].date + 'T00:00:00Z');
    if (!Number.isFinite(start) || !Number.isFinite(end)) return rows;
    const span = Math.round((end - start) / 86400000) + 1;
    if (span > 400 || span <= rows.length) return rows;
    const out = [];
    for (let i = 0; i < span; i++) {
      const date = new Date(start + i * 86400000).toISOString().slice(0, 10);
      out.push(byDate.get(date) || { date, requests: 0, totalTokens: 0,
        promptTokens: 0, completionTokens: 0 });
    }
    return out;
  }

  /* Zero-baseline sparkline: the scale always starts at 0, so a small
     wiggle on a large value does not fill the card. The label carries
     the values a sighted reader gets from the shape (days, latest,
     peak) instead of leaving the SVG silent. */
  function sparkSvg(values, opts) {
    const o = opts || {};
    const w = 100, h = 26, pad = 2;
    const vals = (values || []).map(N);
    const max = Math.max.apply(null, vals.concat([0]));
    const min = Math.min.apply(null, vals.concat([0]));
    const label = (o.label ? o.label + ' sparkline' : 'Sparkline')
      + (vals.length
        ? `: ${vals.length} day${vals.length === 1 ? '' : 's'}, latest ${nInt(vals[vals.length - 1])}, peak ${nInt(max)}, zero baseline`
        : ': no data, zero baseline');
    const y = (v) => max === min ? h - pad
      : h - pad - ((v - min) / (max - min)) * (h - pad * 2);
    const zeroY = y(0).toFixed(1);
    const zeroLine = `<line class="sp-flat" x1="0" y1="${zeroY}" x2="${w}" y2="${zeroY}"></line>`;
    if (vals.length < 2 || max === min) {
      const vY = y(vals.length ? vals[0] : 0).toFixed(1);
      return `<svg class="ua-spark" viewBox="0 0 ${w} ${h}" preserveAspectRatio="none" role="img" aria-label="${esc(label)}" focusable="false">
        ${zeroLine}<line class="sp-line" x1="0" y1="${vY}" x2="${w}" y2="${vY}"></line></svg>`;
    }
    const x = (i) => (i / (vals.length - 1)) * w;
    const pts = vals.map((v, i) => `${x(i).toFixed(1)},${y(v).toFixed(1)}`);
    const area = `M0,${zeroY} L${pts.join(' L')} L${w},${zeroY} Z`;
    return `<svg class="ua-spark" viewBox="0 0 ${w} ${h}" preserveAspectRatio="none" role="img" aria-label="${esc(label)}" focusable="false">
      ${zeroLine}<path class="sp-area" d="${area}"></path>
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
        title: o.title || sub, spark: values ? sparkSvg(values, { label }) : '',
      });
    }
    return `<div class="ui-card ua-kpi${o.err ? ' is-err' : ''}">
      <div class="ua-kpi-lbl">${esc(label)}</div>
      <div class="ua-kpi-val">${esc(value)}</div>
      <div class="ua-kpi-sub" title="${esc(sub)}">${esc(sub)}</div>
      ${values ? sparkSvg(values, { label }) : ''}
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

  function capNote(table, shown, total) {
    if (total <= shown) return '';
    return `<div class="ua-pad ui-small ui-muted" style="display:flex;gap:8px;align-items:center;flex-wrap:wrap">
      <span>showing ${nInt(shown)} of ${nInt(total)} · sort and shares cover all ${nInt(total)}</span>
      <button type="button" class="ui-btn" data-act="more" data-k="${table}">Show more</button></div>`;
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

  function chartSvg(days) {
    const g = chartGeom();
    const { W, H, padL, padR, padT, padB } = g;
    const iw = W - padL - padR, ih = H - padT - padB;
    const pts = days.map((d, i) => ({
      date: d.date,
      requests: N(d.requests),
      totalTokens: N(d.totalTokens),
    }));
    const on = SERIES.filter((s) => U.on[s.key]);
    const leftMax = niceMax(Math.max(1, ...pts.map((p) => Math.max(
      U.on.requests ? p.requests : 0))));
    const rightMax = niceMax(Math.max(1, ...pts.map((p) => (U.on.totalTokens ? p.totalTokens : 0))));
    const x = (i) => padL + (pts.length <= 1 ? iw / 2 : (i * iw) / (pts.length - 1));
    const yl = (v) => padT + ih - (N(v) / leftMax) * ih;
    const yr = (v) => padT + ih - (N(v) / rightMax) * ih;
    const yOf = (s, v) => (s.axis === 'r' ? yr(v) : yl(v));

    /* Only enabled series get an axis: tick labels and axis titles for
       a hidden series are a phantom scale with no line to read. */
    const showLeft = on.some((s) => s.axis === 'l');
    const showRight = on.some((s) => s.axis === 'r');
    const ticks = [0, 0.25, 0.5, 0.75, 1];
    const grid = ticks.map((f) => {
      const y = padT + ih - f * ih;
      return `<line class="gl" x1="${padL}" y1="${y.toFixed(1)}" x2="${W - padR}" y2="${y.toFixed(1)}"></line>
        ${showLeft ? `<text x="${padL - 6}" y="${(y + 3).toFixed(1)}" text-anchor="end">${nCompact(leftMax * f)}</text>` : ''}
        ${showRight ? `<text x="${W - padR + 6}" y="${(y + 3).toFixed(1)}">${nCompact(rightMax * f)}</text>` : ''}`;
    }).join('');

    const pathFor = (s) => pts.map((p, i) => `${i ? 'L' : 'M'}${x(i).toFixed(1)},${yOf(s, p[s.key]).toFixed(1)}`).join(' ');
    const areas = on.filter((s) => s.key === 'requests').map((s) => {
      if (!pts.length) return '';
      const base = padT + ih;
      return `<path class="area" d="M${x(0).toFixed(1)},${base} ${pathFor(s).replace(/^M/, 'L')} L${x(pts.length - 1).toFixed(1)},${base} Z"></path>`;
    }).join('');

    const lines = on.map((s) => `<path class="${s.cls}" d="${pathFor(s)}"></path>`).join('');
    /* Hover dots are 2 DOM nodes per day; past ~400 days they dominate
       the chart DOM for a marker nobody can aim at. The line + readout
       (crosshair) still cover every day. */
    const dots = pts.length > 400 ? [] : on.map((s) => pts.map((p, i) =>
      `<circle class="dot" data-i="${i}" cx="${x(i).toFixed(1)}" cy="${yOf(s, p[s.key]).toFixed(1)}" r="3" fill="${s.sw === 'req' ? 'var(--color-primary)' : s.sw === 'tok' ? 'var(--color-text-muted)' : 'var(--ui-err)'}" visibility="hidden"></circle>`).join('')).join('');

    const xLabs = (() => {
      if (!pts.length) return '';
      const idx = pts.length <= 2 ? pts.map((_, i) => i) : [0, Math.floor((pts.length - 1) / 2), pts.length - 1];
      return idx.map((i) => `<text x="${x(i).toFixed(1)}" y="${H - 10}" text-anchor="${i === 0 ? 'start' : i === pts.length - 1 ? 'end' : 'middle'}">${esc(pts[i].date.slice(5))}</text>`).join('');
    })();

    /* The label states what the eye reads off the chart: per enabled
       series, its axis and scale, total, peak (value + day) and latest
       value. Hidden series are not described. */
    const seriesLabel = (s) => {
      const vals = pts.map((p) => p[s.key]);
      const peak = Math.max.apply(null, vals.concat([0]));
      const peakDay = pts[vals.indexOf(peak)];
      const axisMax = s.axis === 'r' ? rightMax : leftMax;
      return `${s.label} (${s.axis === 'r' ? 'right' : 'left'} axis, 0 to ${nInt(axisMax)}): `
        + `total ${nInt(vals.reduce((a, v) => a + v, 0))}, peak ${nInt(peak)}`
        + `${peakDay ? ' on ' + peakDay.date : ''}, latest ${nInt(vals[vals.length - 1])}`;
    };
    const label = pts.length
      ? `Line chart, ${pts[0].date} to ${pts[pts.length - 1].date}. ${on.map(seriesLabel).join('. ')}`
      : 'Line chart, no data';

    return `<svg class="ua-chart" viewBox="0 0 ${W} ${H}" width="${W}" height="${H}" role="img" aria-label="${esc(label)}">
      ${showLeft ? `<text x="${padL}" y="${padT - 3}" text-anchor="start">requests</text>` : ''}
      ${showRight ? `<text x="${W - padR}" y="${padT - 3}" text-anchor="end">tokens</text>` : ''}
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
        <span class="ui-chip" id="ua-range-chip">${esc(rangeChip())}</span>
        <div class="ua-legend" role="group" aria-label="Series">
          ${SERIES.map((s) => `<button type="button" data-act="series" data-k="${s.key}" aria-pressed="${!!U.on[s.key]}">
            <i class="${s.sw}"></i>${esc(s.label)}${s.axis === 'r' ? ' (right)' : ''}
          </button>`).join('')}
        </div>
      </div>
      <div class="ua-chart-wrap" id="ua-chart-wrap">
        ${chartSvg(U.days)}
        <div class="ua-readout" id="ua-readout"></div>
      </div>
      <div class="ui-card-foot ua-foot">
        <span id="ua-chart-note">${U.days.length} calendar days · ${U.activeDays || 0} with traffic</span>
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
        const rows = SERIES.filter((s) => U.on[s.key]).map((s) => {
        const v = N(day[s.key]);
        return `<div class="row"><i class="${s.sw}"></i><span>${esc(s.label)}</span><span class="v">${nCompact(v)}</span></div>`;
      }).join('');
      readout.innerHTML = `<b>${esc(day.date)}</b>${rows}`;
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
    wrap.innerHTML = chartSvg(U.days) + '<div class="ua-readout" id="ua-readout"></div>';
    const chip = document.getElementById('ua-range-chip');
    if (chip) chip.textContent = rangeChip();
    const note = document.getElementById('ua-chart-note');
    if (note) note.textContent = `${U.days.length} calendar day${U.days.length === 1 ? '' : 's'} · ${U.activeDays || 0} with traffic · ${windowLabel()}`;
    wireChart();
  }

  function providerRows() {
    const circuit = new Map(((U.provs && U.provs.providers) || []).map((p) => [p.provider, p]));
    /* /v1/stats/providers?range= shadows byProvider for the same window and
       carries errors + circuit state, but no lastUsed — merge that back
       from the analytics rows. */
    const analyticsLast = new Map(((U.data && U.data.byProvider) || [])
      .map((p) => [p.provider, msOf(p.lastUsed)]));
    let rows;
    if (U.provs && (U.provs.providers || []).length) {
      rows = U.provs.providers.map((r) => ({
        provider: r.provider, format: r.format, requests: N(r.requests),
        errors: r.errors == null ? null : N(r.errors), avgLatencyMs: N(r.avg_latency_ms),
        promptTokens: N(r.prompt_tokens), completionTokens: N(r.completion_tokens),
        totalTokens: N(r.prompt_tokens) + N(r.completion_tokens),
      }));
    } else {
      rows = ((U.data && U.data.byProvider) || []).map((p) => ({
        provider: p.provider, requests: N(p.requests), errors: null,
        avgLatencyMs: N(p.avgLatencyMs), promptTokens: N(p.promptTokens),
        completionTokens: N(p.completionTokens), totalTokens: N(p.totalTokens),
        lastUsedMs: msOf(p.lastUsed),
      }));
    }
    return rows.map((r) => ({
      ...r,
      lastUsedMs: N(r.lastUsedMs) || analyticsLast.get(r.provider) || 0,
      circuit: circuit.get(r.provider) || null,
    }));
  }

  function providerTable() {
    const rows = sortRows(providerRows(), 'provider');
    if (!rows.length) return `<div class="ui-empty"><span class="material-symbols-outlined" aria-hidden="true">dns</span><div>No provider has served a request in this window.</div></div>`;
    const total = Math.max(1, rows.reduce((s, r) => s + N(r.requests), 0));
    const shown = rows.slice(0, U.caps.provider);
    const html = `<table class="ui-tbl"><caption class="ua-sr">Usage by provider</caption>
      <thead><tr>${sortTh('provider', 'provider', 'Provider')}${sortTh('provider', 'requests', 'Requests', 1)}<th class="num">Share</th>${sortTh('provider', 'errors', 'Errors', 1)}${sortTh('provider', 'avgLatencyMs', 'Avg latency', 1)}${sortTh('provider', 'totalTokens', 'Tokens in / out', 1)}${sortTh('provider', 'lastUsedMs', 'Last used', 1)}<th>Circuit</th></tr></thead>
      <tbody>${shown.map((r) => {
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
    return tblWrap(html, 'Usage by provider, scrollable') + capNote('provider', shown.length, rows.length);
  }

  function modelTable() {
    const src = (U.data && U.data.byModel) || [];
    /* Rows are provider+model pairs: the same model name on two providers
       is two rows. Pre-sort by pair so equal keys (same model, or tied
       requests) keep a stable provider order under the chosen sort. */
    const rows = sortRows(src.map((m) => ({
      model: m.model, provider: m.provider || '(unrouted)', requests: N(m.requests),
      promptTokens: N(m.promptTokens), completionTokens: N(m.completionTokens),
      totalTokens: N(m.totalTokens) || N(m.promptTokens) + N(m.completionTokens),
      avgLatencyMs: N(m.avgLatencyMs),
      lastUsedMs: N(m.lastUsedMs) || msOf(m.lastUsed),
    })).sort((a, b) => (a.provider + ' ' + a.model).localeCompare(b.provider + ' ' + b.model)), 'model');
    if (!rows.length) return `<div class="ui-empty"><span class="material-symbols-outlined" aria-hidden="true">model_training</span><div>No model usage in this window.</div></div>`;
    const total = Math.max(1, rows.reduce((s, r) => s + N(r.totalTokens), 0));
    const shown = rows.slice(0, U.caps.model);
    const html = `<table class="ui-tbl"><caption class="ua-sr">Usage by model</caption>
      <thead><tr>${sortTh('model', 'model', 'Model')}${sortTh('model', 'provider', 'Provider')}${sortTh('model', 'requests', 'Requests', 1)}${sortTh('model', 'promptTokens', 'Input', 1)}${sortTh('model', 'completionTokens', 'Output', 1)}${sortTh('model', 'totalTokens', 'Total', 1)}<th class="num">Share</th>${sortTh('model', 'avgLatencyMs', 'Avg latency', 1)}${sortTh('model', 'lastUsedMs', 'Last used', 1)}</tr></thead>
      <tbody>${shown.map((r) => {
        const share = (N(r.totalTokens) / total) * 100;
        return `<tr><td><b>${esc(r.model)}</b></td><td>${esc(r.provider || '—')}</td>
          <td class="num" title="${fmtTitle(r.requests)}">${fmtN(r.requests)}</td>
          <td class="num" title="${fmtTitle(r.promptTokens)}">${fmtN(r.promptTokens)}</td>
          <td class="num" title="${fmtTitle(r.completionTokens)}">${fmtN(r.completionTokens)}</td>
          <td class="num" title="${fmtTitle(r.totalTokens)}">${fmtN(r.totalTokens)}</td>
          <td class="num">${uiH() ? uiH().shareBar({ label: r.provider + ' · ' + r.model + ' token share', pct: share, inline: true }) : ''}<span class="ui-small ui-muted">${share.toFixed(1)}%</span></td>
          <td class="num">${r.avgLatencyMs ? nMs(r.avgLatencyMs) : '—'}</td>
          <td class="num">${lastUsedCell(r.lastUsedMs)}</td></tr>`;
      }).join('')}</tbody></table>`;
    return tblWrap(html, 'Usage by model, scrollable') + capNote('model', shown.length, rows.length);
  }

  function keyTable() {
    const rows = sortRows(((U.data && U.data.byApiKey) || []).map((k) => ({
      name: k.name || k.apiKeyId || '(unnamed)', requests: N(k.requests),
      cost: k.cost == null ? null : N(k.cost), lastUsed: k.lastUsed || '',
    })), 'key');
    if (!rows.length) return `<div class="ui-empty"><span class="material-symbols-outlined" aria-hidden="true">key</span><div>No API keys reported by the gateway.</div></div>`;
    const shown = rows.slice(0, U.caps.key);
    const html = `<table class="ui-tbl"><caption class="ua-sr">Usage by API key, lifetime totals</caption>
      <thead><tr>${sortTh('key', 'name', 'API key')}${sortTh('key', 'requests', 'Requests (lifetime)', 1)}${sortTh('key', 'cost', 'Cost (lifetime)', 1)}${sortTh('key', 'lastUsed', 'Last used')}</tr></thead>
      <tbody>${shown.map((r) => `<tr><td><b>${esc(r.name)}</b></td>
        <td class="num" title="${fmtTitle(r.requests)}">${fmtN(r.requests)}</td>
        <td class="num">${r.cost > 0 ? '$' + r.cost.toFixed(2) : r.requests > 0 ? '<span class="ui-muted">not tracked</span>' : '—'}</td>
        <td>${r.lastUsed ? esc(String(r.lastUsed).slice(0, 10)) : '<span class="ui-muted">' + (r.requests > 0 ? 'not recorded' : 'never') + '</span>'}</td></tr>`).join('')}</tbody></table>`;
    return tblWrap(html, 'Usage by API key, scrollable') + capNote('key', shown.length, rows.length);
  }

  /* errorBreakdown: [{ errorType: 'http_429' | 'unclassified', count }] over
     the analytics window (not the 1D/7D sample), so label it as such. */
  function errorCard() {
    const raw = ((U.data && U.data.errorBreakdown) || []).filter((e) => e && N(e.count) > 0);
    const totalErrs = raw.reduce((a, e) => a + N(e.count), 0);
    const totalReqs = N(U.data && U.data.summary && U.data.summary.totalRequests);
    const labelOf = (t) => {
      const m = /^http_(\d{3})$/.exec(String(t || ''));
      if (m) {
        const code = N(m[1]);
        const plain = STATUS_TEXT[code] || (code >= 500 ? 'server error' : 'client error');
        return 'HTTP ' + m[1] + ' · ' + plain;
      }
      return t === 'unclassified' ? 'Other errors' : String(t || 'unknown');
    };
    if (!raw.length) {
      return cardHtml('Errors by type', windowLabel(),
        `<div class="ua-pad"><div class="ui-empty"><span class="material-symbols-outlined" aria-hidden="true">check_circle</span><div>No errors in this window.</div></div></div>`);
    }
    const rows = sortRows(raw.map((e) => ({
      errorType: String(e.errorType || 'unknown'), count: N(e.count),
      share: totalErrs ? (N(e.count) / totalErrs) * 100 : 0,
      ofReqs: totalReqs ? (N(e.count) / totalReqs) * 100 : null,
    })), 'error');
    const shown = rows.slice(0, U.caps.error);
    const html = `<table class="ui-tbl"><caption class="ua-sr">Errors by type</caption>
      <thead><tr>${sortTh('error', 'errorType', 'Error type')}${sortTh('error', 'count', 'Count', 1)}${sortTh('error', 'share', 'Share of errors', 1)}<th class="num">Of requests</th></tr></thead>
      <tbody>${shown.map((r) => `<tr>
        <td><b>${esc(labelOf(r.errorType))}</b></td>
        <td class="num" title="${fmtTitle(r.count)}"><span class="ua-err-num">${fmtN(r.count)}</span></td>
        <td class="num">${uiH() ? uiH().shareBar({ label: labelOf(r.errorType) + ' share of errors', pct: r.share, inline: true }) : ''}<span class="ui-small ui-muted">${r.share.toFixed(1)}%</span></td>
        <td class="num">${r.ofReqs == null ? '—' : r.ofReqs.toFixed(2) + '%'}</td>
      </tr>`).join('')}</tbody></table>`;
    return cardHtml('Errors by type',
      `${fmtN(totalErrs)} errors · ${windowLabel()}`, 
      tblWrap(html, 'Errors by type, scrollable') + capNote('error', shown.length, rows.length));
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
    /* Zero-fill so cells land on their real weekday/month. */
    const filled = (() => {
      if (!entries.length) return entries;
      const byDate = new Map(entries.map((e) => [e.date, e]));
      const end = Date.parse(entries[entries.length - 1].date + 'T00:00:00Z');
      const first = Date.parse(entries[0].date + 'T00:00:00Z');
      if (!Number.isFinite(end) || !Number.isFinite(first)) return entries;
      const start = Math.max(first, end - 181 * 86400000);
      const out = [];
      for (let t = start; t <= end; t += 86400000) {
        const date = new Date(t).toISOString().slice(0, 10);
        out.push(byDate.get(date) || { date, tokens: 0 });
      }
      return out;
    })();
    const recent = filled.slice(-182);
    if (!recent.length) return cardHtml('Activity', '', `<div class="ua-pad"><div class="ui-empty"><span class="material-symbols-outlined" aria-hidden="true">calendar_month</span><div>No daily activity yet.</div></div></div>`);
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
    /* The cell grid is visual only: 182 individually labelled cells are
       a screen-reader wall. The grid/legend are aria-hidden and the
       summary line below (plus the region label) carries the facts:
       range, active days, total, average, busiest day, scale. Cell
       titles stay for mouse hover. */
    const heatSummary = `Activity heatmap, tokens per day, ${recent[0].date} to ${recent[recent.length - 1].date}: `
      + `${recent.length} days, ${activeDays} active, ${fmtTitle(totalTok)} tokens total, `
      + `${fmtTitle(Math.round(totalTok / Math.max(1, activeDays)))} avg per active day, `
      + `most active ${busiest.date} with ${fmtTitle(busiest.tokens)} tokens. `
      + `Darker means more tokens, scale relative to the busiest day. Scrollable.`;
    const body = `<div class="ua-pad">
      <div class="ua-heat-wrap" tabindex="0" role="region" aria-label="${esc(heatSummary)}">
        <div aria-hidden="true">
        <div class="ua-heat-months">${monthLabels.map((m) => `<span>${esc(m)}</span>`).join('')}</div>
        <div class="ua-heat-row">
          <div class="ua-heat-days"><span></span><span>Mon</span><span></span><span>Wed</span><span></span><span>Fri</span><span></span></div>
          <div class="ua-heat">${cells.map((e) => e
            ? `<span class="ua-heat-cell ${heatLevel(e.tokens, max)}" title="${esc(e.date)} · ${fmtTitle(e.tokens)} tokens${reqByDate[e.date] != null ? ' · ' + fmtTitle(reqByDate[e.date]) + ' requests' : ''}"></span>`
            : '<span></span>').join('')}</div>
        </div>
        <div class="ua-heat-legend">
          <span>Less</span><i></i><i class="l1" style="background:color-mix(in srgb, var(--color-primary) 25%, var(--color-bg-alt))"></i><i style="background:color-mix(in srgb, var(--color-primary) 45%, var(--color-bg-alt))"></i><i style="background:color-mix(in srgb, var(--color-primary) 70%, var(--color-bg-alt))"></i><i style="background:var(--color-primary)"></i><span>More</span>
          <span>· darker = more tokens · scale relative to busiest day (${fmtN(max)} tokens)</span>
        </div>
        </div>
      </div>
      <div class="ui-small ui-muted" style="margin-top:8px">${esc(recent[0].date)} to ${esc(recent[recent.length - 1].date)} · ${recent.length} days · ${activeDays} active · ${fmtN(totalTok)} tokens total · ${fmtN(Math.round(totalTok / Math.max(1, activeDays)))} avg/active day · Most active: <b>${esc(busiest.date)}</b> · ${fmtN(busiest.tokens)} tokens · darker = more tokens</div>
      ${hasWeekly ? `<div class="ua-week" style="margin-top:12px" role="group" aria-label="Weekly pattern by weekday">${weekly.map((w) => `
        <div title="${esc(w.day)} · ${fmtTitle(w.totalTokens)} tokens · ${fmtTitle(w.count)} requests · ${fmtTitle(w.avgTokens)} avg tokens/request">
          <div class="sq ${heatLevel(w.totalTokens, wMax)}"></div>
          <span>${esc(w.day)}</span>
          <span class="wv">${w.count ? fmtN(w.avgTokens) + ' avg' : '—'}</span>
          <span class="wn">${w.count ? fmtN(w.count) + ' req' : 'no requests'}</span>
        </div>`).join('')}</div>
      <div class="ui-small ui-muted ua-week-note">${fmtN(wTotalTokens)} tokens over ${fmtN(wTotalCount)} requests${wTotalCount ? ` · ${fmtN(Math.round(wTotalTokens / wTotalCount))} avg tokens/request` : ''}</div>` : ''}
    </div>`;
    return cardHtml('Activity', '', body);
  }

  function shareCard() {
    const all = providerRows().slice().sort((a, b) => N(b.totalTokens) - N(a.totalTokens));
    const rows = all.slice(0, 7);
    if (!rows.length) return cardHtml('Share by provider', '', `<div class="ua-pad"><div class="ui-empty"><div>No provider traffic yet.</div></div></div>`);
    const total = Math.max(1, all.reduce((s, r) => s + N(r.totalTokens), 0));
    const body = `<div class="ua-pad ua-share-list">${rows.map((r) => {
      const pct = (N(r.totalTokens) / total) * 100;
      return uiH() ? uiH().shareBar({ label: r.provider, value: fmtN(r.totalTokens) + ' · ' + pct.toFixed(1) + '%', pct })
        : `<div>${esc(r.provider)} ${pct.toFixed(1)}%</div>`;
    }).join('')}</div>`;
    return cardHtml('Share by provider',
      all.length > rows.length ? `top ${rows.length} of ${all.length} providers · share of all provider tokens` : 'share of all provider tokens', body);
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
      if (sub) sub.textContent = 'Loading…';
      return;
    }
    if (U.error) {
      host.innerHTML = `<div class="ui-card"><div class="ui-card-body">
        <div class="ui-error" role="alert">Could not load analytics — ${esc(U.error)}
        <button type="button" class="ui-btn" data-act="reload"><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Retry</button></div>
      </div></div>`;
      if (sub) sub.textContent = 'Unavailable';
      return;
    }

    const A = U.data || {};
    const s = A.summary || {};
    U.activeDays = (A.dailyTrend || []).length;
    U.days = zeroFillDays(A.dailyTrend || []);
    /* Range is applied by the gateway (#137) — every figure below is the
       returned window's aggregate, no client-side sample filtering. No
       USD cost card: summary.totalCost was removed backend-side. */
    const sumDay = (k) => U.days.reduce((acc, d) => acc + N(d[k]), 0);
    const reqs = N(s.totalRequests) || sumDay('requests');
    const prompt = N(s.promptTokens) || sumDay('promptTokens');
    const completion = N(s.completionTokens) || sumDay('completionTokens');
    const toks = N(s.totalTokens) || sumDay('totalTokens');
    const breakdownErrs = (A.errorBreakdown || []).reduce((a, e) => a + N(e.count), 0);
    const errs = s.errorCount != null ? N(s.errorCount)
      : s.successfulRequests != null
        ? Math.max(0, reqs - N(s.successfulRequests)) : breakdownErrs;
    /* B seam (board107): unique* = distinct requesters/accounts with
       >=1 event in window; enabledApiKeys = enabled + not expired,
       current state. No cross-fallbacks — each field means one thing,
       absent (older gateway) renders unknown, never another count. */
    const providersN = s.uniqueProviders != null ? s.uniqueProviders : null;
    const enabledKeysN = s.enabledApiKeys != null ? s.enabledApiKeys : null;
    const usedKeysN = s.uniqueApiKeys != null ? s.uniqueApiKeys : null;
    const usedAccountsN = s.uniqueAccounts != null ? s.uniqueAccounts : null;
    const unattributedN = s.unattributedRequests != null ? N(s.unattributedRequests) : null;
    const failedEstN = s.failedEstimatedPromptTokens != null
      ? N(s.failedEstimatedPromptTokens) : null;
    const errRate = reqs ? (errs / reqs) * 100 : 0;
    const peak = U.days.reduce((mx, d) => (N(d.requests) > N(mx.requests) ? d : mx), { requests: 0, date: '—' });
    const winLabel = windowLabel();

    if (!reqs && !U.days.length) {
      host.innerHTML = `<div class="ui-card"><div class="ui-card-body">${
        window.uiPrimitives
          ? window.uiPrimitives.stateEmpty('monitoring', 'No usage recorded yet.',
              uiH() ? uiH().btn('Refresh', { icon: 'refresh', attrs: ' data-act="reload"' }) : '')
          : '<div class="ui-empty"><div>No usage recorded yet.</div></div>'
      }</div></div>`;
      if (sub) sub.textContent = winLabel;
      return;
    }

    if (sub) {
      sub.textContent = `${fmtN(reqs)} requests · ${fmtN(toks)} tokens · ${nInt(s.uniqueModels)} model/provider pairs · ${providersN == null ? '—' : nInt(providersN)} providers · ${winLabel}`;
    }

    const spark = (k) => U.days.map((d) => N(d[k]));
    const io = completion ? (prompt / completion) : 0;
    const provRows = providerRows();
    const modelSrc = A.byModel || [];
    const topModel = modelSrc.slice().sort((a, b) => N(b.requests) - N(a.requests))[0];
    const topProv = provRows.slice().sort((a, b) => N(b.requests) - N(a.requests))[0];
    const busiest = U.days.slice().sort((a, b) => N(b.totalTokens) - N(a.totalTokens))[0];

    const statsBody = `<div class="ua-pad"><div class="ui-stat-grid">
      ${statSection('Used in period', [
        { icon: 'dns', label: 'Providers', value: providersN == null ? '—' : nInt(providersN) },
        { icon: 'key', label: 'API keys used', value: usedKeysN == null ? '—' : nInt(usedKeysN), title: 'distinct API keys with at least one request in this period' },
        { icon: 'account_circle', label: 'Accounts used', value: usedAccountsN == null ? '—' : nInt(usedAccountsN), title: 'distinct provider accounts that served requests in this period' + (unattributedN ? ' · ' + fmtN(unattributedN) + ' requests could not be attributed to an account' : '') },
        { icon: 'model_training', label: 'Models (per provider)', value: nInt(s.uniqueModels), title: 'distinct provider + model pairs' },
        { icon: 'schedule', label: 'First request in window', value: stampLabel(s.firstRequest), title: s.firstRequest ? String(s.firstRequest) : 'no requests in this window' },
        { icon: 'schedule', label: 'Last request in window', value: stampLabel(s.lastRequest), title: s.lastRequest ? String(s.lastRequest) : 'no requests in this window' },
      ])}
      ${statSection('Current setup', [
        { icon: 'key', label: 'API keys enabled now', value: enabledKeysN == null ? '—' : nInt(enabledKeysN), title: enabledKeysN == null ? 'enabled-key count not reported' : 'keys enabled right now — not keys used in this period' },
      ])}
      ${statSection('Performance', [
        { icon: 'check_circle', label: 'Success rate', value: s.successRatePct != null && N(s.totalRequests) ? N(s.successRatePct).toFixed(1) + '%' : '—', title: s.successfulRequests != null ? fmtTitle(s.successfulRequests) + ' of ' + fmtTitle(s.totalRequests) + ' requests succeeded' : '' },
        { icon: 'token', label: 'Avg tokens / request', value: reqs ? fmtN(Math.round(toks / reqs)) : '—' },
        { icon: 'compare_arrows', label: 'Input / output', value: io ? io.toFixed(1) + '×' : '—' },
        { icon: 'error', label: 'Errors', value: fmtN(errs), title: fmtTitle(errs) + ' error responses in this window' },
        ...(failedEstN ? [{ icon: 'token', label: 'Failed-request est. input', value: fmtN(failedEstN), title: 'estimated prompt tokens on failed requests — not counted in usage totals' + (s.tokenScope ? ' (' + s.tokenScope + ')' : '') }] : []),
      ])}
      ${statSection('Highlights', [
        { icon: 'star', label: 'Top model', value: topModel ? (topModel.provider ? topModel.provider + ' · ' : '') + topModel.model : '—', title: topModel ? fmtTitle(topModel.requests) + ' requests' : '' },
        { icon: 'dns', label: 'Top provider', value: topProv ? topProv.provider : '—', title: topProv ? fmtTitle(topProv.requests) + ' requests' : '' },
        { icon: 'calendar_month', label: 'Busiest day', value: busiest ? busiest.date : '—', title: busiest ? fmtTitle(busiest.totalTokens) + ' tokens' : '' },
        { icon: 'error', label: 'Error rate', value: errRate.toFixed(1) + '%', title: fmtTitle(errs) + ' error responses' },
      ])}
    </div></div>`;

    /* Screen-reader data table: daily rows up to a quarter, monthly sums
       past that — all-retained ranges otherwise render 1,000+ hidden rows
       on every repaint. */
    const srMonthly = U.days.length > 92;
    const srRows = srMonthly
      ? [...U.days.reduce((m, d) => {
          const k = String(d.date).slice(0, 7);
          const cur = m.get(k) || { date: k, requests: 0, totalTokens: 0 };
          cur.requests += N(d.requests); cur.totalTokens += N(d.totalTokens);
          m.set(k, cur); return m;
        }, new Map()).values()]
      : U.days;
    const srTable = `<table class="ua-sr"><caption>${srMonthly
        ? 'Monthly throughput data, aggregated from ' + U.days.length + ' days'
        : 'Daily throughput data'}</caption>
      <thead><tr><th>${srMonthly ? 'Month' : 'Date'}</th><th>Requests</th><th>Tokens</th></tr></thead>
      <tbody>${srRows.map((d) => `<tr><td>${esc(d.date)}</td><td>${nInt(d.requests)}</td><td>${nInt(d.totalTokens)}</td></tr>`).join('')}</tbody></table>`;

    host.innerHTML = `
      <div class="ua-kpis">
        ${kpiCard('Total tokens', fmtN(toks), rangeChip(), spark('totalTokens'), { icon: 'token', title: fmtTitle(toks) + ' tokens' })}
        ${kpiCard('Input', fmtN(prompt), toks ? (prompt / toks * 100).toFixed(0) + '% of total · ' + rangeChip() : rangeChip(), spark('promptTokens'), { icon: 'input', title: fmtTitle(prompt) })}
        ${kpiCard('Output', fmtN(completion), rangeChip(), spark('completionTokens'), { icon: 'output', title: fmtTitle(completion) })}
        ${kpiCard('Requests', fmtN(reqs), rangeChip(), spark('requests'), { icon: 'receipt_long', title: fmtTitle(reqs) + ' requests · ' + winLabel })}
        ${kpiCard('Avg latency', s.avgLatencyMs != null && reqs ? nMs(s.avgLatencyMs) : '—', rangeChip(), null, { icon: 'timer', title: 'mean latency over this window' })}
        ${kpiCard('Error rate', reqs ? errRate.toFixed(1) + '%' : '—',
          fmtN(errs) + ' errors' + (s.successRatePct != null && N(s.totalRequests)
            ? ' · ' + N(s.successRatePct).toFixed(1) + '% success' : ''),
          null,
          { icon: 'error', err: errRate > 0, title: fmtTitle(errs) + ' errors' +
            (s.successfulRequests != null ? ' · ' + fmtTitle(s.successfulRequests) + ' successful' : '') })}
      </div>
      ${cardHtml('At a glance', winLabel, statsBody)}
      <div class="ua-two">${heatmapCard()}${shareCard()}</div>
      <div id="ua-chart-card">${chartCard()}${srTable}</div>
      ${errorCard()}
      ${cardHtml('By provider', winLabel + (U.provsError
        ? ' · provider error/circuit stats unavailable' : ''), providerTable())}
      ${cardHtml('By model', winLabel, modelTable())}
      ${cardHtml('By API key', 'Lifetime totals', keyTable())}
      <div class="ui-card"><div class="ui-card-foot ua-foot">
        <span>${U.stats ? 'Since restart: ' + nInt(U.stats.requests) + ' requests · ' + nInt(U.stats.failures) + ' failures · Now: ' + nInt(U.stats.routableProviders ?? U.stats.providers_with_keys) + ' routable providers · ' + nInt(U.stats.providerModelPairs ?? U.stats.models) + ' provider/model pairs' + ((U.stats.catalogModelIds ?? U.stats.catalog_models) != null ? ' · ' + nInt(U.stats.catalogModelIds ?? U.stats.catalog_models) + ' catalog model ids' : '') : 'Since restart: unavailable'}</span>
        <span class="ui-muted">peak ${fmtN(peak.requests)} requests on ${esc(peak.date)}</span>
      </div></div>`;
    paintChart();
  }


  async function loadUsage(quiet) {
    const seq = ++U.seq;
    if (!quiet) { U.loading = true; U.error = null; paintUsage(); }
    const range = encodeURIComponent(String(U.range));
    try {
      /* apiDetailed keeps the gateway's 400 detail for an invalid range —
         surfaced in the error box, never a silent fallback window. */
      const get = typeof apiDetailed === 'function' ? apiDetailed : api;
      const [A, P, S] = await Promise.all([
        get('/v1/usage/analytics?range=' + range),
        api('/v1/stats/providers?range=' + range).catch(() => null),
        api('/v1/stats').catch(() => null),
      ]);
      if (seq !== U.seq) return;
      /* Compute failure arrives as HTTP 200 {"error": ...} (and a bare {}
         on serialise failure): that is unavailable, not an empty gateway. */
      if (!A || typeof A !== 'object' || A.error ||
          !(Array.isArray(A.dailyTrend) || (A.summary && typeof A.summary === 'object'))) {
        throw new Error((A && A.error) || 'analytics unavailable');
      }
      U.data = A;
      U.provsError = P && P.error ? String(P.error) : null;
      U.provs = U.provsError ? null : P;
      U.stats = S && !S.error ? S : null;
      U.error = null;
    } catch (e) {
      if (seq !== U.seq) return;
      U.error = (e && e.message) || 'request failed';
      U.data = null;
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
      const next = t.dataset.range === 'all' ? 'all' : N(t.dataset.range);
      if (next === U.range && U.data) return;
      U.range = next;
      U.caps = { provider: 50, model: 50, key: 50, error: 50 };
      document.querySelectorAll('#ua-page [data-range]').forEach((b) => {
        b.setAttribute('aria-pressed', String(b.dataset.range === String(U.range)));
      });
      loadUsage(false);
      if (window.uiPrimitives) window.uiPrimitives.announce('Usage window: ' +
        (U.range === 'all' ? 'all retained' : U.range === 1 ? 'last 24 hours' : 'last ' + U.range + ' days'));
      return;
    }
    switch (t.dataset.act) {
      case 'more': {
        const k = t.dataset.k;
        if (U.caps[k] != null) { U.caps[k] += 100; paintUsage(); }
        break;
      }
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

  let sectionGen = 0;
  async function loadSection(tab) {
    const host = document.getElementById('ua-section');
    if (!host) return;
    const gen = ++sectionGen;
    const pages = UA_SECTION_PAGES[tab] || [];
    host.innerHTML = pages.map((id) =>
      `<section class="ua-section" aria-label="${esc((PAGES[id] || {}).title || id)}">${(PAGES[id] || { body: () => '' }).body()}</section>`
    ).join('');
    for (const id of pages) {
      try { if (PAGES[id] && PAGES[id].after) await PAGES[id].after(); }
      catch (e) {
        // Never dump e.message into the page: WebKit errors embed the
        // failing source line. Detail goes to the console only.
        console.error('analytics section failed:', id, e);
        if (gen === sectionGen && host.isConnected) {
          host.insertAdjacentHTML('beforeend',
            `<div class="ui-error" role="alert">Could not load ${esc((PAGES[id] || {}).title || id)} — request failed. <button type="button" class="ui-btn ghost" onclick="location.reload()">Retry</button></div>`);
        }
      }
      if (gen !== sectionGen || U.tab !== tab) return; // user switched away mid-load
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
    if (body) body.setAttribute('aria-labelledby', 'ua-tab-overview');
    if (section) section.setAttribute('aria-labelledby', 'ua-tab-' + (tab === 'overview' ? 'providers' : tab));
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
            <div class="ui-phead-sub" id="ua-sub">Loading…</div>
          </div>
          <div class="ui-phead-actions" id="ua-actions">
            ${seg('fmt', [['compact', 'Compact', U.fmt === 'compact'], ['exact', 'Exact', U.fmt === 'exact']], 'Number format')}
            ${seg('range', [['1', '1D', String(U.range) === '1'], ['7', '7D', String(U.range) === '7'], ['30', '30D', String(U.range) === '30'], ['90', '90D', String(U.range) === '90'], ['all', 'All', U.range === 'all']], 'Time window')}
            ${window.ui ? window.ui.btn('Refresh', { kind: 'primary', icon: 'refresh', attrs: ' data-act="reload"' })
              : '<button type="button" class="ui-btn primary" data-act="reload"><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Refresh</button>'}
          </div>
        </div>
        <div class="ua-tabs" id="ua-tabs" role="tablist" aria-label="Analytics sections">
          ${UA_TABS.map(([id, label]) => `<button type="button" role="tab" id="ua-tab-${id}" data-tab="${id}" aria-selected="${U.tab === id}" aria-controls="${id === 'overview' ? 'ua-body' : 'ua-section'}" tabindex="${U.tab === id ? 0 : -1}">${label}</button>`).join('')}
        </div>
        <div class="ua-body" id="ua-body" role="tabpanel" aria-labelledby="ua-tab-overview"></div>
        <div class="ua-section" id="ua-section" role="tabpanel" aria-labelledby="ua-tab-providers" hidden></div>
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
