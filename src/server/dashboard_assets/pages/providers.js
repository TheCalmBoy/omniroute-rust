// pages/providers.js — Providers, full Preact overhaul (2026-12-17).
// Classic shell registers PAGES.providers; page is Preact+htm via dynamic
// import of ui/kit.js (logs/combos pattern, embedded files only).
// Rich rows inspired by TS OmniRoute connections screen, reimplemented in
// charcoal/copper. Account state/priority come from the backend:
// auth_rejected / credits_exhausted verdicts + priority reorder endpoint.
(function () {
  'use strict';
  const CSS = `
.pv2-page{padding:0 0 var(--sp-6);max-width:none;width:100%}
.pv2-search{flex:1 1 220px;max-width:360px;min-width:0} .pv2-popwrap{position:relative}
.pv2-pop{position:absolute;top:calc(100% + 6px);left:0;z-index:40;width:300px;max-width:calc(100vw - 40px);padding:var(--sp-3);display:grid;gap:var(--sp-3);background:var(--color-surface);border:1px solid var(--color-border);border-radius:var(--r-2);box-shadow:0 12px 32px rgba(0,0,0,.35)}
.pv2-legend{display:flex;flex-wrap:wrap;gap:6px;margin:var(--sp-3) 0}
.pv2-leg{border:1px solid var(--color-border);border-radius:999px;padding:4px 10px;font-size:var(--fs-2);color:var(--color-text-muted)}
.pv2-leg b{color:var(--color-text-main);margin-right:5px} .pv2-leg.bad b{color:var(--ui-err)}
.pv2-sec{margin-top:var(--sp-5)} .pv2-sechead{display:flex;align-items:baseline;gap:var(--sp-2);flex-wrap:wrap}
.pv2-sechead h2{margin:0;font-size:var(--fs-5)}
.pv2-grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(min(308px,100%),1fr));gap:12px;margin-top:var(--sp-3)}
.pv2-tile{text-align:left;background:linear-gradient(180deg,rgba(255,255,255,.025),transparent 64px),var(--color-surface);border:1px solid var(--color-border);border-radius:var(--r-2);padding:14px 14px 10px;display:grid;gap:9px;cursor:pointer;color:inherit;font:inherit;width:100%;align-content:start;transition:border-color .15s,transform .15s,box-shadow .15s}
.pv2-prov-tile{grid-template-rows:auto auto auto 1fr auto}
.pv2-sub{font-size:var(--fs-2);color:var(--color-text-muted);overflow:hidden;text-overflow:ellipsis;white-space:nowrap;margin-top:1px}
.pv2-sub .ui-mono{color:var(--color-primary);font-weight:600}
.pv2-health{display:flex;height:4px;gap:2px}
.pv2-health i{display:block;height:100%;flex:1;border-radius:99px;background:var(--color-border)} .pv2-health .ok{background:var(--ui-ok,#3fb68b)} .pv2-health .err{background:var(--ui-err)} .pv2-health .warn{background:var(--ui-warn,#d9a441)} .pv2-health .off{background:var(--color-border);opacity:.55}
.pv2-mid{display:grid;gap:7px;align-content:start}
.pv2-tilefacts{display:flex;flex-wrap:wrap;white-space:normal;gap:0;font-size:var(--fs-2);line-height:1.5;color:var(--color-text-muted);font-variant-numeric:tabular-nums}
.pv2-tilefacts>span{flex:0 1 auto;min-width:0;overflow-wrap:anywhere}.pv2-tilefacts>span:not(:last-child)::after{content:"·";margin:0 7px;opacity:.5}
.pv2-tilefacts b{color:var(--color-text-main);font-weight:650} .pv2-tilefacts .bad,.pv2-tilefacts .bad b{color:var(--ui-err)} .pv2-tilefacts .warn,.pv2-tilefacts .warn b{color:var(--ui-warn,#d9a441)}
.pv2-models-preview{display:flex;flex-wrap:nowrap;gap:4px;overflow:hidden;min-height:21px}
.pv2-mchip{font-family:ui-monospace,monospace;font-size:10.5px;line-height:1.5;border:1px solid var(--color-border);background:var(--color-bg-alt);color:var(--color-text-muted);border-radius:5px;padding:1px 6px;max-width:52%;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;flex:0 1 auto}
.pv2-mchip.more{color:var(--color-primary);border-color:rgba(229,172,130,.35);flex:0 0 auto}
.pv2-qbar{display:grid;gap:4px;font-size:var(--fs-2);color:var(--color-text-muted);font-variant-numeric:tabular-nums}
.pv2-qbar .row{display:flex;justify-content:space-between;gap:8px} .pv2-qbar b{color:var(--color-text-main)}
.pv2-qbar .track{height:4px;border-radius:99px;background:var(--color-bg-alt);overflow:hidden}
.pv2-qbar .fill{height:100%;background:var(--color-primary);border-radius:99px} .pv2-qbar .fill.warn{background:var(--ui-warn,#d9a441)} .pv2-qbar .fill.err{background:var(--ui-err)}
.pv2-tile:hover{border-color:rgba(229,172,130,.55);transform:translateY(-1px);box-shadow:0 8px 24px rgba(0,0,0,.28)} .pv2-tile:focus-visible{outline:2px solid var(--color-primary);outline-offset:2px}
@media(prefers-reduced-motion:reduce){.pv2-tile{transition:none}.pv2-tile:hover{transform:none}}
.pv2-tile-top{display:flex;gap:var(--sp-2);align-items:flex-start;min-width:0} .pv2-tile>*{min-width:0} .pv2-metrics>div{min-width:0} .pv2-metrics dt,.pv2-metrics dd{overflow:hidden;text-overflow:ellipsis;white-space:nowrap} .pv2-foot{flex-wrap:wrap}
.pv2-logo-text{font-size:11px;font-weight:700;letter-spacing:.02em}
.pv2-logo{width:36px;height:36px;flex:0 0 auto;border-radius:var(--r-1);display:grid;place-items:center;background:var(--color-bg-alt);border:1px solid var(--color-border);color:var(--color-primary)}
.pv2-tile h3{margin:0;font-size:16px;font-weight:700;letter-spacing:-.01em;line-height:1.25;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.pv2-metrics{display:grid;grid-template-columns:repeat(4,1fr);margin:0;padding:2px 0}
.pv2-metrics>div{padding:0 10px;border-left:1px solid var(--table-cell-border)} .pv2-metrics>div:first-child{padding-left:0;border-left:0}
.pv2-metrics dt{font-size:11px;text-transform:uppercase;letter-spacing:.09em;color:var(--color-text-muted)}
.pv2-metrics dd{margin:1px 0 0;font-size:16px;line-height:1.25;font-weight:700;font-variant-numeric:tabular-nums} .pv2-metrics dd.zero{color:var(--color-text-muted);font-weight:550}
.pv2-chips{display:flex;flex-wrap:wrap;gap:4px;min-height:22px;align-content:flex-start}
.pv2-err{color:var(--ui-err);font-size:var(--fs-2);overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.pv2-add-tile{grid-template-rows:auto 1fr auto auto;align-content:start;min-height:132px;overflow:hidden}
.pv2-add-desc{margin:0;font-size:var(--fs-2);line-height:1.45;color:var(--color-text-muted);overflow-wrap:anywhere;display:-webkit-box;-webkit-line-clamp:2;-webkit-box-orient:vertical;overflow:hidden;min-height:2.9em}
.pv2-add-chips{min-height:22px;align-content:flex-start}
.pv2-tagrow{display:flex;flex-wrap:wrap;gap:6px;margin-top:var(--sp-3)}
.pv2-tag{border:1px solid var(--color-border);background:var(--color-bg-alt);color:var(--color-text-muted);border-radius:999px;padding:4px 10px;font:inherit;font-size:var(--fs-2);font-weight:600;cursor:pointer;min-height:28px}
.pv2-tag:hover{color:var(--color-text-main);border-color:var(--color-primary)}
.pv2-tag[aria-pressed="true"]{color:var(--color-primary);border-color:var(--color-primary);background:var(--ci-color-accent-surface-subtle)}
.pv2-showmore{display:flex;gap:var(--sp-2);align-items:center;flex-wrap:wrap;margin-top:var(--sp-3)}
.pv2-foot{display:flex;justify-content:space-between;align-items:center;gap:var(--sp-2)}
.pv2-prov-foot{border-top:1px solid var(--table-cell-border);padding-top:8px;margin-top:1px;flex-wrap:wrap}
.pv2-prov-foot .who{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;min-width:0}
.pv2-caps{font-size:var(--fs-2);color:var(--color-text-muted);white-space:nowrap}
.pv2-tip{border:1px dashed var(--color-border);border-radius:var(--r-2);padding:var(--sp-3);font-size:var(--fs-2);color:var(--color-text-muted);margin:var(--sp-3) 0}
.pv2-tip code{color:var(--color-primary)}
.pv2-row{display:grid;grid-template-columns:auto auto minmax(0,1fr) auto;gap:var(--sp-3);align-items:start;padding:var(--sp-3) var(--sp-4);border-bottom:1px solid var(--table-cell-border)}
.pv2-row:last-child{border-bottom:0} .pv2-row.sel{background:rgba(229,172,130,.06)}
.pv2-row-main{min-width:0;display:grid;gap:5px}
.pv2-row-name{display:flex;align-items:center;gap:6px;flex-wrap:wrap;font-weight:650}
.pv2-idchip{font-family:ui-monospace,monospace;font-size:11px;border:1px solid var(--color-border);background:var(--color-bg-alt);color:var(--color-text-muted);border-radius:6px;padding:1px 6px;cursor:pointer;min-height:24px;display:inline-flex;align-items:center}
.pv2-idchip:hover{color:var(--color-primary);border-color:var(--color-primary)}
.pv2-keychip{font-family:ui-monospace,monospace;font-size:11px;border:1px solid var(--color-border);background:var(--color-bg-alt);color:var(--color-text-muted);border-radius:6px;padding:1px 6px;cursor:pointer;max-width:100%;overflow-wrap:anywhere;text-align:left;min-height:24px}
.pv2-keychip:hover{color:var(--color-primary);border-color:var(--color-primary)}
.pv2-row-sub{font-size:var(--fs-2);color:var(--color-text-muted);display:flex;gap:6px;flex-wrap:wrap;align-items:center}
.pv2-acts{display:flex;gap:2px;align-items:center;flex-wrap:wrap;justify-content:flex-end}
.pv2-bulk{display:flex;gap:6px;align-items:center;flex-wrap:wrap;min-height:34px}
.pv2-check{display:flex;align-items:center;gap:6px;font-size:var(--fs-3)}
.pv2-adv{border:1px solid var(--color-border);border-radius:var(--r-2);padding:var(--sp-3);margin-top:var(--sp-3)}
.pv2-adv summary{cursor:pointer;font-weight:650}
.pv2-xrow{display:grid;grid-template-columns:minmax(110px,1fr) minmax(130px,1.2fr) auto;gap:6px;align-items:center;margin-bottom:6px}
.pv2-verdict{border:1px solid var(--color-border);border-radius:var(--r-2);padding:var(--sp-3);display:grid;gap:6px;font-size:var(--fs-2)}
.pv2-facts{display:grid;grid-template-columns:minmax(96px,140px) minmax(0,1fr);gap:4px var(--sp-3);font-size:var(--fs-2)}
.pv2-facts dt{color:var(--color-text-muted)} .pv2-facts dd{margin:0;overflow-wrap:anywhere}
.pv2-models{display:grid;grid-template-columns:repeat(auto-fill,minmax(230px,1fr));gap:6px;list-style:none;margin:0;padding:0}
.pv2-mgrid{display:grid;grid-template-columns:repeat(auto-fill,minmax(min(215px,100%),1fr));gap:var(--sp-2)}
.pv2-mcard{border:1px solid var(--color-border);border-radius:var(--r-2);padding:var(--sp-2) var(--sp-3);display:flex;flex-direction:column;gap:6px;background:var(--color-surface);min-width:0} .pv2-mcard .pv2-chips{flex:0 0 auto} .pv2-mcard .pv2-acts{margin-top:auto} .pv2-mcard:hover{border-color:var(--color-text-muted)} .pv2-mcard .pv2-acts{border-top:1px solid var(--table-cell-border);padding-top:4px}
.pv2-mcard.is-hidden{border-style:dashed;opacity:.55;filter:grayscale(.7)} .pv2-mcard.is-hidden:hover,.pv2-mcard.is-hidden:focus-within{opacity:.85;filter:grayscale(.3)}
.pv2-mcard-top{display:flex;justify-content:space-between;gap:var(--sp-2);align-items:flex-start}
.pv2-mname{overflow-wrap:anywhere;font-size:var(--fs-2);font-weight:650}
.pv2-mtestslot{min-height:22px;display:flex;flex-wrap:wrap;align-items:flex-start;min-width:0} .pv2-mtestslot .ui-badge{max-width:100%;white-space:normal;overflow-wrap:anywhere;height:auto;line-height:1.35;text-align:left;border-radius:8px;padding:4px 8px}
.pv2-qerr{color:var(--ui-warn);font-size:11.5px;line-height:1.35;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;min-width:0} .pv2-summary .warn{max-width:min(520px,100%);min-width:0;overflow:hidden;text-overflow:ellipsis}
.pv2-models li{border:1px solid var(--color-border);border-radius:var(--r-1);padding:6px 8px;font-size:var(--fs-2);overflow-wrap:anywhere}
.pv2-stack{display:grid;gap:var(--sp-3)}
.pv2-route-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(300px,100%),1fr));gap:var(--sp-3)}
.pv2-route-card{border:1px solid var(--color-border);border-radius:var(--r-2);padding:var(--sp-3);display:grid;gap:var(--sp-2);align-content:start;background:var(--color-surface)}
.pv2-route-card h3{margin:0;font-size:var(--fs-3)} .pv2-actual{font-size:var(--fs-2);color:var(--color-text-muted)}
.pv2-actual b{color:var(--color-primary)}
.pv2-kindrow{display:flex;flex-wrap:wrap;gap:4px}
.pv2-kind{border:1px solid var(--color-border);background:var(--color-bg-alt);color:var(--color-text-muted);border-radius:999px;padding:4px 10px;font:inherit;font-size:var(--fs-2);font-weight:600;cursor:pointer;min-height:28px}
.pv2-kind:hover{color:var(--color-text-main);border-color:var(--color-primary)}
.pv2-kind[aria-pressed="true"]{color:var(--color-primary);border-color:var(--color-primary);background:var(--ci-color-accent-surface-subtle)}
.pv2-matrix{display:grid;grid-template-columns:minmax(72px,1fr) minmax(70px,92px) minmax(70px,92px);gap:2px 8px;align-items:center;font-size:var(--fs-2)}
.pv2-matrix .h{font-size:10px;letter-spacing:.08em;text-transform:uppercase;color:var(--color-text-muted);font-weight:650}
.pv2-matrix label{display:flex;align-items:center;gap:6px;min-height:28px;cursor:pointer}
.pv2-limits{display:grid;grid-template-columns:1fr 1fr;gap:var(--sp-3)}
@media(max-width:560px){.pv2-limits{grid-template-columns:1fr}}
.pv2-grow{flex:1;min-width:0}
.pv2-acct-grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(min(340px,100%),1fr));grid-auto-rows:1fr;gap:10px;padding:12px}
.pv2-acct{border:1px solid var(--color-border);border-radius:11px;padding:10px 12px;display:flex;flex-direction:column;gap:7px;height:100%;background:var(--color-surface);min-width:0;overflow:hidden;transition:border-color .15s,box-shadow .15s}
.pv2-acct:hover{border-color:rgba(229,172,130,.45);box-shadow:0 8px 24px rgba(0,0,0,.24)}
@media(prefers-reduced-motion:reduce){.pv2-acct{transition:none}}
.pv2-acct-top{display:flex;align-items:center;gap:7px;min-width:0}
.pv2-acct-name{font-size:14.5px;font-weight:700;letter-spacing:-.01em;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;min-width:0}
.pv2-acct-meta{font-family:ui-monospace,monospace;font-size:11px;flex:none;color:var(--color-text-muted);white-space:nowrap;min-height:24px;display:inline-flex;align-items:center}
.pv2-dot{width:7px;height:7px;border-radius:50%;flex:none;background:#2fbf71}
.pv2-acct-status{margin-left:auto;display:flex;align-items:center;gap:6px;font-size:12px;font-weight:650;white-space:nowrap;color:var(--ui-ok)}.pv2-acct-status.warn{color:var(--ui-warn)}.pv2-acct-status.err{color:var(--ui-err)}.pv2-acct-status.off{color:var(--color-text-muted)}
.pv2-dot.err{background:#f0564f;box-shadow:0 0 0 4px rgba(240,86,79,.13)} .pv2-dot.warn{background:#f2b04e;box-shadow:0 0 0 4px rgba(242,176,78,.13)} .pv2-dot.off{background:var(--color-text-muted);box-shadow:none}
.pv2-acct-sub{display:flex;align-items:center;gap:6px;font-family:ui-monospace,monospace;font-size:11.5px;color:var(--color-text-muted);min-width:0}
.pv2-acct-subtext{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;min-width:0}
.pv2-planchip{font-family:inherit;font-size:10.5px;padding:1px 7px;border-radius:999px;color:var(--color-primary);background:rgba(229,172,130,.14);white-space:nowrap;flex:none}.pv2-planchip.paid{color:var(--ui-info);background:rgba(80,140,220,.16)}
.pv2-acct-sub button{background:none;border:0;padding:0;color:inherit;font:inherit;cursor:pointer;min-height:24px;display:inline-flex;align-items:center} .pv2-acct-sub button:hover{color:var(--color-primary)}
.pv2-acct .pv2-chips{flex-wrap:wrap;overflow:hidden;min-height:22px;gap:6px}
.pv2-acct .ui-badge{max-width:100%;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;flex:0 0 auto}
.pv2-acct .pv2-acts{margin-top:auto;border-top:1px solid var(--table-cell-border);padding-top:12px;justify-content:flex-start;flex-wrap:wrap;gap:3px;min-width:0;align-items:center}
.pv2-acct .pv2-acts .ui-btn{padding:0 6px;flex:0 0 auto;border-radius:8px;font-size:12.5px} .pv2-acct .pv2-acts .ui-iconbtn{flex:0 0 auto;width:24px;min-width:24px;height:28px;border-radius:8px}
.pv2-acct .ui-switch{margin-left:auto;gap:5px;font-size:12.5px;color:var(--color-text-muted);white-space:nowrap}
.pv2-acct .ui-switch input{width:38px;height:24px;flex:none} .pv2-acct .ui-switch input::after{width:13px;height:13px} .pv2-acct .ui-switch input:checked::after{transform:translateX(15px)} .pv2-acct .ui-switch input:checked{background:#249e5f;border-color:#249e5f} .pv2-acct .ui-switch input:checked::after{background:#fff}
@media(max-width:560px){.pv2-acct .ui-switch .pv2-enlabel{display:none}.pv2-acct .pv2-acts{gap:3px}.pv2-acct .pv2-acts .ui-btn{padding:0 5px;font-size:12px}.pv2-acct .pv2-acts .ui-iconbtn{width:24px;min-width:24px}}
.pv2-acct.sel{border-color:var(--color-primary);background:rgba(229,172,130,.06)}
.pv2-acct.off,.pv2-row.off,.pv2-tile.off{opacity:.55;filter:grayscale(.7)}
.pv2-acct.off:hover,.pv2-acct.off:focus-within,.pv2-row.off:hover,.pv2-row.off:focus-within,.pv2-tile.off:hover,.pv2-tile.off:focus-within{opacity:.85;filter:grayscale(.3)}
.pv2-keyquota{display:grid;gap:6px;align-content:start;font-size:13px;font-variant-numeric:tabular-nums}
.pv2-acct .pv2-keyquota{min-height:0}
.pv2-keyquota .qwin{display:grid;gap:6px;min-width:0}
.pv2-keyquota .qh{display:flex;justify-content:space-between;align-items:baseline;gap:10px;color:var(--color-text-muted)}
.pv2-keyquota .qh b{color:var(--color-text-muted);font-weight:500;white-space:normal;overflow-wrap:anywhere}
.pv2-keyquota .qh .qnum{font-size:20px;font-weight:750;color:var(--color-text-main);white-space:nowrap;line-height:1.1}
.pv2-keyquota .qh .qnum small{font-size:12px;color:var(--color-text-muted);font-weight:500}
.pv2-keyquota .track{display:block;height:5px;flex:none;border-radius:99px;background:var(--color-bg-alt);overflow:hidden}
.pv2-keyquota .track.unknown{background:repeating-linear-gradient(45deg,var(--color-bg-alt) 0 6px,transparent 6px 12px);border:1px dashed var(--color-border)}
.pv2-keyquota .fill{display:block;height:100%;background:linear-gradient(90deg,#249e5f,#3ddc84);border-radius:99px}
.pv2-keyquota .fill.warn{background:#f2b04e}.pv2-keyquota .fill.err{background:#f0564f}
.pv2-noquota .qh b{color:var(--color-text-muted);font-weight:600}
.pv2-acct .pv2-chips{min-height:0}.pv2-acct .pv2-acts{padding-top:7px}
.pv2-acct>*{min-width:0;max-width:100%}
.pv2-qslots{display:grid;gap:6px;align-content:start;font-variant-numeric:tabular-nums;min-width:0;max-width:100%}
.pv2-qslots>*{min-width:0}.pv2-qnote{min-width:0}
.pv2-qallow{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:6px;min-width:0}.pv2-qallow.one{grid-template-columns:1fr}
.pv2-qslot{background:var(--color-bg-alt);border:1px solid var(--color-border);border-radius:8px;padding:6px 9px;min-width:0}
.pv2-qslot.na,.pv2-qcell.na{opacity:.45;border-style:dashed}
.pv2-qlabel{font-size:11px;color:var(--color-text-muted);white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.pv2-qvalue{font-size:17px;font-weight:750;white-space:nowrap;line-height:1.25;overflow:hidden;text-overflow:ellipsis}
.pv2-qvalue small{font-size:11px;color:var(--color-text-muted);font-weight:500}
.pv2-qslots .track{display:block;height:4px;border-radius:99px;background:var(--color-border);overflow:hidden;margin-top:5px}
.pv2-qslots .track.unknown{background:repeating-linear-gradient(45deg,var(--color-border) 0 6px,transparent 6px 12px);border:1px dashed var(--color-border)}
.pv2-qslots .fill{display:block;height:100%;background:#2fbf71;border-radius:99px}
.pv2-qslots .fill.warn{background:#f2b04e}.pv2-qslots .fill.err{background:#e5484d}
.pv2-qslots .fill.est{background-image:repeating-linear-gradient(45deg,rgba(255,255,255,.38) 0 5px,transparent 5px 10px)}
.pv2-qsec{font-size:9.5px;font-weight:750;letter-spacing:.08em;text-transform:uppercase;color:var(--color-text-muted);margin-top:2px}
.pv2-qsec small{letter-spacing:0;text-transform:none;font-weight:500;font-size:10.5px;opacity:.75}
.pv2-qcells{display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:4px}
.pv2-qcell{background:var(--color-bg-alt);border:1px solid var(--color-border);border-radius:7px;padding:4px 2px;min-width:0;text-align:center}
.pv2-qcells.pace .pv2-qcell{background:transparent}
.pv2-qcell .cl{font-size:9.5px;color:var(--color-text-muted);white-space:nowrap;overflow:hidden;text-overflow:ellipsis;padding:0 2px}
.pv2-qcell .cv{font-size:12.5px;font-weight:700;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;padding:0 2px}
.pv2-qcell .cv small{color:var(--color-text-muted);font-weight:500;font-size:10.5px}
.pv2-qcell .cv.warn{color:var(--ui-warn)}.pv2-qcell .cv.err{color:var(--ui-err)}.pv2-qcell .cv.unk{color:var(--color-text-muted)}
.pv2-qcell .track{height:3px;margin:3px 4px 1px}
.pv2-qnote{display:flex;align-items:center;gap:8px;min-height:20px}
.pv2-qnote .note{color:var(--color-text-muted);font-size:11.5px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;flex:1;min-width:0}
.pv2-qsee{flex:none;background:none;border:0;color:var(--color-primary);padding:2px 0;font:inherit;font-size:11.5px;font-weight:650;white-space:nowrap;cursor:pointer}
.pv2-qdetail{display:grid;gap:2px;font-size:11.5px;color:var(--color-text-muted)}
.pv2-qdetail .drow{display:flex;justify-content:space-between;gap:10px;min-width:0}
.pv2-qdetail .drow span:first-child{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.pv2-qdetail .drow span:last-child{white-space:nowrap;color:var(--color-text-main)}
.pv2-summary{border:1px solid var(--color-border);border-radius:11px;padding:9px 12px;background:var(--color-surface);font-variant-numeric:tabular-nums}
.pv2-summary .sumhead{display:flex;align-items:center;gap:10px;flex-wrap:wrap;margin-bottom:6px}
.pv2-summary h3{margin:0;font-size:13px} .pv2-summary .sub{color:var(--color-text-muted);font-size:12px}
.pv2-summary .warn{color:var(--ui-warn);font-size:12px;white-space:nowrap} .pv2-summary .sp{flex:1}
.pv2-sumcells{display:grid;grid-template-columns:repeat(auto-fit,minmax(132px,1fr))}
.pv2-sumcell{min-width:0;padding:0 10px;border-left:1px solid var(--color-border)}
.pv2-sumcell:first-child{border-left:0;padding-left:0}
.pv2-sumcell .sl{font-size:10px;letter-spacing:.05em;text-transform:uppercase;color:var(--color-text-muted);white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.pv2-sumcell .sv{font-size:16px;font-weight:750;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.pv2-sumcell .sv small{font-size:11px;color:var(--color-text-muted);font-weight:500}
.pv2-sumcell .ss{font-size:10px;color:var(--color-text-muted);white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.pv2-summary .also{color:var(--color-text-muted);font-size:12px;margin-top:6px}
@media(max-width:700px){.pv2-sumcell{border-left:0;padding:4px 6px}.pv2-acct-idpart{display:none}
.pv2-qvalue{font-size:15px}.pv2-qlabel{font-size:10.5px}
.pv2-qcell .cv{font-size:11.5px}.pv2-qcell .cl{font-size:9px}
.pv2-page .ui-seg{flex-wrap:wrap;max-width:100%}
.pv2-search{flex-basis:120px;min-width:0}.pv2-page .ui-search{min-width:0}}
.pv2-testbar{display:flex;gap:var(--sp-2);align-items:center;flex-wrap:wrap;border:1px solid var(--color-border);border-radius:var(--r-2);padding:8px 12px;margin:var(--sp-3) 0;font-size:var(--fs-2);background:var(--color-surface)} .pv2-testbar .track{flex:1 1 160px;height:5px;border-radius:99px;background:var(--color-bg-alt);overflow:hidden} .pv2-testbar .fill{display:block;height:100%;background:var(--color-primary);border-radius:99px;transition:width .2s} .pv2-tres{display:grid;gap:2px} .pv2-trow{display:grid;grid-template-columns:minmax(0,1fr) auto;gap:2px 10px;padding:7px 0;border-bottom:1px solid var(--table-cell-border);font-size:var(--fs-2);min-width:0} .pv2-trow:last-child{border-bottom:0} .pv2-trow .who{font-weight:650;overflow:hidden;text-overflow:ellipsis;white-space:nowrap} .pv2-trow .prov{color:var(--color-text-muted);font-family:ui-monospace,monospace;font-size:11px} .pv2-trow .err{grid-column:1/-1;color:var(--ui-err);overflow-wrap:anywhere} .pv2-tsum{display:flex;gap:6px;flex-wrap:wrap;align-items:center}          
.pv2-pager{display:flex;gap:var(--sp-2);align-items:center;flex-wrap:wrap;padding:var(--sp-3) var(--sp-4);border-top:1px solid var(--table-cell-border)}
.pv2-desc{margin:0;font-size:var(--fs-2);line-height:1.45;color:var(--color-text-muted);display:-webkit-box;-webkit-line-clamp:3;line-clamp:3;-webkit-box-orient:vertical;overflow:hidden;overflow-wrap:anywhere;min-height:calc(1.45em * 3)}
.pv2-desc-empty{font-style:italic}
.pv2-tile .ui-badge{max-width:100%;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.pv2-cat-grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(min(300px,100%),1fr));gap:var(--sp-3);margin-top:var(--sp-3)}
.pv2-cat-tile{align-content:start}
.pv2-quota{font-size:var(--fs-2);color:var(--color-text-main);overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.pv2-quota span{color:var(--color-text-muted)}
.pv2-chiprow{display:flex;flex-wrap:wrap;gap:6px;align-items:center;margin-top:var(--sp-2)}
.pv2-chiprow .pv2-chip-label{font-size:11px;text-transform:uppercase;letter-spacing:.08em;color:var(--color-text-muted);font-weight:650;margin-right:2px}
.pv2-fchip{border:1px solid var(--color-border);background:transparent;color:var(--color-text-muted);border-radius:999px;padding:4px 10px;font:inherit;font-size:var(--fs-2);font-weight:600;cursor:pointer;min-height:28px}
.pv2-fchip:hover{color:var(--color-text-main);border-color:var(--color-primary)}
.pv2-fchip[aria-pressed="true"]{color:var(--color-primary);border-color:var(--color-primary);background:var(--ci-color-accent-surface-subtle)}
.pv2-fchip .n{opacity:.65;font-weight:500;margin-left:4px;font-variant-numeric:tabular-nums}
.pv2-cat-tools{display:flex;flex-wrap:wrap;gap:var(--sp-2);align-items:center;margin-top:var(--sp-3)}
.pv2-modal-scrim{position:fixed;inset:0;z-index:80;background:rgba(5,7,11,.62);display:flex;align-items:flex-start;justify-content:center;padding:6vh 16px 16px;overflow:auto}
.pv2-modal{width:min(640px,100%);background:var(--color-surface);border:1px solid var(--color-border);border-radius:var(--r-3);box-shadow:0 24px 60px rgba(0,0,0,.5);padding:var(--sp-4);display:grid;gap:var(--sp-3)}
.pv2-modal h2{margin:0;font-size:var(--fs-5)}
.pv2-modal .pv2-desc{-webkit-line-clamp:unset;line-clamp:unset;min-height:0}
.pv2-modal-models{max-height:220px;overflow:auto;display:grid;gap:4px;font-size:var(--fs-2)}
.pv2-tiletitle{display:block;max-width:100%;background:none;border:0;padding:0;margin:0;color:inherit;font:inherit;text-align:left;cursor:pointer;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.pv2-tiletitle:hover{color:var(--color-primary)} .pv2-tiletitle:focus-visible{outline:2px solid var(--color-primary);outline-offset:2px}
.pv2-masked{-webkit-text-security:disc}
.pv2-freelane{border:1px solid var(--color-border);border-left:3px solid var(--color-primary);border-radius:var(--r-2);padding:var(--sp-3) var(--sp-4);margin-top:var(--sp-3);display:grid;gap:6px;background:var(--color-surface)}
.pv2-split{display:inline-flex;align-items:stretch}.pv2-split .ui-btn:first-child{border-top-right-radius:0;border-bottom-right-radius:0}
.pv2-split .pv2-split-caret{border-top-left-radius:0;border-bottom-left-radius:0;padding:0 4px;min-width:24px}
.pv2-internal{border:1px solid var(--ui-warn,#d9a441);border-radius:var(--r-2);padding:var(--sp-3);display:grid;gap:6px}
.pv2-dir{opacity:.92}.pv2-dir .pv2-logo{filter:grayscale(.6)}
@media(max-width:700px){.pv2-facts{grid-template-columns:minmax(84px,110px) minmax(0,1fr)}.pv2-row{grid-template-columns:auto minmax(0,1fr)}.pv2-acts{grid-column:2;justify-content:flex-start}.pv2-metrics>div{padding:0 7px}.pv2-metrics dd{font-size:14px}.pv2-xrow{grid-template-columns:1fr}}
/* C3 phone (<=760px): configured providers first (already the DOM order);
   catalog/directory collapse behind a toggle, search auto-expands them.
   Desktop is untouched: toggle/hint hidden, body always shown. */
.pv2-phone-toggle,.pv2-phone-hint{display:none}
@media(max-width:760px){.pv2-phone-toggle{display:inline-flex}.pv2-phone-hint{display:inline}.pv2-phone-collapsed .pv2-phone-body{display:none}.pv2-sec{margin-top:var(--sp-4)}.pv2-legend{margin:var(--sp-2) 0}}
`;
  if (typeof window.uiStyle === 'function') { try { window.uiStyle('providers', CSS); } catch (e) {} }
  else { const el = document.createElement('style'); el.id = 'ui-style-providers'; el.textContent = CSS; document.head.appendChild(el); }

  // Every secOf() result must be pickable here, or those providers are
  // reachable only under "All categories" (aggregators/enterprise/image/
  // video/embedding were missing).
  const CATS = [['','All categories'],['oauth','OAuth'],['ide','IDE'],['free','Free tier'],['no-auth','No auth'],['upstream-proxy','Upstream proxy'],['apikey','API key'],['aggregators','Aggregators'],['enterprise','Enterprise'],['compatible','Compatible'],['webcookie','Web cookie'],['search','Search'],['webfetch','Web fetch'],['audio','Audio'],['image','Image'],['video','Video'],['embedding','Embedding'],['local','Local'],['cloudagent','Cloud agent']];
  // Capability tags come from the backend (capabilityTags, derived
  // from catalogue + models + free catalog), replacing serviceKinds.
  const MEDIA = [['','Any capability'],['llm','Chat'],['vision','Vision'],['image','Image'],['video','Video'],['voice','Voice'],['embedding','Embedding'],['search','Search'],['fetch','Fetch'],['tools','Tools'],['reasoning','Reasoning']];
  const KIND = { llm:'Chat', vision:'Vision', image:'Image', video:'Video', voice:'Voice', embedding:'Embed', search:'Search', fetch:'Fetch', tools:'Tools', reasoning:'Reasoning', pdf:'PDF' };
  const tagsOf = (p) => arr(p && p.capabilityTags);
  const num = (v) => Number.isFinite(Number(v)) ? Number(v) : 0;
  const arr = (v) => Array.isArray(v) ? v : [];
  // api() returns a 200 {"error": ...} compute-failure body as data;
  // treating it as an empty list rendered a failure as "nothing here".
  const errorBody = (d) => {
    if (!d || typeof d !== 'object' || Array.isArray(d)) return null;
    const e = d.error;
    const msg = typeof e === 'string' ? e
      : (e && e.message) || (d.ok === false ? d.detail : null) || null;
    return msg ? String(msg) : null;
  };
  const checked = (d) => { const e = errorBody(d); if (e) throw new Error(e); return d; };
  const say = (m, ok, actionLabel, onAction) => { try { toast(m, ok !== false, actionLabel, onAction); } catch (e) {} };
  const isCompat = (id) => !!id && (id.indexOf('openai-compatible') === 0 || id.indexOf('anthropic-compatible') === 0);
  const slugify = (s) => String(s || '').trim().toLowerCase().replace(/[^a-z0-9-]+/g, '-').replace(/^-+|-+$/g, '');
  const fmtDur = (ms) => { const s = Math.round(num(ms) / 1000); if (!s || s < 0) return '—';
    if (s < 60) return s + 's'; const m = Math.floor(s / 60); if (m < 60) return m + 'm';
    const h = Math.floor(m / 60); return h < 24 ? h + 'h' : Math.floor(h / 24) + 'd'; };
  const rel = (ms) => { if (!num(ms)) return 'never'; const d = Date.now() - num(ms);
    if (d < 45000) return 'just now'; if (d < 3600e3) return Math.max(1, Math.round(d / 60e3)) + 'm ago';
    if (d < 86400e3) return Math.round(d / 3600e3) + 'h ago'; return Math.round(d / 86400e3) + 'd ago'; };
  const abs = (ms) => { if (!num(ms)) return 'never'; try { return new Date(num(ms)).toLocaleString(); } catch (e) { return String(ms); } };
  function secOf(p) { const id = (p && p.id) || ''; if (isCompat(id) || (p && p.customKind)) return 'compatible';
    if (p && p.ide) return 'ide'; const c = (p && p.category) || '';
    const map = { oauth:'oauth', 'web-cookie':'webcookie', noauth:'no-auth', 'upstream-proxy':'upstream-proxy',
      'cloud-agent':'cloudagent', local:'local', search:'search', audio:'audio' };
    if (map[c]) return map[c];
    if (p && (p.aggregator || c === 'aggregator')) return 'aggregators';
    if (p && p.enterprise) return 'enterprise';
    if (p && p.imageOnly) return 'image'; if (p && p.videoGen) return 'video';
    if (p && p.embeddingRerank) return 'embedding'; return 'apikey'; }
  const inCat = (p, cat) => !cat || (cat === 'free' ? !!p.freeTier
    : cat === 'webfetch' ? tagsOf(p).includes('fetch') : secOf(p) === cat);
  const mediaHit = (p, mk) => !mk || tagsOf(p).includes(mk);
  const cKey = (c) => c.api_key || c.apiKey || '';
  // The backend sends a masked api_key plus oauth{hasAccessToken,
  // hasRefreshToken} — it does not send hasKey. A setup record is the
  // disabled, credential-less record carrying provider base/models;
  // trusting an unsent hasKey made every keyed disabled account look
  // like one. Masked key presence / OAuth token state is the truth.
  const oauthOf = (c) => (c && c.oauth && typeof c.oauth === 'object') ? c.oauth : null;
  const hasCredential = (c) => !!cKey(c)
    || !!(oauthOf(c) && (oauthOf(c).hasAccessToken || oauthOf(c).hasRefreshToken));
  const isSetupConn = (c) => !!c && !c.enabled && !hasCredential(c) && !!cBase(c);
  const isOauthProv = (p) => !!p && (p.auth === 'oauth' || p.category === 'oauth'
    || p.authType === 'oauth');
  const isCookieProv = (p) => !!p && (p.auth === 'cookie' || p.category === 'web-cookie'
    || p.authType === 'cookie');
  const cBase = (c) => c.baseUrl || c.base_url || '';
  // Local gateways split in two: requiresBaseUrl ones (9router…) have
  // no usable default, so their target shows upfront/required, never
  // buried in Advanced. isLocal alone (ollama, LM Studio) ships a
  // default baseUrl the backend accepts blank — show that default,
  // never demand typing it back.
  const needsBaseOf = (p) => !!(p && p.requiresBaseUrl === true);
  const keyOptionalOf = (p) => !!(p && p.keyRequired === false);
  const cProxy = (c) => c.proxyUrl || c.proxy_url || '';
  const shortId = (id) => { const v = String(id || ''); return v.length > 13 ? v.slice(0, 8) + '…' : v; };
  // Card sub-line shows a masked proxy only: a typed proxy URL can carry
  // credentials, which must never render (or sit in a title) on a card.
  const maskProxy = (raw) => { const v = String(raw || ''); if (!v) return '';
    try { const u = new URL(v.includes('://') ? v : 'http://' + v);
      const host = /^\d+\.\d+\.\d+\.\d+$/.test(u.hostname)
        ? u.hostname.split('.').slice(0, 2).join('.') + '.*.*' : u.hostname;
      const user = u.username ? u.username.charAt(0) + '***@' : '';
      return (v.includes('://') && !v.startsWith('http') ? u.protocol + '//' : '')
        + user + host + (u.port ? ':' + u.port : ''); }
    catch (e) { return v.length > 28 ? v.slice(0, 28) + '…' : v; } };
  const maskKey = (c) => { const k = cKey(c); if (!k) return '';
    return k.includes('•') || k.length <= 12 ? k
      : k.slice(0, 4) + '••••' + k.slice(-4); };
  const cModels = (c) => arr(c.models && c.models.length ? c.models : c.model_list);
  const cSynced = (c) => num(c.syncedAtMs || c.synced_at_ms);
  // Loopback/private/LAN host in a typed base URL (F-07/M5): the
  // allow-internal control must be visible upfront, before save fails.
  const isInternalUrl = (raw) => { try { const h = new URL(String(raw || '').trim()).hostname.toLowerCase();
      if (h === 'localhost' || h.endsWith('.local') || h.endsWith('.lan')
        || h.endsWith('.internal') || h.endsWith('.home') || !h.includes('.')) return true;
      if (h === '::1' || (h.includes(':') && (h.startsWith('fe80:') || h.startsWith('fc') || h.startsWith('fd')))) return true;
      const m = h.match(/^(\d+)\.(\d+)\.(\d+)\.(\d+)$/); if (!m) return false;
      const [a, b] = [Number(m[1]), Number(m[2])];
      return a === 127 || a === 10 || a === 0 || (a === 172 && b >= 16 && b <= 31)
        || (a === 192 && b === 168) || (a === 169 && b === 254) || (a === 100 && b >= 64 && b <= 127);
    } catch (e) { return false; } };
  // Plain-language operator errors: internal field names and the
  // admin-key 403 on internal connections are not form bugs (seam A).
  const friendlyErr = (e) => { const m = String((e && e.message) || e || 'Failed');
    if (/allow_internal|allowInternal|internal\/loopback|internal address/i.test(m))
      return 'That base URL is on your own machine/network. Tick “Allow internal address” below if that is deliberate, then save again. Nothing was saved.';
    if (/\b403\b/.test(m) && /operator|master|admin/i.test(m))
      return 'This account points at an internal address, so only the operator (dashboard login / master key) may edit or delete it — an admin API key cannot. Sign in to the dashboard as the operator to change it. Nothing was saved.';
    return m.replace(/\bbaseUrl\b/g, 'Base URL').replace(/\bbase_url\b/g, 'Base URL')
      .replace(/\ballow_internal\b/g, '“Allow internal address”'); };
  // Same service, regional/PaaS variants: keep them visibly one family
  // so siliconflow vs siliconflow-global (and glm-paas) do not read as
  // unrelated providers with unrelated quotas.
  const familyOf = (id) => ({ 'siliconflow':'SiliconFlow family · China endpoint',
    'siliconflow-global':'SiliconFlow family · global endpoint',
    'glm-paas':'GLM family · PaaS endpoint', 'glm':'GLM family' }[String(id || '')] || '');
  const familyKey = (id) => String(id || '').startsWith('siliconflow') ? 'siliconflow'
    : String(id || '').startsWith('glm') ? 'glm' : String(id || '');
  function rowStatus(c, p, ignoreStale) {
    if (!c.enabled) return { k:'off', label:'Disabled', tone:'' };
    // Standing upstream verdicts (cleared by a success or credential edit).
    // "Auth rejected", not "banned": 401/403 proves rejection, not a ban.
    if (!ignoreStale && c.last_probe_ok === false) {
      const d = String(c.last_probe_error || '');
      if (/security policy/i.test(d)) return { k:'cooldown', label:'Egress blocked', tone:'warn' };
      if (/\b429\b|rate.?limit/i.test(d)) return { k:'cooldown', label:'Rate-limited (429)', tone:'warn' };
      return { k:'err', label:'Test failed', tone:'err' };
    }
    if (c.credits_exhausted) return { k:'credits', label:'Credits exhausted', tone:'err' };
    if (c.auth_rejected) return { k:'auth', label:'Auth rejected', tone:'err' };
    if (num(p && p.cooldownMs) > 0) return { k:'cooldown', label:'Cooldown ' + fmtDur(p.cooldownMs), tone:'warn' };
    if (!ignoreStale && c.last_error && /\b429\b|rate.?limit/i.test(c.last_error)) return { k:'cooldown', label:'Rate-limited (429)', tone:'warn' };
    if (!ignoreStale && c.last_error) return { k:'err', label:'Error', tone:'err' };
    const oa = oauthOf(c);
    if (oa && oa.hasAccessToken) return { k:'ok', label:'Configured (OAuth)', tone:'off' };
    if (oa && oa.hasRefreshToken) return { k:'ok', label:'Configured (OAuth)', tone:'off' };
    if ((oa || isOauthProv(p)) && !cKey(c))
      return { k:'auth', label:'Not signed in', tone:'err' };
    if (isCookieProv(p) && !cKey(c) && !cBase(c))
      return { k:'auth', label:'No session cookie', tone:'err' };
    if (!cKey(c) && !cBase(c) && secOf(p || {}) !== 'no-auth') return { k:'nokey', label:'No key', tone:'err' };
    return { k:'ok', label:'Configured', tone:'off' };
  }

  let seq = 0;
  async function mount(host) {
    const my = ++seq; let kit, render;
    try { kit = await import('../ui/kit.js'); ({ render } = await import('preact')); }
    catch (e) { host.innerHTML = '<div class="ui-page"><div class="ui-error" role="alert">Providers failed to load <button type="button" class="ui-btn ghost" onclick="location.reload()">Retry</button></div></div>'; return; }
    if (my !== seq) return;
    const { html, useState, useEffect, useRef, Icon, Badge, Button, IconButton, PageHeader, Card,
      Toolbar, Spacer, Search, Segmented, Drawer, Field, Empty, ErrorBox, Skeleton, TableWrap, fmtExact } = kit;
    // P0-1: Detail and the drawers are declared inside App so they can
    // close over page state, but a fresh function identity on every App
    // render makes Preact unmount/remount them — typed keys, selections
    // and panel state vanished on any parent state change. These stable
    // wrappers keep one component identity per mount; each render they
    // call the latest closure, so hooks live on the wrapper instance
    // and survive parent re-renders. Keys at the call sites still reset
    // state when the target provider/account actually changes.
    const pvLatest = {};
    const pvStable = (name) => function PvStable(props) {
      const impl = pvLatest[name];
      return impl ? impl(props || {}) : null;
    };
    const DetailS = pvStable('Detail'); const ListS = pvStable('List');
    const ProviderDrawerS = pvStable('ProviderDrawer');
    const ConnDrawerS = pvStable('ConnDrawer');
    const ModelsDrawerS = pvStable('ModelsDrawer');
    const ModelEditDrawerS = pvStable('ModelEditDrawer');
    const ImportDrawerS = pvStable('ImportDrawer');
    const BatchAddS = pvStable('BatchAdd'); const DistributeS = pvStable('Distribute');
    const AdvancedS = pvStable('Advanced'); const OAuthDrawerS = pvStable('OAuthDrawer');
    const ProvIconS = pvStable('ProvIcon');
    const patchConn = (id, body) => api('/v1/provider-connections/' + encodeURIComponent(id),
      { method:'PATCH', headers:{ 'content-type':'application/json' }, body: JSON.stringify(body) });
    // Batch hide/show (#72): one atomic call instead of a PATCH per account.
    // Models chunk at the backend's 500 cap; counts sum across chunks.
    const batchVisibility = async (action, models, selector, onPartial) => {
      const list = [...new Set(models)];
      const total = { connections_matched:0, connections_updated:0, entries_changed:0 };
      // Chunks split the model list, not the accounts: the same account
      // can match/update in several chunks, so matched/updated take the
      // max across chunks (summing would double-count accounts; the
      // exact union needs backend ids — flagged for eris). Only
      // entries_changed is additive across model chunks.
      try {
        for (let i = 0; i < list.length; i += 500) {
          const r = await api('/v1/provider-connections/batch-models-visibility',
            { method:'POST', headers:{ 'content-type':'application/json' },
              body: JSON.stringify({ action, models:list.slice(i, i + 500), ...selector }) });
          total.connections_matched = Math.max(total.connections_matched, r.connections_matched || 0);
          total.connections_updated = Math.max(total.connections_updated, r.connections_updated || 0);
          total.entries_changed += r.entries_changed || 0;
        }
      } catch (e) {
        // Earlier chunks already applied: refresh so the page does not
        // keep showing pre-change visibility, then surface the failure.
        if (onPartial) { try { onPartial(total); } catch (x) {} }
        throw e;
      }
      return total;
    };
    const copyText = (t, label) => { if (navigator.clipboard && navigator.clipboard.writeText)
      navigator.clipboard.writeText(t).then(() => say('Copied ' + (label || t)), () => say('Copy failed', false));
      else say(t); };
    // Full keys (Settings → Show full API keys) render as a copy button;
    // masked values stay plain text. Never toast the key itself.
    const keyChip = (c) => !cKey(c) ? null : c.apiKeyFull
      ? html`<button class="pv2-keychip" title="Copy API key"
          onClick=${() => { if (navigator.clipboard && navigator.clipboard.writeText)
            navigator.clipboard.writeText(cKey(c)).then(() => say('Copied API key'), () => say('Copy failed', false));
            else say('Copy failed', false); }}>${cKey(c)}</button>`
      : html`<span class="ui-mono ui-small ui-muted">${cKey(c)}</span>`;

    function App() {
      const [data, setData] = useState({ loading:true, error:null, catalog:[], compat:[], conns:[], prefixes:{},
        quotas:{}, acct:{}, usage:{}, live:new Map(), modelCount:0, models:[], stats:null, freeLane:null });
      const [q, setQ] = useState(''); const [mode, setMode] = useState('all');
      const [filt, setFilt] = useState({ cat:'', media:'', model:'', free:false });
      const [pop, setPop] = useState(false); const [detail, setDetail] = useState(null);
      const [drawer, setDrawerRaw] = useState(null); const [busy, setBusy] = useState(''); const busyRef = useRef('');
      // Mirror of drawer/onboard for async completions (batch test): a
      // run finishing minutes later must not clobber a drawer the
      // operator opened meanwhile and typed a key into.
      const drawerRef = useRef(null); const sideBusyRef = useRef('');
      const setDrawer = (v) => { drawerRef.current = typeof v === 'function' ? v(drawerRef.current) : v;
        setDrawerRaw(drawerRef.current); };
      const [testRun, setTestRun] = useState(null); // {byId, summary, running, mode, finishedAt, results}
      const [addShow, setAddShow] = useState(48); const [addTag, setAddTag] = useState('');
      // C3 phone: catalog/directory start collapsed on narrow screens
      // (CSS-only below 760px); a search term auto-expands them.
      const [phoneOpen, setPhoneOpen] = useState({ catalog:false, directory:false });
      // Free-provider catalog (#159 backend): browsable with no search term,
      // facet chips carry counts, grid pages with limit/offset. State lives
      // in App (not a child component) so typing in the page search cannot
      // remount the catalog and wipe its filters.
      const [cat, setCat] = useState({ loading:true, error:null, providers:[], facets:null,
        total:0, hasMore:false, offset:0, moreBusy:false });
      const [catF, setCatF] = useState({ q:'', cats:[], caps:[], tags:[], key:'', card:'',
        sort:'category', status:'active', hideConnected:true });
      const [onboard, setOnboardRaw] = useState(null);
      const onboardRef = useRef(null);
      const setOnboard = (v) => { onboardRef.current = typeof v === 'function' ? v(onboardRef.current) : v;
        setOnboardRaw(onboardRef.current); };
      // Tile aggregates (model union etc.) cached per data identity so a
      // search keystroke does not re-union 300 accounts x 200 models.
      const tileAggCache = useRef({ conns:null, models:null, catalog:null, map:new Map(), hay:new Map() });
      const idx = new Map(data.catalog.map((p) => [p.id, p]));
      const meta = (id) => idx.get(id) || data.compat.find((n) => n.id === id)
        || { id, name:id, icon:'dns', capabilityTags:[], models:[] };
      // Actual wire protocol, never "catalogue provider": live /v1/providers
      // format first, then custom-endpoint prefix, then native-service ids.
      // Catalogue rows carry no protocol field so an
      // unconfigured catalogue service honestly says not reported yet.
      const protocolOf = (id, conn) => {
        const live = data.live.get(id);
        const fmt = (conn && (conn.apiType || conn.api_type)) || (live && live.format) || meta(id).format || '';
        const label = { openai:'OpenAI-compatible', 'openai-responses':'OpenAI Responses',
          claude:'Claude (Anthropic Messages)', anthropic:'Claude (Anthropic Messages)',
          gemini:'Gemini', responses:'OpenAI Responses' }[String(fmt).toLowerCase()];
        if (label) return label + (conn && (conn.apiType || conn.api_type) ? ' (account override)' : '');
        const ck = (conn && (conn.customKind || conn.custom_kind)) || meta(id).customKind;
        if (ck === 'cc') return 'Claude Code-compatible';
        if (ck === 'anthropic') return 'Claude (Anthropic Messages)';
        if (ck === 'openai') return 'OpenAI-compatible';
        if (ck === 'responses' || ck === 'openai-responses') return 'OpenAI Responses';
        if (ck === 'gemini') return 'Gemini';
        if (String(id).indexOf('anthropic-compatible-cc-') === 0) return 'Claude Code-compatible';
        if (String(id).indexOf('anthropic-compatible') === 0) return 'Claude (Anthropic Messages)';
        if (String(id).indexOf('openai-compatible') === 0) return 'OpenAI-compatible';
        if (id === 'anthropic') return 'Claude (Anthropic Messages)';
        if (id === 'gemini' || id === 'google' || id === 'antigravity') return 'Gemini';
        if (id === 'codex') return 'OpenAI Responses';
        return 'Provider default — catalog does not report protocol yet';
      };
      // Model-id prefix (TS style): each provider owns a short prefix so
      // the same model on two providers never mixes — cf/glm-4.7-flash vs
      // glm/glm-4.7-flash. Aggregators keep their inner prefix, so a model
      // already carrying one nests: cf/GLM/glm-4.7-flash. The backend
      // prefix registry (GET /v1/provider-prefixes) is the source of
      // truth — catalogue-alias defaults, operator-customised overrides —
      // so what is displayed here is exactly what routes.
      const prefixRow = (id) => data.prefixes[id] || null;
      const prefixOf = (id) => { const r = prefixRow(id); return (r && r.prefix) || id; };
      const gatewayId = (id, model) => { const m = String(model || '');
        const pre = prefixOf(id);
        return m === pre || m.indexOf(pre + '/') === 0 ? m : pre + '/' + m; };
      // Shared by List tiles and the Detail header — must live at App scope,
      // not inside List, or Detail throws ReferenceError and renders blank.
      const BAD_ICONS = new Set(['proxy','dahl','server','opencode','openference','vector_polygon','unorouter','auto_fix_high','business','cloud_queue']);
      const ProvIcon = ({ p }) => (p.iconText || BAD_ICONS.has(p.icon))
        ? html`<span class="pv2-logo-text" aria-hidden="true">${p.iconText || (p.name || p.id || '?').slice(0, 2)}</span>`
        : html`<${Icon} name=${p.icon || 'dns'} />`;
      // ── free-catalog display helpers (#159 structured fields) ──────────
      // Unknown stays unknown: null quota/card/baseUrl render as an honest
      // "not published", never as zero / no-card / a guessed URL.
      const fmtCompactN = (v) => { const n = num(v);
        if (n >= 1e9) return (n / 1e9).toFixed(n % 1e9 ? 1 : 0) + 'B';
        if (n >= 1e6) return (n / 1e6).toFixed(n % 1e6 ? 1 : 0) + 'M';
        if (n >= 1e3) return (n / 1e3).toFixed(n % 1e3 ? 1 : 0) + 'K';
        return String(n); };
      const quotaParts = (p) => { const q = (p && p.quota) || {}; const out = [];
        if (q.tokensPerDay != null) out.push(fmtCompactN(q.tokensPerDay) + ' tokens/day');
        if (q.tokensPerMonth != null) out.push(fmtCompactN(q.tokensPerMonth) + ' tokens/month');
        if (q.tokensPerMinute != null) out.push(fmtCompactN(q.tokensPerMinute) + ' tokens/min');
        if (q.requestsPerDay != null) out.push(fmtCompactN(q.requestsPerDay) + ' req/day');
        if (q.requestsPerHour != null) out.push(fmtCompactN(q.requestsPerHour) + ' req/hour');
        if (q.requestsPerMinute != null) out.push(fmtCompactN(q.requestsPerMinute) + ' req/min');
        if (q.neuronsPerDay != null) out.push(fmtCompactN(q.neuronsPerDay) + ' neurons/day');
        if (q.creditTokens != null) out.push(fmtCompactN(q.creditTokens) + ' credit tokens (one-time)');
        return out; };
      const quotaLine = (p) => { const parts = quotaParts(p);
        if (parts.length) return parts.join(' · ') + (((p.quota || {}).sharedPool) ? ' · shared pool' : '')
          + (((p.quota || {}).uncertain) ? ' · uncertain' : '');
        return ((p && p.quota && p.quota.unknownReason) || 'Quota not published'); };
      const resetLine = (p) => { const r = arr(p && p.quota && p.quota.resetPeriods);
        return r.length ? 'Resets ' + r.join(' / ') : 'Reset period not published'; };
      const cardLine = (p) => p && p.cardRequired === true ? 'Card required'
        : p && p.cardRequired === false ? 'No card required' : 'Card requirement unknown';
      const keyLine = (p) => p && p.keyRequired === true ? 'API key required'
        : p && p.keyRequired === false ? 'No key needed' : 'Key requirement unknown';
      // Executor-only providers (DuckDuckGo web chat and friends) have no
      // OpenAI-compatible API root to paste: the backend flags them
      // requiresExecutor, or their base-URL provenance kind is executor.
      // They must never read as "operator must supply a base URL".
      const provOf = (p) => (p && p.baseUrlProvenance
        && typeof p.baseUrlProvenance === 'object') ? p.baseUrlProvenance : null;
      const executorOnly = (p) => !!(p && (p.requiresExecutor === true
        || p.kind === 'executor' || p.baseUrlKind === 'executor'
        || (provOf(p) && provOf(p).kind === 'executor')));
      const executorLine = 'Executor required — no API root to paste, so this provider cannot be added yet.';
      const fmtVerified = (v) => { if (v == null || v === '') return '';
        const d = typeof v === 'number' ? new Date(v < 1e12 ? v * 1000 : v)
          : new Date(String(v));
        return Number.isNaN(d.getTime()) ? String(v) : d.toISOString().slice(0, 10); };
      // Provenance for a catalogued base URL: where it came from, how much
      // to trust it, and when it was last verified. Absent fields stay
      // absent — nothing is invented to fill the line.
      const provenanceLine = (p) => { const pr = provOf(p); if (!pr) return '';
        const parts = [];
        if (pr.source) parts.push('source: ' + pr.source);
        if (pr.confidence) parts.push(pr.confidence + ' confidence');
        const verified = fmtVerified(pr.verifiedAt);
        if (verified) parts.push('verified ' + verified);
        return parts.join(' · '); };
      const baseLine = (p) => executorOnly(p) ? executorLine
        : (p && p.resolvedBaseUrl)
          ? p.resolvedBaseUrl + (p.resolvedBaseUrlSource ? ' (' + p.resolvedBaseUrlSource + ')' : '')
          : ((p && p.baseUrlUnknownReason) || 'Base URL not in catalog — asked for when adding');
      const catTone = (c) => (c === 'permanent' || c === 'keyless') ? 'ok'
        : (c === 'credits' || c === 'trial') ? 'warn' : '';
      const catLabel = (c) => ({ permanent:'permanent free', keyless:'keyless', credits:'credits',
        trial:'trial', unknown:'free terms unknown' }[c] || c || 'unknown');
      const tagLabel = (t) => String(t).replace(/^gate:/, 'gate: ').replace(/^tos:/, 'ToS: ')
        .replace(/^modality:/, '');

      const loadGen = useRef(0);
      async function load() {
        const gen = ++loadGen.current;
        setData((d) => ({ ...d, loading:true, error:null }));
        try {
          // Core first: the list renders from catalog+connections alone.
          // Quotas/models are enrichment — after a large import /v1/models
          // is the slowest call on the page, and blocking first paint on it
          // left the page on "Loading connections…" for minutes.
          const enrichFailedParts = [];
          const softCore = (label, fallback) => (e) => {
            enrichFailedParts.push(label); return fallback; };
          const [cat, conn, live, prefixDoc] = await Promise.all([
            api('/v1/provider-catalog', { cache:false }).then(checked),
            api('/v1/provider-connections', { cache:false }).then(checked),
            api('/v1/providers', { cache:false }).then(checked).catch(softCore('provider list', [])),
            api('/v1/provider-prefixes', { cache:false }).then(checked)
              .catch(softCore('model prefixes', null)) ]);
          if (gen !== loadGen.current) return; // a newer load superseded this one
          const prefixes = {};
          arr(prefixDoc && prefixDoc.prefixes).forEach((r) => { if (r && r.provider) prefixes[r.provider] = r; });
          setData((d) => ({ ...d, loading:false, error:null,
            enrichFailed: enrichFailedParts.length > 0,
            enrichFailedParts,
            // A failed prefix read must not invent prefixes from ids:
            // keep the last good registry and flag the staleness instead.
            prefixes: prefixDoc ? prefixes : d.prefixes,
            catalog:arr(cat && cat.providers),
            compat:arr(cat && cat.compatibleNodes), stats:(cat && cat.stats) || null,
            conns: Array.isArray(conn) ? conn : arr(conn && conn.connections),
            live:new Map((Array.isArray(live) ? live : arr(live && live.providers)).map((p) => [p.id, p])) }));
        } catch (e) { if (gen === loadGen.current)
          setData((d) => ({ ...d, loading:false, error:(e && e.message) || String(e) })); return; }
        const enrich2FailedParts = [];
        const soft = (label, fallback) => (e) => {
          enrich2FailedParts.push(label); return fallback; };
        Promise.all([
          api('/v1/provider-quotas', { cache:false }).then(checked).catch(soft('provider quotas', { accounts:[] })),
          api('/v1/models', { cache:false }).then(checked).catch(soft('model list', { data:[] })),
          api('/v1/account-quotas', { cache:false }).then(checked).catch(soft('account quotas', null)),
          api('/v1/quota/usage').then(checked).catch(soft('local quota windows', null)),
          api('/v1/opencode-free', { cache:false }).then(checked).catch(soft('built-in free lane', null)) ])
          .then(([quota, models, acct, usage, freeLane]) => {
          if (gen !== loadGen.current) return;
          // Cutoff is per account: aggregate eligible accounts (hits and
          // capacity both sum) instead of last-account-wins, which compared
          // one account's cap against provider-wide hits.
          const quotas = {}; const sevRank = { critical: 0, warning: 1, unavailable: 2, healthy: 3, unknown: 4, disabled: 5 };
          arr(quota && quota.accounts).forEach((a) => {
            if (!a || !a.provider) return;
            const q = quotas[a.provider] || (quotas[a.provider] = { ...a, windowHits: 0,
              cutoff: 0, cutoffAccounts: 0, cutoffPerAccount: 0, severity: 'unknown' });
            if (a.balance != null && q.balance == null) { q.balance = a.balance; q.currency = a.currency;
              q.balanceScope = a.balanceScope; q.sharedAccountCount = a.sharedAccountCount; }
            if (a.comboUsage && !q.comboUsage) q.comboUsage = a.comboUsage;
            if (a.cooldownReason && !q.cooldownReason) q.cooldownReason = a.cooldownReason;
            if (a.coolingAccounts != null) q.coolingAccounts = Math.max(num(q.coolingAccounts), num(a.coolingAccounts));
            if ((sevRank[a.severity] ?? 3) < (sevRank[q.severity] ?? 3)) q.severity = a.severity;
            const cap = num(a.cutoff);
            if (cap > 0 && a.enabled !== false && a.hasKey !== false) {
              q.windowHits += num(a.windowHits); q.cutoff += cap;
              q.cutoffAccounts++; q.cutoffPerAccount = Math.max(q.cutoffPerAccount, cap);
            }
          });
          // /v1/account-quotas returns { groups: [{ probe, accounts: [row] }] }
          // where each row is one credential with accounts[{connectionId}],
          // windows[] and balance.
          const acctQ = {};
          arr(acct && acct.groups).forEach((g) => arr(g && g.accounts).forEach((a) => {
            arr(a.accounts).forEach((x) => { if (x && x.connectionId) acctQ[x.connectionId] = a; });
          }));
          const usageQ = {};
          arr(usage && usage.accounts).forEach((a) => {
            if (a && a.connection_id) usageQ[a.connection_id] = a; });
          setData((d) => ({ ...d, quotas, acct:acctQ, usage:usageQ,
            enrichFailed: d.enrichFailed || enrich2FailedParts.length > 0,
            enrichFailedParts: [...(d.enrichFailedParts || []), ...enrich2FailedParts],
            modelCount: arr(models && models.data).length, models: arr(models && models.data),
            freeLane: freeLane || d.freeLane }));
        }).catch(() => {});
      }
      useEffect(() => { try {
          const u = new URL(location.href);
          if (u.searchParams.get('search')) setQ(u.searchParams.get('search'));
          const m = location.pathname.match(/\/dashboard\/providers\/([^/]+)\/?$/);
          if (m && m[1] !== 'services') setDetail(decodeURIComponent(m[1]));
          if (window.__dashboardProviderDetail) setDetail(String(window.__dashboardProviderDetail));
          delete window.__dashboardProviderDetail;
        } catch (e) {} load(); }, []);
      // Catalog browsing: no search term required — the first page loads on
      // mount, chips/search/sort refetch from offset 0, Show more appends.
      const catalogQuery = (f, offset) => { const qs = new URLSearchParams({
          includeModels:'false', limit:'24', offset:String(offset), sort:f.sort, status:f.status });
        const term = f.q.trim() || q.trim();
        if (term) qs.set('search', term);
        if (f.cats.length) qs.set('category', f.cats.join(','));
        if (f.caps.length) qs.set('capability', f.caps.join(','));
        if (f.tags.length) qs.set('tag', f.tags.join(','));
        if (f.key) qs.set('keyRequired', f.key);
        if (f.card) qs.set('cardRequired', f.card);
        if (f.hideConnected) qs.set('connected', 'false');
        return '/v1/free-catalog?' + qs.toString(); };
      const catGen = useRef(0);
      const loadCatalog = async (f, offset, append) => {
        const gen = ++catGen.current;
        if (append) setCat((c) => ({ ...c, moreBusy:true }));
        else setCat((c) => ({ ...c, loading:true, error:null }));
        try {
          const d = checked(await api(catalogQuery(f, offset)));
          if (gen !== catGen.current) return; // stale response, a newer query won
          const meta2 = (d && d.meta) || {};
          setCat((c) => ({ loading:false, error:null, moreBusy:false,
            providers: append ? c.providers.concat(arr(d && d.providers)) : arr(d && d.providers),
            facets: meta2.facets || c.facets, total: num(meta2.totalCount),
            hasMore: !!meta2.hasMore, offset }));
        } catch (e) {
          if (gen !== catGen.current) return;
          setCat((c) => ({ ...c, loading:false, moreBusy:false,
            error:(e && e.message) || String(e) })); } };
      useEffect(() => { const t = setTimeout(() => loadCatalog(catF, 0, false), 200);
        return () => clearTimeout(t); }, [JSON.stringify(catF), q]);
      const toggleIn = (list, v) => list.includes(v) ? list.filter((x) => x !== v) : list.concat(v);
      // One-click onboarding, directly: a keyless provider with a known base
      // URL adds in one click from the card, no dialog at all. Anything that
      // needs a key or a base URL opens the focused onboarding dialog —
      // never the generic provider drawer, and no prefix field upfront
      // (the backend registry owns the default prefix).
      const onboardAdd = async (p, body) => {
        const r = await api('/v1/free-catalog/providers/' + encodeURIComponent(p.id)
          + '/onboarding/add', { method:'POST',
            headers:{ 'content-type':'application/json' }, body: JSON.stringify(body || {}) });
        await load(); loadCatalog(catF, 0, false);
        return r; };
      const catalogAddClick = (p) => {
        if (p.status === 'discontinued') return;
        // Executor-only: no key/base-URL form can onboard it, and a keyless
        // one-click add must never fire. Open the detail modal, which
        // explains the executor state instead.
        if (executorOnly(p)) { catalogDetailClick(p); return; }
        if (p.authType === 'oauth' || p.authType === 'cookie') {
          setDrawer({ kind:'oauth', provider:p.id, name:p.name || p.id,
            authKind:p.authType === 'cookie' ? 'cookie' : 'oauth' }); return; }
        if (p.keyRequired === false && p.resolvedBaseUrl && !isInternalUrl(p.resolvedBaseUrl)) {
          act('cat-add-' + p.id, async () => {
            const flags = [p.cardRequired === true ? 'card required' : '',
              (p.category === 'trial' || p.category === 'credits') ? catLabel(p.category) : '',
              p.stale ? 'stale catalog data' : ''].filter(Boolean);
            if (flags.length && window.uiConfirmDialog
                && !await window.uiConfirmDialog('Add ' + (p.name || p.id) + '?',
                  'This keyless provider is flagged: ' + flags.join(', ')
                  + '. Add it anyway?', 'Add')) return;
            const r = await onboardAdd(p, {});
            const counts = (r && r.probeBudget && r.probeBudget.counts) || {};
            say((p.name || p.id) + ' added — ' + arr(r && r.connection && r.connection.models).length
              + ' models' + (counts.verified ? ', ' + counts.verified + ' verified' : '')); });
          return; }
        setOnboard({ p, mode:'add', detail:null, detailLoading:false, key:'', allowInternal:false,
          base:p.resolvedBaseUrl || '', probe:true, busy:false, error:'', result:null,
          showRetired:false }); };
      const catalogDetailClick = async (p) => {
        setOnboard({ p, mode:'detail', detail:null, detailLoading:true, key:'', allowInternal:false,
          base:p.resolvedBaseUrl || '', probe:true, busy:false, error:'', result:null,
          showRetired:false });
        try {
          const d = checked(await api('/v1/free-catalog/providers/' + encodeURIComponent(p.id)));
          setOnboard((o) => o && o.p.id === p.id
            ? { ...o, detail:(d && d.provider) || null, detailLoading:false } : o);
        } catch (e) {
          setOnboard((o) => o && o.p.id === p.id
            ? { ...o, detailLoading:false, error:(e && e.message) || String(e) } : o); } };
      const groups = (() => { const by = new Map();
        data.conns.forEach((c) => { if (!by.has(c.provider)) by.set(c.provider, []); by.get(c.provider).push(c); });
        const out = [];
        by.forEach((conns, pid) => { const p = { ...meta(pid), ...(data.live.get(pid) || {}) };
          // compatibleNodes carry one node per account named after that
          // account; the provider's own title is its slug, never whichever
          // account happens to be first. Models likewise union across the
          // provider's nodes instead of the first account's list alone.
          const nodes = data.compat.filter((n) => n.id === pid);
          if (nodes.length) {
            p.name = pid.replace(/^anthropic-compatible-cc-|^anthropic-compatible-|^openai-compatible-/, '');
            p.models = [...new Set(nodes.flatMap((n) => arr(n.models)).map(String).filter(Boolean))];
          }
          const st = { ok:0, err:0, off:0 };
          conns.forEach((c) => { const k = rowStatus(c, p).k;
            if (k === 'ok') st.ok++; else if (k === 'off') st.off++; else st.err++; });
          out.push({ id:pid, p, conns, st }); });
        return out.sort((a, b) => (b.st.err - a.st.err) || (b.conns.length - a.conns.length)
          || String(a.p.name).localeCompare(String(b.p.name))); })();
      const aggCache = () => { const c = tileAggCache.current;
        if (c.conns !== data.conns || c.models !== data.models || c.catalog !== data.catalog) {
          c.conns = data.conns; c.models = data.models; c.catalog = data.catalog;
          c.map = new Map(); c.hay = new Map(); }
        return c; };
      // Model union + hidden count for a tile, computed once per data
      // load instead of per render/keystroke (300 x 200 at scale).
      // Backend provider payload models[] is already visible-only
      // (enabled accounts, provider-wide hidden union excluded).
      // Consume it as-is: re-unioning per-account lists here is what
      // leaked hidden models (aion) and inflated counts (448).
      const tileModels = (g) => { const cache = aggCache();
        if (cache.map.has(g.id)) return cache.map.get(g.id);
        const modelList = [...new Set(arr(g.p.models).map(String).filter(Boolean))].sort();
        const out = { modelList, hiddenN:0 };
        cache.map.set(g.id, out); return out; };
      const matchP = (p, conns) => {
        if (!inCat(p, filt.cat) || (filt.free && !p.freeTier)) return false;
        if (filt.media && !mediaHit(p, filt.media)) return false;
        const cache = aggCache();
        const hayKey = p.id + '\u0000' + (conns && conns.length ? 'c' : 'a');
        let hay = cache.hay.get(hayKey);
        if (hay == null) {
          const allModels = arr(p.models).slice();
          const parts = [p.name, p.id, p.alias].concat(allModels);
          (conns || []).forEach((c) => parts.push(c.name, c.id, cBase(c), c.apiType || c.api_type));
          hay = { all:parts.filter(Boolean).join('\n').toLowerCase(),
            models:allModels.join(' ').toLowerCase() };
          cache.hay.set(hayKey, hay); }
        if (filt.model && hay.models.indexOf(filt.model.toLowerCase()) < 0) return false;
        const n = q.trim().toLowerCase(); if (!n) return true;
        return hay.all.indexOf(n) >= 0; };
      const vis = groups.filter((g) => matchP(g.p, g.conns) && (mode !== 'errors' || g.st.err > 0 || num(g.p.cooldownMs) > 0));
      const have = new Set(groups.map((g) => g.id));
      const catShown = new Set(cat.providers.map((p) => p.id));
      const availAll = mode === 'all' ? data.catalog.filter((p) => !have.has(p.id) && !catShown.has(p.id) && matchP(p, []))
        .sort((a, b) => (!!a.deprecated - !!b.deprecated)
          || familyKey(a.id).localeCompare(familyKey(b.id))
          || String(a.name).localeCompare(String(b.name))) : [];
      // Quick tags for the Add grid, derived only from fields the
      // catalogue actually sends (freeTier / auth / category /
      // capabilityTags) — never an invented trial/region/quota tag.
      const tagOf = (p) => { const t = [];
        if (p.freeTier) t.push('free');
        if (p.auth === 'none' || p.category === 'noauth') t.push('nokey');
        if (p.auth === 'oauth' || p.category === 'oauth') t.push('oauth');
        if (p.auth === 'cookie' || p.category === 'web-cookie') t.push('cookie');
        if (p.aggregator || p.category === 'aggregator') t.push('aggregator');
        if (p.category === 'search' || tagsOf(p).includes('search')) t.push('search');
        if (p.category === 'local') t.push('local');
        if (tagsOf(p).includes('vision')) t.push('vision');
        return t; };
      const avail = addTag ? availAll.filter((p) => tagOf(p).includes(addTag)) : availAll;
      const fcount = [filt.cat, filt.media, filt.model.trim(), filt.free].filter(Boolean).length;
      const dgFound = detail ? groups.find((g) => g.id === detail) : null;
      const dgKnown = !detail || !!dgFound || data.catalog.some((p) => p.id === detail)
        || data.compat.some((n) => n.id === detail) || data.live.has(detail);
      const dg = detail ? (dgFound
        || { id:detail, p:meta(detail), conns:[], st:{ ok:0, err:0, off:0 } }) : null;
      const busyLabel = (l) => ({ testall:'account tests are running', save:'a save is in progress',
        toggle:'an account change is in progress', sync:'a model sync is in progress' }[l]
        || 'another action is in progress');
      async function act(label, fn) {
        if (busyRef.current) {
          // A batch test run can take minutes at scale and only reads:
          // it must not silently swallow every toggle/save meanwhile.
          // Other actions run alongside it; a second test run, or any
          // action during a real mutation, says so instead of no-oping.
          if (busyRef.current === 'testall' && label !== 'testall') {
            if (sideBusyRef.current) {
              say('Busy — ' + busyLabel(sideBusyRef.current) + '; that action was not run. Try again in a moment.', false);
              return;
            }
            sideBusyRef.current = label;
            try { await fn(); } catch (e) { say(friendlyErr(e), false); }
            sideBusyRef.current = '';
            return;
          }
          say('Busy — ' + busyLabel(busyRef.current) + '; that action was not run. Try again in a moment.', false);
          return;
        }
        busyRef.current = label; setBusy(label);
        try { await fn(); } catch (e) { say(friendlyErr(e), false); }
        busyRef.current = ''; setBusy(''); }
      // Pedro split: normal "Test key" sends NO message (improved
      // auth/quota/models checks); the dropdown's "Test with message"
      // is the only path that may send a minimal 1-token probe, to a
      // model the user picked. Contract: POST .../test
      // {mode:'key'|'message', model?} (1-token cap is backend-side). Response verdict
      // proven|key_bad|valid_quota|inconclusive + model probed when
      // the backend sends them; without a verdict we report only what
      // ok/detail prove — never invent "proven".
      const verdictText = (v, mode) => { const vd = v && v.verdict;
        const probed = (v && (v.model || v.probedModel || v.modelProbed)) || '';
        const via = probed ? ' via ' + probed : '';
        if (vd === 'proven') return { ok:true, text:'proven — key works' + via };
        if (vd === 'key_bad') return { ok:false, text:'key rejected (401/403) — this key is bad' + via };
        if (vd === 'valid_quota') return { ok:true,
          text:'key valid, quota/rate-limit hit (429) — not a bad key' + via };
        if (vd === 'inconclusive') return { ok:false,
          text:'inconclusive — no candidate model proved the key either way (a 404/stale model never convicts a key)' + via };
        if (v && v.ok && v.failureClass === 'rate_limited') return { ok:true,
          text:'key valid, rate-limited (429)' + via };
        if (v && v.ok) return { ok:true, text:(mode === 'message'
          ? 'message answered' + via : 'key check ok (no message sent)')
          + ' · ' + (v.latency_ms || 0) + 'ms' + (v.detail ? ' · ' + v.detail : '') };
        const failWhy = [v && v.failureClass, v && v.httpStatus ? 'HTTP ' + v.httpStatus : '']
          .filter(Boolean).join(', ');
        return { ok:false, text:'failed' + (failWhy ? ' (' + failWhy + ')' : '')
          + ' — ' + ((v && v.detail) || 'no reason given') + via }; };
      const testConn = (c, mode, model) => act('test' + c.id, async () => {
        const m = mode === 'message' ? 'message' : 'key';
        const body = { mode:m };
        if (m === 'message' && model) body.model = model;
        const v = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/test',
          { method:'POST', headers:{ 'content-type':'application/json' },
            body: JSON.stringify(body) });
        const r = verdictText(v, m);
        say((c.name || c.id) + ' ' + (m === 'key' ? 'Test key: ' : 'Test with message: ')
          + r.text, r.ok);
        load(); });
      // Candidate models for the message picker come from the backend
      // seam on GET /{id}/models (messageCandidates/defaultMessageModel,
      // cheapest/free first) — the connection list never carries them.
      // Fallback if that fetch fails: only models on this account
      // (manual + synced), never directory-only models it may not serve.
      const mapCandidates = (list) => arr(list)
        .map((x) => ({ model:String((x && x.model) || x || '').trim(),
          free:!!(x && x.free), own:true, source:(x && x.source) || '' }))
        .filter((x) => x.model);
      const ownCandidates = (c) => {
        const freeIds = new Set(arr(data.models)
          .filter((x) => x && x.provider === c.provider && (x.free || x.freeLane))
          .map((x) => x.name || String(x.id || '').split('/').slice(1).join('/')));
        const seen = new Set(); const out = [];
        const push = (m) => { const v = String(m || '').trim();
          if (v && !seen.has(v)) { seen.add(v);
            out.push({ model:v, free:freeIds.has(v) || /(:free|-free)$/.test(v), own:true }); } };
        cModels(c).forEach(push);
        arr(c.syncedModels || c.synced_models).forEach(push);
        return out.sort((a, b) => (b.free - a.free) || a.model.localeCompare(b.model)); };
      const [testPick, setTestPick] = useState(null); // {conn, model, cand, loading, note}
      const openTestPick = async (c) => {
        setTestPick({ conn:c, model:'', cand:[], loading:true, note:'' });
        let cand = []; let def = ''; let note = '';
        try {
          const v = checked(await api('/v1/provider-connections/'
            + encodeURIComponent(c.id) + '/models', { cache:false }));
          cand = mapCandidates(v && v.messageCandidates);
          def = String((v && v.defaultMessageModel) || '');
        } catch (e) { note = 'Could not load the gateway candidate list — showing only models on this account.'; }
        if (!cand.length) cand = ownCandidates(c);
        const model = (cand.some((x) => x.model === def) && def)
          || (cand[0] && cand[0].model) || '';
        setTestPick((x) => (x && x.conn.id === c.id
          ? { conn:c, model, cand, loading:false, note } : x)); };
      // Split button: main = Test key (no message); caret = dropdown
      // with the one message-sending option, labelled as such.
      const TestSplit = ({ c }) => { const [open, setOpen] = useState(false);
        const dis = busy === 'test' + c.id;
        return html`<span class="pv2-split pv2-popwrap">
          <${Button} variant="ghost" sm disabled=${dis}
            title="Checks auth/quota/models only — sends no message"
            onClick=${() => testConn(c, 'key')}>Test key<//>
          <button type="button" class="ui-btn ghost sm pv2-split-caret" disabled=${dis}
            aria-haspopup="menu" aria-expanded=${open ? 'true' : 'false'}
            aria-label=${'More tests for ' + (c.name || c.id)}
            title="More tests" onClick=${() => setOpen(!open)}>
            <${Icon} name="arrow_drop_down" /></button>
          ${open && html`<span class="pv2-pop" role="menu" style="width:260px;top:auto;bottom:calc(100% + 6px);left:0">
            <${Button} variant="ghost" sm onClick=${() => { setOpen(false); openTestPick(c); }}>
              Test with message…<//>
            <span class="ui-small ui-muted">Sends one minimal 1-token message to a model you choose — may count against quota. Test key above sends nothing.</span>
          </span>`}
        </span>`; };
      const testCancel = useRef(false);
      // No warning modal (Pedro 2026-12-20): tests start immediately,
      // live queued/testing/pass/fail shows on the account cards, and
      // the Test results drawer opens only once every test is done.
      const batchTest = (m, pid) => act('testall', async () => {
        const targets = data.conns.filter((c) => c.enabled && (!pid || c.provider === pid));
        if (!targets.length) { say('No enabled account to test', false); return; }
        testCancel.current = false;
        const results = targets.map((c) => ({ connectionId:c.id, connectionName:c.name || c.id,
          provider:c.provider, pending:true }));
        const summary = { total:targets.length, passed:0, failed:0, done:0 };
        // Throttle repaints: at 300 accounts an unthrottled paint per
        // account re-renders Detail (quota + model rows) 600 times.
        let lastPaint = 0;
        const paint = (running, force) => { const t = Date.now();
          if (!force && running && t - lastPaint < 250) return;
          lastPaint = t;
          setTestRun({ running, mode:m || 'all', summary:{ ...summary },
            finishedAt: running ? null : t, results: results.slice(),
            cancelled: testCancel.current,
            byId:Object.fromEntries(results.map((r) => [r.connectionId, { ...r }])) }); };
        paint(true, true);
        for (let i = 0; i < targets.length; i++) {
          if (testCancel.current) break;
          const c = targets[i];
          results[i] = { ...results[i], pending:false, running:true };
          paint(true);
          try {
            const v = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/test',
              { method:'POST', headers:{ 'content-type':'application/json' },
                body: JSON.stringify({ mode:'key' }) });
            results[i] = { connectionId:c.id, connectionName:c.name || c.id, provider:c.provider,
              valid:!!(v && (v.ok || v.verdict === 'valid_quota' || v.verdict === 'proven')), latencyMs:(v && v.latency_ms) || 0,
              failureClass:(v && v.failureClass) || null,
              verdict:(v && v.verdict) || null, model:(v && v.model) || null,
              httpStatus:(v && v.httpStatus) || null,
              error:(v && !v.ok && v.detail) || '' };
          } catch (e) {
            results[i] = { connectionId:c.id, connectionName:c.name || c.id, provider:c.provider,
              valid:false, latencyMs:0, error:(e && e.message) || 'Test failed' };
          }
          summary.done++; if (results[i].valid) summary.passed++; else summary.failed++;
          paint(i + 1 < targets.length && !testCancel.current);
        }
        paint(false, true);
        const finishedAt = Date.now();
        // Badges expire instead of reading as current truth forever.
        setTimeout(() => setTestRun((r) => r && !r.running
          && r.finishedAt && Date.now() - r.finishedAt >= 10 * 60e3 ? null : r), 10 * 60e3 + 500);
        const openResults = () => setDrawer({ kind:'test', results:results.slice(),
          summary:{ ...summary }, mode:m || 'all', running:false,
          cancelled:testCancel.current, finishedAt });
        const summaryText = (testCancel.current ? 'Key test run cancelled · ' : 'Key tests (auth/quota/models, no messages sent): ')
          + summary.passed + ' passed, ' + summary.failed + ' failed of '
          + summary.done + ' tested';
        if (drawerRef.current || onboardRef.current) {
          // Never clobber a drawer/modal opened during the run (typed
          // keys live there). Results stay reachable from the toast
          // and from the finished-run bar.
          say(summaryText + ' — results are in the bar above the list',
            !summary.failed, 'View results', openResults);
        } else {
          openResults();
          say(summaryText, !summary.failed);
        }
        load(); });
      // Detail is breadcrumb-only: hide the host Providers/Local tab bar
      // on the in-page transition too (deep links omit it in app.js).
      const hostTabs = (show) => { const b = document.getElementById('ht-bar-providers');
        if (b) b.style.display = show ? '' : 'none'; };
      const openDetail = (id) => { setDetail(id); hostTabs(false);
        try { history.pushState(null, '', '/dashboard/providers/' + encodeURIComponent(id)); } catch (e) {} };
      const closeDetail = () => { setDetail(null); hostTabs(true);
        try { history.pushState(null, '', '/dashboard/providers'); } catch (e) {} };
      const nokey = data.conns.filter((c) => rowStatus(c, meta(c.provider)).k === 'nokey').length;
      const sub = data.loading && !data.conns.length ? 'Loading accounts…' : data.error ? 'Accounts unavailable'
        : [groups.length + ' configured provider' + (groups.length===1?'':'s'), data.conns.length + ' account' + (data.conns.length===1?'':'s'),
           data.modelCount ? data.modelCount + ' model' + (data.modelCount===1?'':'s') + ' routable' : '',
           nokey ? nokey + ' without a credential' : ''].filter(Boolean).join(' · ');
      const clearF = () => { setFilt({ cat:'', media:'', model:'', free:false }); };
      useEffect(() => { if (!pop) return;
        const onKey = (e) => { if (e.key === 'Escape') setPop(false); };
        const onDown = (e) => { if (!e.target.closest('.pv2-popwrap')) setPop(false); };
        document.addEventListener('keydown', onKey);
        document.addEventListener('mousedown', onDown);
        return () => { document.removeEventListener('keydown', onKey);
          document.removeEventListener('mousedown', onDown); }; }, [pop]);
      const qSynced = useRef(false);
      useEffect(() => { if (!qSynced.current) { qSynced.current = true; return; }
        const t = setTimeout(() => { try {
          const u = new URL(location.href);
          if (q.trim()) u.searchParams.set('search', q.trim());
          else u.searchParams.delete('search');
          history.replaceState(null, '', u.pathname + u.search); } catch (e) {} }, 400);
        return () => clearTimeout(t); }, [q]);

      // Compact upstream-quota rows. Trusted readings get one bar row;
      // failed / untrusted ones never render a bar (an error-only
      // reading carries 0 remaining by construction, which read as a
      // fake "0% left") — they group into one line per error below.
      // Defined before the return: Detail is a hoisted function below
      // it, so a const down there is still in its dead zone when
      // Detail renders (Eli's #285 rendered check caught exactly that).
      // Local-only readings (analytics refused, estimate from this
      // gateway's recorded burn) are trusted as estimates: backend
      // sets estimatedFresh only with real burn today, and the
      // error/note stays visible as the reason.
      const uqTrusted = (r) => (!!num(r.anchorFetchedAtMs)
        || (r.localOnly && !!r.estimatedFresh))
        && (r.estimatedRemainingToday == null || !!r.estimatedFresh);

      // Alive-only selection, mirroring the backend distribute: a
      // known-dead exit (last test failed) is never handed out;
      // recently-ok exits win outright; stale/untested exits are used
      // only when nothing is recently ok. Skips are counted so the UI
      // can say what was left out and why.
      const proxyLiveness = (x) => { const st = x && x.probe_state;
        if (st === 'ok') return 'alive';
        if (st === 'stale') return 'stale';
        if (st === 'failed' || (x && x.last_error)) return 'dead';
        const at = num(x && x.last_ok_ms);
        if (at) return Date.now() - at <= (num(x.probe_ok_ttl_ms) || 86400e3) ? 'alive' : 'stale';
        return 'untested'; };
      const alivePool = (list) => { const tagged = list.map((x) => ({ x, live: proxyLiveness(x) }));
        const alive = tagged.filter((t) => t.live === 'alive');
        const usable = alive.length ? alive : tagged.filter((t) => t.live !== 'dead');
        const skipped = { dead:0, stale:0, untested:0 };
        tagged.forEach((t) => { if (!usable.includes(t)) skipped[t.live]++; });
        return { usable: usable.map((t) => t.x),
          fallback: !alive.length && usable.length > 0, skipped,
          skippedTotal: skipped.dead + skipped.stale + skipped.untested }; };
      const skippedText = (s) => { if (!s) return ''; const parts = [];
        if (s.dead) parts.push(s.dead + ' dead');
        if (s.stale) parts.push(s.stale + ' stale');
        if (s.untested) parts.push(s.untested + ' untested');
        if (s.invalid) parts.push(s.invalid + ' invalid URL');
        const total = s.total != null ? num(s.total)
          : (s.dead || 0) + (s.stale || 0) + (s.untested || 0) + (s.invalid || 0);
        return total ? total + ' skipped (' + parts.join(' \u00b7 ') + ')' : ''; };
      // Built-in free lane (F-04): not a provider the user configured.
      // Opt-in seam: GET /v1/opencode-free optIn{enabled,source,
      // setting,envVar}; PATCH /v1/settings {free_lane:{enabled}}.
      // Older backend without optIn: label built-in, no toggle invented.
      const setFreeLane = (enabled) => act('freelane', async () => {
        await api('/v1/settings', { method:'PATCH',
          headers:{ 'content-type':'application/json' },
          body: JSON.stringify({ free_lane:{ enabled } }) });
        say(enabled ? 'Built-in free lane turned on — it may now contact OpenCode Zen'
          : 'Built-in free lane turned off — no free-lane traffic will be sent');
        load(); });
      const FreeLaneCard = () => { const fl = data.freeLane; if (!fl) return null;
        const oi = (fl.optIn && typeof fl.optIn === 'object') ? fl.optIn : null;
        const label = fl.label || 'OpenCode Zen (built-in free lane)';
        const budget = (fl.budget && typeof fl.budget === 'object') ? fl.budget : {};
        // Only these two fields name the ceiling; anything else is
        // unknown (null) and no cap line is shown — never invent one.
        const ceiling = budget.dailyLimitPerAccount ?? budget.dailyLimitPublic ?? null;
        const status = String(fl.status || '');
        return html`<section class="pv2-freelane" aria-label="Built-in free lane">
          <div class="pv2-foot"><span><b>${label}</b>
            <${Badge} title="Ships with the gateway; you did not add this provider">built-in · not your provider<//>
            ${oi ? html`<${Badge} tone=${oi.enabled ? 'ok' : ''} dot>${oi.enabled ? 'on' : 'off'}<//>`
              : status ? html`<${Badge}>${status}<//>` : null}</span>
            ${oi && oi.source !== 'env' && oi.source !== 'grandfathered'
              ? html`<label class="ui-switch"><span>${oi.enabled ? 'On' : 'Off'}</span>
                  <input type="checkbox" role="switch" checked=${!!oi.enabled}
                    disabled=${busy === 'freelane'}
                    aria-label="Built-in OpenCode Zen free lane"
                    onChange=${(e) => setFreeLane(e.currentTarget.checked)} /></label>` : null}
          </div>
          ${!oi ? html`<span class="ui-small ui-muted">A third-party free lane that ships
              with the gateway — not an account you configured. Its on/off choice is not
              reported by this gateway version yet.</span>`
            : oi.source === 'env' ? html`<span class="ui-small ui-muted">Pinned
                ${oi.enabled ? 'on' : 'off'} by the environment variable
                <span class="ui-mono">${oi.envVar || 'OMNIROUTE_FREE_LANE'}</span> — the
                toggle is disabled here; change the environment to change it.</span>`
            : oi.source === 'grandfathered' ? html`<span class="ui-small">This lane is
                <b>on because it was used before</b> — you never chose it. Keep it, or turn
                it off? Nothing is sent to OpenCode Zen while it is off.
                <span style="display:inline-flex;gap:6px;margin-left:8px">
                  <${Button} variant="ghost" sm disabled=${busy === 'freelane'}
                    onClick=${() => setFreeLane(true)}>Keep it on<//>
                  <${Button} variant="ghost" sm disabled=${busy === 'freelane'}
                    onClick=${() => setFreeLane(false)}>Turn it off<//></span></span>`
            : oi.source === 'default_off' && !oi.enabled ? html`<span class="ui-small">
                <b>Off — nothing has been sent to OpenCode Zen.</b> Turn it on only if you
                want prompts routed to this third-party free lane when you pick its models.</span>`
            : html`<span class="ui-small ui-muted">${oi.enabled
                ? 'On by your choice. Prompts you route to its models go to OpenCode Zen under its free terms.'
                : 'Off by your choice. No free-lane traffic is sent.'}</span>`}
          ${ceiling != null ? html`<span class="ui-small ui-muted">Daily cap ${ceiling}/day${budget.dailyLimitPerAccount != null ? ' per account' : ''} is${' '}
              <b>our local ceiling</b> to stay inside the free terms — not a provider-reported
              quota reading, so no provider-reported percentage is shown.</span>` : null}
          ${status === 'stale' ? html`<span class="ui-small ui-muted">Model list is stale
              (last known list still serving) — not an error.</span>` : null}
        </section>`; };
      pvLatest.Detail = Detail; pvLatest.List = List;
      pvLatest.ProviderDrawer = ProviderDrawer; pvLatest.ConnDrawer = ConnDrawer;
      pvLatest.ModelsDrawer = ModelsDrawer; pvLatest.ModelEditDrawer = ModelEditDrawer;
      pvLatest.ImportDrawer = ImportDrawer; pvLatest.BatchAdd = BatchAdd;
      pvLatest.Distribute = Distribute; pvLatest.Advanced = Advanced;
      pvLatest.ProvIcon = ProvIcon; pvLatest.OAuthDrawer = OAuthDrawer;
      return html`<div class="ui-page pv2-page">
        ${!dg && html`<${PageHeader} title="Providers" sub=${sub} actions=${html`
          <${Button} variant="ghost" icon="play_arrow" disabled=${busy === 'testall'}
            onClick=${() => batchTest('all', null)} title="Checks each enabled account's key (auth/quota/models) — sends no messages">Test all keys<//>
          <${Button} variant="ghost" icon="upload_file"
            onClick=${() => setDrawer({ kind:'import' })}>Import<//>`} />`}
        ${testRun && html`<div class="pv2-testbar" role="status" aria-live="polite">
          <span>${testRun.running ? 'Testing keys (no messages sent)' : 'Key tests' + (testRun.cancelled ? ' cancelled' : ' finished')
              + (testRun.finishedAt ? ' · ' + new Date(testRun.finishedAt).toLocaleTimeString([], { hour:'2-digit', minute:'2-digit' }) : '')}
            · <b>${testRun.summary.done}/${testRun.summary.total}</b>
            · ${testRun.summary.passed} passed${testRun.summary.failed ? ' · ' + testRun.summary.failed + ' failed' : ''}</span>
          <span class="track"><span class="fill" style=${'width:' + (testRun.summary.total ? Math.round(testRun.summary.done / testRun.summary.total * 100) : 0) + '%'}></span></span>
          ${testRun.running
            ? html`<${Button} variant="ghost" sm onClick=${() => { testCancel.current = true; }}>Cancel run<//>`
            : html`<${Button} variant="ghost" sm onClick=${() => setDrawer({ kind:'test',
                results:testRun.results || [], summary:testRun.summary, mode:testRun.mode,
                running:false, cancelled:testRun.cancelled, finishedAt:testRun.finishedAt })}>View results<//>
              <${Button} variant="ghost" sm onClick=${() => setTestRun(null)}>Dismiss<//>`}</div>`}
        ${dg && !dgKnown && !data.loading ? html`<div class="pv2-stack">
            <div><${Button} variant="ghost" sm icon="arrow_back" onClick=${closeDetail}>All providers<//></div>
            <${Empty} icon="search_off"
              text=${'No provider called ' + dg.id + ' — it may have been removed, or the link is wrong.'} />
          </div>`
        : dg ? html`<${DetailS} key=${dg.id} g=${dg} data=${data} busy=${busy} act=${act} load=${load}
            back=${closeDetail} testConn=${testConn} batchTest=${batchTest} openDrawer=${setDrawer} testRun=${testRun} />`
        : html`<div>
          <${Toolbar} label="Provider filters" wrap>
            <div class="pv2-search"><${Search} label="Search providers, accounts, models"
              placeholder="Search providers, accounts, models" value=${q} onInput=${setQ} /></div>
            <${Segmented} label="Account state" value=${mode} onChange=${setMode}
              options=${[{ value:'all', label:'All' }, { value:'configured', label:'Configured' },
                { value:'errors', label:'Errors' }]} />
            <span class="pv2-popwrap">
              <${Button} variant="ghost" icon="tune" ariaLabel="Provider filters"
                onClick=${() => setPop(!pop)}>
                Filters${fcount ? ' (' + fcount + ')' : ''}<//>
              ${pop && html`<div class="pv2-pop" role="dialog" aria-label="Provider filters">
                <${Field} id="pv2-f-cat" label="Category"><select class="ui-select" id="pv2-f-cat"
                  value=${filt.cat} onChange=${(e) => setFilt({ ...filt, cat:e.currentTarget.value })}>
                  ${CATS.map(([id, label]) => html`<option value=${id}>${label}</option>`)}</select><//>
                <${Field} id="pv2-f-media" label="Media"><select class="ui-select" id="pv2-f-media"
                  value=${filt.media} onChange=${(e) => setFilt({ ...filt, media:e.currentTarget.value })}>
                  ${MEDIA.map(([id, label]) => html`<option value=${id}>${label}</option>`)}</select><//>
                <${Field} id="pv2-f-model" label="Model contains">
                  <input class="ui-input" id="pv2-f-model" placeholder="e.g. sonnet" value=${filt.model}
                    onInput=${(e) => setFilt({ ...filt, model:e.currentTarget.value })} /><//>
                <label class="pv2-check"><input type="checkbox" checked=${filt.free}
                  onChange=${(e) => setFilt({ ...filt, free:e.currentTarget.checked })} />Free tier only</label>
                <div class="pv2-foot"><${Button} variant="ghost" sm onClick=${clearF}>Clear<//>
                  <${Button} variant="ghost" sm onClick=${() => setPop(false)}>Done<//></div>
              </div>`}
            </span><${Spacer} />
            <${Button} variant="primary" icon="add" title="Custom provider"
              onClick=${() => setDrawer({ kind:'provider', source:'custom' })}>Add custom provider<//>
          <//>
          ${data.loading && !data.conns.length ? html`<${Skeleton} rows=${4} label="Loading providers" />`
            : data.error && !data.conns.length ? html`<${ErrorBox} message=${'Could not load providers — ' + data.error} onRetry=${load} />`
            : html`<div>
                ${data.error && data.conns.length ? html`<div class="ui-error" role="alert">
                  Could not refresh providers (${data.error}) — showing the last good list.
                  <${Button} variant="ghost" sm onClick=${load}>Retry<//></div>` : null}
                ${data.enrichFailed && !data.error ? html`<p class="ui-small ui-muted" role="status">
                  Could not refresh ${(data.enrichFailedParts || []).join(', ') || 'some provider data'} — those figures are unknown or stale, not zero.</p>` : null}
                <${ListS} gs=${vis} av=${avail} /></div>`}
        </div>`}
        ${drawer && drawer.kind === 'provider' && html`<${ProviderDrawerS}
            key=${(drawer.provider || 'new') + ':' + (drawer.edit ? 'edit' : drawer.source || '')}
            drawer=${drawer} />`}
        ${drawer && drawer.kind === 'conn' && html`<${ConnDrawerS}
            key=${drawer.conn ? drawer.conn.id : 'new:' + (drawer.provider || '')}
            drawer=${drawer} />`}
        ${drawer && drawer.kind === 'models' && html`<${ModelsDrawerS}
            key=${drawer.conn.id} conn=${drawer.conn} />`}
        ${drawer && drawer.kind === 'model-edit' && html`<${ModelEditDrawerS}
            key=${drawer.provider + '/' + drawer.model} drawer=${drawer} />`}
        ${drawer && drawer.kind === 'import' && html`<${ImportDrawerS} />`}
        ${drawer && drawer.kind === 'oauth' && html`<${OAuthDrawerS}
            key=${drawer.provider + ':' + (drawer.conn ? drawer.conn.id : 'new')}
            drawer=${drawer} />`}
        ${drawer && drawer.kind === 'test' && (() => {
          const done = drawer.results.filter((r) => !r.pending && !r.running);
          const fails = done.filter((r) => !r.valid);
          const passes = done.filter((r) => r.valid);
          const skipped = drawer.results.length - done.length;
          const avg = passes.length
            ? Math.round(passes.reduce((a, r) => a + num(r.latencyMs), 0) / passes.length) : 0;
          const trow = (r) => html`<div class="pv2-trow" key=${r.connectionId || r.connectionName}>
            <span class="who" title=${r.connectionName || ''}>${r.connectionName || '—'}
              <span class="prov"> ${r.provider || ''}</span></span>
            <span><${Badge} tone=${r.valid ? 'ok' : 'err'} dot>${({ proven:'proven', key_bad:'key rejected',
              valid_quota:'valid · quota hit', inconclusive:'inconclusive' }[r.verdict])
              || (r.valid ? 'ok' : 'failed')}${r.model ? ' via ' + r.model : ''}${r.latencyMs ? ' · ' + r.latencyMs + 'ms' : ''}<//></span>
            ${!r.valid && (r.error || r.failureClass) && html`<span class="err">${[r.failureClass, r.httpStatus ? 'HTTP ' + r.httpStatus : ''].filter(Boolean).join(' · ')}${r.error ? ' — ' + r.error : ''}</span>`}
          </div>`;
          return html`<${Drawer} open title="Key test results"
          onClose=${() => setDrawer(null)}
          footer=${html`<${Button} variant="ghost" onClick=${() => setDrawer(null)}>Close<//>`}>
          <div class="pv2-stack">
            <div class="pv2-tsum">
              <${Badge} tone=${fails.length ? 'err' : 'ok'} dot>${drawer.summary.passed || 0}/${drawer.summary.done || 0} passed<//>
              ${fails.length ? html`<${Badge} tone="err">${fails.length} failed<//>` : null}
              ${avg ? html`<${Badge} title="Average latency of passing tests only">avg ok ${avg}ms<//>` : null}
              ${drawer.cancelled ? html`<${Badge} tone="warn">cancelled · ${skipped} not tested<//>` : null}
              <span class="ui-small ui-muted">key check (auth/quota/models, no messages sent) · ${drawer.mode === 'provider' ? 'this provider' : 'all providers'}</span>
            </div>
            ${done.length ? html`<div class="pv2-tres">
              ${fails.map(trow)}${passes.map(trow)}
            </div>` : html`<${Empty} icon="info" text="No account was tested." />`}
          </div><//>`; })()}
        ${testPick && (() => { const c = testPick.conn; const cand = testPick.cand || [];
          const chosen = cand.find((x) => x.model === testPick.model);
          return html`<${Drawer} open title=${'Test with message — ' + (c.name || c.id)}
            onClose=${() => setTestPick(null)}
            footer=${html`<${Button} variant="ghost" onClick=${() => setTestPick(null)}>Cancel<//>
              <${Button} variant="primary" disabled=${testPick.loading || !testPick.model.trim() || busy === 'test' + c.id}
                onClick=${() => { const m = testPick.model.trim(); setTestPick(null);
                  testConn(c, 'message', m); }}>Send 1-token test<//>`}>
            <div class="pv2-stack">
              <p class="ui-small" style="margin:0">This sends <b>one minimal message (1 token)</b>
                through this account to the model below. It may count against that
                model's quota. The plain <b>Test key</b> button sends no message at all.</p>
              ${testPick.loading ? html`<p class="ui-small ui-muted" role="status" style="margin:0">Loading candidate models for this account…</p>`
              : cand.length ? html`<${Field} id="pv2-test-model" label="Model to probe"
                  help=${chosen && chosen.free
                    ? 'Default is the cheapest free model we know for this account.'
                    : 'No free model is known for this account, so the default is its first listed model — pick another if you prefer.'}>
                  <select class="ui-select" id="pv2-test-model" value=${testPick.model}
                    onChange=${(e) => setTestPick({ ...testPick, model:e.currentTarget.value })}>
                    ${cand.map((x) => html`<option value=${x.model}>${x.model}${x.free ? ' · free' : ''}${x.own ? ' · on this account' : ' · directory only, may not be on this account'}</option>`)}
                  </select><//>`
                : html`<${Field} id="pv2-test-model" label="Model to probe"
                    help="No candidate models are known for this account yet — type one it can serve, or sync its models first. A model it cannot serve proves nothing about the key.">
                    <input class="ui-input" id="pv2-test-model" value=${testPick.model}
                      placeholder="model id" spellcheck="false"
                      onInput=${(e) => setTestPick({ ...testPick, model:e.currentTarget.value })} /><//>`}
              ${testPick.note && html`<p class="ui-small ui-muted" role="status" style="margin:0">${testPick.note}</p>`}
              <p class="ui-small ui-muted" style="margin:0">Reading the result: <b>proven</b> = a
                model answered; <b>key rejected</b> = 401/403; <b>valid, rate-limited</b> = 429;
                <b>inconclusive</b> = no candidate proved it either way.</p>
            </div><//>`; })()}
        ${onboard && OnboardModal()}
      </div>`;

      function CatalogSection() {
        const facets = cat.facets || {};
        const fcount2 = catF.cats.length + catF.caps.length + catF.tags.length
          + (catF.key ? 1 : 0) + (catF.card ? 1 : 0) + (catF.q.trim() ? 1 : 0)
          + (catF.status !== 'active' ? 1 : 0) + (catF.hideConnected ? 1 : 0);
        const chip = (label, count, pressed, onClick) => html`
          <button type="button" class="pv2-fchip" aria-pressed=${pressed ? 'true' : 'false'}
            onClick=${onClick}>${label}${count != null ? html`<span class="n">${count}</span>` : null}</button>`;
        const groupFor = (p) => groups.find((g) => g.id === p.id
          || g.id === 'openai-compatible-' + p.id
          || g.conns.some((c) => arr(p.connectionIds).includes(c.id)));
        const tagChips = Object.entries(facets.tags || {})
          .filter(([t]) => !['permanent','keyless','credits','trial','unknown','key-required',
            'no-key','card-required','no-card','vision','thinking','tools'].includes(t))
          .sort((a, b) => b[1] - a[1]).slice(0, 14);
        const card = (p) => {
          const grp = p.connected ? groupFor(p) : null;
          const caps = p.capabilities || {};
          const tags = arr(p.tags).filter((t) => !arr(p.categories).includes(t)).slice(0, 4);
          const desc = p.description || 'No description in the catalog yet.';
          const adding = busy === 'cat-add-' + p.id;
          return html`<article class="pv2-tile pv2-cat-tile" key=${p.id}
              onClick=${(e) => { if (!e.target.closest('button, a')) catalogDetailClick(p); }}>
            <div class="pv2-tile-top"><span class="pv2-logo">
                <span class="pv2-logo-text" aria-hidden="true">${(p.name || p.id || '?').slice(0, 2)}</span></span>
              <div class="pv2-grow"><h3 title=${p.id}><button type="button" class="pv2-tiletitle"
                aria-label=${(p.name || p.id) + ' — catalog details'}
                onClick=${() => catalogDetailClick(p)}>${p.name || p.id}</button></h3>
                <span class="ui-small ui-muted">${keyLine(p)} · ${cardLine(p).toLowerCase()}</span></div>
              ${p.status === 'discontinued'
                ? html`<${Badge} tone="err">retired<//>`
                : html`<${Badge} tone=${catTone(p.category)}>${catLabel(p.category)}<//>`}
            </div>
            <p class=${'pv2-desc' + (p.description ? '' : ' pv2-desc-empty')} title=${desc}>${desc}</p>
            <div class="pv2-quota" title=${quotaLine(p) + ' · ' + resetLine(p)}>
              ${quotaParts(p).length ? quotaLine(p) : html`<span>${quotaLine(p)}</span>`}</div>
            <div class="pv2-chips">
              ${p.connected ? html`<${Badge} dot title="An account is configured for this provider; that alone does not prove it answers">configured<//>`
                : html`<${Badge} title="Catalog entry only — not added, so none of its models can route yet">directory · not added<//>`}
              ${familyOf(p.id) ? html`<${Badge}>${familyOf(p.id)}<//>` : null}
              ${caps.maxContext ? html`<${Badge} title="Largest known context window">ctx ${fmtCompactN(caps.maxContext)}<//>` : null}
              ${caps.vision === true && html`<${Badge}>vision<//>`}
              ${caps.thinking === true && html`<${Badge}>thinking<//>`}
              ${caps.tools === true && html`<${Badge}>tools<//>`}
              ${tags.map((t) => html`<${Badge} key=${t} title=${t}>${tagLabel(t)}<//>`)}
              ${p.stale && html`<${Badge} tone="warn">stale data<//>`}
            </div>
            <div class="pv2-foot">
              <span class="ui-small ui-muted">${num(p.activeModelCount)} free models · ${resetLine(p).toLowerCase()}</span>
              ${grp || p.connected
                ? html`<${Button} variant="ghost" sm onClick=${() => openDetail(grp ? grp.id : p.id)}>Open<//>`
                : p.status === 'discontinued'
                  ? html`<${Button} variant="ghost" sm disabled>Retired<//>`
                  : html`<${Button} variant="primary" sm icon="add" disabled=${adding}
                      onClick=${() => catalogAddClick(p)}>${adding ? 'Adding…' : 'Add'}<//>`}
            </div>
          </article>`; };
        const catOpen = phoneOpen.catalog || !!(q.trim() || catF.q.trim());
        return html`<section class=${'pv2-sec' + (catOpen ? '' : ' pv2-phone-collapsed')} aria-label="Free provider catalog">
          <div class="pv2-sechead"><h2>Free provider catalog</h2>
            <span class="ui-muted">${cat.total} in free catalog · directory entries, not routable until added</span>
            ${!(q.trim() || catF.q.trim()) && html`<button type="button" class="ui-btn ghost sm pv2-phone-toggle" aria-expanded=${phoneOpen.catalog ? 'true' : 'false'}
              onClick=${() => setPhoneOpen((s) => ({ ...s, catalog:!s.catalog }))}>${phoneOpen.catalog ? 'Hide catalog' : 'Show catalog'}</button>`}
            ${!catOpen && html`<span class="ui-small ui-muted pv2-phone-hint">Collapsed on this screen size — search above, or tap Show catalog.</span>`}</div>
          <div class="pv2-phone-body">
          <div class="pv2-cat-tools">
            <div class="pv2-search"><${Search} label="Search the free catalog"
              placeholder="Search catalog providers, models…" value=${catF.q}
              onInput=${(v) => setCatF({ ...catF, q:v })} /></div>
            <select class="ui-select" aria-label="Sort catalog" value=${catF.sort} style="width:auto"
              onChange=${(e) => setCatF({ ...catF, sort:e.currentTarget.value })}>
              <option value="category">Best free terms first</option>
              <option value="name">Name</option>
              <option value="models">Most free models</option>
              <option value="recent">Recently seen</option>
            </select>
            ${chip('Hide configured', null, catF.hideConnected,
              () => setCatF({ ...catF, hideConnected:!catF.hideConnected }))}
            ${chip('Include retired', null, catF.status !== 'active',
              () => setCatF({ ...catF, status: catF.status === 'active' ? 'all' : 'active' }))}
            ${fcount2 > 0 && html`<${Button} variant="ghost" sm
              onClick=${() => setCatF({ q:'', cats:[], caps:[], tags:[], key:'', card:'',
                sort:'category', status:'active', hideConnected:true })}>
              Clear filters (${fcount2})<//>`}
          </div>
          <div class="pv2-chiprow" role="group" aria-label="Filter by free terms">
            <span class="pv2-chip-label">Terms</span>
            ${['permanent','keyless','credits','trial','unknown'].map((c) =>
              chip(catLabel(c), (facets.categories || {})[c], catF.cats.includes(c),
                () => setCatF({ ...catF, cats:toggleIn(catF.cats, c) })))}
          </div>
          <div class="pv2-chiprow" role="group" aria-label="Filter by capability, key and card">
            <span class="pv2-chip-label">Can do</span>
            ${['vision','thinking','tools','image','audio','video','embeddings'].map((c) =>
              chip(c, (facets.capabilities || {})[c], catF.caps.includes(c),
                () => setCatF({ ...catF, caps:toggleIn(catF.caps, c) })))}
            <span class="pv2-chip-label">Key</span>
            ${[['false','no key'],['true','key required'],['unknown','key unknown']].map(([v, label]) =>
              chip(label, (facets.keyRequired || {})[v], catF.key === v,
                () => setCatF({ ...catF, key: catF.key === v ? '' : v })))}
            <span class="pv2-chip-label">Card</span>
            ${[['false','no card'],['true','card required'],['unknown','card unknown']].map(([v, label]) =>
              chip(label, (facets.cardRequired || {})[v], catF.card === v,
                () => setCatF({ ...catF, card: catF.card === v ? '' : v })))}
          </div>
          ${tagChips.length > 0 && html`<div class="pv2-chiprow" role="group" aria-label="Filter by tag">
            <span class="pv2-chip-label">Tags</span>
            ${tagChips.map(([t, n]) => chip(tagLabel(t), n, catF.tags.includes(t),
              () => setCatF({ ...catF, tags:toggleIn(catF.tags, t) })))}
          </div>`}
          ${cat.loading && !cat.providers.length
            ? html`<${Skeleton} rows=${4} label="Loading free catalog" />`
            : cat.error && !cat.providers.length
              ? html`<${ErrorBox} message=${'Could not load the free catalog — ' + cat.error}
                  onRetry=${() => loadCatalog(catF, 0, false)} />`
              : !cat.providers.length
                ? html`<${Empty} icon="search_off" text="No catalog provider matches these filters."
                    action=${html`<${Button} variant="ghost"
                      onClick=${() => setCatF({ q:'', cats:[], caps:[], tags:[], key:'', card:'',
                        sort:'category', status:'active', hideConnected:true })}>Clear filters<//>`} />`
                : html`<div>
                    <div class="pv2-cat-grid">${cat.providers.map(card)}</div>
                    ${cat.error ? html`<div class="ui-error" role="alert">Could not load more
                      catalog providers (${cat.error}).
                      <${Button} variant="ghost" sm onClick=${() => loadCatalog(catF, cat.offset, false)}>Retry<//></div>` : null}
                    <div class="pv2-pager" style="border-top:0">
                      <span class="ui-small ui-muted">Showing ${cat.providers.length} of ${cat.total}</span>
                      ${cat.hasMore && html`<${Button} variant="ghost" sm disabled=${cat.moreBusy}
                        onClick=${() => loadCatalog(catF, cat.offset + 24, true)}>
                        ${cat.moreBusy ? 'Loading…' : 'Show more'}<//>`}
                    </div>
                  </div>`}
          </div>
        </section>`;
      }

      function OnboardModal() {
        const o = onboard;
        // Detail fields win, but list-row fields the detail payload does
        // not repeat (executor/ToS/provenance during rollout) stay visible.
        const p = { ...o.p, ...(o.detail || {}) };
        const close = () => { if (!onboard.busy) setOnboard(null); };
        const setO = (patch) => setOnboard((x) => x ? { ...x, ...patch } : x);
        const executor = executorOnly(p);
        // Unknown key requirement stays optional: requiring a key the
        // catalog never said was needed traps keyless providers.
        const needsKey = !executor && p.authType !== 'none' && p.keyRequired === true;
        const keyOptional = !executor && p.authType !== 'none' && p.keyRequired == null;
        const needsBase = !executor && !p.resolvedBaseUrl;
        const signup = typeof safeHttpUrl === 'function'
          ? safeHttpUrl(p.signupUrl || p.websiteUrl) : null;
        const tosEvidence = typeof safeHttpUrl === 'function'
          ? safeHttpUrl(p.tosEvidenceUrl)
          : (/^https?:\/\//.test(String(p.tosEvidenceUrl || '')) ? p.tosEvidenceUrl : null);
        const hasTosDetail = !!(p.tosReason || tosEvidence);
        const provLine = provenanceLine(p);
        const submit = async () => {
          if (executor) { setO({ error:executorLine }); return; }
          if (needsKey && !o.key.trim()) { setO({ error:'Paste your API key first.' }); return; }
          if (needsBase && !o.base.trim()) { setO({ error:'No catalog base URL — paste its API root.' }); return; }
          if (!needsBase && p.resolvedBaseUrl && !o.base.trim()) {
            setO({ error:'Clearing the catalog base URL is not supported — restore it or paste another API root. Nothing was sent.' });
            return; }
          if (isInternalUrl(o.base) && !o.allowInternal) {
            setO({ error:'That base URL is on your own machine/network. Tick “Allow internal address” below if that is deliberate, then add again. Nothing was sent.' });
            return; }
          setO({ busy:true, error:'' });
          try {
            const body = { probe:o.probe };
            if (o.key.trim()) body.apiKey = o.key.trim();
            if (o.base.trim() && o.base.trim() !== (p.resolvedBaseUrl || '')) body.baseUrl = o.base.trim();
            else if (needsBase) body.baseUrl = o.base.trim();
            if (o.allowInternal) body.allowInternal = true;
            const r = await onboardAdd(o.p, body);
            setO({ busy:false, result:r, key:'' });
            say((p.name || p.id) + ' added');
          } catch (e) { setO({ busy:false, error:friendlyErr(e) || 'Onboarding failed' }); } };
        const facts = html`<dl class="pv2-facts">
          <dt>Free terms</dt><dd>${catLabel(p.category)}${arr(p.categories).length > 1
            ? ' (also: ' + arr(p.categories).filter((c) => c !== p.category).map(catLabel).join(', ') + ')' : ''}</dd>
          <dt>Quota</dt><dd>${quotaLine(p)}</dd>
          <dt>Reset</dt><dd>${resetLine(p)}</dd>
          <dt>Card</dt><dd>${cardLine(p)}</dd>
          <dt>Key</dt><dd>${keyLine(p)}${p.authType ? ' (' + p.authType + ')' : ''}</dd>
          ${hasTosDetail && html`<dt>ToS</dt><dd>ToS: ${p.tos || 'see reason'}${p.tosReason
            ? ' — ' + p.tosReason : ''}${tosEvidence
            ? html` (<a href=${tosEvidence} target="_blank" rel="noreferrer"
                title=${tosEvidence}>source</a>)` : ''}</dd>`}
          <dt>Base URL</dt><dd>${executor
            ? html`<span>${executorLine}</span>${(provOf(p) && provOf(p).root) || p.resolvedBaseUrl
                ? html`<br /><span class="ui-small ui-muted">Catalog endpoint:{' '}
                    <span class="ui-mono">${(provOf(p) && provOf(p).root) || p.resolvedBaseUrl}</span></span>` : ''}`
            : html`<span class="ui-mono">${baseLine(p)}</span>`}${provLine
            ? html`<br /><span class="ui-small ui-muted">${provLine}</span>` : ''}</dd>
          <dt>Free models</dt><dd>${num(p.activeModelCount)} active${p.modelCount != null && num(p.modelCount) !== num(p.activeModelCount)
            ? ' of ' + num(p.modelCount) + ' in catalog' : ''}</dd>
          ${arr(p.tags).filter((t) => !(hasTosDetail && String(t).indexOf('tos:') === 0)).length > 0
            && html`<dt>Tags</dt><dd>${arr(p.tags)
              .filter((t) => !(hasTosDetail && String(t).indexOf('tos:') === 0))
              .map(tagLabel).join(' · ')}</dd>`}
          ${signup && html`<dt>Signup</dt><dd><a href=${signup} target="_blank" rel="noreferrer" aria-label="External link (opens in new tab)">${signup}</a></dd>`}
        </dl>`;
        const models = arr(p.models).slice().sort((a, b) =>
          (a.status === 'discontinued') - (b.status === 'discontinued')
          || String(a.id).localeCompare(String(b.id)));
        // Retired models stay in the detail payload for provenance, but
        // are hidden by default so the list shows what can actually run.
        const retiredModels = models.filter((m) => m.status === 'discontinued');
        const visibleModels = o.showRetired ? models
          : models.filter((m) => m.status !== 'discontinued');
        const result = o.result;
        const counts = (result && result.probeBudget && result.probeBudget.counts) || {};
        return html`<div class="pv2-modal-scrim"
            onClick=${(e) => { if (e.target === e.currentTarget) close(); }}
            onKeyDown=${(e) => { if (e.key === 'Escape') close(); }}>
          <div class="pv2-modal" role="dialog" aria-modal="true" tabindex="-1"
              ref=${(el) => { if (el && !el.dataset.focused) { el.dataset.focused = '1'; el.focus(); } }}
              aria-label=${(o.mode === 'add' ? 'Add ' : '') + (p.name || p.id)}>
            <div class="pv2-tile-top">
              <span class="pv2-logo"><span class="pv2-logo-text" aria-hidden="true">
                ${(p.name || p.id || '?').slice(0, 2)}</span></span>
              <div class="pv2-grow"><h2>${p.name || p.id}</h2>
                <span class="ui-small ui-muted ui-mono">${p.id}</span></div>
              ${p.status === 'discontinued'
                ? html`<${Badge} tone="err">retired<//>`
                : html`<${Badge} tone=${catTone(p.category)}>${catLabel(p.category)}<//>`}
              <${IconButton} icon="close" title="Close" disabled=${o.busy} onClick=${close} />
            </div>
            ${p.description && html`<p class="pv2-desc">${p.description}</p>`}
            ${o.detailLoading && html`<p class="ui-small ui-muted">Loading catalog detail…</p>`}
            ${facts}
            ${o.mode === 'detail' && models.length > 0 && html`<div>
              <div style="display:flex;align-items:center;justify-content:space-between;gap:var(--sp-2);flex-wrap:wrap">
                <div class="ui-eyebrow">Catalog models (${visibleModels.length})</div>
                ${retiredModels.length > 0 && html`<button type="button" class="pv2-fchip"
                    aria-pressed=${o.showRetired ? 'true' : 'false'}
                    onClick=${() => setO({ showRetired:!o.showRetired })}>
                    ${o.showRetired ? 'Hide retired' : 'Show retired'} (${retiredModels.length})</button>`}
              </div>
              ${visibleModels.length > 0
                ? html`<div class="pv2-modal-models">${visibleModels.slice(0, 60).map((m) => html`
                    <div key=${m.id}><span class="ui-mono">${m.id}</span>
                      <span class="ui-muted"> · ${m.status === 'discontinued' ? 'retired' : catLabel(m.category)}
                      ${m.context ? ' · ctx ' + fmtCompactN(m.context) : ''}
                      ${m.vision === true ? ' · vision' : ''}${m.thinking === true ? ' · thinking' : ''}</span></div>`)}
                  </div>`
                : html`<p class="ui-small ui-muted" style="margin:0">No active catalog models —
                    ${retiredModels.length} retired hidden.</p>`}
              ${visibleModels.length > 60 && html`<span class="ui-small ui-muted">
                …and ${visibleModels.length - 60} more in the catalog.</span>`}
            </div>`}
            ${o.error && html`<div class="ui-error" role="alert">${o.error}</div>`}
            ${result && html`<div class="pv2-verdict" role="status">
              <b>Added — ${arr(result.connection && result.connection.models).length} models routable</b>
              <span>${Object.entries(counts).map(([k, v]) => v + ' ' + k).join(' · ') || 'not probed'}
                ${result.discovery && result.discovery.attempted
                  ? ' · discovery ' + (result.discovery.ok ? 'ok (' + num(result.discovery.modelCount) + ' listed)' : 'failed, catalog list used') : ''}</span>
              ${arr(result.warnings).map((w) => html`<span key=${w}>${w}</span>`)}
              ${result.quota && arr(result.quota.unenforced).length > 0 && html`<span>
                Reported, not enforced as a limit: ${arr(result.quota.unenforced).map((u) =>
                  typeof u === 'string' ? u
                    : fmtCompactN(u.amount) + ' ' + (u.kind || '') + (u.note ? ' — ' + u.note : '')).join('; ')}</span>`}
            </div>`}
            ${o.mode === 'add' && !result && executor
              && html`<div class="pv2-verdict" role="status"><span>${executorLine}</span></div>`}
            ${o.mode === 'add' && !result && !executor && html`<div class="pv2-stack">
              <p class="ui-small ui-muted" style="margin:0">A <b>provider</b> is the service (where requests
                go); an <b>account</b> is your login/key for it. This adds the provider
                ${(needsKey || keyOptional) ? 'and one account holding the API key below' : 'and one keyless account'}
                — you can add more accounts later in its detail page.</p>
              ${(needsKey || keyOptional) && html`<${Field} id="pv2-ob-key"
                  label=${keyOptional ? 'API key (optional — requirement unknown)' : 'API key'}
                  help="Stored with the account; shown masked after saving.">
                  <input class="ui-input" id="pv2-ob-key" type="password" autocomplete="off"
                    spellcheck="false" placeholder="sk-…" value=${o.key} autoFocus
                    onInput=${(e) => setO({ key:e.currentTarget.value })} /><//>`}
              ${needsBase
                ? html`<${Field} id="pv2-ob-base" label="Base URL"
                    help=${baseLine(p)}>
                    <input class="ui-input" id="pv2-ob-base" spellcheck="false"
                      placeholder="https://api.example.com/v1" value=${o.base}
                      onInput=${(e) => setO({ base:e.currentTarget.value })} /><//>`
                : html`<details class="pv2-adv"><summary>Base URL (catalog)</summary>
                    <div class="pv2-stack" style="margin-top:var(--sp-3)">
                      <${Field} id="pv2-ob-base2" label="Base URL override"
                        help=${'Catalog: ' + baseLine(p) + '. Your key goes to the host you set here.'}>
                        <input class="ui-input" id="pv2-ob-base2" spellcheck="false" value=${o.base}
                          onInput=${(e) => setO({ base:e.currentTarget.value })} /><//>
                    </div></details>`}
              ${isInternalUrl(o.base) && html`<div class="pv2-internal" role="note">
                  <b>This is a local/private address</b>
                  <span class="ui-small">The gateway refuses to dial loopback/LAN addresses
                    unless you allow it deliberately. Tick this only for a gateway you
                    run yourself (Ollama, LM Studio, …).</span>
                  <label class="pv2-check"><input type="checkbox" checked=${!!o.allowInternal}
                    onChange=${(e) => setO({ allowInternal:e.currentTarget.checked })} />
                    Allow internal address for this provider</label>
                  ${!o.allowInternal && html`<span class="ui-small" style="color:var(--ui-warn)">
                    Without this, adding will be refused.</span>`}
                </div>`}
              <label class="pv2-check"><input type="checkbox" checked=${o.probe}
                onChange=${(e) => setO({ probe:e.currentTarget.checked })} />
                Probe models before routing (max 20)</label>
            </div>`}
            <div class="pv2-foot">
              <${Button} variant="ghost" disabled=${o.busy} onClick=${close}>${result ? 'Done' : 'Cancel'}<//>
              ${result
                ? html`<${Button} variant="primary" onClick=${() => {
                    const target = (result.connection && result.connection.provider) || p.id;
                    close(); openDetail(target); }}>Open provider<//>`
                : o.mode === 'detail'
                  ? (p.connected
                      ? html`<${Button} variant="primary" onClick=${() => {
                          const grp = groups.find((g) => g.id === p.id
                            || g.id === 'openai-compatible-' + p.id
                            || g.conns.some((c) => arr(p.connectionIds).includes(c.id)));
                          close(); openDetail(grp ? grp.id : p.id); }}>Open provider<//>`
                      : p.status === 'discontinued'
                        ? html`<${Button} variant="primary" disabled>Retired — cannot add<//>`
                        : executor
                          ? html`<${Button} variant="primary" disabled>Executor required — cannot add yet<//>`
                          : html`<${Button} variant="primary" icon="add"
                              onClick=${() => { close(); catalogAddClick(p); }}>Add provider<//>`)
                  : executor
                    ? html`<${Button} variant="primary" disabled>Executor required — cannot add yet<//>`
                    : html`<${Button} variant="primary" icon="add" disabled=${o.busy} onClick=${submit}>
                        ${o.busy ? 'Adding…' : 'Add provider'}<//>`}
            </div>
          </div>
        </div>`;
      }

      function List({ gs, av }) {
        const total = new Set([...gs.map((g) => g.id), ...av.map((p) => p.id), ...data.catalog.map((p) => p.id)]).size;
        const bad = data.conns.filter((c) => ['err','nokey','cooldown','auth','credits'].includes(rowStatus(c, meta(c.provider)).k)).length;
        const models = new Set(); gs.forEach((g) => arr(g.p.models).forEach((m) => models.add(g.id + '/' + m)));
        const isOauth = (g) => g.p.auth === 'oauth' || g.p.category === 'oauth';
        const keyed = gs.filter((g) => !isOauth(g));
        const oauth = gs.filter(isOauth);
        const tile = (g) => { const p = g.p, cd = num(p.cooldownMs);
          const synced = g.conns.map(cSynced).filter(Boolean);
          const quota = data.quotas[g.id] || {};
          const egress = g.conns.filter((c) => cProxy(c)).length;
          const lastErr = (g.conns.find((c) => c.last_error) || {}).last_error || '';
          const status = g.st.err
            ? g.st.err + (g.st.err === 1 ? ' error' : ' errors') + (g.st.ok ? ' · ' + g.st.ok + ' configured' : '')
            : g.st.ok ? g.st.ok + ' configured' : 'Disabled';
          // Real routable models: union across accounts (manual + synced,
          // hidden excluded), then catalogue, then /v1/models — cached
          // per data load (tileModels), not rebuilt per keystroke.
          const { modelList, hiddenN } = tileModels(g);
          const testAgg = (() => { if (!testRun) return null;
            let pass = 0, fail = 0, live = 0;
            g.conns.forEach((c) => { const r = testRun.byId[c.id]; if (!r) return;
              if (r.running || r.pending) live++; else if (r.valid) pass++; else fail++; });
            return (pass || fail || live) ? { pass, fail, live } : null; })();
          const kinds = {}; g.conns.forEach((c) => { const k = rowStatus(c, p).k;
            kinds[k] = (kinds[k] || 0) + 1; });
          const probedOk = g.conns.filter((c) => c.last_probe_ok === true).length;
          const proto = protocolOf(g.id);
          const protoShort = proto.indexOf('catalog does not report') >= 0 ? ''
            : proto.replace(' (Anthropic Messages)', '').replace('-compatible', '');
          const connBase = g.conns.map(cBase).find(Boolean) || '';
          const host = (needsBaseOf(p) ? connBase : (p.baseUrl || connBase))
            .replace(/^https?:\/\//, '').replace(/\/.*$/, '');
          const names = g.conns.map((c) => c.name || c.id).filter(Boolean);
          const qPct = quota.cutoff > 0 && quota.windowHits != null
            ? Math.min(100, Math.round(100 * num(quota.windowHits) / num(quota.cutoff))) : null;
          // Tightest upstream account-quota window, when reported.
          let tight = null;
          g.conns.forEach((c) => { const a = data.acct[c.id];
            arr(a && a.windows).forEach((w) => {
              // A window whose reset instant already passed is
              // history, not a current reading: its percent must not
              // become the tile's tightest quota. No reset reported =
              // unknown expiry, stays eligible — never invented.
              const rawReset = w && (w.resetsAtMs ?? w.resetAtMs);
              const reset = typeof rawReset === 'boolean' ? null : Number(rawReset);
              if (reset != null && Number.isFinite(reset) && reset > 0 && reset <= Date.now()) return;
              if (w && w.remainingPercent != null
                && (!tight || num(w.remainingPercent) < num(tight.remainingPercent))) tight = w; }); });
          // Green is earned by a passing key test, not by configuration.
          const tone = g.st.err ? 'err' : cd > 0 || quota.severity === 'warning' ? 'warn'
            : g.st.ok && probedOk >= g.st.ok ? 'ok' : '';
          const tickCls = (k, c) => k === 'ok'
            ? (c && c.last_probe_ok === true ? 'ok' : 'off')
            : k === 'off' ? 'off' : k === 'cooldown' ? 'warn' : 'err';
          const ticks = g.conns.length <= 28
            ? g.conns.map((c) => tickCls(rowStatus(c, p).k, c))
            : (() => { const classes = [['ok', probedOk], ['err', g.st.err],
                  ['off', g.st.off + Math.max(0, g.st.ok - probedOk)]]
                  .filter(([, n]) => n > 0);
                const alloc = classes.map(([k, n]) => { const exact = 28 * n / g.conns.length;
                  return { k, n: Math.floor(exact), frac: exact - Math.floor(exact) }; });
                let left = 28 - alloc.reduce((s, a) => s + a.n, 0);
                alloc.slice().sort((a, b) => b.frac - a.frac)
                  .forEach((a) => { if (left > 0) { a.n++; left--; } });
                alloc.forEach((a) => { if (!a.n) { a.n = 1;
                  alloc.slice().sort((x, y) => y.n - x.n)[0].n--; } });
                return alloc.flatMap((a) => Array(a.n).fill(a.k)); })();
          const allOff = !g.st.ok && !g.st.err && g.st.off > 0;
          const hasFacts = kinds.auth || kinds.credits || kinds.nokey || g.st.off || p.inFlight
            || egress || (synced.length && synced.length < g.conns.length)
            || quota.balance != null || tight;
          return html`<article class=${'pv2-tile pv2-prov-tile' + (allOff ? ' off' : '')} key=${g.id}
              onClick=${(e) => { if (!e.target.closest('button, a')) openDetail(g.id); }}>
            <div class="pv2-tile-top"><span class="pv2-logo"><${ProvIconS} p=${p} /></span>
              <div class="pv2-grow"><h3 title=${g.id}><button type="button" class="pv2-tiletitle"
                aria-label=${'Open ' + (p.name || g.id) + ' — ' + status + ', ' + g.conns.length + ' accounts, ' + modelList.length + ' models'}
                onClick=${() => openDetail(g.id)}>${p.name || g.id}</button></h3>
                <div class="pv2-sub" title=${[proto, host, g.id].filter(Boolean).join(' · ')}>
                  <span class="ui-mono">${prefixOf(g.id)}/</span>${protoShort ? ' · ' + protoShort : ''}${host ? ' · ' + host : needsBaseOf(p) ? ' · base URL not set' : ''}</div></div>
              <${Badge} tone=${tone} dot>${status}<//></div>
            <div class="pv2-health" role="img"
                aria-label=${g.st.ok + ' configured, ' + g.st.err + ' in error, ' + g.st.off + ' disabled of ' + g.conns.length + ' accounts'}>
              ${ticks.map((t, i) => html`<i class=${t} key=${i}></i>`)}</div>
            <dl class="pv2-metrics">
              <div><dt>Accounts</dt><dd>${g.st.ok}<span class="ui-muted">/${g.conns.length}</span></dd></div>
              <div><dt>Models</dt><dd>${modelList.length || '—'}</dd></div>
              <div><dt title="Accounts in an error state, not failed requests">In error</dt><dd class=${g.st.err ? 'pv2-err' : 'zero'}>${g.st.err}</dd></div>
              <div><dt>${cd > 0 ? 'Cooldown' : 'Last sync'}</dt>
                <dd title=${synced.length ? abs(Math.max(...synced)) : 'No account has synced models yet'}>
                  ${cd > 0 ? fmtDur(cd) : synced.length ? rel(Math.max(...synced)) : 'never'}</dd></div>
            </dl>
            <div class="pv2-mid">
            <div class="pv2-tilefacts">
              ${kinds.auth ? html`<span class="bad"><b>${kinds.auth}</b> auth rejected</span>` : null}
              ${kinds.credits ? html`<span class="bad"><b>${kinds.credits}</b> credits out</span>` : null}
              ${kinds.nokey ? html`<span class="bad"><b>${kinds.nokey}</b> no key</span>` : null}
              ${tight ? html`<span class=${num(tight.remainingPercent) <= 10 ? 'bad' : num(tight.remainingPercent) <= 30 ? 'warn' : ''}>
                tightest quota <b>${Math.round(num(tight.remainingPercent))}% left</b>${tight.kind ? ' (' + tight.kind + ')' : ''}</span>` : null}
              ${quota.balance != null ? html`<span>balance <b>${quota.balance}${quota.currency ? ' ' + quota.currency : ''}</b>${quota.balanceScope === 'provider' ? ' shared, counted once' : ''}</span>` : null}
              ${quota.comboUsage && num(quota.comboUsage.count) ? html`<span>used by <b>${quota.comboUsage.count} combo${num(quota.comboUsage.count) === 1 ? '' : 's'}</b>${arr(quota.comboUsage.combos).length ? ' (' + arr(quota.comboUsage.combos).slice(0, 3).join(', ') + ')' : ''}</span>` : null}
              ${num(quota.coolingAccounts) ? html`<span class="warn"><b>${quota.coolingAccounts}</b> cooling${quota.cooldownReason ? ' (' + quota.cooldownReason + ')' : ''}</span>` : null}
              ${g.st.off ? html`<span><b>${g.st.off}</b> disabled</span>` : null}
              ${p.inFlight ? html`<span><b>${p.inFlight}</b> in flight</span>` : null}
              ${egress ? html`<span><b>${egress}</b> via proxy</span>` : null}
              ${synced.length && synced.length < g.conns.length
                ? html`<span><b>${synced.length}/${g.conns.length}</b> synced</span>` : null}
              ${testAgg ? html`<span class=${testAgg.fail ? 'bad' : ''}>tests <b>${testAgg.live ? testAgg.live + ' running' : testAgg.pass + ' ok' + (testAgg.fail ? ' · ' + testAgg.fail + ' failed' : '')}</b>${testRun.finishedAt ? ' · ' + rel(testRun.finishedAt) : ''}</span>` : null}
              ${!hasFacts && !testAgg ? html`<span>${!g.st.ok ? 'all accounts disabled'
                : probedOk ? 'key test passed for ' + probedOk + ' account' + (probedOk === 1 ? '' : 's')
                : 'configured, not tested yet — no error state is not proof it answers'}</span>` : null}
            </div>
            ${qPct != null ? html`<div class="pv2-qbar">
              <span class="row"><span>Local window${quota.severity ? ' · ' + quota.severity : ''}</span><span><b>${quota.windowHits}</b>/${quota.cutoff} hits · ${qPct}% · ${quota.cutoffPerAccount}/account</span></span>
              <span class="track"><span class=${'fill' + (qPct >= 90 ? ' err' : qPct >= 70 ? ' warn' : '')}
                style=${'display:block;width:' + qPct + '%'}></span></span></div>`
              : quota.severity && quota.severity !== 'unknown' ? html`<div class="pv2-tilefacts">
                <span class=${quota.severity === 'critical' ? 'bad' : quota.severity === 'warning' ? 'warn' : ''}>
                  quota <b>${quota.severity}</b>${quota.windowHits != null ? ' · ' + quota.windowHits + ' window hits' : ''}</span></div>` : null}
            ${modelList.length ? html`<div class="pv2-models-preview">
              ${modelList.slice(0, 3).map((m) => html`<span class="pv2-mchip" key=${m} title=${gatewayId(g.id, m)}>${m}</span>`)}
              ${modelList.length > 3 ? html`<span class="pv2-mchip more">+${modelList.length - 3}</span>` : null}</div>`
              : html`<div class="pv2-models-preview"><span class="pv2-mchip">no models reported</span></div>`}
            ${lastErr && html`<div class="pv2-err" title=${lastErr}>${lastErr}</div>`}
            </div>
            <div class="pv2-foot pv2-prov-foot"><span class="ui-small ui-muted who" title=${names.join(', ')}>
                ${names.length ? names.slice(0, 2).join(', ')
                  + (names.length > 2 ? ' +' + (names.length - 2) : '') : ''}</span>
              <span style="display:flex;gap:8px;align-items:center;flex:0 0 auto">
                ${tagsOf(p).length ? html`<span class="pv2-caps">${tagsOf(p).slice(0, 3).map((k) => KIND[k] || k).join(' · ')}</span>` : null}
                ${familyOf(g.id) ? html`<${Badge} title="Regional/PaaS variant of the same service — quotas are per endpoint, not shared by the family label">${familyOf(g.id)}<//>` : null}
                ${(p.builtIn || g.id === 'opencode' || g.id === 'opencode-zen') ? html`<${Badge} title="Ships with the gateway — not a provider you configured; see the built-in free lane card above">built-in free lane<//>` : null}
                ${(p.freeTier || modelList.some((m) => /(:free|-free)$/.test(m))) ? html`<${Badge} tone="ok" title="This provider has a free tier \u2014 paid models are still paid">Free tier<//>` : null}
                ${p.deprecated ? html`<${Badge} tone="warn">deprecated<//>` : null}
                <${Button} variant="ghost" sm disabled=${busy === 'testall'}
                  onClick=${() => batchTest('provider', g.id)}>Test<//></span></div>
          </article>`; };
        const section = (title, count, tiles) => tiles.length ? html`
          <section class="pv2-sec"><div class="pv2-sechead"><h2>${title}</h2>
            <span class="ui-muted">${count}</span></div>
            <div class="pv2-grid">${tiles}</div></section>` : null;
        return html`<div>
          ${FreeLaneCard()}
          <div class="pv2-legend" aria-label="Provider summary">
            <span class="pv2-leg"><b>${gs.length} / ${total}</b>Added by you shown / in directory</span>
            <span class="pv2-leg"><b>${data.conns.length}</b>Accounts (all providers)</span>
            <span class="pv2-leg"><b>${models.size}</b>Models on shown added providers</span>
            <span class=${'pv2-leg' + (bad ? ' bad' : '')}><b>${bad}</b>Accounts with errors</span>
            ${data.stats && data.stats.allDisabled ? html`<span class="pv2-leg"><b>${data.stats.allDisabled}</b>All disabled</span>` : null}
          </div>
          ${section('API key providers', keyed.length, keyed.map(tile))}
          ${section('OAuth providers', oauth.length, oauth.map(tile))}
          ${!gs.length && html`<${Empty} icon="dns"
            text=${data.conns.length ? 'No configured provider matches these filters.'
              : 'No provider configured yet — add one from the catalog below.'}
            action=${data.conns.length ? html`<${Button} variant="ghost" onClick=${clearF}>Clear filters<//>` : null} />`}
          ${mode === 'all' && CatalogSection()}
          ${av.length || availAll.length ? html`<section class=${'pv2-sec' + ((phoneOpen.directory || q.trim()) ? '' : ' pv2-phone-collapsed')}><div class="pv2-sechead"><h2>Directory — known services not added yet</h2>
            <span class="ui-muted">${av.length} in directory${addTag ? ' with this tag' : ''} · not routable until added</span>
            ${!q.trim() && html`<button type="button" class="ui-btn ghost sm pv2-phone-toggle" aria-expanded=${phoneOpen.directory ? 'true' : 'false'}
              onClick=${() => setPhoneOpen((s) => ({ ...s, directory:!s.directory }))}>${phoneOpen.directory ? 'Hide directory' : 'Show directory'}</button>`}
            ${!(phoneOpen.directory || q.trim()) && html`<span class="ui-small ui-muted pv2-phone-hint">Collapsed on this screen size — search above, or tap Show directory.</span>`}</div>
            <div class="pv2-phone-body">
            <div class="pv2-tagrow" role="group" aria-label="Filter available providers by tag">
              ${[['','All'],['free','Free tier'],['nokey','No key needed'],['oauth','OAuth'],['cookie','Cookie'],['aggregator','Aggregator'],['search','Search'],['vision','Vision input'],['local','Local']]
                .map(([id, label]) => { const n = id ? availAll.filter((p) => tagOf(p).includes(id)).length : availAll.length;
                  return n || !id ? html`<button type="button" class="pv2-tag" key=${id || 'all'}
                    aria-pressed=${addTag === id ? 'true' : 'false'}
                    onClick=${() => { setAddTag(addTag === id ? '' : id); setAddShow(48); }}>${label} · ${n}</button>` : null; })}
            </div>
            ${av.length ? html`<div class="pv2-grid">${av.slice(0, addShow).map((p) => {
              const direct = p.auth === 'apikey';
              const open = () => direct ? setDrawer({ kind:'conn', provider:p.id }) : openDetail(p.id);
              const authLabel = { apikey:'API key', oauth:'OAuth', cookie:'Cookie', none:'No key needed' }[p.auth] || '';
              return html`<article class="pv2-tile pv2-add-tile pv2-dir" key=${p.id}
              onClick=${(e) => { if (!e.target.closest('button, a')) open(); }}>
              <div class="pv2-tile-top"><span class="pv2-logo"><${ProvIconS} p=${p} /></span>
                <div class="pv2-grow"><h3 title=${p.id}><button type="button" class="pv2-tiletitle"
                  aria-label=${(direct ? 'Add ' : 'Open ') + (p.name || p.id)}
                  onClick=${open}>${p.name || p.id}</button></h3>
                <span class="ui-small ui-muted">${tagsOf(p).slice(0, 3).map((k) => KIND[k] || k).join(' · ')}</span></div>
                <${Icon} name="add" /></div>
              <p class="pv2-add-desc" title=${p.freeNote || ''}>${p.freeNote || 'No free-tier note in the catalog.'}</p>
              <div class="pv2-chips pv2-add-chips"><${Badge} title="In the directory only — not added, so none of its models can route yet">directory · not added<//>
                ${familyOf(p.id) ? html`<${Badge}>${familyOf(p.id)}<//>` : null}
                ${p.freeTier && html`<${Badge} tone="ok">free tier<//>`}
                ${p.deprecated && html`<${Badge} tone="warn">deprecated<//>`}
                ${authLabel && html`<${Badge}>${authLabel}<//>`}
                ${p.category && p.category !== 'apikey' && html`<${Badge}>${p.category}<//>`}</div>
              <div class="pv2-foot"><span class="ui-small ui-muted" title=${p.seedClassification || ''}>${arr(p.models).length || '—'} models${p.seedLabel ? ' · ' + p.seedLabel : ''}</span>
                <${Button} variant="ghost" sm onClick=${open}>${direct
                  ? (p.deprecated ? 'Add key (deprecated)' : 'Add key') : 'Open'}<//></div></article>`; })}</div>
            ${av.length > addShow && html`<div class="pv2-showmore"><${Button} variant="ghost" sm
              onClick=${() => setAddShow(addShow + 48)}>Show more<//>
              <span class="ui-small ui-muted">Showing ${Math.min(addShow, av.length)} of ${av.length}</span></div>`}`
            : html`<${Empty} icon="dns" text="No available provider carries this tag." />`}
            </div>
          </section>` : null}
        </div>`;
      }


      function Detail({ g, data: d, busy: b, act: doAct, load: reload, back, testConn: tc, batchTest: bt, openDrawer: od, testRun }) {
        const p = g.p;
        const [dq, setDq] = useState(''); const [dmode, setDmode] = useState('all');
        const [sort, setSort] = useState('priority');
        const [sel, setSel] = useState(new Set());
        const [panel, setPanel] = useState(''); // batch|proxies|reorder
        const [qOpen, setQOpen] = useState(new Set());
        const [aview, setAview] = useState('cards'); const [apage, setApage] = useState(0);
        const [mq, setMq] = useState(''); const [mvis, setMvis] = useState('all'); const [mfree, setMfree] = useState(false);
        const [msort, setMsort] = useState('name'); const [mlimit, setMlimit] = useState(24);
        const [proxySel, setProxySel] = useState(null); // {list, value, note}
        const [upstream, setUpstream] = useState(null); const [uqBusy, setUqBusy] = useState(false);
        const [selMode, setSelMode] = useState(null); // {mode,effective,global}
        const [freeCat, setFreeCat] = useState(undefined); // undefined=loading, null=not in free catalog
        const [reorderLimit, setReorderLimit] = useState(50);
        const [bulkMsg, setBulkMsg] = useState('');
        const [bulkRunning, setBulkRunning] = useState(false);
        const [autoHideFailed, setAutoHideFailed] = useState(true);
        const [mtestRun, setMtestRun] = useState(null);
        const mtestCancel = useRef(false);
        const mtestUndo = useRef(null); // {names, prior} for the last auto-hide
        useEffect(() => () => { mtestCancel.current = true; }, []);
        const addAccount = () => {
          if (isOauthProv(p) || isCookieProv(p)) {
            od({ kind:'oauth', provider:g.id, name:p.name || g.id,
              authKind:isCookieProv(p) ? 'cookie' : 'oauth' }); return; }
          od({ kind:'conn', provider:g.id }); };
        const loadSelection = () => {
          setSelMode(null);
          return api('/v1/providers/' + encodeURIComponent(g.id) + '/selection')
            .then((d) => setSelMode({ mode:(d && d.mode) || '',
              effective:(d && d.effective_mode) || 'smart', global:(d && d.global_mode) || 'smart' }))
            .catch(() => api('/v1/quota/selection')
              .then((d) => setSelMode({ mode:((d && d.providerModes) || {})[g.id] || '',
                effective:((d && d.providerModes) || {})[g.id] || (d && d.mode) || 'smart',
                global:(d && d.mode) || 'smart' }))
              // A failed read must not invent 'smart / inherit': the
              // select stays disabled so it cannot clear a real setting.
              .catch(() => setSelMode({ failed:true }))); };
        useEffect(() => { let alive = true;
          loadSelection();
          api('/v1/quota/upstream').then((d) => { if (alive) setUpstream(checked(d) || {}); })
            .catch((e) => { if (alive) setUpstream({ failed:true,
              error:(e && e.message) || 'provider-reported quota read failed' }); });
          // Structured free-tier quota (#159): the provider catalogue only
          // carries a freeNote sentence, so the numbers/reset/card facts
          // come from the free catalog. 404 = not a free-catalog provider;
          // the card simply does not render, nothing is guessed.
          api('/v1/free-catalog/providers/' + encodeURIComponent(
              // Only legacy compat ids strip to a catalog slug; a custom
              // provider must not inherit another service's free quota.
              g.conns.some((c) => c.customKind || c.custom_kind) ? g.id
              : g.id.replace(/^openai-compatible-/, '').replace(/^anthropic-compatible-/, '')))
            .then((d) => { if (alive) setFreeCat((d && d.provider) || null); })
            .catch(() => { if (alive) setFreeCat(null); });
          return () => { alive = false; }; }, [g.id]);
        const uqReadings = arr(upstream && upstream.readings).filter((r) =>
          r.provider === g.id || g.conns.some((c) => c.id === r.connectionId));
        const uqFetcher = arr(upstream && upstream.fetchers).find((f) => f.id === g.id
          || (g.id === 'cloudflare-ai' && f.id === 'cloudflare-workers-ai'));
        const loadProxySel = () => {
          setProxySel(null);
          return Promise.all([api('/v1/proxies').catch(() => null),
            api('/v1/providers/' + encodeURIComponent(g.id) + '/proxy').catch(() => null)])
            .then(([pool, cur]) => {
              if (!pool || !cur) {
                // Failed read: assignment unknown. Keep the control
                // disabled — an enabled select showing 'none' would
                // clear the real assignment on first click.
                setProxySel({ failed:true, list:[], value:'', pins:{},
                  note:'Could not read the proxy assignment.', inherit:'Assignment unknown' });
                return; }
              const up = pool && pool.upstream;
              const upName = up && up.proxy ? (up.proxy.name || up.proxy.id) : null;
              setProxySel({ list: arr(pool && pool.proxies), value: (cur && cur.proxy_id) || '',
                pins: (pool && pool.account_assignments) || {},
                note: up && up.enabled
                  ? 'No provider proxy — requests inherit the global upstream chain' + (upName ? ' via ' + upName : '') + '.'
                  : 'No provider proxy — the global chain is off, so requests go direct.',
                inherit: up && up.enabled ? 'None — inherit global chain' + (upName ? ' (' + upName + ')' : '')
                  : 'None — inherit global (chain off — direct)' }); }); };
        useEffect(() => { loadProxySel(); }, [g.id]);
        useEffect(() => { setApage(0); }, [dq, dmode, sort, g.id]);
        useEffect(() => { setMlimit(24); }, [mq, mvis, msort, g.id]);
        let conns = g.conns.filter((c) => {
          const st = rowStatus(c, p).k;
          if (dmode === 'ok' && st !== 'ok') return false;
          if (dmode === 'err' && !['err','nokey','cooldown','auth','credits'].includes(st)) return false;
          if (dmode === 'off' && st !== 'off') return false;
          if (dmode === 'auth' && !c.auth_rejected) return false;
          if (dmode === 'credits' && !c.credits_exhausted) return false;
          const n = dq.trim().toLowerCase();
          return !n || [c.name, c.id, cKey(c)].some((x) => x && String(x).toLowerCase().includes(n)); });
        if (sort === 'priority') conns = conns.slice().sort((a, b2) =>
          (a.priority == null ? 1e9 : a.priority) - (b2.priority == null ? 1e9 : b2.priority));
        if (sort === 'name') conns = conns.slice().sort((a, b2) => String(a.name).localeCompare(String(b2.name)));
        if (sort === 'sync') conns = conns.slice().sort((a, b2) => cSynced(b2) - cSynced(a));
        const PAGE = 24, pages = Math.max(1, Math.ceil(conns.length / PAGE));
        const page = Math.min(apage, pages - 1);
        const pageConns = conns.slice(page * PAGE, page * PAGE + PAGE);
        const toggleSel = (id) => { const s = new Set(sel); s.has(id) ? s.delete(id) : s.add(id); setSel(s); };
        const selConns = g.conns.filter((c) => sel.has(c.id));
        const bulk = (label, fn, done) => doAct(label, async () => {
          const targets = selConns.slice(); const failed = [];
          setBulkRunning(true);
          for (let i = 0; i < targets.length; i++) {
            setBulkMsg(done + '… ' + (i + 1) + ' of ' + targets.length
              + ' (' + (targets[i].name || targets[i].id) + ')');
            try { await fn(targets[i]); }
            catch (e) { failed.push({ c:targets[i], error:(e && e.message) || 'failed' }); } }
          setBulkRunning(false);
          const ok = targets.length - failed.length;
          setBulkMsg(done + ': ' + ok + ' ok'
            + (failed.length ? ' · ' + failed.length + ' failed — '
              + failed.slice(0, 5).map((f) => (f.c.name || f.c.id) + ' (' + f.error + ')').join(', ')
              + (failed.length > 5 ? ', …' : '') + '. Failed accounts stay selected.' : ''));
          say(done + ': ' + ok + ' ok' + (failed.length ? ' · ' + failed.length + ' failed' : ''), !failed.length);
          setSel(new Set(failed.map((f) => f.c.id))); reload(); });
        const orderedConns = g.conns.slice().sort((a, b2) =>
          (a.priority == null ? 1e9 : a.priority) - (b2.priority == null ? 1e9 : b2.priority));
        const moveConn = (c, dir) => doAct('reorder', async () => {
          const ids = orderedConns.map((x) => x.id);
          const i = ids.indexOf(c.id), j = i + dir;
          if (i < 0 || j < 0 || j >= ids.length) return;
          [ids[i], ids[j]] = [ids[j], ids[i]];
          await api('/v1/provider-connections/reorder', { method:'POST',
            headers:{ 'content-type':'application/json' },
            body: JSON.stringify({ provider:g.id, connection_ids:ids }) });
          say('Priority updated — #' + (j + 1) + ' ' + (c.name || c.id));
          reload(); });
        const qFinite = (v) => { if (v == null || v === '' || typeof v === 'boolean') return null;
          const n = Number(v); return Number.isFinite(n) ? n : null; };
        const qNorm = (w, source) => { let limit = qFinite(w.limit);
          if (limit != null && limit <= 0) limit = null;
          const usedRaw = qFinite(w.used); const used = usedRaw == null ? null : Math.max(0, usedRaw);
          let remaining = qFinite(w.remaining);
          if (remaining == null && limit != null && used != null) remaining = Math.max(0, limit - used);
          if (remaining != null) remaining = Math.max(0, remaining);
          let pct = qFinite(w.remainingPercent);
          if (pct == null && limit && remaining != null) pct = remaining / limit * 100;
          if (pct != null) pct = Math.min(100, Math.max(0, pct));
          return { name:String(w.name || ''), kind:String(w.kind || 'window'), unit:String(w.unit || ''),
            used, limit, remaining, pct, source, estimated:w.estimated === true,
            resetsAtMs:qFinite(w.resetsAtMs || w.resetAtMs) }; };
        // Distinct budgets stay distinct: a local cap (tpd neurons, or
        // rpm vs tpm both per-minute requests) is a different budget
        // from the upstream allocation of the same kind/unit, so local
        // windows key by name and never merge into upstream ones.
        // Within one source class, kind/unit/name dedupes the same
        // window reported twice (account-quotas + upstream reading).
        const qWinCache = new Map();
        const quotaWindows = (c) => { if (qWinCache.has(c.id)) return qWinCache.get(c.id);
          const byKey = new Map();
          const add = (raw, source) => { if (!raw || typeof raw !== 'object') return;
            const w = qNorm(raw, source);
            // An explicit remaining (zero included) is a reading even
            // with no limit/percent — dropping it showed an exhausted
            // allowance as missing instead of 0.
            if (w.limit == null && w.pct == null && w.remaining == null) return;
            const key = [source, w.name, w.kind, w.unit].join('\u0000');
            const score = (w.limit != null ? 2 : 0);
            const old = byKey.get(key);
            if (!old || score > old.score) byKey.set(key, { ...w, score }); };
          arr(d.usage[c.id] && d.usage[c.id].windows).forEach((w) => add(w, 'local'));
          const acctRow = d.acct[c.id] || {};
          arr(acctRow.windows).forEach((w) => add(w, 'upstream'));
          // Key-info style rows also carry the same readings as flat
          // fields (freeRequests, limit/limitRemaining). Synthesize the
          // window only when windows[] did not already report that
          // budget, so a row with flat fields alone still shows its
          // free allowance / USD cap instead of no quota at all.
          const hasWin = (pred) => [...byKey.values()]
            .some((w) => w.source === 'upstream' && pred(w));
          const fr = acctRow.freeRequests;
          if (fr && typeof fr === 'object'
              && !hasWin((w) => w.unit === 'requests'
                && (w.kind === 'daily' || /free/.test(w.name)))) {
            add({ kind:'daily', unit:'requests', name:'free models',
              used:fr.used, limit:fr.limit, remaining:fr.remaining }, 'upstream'); }
          if ((acctRow.limit != null || acctRow.limitRemaining != null)
              && !hasWin((w) => ['usd', 'credits', 'credit']
                .includes(String(w.unit).toLowerCase()))) {
            const capLim = qFinite(acctRow.limit);
            const capRem = qFinite(acctRow.limitRemaining);
            add({ kind:String(acctRow.limitReset || 'cap'),
              unit:String(acctRow.currency || 'usd').toLowerCase(),
              name:'key limit', limit:capLim, remaining:capRem,
              used:capLim != null && capRem != null
                ? Math.max(0, capLim - capRem) : null }, 'upstream'); }
          // Upstream readings (e.g. Cloudflare neurons) live in neither
          // account-quotas nor local usage — without this the compact
          // per-account quota and the summed header stay empty for
          // exactly the providers that report upstream quota.
          const cred = d.acct[c.id] && d.acct[c.id].credential;
          const uq = uqReadings.find((r) => r.connectionId === c.id
            || (cred && r.credential && r.credential === cred));
          if (uq && uqTrusted(uq)) add({ kind:'daily', unit:uq.unit || 'units',
            used:uq.estimatedUsedToday, limit:uq.allocationPerDay,
            remaining:uq.estimatedRemainingToday,
            remainingPercent:uq.estimatedHeadroom != null ? num(uq.estimatedHeadroom) * 100 : null,
            estimated:uq.estimatedRemainingToday != null || uq.estimatedHeadroom != null,
            resetsAtMs:uq.resetsAtMs }, 'upstream');
          const out = [...byKey.values()];
          qWinCache.set(c.id, out); return out; };
        // Fixed slots: the provider defines the slot list once (union of
        // every account's quota types + paid balance), in one fixed
        // order, and every card renders that same list — only values
        // and colours change. Free allowance left, paid right; daily /
        // monthly strip next; pace (per-second/minute) last, never the
        // headline. Simple providers get only the slots they have, so
        // their cards stay short with no empty boxes.
        const qKey = (w) => [w.source, w.name, w.kind, w.unit].join('\u0000');
        const qTrim = (n, dec) => String(Number(n.toFixed(dec)));
        const qFmt = (v, unit) => { if (v == null) return '—'; const n = Number(v);
          if (!Number.isFinite(n)) return '—';
          const a = Math.abs(n);
          // Small countable units stay exact (1,620 requests); token /
          // neuron budgets compact (14.2K neurons).
          if (['requests', 'images', 'searches'].includes(String(unit || '').toLowerCase())
              && a < 100000 && Number.isInteger(n)) return n.toLocaleString();
          if (a >= 1e9) return qTrim(n / 1e9, a >= 1e10 ? 1 : 2) + 'B';
          if (a >= 1e6) return qTrim(n / 1e6, a >= 1e7 ? 1 : 2) + 'M';
          if (a >= 1e3) return qTrim(n / 1e3, a % 1000 ? 1 : 0) + 'K';
          return qTrim(n, a % 1 ? 1 : 0); };
        const qMoney = (v, cur) => { const n = Number(v) || 0;
          const amt = Math.abs(n).toFixed(2);
          const c = String(cur || '').toUpperCase();
          return (n < 0 ? '-' : '') + (!c || c === 'USD' ? '$' + amt : c + ' ' + amt); };
        const qIsMoney = (w) => ['usd', 'credits', 'credit']
          .includes(String(w.unit || '').toLowerCase())
          || /^[a-z]{3}$/i.test(String(w.unit || '')) && w.name === 'key limit';
        const qUnitLabel = (u) => ({ requests:'Requests', tokens:'Tokens', neurons:'Neurons',
          images:'Images', searches:'Searches', credits:'Credits', usd:'USD',
          concurrent:'Concurrent', units:'Units' }[String(u || '').toLowerCase()]
          || (u ? String(u).charAt(0).toUpperCase() + String(u).slice(1) : ''));
        const qIsPace = (w) => ['per second', 'per minute', 'second', 'minute'].includes(w.kind)
          || ['rps', 'tps', 'rpm', 'tpm', 'concurrent'].includes(w.name)
          || w.unit === 'concurrent';
        const qIsPaid = (w) => !!w.balance || qIsMoney(w)
          || /paid|credit|balance|key limit/.test(String(w.name).toLowerCase());
        const qBaseLabel = (w) => { if (w.balance) return 'Paid credits';
          const name = String(w.name || '').toLowerCase(), unit = qUnitLabel(w.unit);
          const tok = w.unit === 'neurons' ? 'Neurons' : w.unit === 'usd' ? 'USD' : 'Tok';
          const codes = { rpm:'Req/min', rps:'Req/s', rph:'Req/hour', concurrent:'Concurrent',
            tpm:tok + '/min', tps:tok + '/s', tph:tok + '/hour',
            rpd:'Requests / day', tpd:unit + ' / day', rpw:'Requests / week',
            tpw:unit + ' / week', rp_month:'Requests / month', tp_month:unit + ' / month' };
          if (codes[name]) return codes[name];
          if (/input|in[_-]?tok/.test(name) && qIsPace(w)) return 'In tok/min';
          if (/output|out[_-]?tok/.test(name) && qIsPace(w)) return 'Out tok/min';
          if (name && name !== w.kind) { const pretty = name.replace(/[_-]+/g, ' ')
              .replace(/^./, (ch) => ch.toUpperCase());
            const suffix = { daily:' / day', monthly:' / month', weekly:' / week',
              'per hour':' / hour', 'per minute':' / min', 'per second':' / s' }[w.kind];
            return suffix && !/day|month|week|hour|min|second/.test(name) ? pretty + suffix : pretty; }
          const head = { daily:'Daily', weekly:'Weekly', monthly:'Monthly', rolling:'Rolling',
            'per hour':'Hourly', 'per minute':'Per minute', 'per second':'Per second' }[w.kind]
            || (w.kind.charAt(0).toUpperCase() + w.kind.slice(1));
          return unit ? head + ' ' + unit.toLowerCase() : head; };
        const qUnitRank = (w) => ({ tokens:0, requests:1, neurons:2, images:3, searches:4 }
          [String(w.unit).toLowerCase()] ?? 5);
        const qAllowRank = (w) => w.kind === 'daily' && w.unit === 'requests' ? 0
          : w.kind === 'monthly' && w.unit === 'requests' ? 1
          : w.kind === 'daily' && w.unit === 'neurons' ? 2
          : w.kind === 'daily' ? 3 : w.kind === 'monthly' ? 4
          : w.kind === 'weekly' ? 5 : w.kind === 'rolling' ? 6
          : w.kind === 'per hour' ? 7 : 99;
        const qSchema = (() => { const byKey = new Map();
          g.conns.forEach((c) => { quotaWindows(c).forEach((w) => {
              const key = qKey(w);
              if (!byKey.has(key)) byKey.set(key, { ...w, key }); }); });
          // A money cap window and the balance beside it are the same
          // money (balance = cap remaining): one slot, not two. The
          // balance slot only exists when no same-currency cap window
          // covers it (balance-only providers keep theirs).
          const capSlot = [...byKey.values()].find((s) => s.source === 'upstream'
            && qIsMoney(s));
          g.conns.forEach((c) => { const a = d.acct[c.id];
            if (a && a.balance != null) { const cur = String(a.currency || 'USD').toUpperCase();
              if (capSlot && (String(capSlot.unit).toUpperCase() === cur
                || (['CREDITS', 'CREDIT'].includes(String(capSlot.unit).toUpperCase())
                  && cur === 'USD'))) return;
              const key = 'balance\u0000' + cur;
              if (!byKey.has(key)) byKey.set(key, { key, kind:'balance', name:'balance',
                unit:cur, currency:cur, source:'upstream', balance:true }); } });
          const slots = [...byKey.values()];
          slots.forEach((s) => { s.paid = qIsPaid(s); s.pace = !s.paid && qIsPace(s);
            s.label = qBaseLabel(s); });
          const labelCount = {};
          slots.forEach((s) => { labelCount[s.label] = (labelCount[s.label] || 0) + 1; });
          slots.forEach((s) => { if (labelCount[s.label] > 1 && s.source === 'local')
            s.label += ' · local cap'; });
          const nonPace = slots.filter((s) => !s.pace);
          let allow;
          if (slots.length <= 2) allow = nonPace.slice();
          else { const free = nonPace.filter((s) => !s.paid)
              .sort((a, b2) => qAllowRank(a) - qAllowRank(b2)
                || qUnitRank(a) - qUnitRank(b2) || a.label.localeCompare(b2.label))
              .find((s) => qAllowRank(s) < 90);
            allow = [...(free ? [free] : []),
              ...nonPace.filter((s) => s.paid)
                .sort((a, b2) => String(a.currency || '').localeCompare(String(b2.currency || '')))]; }
          allow.sort((a, b2) => (a.paid - b2.paid) || a.label.localeCompare(b2.label));
          const allowKeys = new Set(allow.map((s) => s.key));
          slots.forEach((s) => { s.strip = s.pace ? 'pace' : allowKeys.has(s.key) ? 'allow' : 'long'; });
          allow.forEach((s) => { if (!s.paid && s.kind === 'daily'
              && s.unit === 'requests'
              && (p.freeTier || /free/.test(String(s.name).toLowerCase())))
              s.label = 'Free requests today'; });
          const kindRank = (w) => ({ daily:0, weekly:1, monthly:2, rolling:3, 'per hour':4 }[w.kind] ?? 5);
          const long = slots.filter((s) => s.strip === 'long')
            .sort((a, b2) => qUnitRank(a) - qUnitRank(b2) || kindRank(a) - kindRank(b2)
              || a.label.localeCompare(b2.label));
          const paceRank = (w) => w.name === 'rpm' ? 0 : /input|in[_-]?tok/.test(w.name) ? 1
            : /output|out[_-]?tok/.test(w.name) ? 2 : w.name === 'tpm' ? 3
            : w.name === 'concurrent' || w.unit === 'concurrent' ? 4
            : w.name === 'rps' ? 5 : w.name === 'tps' ? 6 : 7;
          const pace = slots.filter((s) => s.strip === 'pace')
            .sort((a, b2) => paceRank(a) - paceRank(b2) || a.label.localeCompare(b2.label));
          return { slots, allow, long, pace, total:slots.length,
            capKey:capSlot ? capSlot.key : null,
            capUnit:capSlot ? String(capSlot.unit).toUpperCase() : null }; })();
        const qValues = (c) => { const map = new Map();
          quotaWindows(c).forEach((w) => map.set(qKey(w), w));
          const a = d.acct[c.id];
          if (a && a.balance != null) { const cur = String(a.currency || 'USD').toUpperCase();
            const balVal = { kind:'balance', name:'balance', unit:cur,
              currency:cur, source:'upstream', balance:true, used:null, limit:null,
              remaining:qFinite(a.balance) ?? 0, pct:null, estimated:false, resetsAtMs:null };
            const capMatches = qSchema.capKey && (qSchema.capUnit === cur
              || (['CREDITS', 'CREDIT'].includes(qSchema.capUnit) && cur === 'USD'));
            if (capMatches && map.has(qSchema.capKey)) {
              // Cap window already present: balance is its remaining,
              // already shown — adding it again would double the money.
            } else if (capMatches) {
              // Balance-only account under a capped provider: its money
              // lands in the cap slot (no limit), never a second slot.
              map.set(qSchema.capKey, { ...balVal, balance:false,
                unit:qSchema.capUnit.toLowerCase() });
            } else {
              map.set('balance\u0000' + cur, balVal); }
          }
          return map; };
        const qEvidence = (c, vals) => { const a = d.acct[c.id];
          const uq = uqReadings.find((r) => r.connectionId === c.id
            || (a && a.credential && r.credential === a.credential));
          return { a, uq, upstream:!!((a && num(a.fetchedAtMs) && !a.error)
            || [...vals.values()].some((w) => w.source === 'upstream')
            || (uq && uqTrusted(uq))) }; };
        // Missing slot: a local cap that is not set is known absence.
        // An allowance slot missing on an account with a real upstream
        // reading is not on this plan (free-only / paid-only); the free
        // allowance itself stays unknown when no allowance reading
        // arrived at all. A missing daily/pace reading is just unknown
        // — dash + hatched, never a fake zero.
        const qState = (slot, vals, ev) => { const v = vals.get(slot.key);
          if (v) return { kind:'value', v };
          if (slot.source === 'local') return { kind:'nocap' };
          if (slot.strip === 'allow' && ev.upstream) {
            if (!slot.paid && !qSchema.allow.some((s) => vals.has(s.key)))
              return { kind:'unknown' };
            return { kind:'na' }; }
          return { kind:'unknown' }; };
        const qTone = (pct) => pct == null ? '' : pct <= 10 ? 'err' : pct < 25 ? 'warn' : '';
        const qTrack = (v) => v.pct == null ? null : html`<span class="track" aria-hidden="true">
          <span class=${'fill' + (qTone(v.pct) ? ' ' + qTone(v.pct) : '') + (v.estimated ? ' est' : '')}
            style=${'width:' + Math.max(0, Math.min(100, v.pct)) + '%'}></span></span>`;
        const qNum = (v, n) => n == null ? '—'
          : qIsMoney(v) ? qMoney(n, v.currency || v.unit) : qFmt(n, v.unit);
        const qValue = (v) => v.balance ? qMoney(v.remaining, v.currency) + ' credits left'
          : v.limit != null ? qNum(v, v.remaining) + ' / ' + qNum(v, v.limit)
              + (qIsMoney(v) ? '' : v.unit ? ' ' + v.unit : '') + ' left'
              + (v.pct != null ? ' · ' + Math.round(v.pct) + '%' : '')
          : v.pct != null && v.remaining == null ? Math.round(v.pct) + '% left'
          : qNum(v, v.remaining) + (qIsMoney(v) ? '' : v.unit ? ' ' + v.unit : '') + ' left';
        const qTitle = (slot, st) => slot.label + ' · ' + (st.kind === 'value'
            ? qValue(st.v) + (st.v.estimated ? ' · estimated' : '')
              + ' · ' + (slot.source === 'local' ? 'local cap' : 'upstream')
              + (st.v.resetsAtMs ? ' · resets ' + abs(st.v.resetsAtMs) : '')
            : st.kind === 'na' ? 'not on this plan'
            : st.kind === 'nocap' ? 'no local cap set' : 'unknown — no reading yet');
        const qSlotHtml = (slot, vals, ev) => { const st = qState(slot, vals, ev);
          if (st.kind !== 'value') return html`<div class=${'pv2-qslot' + (st.kind === 'unknown' ? '' : ' na')}
              key=${slot.key} title=${qTitle(slot, st)}>
            <div class="pv2-qlabel">${slot.label}</div>
            <div class="pv2-qvalue">— <small>${st.kind === 'na' ? 'not on this plan'
              : st.kind === 'nocap' ? 'no cap set' : 'unknown'}</small></div>
            ${st.kind === 'unknown' && html`<span class="track unknown" aria-hidden="true"></span>`}
          </div>`;
          const v = st.v;
          const big = v.balance ? qMoney(v.remaining, v.currency)
            : v.remaining != null ? qNum(v, v.remaining)
            : v.pct != null ? Math.round(v.pct) + '%' : '—';
          const small = (v.balance ? 'credits left'
            : v.limit != null ? '/ ' + qNum(v, v.limit) + ' left'
                + (v.pct != null ? ' · ' + Math.round(v.pct) + '%' : '')
            : 'left') + (v.estimated ? ' · est.' : '');
          return html`<div class="pv2-qslot" key=${slot.key} title=${qTitle(slot, st)}>
            <div class="pv2-qlabel">${slot.label}</div>
            <div class="pv2-qvalue">${big} <small>${small}</small></div>
            ${qTrack(v)}</div>`; };
        const qCellHtml = (slot, vals, ev) => { const st = qState(slot, vals, ev);
          if (st.kind !== 'value') return html`<div class=${'pv2-qcell' + (st.kind === 'unknown' ? '' : ' na')}
              key=${slot.key} title=${qTitle(slot, st)}>
            <div class="cl">${slot.label}</div><div class="cv unk">—</div>
            ${st.kind === 'unknown' && html`<span class="track unknown" aria-hidden="true"></span>`}
          </div>`;
          const v = st.v;
          const main = slot.strip === 'pace' && v.pct != null ? Math.round(v.pct) + '%'
            : v.remaining != null ? qNum(v, v.remaining)
            : v.pct != null ? Math.round(v.pct) + '%' : '—';
          const pctSmall = slot.strip !== 'pace' && v.limit != null && v.pct != null
            ? ' ' + Math.round(v.pct) + '%' : '';
          return html`<div class="pv2-qcell" key=${slot.key} title=${qTitle(slot, st)}>
            <div class="cl">${slot.label}</div>
            <div class=${'cv' + (qTone(v.pct) ? ' ' + qTone(v.pct) : '')}>${main}${pctSmall
              ? html` <small>${pctSmall.trim()}</small>` : ''}</div>
            ${qTrack(v)}</div>`; };
        const qNote = (vals, ev) => { if (!vals.size) return 'No readings yet — unknown is not zero.';
          const paceZero = qSchema.pace.map((s) => vals.get(s.key))
            .find((v) => v && v.pct != null && v.pct <= 0);
          const longVals = [...qSchema.allow, ...qSchema.long]
            .map((s) => ({ s, v:vals.get(s.key) }))
            .filter((x) => x.v && x.v.pct != null)
            .sort((a, b2) => a.v.pct - b2.pct);
          const tight = longVals[0];
          if (paceZero && (!tight || tight.v.pct > 10))
            return 'Paused' + (paceZero.resetsAtMs && paceZero.resetsAtMs > Date.now()
              ? ' ~' + fmtDur(paceZero.resetsAtMs - Date.now()) : '')
              + ' by pace — allowance has room.';
          if (tight && tight.v.pct <= 10) { const paidRoom = qSchema.allow
              .some((s) => s.paid && vals.has(s.key)
                && (vals.get(s.key).pct == null || vals.get(s.key).pct > 10)
                && (vals.get(s.key).remaining == null || vals.get(s.key).remaining > 0));
            return tight.s.label.replace(/ today$/, '') + ' nearly gone'
              + (!tight.s.paid && paidRoom ? ' — paid credits take over.' : '.'); }
          if (tight && tight.v.pct < 25)
            return tight.s.label.replace(/ today$/, '').replace(/ \/ (day|month)$/, '')
              + ' runs out first' + (tight.s.kind === 'daily' ? ' today.' : '.');
          return 'Nothing low.'; };
        // Why this account has no quota reading, when upstream said so:
        // the reading's own error (e.g. Cloudflare analytics permission),
        // the account-quota row's error, or a stale anchor. Bare red
        // "No reading" hid exactly the actionable part.
        const readingError = (c) => {
          const a = d.acct[c.id];
          const uq = uqReadings.find((r) => r.connectionId === c.id
            || (a && a.credential && r.credential === a.credential));
          if (uq && uq.error) return String(uq.error);
          if (a && a.error) return String(a.error);
          if (uq && !uqTrusted(uq)) return 'quota reading is stale'
            + (num(uq.anchorFetchedAtMs) ? ' (anchor ' + rel(uq.anchorFetchedAtMs) + ')' : '')
            + ' — refresh provider-reported quota';
          return ''; };
        const qPlanChip = (c) => { const vals = qValues(c);
          const hasPaid = qSchema.allow.some((s) => s.paid && vals.has(s.key));
          const hasFree = qSchema.allow.some((s) => !s.paid && vals.has(s.key));
          if (hasPaid && hasFree) return html`<span class="pv2-planchip">free + paid</span>`;
          if (hasPaid) return html`<span class="pv2-planchip paid">paid</span>`;
          if (p.freeTier) return html`<span class="pv2-planchip">free tier</span>`;
          return null; };
        const quotaSection = (c, reserve) => {
          const rerr = readingError(c);
          const rerrLine = rerr && !quotaWindows(c).length
            ? html`<div class="pv2-qerr" role="status" title=${'Quota reading failed: ' + rerr}>⚠ reading failed: ${rerr}</div>` : null;
          if (!qSchema.total) return reserve
            ? html`<div class="pv2-keyquota pv2-noquota" aria-label=${'Quota for ' + (c.name || c.id)}>
                <div class="qwin"><div class="qh"><b>Quota</b>
                <span class="qnum">— <small>no reading yet</small></span></div>
                <span class="track unknown" aria-hidden="true"></span>${rerrLine}</div></div>` : null;
          const vals = qValues(c), ev = qEvidence(c, vals);
          const open = qOpen.has(c.id);
          const cellsStyle = (n) => 'grid-template-columns:repeat('
            + (n < 4 ? Math.max(2, n) : 4) + ',minmax(0,1fr))';
          const longHead = qSchema.long.every((s) => ['daily', 'weekly', 'monthly'].includes(s.kind))
            ? 'Daily / monthly' : 'Longer windows';
          const paceSub = qSchema.pace.some((s) => s.kind === 'per second')
            ? 'short windows — never the headline'
            : 'refills in about a minute — never the headline';
          return html`<div class="pv2-qslots" aria-label=${'Quota for ' + (c.name || c.id)}>
            ${rerrLine}
            ${qSchema.allow.length > 0 && html`<div class=${'pv2-qallow'
                + (qSchema.allow.length === 1 ? ' one' : '')}>
              ${qSchema.allow.map((s) => qSlotHtml(s, vals, ev))}</div>`}
            ${qSchema.long.length > 0 && html`<div class="pv2-qsec">${longHead}</div>
              <div class="pv2-qcells" style=${cellsStyle(qSchema.long.length)}>
                ${qSchema.long.map((s) => qCellHtml(s, vals, ev))}</div>`}
            ${qSchema.pace.length > 0 && html`<div class="pv2-qsec">Pace <small>${paceSub}</small></div>
              <div class="pv2-qcells pace" style=${cellsStyle(qSchema.pace.length)}>
                ${qSchema.pace.map((s) => qCellHtml(s, vals, ev))}</div>`}
            ${reserve && qSchema.total > 2 && html`<div class="pv2-qnote">
              <span class="note" title=${qNote(vals, ev)}>${qNote(vals, ev)}</span>
              <button type="button" class="pv2-qsee" aria-expanded=${open ? 'true' : 'false'}
                onClick=${() => { const next = new Set(qOpen);
                  open ? next.delete(c.id) : next.add(c.id); setQOpen(next); }}>
                ${open ? 'Hide quotas' : 'See all quotas ›'}</button></div>`}
            ${reserve && open && html`<div class="pv2-qdetail">
              ${[...qSchema.allow, ...qSchema.long, ...qSchema.pace].map((s) => {
                const st = qState(s, vals, ev);
                return html`<div class="drow" key=${s.key}><span>${s.label}</span>
                  <span>${st.kind === 'value' ? qValue(st.v)
                      + (st.v.estimated ? ' · estimated' : '')
                      + (st.v.resetsAtMs ? ' · resets ' + abs(st.v.resetsAtMs) : '')
                    : st.kind === 'na' ? 'not on this plan'
                    : st.kind === 'nocap' ? 'no local cap set' : 'unknown'}</span></div>`; })}
            </div>`}
          </div>`; };
        // Sum only, above the accounts: one summed cell per fixed slot, same
        // order as the cards, pace collapsed to a paused count. No
        // per-account rows here — each account's quota is on its card.
        // Numeric windows sum; percent-only windows average, labelled.
        // A credential registered twice is one quota, so upstream
        // windows/balance count once per credential (seenCred).
        const summarySection = () => { const trusted = uqReadings.filter(uqTrusted);
          const failed = uqReadings.filter((r) => !uqTrusted(r));
          if (!qSchema.total && !uqReadings.length && !uqFetcher) return null;
          const sums = new Map(qSchema.slots.map((s) => [s.key,
            { slot:s, rem:0, lim:0, numeric:0, noLim:0, unknownNum:0, pcts:[],
              reporting:0, unknown:0, na:0, est:false }]));
          const seenCred = new Set(); const seenRows = new Set();
          let reportingAccounts = 0, paused = 0;
          g.conns.filter((c) => c.enabled).forEach((c) => { const vals = qValues(c);
            const ev = qEvidence(c, vals);
            if (vals.size) reportingAccounts++;
            if (qSchema.pace.some((s) => { const v = vals.get(s.key);
              return v && v.pct != null && v.pct <= 0; })) paused++;
            const cred = (ev.a && ev.a.credential) || (ev.uq && ev.uq.credential);
            // Same credential twice is one quota — by credential id,
            // or by the shared account-quotas row itself when several
            // connections map to it and no id was reported.
            const dupCred = (cred && seenCred.has(cred))
              || (ev.a && seenRows.has(ev.a));
            if (cred) seenCred.add(cred);
            if (ev.a) seenRows.add(ev.a);
            qSchema.slots.forEach((slot) => { const t = sums.get(slot.key);
              const st = qState(slot, vals, ev);
              if (st.kind === 'value') { if (dupCred && slot.source !== 'local') return;
                t.reporting++; const v = st.v;
                if (v.estimated) t.est = true;
                if (slot.balance) { t.numeric++; t.rem += v.remaining || 0; }
                else if (v.remaining != null) { t.numeric++; t.rem += v.remaining;
                  if (v.limit != null) t.lim += v.limit; else t.noLim++; }
                else if (v.limit != null) t.unknownNum++;
                else if (v.pct != null) t.pcts.push(v.pct); }
              else if (st.kind === 'unknown') t.unknown++;
              else t.na++; }); });
          const resetMs = trusted.map((r) => num(r.resetsAtMs)).filter(Boolean)
            .sort((a, b2) => a - b2)[0];
          const sumCell = (slot) => { const t = sums.get(slot.key);
            const pct = t.lim && !t.noLim ? t.rem / t.lim * 100
              : t.pcts.length && !t.numeric
                ? t.pcts.reduce((x, y) => x + y, 0) / t.pcts.length : null;
            const big = !t.reporting ? '—'
              : slot.balance ? qMoney(t.rem, slot.currency)
              : t.numeric ? qNum(slot, t.rem)
              : pct != null ? Math.round(pct) + '%' : '—';
            const small = !t.reporting ? 'unknown'
              : slot.balance ? 'credits left'
              : t.numeric && t.lim && !t.noLim ? '/ ' + qNum(slot, t.lim) + ' left'
                  + (pct != null ? ' · ' + Math.round(pct) + '%' : '')
              : t.numeric && t.lim ? 'left · capped total ' + qNum(slot, t.lim)
              : t.numeric ? 'left'
              : pct != null ? 'left avg' : 'unknown';
            const sub = (slot.balance
                ? t.reporting + ' paid account' + (t.reporting === 1 ? '' : 's')
                : t.reporting + ' reporting')
              + (t.noLim && t.lim ? ' · ' + t.noLim + ' uncapped' : '')
              + (t.unknownNum ? ' · ' + t.unknownNum + ' usage unknown' : '')
              + (t.unknown ? ' · ' + t.unknown + ' unknown' : '')
              + (t.est ? ' · est.' : '');
            return html`<div class="pv2-sumcell" key=${slot.key}
                title=${slot.label + ' sum · ' + sub
                  + (t.na ? ' · ' + t.na + ' not on plan' : '')}>
              <div class="sl">${slot.label}</div>
              <div class="sv">${big} <small>${small}</small></div>
              <div class="ss">${sub}</div></div>`; };
          return html`<section class="pv2-summary" aria-label=${uqReadings.length || uqFetcher ? 'Provider-reported quota' : 'Total quota'}>
            <div class="sumhead">
              <h3>${uqReadings.length || uqFetcher ? 'Provider-reported quota' : 'Total quota'}</h3>
              <span class="sub">${upstream && upstream.failed
                ? 'provider-reported quota unknown — read failed, not zero'
                : reportingAccounts + ' of ' + g.conns.length + ' accounts reporting'
                  + (resetMs ? ' · resets ' + abs(resetMs) : qSchema.total ? '' : ' · no reading yet')}</span>
              <span class="sp"></span>
              ${(() => { const local = trusted.filter((r) => r.localOnly);
                if (!local.length) return null;
                const errs = [...new Set(local.map((r) => r.error || r.note).filter(Boolean))];
                return html`<span class="warn" role="status"
                  title=${'Provider-reported quota could not be read for ' + local.length + ' account'
                    + (local.length === 1 ? '' : 's')
                    + (errs.length ? ': ' + errs.join(' · ') : '')
                    + '. Shown numbers are estimated from local recorded usage today.'}>
                  ⚠ ${local.length} estimated from local usage</span>`; })()}
              ${failed.length ? (() => { const errs = [...new Set(failed.map((r) => r.error).filter(Boolean))];
                return html`<span class="warn" role="status"
                title=${'No trusted reading for ' + failed.length + ' account'
                  + (failed.length === 1 ? '' : 's')
                  + (errs.length ? ': ' + errs.join(' · ') : ' (stale anchor)')
                  + '. Their quota is unknown, not zero, and is not counted in the sum.'}>
                ⚠ ${failed.length} reading${failed.length === 1 ? '' : 's'} failed${errs.length ? '' : ' (stale)'}</span>`; })() : null}
              ${(uqReadings.length || uqFetcher) ? html`<${Button} variant="ghost" sm icon="sync"
                disabled=${uqBusy} title="Refreshes provider-reported quota for every provider, not just this one"
                onClick=${async () => { setUqBusy(true);
                  try { const d = await api('/v1/quota/upstream/refresh', { method:'POST' });
                    setUpstream(d || {}); say('Provider-reported quota refreshed'); }
                  catch (e) { say((e && e.message) || 'Refresh failed', false); }
                  setUqBusy(false); }}>Refresh<//>` : null}
            </div>
            ${qSchema.total > 0 && html`<div class="pv2-sumcells">
              ${[...qSchema.allow, ...qSchema.long].map(sumCell)}
              ${qSchema.pace.length > 0 && html`<div class="pv2-sumcell"
                  title="Accounts whose pace window is at 0 right now. Pace refills itself and is never the headline.">
                <div class="sl">Pace right now</div>
                <div class="sv">${paused} <small>paused</small></div>
                <div class="ss">refills itself</div></div>`}
            </div>`}
            ${!uqReadings.length && uqFetcher && uqFetcher.requiredPermissions
              ? html`<div class="also">Token needs: ${uqFetcher.requiredPermissions} to read remaining quota. Refreshes every 15 minutes.</div>` : null}
          </section>`; };
        // Account pin (#237): this one account is pinned to a pool exit by
        // id — the only way a relay exit can stick to an account, since a
        // relay has no proxy URL to type. Precedence: the account's own
        // Proxy URL wins over the pin, the pin wins over the provider
        // assignment, then the global chain.
        const pinBadge = (c) => { const pid = proxySel && proxySel.pins && proxySel.pins[c.id];
          if (!pid) return null;
          const px = proxySel.list.find((x) => x.id === pid);
          const name = (px ? (px.name || px.id) : pid + ' (missing from pool)')
            + (px && px.enabled === false ? ' (disabled)' : '');
          const overridden = !!cProxy(c);
          return html`<${Badge} tone=${overridden ? 'warn' : ''}
            title=${overridden
              ? 'Pinned to ' + name + ', but this account also has its own Proxy URL, which wins — the pin applies only if that URL is removed'
              : 'This account leaves through ' + name + ' (pinned pool exit). It beats the provider assignment; only a Proxy URL typed on the account itself beats the pin'}>
            pinned exit: ${name}${px && px.kind ? ' · ' + px.kind : ''}${overridden ? ' (overridden)' : ''}${px && px.enabled === false ? ' — disabled exit, requests fail closed' : ''}<//>`; };
        const firstConn = orderedConns.find((c) => c.enabled) || orderedConns[0];
        const syncProvider = () => doAct('sync', async () => {
          if (!firstConn) return;
          const r = await api('/v1/provider-connections/' + encodeURIComponent(firstConn.id) + '/sync-models', { method:'POST' });
          say(r && r.ok ? (r.synced || 0) + ' models synced' + (r.detail ? ' — ' + r.detail : '') : 'Sync failed: ' + ((r && r.detail) || 'the provider gave no reason'), !!(r && r.ok)); reload(); });
        const randomProxy = (c) => doAct('proxy' + c.id, async () => {
          if (!proxySel) { say('Still reading the proxy pool — try again in a moment', false); return; }
          if (proxySel.failed) { say('Could not read the proxy pool, so no proxy was set', false); return; }
          const enabled = arr(proxySel.list).filter((x) => x.enabled !== false);
          // Random means random: uniform over everything not known
          // dead. Alive-wins (distribute's rule) meant one alive relay
          // starved every untested tunnel forever. The pick's proof
          // state is named in the result instead.
          const pool = enabled.filter((x) => proxyLiveness(x) !== 'dead');
          const dead = enabled.length - pool.length;
          if (!pool.length) { say(enabled.length
            ? 'Every enabled proxy is known dead (' + dead + ' dead) — test or fix them first; nothing was set'
            : 'No enabled proxies in the pool', false); return; }
          const px = pool[Math.floor(Math.random() * pool.length)];
          const live = proxyLiveness(px);
          const liveText = live === 'alive' ? 'recently tested ok'
            : live === 'stale' ? 'last test ok but stale' : 'untested — not yet proven';
          const prevPin = (proxySel.pins && proxySel.pins[c.id]) || null;
          if (px.kind === 'cf_relay') {
            await api('/v1/proxies/account/' + encodeURIComponent(c.id), { method:'PUT',
              headers:{ 'content-type':'application/json' }, body: JSON.stringify({ proxy_id: px.id }) });
            if (cProxy(c)) {
              try { await patchConn(c.id, { proxy_url:null }); }
              catch (e) {
                // Partial: pin is set but the account Proxy URL still
                // wins over it. Try to put the old pin back and say
                // exactly which state the account is in.
                let rolled = false;
                try { await api('/v1/proxies/account/' + encodeURIComponent(c.id), { method:'PUT',
                  headers:{ 'content-type':'application/json' },
                  body: JSON.stringify({ proxy_id: prevPin }) }); rolled = true; } catch (x) {}
                say('Partly applied: pinned to ' + (px.name || px.id)
                  + ', but removing the account Proxy URL failed (' + ((e && e.message) || 'error')
                  + '), so that URL still wins over the pin'
                  + (rolled ? '; the pin was put back to how it was' : '; the new pin is still stored and will apply if the URL is removed'),
                  false);
                reload(); return;
              }
            }
          } else {
            await api('/v1/proxies/distribute', { method:'POST',
              headers:{ 'content-type':'application/json' },
              body: JSON.stringify({ connection_ids:[c.id], proxy_ids:[px.id] }) });
            if (prevPin) {
              try { await api('/v1/proxies/account/' + encodeURIComponent(c.id), { method:'PUT',
                headers:{ 'content-type':'application/json' }, body: JSON.stringify({ proxy_id:null }) }); }
              catch (e) {
                say('Proxy set: ' + (px.name || px.id) + ' (' + liveText
                  + '), but the old pinned exit could not be cleared — it is overridden by the new Proxy URL and would resurface if that URL is removed',
                  false);
                reload(); return;
              }
            }
          }
          say('Proxy set: ' + (px.name || px.id) + ' (' + liveText + ')'
            + (dead ? ' · ' + dead + ' known-dead skipped' : ''));
          reload(); });
        // One verdict per account: the newest result wins, whether it
        // came from a batch test in this tab (testRun), the backend
        // probe record (last_probe_*), or a served-request failure
        // (last_error). Rendering them independently put "test ok" and
        // "Test failed" chips on the same card, and a stale last_error
        // kept the dot red after a batch success (a manual test writes
        // no request-ring entry, so last_error survives the reload).
        // A backend verdict only supersedes the local one when its
        // timestamp proves it is newer.
        const testVerdict = (c) => { const r = testRun && testRun.byId[c.id];
          if (!r || !c.enabled) return null;
          if (r.running) return { kind:'running', r };
          if (r.pending) return { kind:'pending', r };
          const probeAt = num(c.last_probe_at_ms), runAt = num(testRun.finishedAt);
          if (probeAt && runAt && probeAt > runAt) return null;
          const errAt = num(c.last_error_at_ms);
          if (c.last_error && errAt && runAt && errAt > runAt) return null;
          return { kind: r.valid ? 'ok' : 'fail', r }; };
        const testBadge = (c) => { const v = testVerdict(c); if (!v) return null;
          const r = v.r;
          const when = testRun.finishedAt
            ? ' · ' + new Date(testRun.finishedAt).toLocaleTimeString([], { hour:'2-digit', minute:'2-digit' }) : '';
          return v.kind === 'running' ? html`<${Badge} tone="warn" dot>testing…<//>`
            : v.kind === 'pending' ? html`<${Badge}>queued<//>`
            : v.kind === 'ok' ? html`<${Badge} tone="ok" dot title=${'Tested' + when}>test ok${r.latencyMs ? ' · ' + r.latencyMs + 'ms' : ''}${when}<//>`
            : html`<${Badge} tone="err" dot title=${(r.error || 'Test failed') + (when ? ' (tested' + when + ')' : '')}
>test failed${when}<//>`; };
        const effStatus = (c) => { const v = testVerdict(c);
          if (v && v.kind === 'fail') {
            const d = String(v.r.error || '');
            if (/security policy/i.test(d)) return { k:'cooldown', label:'Egress blocked', tone:'warn' };
            if (/\b429\b|rate.?limit/i.test(d)) return { k:'cooldown', label:'Rate-limited (429)', tone:'warn' };
            return { k:'err', label:'Test failed', tone:'err' };
          }
          if (v && v.kind === 'running') return { k:'cooldown', label:'Testing\u2026', tone:'warn' };
          // A newer local success supersedes stale probe/last_error
          // verdicts; other standing verdicts (auth, credits) apply.
          return rowStatus(c, p, !!(v && v.kind === 'ok')); };
        const hasVerdict = (c) => { const v = testVerdict(c);
          return !!(v && (v.kind === 'ok' || v.kind === 'fail')); };
        const row = (c, i) => { const st = effStatus(c);
          const models = cModels(c).length, synced = arr(c.syncedModels || c.synced_models).length;
          return html`<div class=${'pv2-row' + (sel.has(c.id) ? ' sel' : '') + (c.enabled ? '' : ' off')} key=${c.id}>
            <input type="checkbox" checked=${sel.has(c.id)} aria-label=${'Select ' + (c.name || c.id)}
              onChange=${() => toggleSel(c.id)} />
            <div class="pv2-row-sub" aria-label="Priority">
              <span title=${c.priority != null ? 'Priority #' + c.priority : 'List position (no priority set)'}>#${g.conns.indexOf(c) + 1}</span></div>
            <div class="pv2-row-main">
              <div class="pv2-row-name">${c.name || c.id}
                <button class="pv2-idchip" title="Copy account ID"
                  onClick=${() => copyText(c.id, 'account ID')}>id ${shortId(c.id)}</button>
                ${keyChip(c)}
              </div>
              <div class="pv2-chips">
                ${hasVerdict(c) ? testBadge(c)
                  : html`<${Badge} tone=${st.tone} dot>${st.label}<//>${testBadge(c)}`}
                ${p.freeTier && html`<${Badge} tone="ok">free tier<//>`}
                ${(c.freeLaneAccount || c.free_lane_account) && html`<${Badge}>free-lane account<//>`}
                ${cProxy(c) ? html`<${Badge} title="Proxy for this account (masked; full value in Edit)">proxy: ${maskProxy(cProxy(c))}<//>`
                  : proxySel && proxySel.value ? html`<${Badge} title="No proxy on this account — the provider assignment applies">proxy: provider assignment<//>`
                  : html`<${Badge} title="No proxy on this account or provider — the global chain applies if it is on">proxy: none on account<//>`}
                ${pinBadge(c)}
                ${c.last_error && !(testVerdict(c) && testVerdict(c).kind === 'ok')
                  && html`<${Badge} tone="err">last error<//>`}
              </div>
              ${quotaSection(c)}
              ${c.last_error && !(testVerdict(c) && testVerdict(c).kind === 'ok')
                && html`<div class="pv2-err" title=${c.last_error}>${String(c.last_error).slice(0, 140)}</div>`}
              ${cBase(c) && html`<div class="pv2-row-sub"><span class="ui-mono">${cBase(c)}</span></div>`}
            </div>
            <div class="pv2-acts">
              <${TestSplit} c=${c} />
              ${isOauthProv(p) && html`<${Button} variant="ghost" sm
                title="Sign in again with OAuth for this account"
                onClick=${() => od({ kind:'oauth', provider:g.id, name:p.name || g.id,
                  authKind:'oauth', conn:c })}>Reconnect<//>`}
              <label class="pv2-check"><input type="checkbox" role="switch" checked=${!!c.enabled}
                aria-label=${(c.enabled ? 'Disable ' : 'Enable ') + (c.name || c.id)}
                onChange=${(e) => { const enabled = e.currentTarget.checked;
                  doAct('toggle', async () => {
                    await patchConn(c.id, { enabled });
                    say(enabled ? 'Account enabled' : 'Account disabled'); reload(); }); }} /></label>
              <span class="ui-small ui-muted">${c.enabled ? 'Enabled' : 'Disabled'}</span>
              ${firstConn && c.id === firstConn.id && html`<${IconButton} icon="sync" title=${b === 'sync' ? 'Syncing models…' : 'Sync models'} disabled=${b === 'sync'} onClick=${syncProvider} />`}
              <${IconButton} icon="edit" title="Edit account" onClick=${() => od({ kind:'conn', conn:c })} />
              <${IconButton} icon="lan" title="Set a random proxy from the pool (any not known dead; the result says if it is untested)" disabled=${b === 'proxy' + c.id} onClick=${() => randomProxy(c)} />
              <${IconButton} icon="delete" title="Delete account" disabled=${!!b} onClick=${(e) => {
                if (!window.uiArmConfirm(e.currentTarget)) return;
                doAct('del', async () => { await api('/v1/provider-connections/' + encodeURIComponent(c.id), { method:'DELETE' });
                  say('Account deleted'); reload(); }); }} />
            </div>
          </div>`; };
        // Compact fixed-slot card: name + #n/id + status dot with its
        // text (OK next to the green dot), masked key/proxy line with
        // plan chip, the provider's fixed quota slots, footer actions
        // with the Enabled switch on the right.
        const acctCard = (c) => { const st = effStatus(c);
          const noQuota = !quotaWindows(c).length
            && !(d.acct[c.id] && d.acct[c.id].balance != null);
          const noReading = c.enabled && st.k === 'ok' && noQuota && qSchema.total > 0;
          const rerr = noReading ? readingError(c) : '';
          const statusLabel = noReading ? 'No reading' : st.k === 'ok' ? 'OK' : st.label;
          const statusTone = !c.enabled ? 'off' : noReading ? 'err'
            : st.tone === 'err' ? 'err' : st.tone === 'warn' ? 'warn' : '';
          const dotCls = statusTone;
          const badges = [testBadge(c), pinBadge(c),
            (c.freeLaneAccount || c.free_lane_account) ? html`<${Badge}>free-lane account<//>` : null,
            !c.enabled && isInternalUrl(cBase(c)) && !(c.allowInternal || c.allow_internal)
              ? html`<${Badge} tone="warn" title="Edit this account and tick Allow internal address, then enable it">disabled · internal address not allowed yet<//>`
              : !c.enabled && (c.allowInternal || c.allow_internal)
              ? html`<${Badge} title="Internal address allowed; only the operator can edit/delete this account">disabled · internal allowed (operator-only edits)<//>` : null,
            c.last_error && st.k === 'ok' && !hasVerdict(c)
              ? html`<${Badge} tone="err" title=${c.last_error}>last error<//>` : null];
          const sub = [maskKey(c) || (oauthOf(c) ? 'OAuth' : 'no key'),
            cProxy(c) ? 'proxy ' + maskProxy(cProxy(c))
              : proxySel && proxySel.value ? 'proxy: provider assignment'
              : 'no proxy on account'].join('  ·  ');
          return html`<article class=${'pv2-acct' + (sel.has(c.id) ? ' sel' : '') + (c.enabled ? '' : ' off')} key=${c.id}>
            <div class="pv2-acct-top">
              <input type="checkbox" checked=${sel.has(c.id)} aria-label=${'Select ' + (c.name || c.id)}
                onChange=${() => toggleSel(c.id)} />
              <span class="pv2-acct-name" title=${c.name || c.id}>${c.name || c.id}</span>
              <button class="pv2-acct-meta" title=${'Copy account ID · '
                  + (c.priority != null ? 'Priority #' + c.priority : 'List position (no priority set)')}
                style="background:none;border:0;padding:0;cursor:pointer"
                onClick=${() => copyText(c.id, 'account ID')}>#${g.conns.indexOf(c) + 1}<span class="pv2-acct-idpart"> · ${shortId(c.id)}</span></button>
              <span class=${'pv2-acct-status' + (statusTone ? ' ' + statusTone : '')}
                title=${noReading
                  ? (rerr ? 'No quota reading — ' + rerr + '. ' : 'No quota reading for this account yet. ')
                    + 'Unknown is not zero: it still routes, and selection learns from real errors.'
                  : st.label}>
                <span class=${'pv2-dot' + (dotCls ? ' ' + dotCls : '')} aria-hidden="true"></span>${statusLabel}</span>
            </div>
            <div class="pv2-acct-sub" title=${sub}><span class="pv2-acct-subtext">${c.apiKeyFull && cKey(c)
              ? html`<button title="Copy API key" onClick=${() => {
                  if (navigator.clipboard && navigator.clipboard.writeText)
                    navigator.clipboard.writeText(cKey(c))
                      .then(() => say('Copied API key'), () => say('Copy failed', false));
                  else say('Copy failed', false); }}>${maskKey(c)}</button>${sub.slice(maskKey(c).length)}`
              : sub}</span>${qPlanChip(c)}</div>
            ${badges.some(Boolean) && html`<div class="pv2-chips">${badges}</div>`}
            ${quotaSection(c, true)}
            <div class="pv2-acts">
              <${TestSplit} c=${c} />
              ${isOauthProv(p) && html`<${Button} variant="ghost" sm
                title=${oauthOf(c) && (oauthOf(c).hasAccessToken || oauthOf(c).hasRefreshToken)
                  ? 'Sign in again with OAuth for this account' : 'Sign in with OAuth for this account'}
                onClick=${() => od({ kind:'oauth', provider:g.id, name:p.name || g.id,
                  authKind:'oauth', conn:c })}>${oauthOf(c) && (oauthOf(c).hasAccessToken || oauthOf(c).hasRefreshToken) ? 'Reconnect' : 'Sign in'}<//>`}
              <${IconButton} icon="edit" title="Edit account" onClick=${() => od({ kind:'conn', conn:c })} />
              <${IconButton} icon="lan" title="Set a random proxy from the pool (any not known dead; the result says if it is untested)" disabled=${b === 'proxy' + c.id} onClick=${() => randomProxy(c)} />
              <${IconButton} icon="delete" title="Delete account" disabled=${!!b} onClick=${(e) => {
                if (!window.uiArmConfirm(e.currentTarget)) return;
                doAct('del', async () => { await api('/v1/provider-connections/' + encodeURIComponent(c.id), { method:'DELETE' });
                  say('Account deleted'); reload(); }); }} />
              <label class="ui-switch"><span class="pv2-enlabel">${c.enabled ? 'Enabled' : 'Disabled'}</span>
                <input type="checkbox" role="switch" checked=${!!c.enabled}
                  aria-label=${(c.enabled ? 'Disable ' : 'Enable ') + (c.name || c.id)}
                  onChange=${(e) => { const enabled = e.currentTarget.checked;
                    doAct('toggle', async () => {
                      await patchConn(c.id, { enabled }); reload(); }); }} /></label>
            </div></article>`; };
        const models = arr(p.models);
        // Rich model rows: union catalogue + per-account synced/manual +
        // routable /v1/models entries (which carry capability metadata).
        const metaBy = new Map();
        arr(d.models).forEach((x) => { if (x && x.provider === g.id) {
          metaBy.set(x.name || String(x.id || '').split('/').slice(1).join('/'), x); } });
        const modelNames = new Set(models);
        g.conns.forEach((c) => { cModels(c).forEach((m) => modelNames.add(m));
          arr(c.syncedModels || c.synced_models).forEach((m) => modelNames.add(m)); });
        metaBy.forEach((x, m) => modelNames.add(m));
        // One pass over accounts, not models x accounts per render.
        const hiddenCounts = new Map();
        g.conns.forEach((c) => arr(c.hiddenModels || c.hidden_models)
          .forEach((m) => hiddenCounts.set(m, (hiddenCounts.get(m) || 0) + 1)));
        const hiddenOn = (m) => hiddenCounts.get(m) || 0;
        // Exact visibility restore: prior per-model hidden-account sets,
        // grouped by identical set so Undo is a few batch calls, and a
        // partly-hidden model returns to partly hidden — the old
        // inverse toggle showed it on every account, wiping deliberate
        // per-account hides.
        const priorHidden = (names) => { const map = new Map();
          names.forEach((m) => map.set(m, g.conns
            .filter((c) => arr(c.hiddenModels || c.hidden_models).includes(m))
            .map((c) => c.id)));
          return map; };
        const restoreHidden = async (prior) => {
          const groups = new Map();
          prior.forEach((hiddenIds, m) => {
            const key = hiddenIds.slice().sort().join('\u0000');
            if (!groups.has(key)) groups.set(key, { hiddenIds, models:[] });
            groups.get(key).models.push(m); });
          for (const { hiddenIds, models:ms } of groups.values()) {
            const visibleIds = g.conns.map((c) => c.id).filter((id) => !hiddenIds.includes(id));
            if (hiddenIds.length) await batchVisibility('hide', ms,
              { connection_ids:hiddenIds }, () => reload());
            if (visibleIds.length) await batchVisibility('show', ms,
              { connection_ids:visibleIds }, () => reload());
          } };
        const fmtCtx2 = (n) => n >= 1000000 ? (n / 1000000).toFixed(n % 1000000 ? 1 : 0) + 'M'
          : n >= 1000 ? Math.round(n / 1000) + 'K' : String(n || '—');
        let modelRows = Array.from(modelNames).map((m) => {
          const meta2 = metaBy.get(m) || {};
          const hidden = g.conns.length > 0 && hiddenOn(m) === g.conns.length;
          return { m, meta:meta2, hidden, hiddenCount:hiddenOn(m),
            ctx:num(meta2.contextWindow || meta2.contextLength) }; });
        modelRows = modelRows.filter((r) =>
          (!mfree || r.meta.free)
          && (mvis === 'all'
            || (mvis === 'visible' && !r.hidden && !r.hiddenCount)
            || (mvis === 'partial' && !r.hidden && r.hiddenCount > 0)
            || (mvis === 'hidden' && r.hidden))
          && (!mq || r.m.toLowerCase().includes(mq.toLowerCase())));
        modelRows.sort((a, b2) => msort === 'context' ? b2.ctx - a.ctx : a.m.localeCompare(b2.m));
        // Provider-level instant toggle, no warning modal (Pedro
        // 2026-12-20): hiding a model is one click. Undo restores the
        // exact prior per-account state, not the inverse toggle.
        const setModelHidden = (m, hide) => doAct('mhide', async () => {
          const prior = priorHidden([m]);
          const r = await batchVisibility(hide ? 'hide' : 'show', [m], { provider:g.id }, () => reload());
          if (!r.entries_changed) {
            say(m + (hide ? ' was already hidden on every account' : ' was already shown on every account'));
          } else {
            say((hide ? 'Hidden ' : 'Shown ') + m + ' · ' + r.entries_changed
              + ' account' + (r.entries_changed === 1 ? '' : 's') + ' changed', true, 'Undo',
              () => doAct('mhide', async () => { await restoreHidden(prior);
                say('Restored ' + m + ' to its previous visibility'); reload(); }));
          }
          reload(); });
        // Preflight (Pedro 2026-12-20): test accounts in priority
        // order until one works, then run the model test through it.
        // A dead first account must not brand every model permanent
        // and auto-hide the catalogue provider-wide. Test key first
        // (no inference); only when the key cannot be proven either
        // way does one Test message decide. onTry(name, index, total)
        // paints progress. Returns {conn, tried:[failures]} or
        // {conn:null, tried} when no enabled account works.
        const preflightAccount = async (onTry) => {
          const enabled = orderedConns.filter((x) => x.enabled);
          const tried = [];
          for (let i = 0; i < enabled.length; i++) {
            if (mtestCancel.current) return { conn:null, tried, cancelled:true };
            const c = enabled[i];
            // Progress painting must never reject preflight: a
            // throw here wedged the run in 'preflight' forever.
            if (onTry) { try { onTry(c.name || c.id, i, enabled.length); }
              catch (e) { /* paint failure is not an account verdict */ } }
            const call = (body) => api('/v1/provider-connections/'
              + encodeURIComponent(c.id) + '/test',
              { method:'POST', headers:{ 'content-type':'application/json' },
                body: JSON.stringify(body) });
            let v = null;
            try { v = await call({ mode:'key' }); } catch (e) {
              v = { ok:false, failureClass:'unknown',
                detail:(e && e.message) || 'account test failed' }; }
            if (!(v && v.ok) && v && /key not proven/.test(v.detail || '')) {
              try { v = await call({ mode:'message' }); } catch (e) {
                v = { ok:false, failureClass:'unknown',
                  detail:(e && e.message) || 'account test failed' }; }
            }
            if (v && v.ok) return { conn:c, tried };
            tried.push({ name:c.name || c.id,
              failureClass:(v && v.failureClass) || 'unknown',
              httpStatus:(v && v.httpStatus) || null,
              detail:typeof (v && v.detail) === 'string' && v.detail
                ? v.detail : 'no reason given' });
          }
          return { conn:null, tried }; };
        // Preflight must never reject into its callers: both set
        // running state before awaiting it, so a rejection left
        // the run wedged ('testing'/'preflight') with Test-all
        // refusing to start again. Any unexpected throw becomes
        // the ordinary no-working-account result, which resets
        // that state.
        const preflightOrNone = async (onTry) => {
          try { return await preflightAccount(onTry); }
          catch (e) {
            return { conn:null, tried:[{ name:'preflight',
              failureClass:'unknown', httpStatus:null,
              detail:(e && e.message) || 'account preflight failed' }] }; } };
        // One verdict per model, newest wins: a single retest writes
        // into the same run the card badge and summary bar read, so a
        // pass after a batch failure flips the tag (and the counts)
        // instead of leaving the stale fail beside an ok toast.
        // A null result removes the entry (restoring "no verdict").
        // While the single test runs the run stays running:'single',
        // so Test-all (which bypasses doAct and only checks running),
        // Dismiss and Undo cannot race or discard it mid-flight.
        const recordModelResult = (m, result, accountName, restore) =>
          setMtestRun((prev) => {
            const results = { ...((prev && prev.results) || {}) };
            if (result) results[m] = result; else delete results[m];
            const vals = Object.values(results);
            const testing = !!(result && result.state === 'testing');
            return { ...(prev || {}), running:testing,
              phase:testing ? 'single' : 'done',
              cancelled:restore ? !!restore.cancelled : false,
              accountName:accountName === null ? ''
                : accountName || (prev && prev.accountName) || '',
              total:restore ? restore.total
                : Math.max((prev && prev.total) || 0, Object.keys(results).length),
              done:vals.filter((r) => r.state === 'pass' || r.state === 'fail').length,
              passed:vals.filter((r) => r.state === 'pass').length,
              failed:vals.filter((r) => r.state === 'fail').length,
              hiddenCount:vals.filter((r) => r.hiddenNow).length,
              results }; });
        const testModel = (m) => doAct('mtest', async () => {
          mtestCancel.current = false;
          const priorResult = (mtestRun && mtestRun.results[m]) || null;
          const priorAccount = (mtestRun && mtestRun.accountName) || '';
          const wasAutoHidden = !!(priorResult && priorResult.hiddenNow);
          // Mark running before preflight, not after: the whole
          // single test is one critical section over the run state.
          // Null account clears the stale batch account from the bar.
          recordModelResult(m, { state:'testing' }, null);
          const pre = await preflightOrNone();
          if (!pre.conn) {
            // No test happened: restore the prior verdict (or no
            // run at all) instead of leaving a stuck 'testing'.
            if (mtestRun) recordModelResult(m, priorResult, priorAccount || null,
              { cancelled:!!mtestRun.cancelled, total:mtestRun.total || 0 });
            else setMtestRun(null);
            say('No working account to test ' + m + ' with — '
            + pre.tried.length + ' enabled account'
            + (pre.tried.length === 1 ? '' : 's') + ' failed preflight'
            + (pre.tried.length ? ' (' + pre.tried.map((t) => t.name + ': ' + t.detail).join('; ') + ')' : ''),
            false); reload(); return; }
          const c = pre.conn;
          recordModelResult(m, { state:'testing' }, c.name || c.id);
          let v = null;
          try {
            v = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/test',
              { method:'POST', headers:{ 'content-type':'application/json' },
                body: JSON.stringify({ mode:'message', model:m, recordVerdict:false }) });
          } catch (e) {
            v = { ok:false, failureClass:'unknown',
              detail:(e && e.message) || 'Test failed' }; }
          const result = v && v.ok
            ? { state:'pass', latencyMs:v.latency_ms || 0, detail:v.detail || '' }
            : { state:'fail', latencyMs:(v && v.latency_ms) || 0,
                failureClass:(v && v.failureClass) || 'unknown',
                httpStatus:(v && v.httpStatus) || null,
                detail:(v && v.detail) || 'no reason given',
                // Still auto-hidden from the batch run until a pass
                // or Undo shows it again.
                hiddenNow:wasAutoHidden };
          let unhideNote = '';
          if (result.state === 'pass' && wasAutoHidden) {
            // It works now: restore the exact pre-auto-hide
            // visibility instead of leaving a passing model hidden.
            const u = mtestUndo.current;
            try {
              if (u && u.prior.has(m))
                await restoreHidden(new Map([[m, u.prior.get(m)]]));
              else await batchVisibility('show', [m], { provider:g.id }, () => reload());
              if (u && u.prior.has(m)) { u.names = u.names.filter((n) => n !== m);
                u.prior.delete(m);
                if (!u.names.length) mtestUndo.current = null; }
              unhideNote = ' · shown again (was auto-hidden)';
            } catch (e) {
              result.hiddenNow = true;
              unhideNote = ' · still hidden: showing it again failed ('
                + ((e && e.message) || e) + ')'; }
          }
          recordModelResult(m, result, c.name || c.id);
          say(m + ' message test via ' + (c.name || c.id)
            + (pre.tried.length ? ' (after ' + pre.tried.length
              + ' failed account' + (pre.tried.length === 1 ? '' : 's') + ')' : '') + ': ' + (v && v.ok
              ? 'ok · ' + (v.latency_ms || 0) + 'ms'
              : 'failed' + (v && v.failureClass ? ' (' + v.failureClass
                  + (v.httpStatus ? ', HTTP ' + v.httpStatus : '') + ')' : '')
                + ' — ' + ((v && v.detail) || 'no reason given')) + unhideNote,
            !!(v && v.ok)); reload(); });
        // Test every model the current filter shows (free-only, search,
        // visibility all apply — the target list is a snapshot of
        // modelRows), through the first account that passes preflight, 3 at a time.
        // Auto-hide touches ONLY failureClass 'permanent' (model gone /
        // auth / billing): 429, transient and egress-blocked models stay
        // visible, because they may work in a minute or from elsewhere.
        const mtestBadge = (m) => { const r = mtestRun && mtestRun.results[m];
          if (!r) return null;
          if (r.state === 'queued') return html`<${Badge}>queued<//>`;
          if (r.state === 'skipped') return html`<${Badge}>not tested<//>`;
          if (r.state === 'testing') return html`<${Badge} tone="warn" dot>testing…<//>`;
          if (r.state === 'pass') return html`<${Badge} tone="ok" dot
            title=${'Message test passed' + (r.detail ? ' — ' + r.detail : '')}>pass${r.latencyMs ? ' · ' + r.latencyMs + 'ms' : ''}<//>`;
          const why = [r.failureClass, r.httpStatus ? 'HTTP ' + r.httpStatus : '']
            .filter(Boolean).join(' · ');
          return html`<${Badge} tone=${r.failureClass === 'permanent' ? 'err' : 'warn'} dot
            title=${'Message test failed' + (why ? ' (' + why + ')' : '')
              + (r.detail ? ' — ' + r.detail : '')
              + (r.hiddenNow ? ' · auto-hidden' : r.failureClass && r.failureClass !== 'permanent'
                  ? ' · kept visible (not permanent)' : '')}>
            fail${why ? ' · ' + why : ''}${r.detail ? ' · ' + r.detail : ''}<//>`; };
        const undoAutoHide = () => { const u = mtestUndo.current; if (!u) return;
          doAct('mhide', async () => {
            try { await restoreHidden(u.prior); }
            catch (e) {
              // Partial restore: keep Undo armed so it can be retried
              // instead of stranding the models hidden.
              say('Undo partly failed: ' + ((e && e.message) || e)
                + ' — Undo is still available', false, 'Undo', undoAutoHide);
              reload(); return; }
            mtestUndo.current = null;
            setMtestRun((r) => r ? { ...r, hiddenCount:0,
              results:Object.fromEntries(Object.entries(r.results)
                .map(([m, v]) => [m, { ...v, hiddenNow:false }])) } : r);
            say('Restored ' + u.names.length + ' auto-hidden model'
              + (u.names.length === 1 ? '' : 's') + ' to previous visibility');
            reload(); }); };
        const testAllModels = async () => {
          if (mtestRun && mtestRun.running) return;
          if (!orderedConns.some((x) => x.enabled)) {
            say('No enabled account to test models with', false); return; }
          const targets = modelRows.map((r) => r.m);
          if (!targets.length) { say('No models shown by the current filter', false); return; }
          const autoHide = autoHideFailed;
          const wasHidden = new Set(modelRows.filter((r) => r.hidden).map((r) => r.m));
          mtestCancel.current = false; mtestUndo.current = null;
          const results = {};
          targets.forEach((m) => { results[m] = { state:'queued' }; });
          const run = { running:true, cancelled:false, phase:'preflight',
            total:targets.length, done:0, passed:0, failed:0, hiddenCount:0,
            autoHide, accountName:'', preflightTried:[], results };
          let lastPaint = 0;
          const paint = (force) => { const t = Date.now();
            if (!force && t - lastPaint < 150) return;
            lastPaint = t;
            setMtestRun({ ...run, results:{ ...results } }); };
          paint(true);
          // Sequential preflight: first working account wins; dead
          // accounts are named in the bar and never test a model.
          const pre = await preflightOrNone((name, i, total) => {
            run.accountName = name; run.preflightIndex = i;
            run.preflightTotal = total; paint(true); });
          run.preflightTried = pre.tried;
          if (!pre.conn) {
            run.running = false; run.phase = 'done'; run.accountName = '';
            run.cancelled = !!pre.cancelled || mtestCancel.current;
            targets.forEach((m) => { results[m] = { state:'skipped' }; });
            paint(true);
            say(run.cancelled
              ? 'Model tests cancelled during account preflight · nothing hidden'
              : 'No working account — ' + pre.tried.length + ' enabled account'
                + (pre.tried.length === 1 ? '' : 's') + ' failed preflight ('
                + pre.tried.map((t) => t.name + ': ' + t.detail).join('; ')
                + ') · no models tested, nothing hidden', false);
            reload(); return; }
          const c = pre.conn;
          run.phase = 'models'; run.accountName = c.name || c.id;
          paint(true);
          let next = 0;
          const worker = async () => {
            while (!mtestCancel.current) {
              const i = next++; if (i >= targets.length) return;
              const m = targets[i];
              results[m] = { state:'testing' }; paint();
              try {
                const v = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/test',
                  { method:'POST', headers:{ 'content-type':'application/json' },
                    // A per-model verdict must not brand the account:
                    // last finisher would win the health chip.
                    body: JSON.stringify({ mode:'message', model:m, recordVerdict:false }) });
                results[m] = v && v.ok
                  ? { state:'pass', latencyMs:v.latency_ms || 0, detail:v.detail || '' }
                  : { state:'fail', latencyMs:(v && v.latency_ms) || 0,
                      failureClass:(v && v.failureClass) || 'unknown',
                      httpStatus:(v && v.httpStatus) || null,
                      detail:(v && v.detail) || 'no reason given' };
              } catch (e) {
                // A thrown call proves nothing about the model: class
                // unknown, never auto-hidden.
                results[m] = { state:'fail', failureClass:'unknown',
                  detail:(e && e.message) || 'Test failed' };
              }
              run.done++;
              if (results[m].state === 'pass') run.passed++; else run.failed++;
              paint();
            } };
          await Promise.all([worker(), worker(), worker()]);
          run.running = false; run.phase = 'done';
          run.cancelled = mtestCancel.current;
          targets.forEach((m) => { if (results[m].state === 'queued')
            results[m] = { state:'skipped' }; });
          // Cancel means stop, not hide-what-we-found: a partial run
          // through a possibly-dying account hides nothing.
          const permanent = run.cancelled ? [] : targets.filter((m) =>
            results[m].state === 'fail'
            && results[m].failureClass === 'permanent' && !wasHidden.has(m));
          const kept = targets.filter((m) => results[m].state === 'fail'
            && results[m].failureClass !== 'permanent').length;
          let hideError = '';
          if (autoHide && permanent.length) {
            const prior = priorHidden(permanent);
            try {
              const r = await batchVisibility('hide', permanent, { provider:g.id }, () => reload());
              if (r.entries_changed) {
                permanent.forEach((m) => { results[m] = { ...results[m], hiddenNow:true }; });
                run.hiddenCount = permanent.length;
                mtestUndo.current = { names:permanent.slice(), prior };
              }
            } catch (e) { hideError = (e && e.message) || 'auto-hide failed'; }
          }
          paint(true);
          const summary = (run.cancelled ? 'Model tests cancelled · nothing hidden · '
              : 'Model tests via ' + run.accountName
              + (run.preflightTried.length ? ' (after ' + run.preflightTried.length
                + ' failed account' + (run.preflightTried.length === 1 ? '' : 's') + ')' : '')
              + ': ')
            + run.passed + ' passed, ' + run.failed + ' failed of ' + run.done + ' tested'
            + (run.hiddenCount ? ' · ' + run.hiddenCount + ' permanently failed hidden' : '')
            + (kept ? ' · ' + kept + ' kept visible (rate-limited/transient/egress/unknown)' : '')
            + (!autoHide && permanent.length
              ? ' · ' + permanent.length + ' permanent failure'
                + (permanent.length === 1 ? '' : 's') + ' left visible (auto-hide off)' : '')
            + (hideError ? ' · auto-hide failed: ' + hideError : '');
          if (run.hiddenCount) say(summary, !run.failed, 'Undo', undoAutoHide);
          else say(summary, !run.failed && !hideError);
          reload(); };
        const website = typeof safeHttpUrl === 'function' ? safeHttpUrl(p.website) : null;
        return html`<div class="pv2-stack">
          <div><${Button} variant="ghost" sm icon="arrow_back" onClick=${back}>All providers<//></div>
          <div class="pv2-tile-top"><span class="pv2-logo"><${ProvIconS} p=${p} /></span>
            <div class="pv2-grow"><h2 style="margin:0">${p.name || g.id}</h2>
              <span class="ui-small ui-muted">${prefixOf(g.id)}/ · ${protocolOf(g.id)}${(() => {
                const base = needsBaseOf(p) ? g.conns.map(cBase).find(Boolean)
                  : (p.baseUrl || g.conns.map(cBase).find(Boolean));
                if (!base) return '';
                try { return ' · ' + new URL(base).hostname; } catch (e) { return ''; } })()}
              · ${g.conns.length} account${g.conns.length === 1 ? '' : 's'}${g.st.ok ? ' · ' + g.st.ok + ' configured' : ''}${g.st.err ? ' · ' + g.st.err + ' error' : ''}${g.st.off ? ' · ' + g.st.off + ' disabled' : ''}</span></div></div>
          <${Card} title="Details" actions=${html`<${Button} variant="ghost" sm icon="edit"
              onClick=${() => od({ kind:'provider', provider:g.id, edit:true })}>Edit provider<//>`}>
            <dl class="pv2-facts">
              <dt>Provider ID</dt><dd class="ui-mono">${g.id}</dd>
              <dt>Model prefix</dt><dd><span class="ui-mono">${prefixOf(g.id)}/</span>
                <span class="ui-small ui-muted">e.g. <span class="ui-mono">${gatewayId(g.id, models[0] || 'model-name')}</span></span></dd>
              <dt>Protocol</dt><dd>${protocolOf(g.id)}</dd>
              <dt>Capabilities</dt><dd>${tagsOf(p).map((k) => KIND[k] || k).join(' · ') || '—'}</dd>
              <dt>Base URL</dt><dd>${(needsBaseOf(p) ? g.conns.map(cBase).find(Boolean) : (p.baseUrl || g.conns.map(cBase).find(Boolean)))
                ? html`<span class="ui-mono">${needsBaseOf(p) ? g.conns.map(cBase).find(Boolean) : (p.baseUrl || g.conns.map(cBase).find(Boolean))}</span>${needsBaseOf(p) || !p.baseUrl ? html` <span class="ui-small ui-muted">(from an account)</span>` : ''}`
                : needsBaseOf(p) ? html`<span class="ui-small" style="color:var(--ui-warn)">Not set — this local gateway needs its base URL (e.g. ${'http://127.0.0.1:<port>/v1'}). Add it on the account below.</span>`
                : html`<span class="ui-small ui-muted">Not in catalog. Set a base URL override on the account if requests cannot resolve.</span>`}</dd>
              <dt>Models</dt><dd>${modelNames.size} known (${models.length} in catalog)${p.seedLabel ? ' · ' + p.seedLabel : ''}</dd>
              ${p.auth && html`<dt>Auth</dt><dd>${p.auth}</dd>`}
              ${website && html`<dt>Website</dt><dd><a href=${website} target="_blank" rel="noreferrer" aria-label="External link (opens in new tab)">${website}</a></dd>`}
              ${p.freeNote && html`<dt>Free tier</dt><dd>${p.freeNote}</dd>`}
              ${p.risk && html`<dt>Usage caveat</dt><dd>${p.risk}</dd>`}
              ${p.deprecated && html`<dt>Deprecated</dt><dd>Marked deprecated in the catalog.</dd>`}
            </dl><//>
          ${freeCat && (() => { const q = freeCat.quota || {};
            const fmtN = (n) => n == null ? null : Number(n).toLocaleString();
            const rows = [
              ['Tokens / minute', fmtN(q.tokensPerMinute)], ['Tokens / day', fmtN(q.tokensPerDay)],
              ['Tokens / month', fmtN(q.tokensPerMonth)], ['Credit tokens', fmtN(q.creditTokens)],
              ['Neurons / day', fmtN(q.neuronsPerDay)],
              ['Requests / minute', fmtN(q.requestsPerMinute)], ['Requests / hour', fmtN(q.requestsPerHour)],
              ['Requests / day', fmtN(q.requestsPerDay)],
              ['Resets', arr(q.resetPeriods).length ? q.resetPeriods.join(' · ') : null],
              ['Card required', q.cardRequired === true ? 'yes' : q.cardRequired === false ? 'no' : null],
              ['Key required', freeCat.keyRequired === true ? 'yes' : freeCat.keyRequired === false ? 'no' : null],
            ].filter(([, v]) => v != null);
            const tri = (v) => v === true ? 'yes' : v === false ? 'no' : null;
            const caps = freeCat.capabilities || {};
            const capRows = [['Vision', tri(caps.vision)], ['Thinking', tri(caps.thinking)],
              ['Tools', tri(caps.tools)],
              ['Modalities', arr(caps.modalities).length ? caps.modalities.join(' · ') : null],
              ['Max context', fmtN(caps.maxContext)], ['Max output', fmtN(caps.maxOutput)]]
              .filter(([, v]) => v != null);
            return html`<${Card} title="Free-tier quota">
              <div class="pv2-stack">
                <div class="pv2-chips">
                  ${arr(freeCat.categories).map((c) => html`<${Badge} key=${c} tone="ok">${c}<//>`)}
                  ${freeCat.status && freeCat.status !== 'active' && html`<${Badge} tone="warn">${freeCat.status}<//>`}
                  ${q.sharedPool && html`<${Badge}>shared pool<//>`}
                  ${q.uncertain && html`<${Badge} tone="warn">quota uncertain<//>`}
                  ${arr(freeCat.tags).filter((t) => t.indexOf('tos:') !== 0 && !arr(freeCat.categories).includes(t)).slice(0, 8)
                    .map((t) => html`<${Badge} key=${t}>${t}<//>`)}
                </div>
                ${freeCat.description && html`<p class="ui-small ui-muted" style="margin:0">${freeCat.description}</p>`}
                ${rows.length ? html`<dl class="pv2-facts">${rows.map(([k, v]) => html`<dt>${k}</dt><dd>${v}</dd>`)}</dl>`
                  : html`<p class="ui-small ui-muted" style="margin:0">No numeric quota published${q.unknownReason ? ' — ' + q.unknownReason : ''}.</p>`}
                ${capRows.length ? html`<dl class="pv2-facts">${capRows.map(([k, v]) => html`<dt>${k}</dt><dd>${v}</dd>`)}</dl>` : null}
                <dl class="pv2-facts">
                  <dt>Endpoint</dt><dd>${freeCat.resolvedBaseUrl
                    ? html`<span class="ui-mono">${freeCat.resolvedBaseUrl}</span>
                        <span class="ui-small ui-muted"> (${freeCat.resolvedBaseUrlSource || 'catalog'})</span>`
                    : html`<span class="ui-small ui-muted">Not in catalog${freeCat.baseUrlUnknownReason ? ' — ' + freeCat.baseUrlUnknownReason : ''}. Set a base URL override on the account if requests cannot resolve.</span>`}</dd>
                </dl>
              </div><//>`; })()}
          <${Card} title="Routing">
            <div class="pv2-route-grid">
              <div class="pv2-route-card">
                <h3>Which account serves a request</h3>
                <span class="pv2-actual">Actual now: <b>${!selMode ? 'reading…'
                  : selMode.failed ? "couldn't read — unchanged"
                  : selMode.effective + (selMode.mode ? ' (this provider)' : ' (gateway default, inherited)')}</b>
                  ${selMode && selMode.failed ? html` <${Button} variant="ghost" sm onClick=${loadSelection}>Retry<//>` : null}</span>
                <${Field} id="pv2-strategy" label="Account strategy for this provider"
                  help="Overrides the gateway default for this provider only. Saves immediately.">
                  <select class="ui-select" id="pv2-strategy" aria-label="Account strategy for this provider"
                    disabled=${!selMode || selMode.failed || b === 'selection'} value=${selMode && !selMode.failed ? selMode.mode : ''}
                    onChange=${(e) => { const v = e.currentTarget.value;
                      doAct('selection', async () => {
                        const d = await api('/v1/providers/' + encodeURIComponent(g.id) + '/selection',
                          { method:'PUT', headers:{ 'content-type':'application/json' },
                            body: JSON.stringify({ mode: v || null }) });
                        setSelMode({ mode:(d && d.mode) || '',
                          effective:(d && d.effective_mode) || v || (selMode && selMode.global) || 'smart',
                          global:(d && d.global_mode) || (selMode && selMode.global) || 'smart' });
                        say(v ? 'Account strategy for this provider: ' + v
                          : 'Account strategy inherits the gateway default'); }); }}>
                    <option value="">${selMode && selMode.failed ? "Couldn't read the current strategy"
                      : 'Inherit gateway default' + (selMode ? ' — currently ' + selMode.global : '')}</option>
                    <option value="smart">Smart — cache affinity + quota headroom + load</option>
                    <option value="headroom">Headroom — most quota left first</option>
                    <option value="round-robin">Round-robin — rotate accounts in order</option>
                  </select><//>
              </div>
              <div class="pv2-route-card">
                <h3>Where requests leave from</h3>
                <span class="pv2-actual">Provider assignment: <b>${!proxySel ? 'reading…'
                  : proxySel.failed ? "couldn't read — unchanged"
                  : proxySel.value ? (() => { const px = proxySel.list.find((x) => x.id === proxySel.value);
                      return px ? (px.name || px.id) + (px.enabled === false ? ' (disabled)' : '')
                        : proxySel.value + ' (missing from pool)'; })()
                  : proxySel.inherit.replace('None — ', '')}</b>
                  ${proxySel && proxySel.failed ? html` <${Button} variant="ghost" sm onClick=${loadProxySel}>Retry<//>` : null}</span>
                <span class="ui-small ui-muted">An account's own Proxy URL or pinned exit beats this assignment.</span>
                <${Field} id="pv2-egress" label="Proxy for this provider"
                  help="Pool and chain are managed on the Proxies page.">
                  <select class="ui-select" id="pv2-egress" disabled=${!proxySel || proxySel.failed || b === 'proxy'}
                    value=${proxySel && !proxySel.failed ? proxySel.value : ''}
                    onChange=${(e) => { const v = e.currentTarget.value;
                      doAct('proxy', async () => {
                        const r = await api('/v1/providers/' + encodeURIComponent(g.id) + '/proxy',
                          { method:'PUT', headers:{ 'content-type':'application/json' },
                            body: JSON.stringify({ proxy_id: v || null }) });
                        // Reflect the saved assignment immediately; the
                        // old code only reloaded accounts, so the select
                        // snapped back to the previous value.
                        setProxySel((s2) => s2 ? { ...s2,
                          value: (r && r.proxy_id) || v } : s2);
                        say(v ? 'Proxy assigned' : 'Proxy cleared'); reload(); }); }}>
                    <option value="">${!proxySel ? 'Reading the pool…'
                      : proxySel.failed ? "Couldn't read the assignment" : proxySel.inherit}</option>
                    ${proxySel && proxySel.value && !proxySel.list.some((x) => x.id === proxySel.value)
                      ? html`<option value=${proxySel.value}>${proxySel.value} (missing from pool)</option>` : null}
                    ${proxySel && proxySel.list.map((x) => html`<option value=${x.id} disabled=${x.enabled === false}>
                      ${x.name || x.id} · ${x.kind}${x.enabled === false ? ' (disabled)' : ''}</option>`)}
                  </select><//>
                ${proxySel && !proxySel.value && html`<span class="ui-small ui-muted" role="status">${proxySel.note}</span>`}
              </div>
            </div><//>
          ${summarySection()}
          <${Card} title=${'Accounts ' + g.conns.length} flush
            actions=${html`<span class="pv2-bulk">
              <button type="button" class=${'ui-btn ghost sm' + (panel === 'proxies' ? ' ui-armed' : '')}
                aria-expanded=${panel === 'proxies' ? 'true' : 'false'}
                onClick=${() => { const open = panel !== 'proxies'; setPanel(open ? 'proxies' : '');
                  if (open) setTimeout(() => { const el = document.getElementById('pv2-distribute-panel');
                    if (el) el.scrollIntoView({ block:'nearest', behavior:'smooth' }); }, 60); }}>
                <${Icon} name="lan" />Distribute proxies</button>
              <${Button} variant="ghost" sm icon="link_off" disabled=${bulkRunning || !selConns.some((c) => cProxy(c))}
                title="Clears the Proxy URL typed on each selected account. Pinned pool exits stay."
                onClick=${() => bulk('rmproxy', (c) => patchConn(c.id, { proxy_url:null }), 'Account proxy URLs removed (pins kept)')}>Remove proxies from selected (${selConns.filter((c) => cProxy(c)).length})<//>
              <${Button} variant="ghost" sm icon="play_arrow" disabled=${b === 'testall'}
                title="Checks each enabled account's key (auth/quota/models) — sends no messages"
                onClick=${() => bt('provider', g.id)}>Test all keys<//>
              <${Button} variant="ghost" sm icon="swap_vert"
                onClick=${() => setPanel(panel === 'reorder' ? '' : 'reorder')}>Reorder<//>
              <${Button} variant="primary" sm icon="add"
                onClick=${addAccount}>Add account<//></span>`}>
            <div style="padding:var(--sp-3) var(--sp-4);display:grid;gap:var(--sp-3)">
              <${Toolbar} label="Account filters" wrap>
                <label class="pv2-check"><input type="checkbox"
                  checked=${pageConns.length > 0 && pageConns.every((c) => sel.has(c.id))}
                  aria-label="Select all visible accounts"
                  onChange=${(e) => { const s2 = new Set(sel);
                    pageConns.forEach((c) => e.currentTarget.checked ? s2.add(c.id) : s2.delete(c.id));
                    setSel(s2); }} />
                  ${sel.size ? sel.size + ' selected'
                    + (selConns.filter((c) => !conns.some((x) => x.id === c.id)).length
                      ? ' (' + selConns.filter((c) => !conns.some((x) => x.id === c.id)).length + ' hidden by filters)' : '')
                    : conns.length + ' of ' + g.conns.length + ' accounts'}</label>
                <div class="pv2-search"><${Search} label="Search accounts" placeholder="Search accounts…"
                  value=${dq} onInput=${setDq} /></div>
                <${Segmented} label="Account state" value=${dmode} onChange=${setDmode}
                  options=${[{ value:'all', label:'All' }, { value:'ok', label:'Active' },
                    { value:'err', label:'Error' }, { value:'off', label:'Disabled' },
                    { value:'auth', label:'Auth rejected' },
                    { value:'credits', label:'Credits exhausted' }]} />
                <select class="ui-select" aria-label="Sort accounts" value=${sort}
                  onChange=${(e) => setSort(e.currentTarget.value)} style="width:auto">
                  <option value="priority">Priority</option><option value="name">Name</option>
                  <option value="sync">Last sync</option></select>
                <${Segmented} label="Account layout" value=${aview} onChange=${setAview}
                  options=${[{ value:'cards', label:'Cards' }, { value:'list', label:'List' }]} />
              <//>
              ${sel.size > 0 && html`<div class="pv2-bulk" role="toolbar" aria-label="Bulk actions">
                <span class="ui-small">${sel.size} selected${selConns.filter((c) => !conns.some((x) => x.id === c.id)).length
                  ? ' · ' + selConns.filter((c) => !conns.some((x) => x.id === c.id)).length + ' hidden by filters' : ''}</span>
                <${Button} variant="ghost" sm onClick=${() => bulk('btest', async (c) => {
                  const v = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/test',
                    { method:'POST', headers:{ 'content-type':'application/json' },
                      body: JSON.stringify({ mode:'key' }) });
                  if (!v || !v.ok) throw new Error((v && v.detail) || 'failed'); }, 'Key-tested')}>Test selected keys<//>
                <${Button} variant="ghost" sm onClick=${() => bulk('ben', (c) => patchConn(c.id, { enabled:true }), 'Enabled')}>Enable<//>
                <${Button} variant="ghost" sm onClick=${() => bulk('bdis', (c) => patchConn(c.id, { enabled:false }), 'Disabled')}>Disable<//>
                <${Button} variant="ghost" sm disabled=${b === 'sync'} onClick=${syncProvider}>${b === 'sync' ? 'Syncing…' : 'Sync models'}<//>
                <${Button} variant="ghost" sm disabled=${bulkRunning} onClick=${(e) => {
                  if (!window.uiArmConfirm(e.currentTarget, 'Confirm delete ' + sel.size)) return;
                  bulk('bdel', (c) => api('/v1/provider-connections/' + encodeURIComponent(c.id), { method:'DELETE' }), 'Deleted'); }}>Delete (${sel.size})<//>
                <${Button} variant="ghost" sm onClick=${() => setSel(new Set())}>Clear<//>
              </div>`}
              ${bulkMsg && html`<p class="ui-small" role="status" style="margin:0">${bulkMsg}</p>`}
              ${panel === 'proxies' && html`<div id="pv2-distribute-panel"><${DistributeS} g=${g} reload=${reload} /></div>`}
              ${panel === 'reorder' && html`<div class="pv2-tip" role="status">
                <div>Priority order — #1 preferred between near-equal accounts. Saved immediately.</div>
                ${orderedConns.slice(0, reorderLimit).map((c, i) => { const st = rowStatus(c, p);
                  return html`<div key=${c.id} style="display:flex;gap:8px;align-items:center;margin-top:6px">
                  <span class="ui-mono">#${i + 1}</span><span class="pv2-grow">${c.name || c.id}</span>
                  ${(st.k === 'auth' || st.k === 'credits') && html`<${Badge} tone="err">${st.label}<//>`}
                  <button type="button" class="ui-iconbtn" aria-label=${'Move ' + (c.name || c.id) + ' up'}
                    disabled=${i === 0 || b === 'reorder'} onClick=${() => moveConn(c, -1)}><${Icon} name="arrow_upward" /></button>
                  <button type="button" class="ui-iconbtn" aria-label=${'Move ' + (c.name || c.id) + ' down'}
                    disabled=${i === orderedConns.length - 1 || b === 'reorder'} onClick=${() => moveConn(c, 1)}><${Icon} name="arrow_downward" /></button>
                </div>`; })}
                ${orderedConns.length > reorderLimit && html`<div style="margin-top:8px">
                  <${Button} variant="ghost" sm onClick=${() => setReorderLimit(reorderLimit + 50)}>
                    Show more (${orderedConns.length - reorderLimit} left)<//></div>`}
              </div>`}
            </div>
            ${conns.length ? (aview === 'cards'
              ? html`<div class="pv2-acct-grid">${pageConns.map(acctCard)}</div>`
              : pageConns.map(row))
              : html`<${Empty} icon="search_off" text="No account matches this filter." />`}
            ${conns.length > PAGE && html`<nav class="pv2-pager" aria-label="Account pages">
              <${Button} variant="ghost" sm disabled=${page === 0}
                onClick=${() => setApage(page - 1)}>Previous<//>
              <span class="ui-small ui-muted">Page ${page + 1} of ${pages} ·
                showing ${page * PAGE + 1}–${Math.min(conns.length, page * PAGE + PAGE)} of ${conns.length}</span>
              <${Button} variant="ghost" sm disabled=${page >= pages - 1}
                onClick=${() => setApage(page + 1)}>Next<//>
              ${conns.length > PAGE && html`<${Button} variant="ghost" sm
                onClick=${() => setSel(new Set(conns.map((c) => c.id)))}>Select all ${conns.length} filtered<//>`}
            </nav>`}
          <//>
          <${Card} title=${'Available models ' + modelNames.size}
            actions=${html`<span class="pv2-bulk">
              <${Button} variant="ghost" sm icon="visibility" disabled=${!g.conns.length || !modelNames.size || !!(mtestRun && mtestRun.running)}
                onClick=${() => doAct('showall', async () => {
                  const r = await batchVisibility('show', Array.from(modelNames), { provider:g.id }, () => reload());
                  say('All models shown on ' + r.connections_matched + ' accounts · '
                    + r.entries_changed + ' entries changed');
                  reload(); })}>Show all<//>
              <${Button} variant="ghost" sm icon="visibility_off" disabled=${!g.conns.length || !modelNames.size || !!(mtestRun && mtestRun.running)}
                onClick=${() => { const names = Array.from(modelNames);
                  doAct('hideall', async () => {
                    if (window.uiConfirmDialog && !await window.uiConfirmDialog('Hide all models?',
                      'Hide ' + names.length + ' models on every account of this provider? '
                      + 'They leave /v1/models and routing until shown again.', 'Hide all')) return;
                    const prior = priorHidden(names);
                    const r = await batchVisibility('hide', names, { provider:g.id }, () => reload());
                    say('All models hidden on ' + r.connections_matched + ' accounts · '
                      + r.entries_changed + ' entries changed — they leave /v1/models and routing',
                      true, 'Undo', () => doAct('showall', async () => {
                        await restoreHidden(prior);
                        say('Model visibility restored to how it was'); reload(); }));
                    reload(); }); }}>Hide all<//>
              <${Button} variant="ghost" sm icon="sync" disabled=${!g.conns.length || b === 'sync' || !!(mtestRun && mtestRun.running)}
              onClick=${syncProvider}>${b === 'sync' ? 'Syncing…' : 'Sync'}<//></span>`}>
            <div class="pv2-stack">
              <${Toolbar} label="Model filters" wrap>
                <div class="pv2-search"><${Search} label="Filter models" placeholder="Filter models…"
                  value=${mq} onInput=${setMq} /></div>
                <${Segmented} label="Model visibility" value=${mvis} onChange=${setMvis}
                  options=${[{ value:'all', label:'All' }, { value:'visible', label:'Visible' },
                    { value:'partial', label:'Partly hidden' }, { value:'hidden', label:'Hidden' }]} />
                <label class="pv2-check"><input type="checkbox" checked=${mfree}
                  onChange=${(e) => setMfree(e.currentTarget.checked)} />Free only</label>
                <select class="ui-select" aria-label="Sort models" value=${msort} style="width:auto"
                  onChange=${(e) => setMsort(e.currentTarget.value)}>
                  <option value="name">Name</option><option value="context">Context</option></select>
                <span class="ui-small ui-muted">${modelRows.length} shown ·
                  hidden models leave <span class="ui-mono">/v1/models</span> and routing</span>
              <//>
              <div class="pv2-bulk" role="toolbar" aria-label="Model test actions">
                ${mtestRun && mtestRun.running && mtestRun.phase === 'single'
                  ? html`<${Button} variant="ghost" sm icon="play_arrow" disabled=${true}>Testing one model…<//>`
                  : mtestRun && mtestRun.running
                  ? html`<${Button} variant="ghost" sm icon="stop"
                      onClick=${() => { mtestCancel.current = true; }}>Cancel model tests<//>`
                  : html`<${Button} variant="ghost" sm icon="play_arrow"
                      disabled=${!modelRows.length || !g.conns.some((c) => c.enabled)}
                      title="Tests accounts in priority order until one works, then sends one message per model shown by the current filter through it, 3 at a time. If no account works, nothing is tested or hidden."
                      onClick=${testAllModels}>Test all models (${modelRows.length} shown)<//>`}
                <label class="pv2-check" title="After the run, hide models that failed permanently (model gone, auth, billing). Rate-limited, transient and egress-blocked models stay visible.">
                  <input type="checkbox" checked=${autoHideFailed}
                    disabled=${!!(mtestRun && mtestRun.running)}
                    onChange=${(e) => setAutoHideFailed(e.currentTarget.checked)} />
                  Auto-hide permanently failed</label>
                <span class="ui-small ui-muted">one message per shown model · first working account</span>
              </div>
              ${mtestRun && html`<div class="pv2-testbar" role="status" aria-live="polite" style="margin:0">
                <span>${mtestRun.running && mtestRun.phase === 'preflight'
                    ? 'Checking account ' + ((mtestRun.preflightIndex || 0) + 1)
                      + '/' + (mtestRun.preflightTotal || '?') + ': ' + mtestRun.accountName
                      + (mtestRun.preflightTried && mtestRun.preflightTried.length
                        ? ' · ' + mtestRun.preflightTried.length + ' failed so far' : '')
                    : mtestRun.running && mtestRun.phase === 'single'
                      ? 'Testing one model' + (mtestRun.accountName
                          ? ' via ' + mtestRun.accountName : ' (checking accounts)')
                    : mtestRun.running ? 'Testing models via ' + mtestRun.accountName
                      + (mtestRun.preflightTried && mtestRun.preflightTried.length
                        ? ' (' + mtestRun.preflightTried.length + ' account'
                          + (mtestRun.preflightTried.length === 1 ? '' : 's') + ' failed preflight)' : '')
                    : 'Model tests' + (mtestRun.cancelled ? ' cancelled' : ' finished')
                      + (mtestRun.accountName ? ' via ' + mtestRun.accountName : '')}
                  · <b>${mtestRun.done}/${mtestRun.total}</b>
                  · ${mtestRun.passed} passed${mtestRun.failed ? ' · ' + mtestRun.failed + ' failed' : ''}
                  ${mtestRun.hiddenCount ? ' · ' + mtestRun.hiddenCount + ' hidden' : ''}</span>
                <span class="track"><span class="fill" style=${'width:'
                  + (mtestRun.total ? Math.round(mtestRun.done / mtestRun.total * 100) : 0) + '%'}></span></span>
                ${!mtestRun.running && mtestRun.hiddenCount
                  ? html`<${Button} variant="ghost" sm onClick=${undoAutoHide}>Undo hide (${mtestRun.hiddenCount})<//>` : null}
                ${!mtestRun.running
                  ? html`<${Button} variant="ghost" sm onClick=${() => setMtestRun(null)}>Dismiss<//>` : null}
              </div>`}
            ${modelRows.length ? html`<div class="pv2-mgrid">${modelRows.slice(0, mlimit).map((r) => {
              const tags = window.modelTags ? window.modelTags(r.meta, r.m) : [];
              return html`<article key=${r.m} class=${'pv2-mcard' + (r.hidden ? ' is-hidden' : '')}>
                <div class="pv2-mcard-top">
                  <span class="ui-mono pv2-mname" title=${'Gateway id: ' + gatewayId(g.id, r.m)}>${gatewayId(g.id, r.m)}</span>
                  <${Badge} tone=${r.hidden || !g.conns.length ? '' : 'ok'} dot=${!r.hidden && !!g.conns.length}>
                    ${!g.conns.length ? 'no accounts' : r.hidden ? 'hidden' : r.hiddenCount ? 'partly hidden' : 'visible'}<//>
                </div>
                <div class="pv2-chips">
                  <${Badge} tone=${r.meta.free ? 'ok' : ''} title=${r.meta.free ? 'Free model' : 'Not a free model'}>${r.meta.free ? 'free' : 'paid / unknown'}<//>
                  ${tags.map((t) => html`<${Badge} key=${t.label}>${t.label}${t.inferred ? ' (inferred)' : ''}<//>`)}
                  ${r.ctx ? html`<${Badge} title="Context window">ctx ${fmtCtx2(r.ctx)}<//>` : null}
                  ${num(r.meta.maxOutputTokens) ? html`<${Badge} title="Max output tokens">out ${fmtCtx2(num(r.meta.maxOutputTokens))}<//>` : null}
                  ${r.meta.supportsReasoning ? html`<${Badge}>thinking<//>` : null}
                </div>
                <div class="pv2-mtestslot">${mtestBadge(r.m)}</div>
                <div class="pv2-acts">
                  <${IconButton} icon="play_arrow" title="Test this model (one message, first working account)" disabled=${b === 'mtest' || !g.conns.length || !!(mtestRun && mtestRun.running)} onClick=${() => testModel(r.m)} />
                  <${IconButton} icon=${r.hidden ? 'visibility' : 'visibility_off'}
                    title=${r.hidden ? 'Show model' : 'Hide model'}
                    disabled=${b === 'mhide' || !g.conns.length || !!(mtestRun && mtestRun.running)}
                    onClick=${() => setModelHidden(r.m, !r.hidden)} />
                  <${IconButton} icon="content_copy" title=${'Copy gateway id ' + gatewayId(g.id, r.m)}
                    onClick=${() => copyText(gatewayId(g.id, r.m))} />
                  <${IconButton} icon="edit" title="Edit model details"
                    onClick=${() => od({ kind:'model-edit', provider:g.id, model:r.m, meta:r.meta })} />
                </div>
              </article>`; })}</div>
              ${modelRows.length > mlimit && html`<div><${Button} variant="ghost" sm
                onClick=${() => setMlimit(mlimit + 24)}>Show more (${modelRows.length - mlimit} left)<//></div>`}`
            : html`<${Empty} icon="model_training"
                text=${modelNames.size ? 'No model matches this filter.' : 'No models synced yet — run Sync.'} />`}
            </div>
          <//>
        </div>`;
      }

      // OAuth sign-in (seam: POST /v1/oauth/start {connectionId} ->
      // {authorizeUrl,redirectUri,expiresAt}; GET /v1/oauth/status?
      // connectionId= poll; POST /v1/oauth/complete paste fallback).
      // Client fields go through the existing PATCH oauth metadata.
      // Cookie providers have no such flow — say so, never fake one.
      function OAuthDrawer({ drawer: dr }) {
        const grp = groups.find((g) => g.id === dr.provider);
        const existing = dr.conn || (grp && (grp.conns.find((c) => !hasCredential(c)) || grp.conns[0])) || null;
        const [connId, setConnId] = useState(existing ? existing.id : '');
        const [f, setF] = useState({ clientId:(existing && oauthOf(existing) && oauthOf(existing).clientId) || '',
          clientSecret:'', authorizeUrl:'',
          tokenUrl:(existing && oauthOf(existing) && oauthOf(existing).tokenUrl) || '',
          scope:'', paste:'' });
        const expectedState = useRef('');
        const [st, setSt] = useState({ phase:'idle', msg:'', url:'', redirectUri:'' });
        const pollRef = useRef(null); const createdDraft = useRef(false);
        useEffect(() => () => { if (pollRef.current) clearInterval(pollRef.current); }, []);
        const set = (k, v) => setF((x) => ({ ...x, [k]:v }));
        const signedIn = existing && oauthOf(existing)
          && (oauthOf(existing).hasAccessToken || oauthOf(existing).hasRefreshToken);
        // Status shape (pinned backend-side): {pending, hasAccessToken,
        // hasRefreshToken, …} — presence only, never token values.
        const statusDone = (d) => { const v = String((d && (d.status || d.state)) || '').toLowerCase();
          return !!(d && ((d.pending === false && (d.hasAccessToken || d.hasRefreshToken))
            || d.connected || d.signedIn || d.signed_in || d.ok === true
            || ['connected','signed_in','signed-in','complete','completed','done','ok'].includes(v))); };
        const poll = (id) => { if (pollRef.current) clearInterval(pollRef.current);
          let tries = 0;
          pollRef.current = setInterval(async () => { tries++;
            try { const d = checked(await api('/v1/oauth/status?connectionId='
                + encodeURIComponent(id), { cache:false }));
              if (statusDone(d)) { clearInterval(pollRef.current);
                if (createdDraft.current) { try { await patchConn(id, { enabled:true }); } catch (e) {} }
                setSt({ phase:'done', msg:'Signed in — this account now has OAuth credentials.', url:'', redirectUri:'' });
                say('OAuth sign-in complete for ' + (dr.name || dr.provider)); load(); return; }
              const v = String((d && (d.status || d.state)) || '');
              if (/error|fail|expired|denied/i.test(v) || (d && d.error)) {
                clearInterval(pollRef.current);
                setSt((x) => ({ ...x, phase:'error',
                  msg:'Sign-in did not complete: ' + ((d && (d.error || d.detail)) || v)
                    + '. Try again, or paste the callback below.' })); return; }
              setSt((x) => ({ ...x, phase:'waiting',
                msg:'Waiting for sign-in in the other tab… (' + (v || 'pending') + ')' }));
            } catch (e) { /* transient poll failure: keep waiting */ }
            if (tries > 150) { clearInterval(pollRef.current);
              setSt((x) => ({ ...x, phase:'error',
                msg:'Still no sign-in after 5 minutes. The link may have expired — start again, or paste the callback below.' })); }
          }, 2000); };
        const start = async () => {
          setSt({ phase:'starting', msg:'Preparing sign-in…', url:'', redirectUri:'' });
          try {
            let id = connId;
            if (!id) { id = 'conn-' + Math.random().toString(36).slice(2, 10);
              await api('/v1/provider-connections', { method:'POST',
                headers:{ 'content-type':'application/json' },
                body: JSON.stringify({ id, provider:dr.provider,
                  name:(dr.name || dr.provider) + ' account', enabled:false }) });
              setConnId(id); createdDraft.current = true; }
            const meta2 = {};
            if (f.clientId.trim()) meta2.clientId = f.clientId.trim();
            if (f.clientSecret.trim()) meta2.clientSecret = f.clientSecret.trim();
            if (f.authorizeUrl.trim()) meta2.authorizeUrl = f.authorizeUrl.trim();
            if (f.tokenUrl.trim()) meta2.tokenUrl = f.tokenUrl.trim();
            if (f.scope.trim()) meta2.scope = f.scope.trim();
            if (Object.keys(meta2).length)
              await patchConn(id, { oauth:{ providerSpecificData:meta2 } });
            const r = checked(await api('/v1/oauth/start', { method:'POST',
              headers:{ 'content-type':'application/json' },
              body: JSON.stringify({ connectionId:id }) }));
            const url = r && (r.authorizeUrl || r.authorize_url || r.url);
            if (!url) throw new Error('the gateway returned no sign-in link');
            try { expectedState.current = new URL(url).searchParams.get('state') || ''; }
            catch (e) { expectedState.current = ''; }
            setSt({ phase:'waiting', url, redirectUri:(r && r.redirectUri) || '',
              msg:'Sign-in opened in a new tab. Finish there, then come back — this page checks automatically.'
                + (r && r.expiresAt ? ' Link expires ' + abs(typeof r.expiresAt === 'number' ? r.expiresAt : Date.parse(r.expiresAt)) + '.' : '') });
            window.open(url, '_blank', 'noopener');
            poll(id); load();
          } catch (e) { setSt({ phase:'error', url:'', redirectUri:'',
            msg:friendlyErr(e) }); } };
        // Parse a pasted callback URL client-side: the backend reads
        // only `code` and consumes the pending flow before exchanging,
        // so a malformed paste must fail here, never burn the flow.
        const parsePaste = (paste) => {
          const looksUrl = /^https?:\/\//i.test(paste) || paste.startsWith('?')
            || /(^|[?&#])code=/.test(paste) || /(^|[?&#])error=/.test(paste);
          if (!looksUrl) return { code:paste };
          let params;
          try { params = new URL(paste.startsWith('?') ? 'http://localhost/' + paste
              : /^https?:\/\//i.test(paste) ? paste : 'http://localhost/?' + paste.replace(/^#/, ''))
            .searchParams; } catch (e) {
            return { error:'That paste is not a readable callback URL or code — nothing was sent, the sign-in is still waiting. Paste the full URL from the address bar, or just the code.' }; }
          if (params.get('error')) return { error:'The provider returned an error ('
            + params.get('error') + ') instead of a code — nothing was sent. Start sign-in again.' };
          const code = (params.get('code') || '').trim();
          if (!code) return { error:'No code=… found in that URL — nothing was sent, the sign-in is still waiting. Paste the full callback URL, or just the code.' };
          const st8 = params.get('state') || '';
          if (st8 && expectedState.current && st8 !== expectedState.current)
            return { error:'That callback belongs to a different sign-in attempt (state mismatch) — nothing was sent. Use the URL from the tab this page opened, or start again.' };
          return { code }; };
        const complete = async () => { if (!connId || !f.paste.trim()) return;
          const parsed = parsePaste(f.paste.trim());
          if (parsed.error) { setSt((x) => ({ ...x, phase:'error', msg:parsed.error })); return; }
          setSt((x) => ({ ...x, phase:'starting', msg:'Completing sign-in…' }));
          try {
            const body = { connectionId:connId, code:parsed.code };
            const r = checked(await api('/v1/oauth/complete', { method:'POST',
              headers:{ 'content-type':'application/json' }, body: JSON.stringify(body) }));
            if (pollRef.current) clearInterval(pollRef.current);
            if (createdDraft.current) { try { await patchConn(connId, { enabled:true }); } catch (e) {} }
            setSt({ phase:'done', url:'', redirectUri:'',
              msg:'Signed in — this account now has OAuth credentials.' });
            say('OAuth sign-in complete for ' + (dr.name || dr.provider)); load();
          } catch (e) { setSt((x) => ({ ...x, phase:'error', msg:friendlyErr(e) })); } };
        if (dr.authKind === 'cookie') return html`<${Drawer} open
          title=${'Add account — ' + (dr.name || dr.provider)}
          onClose=${() => setDrawer(null)}
          footer=${html`<${Button} variant="ghost" onClick=${() => setDrawer(null)}>Cancel<//>
            <${Button} variant="ghost" onClick=${() => setDrawer({ kind:'import' })}>Import an account<//>
            <${Button} variant="primary" onClick=${() => setDrawer({ kind:'conn', provider:dr.provider })}>Add with an API key<//>`}>
          <div class="pv2-stack"><p class="ui-small" style="margin:0">This provider signs in
            with a web session cookie, and there is no cookie sign-in flow here — a key form
            cannot create that account. Import a signed-in account export, or use an API key
            only if this provider also accepts keys.</p></div><//>`;
        return html`<${Drawer} open
          title=${(signedIn ? 'Reconnect — ' : 'Sign in — ') + (dr.name || dr.provider)}
          onClose=${() => setDrawer(null)}
          footer=${html`<${Button} variant="ghost" onClick=${() => setDrawer(null)}>
              ${st.phase === 'done' ? 'Done' : 'Cancel'}<//>
            <${Button} variant="ghost" onClick=${() => setDrawer({ kind:'import' })}>Import instead<//>
            <${Button} variant="primary" disabled=${st.phase === 'starting' || st.phase === 'done'}
              onClick=${start}>${st.phase === 'starting' ? 'Starting…'
                : signedIn ? 'Reconnect with OAuth' : 'Sign in with OAuth'}<//>`}>
          <div class="pv2-stack">
            <p class="ui-small" style="margin:0">${signedIn
              ? 'This account already has OAuth credentials. Reconnecting replaces them after you sign in again.'
              : 'Sign in on the provider’s own page; no password is typed here. '
                + (existing ? 'Credentials land on the existing account.'
                  : 'A disabled draft account is created first and only becomes usable once sign-in completes.')}</p>
            ${st.msg && html`<div class=${st.phase === 'error' ? 'ui-error' : 'pv2-verdict'}
              role=${st.phase === 'error' ? 'alert' : 'status'}><span>${st.msg}</span>
              ${st.url && html`<span>Didn’t open? <a href=${st.url} target="_blank" rel="noreferrer" aria-label="External link (opens in new tab)">Open the sign-in page</a></span>`}
              ${st.redirectUri && html`<span class="ui-small ui-muted">Redirect URI: <span class="ui-mono">${st.redirectUri}</span></span>`}
            </div>`}
            <details class="pv2-adv"><summary>Your own OAuth client (only if this provider needs one)</summary>
              <div class="pv2-stack" style="margin-top:var(--sp-3)">
                <p class="ui-small ui-muted" style="margin:0">Catalog OAuth providers need an
                  authorize URL, token URL and client ID here (built-in sign-in covers only a
                  few providers). Leave a field blank to keep what is already stored; values
                  are stored on this account and the secret is never shown back.</p>
                <${Field} id="pv2-oa-cid" label="Client ID"><input class="ui-input" id="pv2-oa-cid"
                  value=${f.clientId} spellcheck="false" autocomplete="off"
                  onInput=${(e) => set('clientId', e.currentTarget.value)} /><//>
                <${Field} id="pv2-oa-secret" label="Client secret"><input class="ui-input" id="pv2-oa-secret"
                  type="password" value=${f.clientSecret} spellcheck="false" autocomplete="off"
                  onInput=${(e) => set('clientSecret', e.currentTarget.value)} /><//>
                <${Field} id="pv2-oa-authorize" label="Authorize URL"><input class="ui-input" id="pv2-oa-authorize"
                  value=${f.authorizeUrl} spellcheck="false" placeholder="https://…/oauth/authorize"
                  onInput=${(e) => set('authorizeUrl', e.currentTarget.value)} /><//>
                <${Field} id="pv2-oa-token" label="Token URL"><input class="ui-input" id="pv2-oa-token"
                  value=${f.tokenUrl} spellcheck="false" placeholder="https://…/oauth/token"
                  onInput=${(e) => set('tokenUrl', e.currentTarget.value)} /><//>
                <${Field} id="pv2-oa-scope" label="Scope (optional)"><input class="ui-input" id="pv2-oa-scope"
                  value=${f.scope} spellcheck="false"
                  onInput=${(e) => set('scope', e.currentTarget.value)} /><//>
              </div></details>
            <fieldset class="pv2-adv"><legend>Sign-in didn’t come back?</legend>
              <div class="pv2-stack">
                <${Field} id="pv2-oa-paste" label="Paste the callback URL or code"
                  help="If the provider shows a code, or your browser lands on a dead localhost page, paste that full URL (or just the code) here.">
                  <input class="ui-input" id="pv2-oa-paste" value=${f.paste} spellcheck="false"
                    autocomplete="off" placeholder="http://localhost…?code=… or the code alone"
                    onInput=${(e) => set('paste', e.currentTarget.value)} /><//>
                <div><${Button} variant="ghost" sm disabled=${!connId || !f.paste.trim()}
                  title=${connId ? '' : 'Start sign-in first so there is an account to complete'}
                  onClick=${complete}>Complete sign-in from paste<//>
                  ${!connId && html`<span class="ui-small ui-muted"> Start sign-in first.</span>`}</div>
              </div></fieldset>
            <p class="ui-small ui-muted" style="margin:0">Only use an API key instead if this
              provider also accepts keys: <button type="button" class="pv2-qsee"
                onClick=${() => setDrawer({ kind:'conn', provider:dr.provider })}>add with an API key</button>.</p>
          </div><//>`;
      }

      function BatchAdd({ provider, reload }) {
        const [keys, setKeys] = useState(''); const [prefix, setPrefix] = useState('acct');
        const [bulkBase, setBulkBase] = useState('');
        const [out, setOut] = useState(null); const [busy2, setBusy2] = useState(false);
        const [masked, setMasked] = useState(true);
        const parsed = keys.split(/\r?\n/).map((x) => x.trim()).filter(Boolean);
        const unique = [...new Set(parsed)];
        const dupes = parsed.length - unique.length;
        const grp = groups.find((g) => g.id === provider);
        const donor = grp && (grp.conns.find(isSetupConn) || grp.conns.find((x) => cBase(x)));
        const provMetaB = meta(provider);
        const needsBaseB = needsBaseOf(provMetaB);
        const go = async () => {
          if (needsBaseB && !bulkBase.trim() && !(donor && cBase(donor))) {
            setOut({ text:'This local gateway needs its base URL first — e.g. http://127.0.0.1:<port>/v1. Nothing was added.', errs:[] }); return; }
          if (!unique.length && !keyOptionalOf(provMetaB)) { setOut({ text:'Paste at least one key.', errs:[] }); return; }
          // Continue numbering after existing "<prefix> N" accounts so a
          // second batch does not restart at 1 and collide by name.
          const base = prefix.trim() || 'acct';
          let next = 1;
          (grp ? grp.conns : []).forEach((c) => {
            const m = String(c.name || '').match(new RegExp('^' + base.replace(/[.*+?^${}()|[\]\\]/g, '\\$&') + ' (\\d+)$'));
            if (m) next = Math.max(next, Number(m[1]) + 1); });
          const keyList = unique.length ? unique : [''];
          const entries = keyList.map((k, i) => {
            const entry = { provider, name:base + ' ' + (next + i) };
            if (k) entry.api_key = k;
            if (bulkBase.trim()) entry.base_url = bulkBase.trim();
            // Same donor copy as single add: compat/custom accounts are
            // unreachable without the setup record's base URL/models.
            if (donor && (isCompat(provider) || meta(provider).customKind)) {
              entry.base_url = cBase(donor);
              if (cModels(donor).length) entry.models = cModels(donor);
            }
            if (meta(provider).customKind) entry.custom_kind = meta(provider).customKind;
            return entry; });
          setBusy2(true);
          try {
            const res = await api('/v1/provider-connections/import', { method:'POST',
              headers:{ 'content-type':'application/json' },
              body: JSON.stringify({ connections: entries }) });
            const errs = arr(res && res.errors);
            const imported = num(res && res.imported);
            setOut({ text: imported + ' added'
              + (dupes ? ' \u00b7 ' + dupes + ' duplicate' + (dupes === 1 ? '' : 's') + ' in the paste skipped' : '')
              + (errs.length ? ' \u00b7 ' + errs.length + ' rejected \u2014 only the rejected keys stay below, so retrying cannot duplicate the added ones' : ''), errs });
            if (errs.length) {
              const rejected = errs.map((e) => unique[num(e.index)]).filter(Boolean);
              setKeys(rejected.join('\n'));
            } else setKeys('');
            if (imported) reload();
          } catch (e) {
            setOut({ text: ((e && e.message) || 'Import failed')
              + ' \u2014 outcome unknown; check the account list before retrying so added keys are not duplicated.', errs:[] }); }
          setBusy2(false); };
        return html`<div class="pv2-stack">
          ${needsBaseB && html`<${Field} id="pv2-batch-base" label="Base URL (required — local gateway)"
              help=${'Where this gateway actually runs. ' + (provMetaB.baseUrl ? 'Catalog example: ' + provMetaB.baseUrl + '.' : 'Use the address it listens on.')}>
              <input class="ui-input" id="pv2-batch-base" spellcheck="false"
                placeholder=${provMetaB.baseUrl || 'http://127.0.0.1:<port>/v1'} value=${bulkBase}
                onInput=${(e) => setBulkBase(e.currentTarget.value)} /><//>`}
          ${!needsBaseB && provMetaB.isLocal && provMetaB.baseUrl && html`<p class="ui-small ui-muted" style="margin:0">Uses the default base URL <span class="ui-mono">${provMetaB.baseUrl}</span> — no need to type it. Override per account after adding if yours runs elsewhere.</p>`}
          <${Field} id="pv2-batch-keys" label=${'Batch add accounts \u2014 one API key per line' + (keyOptionalOf(provMetaB) ? ' (key optional)' : '')}
            help=${'Each key becomes an account named ' + (prefix.trim() || 'acct') + ' N, continuing after existing numbers. '
              + (donor && (isCompat(provider) || meta(provider).customKind)
                ? 'Base URL and models are copied from the provider setup record. ' : '')
              + 'Proxy and API-type overrides are per account \u2014 set them after adding.'}>
            <textarea class=${'ui-textarea' + (masked ? ' pv2-masked' : '')} id="pv2-batch-keys" rows="4" spellcheck="false"
              autocomplete="off" placeholder=${'sk-aaa\u2026\nsk-bbb\u2026'} value=${keys}
              onInput=${(e) => setKeys(e.currentTarget.value)} /><//>
          <label class="pv2-check"><input type="checkbox" checked=${masked}
            onChange=${(e) => setMasked(e.currentTarget.checked)} />Hide keys while typing</label>
          ${parsed.length ? html`<span class="ui-small" role="status">${unique.length} key${unique.length === 1 ? '' : 's'} to add${dupes ? ' \u00b7 ' + dupes + ' duplicate' + (dupes === 1 ? '' : 's') + ' in the paste will be skipped' : ''}. Keys already on this provider cannot be checked here \u2014 existing keys are only shown masked.</span>` : null}
          <div class="pv2-bulk"><label class="ui-small ui-muted" for="pv2-batch-prefix">Name prefix</label><input class="ui-input" id="pv2-batch-prefix" aria-label="Account name prefix" value=${prefix}
              onInput=${(e) => setPrefix(e.currentTarget.value)} style="width:160px" />
            <${Button} variant="primary" sm disabled=${busy2 || (!unique.length && !keyOptionalOf(provMetaB))} onClick=${go}>Add ${unique.length || (keyOptionalOf(provMetaB) ? 1 : '')} accounts<//></div>
          ${out && html`<div class="ui-small" role="status">${out.text}
            ${out.errs.length ? html`<ul>${out.errs.map((e) => html`<li key=${e.index}>
              Entry ${num(e.index) + 1}: ${e.error || e.message || 'rejected'}</li>`)}</ul>` : null}
          </div>`}
        </div>`;
      }

      function Distribute({ g, reload }) {
        // Pool mode distributes by id server-side (POST /v1/proxies/distribute):
        // the real dial URL never reaches the browser, only masked forms do.
        // Relays are excluded by the backend; manual URLs are the operator's
        // own text and are patched per account.
        const [rotate, setRotate] = useState(true);
        const [usePool, setUsePool] = useState(true);
        const [pool, setPool] = useState(null); // {count, enabled, skipped, fallback, pins, masterOff, relays, disabled} | null = loading
        const [list, setList] = useState(''); const [out, setOut] = useState(''); const [busy2, setBusy2] = useState(false);
        const loadPool = () => { setPool(null);
          api('/v1/proxies').then((d) => { const all = arr(d && d.proxies);
            const tunnels = all.filter((x) => x.enabled !== false && x.kind !== 'cf_relay');
            const sel = alivePool(tunnels);
            setPool({ count: sel.usable.length, enabled: tunnels.length,
              skipped: sel.skipped, skippedTotal: sel.skippedTotal, fallback: sel.fallback,
              relays: all.filter((x) => x.kind === 'cf_relay').length,
              disabled: all.filter((x) => x.enabled === false && x.kind !== 'cf_relay').length,
              masterOff: !!(d && d.proxies_enabled === false),
              pins: (d && d.account_assignments) || {} }); })
            .catch(() => setPool({ count:0, enabled:0, pins:{}, failed:true })); };
        useEffect(loadPool, []);
        const targets = g.conns.filter((c) => c.enabled);
        // One URL per line only: splitting on commas/spaces breaks
        // passwords that contain them.
        const manualUrls = list.split(/\r?\n/).map((x) => x.trim()).filter(Boolean);
        const manualCount = manualUrls.length;
        const sourceCount = usePool ? (pool ? pool.count : 0) : manualCount;
        const preview = sourceCount && targets.length
          ? (rotate
            ? targets.length + ' accounts \u00f7 ' + sourceCount + ' prox' + (sourceCount === 1 ? 'y' : 'ies')
              + ' \u2014 round-robin'
            : 'All ' + targets.length + ' accounts share one proxy')
          : null;
        // A stale pin would resurface if the assigned URL were later
        // removed. Pins are re-read right before distributing (the
        // panel-load snapshot goes stale), cleared with progress, and
        // named in the confirm. Atomic server-side clearing is ledgered
        // for eris; until then this is one PUT per pinned account.
        const freshPins = async () => {
          try { const d = await api('/v1/proxies', { cache:false });
            return { pins:(d && d.account_assignments) || {}, fresh:true }; }
          catch (e) { return { pins:(pool && pool.pins) || {}, fresh:false }; } };
        const pinnedTargets = (pins) => targets.filter((c) => pins[c.id]);
        const clearPins = async (pins) => { const list2 = pinnedTargets(pins); let fail = 0;
          for (let i = 0; i < list2.length; i++) {
            setOut('Clearing pinned exits\u2026 ' + (i + 1) + '/' + list2.length
              + ' (' + (list2[i].name || list2[i].id) + ')');
            try { await api('/v1/proxies/account/' + encodeURIComponent(list2[i].id),
              { method:'PUT', headers:{ 'content-type':'application/json' },
                body: JSON.stringify({ proxy_id:null }) }); }
            catch (e) { fail++; } }
          return fail; };
        const pinNote = (pins, fresh) => { const n = pinnedTargets(pins).length;
          return (n ? ' ' + n + ' pinned exit' + (n === 1 ? '' : 's')
              + ' on these accounts will be cleared (the new Proxy URL replaces '
              + (n === 1 ? 'it' : 'them') + ').' : ' No pinned exits on these accounts.')
            + (fresh ? '' : ' Pins could not be re-read just now, so a pin added since this panel opened may survive.'); };
        const copiedNote = ' The proxy URL is copied onto each account: editing, '
          + 'rotating or disabling the pool proxy later does not update these '
          + 'accounts until you redistribute.';
        // Mirror backend proxy-URL rules (egress ProxyUrl::parse +
        // masked check) so every pasted URL is validated before the
        // first write — a bad URL at position k must not leave earlier
        // accounts overwritten. Errors name line + reason only, never
        // the pasted URL (it can carry user:pass@).
        const validateManual = (urls) => { const bad = [];
          urls.forEach((u, i) => { const line = i + 1;
            if (/[\u0000-\u001f\u007f]/.test(u)) { bad.push({ line, why:'contains control characters' }); return; }
            const authority = (u.split('://')[1] || '').split(/[/?#]/)[0];
            if (u.startsWith('<') || authority.includes('**') || authority.includes('.*')
                || authority.includes('*.') || authority.includes('\u2022') || authority.includes('\u2026')) {
              bad.push({ line, why:'looks masked — paste the full URL, not the display form' }); return; }
            let parsed;
            try { parsed = new URL(u); } catch (e) {
              bad.push({ line, why:'not a URL (needs scheme://host:port)' }); return; }
            const scheme = parsed.protocol.replace(':', '').toLowerCase();
            if (!['http','https','socks5','socks5h'].includes(scheme)) {
              bad.push({ line, why:'unsupported scheme "' + scheme + '" (use http, https, socks5 or socks5h)' }); return; }
            if (!parsed.hostname) { bad.push({ line, why:'no host' }); return; }
            if ((scheme === 'socks5' || scheme === 'socks5h') && !parsed.port) {
              bad.push({ line, why:'socks needs an explicit port, e.g. socks5://host:1080' }); return; }
          });
          return bad; };
        const go = async () => {
          if (!targets.length) { setOut('No enabled accounts on this provider.'); return; }
          if (usePool) {
            if (!pool || !pool.count) { setOut(pool && pool.enabled
              ? 'No alive proxies to distribute \u2014 ' + skippedText({ ...pool.skipped, total: pool.skippedTotal })
                + '. Test the proxies or add a working one first; nothing was assigned.'
              : 'No enabled proxies in the pool.'); return; }
            const { pins, fresh } = await freshPins();
            if (window.uiConfirmDialog && !await window.uiConfirmDialog('Distribute pool proxies?',
              'Assign ' + (pool.fallback ? 'untested/stale (none recently tested ok)' : 'alive')
              + ' pool proxies to ' + targets.length + ' enabled account'
              + (targets.length === 1 ? '' : 's') + (rotate ? ' round-robin' : ' (one proxy for all)')
              + ', overwriting their current proxy assignment?'
              + (pool.skippedTotal ? ' ' + skippedText({ ...pool.skipped, total: pool.skippedTotal }) + '.' : '')
              + pinNote(pins, fresh) + copiedNote
              + ' Disabled accounts are untouched.',
              'Distribute')) return;
            setBusy2(true); setOut('Distributing to ' + targets.length + ' accounts\u2026');
            try {
              const r = await api('/v1/proxies/distribute', { method:'POST',
                headers:{ 'content-type':'application/json' },
                body: JSON.stringify({ connection_ids: targets.map((c) => c.id), rotate }) });
              const pinFail = await clearPins(pins);
              const skipped = skippedText(r && r.skipped);
              setOut(num(r && r.assigned) + ' accounts updated'
                + (r && r.selection === 'not_known_dead'
                  ? ' \u00b7 no recently-tested-ok proxies, used untested/stale ones' : '')
                + (skipped ? ' \u00b7 ' + skipped : '')
                + (pinFail ? ' \u00b7 ' + pinFail + ' pin(s) not cleared' : ''));
              loadPool();
              reload();
            } catch (e) { setOut((e && e.message) || 'Distribute failed'); }
            setBusy2(false); return; }
          const urls = manualUrls;
          if (!urls.length) { setOut('Paste at least one proxy URL, one per line.'); return; }
          const bad = validateManual(urls);
          if (bad.length) {
            setOut(bad.length + ' of ' + urls.length + ' pasted URL' + (urls.length === 1 ? '' : 's')
              + ' cannot be used — ' + bad.slice(0, 5).map((b) => 'line ' + b.line + ': ' + b.why).join('; ')
              + (bad.length > 5 ? '; and ' + (bad.length - 5) + ' more' : '')
              + '. Nothing was changed.');
            return; }
          const { pins, fresh } = await freshPins();
          if (window.uiConfirmDialog && !await window.uiConfirmDialog('Distribute proxies?',
            'Overwrite the Proxy URL on ' + targets.length + ' enabled account'
            + (targets.length === 1 ? '' : 's') + ' with ' + urls.length + ' pasted URL'
            + (urls.length === 1 ? '' : 's') + (rotate ? ' round-robin' : ' (same URL for all)')
            + '?' + pinNote(pins, fresh) + copiedNote
            + ' Disabled accounts are untouched.', 'Distribute')) return;
          setBusy2(true); let ok = 0; const failed = [];
          for (let i = 0; i < targets.length; i++) {
            try { await patchConn(targets[i].id, { proxy_url: rotate ? urls[i % urls.length] : urls[0] }); ok++; }
            catch (e) { failed.push((targets[i].name || targets[i].id) + ' (' + ((e && e.message) || 'failed') + ')'); }
            setOut('Applying\u2026 ' + (i + 1) + '/' + targets.length); }
          const pinFail = await clearPins(pins);
          setOut(ok + ' of ' + targets.length + ' accounts updated'
            + (failed.length ? ' \u00b7 ' + failed.length + ' failed: ' + failed.slice(0, 5).join(', ')
              + (failed.length > 5 ? ', and ' + (failed.length - 5) + ' more' : '') : '')
            + (pinFail ? ' \u00b7 ' + pinFail + ' pin(s) not cleared' : ''));
          setBusy2(false); reload(); };
        return html`<div class="pv2-stack">
          <label class="pv2-check"><input type="checkbox" checked=${usePool}
            onChange=${(e) => setUsePool(e.currentTarget.checked)} />Use the proxy pool</label>
          ${pool && pool.masterOff && html`<span class="ui-small" role="status" style="color:var(--ui-warn,#d9a441)">
            Master proxy switch is off \u2014 assignments are stored, but traffic stays direct until you enable proxies on the Proxies page.</span>`}
          ${usePool
            ? html`<span class="ui-small ui-muted">${!pool ? 'Reading the pool\u2026'
                : pool.failed ? 'Pool unavailable.'
                : !pool.enabled ? 'No enabled tunnel proxies in the pool.'
                : !pool.count ? 'No alive tunnel proxies \u2014 '
                    + skippedText({ ...pool.skipped, total: pool.skippedTotal })
                    + '. Test them or add a working one first.'
                : pool.count + (pool.fallback
                    ? ' untested/stale tunnel prox' + (pool.count === 1 ? 'y' : 'ies')
                      + ' (none recently tested ok)'
                    : ' alive tunnel prox' + (pool.count === 1 ? 'y' : 'ies'))
                  + (pool.skippedTotal ? ' \u00b7 ' + skippedText({ ...pool.skipped, total: pool.skippedTotal }) : '')
                  + (pool.relays ? ' \u00b7 ' + pool.relays + ' relay' + (pool.relays === 1 ? '' : 's') + ' excluded (relays pin per account, not distribute)' : '')
                  + (pool.disabled ? ' \u00b7 ' + pool.disabled + ' disabled' : '') + '.'}
                ${pool && pool.failed && html` <${Button} variant="ghost" sm onClick=${loadPool}>Retry<//>`}</span>`
            : html`<textarea class="ui-textarea" rows="3" spellcheck="false"
                aria-label="Proxy URLs, one per line" placeholder=${'socks5://host:1080\nhttp://user:pass@host:8080'}
                value=${list} onInput=${(e) => setList(e.currentTarget.value)} />`}
          <div class="pv2-bulk">
            <label class="pv2-check"><input type="checkbox" checked=${rotate}
              onChange=${(e) => setRotate(e.currentTarget.checked)} />
              Round-robin (otherwise one proxy for all)</label>
            <${Button} variant="ghost" sm
              title=${!targets.length ? 'No enabled accounts on this provider'
                : usePool && !(pool && pool.count)
                  ? (pool && pool.enabled ? 'No alive proxies in the pool \u2014 dead proxies are never distributed'
                    : 'No enabled tunnel proxies in the pool')
                : !usePool && !manualCount ? 'Paste at least one proxy URL' : ''}
              disabled=${busy2 || !targets.length || (usePool ? !(pool && pool.count) : !manualCount)}
              onClick=${go}>${busy2 ? 'Distributing\u2026' : 'Distribute'}<//></div>
          ${preview && html`<span class="ui-small" role="status">${preview}</span>`}
          <span class="ui-small ui-muted">The proxy URL is copied onto each account and sticks until redistributed — later pool edits do not propagate. Disabled accounts are untouched.</span>
          ${out && html`<span class="ui-small" role="status">${out}</span>`}
        </div>`;
      }

      function ProviderDrawer({ drawer: dr }) {
        const isEdit = !!dr.edit;
        const existing = dr.provider ? groups.find((g) => g.id === dr.provider) : null;
        const firstConn = existing && existing.conns[0];
        // The setup record (disabled, keyless) is where provider-level
        // base/models live when one exists; seed the form from it, not
        // from whichever account happens to sort first.
        const setupConn = existing
          ? existing.conns.find(isSetupConn) : null;
        const seedConn = setupConn || firstConn;
        const editKind = isEdit ? (meta(dr.provider).customKind
          || (String(dr.provider).indexOf('anthropic-compatible-cc-') === 0 ? 'cc'
            : String(dr.provider).indexOf('anthropic-compatible') === 0 ? 'anthropic'
            : String(dr.provider).indexOf('openai-compatible') === 0 ? 'openai' : null)) : null;
        const [source, setSource] = useState(editKind || dr.source === 'custom' ? 'custom' : 'known');
        const [provider, setProvider] = useState(dr.provider || (data.catalog[0] && data.catalog[0].id) || '');
        const [name, setName] = useState(editKind
          ? String(dr.provider).replace(/^anthropic-compatible-cc-|^anthropic-compatible-|^openai-compatible-/, '') : '');
        const [protocol, setProtocol] = useState(editKind || 'openai');
        const [base, setBase] = useState(seedConn ? cBase(seedConn) : '');
        const [models, setModels] = useState(seedConn ? cModels(seedConn).join(', ') : '');
        const [prefixInput, setPrefixInput] = useState(null);
        const [saving, setSaving] = useState(false);
        const [formErr, setFormErr] = useState('');
        const [allowInternal, setAllowInternal] = useState(
          !!(seedConn && (seedConn.allowInternal || seedConn.allow_internal)));
        // Short slug id only — protocol travels as custom_kind, no
        // openai-compatible- family prefix in the id or model prefix.
        const customId = slugify(name) || 'my-gateway';
        const prefixTargetOf = () => isEdit ? dr.provider : (source === 'known' ? provider : customId);
        const prefixChanged = () => prefixInput !== null
          && prefixInput.trim() !== prefixOf(prefixTargetOf());
        const validatePrefix = () => {
          if (!prefixChanged()) return '';
          const next = prefixInput.trim();
          if (next && !/^[A-Za-z0-9][A-Za-z0-9_-]*$/.test(next))
            return 'Model prefix must start with a letter or digit and use only letters, digits, - and _.';
          const clash = Object.values(data.prefixes).find((r) => r
            && r.provider !== prefixTargetOf()
            && String(r.prefix || '').toLowerCase() === next.toLowerCase() && next);
          if (clash) return 'Prefix "' + next + '" already belongs to ' + clash.provider + '.';
          return ''; };
        const savePrefix = async () => {
          if (!prefixChanged()) return false;
          const next = prefixInput.trim();
          await api('/v1/provider-prefixes', { method:'PUT',
            headers:{ 'content-type':'application/json' },
            body: JSON.stringify({ provider:prefixTargetOf(), prefix: next || null }) });
          return true; };
        // Order matters (P0-4): the provider write lands first and the
        // prefix PUT only after it succeeds. Saving the prefix first
        // could stamp it onto a live catalogue provider whose slug a
        // refused custom create had collided with. The whole sequence
        // runs under one busy state so the footer cannot double-fire.
        const submit = async () => {
          if (saving) return;
          setFormErr('');
          const prefixErr = validatePrefix();
          if (prefixErr) { setFormErr(prefixErr); return; }
          if (source === 'custom') {
            if (!isEdit && !slugify(name)) { setFormErr('A custom provider name is required.'); return; }
            if (!isEdit && (data.catalog.some((x) => x.id === customId)
                || groups.some((g) => g.id === customId))) {
              setFormErr('"' + customId + '" already exists — pick another name, or open that provider instead. Nothing was saved.');
              return; }
            let baseOk = false;
            try { const u = new URL(base.trim());
              baseOk = u.protocol === 'http:' || u.protocol === 'https:'; } catch (e) {}
            if (!baseOk) { setFormErr('Base URL must be a full http(s) URL, e.g. https://api.example.com/v1.'); return; }
          }
          setSaving(true);
          try {
            if (source === 'known') {
              // Known services already exist in the catalogue; the only
              // editable thing here is the model prefix.
              const changed = await savePrefix();
              say(changed ? 'Model prefix saved' : 'Nothing changed');
              setDrawer(null); await load(); openDetail(provider); return;
            }
            const modelList = [...new Set(models.split(/[,\n]/).map((x) => x.trim()).filter(Boolean))];
            if (isEdit) {
              if (!existing || !existing.conns.length)
                throw new Error('no account record to update yet — add an account first');
              const origBase = seedConn ? cBase(seedConn) : '';
              const origModels = seedConn ? cModels(seedConn).join('\n') : '';
              const targets = setupConn ? [setupConn] : existing.conns;
              let updated = 0;
              for (const c of targets) {
                const patch = {};
                if (base.trim() !== origBase && cBase(c) === origBase) patch.baseUrl = base.trim();
                if (allowInternal !== !!(c.allowInternal || c.allow_internal))
                  patch.allowInternal = allowInternal;
                if (modelList.join('\n') !== origModels
                    && cModels(c).join('\n') === origModels) patch.models = modelList;
                if (Object.keys(patch).length) { await patchConn(c.id, patch); updated++; }
              }
              let prefixNote = '';
              try { if (await savePrefix()) prefixNote = ' · prefix saved'; }
              catch (e) { prefixNote = ' · prefix NOT saved: ' + ((e && e.message) || 'failed'); }
              say((updated ? 'Provider saved — ' + updated + ' record(s) updated' : 'Nothing changed')
                + prefixNote, !prefixNote.includes('NOT'));
              setDrawer(null); load(); return;
            }
            // Backend has no provider entity yet: a disabled,
            // keyless setup record holds the custom provider until accounts
            // with keys are added in its detail page.
            await api('/v1/provider-connections', { method:'POST',
              headers:{ 'content-type':'application/json' },
              body: JSON.stringify({ id:'conn-' + Math.random().toString(36).slice(2, 10),
                provider:customId, custom_kind:protocol,
                name:(name.trim() || slugify(name)) + ' (provider setup)',
                models:modelList, enabled:false, base_url:base.trim(),
                ...(allowInternal ? { allowInternal:true } : {}) }) });
            let prefixNote = '';
            try { if (await savePrefix()) prefixNote = ' Prefix saved.'; }
            catch (e) { prefixNote = ' The model prefix was NOT saved: '
              + ((e && e.message) || 'failed') + ' — set it from Edit provider.'; }
            say('Custom provider created as a disabled setup record — it cannot route until you add an account with a key and enable it.' + prefixNote,
              !prefixNote.includes('NOT'));
            setDrawer(null); await load(); openDetail(customId);
          } catch (e) { setFormErr(friendlyErr(e)); }
          setSaving(false);
        };
        const knownEdit = isEdit && source === 'known';
        return html`<${Drawer} open
          title=${knownEdit ? 'Edit model prefix' : isEdit ? 'Edit provider' : 'Add provider'}
          onClose=${() => { if (!saving) setDrawer(null); }}
          footer=${html`<${Button} variant="ghost" disabled=${saving} onClick=${() => setDrawer(null)}>Cancel<//>
            <${Button} variant="primary" disabled=${saving} onClick=${submit}>
              ${saving ? 'Saving…' : knownEdit ? 'Save prefix'
                : isEdit ? 'Save provider' : source === 'known' ? 'Open provider' : 'Create custom provider'}<//>`}>
          <div class="pv2-stack">
            ${knownEdit && html`<p class="ui-small ui-muted" style="margin:0">
              Providers from the catalog have no provider-level base URL or models to edit here —
              only the model prefix. Per-account settings live on each account.</p>`}
            ${formErr && html`<div class="ui-error" role="alert">${formErr}</div>`}
            ${!isEdit && html`<p class="ui-small ui-muted" style="margin:0">A <b>provider</b> is the
              service/endpoint — where requests go. It is <b>not an account and holds no API key
              by itself</b>: after creating or opening it, add an account (with your API key, if
              that service needs one) in its detail page. Nothing routes until an enabled
              account exists.</p>`}
            ${!isEdit && html`<${Segmented} label="Provider source" value=${source} onChange=${setSource}
              options=${[{ value:'known', label:'Known service' }, { value:'custom', label:'Custom provider' }]} />`}
            ${source === 'known' ? html`<div class="pv2-stack">
              <${Field} id="pv2-p-prov" label="Service (provider)">
                <select class="ui-select" id="pv2-p-prov" disabled=${isEdit} value=${provider}
                  onChange=${(e) => setProvider(e.currentTarget.value)}>
                  ${data.catalog.slice().sort((a, b) => String(a.name).localeCompare(String(b.name)))
                    .map((p) => html`<option value=${p.id}>${p.name}${p.deprecated ? ' (deprecated)' : ''}</option>`)}
                </select><//>
              <dl class="pv2-facts">
                <dt>Protocol</dt><dd>${protocolOf(provider)}</dd>
                <dt>Provider ID</dt><dd class="ui-mono">${provider}</dd>
                <dt>Model prefix</dt><dd class="ui-mono">${prefixOf(provider)}/</dd>
                <dt>Accounts</dt><dd>${(groups.find((g) => g.id === provider) || { conns:[] }).conns.length}</dd>
              </dl>
            </div>` : html`<div class="pv2-stack">
              <${Field} id="pv2-p-name" label="Custom provider name"
                help=${'Gateway id: ' + customId + '.'}>
                <input class="ui-input" id="pv2-p-name" disabled=${isEdit} value=${name} placeholder="my-gateway"
                  spellcheck="false" onInput=${(e) => setName(e.currentTarget.value)} /><//>
              <${Field} id="pv2-p-protocol" label="Protocol">
                <select class="ui-select" id="pv2-p-protocol" disabled=${isEdit} value=${protocol}
                  onChange=${(e) => setProtocol(e.currentTarget.value)}>
                  <option value="openai">OpenAI-compatible (Chat Completions)</option>
                  <option value="responses">OpenAI Responses</option>
                  <option value="anthropic">Claude (Anthropic Messages)</option>
                  <option value="cc">Claude Code-compatible</option>
                  <option value="gemini">Gemini</option>
                </select><//>
              <${Field} id="pv2-p-base" label="Base URL"
                help="Accounts can override it. A provider is not an account: after creating it, add an account with a key in its detail page.">
                <input class="ui-input" id="pv2-p-base" value=${base} placeholder="https://api.example.com/v1 or http://127.0.0.1:11434/v1"
                  spellcheck="false" aria-describedby=${isInternalUrl(base) ? 'pv2-p-internal' : undefined}
                  onInput=${(e) => setBase(e.currentTarget.value)} /><//>
              ${isInternalUrl(base) ? html`<div class="pv2-internal" id="pv2-p-internal" role="note">
                  <b>This is a local/private address</b>
                  <span class="ui-small">The gateway refuses to dial loopback/LAN addresses
                    unless you allow it deliberately — that guard stops a stray config from
                    reaching services on your own network. Tick this only for a gateway you
                    run yourself (Ollama, LM Studio, …).</span>
                  <label class="pv2-check"><input type="checkbox" checked=${allowInternal}
                    onChange=${(e) => setAllowInternal(e.currentTarget.checked)} />
                    Allow internal address for this provider</label>
                  ${!allowInternal && html`<span class="ui-small" style="color:var(--ui-warn)">
                    Without this, saving will be refused — or the provider saved disabled and unable to route.</span>`}
                </div>`
                : html`<label class="pv2-check"><input type="checkbox" checked=${allowInternal}
                    onChange=${(e) => setAllowInternal(e.currentTarget.checked)} />
                    Allow internal address — only if this provider runs on your own machine/network. Leave off for public providers.</label>`}
              ${isEdit && seedConn && (seedConn.allowInternal || seedConn.allow_internal)
                && html`<p class="ui-small ui-muted" style="margin:0">Internal address is allowed
                  on this provider, so only the operator (dashboard login / master key) can edit
                  or delete it — an admin API key gets a 403. That is the guard working, not a form error.</p>`}
              <${Field} id="pv2-p-models" label="Models" help="Optional.">
                <textarea class="ui-textarea" id="pv2-p-models" rows="3" value=${models}
                  placeholder="comma or newline separated — optional"
                  onInput=${(e) => setModels(e.currentTarget.value)} /><//>
              ${isEdit && html`<span class="ui-small ui-muted">Protocol is fixed (${protocolOf(dr.provider)}). Per-account overrides are untouched.</span>`}
            </div>`}
            <${Field} id="pv2-p-prefix" label="Custom model prefix"
              help=${(prefixRow(prefixTargetOf()) && prefixRow(prefixTargetOf()).custom)
                  ? 'Custom prefix (default: ' + prefixRow(prefixTargetOf()).defaultPrefix + '). Clear and save to reset.'
                  : 'Catalog default. Edit and save to use your own.'}>
              <input class="ui-input" id="pv2-p-prefix"
                aria-label="Custom model prefix"
                value=${prefixInput === null ? prefixOf(prefixTargetOf()) : prefixInput}
                onInput=${(e) => setPrefixInput(e.currentTarget.value)} spellcheck="false" /><//>
          </div>
        <//>`;
      }

      function ConnDrawer({ drawer: dr }) {
        const c = dr.conn || null; const isEdit = !!c;
        const initKind = isEdit ? ((c.customKind || c.custom_kind)
          || (c.provider.indexOf('anthropic-compatible-cc-') === 0 ? 'cc'
            : c.provider.indexOf('anthropic-compatible') === 0 ? 'anthropic'
            : c.provider.indexOf('openai-compatible') === 0 ? 'openai' : 'catalog')) : 'catalog';
        const [f, setF] = useState({ kind:initKind,
          provider: c ? c.provider : (dr.provider || (data.catalog[0] && data.catalog[0].id) || ''),
          slug: isEdit && initKind !== 'catalog' ? String(c.provider).replace(/^anthropic-compatible-cc-|^anthropic-compatible-|^openai-compatible-/, '') : '',
          name: c ? (c.name || '') : '',
          key:'', base: c ? cBase(c) : '', apitype: c ? (c.apiType || c.api_type || '') : '',
          models: c ? cModels(c).join(', ') : '', proxy:'', proxyClear:false,
          allowInternal: !!(c && (c.allowInternal || c.allow_internal)),
          freeLaneAccount: !!(c && (c.freeLaneAccount || c.free_lane_account)) });
        const set = (k, v) => setF((s) => ({ ...s, [k]:v }));
        const providerOptions = (() => {
          const opts = data.catalog.slice();
          groups.forEach((g) => { if (!opts.some((x) => x.id === g.id))
            opts.push({ id:g.id, name:(g.p.name || g.id) + ' (configured)' }); });
          return opts.sort((a, b) => String(a.name).localeCompare(String(b.name))); })();
        const [tab, setTab] = useState('single');
        // Account pin (#237): pool exit pinned to this one account by id.
        // Saved immediately on change (like the provider egress select),
        // not with the drawer's Save — it is a separate store.
        const [pin, setPin] = useState(null); // {list, value} | null=loading
        const [pinBusy, setPinBusy] = useState(false);
        const loadPin = () => { setPin(null);
          return api('/v1/proxies').then((pool) => {
            setPin({ list: arr(pool && pool.proxies),
              value: ((pool && pool.account_assignments) || {})[c.id] || '' }); })
            .catch(() => setPin({ list: [], value: '', failed: true })); };
        useEffect(() => { if (isEdit) loadPin(); }, []);
        useEffect(() => { if (dr.focusProxy) { const el = document.getElementById('pv2-proxy');
          if (el) { el.scrollIntoView({ block:'center' }); el.focus(); } } }, []);
        const save = () => act('save', async () => {
          const models = [...new Set(f.models.split(/[,\n]/).map((s) => s.trim()).filter(Boolean))];
          if (f.proxyClear && f.proxy.trim())
            throw new Error('Both "remove the proxy" and a new Proxy URL are set — pick one. Nothing was saved.');
          if (isEdit) {
            if (!f.name.trim())
              throw new Error('Account name cannot be blank — give it a label. Nothing was saved.');
            const body = {};
            if (f.name.trim() !== c.name) body.name = f.name.trim();
            // Empty clears the override: the backend normalises a blank
            // baseUrl to none, so the account inherits the provider default.
            if (f.base.trim() !== cBase(c)) body.baseUrl = f.base.trim();
            if (f.key.trim()) body.api_key = f.key.trim();
            if (f.apitype.trim() !== (c.apiType || c.api_type || '')) body.api_type = f.apitype.trim();
            if (models.join('\n') !== cModels(c).join('\n')) body.models = models;
            if (f.proxyClear) body.proxy_url = null; else if (f.proxy.trim()) body.proxy_url = f.proxy.trim();
            if (body.baseUrl !== undefined || f.allowInternal !== !!(c.allowInternal || c.allow_internal)) body.allowInternal = f.allowInternal;
            if (f.freeLaneAccount !== !!(c.freeLaneAccount || c.free_lane_account)) body.freeLaneAccount = f.freeLaneAccount;
            if (!Object.keys(body).length) { say('Nothing changed'); setDrawer(null); return; }
            await patchConn(c.id, body); say('Account saved');
          } else {
            const provider = f.provider;
            if (!provider) throw new Error('pick a provider first');
            const provMeta = meta(provider);
            if (needsBaseOf(provMeta) && !f.base.trim()) {
              const grp0 = groups.find((g) => g.id === provider);
              const donor0 = grp0 && (grp0.conns.find(isSetupConn) || grp0.conns.find((x) => cBase(x)));
              if (!donor0) throw new Error('This local gateway needs its base URL first — e.g. http://127.0.0.1:<port>/v1. Nothing was saved.'); }
            const noKeyDraft = !f.key.trim() && !keyOptionalOf(provMeta)
              && !isOauthProv(provMeta) && !isCookieProv(provMeta)
              && provMeta.auth !== 'none' && provMeta.category !== 'noauth';
            if (noKeyDraft && window.uiConfirmDialog
                && !await window.uiConfirmDialog('Save as a disabled draft?',
                  'Without a key this account cannot serve requests, so it will be saved '
                  + 'disabled (a draft), not enabled. Add a key later, then enable it.',
                  'Save disabled draft')) return;
            const body = { id:'conn-' + Math.random().toString(36).slice(2, 10), provider,
              name: f.name.trim() || ((meta(provider).name || provider) + ' account'), models,
              enabled:!noKeyDraft };
            if (f.key.trim()) body.api_key = f.key.trim();
            if (f.base.trim()) body.base_url = f.base.trim();
            else if (isCompat(provider) || meta(provider).customKind || needsBaseOf(provMeta)) {
              // Backend does not inherit a sibling's base_url for compat
              // providers, so copy it (and models if blank) from the
              // provider setup/existing account or the account is unreachable.
              const grp = groups.find((g) => g.id === provider);
              const donor = grp && (grp.conns.find(isSetupConn)
                || grp.conns.find((x) => cBase(x)));
              if (donor) { body.base_url = cBase(donor);
                if (!models.length && cModels(donor).length) body.models = cModels(donor); }
            }
            if (meta(provider).customKind) body.custom_kind = meta(provider).customKind;
            if (f.apitype.trim()) body.api_type = f.apitype.trim();
            if (f.proxy.trim()) body.proxy_url = f.proxy.trim();
            if (f.allowInternal) body.allowInternal = true;
            if (f.freeLaneAccount) body.freeLaneAccount = true;
            await api('/v1/provider-connections', { method:'POST',
              headers:{ 'content-type':'application/json' }, body: JSON.stringify(body) });
            say(noKeyDraft ? 'Saved as a disabled draft — add a key, then enable it' : 'Account saved');
          }
          setDrawer(null); load(); });
        return html`<${Drawer} open title=${isEdit ? 'Edit account' : 'Add account'}
          onClose=${() => setDrawer(null)}
          footer=${html`<${Button} variant="ghost" onClick=${() => setDrawer(null)}>Cancel<//>
            ${tab === 'single' && html`<${Button} variant="primary" disabled=${busy === 'save'} onClick=${save}>
              ${isEdit ? 'Save changes' : 'Add account'}<//>`}`}>
          <div class="pv2-stack">
            ${!isEdit && html`<${Segmented} label="Add mode" value=${tab} onChange=${setTab}
              options=${[{ value:'single', label:'Single' }, { value:'bulk', label:'Bulk Add' }]} />`}
            ${!isEdit && tab === 'bulk' ? html`<div class="pv2-stack">
              ${(dr.provider || isEdit) ? html`<dl class="pv2-facts">
                  <dt>Provider</dt><dd>${meta(f.provider).name || f.provider}</dd>
                  <dt>Protocol</dt><dd>${protocolOf(f.provider)}</dd></dl>`
              : html`<${Field} id="pv2-bulk-prov" label="Service (provider)" help=${"Protocol: " + protocolOf(f.provider) + ". Each key becomes an account."}>
                <select class="ui-select" id="pv2-bulk-prov" value=${f.provider}
                  onChange=${(e) => set('provider', e.currentTarget.value)}>
                  ${providerOptions
                    .map((p) => html`<option value=${p.id}>${p.name}${p.deprecated ? ' (deprecated)' : ''}</option>`)}
                </select><//>`}
              <${BatchAddS} provider=${f.provider} reload=${() => { load(); }} />
            </div>` : html`<div class="pv2-stack">
            <fieldset class="pv2-adv"><legend>Account — a key on a provider</legend><div class="pv2-stack">
              ${(dr.provider || isEdit) ? html`<dl class="pv2-facts">
                  <dt>Provider</dt><dd>${meta(f.provider).name || f.provider}</dd>
                  <dt>Protocol</dt><dd>${protocolOf(f.provider, c)}</dd></dl>`
              : html`<${Field} id="pv2-prov" label="Service (provider)"
                help=${'Protocol: ' + protocolOf(f.provider, c) + '.'}>
                <select class="ui-select" id="pv2-prov" value=${f.provider}
                  onChange=${(e) => set('provider', e.currentTarget.value)}>
                  ${providerOptions
                    .map((p) => html`<option value=${p.id}>${p.name}${p.deprecated ? ' (deprecated)' : ''}</option>`)}
                </select><//>`}
              <${Field} id="pv2-name" label="Account name"
                help="Your label for this key, e.g. main, backup-2.">
                <input class="ui-input" id="pv2-name" value=${f.name} placeholder="e.g. main"
                  onInput=${(e) => set('name', e.currentTarget.value)} /><//>
            </div></fieldset>
            <fieldset class="pv2-adv"><legend>Credentials</legend><div class="pv2-stack">
              ${needsBaseOf(meta(f.provider)) && html`<${Field} id="pv2-base" label="Base URL (required — local gateway)"
                  help=${'Where this gateway actually runs. ' + (meta(f.provider).baseUrl ? 'Catalog example: ' + meta(f.provider).baseUrl + '.' : 'Use the address it listens on.')}>
                  <input class="ui-input" id="pv2-base" value=${f.base} spellcheck="false"
                    placeholder=${meta(f.provider).baseUrl || 'http://127.0.0.1:<port>/v1'}
                    onInput=${(e) => set('base', e.currentTarget.value)} /><//>`}
              <${Field} id="pv2-key" label=${keyOptionalOf(meta(f.provider)) ? 'API key (optional)' : 'API key'}
                help=${keyOptionalOf(meta(f.provider)) ? 'This local gateway needs no key. Leave blank unless you set one on it.' : 'Shown masked after saving.'}>
                <input class="ui-input" id="pv2-key" type="password" autocomplete="off" spellcheck="false"
                  placeholder=${isEdit ? 'unchanged — leave blank to keep' : 'sk-…'} value=${f.key}
                  onInput=${(e) => set('key', e.currentTarget.value)} /><//>
              ${isInternalUrl(f.base || meta(f.provider).baseUrl || '')
                ? html`<div class="pv2-internal" role="note"><b>This account points at a
                    local/private address.</b>
                    <span class="ui-small">The gateway will not dial it unless you allow it
                      deliberately. Only the operator can later edit/delete an
                      internal-address account (admin keys get a 403).</span>
                    <label class="pv2-check"><input type="checkbox" checked=${f.allowInternal}
                      onChange=${(e) => set('allowInternal', e.currentTarget.checked)} />
                      Allow internal address for this account</label></div>`
                : html`<label class="pv2-check"><input type="checkbox" checked=${f.allowInternal}
                    onChange=${(e) => set('allowInternal', e.currentTarget.checked)} />
                    Allow internal address — only if this account's base URL is on your own network (e.g. a local gateway). Leave off for public providers.</label>`}
              <label class="pv2-check"><input type="checkbox" checked=${f.freeLaneAccount}
                onChange=${(e) => set('freeLaneAccount', e.currentTarget.checked)} />
                Free-lane account — only tick this for a free account. Free-lane client behavior then applies to this account; leave it off for paid keys.</label>
            </div></fieldset>
            <details class="pv2-adv"><summary>Advanced account overrides — base URL, API type, models</summary>
              <div class="pv2-stack" style="margin-top:var(--sp-3)">
              ${!needsBaseOf(meta(f.provider)) && html`<${Field} id="pv2-base" label="Base URL override"
                help=${meta(f.provider).baseUrl ? 'Empty uses the provider default: ' + meta(f.provider).baseUrl + '.' : 'Empty means the provider default.'}>
                <input class="ui-input" id="pv2-base" value=${f.base} placeholder=${meta(f.provider).baseUrl || 'inherit provider default'}
                  spellcheck="false" onInput=${(e) => set('base', e.currentTarget.value)} /><//>`}
              <${Field} id="pv2-apitype" label="API type override" help="Wire format for this account only.">
                <input class="ui-input" id="pv2-apitype" value=${f.apitype} placeholder="optional — e.g. responses"
                  list="pv2-apitypes" spellcheck="false" onInput=${(e) => set('apitype', e.currentTarget.value)} />
                <datalist id="pv2-apitypes">
                  <option value="openai"></option><option value="responses"></option>
                  <option value="claude"></option><option value="gemini"></option>
                </datalist><//>
              <${Field} id="pv2-models" label="Models"
                help="Manual models win over synced ones.">
                <textarea class="ui-textarea" id="pv2-models" rows="3"
                  placeholder="comma or newline separated — optional" value=${f.models}
                  onInput=${(e) => set('models', e.currentTarget.value)} /><//>
              </div></details>
            <fieldset class="pv2-adv"><legend>Proxy</legend><div class="pv2-stack">
              <${Field} id="pv2-proxy" label="Proxy URL"
                help="Every request on this account uses this proxy until changed.">
                <input class="ui-input" id="pv2-proxy" value=${f.proxy} autocomplete="off" spellcheck="false"
                  placeholder=${c && cProxy(c) ? 'configured (' + cProxy(c) + ') — leave blank to keep' : 'none — socks5://host:1080'}
                  onInput=${(e) => set('proxy', e.currentTarget.value)} /><//>
              ${c && cProxy(c) && html`<label class="pv2-check"><input type="checkbox" checked=${f.proxyClear}
                onChange=${(e) => set('proxyClear', e.currentTarget.checked)} />Remove the proxy from this account</label>`}
              ${isEdit ? html`<${Field} id="pv2-pin" label="Pinned pool proxy for this account"
                help=${'Relay proxies have no URL, so pinning is how they attach to an account. '
                  + 'A Proxy URL above beats the pin; the pin beats the provider assignment. Saves immediately.'
                  + (cProxy(c) ? ' Overridden while this account has its own Proxy URL.' : '')}>
                <select class="ui-select" id="pv2-pin" disabled=${!pin || pin.failed || pinBusy}
                  value=${pin ? pin.value : ''}
                  onChange=${async (e) => { const v = e.currentTarget.value; setPinBusy(true);
                    try { await api('/v1/proxies/account/' + encodeURIComponent(c.id),
                        { method:'PUT', headers:{ 'content-type':'application/json' },
                          body: JSON.stringify({ proxy_id: v || null }) });
                      setPin((s) => ({ ...s, value: v }));
                      say(v ? 'Account pinned to ' + (((pin.list.find((x) => x.id === v) || {}).name) || v)
                        : 'Account pin cleared');
                      load(); }
                    catch (err) { say((err && err.message) || 'Pin change failed', false); }
                    setPinBusy(false); }}>
                  <option value="">${!pin ? 'Reading the pool…'
                    : pin.failed ? "Couldn't read the pin — unchanged"
                    : 'No pin — use the provider assignment / global chain'}</option>
                  ${pin && pin.value && !pin.list.some((x) => x.id === pin.value)
                    ? html`<option value=${pin.value}>${pin.value} (missing from pool)</option>` : null}
                  ${pin && pin.list.map((x) => html`<option value=${x.id} disabled=${x.enabled === false}>
                    ${x.name || x.id} · ${x.kind}${x.enabled === false ? ' (disabled)' : ''}</option>`)}
                </select>
                ${pin && pin.failed ? html`<${Button} variant="ghost" sm onClick=${loadPin}>Retry reading the pin<//>` : null}<//>`
              : html`<span class="ui-small ui-muted">A pool proxy can be pinned after saving (Edit account → Proxy).</span>`}
            </div></fieldset>
            ${isEdit && html`<details class="pv2-adv"><summary>Advanced — headers, timeout, probe</summary>
              <${AdvancedS} conn=${c} /></details>`}
            ${isEdit && html`<div><div class="ui-eyebrow">This account</div>
              <dl class="pv2-facts">
                <dt>Account id</dt><dd class="ui-mono">${c.id}</dd>
                <dt>Provider</dt><dd class="ui-mono">${c.provider}</dd>
                <dt>Protocol</dt><dd>${protocolOf(c.provider, c)}</dd>
                <dt>Created</dt><dd>${abs(c.created_at_ms)}</dd>
                <dt>Last model sync</dt><dd>${abs(cSynced(c))}</dd>
                <dt>Models</dt><dd>${cModels(c).length} manual · ${arr(c.syncedModels || c.synced_models).length} synced ·
                  ${arr(c.hiddenModels || c.hidden_models).length} hidden</dd>
              </dl></div>`}
            </div>`}
          </div>
        <//>`;
      }

      // Extras PUT is replace-all, GET masked: blank kept value must never be
      // submitted (would overwrite secret with mask). Refuse until re-entered
      // or removed. Backend preserve-masked guard flagged in PR.
      function Advanced({ conn: c }) {
        const [x, setX] = useState({ loading:true, error:null, headers:[], timeoutMs:'', verdict:null, probing:false, chat:false });
        const loadX = async () => { setX((s) => ({ ...s, loading:true, error:null }));
          try { const v = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/extras');
            setX((s) => ({ ...s, loading:false,
              headers: arr(v && v.headers).map((h) => ({ name:h.name || '', masked:h.value || '••••', existing:true, value:'', remove:false })),
              timeoutMs: v && v.timeoutMs != null ? String(v.timeoutMs) : '' }));
          } catch (e) { setX((s) => ({ ...s, loading:false, error:(e && e.message) || 'Could not load extras' })); } };
        useEffect(() => { loadX(); }, []);
        if (x.loading) return html`<p class="ui-small ui-muted">Loading headers, timeout and probe…</p>`;
        if (x.error) return html`<div><${ErrorBox} message=${x.error} onRetry=${loadX} /></div>`;
        const saveX = () => act('extras', async () => {
          const headers = [], keptBlank = [];
          for (const h of x.headers) { if (h.remove) continue;
            const name = h.name.trim(); if (!name && !h.value) continue;
            if (!name) throw new Error('Every header needs a name');
            if (h.value.indexOf('••••') >= 0) throw new Error('Refusing to save a masked value for ' + name);
            if (!h.value) { keptBlank.push(name); continue; }
            headers.push({ name, value:h.value }); }
          if (keptBlank.length) throw new Error('Re-enter the value for ' + keptBlank.join(', ')
            + ' or tick Remove — blank cannot keep a masked secret on a replace-all save');
          const t = x.timeoutMs.trim();
          if (t !== '' && (!Number.isFinite(Number(t)) || Number(t) <= 0))
            throw new Error('Timeout must be a positive number of milliseconds, or blank to inherit. Nothing was saved.');
          const v = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/extras',
            { method:'PUT', headers:{ 'content-type':'application/json' },
              body: JSON.stringify({ headers, timeoutMs: t === '' ? null : Math.round(Number(t)) }) });
          say('Headers and timeout saved');
          setX((s) => ({ ...s, headers: arr(v && v.headers).map((h) =>
            ({ name:h.name || '', masked:h.value || '••••', existing:true, value:'', remove:false })) })); });
        const probe = async () => { setX((s) => ({ ...s, probing:true }));
          try { const v = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/probe',
              { method:'POST', headers:{ 'content-type':'application/json' }, body: JSON.stringify({ chat:x.chat }) });
            setX((s) => ({ ...s, probing:false, verdict:v }));
          } catch (e) { setX((s) => ({ ...s, probing:false,
            verdict:{ reachable:false, latency_ms:0, model_count:0, sample_models:[], error:(e && e.message) || 'Probe failed' } })); } };
        const upd = (i, patch) => setX((s) => ({ ...s,
          headers: s.headers.map((h, j) => j === i ? { ...h, ...patch } : h) }));
        const v = x.verdict;
        return html`<div class="pv2-stack" style="margin-top:var(--sp-3)">
          <${Field} label="Custom upstream headers"
            help="Values are masked and cannot be kept on save — re-enter each kept value, or tick Remove.">
            <div>${x.headers.length ? x.headers.map((h, i) => html`<div class="pv2-xrow" key=${i}>
              <input class="ui-input" value=${h.name} placeholder="Header name" spellcheck="false"
                aria-label=${'Header name ' + (i + 1)} onInput=${(e) => upd(i, { name:e.currentTarget.value })} />
              <input class="ui-input" type="password" autocomplete="off" spellcheck="false" value=${h.value}
                placeholder=${h.existing ? h.masked + ' — blank cannot keep on save' : 'value'}
                aria-label=${'Header value ' + (i + 1)} onInput=${(e) => upd(i, { value:e.currentTarget.value })} />
              <label class="pv2-check"><input type="checkbox" checked=${h.remove}
                onChange=${(e) => upd(i, { remove:e.currentTarget.checked })} />Remove</label>
            </div>`) : html`<span class="ui-help">No custom headers.</span>`}</div>
            <${Button} variant="ghost" sm icon="add"
              onClick=${() => setX((s) => ({ ...s, headers:[...s.headers, { name:'', masked:'', existing:false, value:'', remove:false }] }))}>Add header<//>
          <//>
          <${Field} id="pv2-timeout" label="Request timeout override"
            help="Milliseconds; blank inherits the global ceiling (1s floor applies). Saved by the button below, not the account Save.">
            <input class="ui-input" id="pv2-timeout" type="number" min="0" step="500" value=${x.timeoutMs}
              placeholder="inherit global" onInput=${(e) => setX((s) => ({ ...s, timeoutMs:e.currentTarget.value }))} /><//>
          <div class="pv2-bulk">
            <${Button} variant="ghost" sm icon="sync" disabled=${busy === 'sync'} onClick=${() => act('sync', async () => {
              const r = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/sync-models', { method:'POST' });
              say(r && r.ok ? (r.synced || 0) + ' models synced' + (r.detail ? ' — ' + r.detail : '') : 'Sync failed: ' + ((r && r.detail) || 'the provider gave no reason'), !!(r && r.ok)); load(); })}>${busy === 'sync' ? 'Syncing…' : 'Sync models'}<//>
            <${Button} variant="ghost" sm icon="save" disabled=${busy === 'extras'} onClick=${saveX}>Save headers & timeout<//>
          </div>
          <${Field} label="Account probe">
            <label class="pv2-check"><input type="checkbox" checked=${x.chat}
              onChange=${(e) => setX((s) => ({ ...s, chat:e.currentTarget.checked }))} />
              Also run a chat probe (costs one upstream completion)</label>
            <${Button} variant="ghost" sm icon="network_check" disabled=${x.probing} onClick=${probe}>
              ${x.probing ? 'Probing…' : 'Probe account'}<//>
          <//>
          ${v && html`<div class="pv2-verdict" role="status">
            <div><${Badge} tone=${v.reachable ? 'ok' : 'err'} dot>${v.reachable ? 'reachable' : 'unreachable'}<//>
              <span class="ui-muted"> ${num(v.latency_ms)} ms · ${num(v.model_count)} models</span></div>
            ${v.error && html`<div class="ui-error" role="alert">${v.error}</div>`}
            ${arr(v.sample_models).length ? html`<div class="ui-mono ui-small">${arr(v.sample_models).join(', ')}</div>` : null}
            ${v.chat && html`<div>Chat probe: <${Badge} tone=${v.chat.ok ? 'ok' : 'err'} dot>${v.chat.ok ? 'ok' : 'failed'}<//>
              <span class="ui-mono ui-small"> ${v.chat.model || ''}</span>
              <span class="ui-muted"> ${num(v.chat.latency_ms)} ms</span>
              <div class="ui-small ui-muted">${v.chat.detail || ''}</div></div>`}
          </div>`}
        </div>`;
      }

      function ModelsDrawer({ conn: c }) {
        const [m, setM] = useState({ q:'', vis:'all', price:'all', sort:'name', view:null, error:null, add:'', testing:false, limit:60 });
        const testStop = useRef(false);
        useEffect(() => () => { testStop.current = true; }, []);
        const loadM = async () => { setM((s) => ({ ...s, view:null, error:null }));
          try { const view = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/models');
            setM((s) => ({ ...s, view })); }
          catch (e) { setM((s) => ({ ...s, error:(e && e.message) || 'Could not load models' })); } };
        useEffect(() => { loadM(); }, []);
        const view = m.view;
        // Per-model only: provider having a free tier never makes its
        // paid models free. Backend card `free` is the verdict.
        const isFree = (x) => x.free === true;
        const all = view ? arr(view.cards) : [];
        let cards = all.filter((x) =>
          (m.vis === 'all' || (m.vis === 'visible') !== !!x.hidden)
          && (m.price === 'all' || (m.price === 'free') === isFree(x))
          && (!m.q || x.model.toLowerCase().includes(m.q.toLowerCase())));
        cards = cards.slice().sort((a, b) => m.sort === 'context'
          ? num((b.capabilities || {}).contextWindow) - num((a.capabilities || {}).contextWindow)
          : m.sort === 'free' ? (isFree(b) - isFree(a)) || a.model.localeCompare(b.model)
          : a.model.localeCompare(b.model));
        const patchHidden = (action, models) => act('models', async () => {
          if (!models.length) return;
          if (action === 'hide' && models.length > 1 && window.uiConfirmDialog
              && !await window.uiConfirmDialog('Hide ' + models.length + ' models?',
                'Hide ' + models.length + ' models on this account? They leave /v1/models and routing for this account until shown again.',
                'Hide')) return;
          await batchVisibility(action, models, { connection_ids:[c.id] }, () => { loadM(); load(); });
          if (action === 'hide' && models.length > 1) {
            say(models.length + ' models hidden — they leave /v1/models and routing',
              true, 'Undo', () => patchHidden('show', models));
          }
          loadM(); load(); });
        const testOne = async (x) => {
          const v = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/test',
            { method:'POST', headers:{ 'content-type':'application/json' }, body: JSON.stringify({ mode:'message', model:x.model }) });
          return v; };
        const testable = cards.filter((y) => !y.hidden);
        const testAll = async () => {
          if (m.testing || !testable.length) return;
          if (!await window.uiConfirmDialog('Test visible models',
            'Test ' + testable.length + ' visible model' + (testable.length === 1 ? '' : 's')
            + '? Each test sends one message, run sequentially — this can take a while and may cost quota.', 'Test')) return;
          testStop.current = false;
          setM((s) => ({ ...s, testing:true }));
          let ok = 0, fail = 0;
          for (const x of testable) {
            if (testStop.current) break;
            try { const v = await testOne(x); v && v.ok ? ok++ : fail++; } catch (e) { fail++; } }
          setM((s) => ({ ...s, testing:false }));
          say((testStop.current ? 'Test run cancelled · ' : '')
            + 'Tested ' + (ok + fail) + ' models · ' + ok + ' ok' + (fail ? ' · ' + fail + ' failed' : ''), !fail); };
        const fmtCtx = (n) => n >= 1000000 ? (n / 1000000).toFixed(n % 1000000 ? 1 : 0) + 'M'
          : n >= 1000 ? Math.round(n / 1000) + 'K' : String(n);
        return html`<${Drawer} open title=${(c.name || c.id) + ' · models'} onClose=${() => setDrawer(null)}
          footer=${html`<${Button} variant="ghost" onClick=${() => setDrawer(null)}>Close<//>`}>
          ${m.error ? html`<${ErrorBox} message=${m.error} onRetry=${loadM} />`
          : !view ? html`<${Skeleton} rows=${3} label="Loading models" />`
          : html`<div class="pv2-stack">
            <p class="ui-small ui-muted" style="margin:0">Hidden models leave
              <span class="ui-mono">/v1/models</span> and routing for this account.</p>
            <${Toolbar} label="Model filters" wrap>
              <div class="pv2-search"><${Search} label="Filter models" placeholder="Filter models…"
                value=${m.q} onInput=${(v) => setM((s) => ({ ...s, q:v, limit:60 }))} /></div>
              <${Segmented} label="Model visibility" value=${m.vis}
                onChange=${(v) => setM((s) => ({ ...s, vis:v, limit:60 }))}
                options=${[{ value:'all', label:'All' }, { value:'visible', label:'Visible' },
                  { value:'hidden', label:'Hidden' }]} />
              <${Segmented} label="Model price" value=${m.price}
                onChange=${(v) => setM((s) => ({ ...s, price:v, limit:60 }))}
                options=${[{ value:'all', label:'Any price' }, { value:'free', label:'Free' },
                  { value:'unknown', label:'Price unknown' }]} />
              <select class="ui-select" aria-label="Sort models" value=${m.sort} style="width:auto"
                onChange=${(e) => setM((s) => ({ ...s, sort:e.currentTarget.value }))}>
                <option value="name">Name</option><option value="free">Free first</option>
                <option value="context">Context</option></select>
            <//>
            <div class="pv2-bulk" role="toolbar" aria-label="Model bulk actions">
              <${Button} variant="ghost" sm icon="sync" disabled=${busy === 'sync'} onClick=${() => act('sync', async () => {
                const r = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/sync-models', { method:'POST' });
                say(r && r.ok ? (r.synced || 0) + ' models synced' + (r.detail ? ' — ' + r.detail : '') : 'Sync failed: ' + ((r && r.detail) || 'the provider gave no reason'), !!(r && r.ok));
                loadM(); load(); })}>${busy === 'sync' ? 'Syncing…' : 'Sync'}<//>
              ${m.testing
                ? html`<${Button} variant="ghost" sm icon="stop" onClick=${() => { testStop.current = true; }}>Cancel tests<//>`
                : html`<${Button} variant="ghost" sm icon="play_arrow" disabled=${!testable.length} onClick=${testAll}>
                    Test visible (${testable.length})<//>`}
              <${Button} variant="ghost" sm icon="visibility" onClick=${() => patchHidden('show', arr(view.hidden))}>Show all (${arr(view.hidden).length} hidden)<//>
              <${Button} variant="ghost" sm icon="visibility_off"
                onClick=${() => patchHidden('hide', all.map((x) => x.model))}>Hide all (${all.length})<//>
              <span class="ui-small ui-muted">${all.filter((x) => !x.hidden).length}/${all.length} visible
                · synced ${rel(view.syncedAtMs)}</span>
            </div>
            ${cards.length ? html`<div class="pv2-mgrid">${cards.slice(0, m.limit).map((x) => {
              const caps = x.capabilities || {}; const ctx = num(caps.contextWindow);
              const tags = window.modelTags ? window.modelTags({ ...caps, capabilities:caps }, x.model) : [];
              return html`<article key=${x.model} class=${'pv2-mcard' + (x.hidden ? ' is-hidden' : '')}>
                <div class="pv2-mcard-top">
                  <span class="ui-mono pv2-mname" title=${'Gateway id: ' + gatewayId(view.provider, x.model)}>${gatewayId(view.provider, x.model)}</span>
                  <${Badge} tone=${x.hidden ? '' : 'ok'} dot=${!x.hidden}>${x.hidden ? 'hidden' : 'visible'}<//>
                </div>
                <div class="pv2-chips">
                  <${Badge} tone=${isFree(x) ? 'ok' : ''}>${isFree(x) ? 'free' : 'price unknown'}<//>
                  ${x.source ? html`<${Badge}>${x.source}<//>` : null}
                  ${tags.map((t) => html`<${Badge} key=${t.label}>${t.label}${t.inferred ? ' (inferred)' : ''}<//>`)}
                  ${ctx > 0 ? html`<${Badge} title="Context window">ctx ${fmtCtx(ctx)}<//>` : null}
                  ${num(caps.maxOutputTokens) ? html`<${Badge} title="Max output tokens">out ${fmtCtx(num(caps.maxOutputTokens))}<//>` : null}
                  ${caps.supportsReasoning ? html`<${Badge} title=${'Thinking' + (arr(caps.reasoningEfforts).length ? ': ' + arr(caps.reasoningEfforts).join('/') : '')}>thinking${arr(caps.reasoningEfforts).length ? ' ' + arr(caps.reasoningEfforts).join('/') : ''}<//>` : null}
                </div>
                <div class="pv2-acts">
                  <${IconButton} icon="play_arrow" title="Test this model" onClick=${() => act('mtest', async () => {
                    const v = await testOne(x);
                    say(v && v.ok ? 'ok · ' + (v.latency_ms || 0) + 'ms' : ((v && v.detail) || 'Test failed'), !!(v && v.ok)); })} />
                  <${IconButton} icon=${x.hidden ? 'visibility_off' : 'visibility'}
                    title=${x.hidden ? 'Show in /v1/models and routing again' : 'Hide from /v1/models and routing'}
                    onClick=${() => patchHidden(x.hidden ? 'show' : 'hide', [x.model])} />
                  <${IconButton} icon="content_copy" title=${'Copy gateway id ' + gatewayId(view.provider, x.model)}
                    onClick=${() => copyText(gatewayId(view.provider, x.model))} />
                  <${IconButton} icon="edit" title="Edit model details"
                    onClick=${() => setDrawer({ kind:'model-edit', provider:view.provider, model:x.model, meta:caps })} />
                  ${x.source === 'manual' && html`<${IconButton} icon="delete" title="Remove this manual model"
                    onClick=${(e) => { if (!window.uiArmConfirm(e.currentTarget, 'Confirm remove')) return;
                      act('mdel', async () => {
                        await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/models/'
                          + encodeURIComponent(x.model), { method:'DELETE' });
                        say('Model removed'); loadM(); load(); }); }} />`}
                </div>
              </article>`; })}</div>
              ${cards.length > m.limit ? html`<div><${Button} variant="ghost" sm
                onClick=${() => setM((s2) => ({ ...s2, limit:s2.limit + 60 }))}>
                Show more models (${cards.length - m.limit} left)<//></div>` : null}`
            : html`<${Empty} icon="search_off" text="No model matches this filter." />`}
            <${Field} id="pv2-m-add" label="Add a model by id"
              help="Hand-added models survive sync.">
              <div class="pv2-bulk"><input class="ui-input pv2-grow" id="pv2-m-add"
                placeholder="e.g. claude-sonnet-4-5" spellcheck="false" value=${m.add}
                onInput=${(e) => setM((s) => ({ ...s, add:e.currentTarget.value }))} />
                <${Button} variant="ghost" sm icon="add" onClick=${() => { const model = m.add.trim();
                  if (!model) return;
                  const manual = arr(view.manual).slice();
                  if (all.some((x) => x.model === model)) {
                    say('Model already listed (manual or synced) — not adding a duplicate'); return; }
                  manual.push(model);
                  act('madd', async () => { await patchConn(c.id, { models:manual });
                    say('Model added'); setM((s) => ({ ...s, add:'' })); loadM(); load(); }); }}>Add<//>
              </div><//>
          </div>`}
        <//>`;
      }

      function ModelEditDrawer({ drawer: dr }) {
        const meta0 = dr.meta || {};
        const tri = (v) => v === true ? 'yes' : v === false ? 'no' : '';
        const [f, setF] = useState({
          contextWindow: num(meta0.contextWindow) || '',
          maxOutputTokens: num(meta0.maxOutputTokens) || '',
          reasoning: tri(meta0.supportsReasoning), inputTouched: false,
          tools: tri(meta0.supportsTools != null ? meta0.supportsTools : meta0.supports_tools),
          structured: tri(meta0.supportsStructuredOutput != null
            ? meta0.supportsStructuredOutput : meta0.supports_structured_output),
          efforts: arr(meta0.reasoningEfforts).join(', '),
          input: arr(meta0.input).length ? arr(meta0.input) : ['text'],
          output: arr(meta0.output), outputTouched: false,
        });
        const [busy2, setBusy2] = useState(false);
        const [kind, setKind] = useState('');
        const [f0] = useState(f);
        const set = (k, v) => setF((s) => ({ ...s, [k]: v }));
        const toggleInput = (m) => { setKind('');
          setF((s) => ({ ...s, inputTouched: true,
            input: s.input.includes(m) ? s.input.filter((x) => x !== m) : [...s.input, m] })); };
        const toggleOutput = (m) => { setKind('');
          setF((s) => ({ ...s, outputTouched: true,
            output: s.output.includes(m) ? s.output.filter((x) => x !== m) : [...s.output, m] })); };
        // The override POST replaces the whole stored row, so saving only
        // the fields changed in this drawer would silently drop every
        // override field set earlier. Read the stored row first and merge:
        // unchanged stored fields ride along, a field cleared back to
        // blank/inferred is removed from the row, and clearing the last
        // field deletes the row instead of posting an empty override.
        const [scope, setScope] = useState('provider'); // 'provider' | 'all'
        const [stored, setStored] = useState(undefined); // undefined=loading
        const [storedErr, setStoredErr] = useState('');
        useEffect(() => { let alive = true;
          api('/v1/model-capability-overrides').then((d) => { if (!alive) return;
            const rows = arr(d && d.overrides);
            const exact = rows.find((r) => r.provider === dr.provider && r.model === dr.model);
            const wild = rows.find((r) => (r.provider === '*' || !r.provider) && r.model === dr.model);
            setStored({ exact: exact || null, wild: wild || null });
          }).catch((e) => { if (alive) { setStored(null);
            setStoredErr((e && e.message) || 'Could not read the stored override'); } });
          return () => { alive = false; }; }, []);
        const storedFields = (row) => { const out = {}; if (!row) return out;
          const pick = (camel, snake) => row[camel] != null ? row[camel] : row[snake];
          const map = [['contextWindow','context_window'], ['maxOutputTokens','max_output_tokens'],
            ['input','input'], ['supportsVision','supports_vision'], ['supportsPdf','supports_pdf'],
            ['supportsReasoning','supports_reasoning'], ['reasoningEfforts','reasoning_efforts'],
            ['output','output'], ['supportsTools','supports_tools'],
            ['supportsStructuredOutput','supports_structured_output'], ['format','format']];
          map.forEach(([camel, snake]) => { const v = pick(camel, snake);
            if (v != null) out[camel] = v; });
          return out; };
        const targetProvider = scope === 'all' ? '*' : dr.provider;
        const storedTarget = stored ? (scope === 'all' ? stored.wild : stored.exact) : null;
        const storedBase = stored
          ? (scope === 'all' ? stored.wild : (stored.exact || stored.wild)) : null;
        const save = async () => {
          if (!stored) return;
          for (const [label, v] of [['Context window', f.contextWindow],
              ['Max output', f.maxOutputTokens]]) {
            if (v !== '' && v != null && (!Number.isFinite(Number(v)) || Number(v) <= 0
                || !Number.isInteger(Number(v)))) {
              say(label + ' must be a positive whole number of tokens, or blank for inferred. Nothing was saved.', false);
              return; } }
          const body = { provider: targetProvider, model: dr.model,
            ...storedFields(storedBase) };
          const setOrClear = (key, changed, value) => { if (!changed) return;
            if (value == null || value === '' || (Array.isArray(value) && !value.length))
              delete body[key]; else body[key] = value; };
          setOrClear('contextWindow', String(f.contextWindow) !== String(f0.contextWindow),
            f.contextWindow ? num(f.contextWindow) : null);
          setOrClear('maxOutputTokens', String(f.maxOutputTokens) !== String(f0.maxOutputTokens),
            f.maxOutputTokens ? num(f.maxOutputTokens) : null);
          setOrClear('supportsReasoning', f.reasoning !== f0.reasoning,
            f.reasoning ? f.reasoning === 'yes' : null);
          const efforts = f.efforts.split(',').map((s) => s.trim()).filter(Boolean);
          setOrClear('reasoningEfforts', f.efforts !== f0.efforts, efforts);
          if (f.inputTouched) { body.input = f.input;
            body.supportsVision = f.input.includes('image');
            body.supportsPdf = f.input.includes('pdf'); }
          if (f.outputTouched) setOrClear('output', true, f.output);
          setOrClear('supportsTools', f.tools !== f0.tools,
            f.tools ? f.tools === 'yes' : null);
          setOrClear('supportsStructuredOutput', f.structured !== f0.structured,
            f.structured ? f.structured === 'yes' : null);
          const fields = Object.keys(body).filter((k) => k !== 'provider' && k !== 'model');
          setBusy2(true);
          try {
            if (!fields.length) {
              if (storedTarget) {
                await api('/v1/model-capability-overrides', { method:'DELETE',
                  headers:{ 'content-type':'application/json' },
                  body: JSON.stringify({ provider: targetProvider, model: dr.model }) });
                say('Override removed — inferred details apply again');
              } else say('Nothing to save — no manual detail is set');
              setDrawer(null); load(); setBusy2(false); return;
            }
            await api('/v1/model-capability-overrides', { method:'POST',
              headers:{ 'content-type':'application/json' }, body: JSON.stringify(body) });
            say('Model details saved for ' + dr.model
              + (scope === 'all' ? ' on all providers' : ''));
            setDrawer(null); load();
          } catch (e) { say((e && e.message) || 'Save failed', false); }
          setBusy2(false);
        };
        const clear = async (e) => {
          if (!window.uiArmConfirm(e.currentTarget, 'Confirm remove override')) return;
          setBusy2(true);
          try {
            await api('/v1/model-capability-overrides', { method:'DELETE',
              headers:{ 'content-type':'application/json' },
              body: JSON.stringify({ provider: targetProvider, model: dr.model }) });
            say('Override removed — inferred details apply again');
            setDrawer(null); load();
          } catch (e) { say((e && e.message) || 'Remove failed', false); }
          setBusy2(false);
        };
        const KINDS = [
          ['chat','Chat',['text'],['text']],
          ['vision','Vision chat',['text','image','pdf'],['text']],
          ['omni','Omni',['text','image','pdf','audio','video'],['text','audio']],
          ['image','Image gen',['text','image'],['image']],
          ['embedding','Embedding',['text'],['embedding']],
          ['rerank','Rerank',['text'],['rerank']],
          ['tts','Voice (TTS)',['text'],['audio']],
          ['stt','Transcription',['audio'],['text']],
          ['video','Video',['text','image'],['video']],
          ['music','Music',['text'],['music']],
          ['search','Search',['text'],['search']],
        ];
        const applyKind = (k) => { setKind(k[0]);
          setF((s) => ({ ...s, input:k[2].filter((m) => ['text','image','pdf','audio','video'].includes(m)),
            inputTouched:true, output:k[3].slice(), outputTouched:true })); };
        return html`<${Drawer} open title=${'Edit details · ' + dr.model}
          onClose=${() => setDrawer(null)}
          footer=${html`<span class="pv2-bulk">
            <${Button} variant="ghost" disabled=${busy2 || !stored || !storedTarget}
              title=${stored && !storedTarget ? 'No stored override at this scope' : ''}
              onClick=${clear}>Remove override<//>
            <${Button} variant="ghost" onClick=${() => setDrawer(null)}>Cancel<//>
            <${Button} variant="primary" disabled=${busy2 || !stored} onClick=${save}>Save details<//></span>`}>
          <div class="pv2-stack">
            <p class="ui-small ui-muted" style="margin:0">Manual details for
              <span class="ui-mono"> ${dr.model}</span> override the catalog.
              Blank fields stay inferred. A provider-specific row wins over the
              all-providers row.</p>
            <${Field} id="pv2-me-scope" label="Applies to">
              <select class="ui-select" id="pv2-me-scope" value=${scope}
                onChange=${(e) => setScope(e.currentTarget.value)}>
                <option value="provider">This provider (${dr.provider})</option>
                <option value="all">All providers</option>
              </select><//>
            ${stored === undefined && html`<p class="ui-small ui-muted" style="margin:0">
              Reading the stored override…</p>`}
            ${stored && scope === 'provider' && stored.wild && !stored.exact && html`<p class="ui-small" role="status" style="margin:0">
              This model currently follows the all-providers override. Saving here creates a
              provider-specific copy for ${dr.provider} starting from those values; the
              all-providers row itself is not changed.</p>`}
            ${stored && scope === 'all' && stored.exact && html`<p class="ui-small" role="status" style="margin:0">
              ${dr.provider} has its own override for this model, which keeps winning
              there. Saving here changes the row other providers follow.</p>`}
            ${storedErr && html`<div class="ui-error" role="alert">Could not read the stored
              override (${storedErr}) — saving is disabled so earlier manual details are
              not wiped. Close and reopen to retry.</div>`}
            <div>
              <div class="ui-small" style="font-weight:650;margin-bottom:6px">Model kind</div>
              <div class="pv2-kindrow" role="group" aria-label="Model kind presets">
                ${KINDS.map((k) => html`<button type="button" key=${k[0]} class="pv2-kind"
                  aria-pressed=${String(kind === k[0])} onClick=${() => applyKind(k)}>${k[1]}</button>`)}
              </div>
            </div>
            <fieldset class="pv2-adv" style="margin:0">
              <legend>Capabilities</legend>
              <div class="pv2-matrix" role="group" aria-label="Modality matrix">
                <span class="h">Modality</span><span class="h">Understands</span><span class="h">Creates</span>
                ${[['text','Text'],['image','Images'],['pdf','PDF'],['audio','Audio / voice'],['video','Video'],
                   ['music','Music'],['embedding','Embeddings'],
                   ['rerank','Reranking'],['search','Search']].map(([m,label]) => html`
                  <span key=${m + '-l'}>${label}</span>
                  ${['text','image','pdf','audio','video'].includes(m)
                    ? html`<label key=${m + '-in'}><input type="checkbox"
                        aria-label=${'Understands ' + label}
                        checked=${f.input.includes(m)} onChange=${() => toggleInput(m)} /></label>`
                    : html`<span key=${m + '-in'} class="ui-muted">—</span>`}
                  <label key=${m + '-out'}><input type="checkbox"
                    aria-label=${'Creates ' + label}
                    checked=${f.output.includes(m)} onChange=${() => toggleOutput(m)} /></label>`)}
              </div>
              <span class="ui-small ui-muted">Untouched columns stay catalog/inferred.</span>
            </fieldset>
            <div class="pv2-limits">
              <${Field} id="pv2-me-ctx" label="Context window (tokens)">
                <input class="ui-input" id="pv2-me-ctx" type="number" min="1" inputmode="numeric"
                  placeholder="e.g. 200000" value=${f.contextWindow}
                  onInput=${(e) => set('contextWindow', e.currentTarget.value)} /><//>
              <${Field} id="pv2-me-out" label="Max output (tokens)">
                <input class="ui-input" id="pv2-me-out" type="number" min="1" inputmode="numeric"
                  placeholder="e.g. 8192" value=${f.maxOutputTokens}
                  onInput=${(e) => set('maxOutputTokens', e.currentTarget.value)} /><//>
              <${Field} id="pv2-me-reasoning" label="Thinking / reasoning">
                <select class="ui-select" id="pv2-me-reasoning" value=${f.reasoning}
                  onChange=${(e) => set('reasoning', e.currentTarget.value)}>
                  <option value="">Inferred / unknown</option>
                  <option value="yes">Yes</option><option value="no">No</option>
                </select><//>
              <${Field} id="pv2-me-efforts" label="Thinking effort levels"
                help="Comma separated, e.g. low, medium, high. Blank = unknown.">
                <input class="ui-input" id="pv2-me-efforts" spellcheck="false"
                  placeholder="low, medium, high" value=${f.efforts}
                  onInput=${(e) => set('efforts', e.currentTarget.value)} /><//>
            </div>
            <div class="pv2-limits">
              <${Field} id="pv2-me-tools" label="Tool calling">
                <select class="ui-select" id="pv2-me-tools" value=${f.tools}
                  onChange=${(e) => set('tools', e.currentTarget.value)}>
                  <option value="">Inferred / unknown</option>
                  <option value="yes">Yes</option><option value="no">No</option>
                </select><//>
              <${Field} id="pv2-me-structured" label="Structured / JSON output">
                <select class="ui-select" id="pv2-me-structured" value=${f.structured}
                  onChange=${(e) => set('structured', e.currentTarget.value)}>
                  <option value="">Inferred / unknown</option>
                  <option value="yes">Yes</option><option value="no">No</option>
                </select><//>
            </div>
          </div>
        <//>`;
      }

      function ImportDrawer() {
        const [json, setJson] = useState(''); const [out, setOut] = useState(null);
        const [busy2, setBusy2] = useState(false); const [masked, setMasked] = useState(true);
        const parseList = () => { try {
            const parsed = JSON.parse(json);
            const list = Array.isArray(parsed) ? parsed : (parsed && parsed.connections);
            return Array.isArray(list) ? list : null;
          } catch (e) { return null; } };
        const preview = json.trim() ? parseList() : null;
        const go = async () => {
          const list = parseList();
          if (!list) { say('That is not valid JSON with a connections array', false); return; }
          if (!list.length) { say('No accounts in that JSON', false); return; }
          // Dedupe exact provider+key repeats inside the paste; entries
          // without a key dedupe on provider+name+base instead.
          const seen = new Set(); const entries = []; let dupes = 0;
          list.forEach((entry) => {
            const key = entry && (entry.api_key || entry.apiKey || entry.key);
            const sig = entry && typeof entry === 'object'
              ? [entry.provider || '', key || ((entry.name || '') + '|' + (entry.base_url || entry.baseUrl || ''))].join('\n')
              : JSON.stringify(entry);
            if (seen.has(sig)) { dupes++; return; }
            seen.add(sig); entries.push(entry); });
          setBusy2(true); setOut({ text:'Importing ' + entries.length + '…', errs:[] });
          try { const r = await api('/v1/provider-connections/import', { method:'POST',
              headers:{ 'content-type':'application/json' }, body: JSON.stringify({ connections:entries }) });
            const errs = arr(r && r.errors), imported = num(r && r.imported);
            say(imported + ' imported' + (errs.length ? ', ' + errs.length + ' errors' : ''), !errs.length);
            if (errs.length) {
              // Keep only the rejected entries in the box: retrying the
              // full paste would re-import every success as a duplicate.
              const rejected = errs.map((e) => entries[num(e.index)]).filter(Boolean);
              setJson(JSON.stringify(rejected, null, 2));
              setOut({ text: imported + ' imported'
                + (dupes ? ' · ' + dupes + ' duplicate' + (dupes === 1 ? '' : 's') + ' in the paste skipped' : '')
                + ' · ' + errs.length + ' rejected — only the rejected entries remain below. '
                + 'Fix them and import again; the imported ones will not be duplicated.', errs });
              load(); }
            else { setJson(''); setDrawer(null); load(); }
          } catch (e) { setOut({ text:'Import failed: ' + ((e && e.message) || 'unknown error')
              + ' — outcome unknown; check the account list before retrying so imported entries are not duplicated.', errs:[] });
            say((e && e.message) || 'Import failed', false); }
          setBusy2(false); };
        return html`<${Drawer} open title="Import providers" onClose=${() => setDrawer(null)}
          footer=${html`<${Button} variant="ghost" onClick=${() => setDrawer(null)}>Cancel<//>
            <${Button} variant="primary" disabled=${busy2} onClick=${go}>Import<//>`}>
          <div class="pv2-stack">
            <${Field} id="pv2-i-file" label="File" help="A JSON array, or an object with a connections array.">
              <input class="ui-input" id="pv2-i-file" type="file" accept=".json,application/json"
                onChange=${async (e) => { const f = e.currentTarget.files && e.currentTarget.files[0];
                  if (!f) return;
                  try { setJson(await f.text()); } catch (err) { say('Could not read that file', false); } }} /><//>
            <${Field} id="pv2-i-json" label="JSON">
              <textarea class=${'ui-textarea' + (masked ? ' pv2-masked' : '')} id="pv2-i-json" rows="10" spellcheck="false"
                autocomplete="off"
                placeholder='[{"provider":"openai","name":"main","api_key":"sk-..."}]' value=${json}
                onInput=${(e) => setJson(e.currentTarget.value)} /><//>
            <label class="pv2-check"><input type="checkbox" checked=${masked}
              onChange=${(e) => setMasked(e.currentTarget.checked)} />Hide keys while typing</label>
            ${preview ? html`<span class="ui-small" role="status">${preview.length} entr${preview.length === 1 ? 'y' : 'ies'} ready. Exact provider+key repeats in the paste are skipped; keys already imported cannot be checked here (existing keys are only shown masked).</span>`
              : json.trim() ? html`<span class="ui-small" role="status">Not valid import JSON yet.</span>` : null}
            <${Button} variant="ghost" sm icon="download" onClick=${() => {
              const blob = new Blob([JSON.stringify([{ provider:'openai', name:'main', api_key:'sk-...', base_url:'', models:[] }], null, 2)],
                { type:'application/json' });
              const a = document.createElement('a'); a.href = URL.createObjectURL(blob);
              a.download = 'providers-template.json'; a.click();
              setTimeout(() => URL.revokeObjectURL(a.href), 4000); }}>Template<//>
            ${out && html`<div class="ui-small" role="status">${out.text}
              ${out.errs.length ? html`<ul>${out.errs.map((e) => html`<li key=${e.index}>
                Entry ${num(e.index) + 1}: ${e.error || e.message || 'rejected'}</li>`)}</ul>` : null}
            </div>`}
          </div>
        <//>`;
      }
    }
    render(html`<${App} />`, host);
    (window.__pageCleanups = window.__pageCleanups || []).push(() => render(null, host));
  }

  PAGES.providers = {
    title: 'Providers',
    body() { return '<div id="pv-root"><div class="ui-page"><div class="ui-skel" style="height:22px;width:40%"></div></div></div>'; },
    after() { const host = document.getElementById('pv-root'); if (host) mount(host); },
  };
})();
