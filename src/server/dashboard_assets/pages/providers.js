// pages/providers.js — Providers, full Preact overhaul (2026-12-17).
// Classic shell registers PAGES.providers; page is Preact+htm via dynamic
// import of ui/kit.js (logs/combos pattern, embedded files only).
// Rich rows inspired by TS OmniRoute connections screen, reimplemented in
// charcoal/copper. Account state/priority come from the backend:
// auth_rejected / credits_exhausted verdicts + priority reorder endpoint.
(function () {
  'use strict';
  const CSS = `
.pv2-page{padding:0 0 var(--sp-6);max-width:none;width:100%} .pv2-toolbar{flex-wrap:wrap;position:relative;overflow:visible}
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
.pv2-tilefacts{display:flex;flex-wrap:nowrap;overflow:hidden;white-space:nowrap;gap:0;font-size:var(--fs-2);line-height:1.5;color:var(--color-text-muted);font-variant-numeric:tabular-nums}
.pv2-tilefacts>span{flex:0 0 auto}.pv2-tilefacts>span:not(:last-child)::after{content:"·";margin:0 7px;opacity:.5}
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
.pv2-metrics dt{font-size:9.5px;text-transform:uppercase;letter-spacing:.09em;color:var(--color-text-muted)}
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
.pv2-prov-foot{border-top:1px solid var(--table-cell-border);padding-top:8px;margin-top:1px;flex-wrap:nowrap}
.pv2-prov-foot .who{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;min-width:0}
.pv2-caps{font-size:var(--fs-2);color:var(--color-text-muted);white-space:nowrap}
.pv2-tip{border:1px dashed var(--color-border);border-radius:var(--r-2);padding:var(--sp-3);font-size:var(--fs-2);color:var(--color-text-muted);margin:var(--sp-3) 0}
.pv2-tip code{color:var(--color-primary)}
.pv2-row{display:grid;grid-template-columns:auto auto minmax(0,1fr) auto;gap:var(--sp-3);align-items:start;padding:var(--sp-3) var(--sp-4);border-bottom:1px solid var(--table-cell-border)}
.pv2-row:last-child{border-bottom:0} .pv2-row.sel{background:rgba(229,172,130,.06)}
.pv2-row-main{min-width:0;display:grid;gap:5px}
.pv2-row-name{display:flex;align-items:center;gap:6px;flex-wrap:wrap;font-weight:650}
.pv2-idchip{font-family:ui-monospace,monospace;font-size:11px;border:1px solid var(--color-border);background:var(--color-bg-alt);color:var(--color-text-muted);border-radius:6px;padding:1px 6px;cursor:pointer}
.pv2-idchip:hover{color:var(--color-primary);border-color:var(--color-primary)}
.pv2-keychip{font-family:ui-monospace,monospace;font-size:11px;border:1px solid var(--color-border);background:var(--color-bg-alt);color:var(--color-text-muted);border-radius:6px;padding:1px 6px;cursor:pointer;max-width:100%;overflow-wrap:anywhere;text-align:left}
.pv2-keychip:hover{color:var(--color-primary);border-color:var(--color-primary)}
.pv2-row-sub{font-size:var(--fs-2);color:var(--color-text-muted);display:flex;gap:6px;flex-wrap:wrap;align-items:center}
.pv2-acts{display:flex;gap:2px;align-items:center;flex-wrap:wrap;justify-content:flex-end}
.pv2-bulk{display:flex;gap:6px;align-items:center;flex-wrap:wrap;min-height:34px}
.pv2-check{display:flex;align-items:center;gap:6px;font-size:var(--fs-3)}
.pv2-adv{border:1px solid var(--color-border);border-radius:var(--r-2);padding:var(--sp-3);margin-top:var(--sp-3)}
.pv2-adv summary{cursor:pointer;font-weight:650}
.pv2-xrow{display:grid;grid-template-columns:minmax(110px,1fr) minmax(130px,1.2fr) auto;gap:6px;align-items:center;margin-bottom:6px}
.pv2-verdict{border:1px solid var(--color-border);border-radius:var(--r-2);padding:var(--sp-3);display:grid;gap:6px;font-size:var(--fs-2)}
.pv2-facts{display:grid;grid-template-columns:140px minmax(0,1fr);gap:4px var(--sp-3);font-size:var(--fs-2)}
.pv2-facts dt{color:var(--color-text-muted)} .pv2-facts dd{margin:0;overflow-wrap:anywhere}
.pv2-models{display:grid;grid-template-columns:repeat(auto-fill,minmax(230px,1fr));gap:6px;list-style:none;margin:0;padding:0}
.pv2-mgrid{display:grid;grid-template-columns:repeat(auto-fill,minmax(min(215px,100%),1fr));gap:var(--sp-2)}
.pv2-mcard{border:1px solid var(--color-border);border-radius:var(--r-2);padding:var(--sp-2) var(--sp-3);display:grid;gap:6px;align-content:start;background:var(--color-surface)} .pv2-mcard:hover{border-color:var(--color-text-muted)} .pv2-mcard .pv2-acts{border-top:1px solid var(--table-cell-border);padding-top:4px}
.pv2-mcard.is-hidden{border-style:dashed}
.pv2-mcard-top{display:flex;justify-content:space-between;gap:var(--sp-2);align-items:flex-start}
.pv2-mname{overflow-wrap:anywhere;font-size:var(--fs-2);font-weight:650}
.pv2-models li{border:1px solid var(--color-border);border-radius:var(--r-1);padding:6px 8px;font-size:var(--fs-2);overflow-wrap:anywhere}
.pv2-stack{display:grid;gap:var(--sp-3)}
.pv2-route-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(300px,100%),1fr));gap:var(--sp-3)}
.pv2-route-card{border:1px solid var(--color-border);border-radius:var(--r-2);padding:var(--sp-3);display:grid;gap:var(--sp-2);align-content:start;background:var(--color-surface)}
.pv2-route-card h3{margin:0;font-size:var(--fs-3)} .pv2-actual{font-size:var(--fs-2);color:var(--color-text-muted)}
.pv2-actual b{color:var(--color-primary)} .pv2-cap-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(220px,100%),1fr));gap:var(--sp-3)}
.pv2-kindrow{display:flex;flex-wrap:wrap;gap:4px}
.pv2-kind{border:1px solid var(--color-border);background:var(--color-bg-alt);color:var(--color-text-muted);border-radius:999px;padding:4px 10px;font:inherit;font-size:var(--fs-2);font-weight:600;cursor:pointer;min-height:28px}
.pv2-kind:hover{color:var(--color-text-main);border-color:var(--color-primary)}
.pv2-kind[aria-pressed="true"]{color:var(--color-primary);border-color:var(--color-primary);background:var(--ci-color-accent-surface-subtle)}
.pv2-matrix{display:grid;grid-template-columns:minmax(92px,1fr) 92px 92px;gap:2px 8px;align-items:center;font-size:var(--fs-2)}
.pv2-matrix .h{font-size:10px;letter-spacing:.08em;text-transform:uppercase;color:var(--color-text-muted);font-weight:650}
.pv2-matrix label{display:flex;align-items:center;gap:6px;min-height:28px;cursor:pointer}
.pv2-limits{display:grid;grid-template-columns:1fr 1fr;gap:var(--sp-3)}
@media(max-width:560px){.pv2-limits{grid-template-columns:1fr}}
.pv2-cap{border:1px solid var(--color-border);border-radius:var(--r-2);padding:var(--sp-3);display:grid;gap:6px;align-content:start}
.pv2-cap h4{margin:0;font-size:var(--fs-3)} .pv2-cap .pv2-check{font-size:var(--fs-2)} .pv2-grow{flex:1;min-width:0}
.pv2-acct-grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(min(300px,100%),1fr));gap:var(--sp-3);padding:var(--sp-3) var(--sp-4)}
.pv2-acct{border:1px solid var(--color-border);border-radius:var(--r-2);padding:var(--sp-3);display:flex;flex-direction:column;gap:var(--sp-2);height:100%;background:var(--color-surface)} .pv2-acct .pv2-acts{margin-top:auto;justify-content:flex-end;flex-wrap:nowrap}
.pv2-acct.sel{border-color:var(--color-primary);background:rgba(229,172,130,.06)}
.pv2-acct.off,.pv2-row.off{opacity:.55;filter:grayscale(.7)}
.pv2-acct.off:hover,.pv2-acct.off:focus-within,.pv2-row.off:hover,.pv2-row.off:focus-within{opacity:.85;filter:grayscale(.3)}
.pv2-keyquota{display:grid;gap:5px;border-top:1px solid var(--table-cell-border);padding-top:7px;font-size:var(--fs-2);font-variant-numeric:tabular-nums}
.pv2-keyquota .qh{display:flex;justify-content:space-between;gap:8px;color:var(--color-text-muted)} .pv2-keyquota .qh b{color:var(--color-text-main);font-weight:650;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.pv2-keyquota .track{height:4px;border-radius:99px;background:var(--color-bg-alt);overflow:hidden}.pv2-keyquota .fill{height:100%;background:var(--ui-ok,#3fb68b);border-radius:99px}.pv2-keyquota .fill.warn{background:var(--ui-warn,#d9a441)}.pv2-keyquota .fill.err{background:var(--ui-err)}
.pv2-totalquota{border:1px solid var(--color-border);border-radius:var(--r-2);padding:var(--sp-3);display:grid;gap:var(--sp-2);background:var(--color-surface)}
.pv2-totalquota h3{margin:0;font-size:var(--fs-3)} .pv2-totalgrid{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(210px,100%),1fr));gap:var(--sp-2)}
.pv2-totalitem{display:grid;gap:4px;border:1px solid var(--table-cell-border);border-radius:var(--r-1);padding:8px 10px;font-size:var(--fs-2);font-variant-numeric:tabular-nums}
.pv2-totalitem .big{font-size:16px;font-weight:700}.pv2-totalitem .sub{color:var(--color-text-muted)}
.pv2-acct-top{display:flex;gap:var(--sp-2);align-items:flex-start}
.pv2-uq{display:grid;gap:var(--sp-3)} .pv2-uq table{width:100%;border-collapse:collapse;font-size:var(--fs-2)} .pv2-uq th,.pv2-uq td{padding:6px 8px;border-bottom:1px solid var(--table-cell-border);text-align:left;vertical-align:top} .pv2-uq td.num,.pv2-uq th.num{text-align:right;font-variant-numeric:tabular-nums;white-space:nowrap} .pv2-uq .mono{font-family:ui-monospace,monospace;overflow-wrap:anywhere}
.pv2-pager{display:flex;gap:var(--sp-2);align-items:center;flex-wrap:wrap;padding:var(--sp-3) var(--sp-4);border-top:1px solid var(--table-cell-border)}
.pv2-desc{margin:0;font-size:var(--fs-2);line-height:1.45;color:var(--color-text-muted);display:-webkit-box;-webkit-line-clamp:3;line-clamp:3;-webkit-box-orient:vertical;overflow:hidden;overflow-wrap:anywhere;min-height:calc(1.45em * 3)}
.pv2-desc-empty{font-style:italic}
.pv2-tile .ui-badge{max-width:100%;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.pv2-cat-grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(min(300px,100%),1fr));gap:var(--sp-3);margin-top:var(--sp-3)}
.pv2-cat-tile{align-content:start}
.pv2-quota{font-size:var(--fs-2);color:var(--color-text-main);overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.pv2-quota span{color:var(--color-text-muted)}
.pv2-chiprow{display:flex;flex-wrap:wrap;gap:6px;align-items:center;margin-top:var(--sp-2)}
.pv2-chiprow .pv2-chip-label{font-size:10px;text-transform:uppercase;letter-spacing:.08em;color:var(--color-text-muted);font-weight:650;margin-right:2px}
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
.pv2-known summary{cursor:pointer;list-style:none}
.pv2-known summary::-webkit-details-marker{display:none}
@media(max-width:700px){.pv2-row{grid-template-columns:auto minmax(0,1fr)}.pv2-acts{grid-column:2;justify-content:flex-start}.pv2-metrics>div{padding:0 7px}.pv2-metrics dd{font-size:14px}.pv2-xrow{grid-template-columns:1fr}}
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
  const cBase = (c) => c.baseUrl || c.base_url || '';
  const cProxy = (c) => c.proxyUrl || c.proxy_url || '';
  const shortId = (id) => { const v = String(id || ''); return v.length > 13 ? v.slice(0, 8) + '…' : v; };
  const cModels = (c) => arr(c.models && c.models.length ? c.models : c.model_list);
  const cSynced = (c) => num(c.syncedAtMs || c.synced_at_ms);
  function rowStatus(c, p) {
    if (!c.enabled) return { k:'off', label:'Disabled', tone:'' };
    // Standing upstream verdicts (cleared by a success or credential edit).
    // "Auth rejected", not "banned": 401/403 proves rejection, not a ban.
    if (c.credits_exhausted) return { k:'credits', label:'Credits exhausted', tone:'err' };
    if (c.auth_rejected) return { k:'auth', label:'Auth rejected', tone:'err' };
    if (num(p && p.cooldownMs) > 0) return { k:'cooldown', label:'Cooldown ' + fmtDur(p.cooldownMs), tone:'warn' };
    if (c.last_error && /\b429\b|rate.?limit/i.test(c.last_error)) return { k:'cooldown', label:'Rate limited', tone:'warn' };
    if (c.last_error) return { k:'err', label:'Error', tone:'err' };
    if (!cKey(c) && !cBase(c) && secOf(p || {}) !== 'no-auth') return { k:'nokey', label:'No key', tone:'err' };
    return { k:'ok', label:'Connected', tone:'ok' };
  }

  let seq = 0;
  async function mount(host) {
    const my = ++seq; let kit, render;
    try { kit = await import('../ui/kit.js'); ({ render } = await import('preact')); }
    catch (e) { host.innerHTML = '<div class="ui-page"><div class="ui-error">Providers failed to load</div></div>'; return; }
    if (my !== seq) return;
    const { html, useState, useEffect, useRef, Icon, Badge, Button, IconButton, PageHeader, Card,
      Toolbar, Spacer, Search, Segmented, Drawer, Field, Empty, ErrorBox, Skeleton, ShareBar, TableWrap, fmtExact } = kit;
    const patchConn = (id, body) => api('/v1/provider-connections/' + encodeURIComponent(id),
      { method:'PATCH', headers:{ 'content-type':'application/json' }, body: JSON.stringify(body) });
    // Batch hide/show (#72): one atomic call instead of a PATCH per account.
    // Models chunk at the backend's 500 cap; counts sum across chunks.
    const batchVisibility = async (action, models, selector) => {
      const list = [...new Set(models)];
      const total = { connections_matched:0, connections_updated:0, entries_changed:0 };
      for (let i = 0; i < list.length; i += 500) {
        const r = await api('/v1/provider-connections/batch-models-visibility',
          { method:'POST', headers:{ 'content-type':'application/json' },
            body: JSON.stringify({ action, models:list.slice(i, i + 500), ...selector }) });
        total.connections_matched = r.connections_matched || 0;
        total.connections_updated = Math.max(total.connections_updated, r.connections_updated || 0);
        total.entries_changed += r.entries_changed || 0;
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
        quotas:{}, acct:{}, usage:{}, live:new Map(), modelCount:0, models:[], stats:null });
      const [q, setQ] = useState(''); const [mode, setMode] = useState('all');
      const [filt, setFilt] = useState({ cat:'', media:'', model:'', free:false });
      const [pop, setPop] = useState(false); const [detail, setDetail] = useState(null);
      const [drawer, setDrawer] = useState(null); const [busy, setBusy] = useState(''); const busyRef = useRef('');
      const [addShow, setAddShow] = useState(48); const [addTag, setAddTag] = useState('');
      // Free-provider catalog (#159 backend): browsable with no search term,
      // facet chips carry counts, grid pages with limit/offset. State lives
      // in App (not a child component) so typing in the page search cannot
      // remount the catalog and wipe its filters.
      const [cat, setCat] = useState({ loading:true, error:null, providers:[], facets:null,
        total:0, hasMore:false, offset:0, moreBusy:false });
      const [catF, setCatF] = useState({ q:'', cats:[], caps:[], tags:[], key:'', card:'',
        sort:'category', status:'active', hideConnected:false });
      const [onboard, setOnboard] = useState(null);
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
        if (String(id).indexOf('anthropic-compatible-cc-') === 0) return 'Claude Code-compatible';
        if (String(id).indexOf('anthropic-compatible') === 0) return 'Claude (Anthropic Messages)';
        if (String(id).indexOf('openai-compatible') === 0) return 'OpenAI-compatible';
        if (id === 'anthropic') return 'Claude (Anthropic Messages)';
        if (id === 'gemini' || id === 'google' || id === 'antigravity') return 'Gemini';
        if (id === 'codex') return 'OpenAI Responses';
        return 'Provider default — catalogue does not report protocol yet';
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
      const BAD_ICONS = new Set(['proxy','dahl','server','opencode','openference','vector_polygon','unorouter']);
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
      const executorLine = 'Executor required — this provider has no '
        + 'OpenAI-compatible API root to paste. It needs a dedicated gateway '
        + 'executor, so it cannot be added as a base-URL connection yet.';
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
          : ((p && p.baseUrlUnknownReason) || 'Base URL not catalogued — asked for when adding');
      const catTone = (c) => (c === 'permanent' || c === 'keyless') ? 'ok'
        : (c === 'credits' || c === 'trial') ? 'warn' : '';
      const catLabel = (c) => ({ permanent:'permanent free', keyless:'keyless', credits:'credits',
        trial:'trial', unknown:'free terms unknown' }[c] || c || 'unknown');
      const tagLabel = (t) => String(t).replace(/^gate:/, 'gate: ').replace(/^tos:/, 'ToS: ')
        .replace(/^modality:/, '');

      async function load() {
        setData((d) => ({ ...d, loading:true, error:null }));
        try {
          // Core first: the list renders from catalog+connections alone.
          // Quotas/models are enrichment — after a large import /v1/models
          // is the slowest call on the page, and blocking first paint on it
          // left the page on "Loading connections…" for minutes.
          const [cat, conn, live, prefixDoc] = await Promise.all([
            api('/v1/provider-catalog'), api('/v1/provider-connections'),
            api('/v1/providers').catch(() => []),
            api('/v1/provider-prefixes').catch(() => ({ prefixes:[] })) ]);
          const prefixes = {};
          arr(prefixDoc && prefixDoc.prefixes).forEach((r) => { if (r && r.provider) prefixes[r.provider] = r; });
          setData((d) => ({ ...d, loading:false, error:null, catalog:arr(cat && cat.providers), prefixes,
            compat:arr(cat && cat.compatibleNodes), stats:(cat && cat.stats) || null,
            conns: Array.isArray(conn) ? conn : arr(conn && conn.connections),
            live:new Map((Array.isArray(live) ? live : arr(live && live.providers)).map((p) => [p.id, p])) }));
        } catch (e) { setData((d) => ({ ...d, loading:false, error:(e && e.message) || String(e) })); return; }
        Promise.all([
          api('/v1/provider-quotas').catch(() => ({ accounts:[] })),
          api('/v1/models').catch(() => ({ data:[] })),
          api('/v1/account-quotas').catch(() => null),
          api('/v1/quota/usage').catch(() => null) ]).then(([quota, models, acct, usage]) => {
          const quotas = {}; arr(quota && quota.accounts).forEach((a) => { if (a && a.provider) quotas[a.provider] = a; });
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
            modelCount: arr(models && models.data).length, models: arr(models && models.data) }));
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
        if (f.q.trim()) qs.set('search', f.q.trim());
        if (f.cats.length) qs.set('category', f.cats.join(','));
        if (f.caps.length) qs.set('capability', f.caps.join(','));
        if (f.tags.length) qs.set('tag', f.tags.join(','));
        if (f.key) qs.set('keyRequired', f.key);
        if (f.card) qs.set('cardRequired', f.card);
        if (f.hideConnected) qs.set('connected', 'false');
        return '/v1/free-catalog?' + qs.toString(); };
      const loadCatalog = async (f, offset, append) => {
        if (append) setCat((c) => ({ ...c, moreBusy:true }));
        else setCat((c) => ({ ...c, loading:true, error:null }));
        try {
          const d = await api(catalogQuery(f, offset));
          const meta2 = (d && d.meta) || {};
          setCat((c) => ({ loading:false, error:null, moreBusy:false,
            providers: append ? c.providers.concat(arr(d && d.providers)) : arr(d && d.providers),
            facets: meta2.facets || c.facets, total: num(meta2.totalCount),
            hasMore: !!meta2.hasMore, offset }));
        } catch (e) {
          setCat((c) => ({ ...c, loading:false, moreBusy:false,
            error:(e && e.message) || String(e) })); } };
      useEffect(() => { const t = setTimeout(() => loadCatalog(catF, 0, false), 200);
        return () => clearTimeout(t); }, [JSON.stringify(catF)]);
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
        if (p.authType === 'oauth' || p.authType === 'cookie') { openDetail(p.id); return; }
        if (p.keyRequired === false && p.resolvedBaseUrl) {
          act('cat-add-' + p.id, async () => {
            const r = await onboardAdd(p, {});
            const counts = (r && r.probeBudget && r.probeBudget.counts) || {};
            say((p.name || p.id) + ' added — ' + arr(r && r.connection && r.connection.models).length
              + ' models' + (counts.verified ? ', ' + counts.verified + ' verified' : '')); });
          return; }
        setOnboard({ p, mode:'add', detail:null, detailLoading:false, key:'',
          base:p.resolvedBaseUrl || '', probe:true, busy:false, error:'', result:null,
          showRetired:false }); };
      const catalogDetailClick = async (p) => {
        setOnboard({ p, mode:'detail', detail:null, detailLoading:true, key:'',
          base:p.resolvedBaseUrl || '', probe:true, busy:false, error:'', result:null,
          showRetired:false });
        try {
          const d = await api('/v1/free-catalog/providers/' + encodeURIComponent(p.id));
          setOnboard((o) => o && o.p.id === p.id
            ? { ...o, detail:(d && d.provider) || null, detailLoading:false } : o);
        } catch (e) {
          setOnboard((o) => o && o.p.id === p.id
            ? { ...o, detailLoading:false, error:(e && e.message) || String(e) } : o); } };
      const groups = (() => { const by = new Map();
        data.conns.forEach((c) => { if (!by.has(c.provider)) by.set(c.provider, []); by.get(c.provider).push(c); });
        const out = [];
        by.forEach((conns, pid) => { const p = { ...meta(pid), ...(data.live.get(pid) || {}) };
          const st = { ok:0, err:0, off:0 };
          conns.forEach((c) => { const k = rowStatus(c, p).k;
            if (k === 'ok') st.ok++; else if (k === 'off') st.off++; else st.err++; });
          out.push({ id:pid, p, conns, st }); });
        return out.sort((a, b) => (b.st.err - a.st.err) || (b.conns.length - a.conns.length)
          || String(a.p.name).localeCompare(String(b.p.name))); })();
      const matchP = (p, conns) => {
        if (!inCat(p, filt.cat) || (filt.free && !p.freeTier)) return false;
        if (filt.media && !mediaHit(p, filt.media)) return false;
        if (filt.model && arr(p.models).join(' ').toLowerCase().indexOf(filt.model.toLowerCase()) < 0) return false;
        const n = q.trim().toLowerCase(); if (!n) return true;
        const hay = [p.name, p.id, p.alias].concat(arr(p.models).slice(0, 80));
        (conns || []).forEach((c) => hay.push(c.name, c.id, cBase(c), c.apiType || c.api_type));
        return hay.some((x) => x && String(x).toLowerCase().indexOf(n) >= 0); };
      const vis = groups.filter((g) => matchP(g.p, g.conns) && (mode !== 'errors' || g.st.err > 0 || num(g.p.cooldownMs) > 0));
      const have = new Set(groups.map((g) => g.id));
      const availAll = mode === 'all' ? data.catalog.filter((p) => !have.has(p.id) && matchP(p, []))
        .sort((a, b) => (!!a.deprecated - !!b.deprecated) || String(a.name).localeCompare(String(b.name))) : [];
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
      const dg = detail ? (groups.find((g) => g.id === detail)
        || { id:detail, p:meta(detail), conns:[], st:{ ok:0, err:0, off:0 } }) : null;
      async function act(label, fn) { if (busyRef.current) return;
        busyRef.current = label; setBusy(label);
        try { await fn(); } catch (e) { say((e && e.message) || 'Failed', false); }
        busyRef.current = ''; setBusy(''); }
      const testConn = (c, withModel) => act('test' + c.id, async () => {
        const model = withModel && arr(meta(c.provider).models)[0];
        const v = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/test',
          { method:'POST', headers:{ 'content-type':'application/json' },
            body: model ? JSON.stringify({ model }) : undefined });
        say(v && v.ok ? 'ok · ' + (v.latency_ms || 0) + 'ms' + (v.model ? ' · ' + v.model : '')
          : ((v && v.detail) || 'Test failed'), !!(v && v.ok)); });
      const batchTest = (m, pid) => act('testall', async () => {
        const targets = data.conns.filter((c) => c.enabled && (!pid || c.provider === pid));
        const results = targets.map((c) => ({ connectionId:c.id, connectionName:c.name || c.id,
          provider:c.provider, pending:true }));
        const summary = { total:targets.length, passed:0, failed:0, done:0 };
        setDrawer({ kind:'test', results, summary, mode:m || 'all', running:true });
        for (let i = 0; i < targets.length; i++) {
          const c = targets[i];
          results[i] = { ...results[i], pending:false, running:true };
          setDrawer({ kind:'test', results:results.slice(), summary:{ ...summary }, mode:m || 'all', running:true });
          try {
            const v = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/test',
              { method:'POST', headers:{ 'content-type':'application/json' } });
            results[i] = { connectionId:c.id, connectionName:c.name || c.id, provider:c.provider,
              valid:!!(v && v.ok), latencyMs:(v && v.latency_ms) || 0,
              error:(v && !v.ok && v.detail) || '' };
          } catch (e) {
            results[i] = { connectionId:c.id, connectionName:c.name || c.id, provider:c.provider,
              valid:false, latencyMs:0, error:(e && e.message) || 'Test failed' };
          }
          summary.done++; if (results[i].valid) summary.passed++; else summary.failed++;
          setDrawer({ kind:'test', results:results.slice(), summary:{ ...summary }, mode:m || 'all',
            running:i + 1 < targets.length });
        }
        say(summary.failed ? summary.passed + ' passed, ' + summary.failed + ' failed of ' + summary.total
          : 'All ' + summary.total + ' tests passed', !summary.failed);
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
      const sub = data.loading && !data.conns.length ? 'Loading connections…' : data.error ? 'Connections unavailable'
        : [groups.length + ' providers', data.conns.length + ' connections',
           data.modelCount ? data.modelCount + ' models routable' : '',
           nokey ? nokey + ' without a credential' : ''].filter(Boolean).join(' · ');
      const clearF = () => { setFilt({ cat:'', media:'', model:'', free:false }); setQ(''); };

      return html`<div class="ui-page pv2-page">
        ${!dg && html`<${PageHeader} title="Providers" sub=${sub} actions=${html`
          <${Button} variant="ghost" icon="play_arrow" disabled=${busy === 'testall'}
            onClick=${() => batchTest('all', null)}>Test all<//>
          <${Button} variant="ghost" icon="upload_file"
            onClick=${() => setDrawer({ kind:'import' })}>Import<//>`} />`}
        ${dg ? html`<${Detail} g=${dg} data=${data} busy=${busy} act=${act} load=${load}
            back=${closeDetail} testConn=${testConn} batchTest=${batchTest} openDrawer=${setDrawer} />`
        : html`<div>
          <${Toolbar} label="Provider filters" wrap>
            <div class="pv2-search"><${Search} label="Search providers, accounts, models"
              placeholder="Search providers, accounts, models" value=${q} onInput=${setQ} /></div>
            <${Segmented} label="Connection state" value=${mode} onChange=${setMode}
              options=${[{ value:'all', label:'All' }, { value:'configured', label:'Configured' },
                { value:'errors', label:'Errors' }]} />
            <span class="pv2-popwrap">
              <${Button} variant="ghost" icon="tune" onClick=${() => setPop(!pop)}>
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
            <${Button} variant="primary" icon="add" title="Custom provider — catalog providers add directly from their card below"
              onClick=${() => setDrawer({ kind:'provider', source:'custom' })}>Add custom provider<//>
          <//>
          ${data.loading && !data.conns.length ? html`<${Skeleton} rows=${4} label="Loading providers" />`
            : data.error && !data.conns.length ? html`<${ErrorBox} message=${'Could not load providers — ' + data.error} onRetry=${load} />`
            : html`<${List} gs=${vis} av=${avail} />`}
        </div>`}
        ${drawer && drawer.kind === 'provider' && html`<${ProviderDrawer} drawer=${drawer} />`}
        ${drawer && drawer.kind === 'conn' && html`<${ConnDrawer} drawer=${drawer} />`}
        ${drawer && drawer.kind === 'models' && html`<${ModelsDrawer} conn=${drawer.conn} />`}
        ${drawer && drawer.kind === 'model-edit' && html`<${ModelEditDrawer} drawer=${drawer} />`}
        ${drawer && drawer.kind === 'import' && html`<${ImportDrawer} />`}
        ${drawer && drawer.kind === 'test' && html`<${Drawer} open title="Test results"
          onClose=${() => setDrawer(null)}
          footer=${html`<${Button} variant="ghost" onClick=${() => setDrawer(null)}>Close<//>`}>
          <p class="ui-small ui-muted">${drawer.running ? 'Testing ' + ((drawer.summary.done || 0) + 1) + ' of ' + (drawer.summary.total || 0) + ' · ' : ''}${drawer.mode} · ${drawer.summary.done || 0}/${drawer.summary.total || 0} tested ·
            ${drawer.summary.passed || 0} passed${drawer.summary.failed ? ' · ' + drawer.summary.failed + ' failed' : ''}</p>
          ${drawer.results.length ? html`<div class="ui-table-wrap" tabindex="0" aria-label="Test results table">
            <table class="ui-tbl"><thead><tr><th>Connection</th><th>Provider</th><th>Verdict</th>
            <th class="num">Latency</th><th>Detail</th></tr></thead><tbody>
            ${drawer.results.map((r) => html`<tr key=${r.connectionId || r.connectionName}>
              <td>${r.connectionName || r.provider || '—'}</td><td class="ui-mono">${r.provider || ''}</td>
              <td><${Badge} tone=${r.running ? 'warn' : r.pending ? '' : r.valid ? 'ok' : 'err'} dot>${r.running ? 'testing…' : r.pending ? 'queued' : r.valid ? 'ok' : 'failed'}<//></td>
              <td class="num">${r.latencyMs ? r.latencyMs + 'ms' : '—'}</td>
              <td class="ui-small ui-muted">${String(r.error || (r.diagnosis && r.diagnosis.type) || '').slice(0, 90)}</td></tr>`)}
            </tbody></table></div>`
          : html`<${Empty} icon="info" text="No active connection in this group." />`}
        <//>`}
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
          return html`<article class="pv2-tile pv2-cat-tile" key=${p.id} tabindex="0" role="button"
              aria-label=${(p.name || p.id) + ' — catalog details'}
              onClick=${(e) => { if (!e.target.closest('button, a')) catalogDetailClick(p); }}
              onKeyDown=${(e) => { if (e.target.closest('button, a')) return;
                if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault(); catalogDetailClick(p); } }}>
            <div class="pv2-tile-top"><span class="pv2-logo">
                <span class="pv2-logo-text" aria-hidden="true">${(p.name || p.id || '?').slice(0, 2)}</span></span>
              <div class="pv2-grow"><h3 title=${p.id}>${p.name || p.id}</h3>
                <span class="ui-small ui-muted">${keyLine(p)} · ${cardLine(p).toLowerCase()}</span></div>
              ${p.status === 'discontinued'
                ? html`<${Badge} tone="err">retired<//>`
                : html`<${Badge} tone=${catTone(p.category)}>${catLabel(p.category)}<//>`}
            </div>
            <p class=${'pv2-desc' + (p.description ? '' : ' pv2-desc-empty')} title=${desc}>${desc}</p>
            <div class="pv2-quota" title=${quotaLine(p) + ' · ' + resetLine(p)}>
              ${quotaParts(p).length ? quotaLine(p) : html`<span>${quotaLine(p)}</span>`}</div>
            <div class="pv2-chips">
              ${p.connected && html`<${Badge} tone="ok" dot>connected<//>`}
              ${caps.maxContext ? html`<${Badge} title="Largest known context window">ctx ${fmtCompactN(caps.maxContext)}<//>` : null}
              ${caps.vision === true && html`<${Badge}>vision<//>`}
              ${caps.thinking === true && html`<${Badge}>thinking<//>`}
              ${caps.tools === true && html`<${Badge}>tools<//>`}
              ${tags.map((t) => html`<${Badge} key=${t} title=${t}>${tagLabel(t)}<//>`)}
              ${p.stale && html`<${Badge} tone="warn">stale data<//>`}
            </div>
            <div class="pv2-foot">
              <span class="ui-small ui-muted">${num(p.activeModelCount)} free models · ${resetLine(p).toLowerCase()}</span>
              ${grp
                ? html`<${Button} variant="ghost" sm onClick=${() => openDetail(grp.id)}>Open<//>`
                : p.status === 'discontinued'
                  ? html`<${Button} variant="ghost" sm disabled>Retired<//>`
                  : html`<${Button} variant="primary" sm icon="add" disabled=${adding}
                      onClick=${() => catalogAddClick(p)}>${adding ? 'Adding…' : 'Add'}<//>`}
            </div>
          </article>`; };
        return html`<section class="pv2-sec" aria-label="Free provider catalog">
          <div class="pv2-sechead"><h2>Free provider catalog</h2>
            <span class="ui-muted">${cat.total} providers</span></div>
          <p class="ui-small ui-muted">Browse the whole catalog — no search needed. Chips narrow it;
            Add onboards directly (discovery, probe, quota defaults), no setup drawer.
            One account per provider; don't abuse free tiers.</p>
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
            ${chip('Hide connected', null, catF.hideConnected,
              () => setCatF({ ...catF, hideConnected:!catF.hideConnected }))}
            ${chip('Include retired', null, catF.status !== 'active',
              () => setCatF({ ...catF, status: catF.status === 'active' ? 'all' : 'active' }))}
            ${fcount2 > 0 && html`<${Button} variant="ghost" sm
              onClick=${() => setCatF({ q:'', cats:[], caps:[], tags:[], key:'', card:'',
                sort:'category', status:'active', hideConnected:false })}>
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
                ? html`<${Empty} icon="search_off" text="No catalog provider matches these chips."
                    action=${html`<${Button} variant="ghost"
                      onClick=${() => setCatF({ q:'', cats:[], caps:[], tags:[], key:'', card:'',
                        sort:'category', status:'active', hideConnected:false })}>Clear filters<//>`} />`
                : html`<div>
                    <div class="pv2-cat-grid">${cat.providers.map(card)}</div>
                    <div class="pv2-pager" style="border-top:0">
                      <span class="ui-small ui-muted">Showing ${cat.providers.length} of ${cat.total}</span>
                      ${cat.hasMore && html`<${Button} variant="ghost" sm disabled=${cat.moreBusy}
                        onClick=${() => loadCatalog(catF, cat.offset + 24, true)}>
                        ${cat.moreBusy ? 'Loading…' : 'Show more'}<//>`}
                    </div>
                  </div>`}
        </section>`;
      }

      function OnboardModal() {
        const o = onboard;
        // Detail fields win, but list-row fields the detail payload does
        // not repeat (executor/ToS/provenance during rollout) stay visible.
        const p = { ...o.p, ...(o.detail || {}) };
        const close = () => setOnboard(null);
        const setO = (patch) => setOnboard((x) => x ? { ...x, ...patch } : x);
        const executor = executorOnly(p);
        const needsKey = !executor && p.authType !== 'none' && p.keyRequired !== false;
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
          if (needsKey && !o.key.trim()) { setO({ error:'Paste your API key first — or get one from the signup link.' }); return; }
          if (needsBase && !o.base.trim()) { setO({ error:'This provider has no catalogued base URL — paste its API root.' }); return; }
          setO({ busy:true, error:'' });
          try {
            const body = { probe:o.probe };
            if (o.key.trim()) body.apiKey = o.key.trim();
            if (o.base.trim() && o.base.trim() !== (p.resolvedBaseUrl || '')) body.baseUrl = o.base.trim();
            else if (needsBase) body.baseUrl = o.base.trim();
            const r = await onboardAdd(o.p, body);
            setO({ busy:false, result:r, key:'' });
            say((p.name || p.id) + ' added');
          } catch (e) { setO({ busy:false, error:(e && e.message) || 'Onboarding failed' }); } };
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
                ? html`<br /><span class="ui-small ui-muted">Catalogued endpoint:{' '}
                    <span class="ui-mono">${(provOf(p) && provOf(p).root) || p.resolvedBaseUrl}</span></span>` : ''}`
            : html`<span class="ui-mono">${baseLine(p)}</span>`}${provLine
            ? html`<br /><span class="ui-small ui-muted">${provLine}</span>` : ''}</dd>
          <dt>Free models</dt><dd>${num(p.activeModelCount)} active${p.modelCount != null && num(p.modelCount) !== num(p.activeModelCount)
            ? ' of ' + num(p.modelCount) + ' catalogued' : ''}</dd>
          ${arr(p.tags).filter((t) => !(hasTosDetail && String(t).indexOf('tos:') === 0)).length > 0
            && html`<dt>Tags</dt><dd>${arr(p.tags)
              .filter((t) => !(hasTosDetail && String(t).indexOf('tos:') === 0))
              .map(tagLabel).join(' · ')}</dd>`}
          ${signup && html`<dt>Signup</dt><dd><a href=${signup} target="_blank" rel="noreferrer">${signup}</a></dd>`}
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
          <div class="pv2-modal" role="dialog" aria-modal="true"
              aria-label=${(o.mode === 'add' ? 'Add ' : '') + (p.name || p.id)}>
            <div class="pv2-tile-top">
              <span class="pv2-logo"><span class="pv2-logo-text" aria-hidden="true">
                ${(p.name || p.id || '?').slice(0, 2)}</span></span>
              <div class="pv2-grow"><h2>${p.name || p.id}</h2>
                <span class="ui-small ui-muted ui-mono">${p.id}</span></div>
              ${p.status === 'discontinued'
                ? html`<${Badge} tone="err">retired<//>`
                : html`<${Badge} tone=${catTone(p.category)}>${catLabel(p.category)}<//>`}
              <${IconButton} icon="close" title="Close" onClick=${close} />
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
              ${needsKey && html`<${Field} id="pv2-ob-key" label="API key"
                  help=${'Paste your ' + (p.name || p.id) + ' key. It is stored with the connection, never shown again in full, and used to discover and probe models before anything routes to them.'}>
                  <input class="ui-input" id="pv2-ob-key" type="password" autocomplete="off"
                    spellcheck="false" placeholder="sk-…" value=${o.key} autoFocus
                    onInput=${(e) => setO({ key:e.currentTarget.value })} /><//>`}
              ${needsBase
                ? html`<${Field} id="pv2-ob-base" label="Base URL"
                    help=${baseLine(p)}>
                    <input class="ui-input" id="pv2-ob-base" spellcheck="false"
                      placeholder="https://api.example.com/v1" value=${o.base}
                      onInput=${(e) => setO({ base:e.currentTarget.value })} /><//>`
                : html`<details class="pv2-adv"><summary>Base URL (catalogued)</summary>
                    <div class="pv2-stack" style="margin-top:var(--sp-3)">
                      <${Field} id="pv2-ob-base2" label="Base URL override"
                        help=${'Catalogued as ' + baseLine(p) + '. Leave as-is unless your account uses another endpoint — your key goes to the host you set here.'}>
                        <input class="ui-input" id="pv2-ob-base2" spellcheck="false" value=${o.base}
                          onInput=${(e) => setO({ base:e.currentTarget.value })} /><//>
                    </div></details>`}
              <label class="pv2-check"><input type="checkbox" checked=${o.probe}
                onChange=${(e) => setO({ probe:e.currentTarget.checked })} />
                Probe models with a tiny request each (max 20) — proves the key works before routing</label>
              <span class="ui-small ui-muted">One click adds the connection, applies catalog quota
                defaults, and keeps only models that answer. The model prefix is the catalog
                default; change it later in Edit provider if you ever need to.</span>
            </div>`}
            <div class="pv2-foot">
              <${Button} variant="ghost" onClick=${close}>${result ? 'Done' : 'Cancel'}<//>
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
                        ${o.busy ? 'Adding — discovering and probing…' : 'Add provider'}<//>`}
            </div>
          </div>
        </div>`;
      }

      function List({ gs, av }) {
        const total = new Set([...gs.map((g) => g.id), ...av.map((p) => p.id), ...data.catalog.map((p) => p.id)]).size;
        const bad = data.conns.filter((c) => ['err','nokey','cooldown'].includes(rowStatus(c, meta(c.provider)).k)).length;
        const models = new Set(); gs.forEach((g) => arr(g.p.models).forEach((m) => models.add(g.id + '/' + m)));
        const isOauth = (g) => g.p.auth === 'oauth' || g.p.category === 'oauth';
        const keyed = gs.filter((g) => !isOauth(g));
        const oauth = gs.filter(isOauth);
        const tile = (g) => { const p = g.p, cd = num(p.cooldownMs);
          const synced = g.conns.map(cSynced).filter(Boolean);
          const quota = data.quotas[g.id] || {};
          const egress = g.conns.filter((c) => cProxy(c)).length;
          const lastErr = (g.conns.find((c) => c.last_error) || {}).last_error || '';
          const status = g.st.err ? g.st.err + (g.st.err === 1 ? ' error' : ' errors')
            : g.st.ok ? g.st.ok + ' connected' : 'Disabled';
          // Real routable models: union across accounts (manual + synced,
          // hidden excluded), then catalogue, then /v1/models. The old
          // card read catalogue models only, so imported providers with
          // synced account models showed a blank dash.
          const modelSet = new Set(); let hiddenN = 0;
          g.conns.forEach((c) => { const hid = new Set(arr(c.hiddenModels || c.hidden_models));
            hiddenN += hid.size;
            cModels(c).concat(arr(c.syncedModels || c.synced_models))
              .forEach((m) => { if (m && !hid.has(m)) modelSet.add(String(m)); }); });
          if (!modelSet.size) arr(p.models).forEach((m) => modelSet.add(String(m)));
          if (!modelSet.size) arr(data.models).forEach((m) => {
            if (m && m.provider === g.id) modelSet.add(String(m.name || m.id)); });
          const modelList = [...modelSet].sort();
          const kinds = {}; g.conns.forEach((c) => { const k = rowStatus(c, p).k;
            kinds[k] = (kinds[k] || 0) + 1; });
          const proto = protocolOf(g.id);
          const protoShort = proto.indexOf('catalogue does not report') >= 0 ? ''
            : proto.replace(' (Anthropic Messages)', '').replace('-compatible', '');
          const host = p.baseUrl ? String(p.baseUrl).replace(/^https?:\/\//, '').replace(/\/.*$/, '')
            : (g.conns.map(cBase).find(Boolean) || '').replace(/^https?:\/\//, '').replace(/\/.*$/, '');
          const names = g.conns.map((c) => c.name || c.id).filter(Boolean);
          const qPct = quota.cutoff > 0 && quota.windowHits != null
            ? Math.min(100, Math.round(100 * num(quota.windowHits) / num(quota.cutoff))) : null;
          // Tightest upstream account-quota window, when reported.
          let tight = null;
          g.conns.forEach((c) => { const a = data.acct[c.id];
            arr(a && a.windows).forEach((w) => { if (w && w.remainingPercent != null
              && (!tight || num(w.remainingPercent) < num(tight.remainingPercent))) tight = w; }); });
          const tone = g.st.err ? 'err' : cd > 0 || quota.severity === 'warning' ? 'warn' : g.st.ok ? 'ok' : '';
          const tickCls = (k) => k === 'ok' ? 'ok' : k === 'off' ? 'off' : k === 'cooldown' ? 'warn' : 'err';
          const ticks = g.conns.length <= 28
            ? g.conns.map((c) => tickCls(rowStatus(c, p).k))
            : (() => { const classes = [['ok', g.st.ok], ['err', g.st.err], ['off', g.st.off]]
                  .filter(([, n]) => n > 0);
                const alloc = classes.map(([k, n]) => { const exact = 28 * n / g.conns.length;
                  return { k, n: Math.floor(exact), frac: exact - Math.floor(exact) }; });
                let left = 28 - alloc.reduce((s, a) => s + a.n, 0);
                alloc.slice().sort((a, b) => b.frac - a.frac)
                  .forEach((a) => { if (left > 0) { a.n++; left--; } });
                alloc.forEach((a) => { if (!a.n) { a.n = 1;
                  alloc.slice().sort((x, y) => y.n - x.n)[0].n--; } });
                return alloc.flatMap((a) => Array(a.n).fill(a.k)); })();
          const hasFacts = kinds.auth || kinds.credits || kinds.nokey || g.st.off || p.inFlight
            || egress || hiddenN || (synced.length && synced.length < g.conns.length)
            || quota.balance != null || tight;
          return html`<article class="pv2-tile pv2-prov-tile" key=${g.id} tabindex="0" role="link"
              aria-label=${(p.name || g.id) + ' — ' + status + ', ' + g.conns.length + ' accounts, ' + modelList.length + ' models'}
              onClick=${(e) => { if (!e.target.closest('button')) openDetail(g.id); }}
              onKeyDown=${(e) => { if (e.target.closest('button, a')) return; if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); openDetail(g.id); } }}>
            <div class="pv2-tile-top"><span class="pv2-logo"><${ProvIcon} p=${p} /></span>
              <div class="pv2-grow"><h3 title=${g.id}>${p.name || g.id}</h3>
                <div class="pv2-sub" title=${[proto, host, g.id].filter(Boolean).join(' · ')}>
                  <span class="ui-mono">${prefixOf(g.id)}/</span>${protoShort ? ' · ' + protoShort : ''}${host ? ' · ' + host : ''}</div></div>
              <${Badge} tone=${tone} dot>${status}<//></div>
            <div class="pv2-health" role="img"
                aria-label=${g.st.ok + ' connected, ' + g.st.err + ' error, ' + g.st.off + ' disabled of ' + g.conns.length + ' accounts'}>
              ${ticks.map((t, i) => html`<i class=${t} key=${i}></i>`)}</div>
            <dl class="pv2-metrics">
              <div><dt>Accounts</dt><dd>${g.st.ok}<span class="ui-muted">/${g.conns.length}</span></dd></div>
              <div><dt>Models</dt><dd>${modelList.length || '—'}</dd></div>
              <div><dt>Errors</dt><dd class=${g.st.err ? 'pv2-err' : 'zero'}>${g.st.err}</dd></div>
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
              ${quota.balance != null ? html`<span>balance <b>${quota.balance}${quota.currency ? ' ' + quota.currency : ''}</b></span>` : null}
              ${g.st.off ? html`<span><b>${g.st.off}</b> disabled</span>` : null}
              ${p.inFlight ? html`<span><b>${p.inFlight}</b> in flight</span>` : null}
              ${egress ? html`<span><b>${egress}</b> via proxy</span>` : null}
              ${hiddenN ? html`<span><b>${hiddenN}</b> models hidden</span>` : null}
              ${synced.length && synced.length < g.conns.length
                ? html`<span><b>${synced.length}/${g.conns.length}</b> synced</span>` : null}
              ${!hasFacts ? html`<span>${g.st.ok ? 'no errors reported' : 'all accounts disabled'}</span>` : null}
            </div>
            ${qPct != null ? html`<div class="pv2-qbar">
              <span class="row"><span>Local window${quota.severity ? ' · ' + quota.severity : ''}</span><span><b>${quota.windowHits}</b>/${quota.cutoff} hits · ${qPct}%</span></span>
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
                ${p.freeTier ? 'free tier' : 'paid'}${names.length ? ' · ' + names.slice(0, 2).join(', ')
                  + (names.length > 2 ? ' +' + (names.length - 2) : '') : ''}</span>
              <span style="display:flex;gap:8px;align-items:center;flex:0 0 auto">
                ${tagsOf(p).length ? html`<span class="pv2-caps">${tagsOf(p).slice(0, 3).map((k) => KIND[k] || k).join(' · ')}</span>` : null}
                ${p.deprecated ? html`<${Badge} tone="warn">deprecated<//>` : null}
                <${Button} variant="ghost" sm disabled=${busy === 'testall'}
                  onClick=${() => batchTest('provider', g.id)}>Test<//></span></div>
          </article>`; };
        const section = (title, count, blurb, tiles) => tiles.length ? html`
          <section class="pv2-sec"><div class="pv2-sechead"><h2>${title}</h2>
            <span class="ui-muted">${count}</span></div>
            <p class="ui-small ui-muted">${blurb}</p><div class="pv2-grid">${tiles}</div></section>` : null;
        return html`<div>
          <div class="pv2-legend" aria-label="Provider summary">
            <span class="pv2-leg"><b>${gs.length} / ${total}</b>Total</span>
            <span class="pv2-leg"><b>${data.conns.length}</b>Accounts</span>
            <span class="pv2-leg"><b>${models.size}</b>Models</span>
            <span class=${'pv2-leg' + (bad ? ' bad' : '')}><b>${bad}</b>Errors</span>
            ${data.stats && data.stats.allDisabled ? html`<span class="pv2-leg"><b>${data.stats.allDisabled}</b>All disabled</span>` : null}
          </div>
          ${section('API key providers', keyed.length,
            'Providers you reach with a key you paste in. Same request shape as OpenAI or Anthropic.', keyed.map(tile))}
          ${section('OAuth providers', oauth.length,
            'Providers that authorise through a browser sign-in instead of a key.', oauth.map(tile))}
          ${!gs.length && html`<${Empty} icon="dns"
            text=${data.conns.length ? 'No configured provider matches these filters — the catalog below is unaffected.'
              : 'No provider is connected yet — add one from the catalog below to start routing.'}
            action=${data.conns.length ? html`<${Button} variant="ghost" onClick=${clearF}>Clear filters<//>` : null} />`}
          ${mode === 'all' && CatalogSection()}
          ${av.length || availAll.length ? html`<section class="pv2-sec"><div class="pv2-sechead"><h2>Other known services</h2>
            <span class="ui-muted">${av.length} available${addTag ? ' with this tag' : ''}</span></div>
            <p class="ui-small ui-muted">Paid and sign-in services outside the free catalog. Pick one and paste a key — no setup drawer, no prefix to choose first. OAuth, cookie and no-key providers open their own page instead.</p>
            <div class="pv2-tagrow" role="group" aria-label="Filter available providers by tag">
              ${[['','All'],['free','Free tier'],['nokey','No key needed'],['oauth','OAuth'],['cookie','Cookie'],['aggregator','Aggregator'],['search','Search'],['vision','Vision input'],['local','Local']]
                .map(([id, label]) => { const n = id ? availAll.filter((p) => tagOf(p).includes(id)).length : availAll.length;
                  return n || !id ? html`<button type="button" class="pv2-tag" key=${id || 'all'}
                    aria-pressed=${addTag === id ? 'true' : 'false'}
                    onClick=${() => { setAddTag(addTag === id ? '' : id); setAddShow(48); }}>${label} · ${n}</button>` : null; })}
            </div>
            ${av.length ? html`<div class="pv2-grid">${av.slice(0, addShow).map((p) => {
              const direct = !p.auth || p.auth === 'apikey';
              const open = () => direct ? setDrawer({ kind:'conn', provider:p.id }) : openDetail(p.id);
              const authLabel = { apikey:'API key', oauth:'OAuth', cookie:'Cookie', none:'No key needed' }[p.auth] || '';
              return html`<article class="pv2-tile pv2-add-tile" key=${p.id} tabindex="0" role="button"
              aria-label=${(direct ? 'Add ' : 'Open ') + (p.name || p.id)}
              onClick=${open}
              onKeyDown=${(e) => { if (e.target.closest('button, a')) return; if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); open(); } }}>
              <div class="pv2-tile-top"><span class="pv2-logo"><${ProvIcon} p=${p} /></span>
                <div class="pv2-grow"><h3 title=${p.id}>${p.name || p.id}</h3>
                <span class="ui-small ui-muted">${tagsOf(p).slice(0, 3).map((k) => KIND[k] || k).join(' · ')}</span></div>
                <${Icon} name="add" /></div>
              <p class="pv2-add-desc" title=${p.freeNote || ''}>${p.freeNote || 'No free-tier note in the catalogue for this provider.'}</p>
              <div class="pv2-chips pv2-add-chips">${p.freeTier && html`<${Badge} tone="ok">free tier<//>`}
                ${p.deprecated && html`<${Badge} tone="warn">deprecated<//>`}
                ${authLabel && html`<${Badge}>${authLabel}<//>`}
                ${p.category && p.category !== 'apikey' && html`<${Badge}>${p.category}<//>`}</div>
              <div class="pv2-foot"><span class="ui-small ui-muted">${arr(p.models).length || '—'} models</span>
                <span class="ui-small">${direct ? 'Add key' : 'Open'}</span></div></article>`; })}</div>
            ${av.length > addShow && html`<div class="pv2-showmore"><${Button} variant="ghost" sm
              onClick=${() => setAddShow(addShow + 48)}>Show more<//>
              <span class="ui-small ui-muted">Showing ${Math.min(addShow, av.length)} of ${av.length} — the rest are one click away, no search needed.</span></div>`}`
            : html`<${Empty} icon="dns" text="No available provider carries this tag." />`}
          </section>` : null}
        </div>`;
      }


      function UpstreamReading({ r }) {
        const [plimit, setPlimit] = useState(25);
        const unit = r.unit || 'units';
        const alloc = num(r.allocationPerDay);
        // Anchor + local delta (#64): headline the estimated remaining,
        // which covers upstream analytics lag; upstream-only fields are
        // the anchor split underneath. Fall back to upstream-only values
        // when an older gateway sends no estimate.
        const anchorUsed = num(r.upstreamUsedToday != null ? r.upstreamUsedToday : r.usedToday);
        const lag = num(r.lagCoveredNeurons != null ? r.lagCoveredNeurons : r.localDeltaNeurons);
        const hasEst = r.estimatedRemainingToday != null;
        const used = hasEst ? num(r.estimatedUsedToday != null ? r.estimatedUsedToday : anchorUsed + lag) : anchorUsed;
        const left = hasEst ? num(r.estimatedRemainingToday) : num(r.remainingToday);
        const headRaw = r.estimatedHeadroom != null ? r.estimatedHeadroom : r.headroom;
        const head = headRaw != null ? Math.max(0, Math.min(1, num(headRaw)))
          : alloc > 0 ? Math.max(0, Math.min(1, left / alloc)) : 0;
        const fmtN = (v) => v == null || !Number.isFinite(Number(v)) ? '—'
          : Number(v).toLocaleString('en-US', { maximumFractionDigits: 1 });
        const shape = r.estRequestShape || {};
        const prices = arr(r.modelPrices).slice().sort((a, b2) =>
          (b2.estRequestsRemaining == null ? -1 : num(b2.estRequestsRemaining))
          - (a.estRequestsRemaining == null ? -1 : num(a.estRequestsRemaining)));
        const localByModel = {};
        arr(r.perModelLocalDelta).forEach((u) => { localByModel[u.model] = num(u.neurons); });
        const usage = arr(r.perModelUsage).slice().sort((a, b2) => num(b2.neurons) - num(a.neurons));
        return html`<div class="pv2-uq" key=${r.connectionId}>
          <div class="pv2-chips">
            <${Badge}>${r.connectionName || r.connectionId}<//>
            ${r.accountIdMasked && html`<${Badge}>account ${r.accountIdMasked}<//>`}
            <${Badge} tone=${r.stale ? 'warn' : 'ok'}>${r.stale ? 'stale' : 'fresh'} · fetched ${rel(r.fetchedAtMs)}<//>
            ${hasEst && html`<${Badge} tone=${r.estimatedFresh ? 'ok' : 'warn'}>estimate ${r.estimatedFresh ? 'trusted' : 'not trusted (anchor over 6h old)'}<//>`}
            ${r.resetsAtMs && html`<${Badge}>resets ${abs(r.resetsAtMs)}<//>`}
          </div>
          ${r.error && html`<div class="ui-error" role="alert">Last refresh failed: ${r.error} — showing the last good reading${hasEst && r.estimatedFresh ? '; the estimate below is still trusted while its anchor is same-day and under 6h old' : '; selection ignores stale readings'}.</div>`}
          <${ShareBar} label=${(hasEst ? 'Estimated remaining today — ' : 'Remaining today — ') + fmtN(left) + ' of ' + fmtN(alloc) + ' ' + unit}
            value=${fmtN(used) + ' used · ' + Math.round(head * 100) + '% left'} pct=${head * 100}
            tone=${head <= 0.1 ? 'err' : head <= 0.3 ? 'warn' : ''} />
          <span class="ui-small ui-muted">${hasEst
            ? html`Estimated remaining <b>${fmtN(left)} ${unit}</b> of ${fmtN(alloc)} daily allocation:
              upstream anchor ${fmtN(anchorUsed)} used${r.anchorFetchedAtMs ? ' (fetched ' + rel(r.anchorFetchedAtMs) + ')' : ''} + ${fmtN(lag)} burned through this gateway since${r.localDeltaRequests != null ? ' (' + fmtExact(num(r.localDeltaRequests)) + ' requests' + (num(r.localDeltaEstimatedRequests) > 0 ? ', ' + fmtExact(num(r.localDeltaEstimatedRequests)) + ' priced from tokens' : '') + ')' : ''}.
              Upstream analytics lag real usage, so the estimate is what selection uses.`
            : html`Used ${fmtN(used)} ${unit} today · remaining ${fmtN(left)} ${unit} of ${fmtN(alloc)} daily allocation.`}
            ${num(r.localUnpricedRequests) > 0 && html` ${fmtExact(num(r.localUnpricedRequests))} local request(s) could not be priced and are not counted — remaining may be lower.`}
            Exhaustion only lowers smart-selection headroom; it never hard-blocks dispatch.</span>
          ${r.note && html`<span class="ui-small ui-muted">${r.note}</span>`}
          ${usage.length > 0 && html`<div><h3>Per-model usage today</h3>
            <${TableWrap} label="Per-model upstream usage"><table>
              <thead><tr><th scope="col">Model</th><th scope="col" class="num">Upstream ${unit}</th>
                <th scope="col" class="num">Local since anchor</th></tr></thead>
              <tbody>${usage.map((u) => html`<tr key=${u.model}><td class="mono">${u.model}</td>
                <td class="num">${fmtN(u.neurons != null ? u.neurons : u.used)}</td>
                <td class="num">${localByModel[u.model] != null ? fmtN(localByModel[u.model]) : '—'}</td></tr>`)}</tbody>
            </table><//></div>`}
          ${prices.length > 0 && html`<div><h3>Model pricing</h3>
            <span class="ui-small ui-muted">Estimated requests remaining assumes a typical request of ${fmtExact(num(shape.inputTokens))} input + ${fmtExact(num(shape.outputTokens))} output tokens.
              Models priced in non-token units show —, never 0.</span>
            <${TableWrap} label="Upstream model pricing"><table>
              <thead><tr><th scope="col">Model</th><th scope="col" class="num">${unit} / M in</th>
                <th scope="col" class="num">${unit} / M cached in</th><th scope="col" class="num">${unit} / M out</th>
                <th scope="col" class="num">Est. ${unit} / request</th><th scope="col" class="num">Est. requests left</th></tr></thead>
              <tbody>${prices.slice(0, plimit).map((m) => html`<tr key=${m.model}>
                <td class="mono">${m.model}</td>
                <td class="num">${fmtN(m.neuronsPerMInputTokens)}</td>
                <td class="num">${fmtN(m.neuronsPerMCachedInputTokens)}</td>
                <td class="num">${fmtN(m.neuronsPerMOutputTokens)}</td>
                <td class="num">${fmtN(m.estNeuronsPerRequest)}</td>
                <td class="num">${m.estRequestsRemaining == null ? '—' : fmtExact(num(m.estRequestsRemaining))}</td></tr>`)}</tbody>
            </table><//>
            ${prices.length > plimit && html`<div><${Button} variant="ghost" sm
              onClick=${() => setPlimit(plimit + 25)}>Show more pricing (${prices.length - plimit} left)<//></div>`}
          </div>`}
        </div>`;
      }

      function Detail({ g, data: d, busy: b, act: doAct, load: reload, back, testConn: tc, batchTest: bt, openDrawer: od }) {
        const p = g.p;
        const [dq, setDq] = useState(''); const [dmode, setDmode] = useState('all');
        const [sort, setSort] = useState('priority');
        const [sel, setSel] = useState(new Set());
        const [panel, setPanel] = useState(''); // batch|proxies|reorder
        const [aview, setAview] = useState('cards'); const [apage, setApage] = useState(0);
        const [mq, setMq] = useState(''); const [mvis, setMvis] = useState('all');
        const [msort, setMsort] = useState('name'); const [mlimit, setMlimit] = useState(24);
        const [proxySel, setProxySel] = useState(null); // {list, value, note}
        const [upstream, setUpstream] = useState(null); const [uqBusy, setUqBusy] = useState(false);
        const [selMode, setSelMode] = useState(null); // {mode,effective,global}
        const [freeCat, setFreeCat] = useState(undefined); // undefined=loading, null=not in free catalog
        const [reorderLimit, setReorderLimit] = useState(50);
        useEffect(() => { let alive = true;
          api('/v1/providers/' + encodeURIComponent(g.id) + '/selection')
            .then((d) => { if (alive) setSelMode({ mode:(d && d.mode) || '',
              effective:(d && d.effective_mode) || 'smart', global:(d && d.global_mode) || 'smart' }); })
            .catch(() => api('/v1/quota/selection')
              .then((d) => { if (alive) setSelMode({ mode:((d && d.providerModes) || {})[g.id] || '',
                effective:((d && d.providerModes) || {})[g.id] || (d && d.mode) || 'smart',
                global:(d && d.mode) || 'smart' }); })
              .catch(() => { if (alive) setSelMode({ mode:'', effective:'smart', global:'smart' }); }));
          api('/v1/quota/upstream').then((d) => { if (alive) setUpstream(d || {}); })
            .catch(() => { if (alive) setUpstream({}); });
          // Structured free-tier quota (#159): the provider catalogue only
          // carries a freeNote sentence, so the numbers/reset/card facts
          // come from the free catalog. 404 = not a free-catalog provider;
          // the card simply does not render, nothing is guessed.
          api('/v1/free-catalog/providers/' + encodeURIComponent(
              g.id.replace(/^openai-compatible-/, '').replace(/^anthropic-compatible-/, '')))
            .then((d) => { if (alive) setFreeCat((d && d.provider) || null); })
            .catch(() => { if (alive) setFreeCat(null); });
          return () => { alive = false; }; }, [g.id]);
        const uqReadings = arr(upstream && upstream.readings).filter((r) =>
          r.provider === g.id || g.conns.some((c) => c.id === r.connectionId));
        const uqFetcher = arr(upstream && upstream.fetchers).find((f) => f.id === g.id);
        useEffect(() => { let alive = true;
          Promise.all([api('/v1/proxies').catch(() => null),
            api('/v1/providers/' + encodeURIComponent(g.id) + '/proxy').catch(() => null)])
            .then(([pool, cur]) => { if (!alive) return;
              const up = pool && pool.upstream;
              const upName = up && up.proxy ? (up.proxy.name || up.proxy.id) : null;
              setProxySel({ list: arr(pool && pool.proxies), value: (cur && cur.proxy_id) || '',
                pins: (pool && pool.account_assignments) || {},
                note: up && up.enabled
                  ? 'No provider proxy — requests inherit the global upstream chain' + (upName ? ' via ' + upName : '') + '.'
                  : 'No provider proxy — the global chain is off, so requests go direct.',
                inherit: up && up.enabled ? 'None — inherit global chain' + (upName ? ' (' + upName + ')' : '')
                  : 'None — inherit global (chain off — direct)' }); });
          return () => { alive = false; }; }, [g.id]);
        useEffect(() => { setApage(0); }, [dq, dmode, sort, g.id]);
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
          let ok = 0, fail = 0;
          for (const c of selConns) { try { await fn(c); ok++; } catch (e) { fail++; } }
          say(done + ': ' + ok + ' ok' + (fail ? ' · ' + fail + ' failed' : ''), !fail);
          setSel(new Set()); reload(); });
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
          return { name:w.name || '', kind:w.kind || 'window', unit:w.unit || '',
            used, limit, remaining, pct, source,
            resetsAtMs:qFinite(w.resetsAtMs || w.resetAtMs) }; };
        // One window per kind/unit per key: upstream numeric beats local
        // numeric beats percent-only, so the same quota is never shown
        // (or summed) twice under two sources.
        const quotaWindows = (c) => { const byKey = new Map();
          const add = (raw, source) => { if (!raw || typeof raw !== 'object') return;
            const w = qNorm(raw, source);
            if (w.limit == null && w.pct == null) return;
            const key = [w.name, w.kind, w.unit].join('\u0000');
            const score = (w.limit != null ? 2 : 0) + (source === 'upstream' ? 1 : 0);
            const old = byKey.get(key);
            if (!old || score > old.score) byKey.set(key, { ...w, score }); };
          arr(d.usage[c.id] && d.usage[c.id].windows).forEach((w) => add(w, 'local'));
          arr(d.acct[c.id] && d.acct[c.id].windows).forEach((w) => add(w, 'upstream'));
          const order = { 'per second':0, 'per minute':1, rolling:2, 'per hour':3,
            daily:4, weekly:5, monthly:6 };
          return [...byKey.values()].sort((a, b2) =>
            ((order[a.kind] ?? 7) - (order[b2.kind] ?? 7))
            || (a.pct ?? 101) - (b2.pct ?? 101)); };
        const qLabel = (w) => [w.kind, w.name && w.name !== w.kind ? w.name : '',
          w.unit].filter(Boolean).join(' · ');
        const qValue = (w) => w.limit != null
          ? fmtCompactN(w.remaining || 0) + ' / ' + fmtCompactN(w.limit)
            + (w.unit ? ' ' + w.unit : '') + ' left'
          : Math.round(w.pct) + '% left';
        const qBar = (pct) => pct == null ? null : html`<span class="track" aria-hidden="true">
          <span class=${'fill' + (pct <= 10 ? ' err' : pct <= 30 ? ' warn' : '')}
            style=${'display:block;width:' + Math.max(0, Math.min(100, pct)) + '%'}></span></span>`;
        const quotaSection = (c) => { const wins = quotaWindows(c);
          const a = d.acct[c.id];
          if (!wins.length && !(a && a.balance != null)) return null;
          const shown = wins.slice(0, 3);
          return html`<div class="pv2-keyquota" aria-label=${'Quota for ' + (c.name || c.id)}>
            ${shown.map((w) => html`<div key=${qLabel(w)}>
              <div class="qh"><b title=${qLabel(w) + ' · ' + w.source}>${qLabel(w)}</b>
                <span>${qValue(w)}${w.pct != null && w.limit != null
                  ? ' · ' + Math.round(w.pct) + '%' : ''}</span></div>
              ${qBar(w.pct)}</div>`)}
            ${a && a.balance != null && html`<div class="qh"><b>balance</b>
              <span>${a.currency || 'USD'} ${a.balance}</span></div>`}
            ${wins.length > shown.length && html`<span class="ui-muted"
              title=${wins.slice(3).map((w) => qLabel(w) + ' ' + qValue(w)).join(' · ')}>
              +${wins.length - shown.length} more window${wins.length - shown.length === 1 ? '' : 's'}</span>`}
          </div>`; };
        // Provider total: sum numeric windows across accounts, average
        // percent-only ones. A credential registered twice is one quota,
        // so upstream windows/balance count once per credential.
        const providerQuota = () => { const totals = new Map(); const balances = new Map();
          const seenCred = new Set(); let reporting = 0;
          g.conns.forEach((c) => { const a = d.acct[c.id];
            const cred = a && a.credential;
            const dupCred = cred && seenCred.has(cred);
            if (cred) seenCred.add(cred);
            const wins = quotaWindows(c).filter((w) => !(dupCred && w.source === 'upstream'));
            if (wins.length || (a && a.balance != null && !dupCred)) reporting++;
            wins.forEach((w) => { const key = [w.name, w.kind, w.unit].join('\u0000');
              if (!totals.has(key)) totals.set(key, { name:w.name, kind:w.kind, unit:w.unit,
                used:0, limit:0, remaining:0, numeric:0, pcts:[], accounts:0, lowest:null });
              const t = totals.get(key); t.accounts++;
              if (w.pct != null) t.lowest = t.lowest == null ? w.pct : Math.min(t.lowest, w.pct);
              if (w.limit != null) { t.numeric++; t.used += w.used || 0;
                t.limit += w.limit; t.remaining += w.remaining || 0; }
              else if (w.pct != null) t.pcts.push(w.pct); });
            if (a && a.balance != null && !dupCred) {
              const cur = a.currency || 'USD';
              balances.set(cur, (balances.get(cur) || 0) + (Number(a.balance) || 0)); } });
          return { totals:[...totals.values()], balances:[...balances.entries()], reporting }; };
        const totalQuotaSection = () => { const { totals, balances, reporting } = providerQuota();
          return html`<section class="pv2-totalquota" aria-label="Total quota">
            <h3>Total quota${reporting ? html` <span class="ui-small ui-muted">· ${reporting} of ${g.conns.length} accounts reporting</span>` : null}</h3>
            ${totals.length || balances.length ? html`<div class="pv2-totalgrid">
              ${totals.map((t) => { const pct = t.numeric
                  ? (t.limit ? t.remaining / t.limit * 100 : null)
                  : (t.pcts.length ? t.pcts.reduce((x, y) => x + y, 0) / t.pcts.length : null);
                return html`<div class="pv2-totalitem" key=${qLabel(t)}>
                  <span class="sub">${qLabel(t)}</span>
                  <span class="big">${t.numeric
                    ? fmtCompactN(t.remaining) + ' / ' + fmtCompactN(t.limit)
                      + (t.unit ? ' ' + t.unit : '') + ' left'
                    : Math.round(pct) + '% left' + (t.pcts.length > 1 ? ' avg' : '')}</span>
                  <span class="pv2-keyquota" style="border:0;padding:0">${qBar(pct)}</span>
                  <span class="sub">${t.numeric ? fmtCompactN(t.used) + ' used · ' : 'percent-only · '}${t.accounts} account${t.accounts === 1 ? '' : 's'}${t.lowest != null && t.accounts > 1 ? ' · lowest ' + Math.round(t.lowest) + '%' : ''}${t.pcts.length && t.numeric ? ' · +' + t.pcts.length + ' percent-only' : ''}</span>
                </div>`; })}
              ${balances.map(([cur, amt]) => html`<div class="pv2-totalitem" key=${cur}>
                <span class="sub">balance</span><span class="big">${cur} ${amt}</span>
                <span class="sub">summed across accounts</span></div>`)}
            </div>` : html`<span class="ui-small ui-muted">No quota reported for these accounts yet.</span>`}
          </section>`; };
        // Account pin (#237): this one account is pinned to a pool exit by
        // id — the only way a relay exit can stick to an account, since a
        // relay has no proxy URL to type. Precedence: the account's own
        // Proxy URL wins over the pin, the pin wins over the provider
        // assignment, then the global chain.
        const pinBadge = (c) => { const pid = proxySel && proxySel.pins && proxySel.pins[c.id];
          if (!pid) return null;
          const px = proxySel.list.find((x) => x.id === pid);
          const name = px ? (px.name || px.id) : pid;
          const overridden = !!cProxy(c);
          return html`<${Badge} tone=${overridden ? 'warn' : ''}
            title=${overridden
              ? 'Pinned to ' + name + ', but this account also has its own Proxy URL, which wins — the pin applies only if that URL is removed'
              : 'This account leaves through ' + name + ' (pinned pool exit). It beats the provider assignment; only a Proxy URL typed on the account itself beats the pin'}>
            pinned exit: ${name}${px && px.kind ? ' · ' + px.kind : ''}${overridden ? ' (overridden)' : ''}<//>`; };
        const firstConn = orderedConns.find((c) => c.enabled) || orderedConns[0];
        const syncProvider = () => doAct('sync', async () => {
          if (!firstConn) return;
          const r = await api('/v1/provider-connections/' + encodeURIComponent(firstConn.id) + '/sync-models', { method:'POST' });
          say(r && r.ok ? (r.synced || 0) + ' models synced' : ((r && r.detail) || 'Sync failed'), !!(r && r.ok)); reload(); });
        const randomProxy = (c) => doAct('proxy' + c.id, async () => {
          const pool = arr(proxySel && proxySel.list).filter((x) => x.enabled !== false);
          if (!pool.length) { say('No enabled proxies in the pool', false); return; }
          const px = pool[Math.floor(Math.random() * pool.length)];
          if (px.kind === 'cf_relay') {
            await api('/v1/proxies/account/' + encodeURIComponent(c.id), { method:'PUT',
              headers:{ 'content-type':'application/json' }, body: JSON.stringify({ proxy_id: px.id }) });
            if (cProxy(c)) await patchConn(c.id, { proxy_url:null });
          } else {
            await api('/v1/proxies/distribute', { method:'POST',
              headers:{ 'content-type':'application/json' },
              body: JSON.stringify({ connection_ids:[c.id], proxy_ids:[px.id] }) });
            if (proxySel.pins && proxySel.pins[c.id])
              await api('/v1/proxies/account/' + encodeURIComponent(c.id), { method:'PUT',
                headers:{ 'content-type':'application/json' }, body: JSON.stringify({ proxy_id:null }) });
          }
          say('Proxy set: ' + (px.name || px.id)); reload(); });
        const row = (c, i) => { const st = rowStatus(c, p);
          const models = cModels(c).length, synced = arr(c.syncedModels || c.synced_models).length;
          return html`<div class=${'pv2-row' + (sel.has(c.id) ? ' sel' : '') + (c.enabled ? '' : ' off')} key=${c.id}>
            <input type="checkbox" checked=${sel.has(c.id)} aria-label=${'Select ' + (c.name || c.id)}
              onChange=${() => toggleSel(c.id)} />
            <div class="pv2-row-sub" aria-label="Priority">
              <span title=${c.priority != null ? 'Priority #' + c.priority : 'List position (no priority set)'}>#${g.conns.indexOf(c) + 1}</span></div>
            <div class="pv2-row-main">
              <div class="pv2-row-name">${c.name || c.id}
                <button class="pv2-idchip" title="Copy connection ID"
                  onClick=${() => copyText(c.id, 'connection ID')}>id ${shortId(c.id)}</button>
                ${keyChip(c)}
              </div>
              <div class="pv2-chips">
                <${Badge} tone=${st.tone} dot>${st.label}<//>
                ${p.freeTier && html`<${Badge} tone="ok">free tier<//>`}
                ${cProxy(c) ? html`<${Badge} title="Proxy for this account">proxy: ${cProxy(c)}<//>`
                  : html`<${Badge}>proxy: none<//>`}
                ${pinBadge(c)}
                ${c.last_error && html`<${Badge} tone="err">last error<//>`}
              </div>
              ${quotaSection(c)}
              ${c.last_error && html`<div class="pv2-err" title=${c.last_error}>${String(c.last_error).slice(0, 140)}</div>`}
              ${cBase(c) && html`<div class="pv2-row-sub"><span class="ui-mono">${cBase(c)}</span></div>`}
            </div>
            <div class="pv2-acts">
              <${Button} variant="ghost" sm disabled=${b === 'test' + c.id}
                onClick=${() => tc(c, true)}>Test message<//>
              <${Button} variant="ghost" sm disabled=${b === 'test' + c.id}
                onClick=${() => tc(c, false)}>Retest<//>
              <label class="pv2-check"><input type="checkbox" role="switch" checked=${!!c.enabled}
                aria-label=${(c.enabled ? 'Disable ' : 'Enable ') + (c.name || c.id)}
                onChange=${(e) => doAct('toggle', async () => {
                  await patchConn(c.id, { enabled: e.currentTarget.checked });
                  say(e.currentTarget.checked ? 'Account enabled' : 'Account disabled'); reload(); })} /></label>
              ${firstConn && c.id === firstConn.id && html`<${IconButton} icon="sync" title=${b === 'sync' ? 'Syncing models…' : 'Sync models'} disabled=${b === 'sync'} onClick=${syncProvider} />`}
              <${IconButton} icon="edit" title="Edit connection" onClick=${() => od({ kind:'conn', conn:c })} />
              <${IconButton} icon="lan" title="Set random proxy from pool" disabled=${b === 'proxy' + c.id} onClick=${() => randomProxy(c)} />
              <${IconButton} icon="delete" title="Delete connection" onClick=${(e) => {
                if (!window.uiArmConfirm(e.currentTarget)) return;
                doAct('del', async () => { await api('/v1/provider-connections/' + encodeURIComponent(c.id), { method:'DELETE' });
                  say('Connection deleted'); reload(); }); }} />
            </div>
          </div>`; };
        const acctCard = (c) => { const st = rowStatus(c, p);
          const models2 = cModels(c).length + arr(c.syncedModels || c.synced_models).length;
          return html`<article class=${'pv2-acct' + (sel.has(c.id) ? ' sel' : '') + (c.enabled ? '' : ' off')} key=${c.id}>
            <div class="pv2-acct-top">
              <input type="checkbox" checked=${sel.has(c.id)} aria-label=${'Select ' + (c.name || c.id)}
                onChange=${() => toggleSel(c.id)} />
              <div class="pv2-grow pv2-row-main">
                <div class="pv2-row-name">${c.name || c.id}
                  <button class="pv2-idchip" title="Copy connection ID"
                    onClick=${() => copyText(c.id, 'connection ID')}>id ${shortId(c.id)}</button></div>
                ${keyChip(c)}
              </div>
              <${Badge} tone=${st.tone} dot>${st.label}<//>
            </div>
            <div class="pv2-chips">
              <${Badge} title=${c.priority != null ? 'Priority #' + c.priority : 'List position (no priority set)'}>#${g.conns.indexOf(c) + 1}<//>
              ${cProxy(c) ? html`<${Badge} title="Proxy for this account">proxy: ${cProxy(c)}<//>` : html`<${Badge}>proxy: none<//>`}
              ${pinBadge(c)}
              ${p.freeTier && html`<${Badge} tone="ok">free tier<//>`}</div>
            ${quotaSection(c)}
            ${c.last_error && html`<div class="pv2-err" title=${c.last_error}>${String(c.last_error).slice(0, 120)}</div>`}
            <div class="pv2-acts">
              <${Button} variant="ghost" sm disabled=${b === 'test' + c.id} onClick=${() => tc(c, true)}>Test message<//>
              <${Button} variant="ghost" sm disabled=${b === 'test' + c.id} onClick=${() => tc(c, false)}>Retest<//>
              <label class="pv2-check"><input type="checkbox" role="switch" checked=${!!c.enabled}
                aria-label=${(c.enabled ? 'Disable ' : 'Enable ') + (c.name || c.id)}
                onChange=${(e) => doAct('toggle', async () => {
                  await patchConn(c.id, { enabled: e.currentTarget.checked }); reload(); })} /></label>
              ${firstConn && c.id === firstConn.id && html`<${IconButton} icon="sync" title=${b === 'sync' ? 'Syncing models…' : 'Sync models'} disabled=${b === 'sync'} onClick=${syncProvider} />`}
              <${IconButton} icon="edit" title="Edit connection" onClick=${() => od({ kind:'conn', conn:c })} />
              <${IconButton} icon="lan" title="Set random proxy from pool" disabled=${b === 'proxy' + c.id} onClick=${() => randomProxy(c)} />
              <${IconButton} icon="delete" title="Delete connection" onClick=${(e) => {
                if (!window.uiArmConfirm(e.currentTarget)) return;
                doAct('del', async () => { await api('/v1/provider-connections/' + encodeURIComponent(c.id), { method:'DELETE' });
                  say('Connection deleted'); reload(); }); }} />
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
        const hiddenOn = (m) => g.conns.filter((c) =>
          arr(c.hiddenModels || c.hidden_models).includes(m)).length;
        const fmtCtx2 = (n) => n >= 1000000 ? (n / 1000000).toFixed(n % 1000000 ? 1 : 0) + 'M'
          : n >= 1000 ? Math.round(n / 1000) + 'K' : String(n || '—');
        let modelRows = Array.from(modelNames).map((m) => {
          const meta2 = metaBy.get(m) || {};
          const hidden = g.conns.length > 0 && hiddenOn(m) === g.conns.length;
          return { m, meta:meta2, hidden, hiddenCount:hiddenOn(m),
            ctx:num(meta2.contextWindow || meta2.contextLength) }; });
        modelRows = modelRows.filter((r) =>
          (mvis === 'all' || (mvis === 'visible') !== r.hidden)
          && (!mq || r.m.toLowerCase().includes(mq.toLowerCase())));
        modelRows.sort((a, b2) => msort === 'context' ? b2.ctx - a.ctx : a.m.localeCompare(b2.m));
        const setModelHidden = (m, hide) => doAct('mhide', async () => {
          const targets = g.conns.filter((c) =>
            arr(c.hiddenModels || c.hidden_models).includes(m) !== hide);
          if (targets.length > 20 && !await window.uiConfirmDialog((hide ? 'Hide ' : 'Show ') + m,
            (hide ? 'Hide ' : 'Show ') + m + ' on ' + targets.length + ' accounts?', hide ? 'Hide' : 'Show')) return;
          const r = await batchVisibility(hide ? 'hide' : 'show', [m], { provider:g.id });
          say((hide ? 'Hidden ' : 'Shown ') + m + ' on ' + r.connections_updated
            + '/' + r.connections_matched + ' account(s)'); reload(); });
        const testModel = (m) => doAct('mtest', async () => {
          const c = g.conns.find((x) => x.enabled) || g.conns[0];
          if (!c) { say('No account to test with', false); return; }
          const v = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/test',
            { method:'POST', headers:{ 'content-type':'application/json' },
              body: JSON.stringify({ model:m }) });
          say(v && v.ok ? 'ok · ' + (v.latency_ms || 0) + 'ms · ' + m
            : ((v && v.detail) || 'Test failed'), !!(v && v.ok)); });
        const website = typeof safeHttpUrl === 'function' ? safeHttpUrl(p.website) : null;
        return html`<div class="pv2-stack">
          <div><${Button} variant="ghost" sm icon="arrow_back" onClick=${back}>All providers<//></div>
          <div class="pv2-tile-top"><span class="pv2-logo"><${ProvIcon} p=${p} /></span>
            <div class="pv2-grow"><h2 style="margin:0">${p.name || g.id}</h2>
              <span class="ui-small ui-muted">${g.conns.length} connection${g.conns.length === 1 ? '' : 's'}
              ${g.st.ok ? ' · ' + g.st.ok + ' connected' : ''}${g.st.err ? ' · ' + g.st.err + ' error' : ''}
              ${g.st.off ? ' · ' + g.st.off + ' disabled' : ''}</span></div>
            <${Button} variant="ghost" icon="play_arrow" disabled=${b === 'testall'}
              onClick=${() => bt('provider', g.id)}>Test all<//>
            <${Button} variant="primary" icon="add"
              onClick=${() => od({ kind:'conn', provider:g.id })}>Add account<//></div>
          ${totalQuotaSection()}
          <${Card} title="Details" actions=${html`<${Button} variant="ghost" sm icon="edit"
              onClick=${() => od({ kind:'provider', provider:g.id, edit:true })}>Edit provider<//>`}>
            <dl class="pv2-facts">
              <dt>Provider ID</dt><dd class="ui-mono">${g.id}</dd>
              <dt>Model prefix</dt><dd><span class="ui-mono">${prefixOf(g.id)}/</span>
                <span class="ui-small ui-muted">— callers ask for
                <span class="ui-mono">${gatewayId(g.id, models[0] || 'model-name')}</span>
                to get this provider's copy, even if another provider has the same model.
                Aggregator models keep their own inner prefix, e.g.
                <span class="ui-mono">${prefixOf(g.id)}/GLM/glm-4.7-flash</span>.</span></dd>
              <dt>Protocol</dt><dd>${protocolOf(g.id)}</dd>
              <dt>Capabilities</dt><dd>${tagsOf(p).map((k) => KIND[k] || k).join(' · ') || '—'}</dd>
              <dt>Base URL</dt><dd>${p.baseUrl ? html`<span class="ui-mono">${p.baseUrl}</span>`
                : html`<span class="ui-small ui-muted">Not reported by the catalogue. If this provider has a built-in endpoint the gateway uses it; otherwise set a base URL override on the account.</span>`}</dd>
              <dt>Models</dt><dd>${models.length}</dd>
              ${p.auth && html`<dt>Auth</dt><dd>${p.auth}</dd>`}
              ${website && html`<dt>Website</dt><dd><a href=${website} target="_blank" rel="noreferrer">${website}</a></dd>`}
              ${p.freeNote && html`<dt>Free tier</dt><dd>${p.freeNote}</dd>`}
              ${p.risk && html`<dt>Usage caveat</dt><dd>${p.risk}</dd>`}
              ${p.deprecated && html`<dt>Deprecated</dt><dd>Catalogue marks this provider deprecated.</dd>`}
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
                  ${q.sharedPool && html`<${Badge}>shared pool — models share one budget<//>`}
                  ${q.uncertain && html`<${Badge} tone="warn">quota uncertain<//>`}
                  ${arr(freeCat.tags).filter((t) => t.indexOf('tos:') !== 0 && !arr(freeCat.categories).includes(t)).slice(0, 8)
                    .map((t) => html`<${Badge} key=${t}>${t}<//>`)}
                </div>
                ${freeCat.description && html`<p class="ui-small ui-muted" style="margin:0">${freeCat.description}</p>`}
                ${rows.length ? html`<dl class="pv2-facts">${rows.map(([k, v]) => html`<dt>${k}</dt><dd>${v}</dd>`)}</dl>`
                  : html`<p class="ui-small ui-muted" style="margin:0">No numeric quota is published for this provider${q.unknownReason ? ' — ' + q.unknownReason : ''}. “Free tier” here is the catalogue claim, not a measured allowance.</p>`}
                ${capRows.length ? html`<dl class="pv2-facts">${capRows.map(([k, v]) => html`<dt>${k}</dt><dd>${v}</dd>`)}</dl>` : null}
                <dl class="pv2-facts">
                  <dt>Endpoint</dt><dd>${freeCat.resolvedBaseUrl
                    ? html`<span class="ui-mono">${freeCat.resolvedBaseUrl}</span>
                        <span class="ui-small ui-muted"> (${freeCat.resolvedBaseUrlSource || 'catalogue'})</span>`
                    : html`<span class="ui-small ui-muted">Not catalogued${freeCat.baseUrlUnknownReason ? ' — ' + freeCat.baseUrlUnknownReason : ''}. Set a base URL override on the account if requests cannot resolve.</span>`}</dd>
                </dl>
                <span class="ui-small ui-muted">Largest stated single-model/shared-pool budget per dimension, never summed across models. Unknown stays unknown — an absent number is unpublished, not zero.</span>
              </div><//>`; })()}
          <${Card} title="Routing">
            <div class="pv2-route-grid">
              <div class="pv2-route-card">
                <h3>Which account serves a request</h3>
                <span class="pv2-actual">Actual now: <b>${selMode
                  ? selMode.effective + (selMode.mode ? ' (this provider)' : ' (gateway default, inherited)')
                  : 'reading…'}</b></span>
                <${Field} id="pv2-strategy" label="Account strategy for this provider"
                  help="Inherit uses the gateway-wide mode from Settings. Choosing a mode here overrides it for this provider only and saves immediately. Combo step pins still win.">
                  <select class="ui-select" id="pv2-strategy" aria-label="Account strategy for this provider"
                    disabled=${!selMode || b === 'selection'} value=${selMode ? selMode.mode : ''}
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
                    <option value="">Inherit gateway default${selMode ? ' — currently ' + selMode.global : ''}</option>
                    <option value="smart">Smart — cache affinity + quota headroom + load</option>
                    <option value="headroom">Headroom — most quota left first</option>
                    <option value="round-robin">Round-robin — rotate accounts in order</option>
                  </select><//>
                <span class="ui-small ui-muted">Smart keeps a conversation on one account so its prompt cache stays warm; new conversations spread by quota headroom. Cooling or out-of-quota accounts are skipped, and a refused key retries on a sibling account.</span>
              </div>
              <div class="pv2-route-card">
                <h3>Where requests leave from</h3>
                <span class="pv2-actual">Actual now: <b>${!proxySel ? 'reading…'
                  : proxySel.value ? ((proxySel.list.find((x) => x.id === proxySel.value) || {}).name || proxySel.value)
                  : proxySel.inherit.replace('None — ', '')}</b></span>
                <${Field} id="pv2-egress" label="Egress proxy for this provider"
                  help="Requests leave through this pool entry, or inherit the global upstream chain. Manage the pool and chain on the Proxies page.">
                  <select class="ui-select" id="pv2-egress" disabled=${!proxySel}
                    value=${proxySel ? proxySel.value : ''}
                    onChange=${(e) => { const v = e.currentTarget.value;
                      doAct('proxy', async () => {
                        await api('/v1/providers/' + encodeURIComponent(g.id) + '/proxy',
                          { method:'PUT', headers:{ 'content-type':'application/json' },
                            body: JSON.stringify({ proxy_id: v || null }) });
                        say(v ? 'Proxy assigned' : 'Proxy cleared'); reload(); }); }}>
                    <option value="">${proxySel ? proxySel.inherit : 'Reading the pool…'}</option>
                    ${proxySel && proxySel.list.map((x) => html`<option value=${x.id} disabled=${x.enabled === false}>
                      ${x.name || x.id} · ${x.kind}${x.enabled === false ? ' (disabled)' : ''}</option>`)}
                  </select><//>
                ${proxySel && !proxySel.value && html`<span class="ui-small ui-muted" role="status">${proxySel.note}</span>`}
              </div>
            </div><//>
          ${(uqReadings.length > 0 || uqFetcher) && html`<${Card} title="Upstream quota"
            actions=${html`<${Button} variant="ghost" sm icon="sync" disabled=${uqBusy}
              onClick=${async () => { setUqBusy(true);
                try { const d = await api('/v1/quota/upstream/refresh', { method:'POST' });
                  setUpstream(d || {}); say('Upstream quota refreshed'); }
                catch (e) { say((e && e.message) || 'Refresh failed', false); }
                setUqBusy(false); }}>Refresh<//>`}>
            ${uqReadings.length ? uqReadings.map((r) => html`<${UpstreamReading} r=${r} key=${r.connectionId} />`)
              : html`<div class="pv2-stack">
                  <span class="ui-small ui-muted">No upstream reading yet for this provider. Readings refresh
                    in the background every 15 minutes and on demand.</span>
                  ${uqFetcher.requiredPermissions && html`<span class="ui-small">Token needs: ${uqFetcher.requiredPermissions}.
                    A token that can run models but lacks analytics permission cannot read remaining quota.</span>`}
                </div>`}
          <//>`}
          <${Card} title=${'Connections ' + g.conns.length} flush
            actions=${html`<span class="pv2-bulk">
              <${Button} variant="ghost" sm icon="lan" onClick=${() => setPanel(panel === 'proxies' ? '' : 'proxies')}>Distribute proxies<//>
              <${Button} variant="ghost" sm icon="link_off" disabled=${!selConns.some((c) => cProxy(c))}
                onClick=${() => bulk('rmproxy', (c) => patchConn(c.id, { proxy_url:null }), 'Proxies removed')}>Remove account proxies<//>
              <${Button} variant="ghost" sm icon="play_arrow" disabled=${b === 'testall'}
                onClick=${() => bt('provider', g.id)}>Test all<//>
              <${Button} variant="ghost" sm icon="swap_vert"
                onClick=${() => setPanel(panel === 'reorder' ? '' : 'reorder')}>Reorder<//>
              <${Button} variant="primary" sm icon="add"
                onClick=${() => od({ kind:'conn', provider:g.id })}>Add account<//></span>`}>
            <div style="padding:var(--sp-3) var(--sp-4);display:grid;gap:var(--sp-3)">
              <${Toolbar} label="Connection filters" wrap>
                <label class="pv2-check"><input type="checkbox"
                  checked=${pageConns.length > 0 && pageConns.every((c) => sel.has(c.id))}
                  aria-label="Select all visible connections"
                  onChange=${(e) => setSel(e.currentTarget.checked ? new Set(pageConns.map((c) => c.id)) : new Set())} />
                  ${sel.size ? sel.size + ' selected' : conns.length + ' of ' + g.conns.length + ' accounts'}</label>
                <div class="pv2-search"><${Search} label="Search accounts" placeholder="Search accounts…"
                  value=${dq} onInput=${setDq} /></div>
                <${Segmented} label="Account state" value=${dmode} onChange=${setDmode}
                  options=${[{ value:'all', label:'All' }, { value:'ok', label:'Active' },
                    { value:'err', label:'Error' }, { value:'off', label:'Disabled' },
                    { value:'auth', label:'Auth rejected' },
                    { value:'credits', label:'Credits exhausted' }]} />
                <select class="ui-select" aria-label="Sort connections" value=${sort}
                  onChange=${(e) => setSort(e.currentTarget.value)} style="width:auto">
                  <option value="priority">Priority</option><option value="name">Name</option>
                  <option value="sync">Last sync</option></select>
                <${Segmented} label="Account layout" value=${aview} onChange=${setAview}
                  options=${[{ value:'cards', label:'Cards' }, { value:'list', label:'List' }]} />
              <//>
              ${sel.size > 0 && html`<div class="pv2-bulk" role="toolbar" aria-label="Bulk actions">
                <span class="ui-small">${sel.size} selected</span>
                <${Button} variant="ghost" sm onClick=${() => bulk('btest', async (c) => {
                  const v = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/test',
                    { method:'POST', headers:{ 'content-type':'application/json' } });
                  if (!v || !v.ok) throw new Error((v && v.detail) || 'failed'); }, 'Tested')}>Test selected<//>
                <${Button} variant="ghost" sm onClick=${() => bulk('ben', (c) => patchConn(c.id, { enabled:true }), 'Enabled')}>Enable<//>
                <${Button} variant="ghost" sm onClick=${() => bulk('bdis', (c) => patchConn(c.id, { enabled:false }), 'Disabled')}>Disable<//>
                <${Button} variant="ghost" sm disabled=${b === 'sync'} onClick=${syncProvider}>${b === 'sync' ? 'Syncing…' : 'Sync models'}<//>
                <${Button} variant="ghost" sm onClick=${(e) => {
                  if (!window.uiArmConfirm(e.currentTarget)) return;
                  bulk('bdel', (c) => api('/v1/provider-connections/' + encodeURIComponent(c.id), { method:'DELETE' }), 'Deleted'); }}>Delete<//>
                <${Button} variant="ghost" sm onClick=${() => setSel(new Set())}>Clear<//>
              </div>`}
              <span class="ui-small ui-muted">Smart selection picks an account per request (cache affinity, quota headroom, load); cooling or out-of-quota accounts are skipped. Priority (Reorder) is a bounded preference between near-equal accounts, not strict failover. Add many accounts at once from Add account → Bulk Add.</span>
              ${panel === 'proxies' && html`<${Distribute} g=${g} reload=${reload} />`}
              ${panel === 'reorder' && html`<div class="pv2-tip" role="status">
                <div>Priority order for this provider — #1 is preferred when accounts are otherwise
                near-equal. Cooling, out-of-quota and auth-rejected accounts are still skipped, and a
                warm cache can still win. Saved immediately.</div>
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
              <${Button} variant="ghost" sm icon="visibility" disabled=${!g.conns.length || !modelNames.size}
                onClick=${() => doAct('showall', async () => {
                  const r = await batchVisibility('show', Array.from(modelNames), { provider:g.id });
                  say('All models shown on ' + r.connections_matched + ' account(s) · '
                    + r.entries_changed + ' entries changed');
                  reload(); })}>Show all<//>
              <${Button} variant="ghost" sm icon="visibility_off" disabled=${!g.conns.length || !modelNames.size}
                onClick=${() => { const names = Array.from(modelNames);
                  doAct('hideall', async () => {
                    const r = await batchVisibility('hide', names, { provider:g.id });
                    say('All models hidden on ' + r.connections_matched + ' account(s) · '
                      + r.entries_changed + ' entries changed — they leave /v1/models and routing',
                      true, 'Undo', () => doAct('showall', async () => {
                        await batchVisibility('show', names, { provider:g.id });
                        say('Models shown again'); reload(); }));
                    reload(); }); }}>Hide all<//>
              <${Button} variant="ghost" sm icon="sync" disabled=${!g.conns.length || b === 'sync'}
              onClick=${syncProvider}>${b === 'sync' ? 'Syncing…' : 'Sync'}<//></span>`}>
            <div class="pv2-stack">
              <${Toolbar} label="Model filters" wrap>
                <div class="pv2-search"><${Search} label="Filter models" placeholder="Filter models…"
                  value=${mq} onInput=${setMq} /></div>
                <${Segmented} label="Model visibility" value=${mvis} onChange=${setMvis}
                  options=${[{ value:'all', label:'All' }, { value:'visible', label:'Visible' },
                    { value:'hidden', label:'Hidden' }]} />
                <select class="ui-select" aria-label="Sort models" value=${msort} style="width:auto"
                  onChange=${(e) => setMsort(e.currentTarget.value)}>
                  <option value="name">Name</option><option value="context">Context</option></select>
                <span class="ui-small ui-muted">${modelRows.length} shown ·
                  hidden models leave <span class="ui-mono">/v1/models</span> and routing</span>
              <//>
            ${modelRows.length ? html`<div class="pv2-mgrid">${modelRows.slice(0, mlimit).map((r) => {
              const tags = window.modelTags ? window.modelTags(r.meta, r.m) : [];
              return html`<article key=${r.m} class=${'pv2-mcard' + (r.hidden ? ' is-hidden' : '')}>
                <div class="pv2-mcard-top">
                  <span class="ui-mono pv2-mname" title=${'Gateway id: ' + gatewayId(g.id, r.m)}>${gatewayId(g.id, r.m)}</span>
                  <${Badge} tone=${r.hidden ? '' : 'ok'} dot=${!r.hidden}>
                    ${r.hidden ? 'hidden' : r.hiddenCount ? 'hidden on ' + r.hiddenCount : 'visible'}<//>
                </div>
                <div class="pv2-chips">
                  <${Badge} tone=${p.freeTier || r.meta.free ? 'ok' : ''}>${p.freeTier || r.meta.free ? 'free' : 'unknown'}<//>
                  ${tags.map((t) => html`<${Badge} key=${t.label}>${t.label}${t.inferred ? ' (inferred)' : ''}<//>`)}
                  ${r.ctx ? html`<${Badge} title="Context window">ctx ${fmtCtx2(r.ctx)}<//>` : null}
                  ${num(r.meta.maxOutputTokens) ? html`<${Badge} title="Max output tokens">out ${fmtCtx2(num(r.meta.maxOutputTokens))}<//>` : null}
                  ${r.meta.supportsReasoning ? html`<${Badge}>thinking<//>` : null}
                </div>
                <div class="pv2-acts">
                  <${IconButton} icon="play_arrow" title="Test this model" onClick=${() => testModel(r.m)} />
                  <${IconButton} icon=${r.hidden ? 'visibility' : 'visibility_off'}
                    title=${r.hidden ? 'Show on all accounts' : 'Hide on all accounts'}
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
                text=${modelNames.size ? 'No model matches this filter.' : 'No models synced yet — run Sync to pull the catalogue.'} />`}
            </div>
          <//>
        </div>`;
      }

      function BatchAdd({ provider, reload }) {
        const [keys, setKeys] = useState(''); const [prefix, setPrefix] = useState('acct');
        const [out, setOut] = useState(null); const [busy2, setBusy2] = useState(false);
        const go = async () => {
          const list = keys.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
          if (!list.length) { setOut({ text:'Paste at least one key.', errs:[] }); return; }
          setBusy2(true);
          try {
            const res = await api('/v1/provider-connections/import', { method:'POST',
              headers:{ 'content-type':'application/json' },
              body: JSON.stringify({ connections: list.map((k, i) =>
                ({ provider, name:(prefix.trim() || 'acct') + ' ' + (i + 1), api_key:k })) }) });
            const errs = arr(res && res.errors);
            setOut({ text: num(res && res.imported) + ' added' + (errs.length ? ' · ' + errs.length + ' rejected' : ''), errs });
            if (num(res && res.imported)) reload();
          } catch (e) { setOut({ text:(e && e.message) || 'Import failed', errs:[] }); }
          setBusy2(false); };
        return html`<div class="pv2-stack">
          <${Field} id="pv2-batch-keys" label="Batch add accounts — one API key per line">
            <textarea class="ui-textarea" id="pv2-batch-keys" rows="4" spellcheck="false"
              placeholder=${'sk-aaa…\nsk-bbb…'} value=${keys}
              onInput=${(e) => setKeys(e.currentTarget.value)} /><//>
          <div class="pv2-bulk"><label class="ui-small ui-muted" for="pv2-batch-prefix">Account name prefix — labels become “prefix 1”, “prefix 2”, …</label><input class="ui-input" id="pv2-batch-prefix" aria-label="Account name prefix" value=${prefix}
              onInput=${(e) => setPrefix(e.currentTarget.value)} style="width:160px" />
            <${Button} variant="primary" sm disabled=${busy2} onClick=${go}>Add accounts<//></div>
          ${out && html`<div class="ui-small" role="status">${out.text}
            ${out.errs.length ? html`<ul>${out.errs.map((e) => html`<li key=${e.index}>
              Entry ${num(e.index) + 1} (index ${e.index}): ${e.error || e.message || 'rejected'}</li>`)}</ul>` : null}
          </div>`}
        </div>`;
      }

      function Distribute({ g, reload }) {
        // Pool mode is disabled fail-closed: GET /v1/proxies only ever
        // returns masked URLs (host and credentials hidden), so writing
        // one onto an account would store an undialable address while
        // reporting success. It stays off until the gateway can
        // distribute by pool id server-side. Manual URLs are the
        // operator's own text, so they still work.
        const [rotate, setRotate] = useState(true);
        const [list, setList] = useState(''); const [out, setOut] = useState(''); const [busy2, setBusy2] = useState(false);
        const targets = g.conns.filter((c) => c.enabled);
        const manualCount = list.split(/[\s,]+/).map((s) => s.trim()).filter(Boolean).length;
        const preview = manualCount && targets.length
          ? (rotate
            ? targets.length + ' enabled account(s) \u00f7 ' + manualCount + ' prox' + (manualCount === 1 ? 'y' : 'ies')
              + ' \u2014 round-robin: each proxy carries '
              + (Math.floor(targets.length / manualCount) === Math.ceil(targets.length / manualCount)
                ? Math.ceil(targets.length / manualCount)
                : Math.floor(targets.length / manualCount) + '\u2013' + Math.ceil(targets.length / manualCount))
              + ' account(s)' + (targets.length > manualCount
                ? ' (more accounts than proxies is fine \u2014 proxies repeat)' : '')
            : 'All ' + targets.length + ' enabled account(s) share the first of ' + manualCount + ' prox'
              + (manualCount === 1 ? 'y' : 'ies'))
          : null;
        const go = async () => {
          if (!targets.length) { setOut('No enabled accounts on this provider.'); return; }
          const urls = list.split(/[\s,]+/).map((s) => s.trim()).filter(Boolean);
          if (!urls.length) { setOut('Paste at least one proxy URL.'); return; }
          if (urls.some((u) => u.includes('***') || u.includes('<unparsable-proxy>'))) {
            setOut('One of those URLs is masked (it contains ***), so it cannot be dialled. '
              + 'Paste the full proxy URL instead \u2014 nothing was changed.'); return; }
          setBusy2(true); let ok = 0, fail = 0;
          for (let i = 0; i < targets.length; i++) {
            try { await patchConn(targets[i].id, { proxy_url: rotate ? urls[i % urls.length] : urls[0] }); ok++; }
            catch (e) { fail++; }
            setOut('Applying\u2026 ' + (i + 1) + '/' + targets.length); }
          setOut(ok + ' accounts updated' + (fail ? ' \u00b7 ' + fail + ' failed' : '')
            + ' \u00b7 sticky per account until redistributed \u2014 not per-request rotation');
          setBusy2(false); reload(); };
        return html`<div class="pv2-stack">
          <label class="pv2-check"><input type="checkbox" checked=${false} disabled
            aria-describedby="pv2-pool-off" />Use the proxy pool</label>
          <span class="ui-small ui-muted" id="pv2-pool-off">Pool distribute is off for now: the gateway
            only shows masked pool addresses here, and writing a masked address onto an account would
            break its requests. Paste full proxy URLs below instead \u2014 one per line. Pool entries
            themselves are unchanged and still work where a pool proxy is picked by name.</span>
          <textarea class="ui-textarea" rows="3" spellcheck="false"
            aria-label="Proxy URLs" placeholder=${'socks5://host:1080\nhttp://user:pass@host:8080'}
            value=${list} onInput=${(e) => setList(e.currentTarget.value)} />
          <div class="pv2-bulk">
            <label class="pv2-check"><input type="checkbox" checked=${rotate}
              onChange=${(e) => setRotate(e.currentTarget.checked)} />
              Round-robin across proxies (otherwise the same proxy for all)</label>
            <${Button} variant="ghost" sm disabled=${busy2 || !manualCount || !targets.length} onClick=${go}>Distribute<//></div>
          ${preview && html`<span class="ui-small" role="status">${preview}</span>`}
          <span class="ui-small ui-muted">Each enabled account keeps its assigned proxy for every request
            until you redistribute or edit it \u2014 assignment is sticky, not rotated per request.
            Disabled accounts are left untouched.</span>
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
          ? existing.conns.find((c) => !c.enabled && !c.hasKey && cBase(c)) : null;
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
        const prefixTargetOf = () => isEdit ? dr.provider : (source === 'known' ? provider : customId);
        const savePrefix = async () => {
          if (prefixInput === null) return;
          if (!isEdit && source !== 'known' && !slugify(name)) return;
          const next = prefixInput.trim();
          if (next === prefixOf(prefixTargetOf())) return;
          await api('/v1/provider-prefixes', { method:'PUT',
            headers:{ 'content-type':'application/json' },
            body: JSON.stringify({ provider:prefixTargetOf(), prefix: next || null }) });
          await load();
        };
        // Short slug id only — protocol travels as custom_kind, no
        // openai-compatible- family prefix in the id or model prefix.
        const customId = slugify(name) || 'my-gateway';
        const save = () => act('save-provider', async () => {
          if (source === 'known' && isEdit) {
            // Known-service edit patches nothing: catalogue providers have
            // no provider-level base/models to save, and rewriting every
            // account from the first would destroy per-account overrides.
            setDrawer(null); openDetail(provider); return;
          }
          if (source === 'known' && !isEdit) {
            // Known services already exist in the catalogue: adding the
            // provider just opens it. Keys are accounts, added in detail.
            setDrawer(null); openDetail(provider); return;
          }
          if (!base.trim()) throw new Error('a base URL is required for a custom provider');
          const modelList = models.split(/[,\n]/).map((x) => x.trim()).filter(Boolean);
          if (isEdit) {
            if (!existing || !existing.conns.length) throw new Error('no account record to update yet — add an account first');
            const origBase = seedConn ? cBase(seedConn) : '';
            const origModels = seedConn ? cModels(seedConn).join('\n') : '';
            // With a setup record it alone carries provider-level
            // base/models. Without one, every account still matching
            // the seeded value follows the edit — models used to be
            // dropped silently in that case while the toast claimed
            // success. Accounts that diverged keep their override.
            const targets = setupConn ? [setupConn] : existing.conns;
            let updated = 0;
            for (const c of targets) {
              const patch = {};
              if (base.trim() !== origBase && cBase(c) === origBase) patch.baseUrl = base.trim();
              if (modelList.join('\n') !== origModels
                  && cModels(c).join('\n') === origModels) patch.models = modelList;
              if (Object.keys(patch).length) { await patchConn(c.id, patch); updated++; }
            }
            say(updated
              ? 'Provider saved — updated ' + updated + ' setup/account record(s); per-account overrides untouched'
              : 'Nothing changed');
            setDrawer(null); load(); return;
          }
          if (!slugify(name)) throw new Error('a custom provider name is required');
          // Backend has no provider entity yet: a disabled,
          // keyless setup record holds the custom provider until accounts
          // with keys are added in its detail page.
          await api('/v1/provider-connections', { method:'POST',
            headers:{ 'content-type':'application/json' },
            body: JSON.stringify({ id:'conn-' + Math.random().toString(36).slice(2, 10),
              provider:customId, custom_kind:protocol,
              name:(name.trim() || slugify(name)) + ' (provider setup — add an account)',
              models:modelList, enabled:false, base_url:base.trim() }) });
          say('Custom provider created — add an account with a key to use it');
          setDrawer(null); await load(); openDetail(customId);
        });
        return html`<${Drawer} open title=${isEdit ? 'Edit provider' : 'Add provider'}
          onClose=${() => setDrawer(null)}
          footer=${html`<${Button} variant="ghost" onClick=${() => setDrawer(null)}>Cancel<//>
            <${Button} variant="primary" disabled=${busy === 'save-provider'}
              onClick=${async () => { try { await savePrefix(); } catch (e) { say((e && e.message) || 'Prefix save failed', false); return; } save(); }}>
              ${isEdit ? 'Save provider' : source === 'known' ? 'Open provider' : 'Create custom provider'}<//>`}>
          <div class="pv2-stack">
            <span class="ui-small ui-muted">A provider is the service. API keys belong to accounts inside the provider — no key is asked for here; add accounts from the provider page.</span>
            ${!isEdit && html`<${Segmented} label="Provider source" value=${source} onChange=${setSource}
              options=${[{ value:'known', label:'Known service' }, { value:'custom', label:'Custom provider' }]} />`}
            ${source === 'known' ? html`<div class="pv2-stack">
              <${Field} id="pv2-p-prov" label="Service (provider)"
                help="A known service from the catalogue. Opening it creates nothing and asks for no key.">
                <select class="ui-select" id="pv2-p-prov" disabled=${isEdit} value=${provider}
                  onChange=${(e) => setProvider(e.currentTarget.value)}>
                  ${data.catalog.slice().sort((a, b) => String(a.name).localeCompare(String(b.name)))
                    .map((p) => html`<option value=${p.id}>${p.name}${p.deprecated ? ' (deprecated)' : ''}</option>`)}
                </select><//>
              <dl class="pv2-facts">
                <dt>Protocol</dt><dd>${protocolOf(provider)}</dd>
                <dt>Provider ID</dt><dd class="ui-mono">${provider}</dd>
                <dt>Model prefix</dt><dd class="ui-mono">${prefixOf(provider)}/</dd>
                <dt>Accounts</dt><dd>${(groups.find((g) => g.id === provider) || { conns:[] }).conns.length} — keys are added as accounts in the provider page</dd>
              </dl>
            </div>` : html`<div class="pv2-stack">
              <${Field} id="pv2-p-name" label="Custom provider name"
                help=${'Your name for this service. Gateway id: ' + customId + ' — model ids will start with it.'}>
                <input class="ui-input" id="pv2-p-name" disabled=${isEdit} value=${name} placeholder="my-gateway"
                  spellcheck="false" onInput=${(e) => setName(e.currentTarget.value)} /><//>
              <${Field} id="pv2-p-protocol" label="Protocol"
                help="The API shape this endpoint speaks. This decides how requests are translated for it.">
                <select class="ui-select" id="pv2-p-protocol" disabled=${isEdit} value=${protocol}
                  onChange=${(e) => setProtocol(e.currentTarget.value)}>
                  <option value="openai">OpenAI-compatible</option>
                  <option value="anthropic">Claude (Anthropic Messages)</option>
                  <option value="cc">Claude Code-compatible</option>
                  <option value="gemini" disabled>Gemini — custom Gemini endpoints pending backend support</option>
                </select><//>
              <${Field} id="pv2-p-base" label="Base URL" help="Where this custom provider lives. Accounts can override it later.">
                <input class="ui-input" id="pv2-p-base" value=${base} placeholder="https://api.example.com/v1"
                  spellcheck="false" onInput=${(e) => setBase(e.currentTarget.value)} /><//>
              <${Field} id="pv2-p-models" label="Models" help="Optional. Manual models win over synced ones.">
                <textarea class="ui-textarea" id="pv2-p-models" rows="3" value=${models}
                  placeholder="comma or newline separated — optional"
                  onInput=${(e) => setModels(e.currentTarget.value)} /><//>
              ${isEdit && html`<span class="ui-small ui-muted">Protocol is fixed by the provider id (${protocolOf(dr.provider)}). Base URL and models live on the provider setup record; per-account overrides are untouched.</span>`}
            </div>`}
            <${Field} id="pv2-p-prefix" label="Custom model prefix"
              help=${'Model ids for this provider start with ' + prefixOf(prefixTargetOf()) + '/ so the same model on another provider never mixes. '
                + ((prefixRow(prefixTargetOf()) && prefixRow(prefixTargetOf()).custom)
                  ? 'Custom prefix (default: ' + prefixRow(prefixTargetOf()).defaultPrefix + '). Clear the field and save to reset to the default.'
                  : 'This is the catalogue default. Edit and save to use your own; the gateway routes by it immediately.')}>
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
          models: c ? cModels(c).join(', ') : '', proxy:'', proxyClear:false });
        const set = (k, v) => setF((s) => ({ ...s, [k]:v }));
        const [tab, setTab] = useState('single');
        // Account pin (#237): pool exit pinned to this one account by id.
        // Saved immediately on change (like the provider egress select),
        // not with the drawer's Save — it is a separate store.
        const [pin, setPin] = useState(null); // {list, value} | null=loading
        const [pinBusy, setPinBusy] = useState(false);
        useEffect(() => { if (!isEdit) return; let alive = true;
          api('/v1/proxies').then((pool) => { if (!alive) return;
            setPin({ list: arr(pool && pool.proxies),
              value: ((pool && pool.account_assignments) || {})[c.id] || '' }); })
            .catch(() => { if (alive) setPin({ list: [], value: '', failed: true }); });
          return () => { alive = false; }; }, []);
        useEffect(() => { if (dr.focusProxy) { const el = document.getElementById('pv2-proxy');
          if (el) { el.scrollIntoView({ block:'center' }); el.focus(); } } }, []);
        const save = () => act('save', async () => {
          const models = f.models.split(/[,\n]/).map((s) => s.trim()).filter(Boolean);
          if (isEdit) {
            const body = {};
            if (f.name.trim() && f.name.trim() !== c.name) body.name = f.name.trim();
            // Empty clears the override: the backend normalises a blank
            // baseUrl to none, so the account inherits the provider default.
            if (f.base.trim() !== cBase(c)) body.baseUrl = f.base.trim();
            if (f.key.trim()) body.api_key = f.key.trim();
            if (f.apitype.trim() && f.apitype.trim() !== (c.apiType || c.api_type || '')) body.api_type = f.apitype.trim();
            if (models.join('\n') !== cModels(c).join('\n')) body.models = models;
            if (f.proxyClear) body.proxy_url = null; else if (f.proxy.trim()) body.proxy_url = f.proxy.trim();
            if (!Object.keys(body).length) { say('Nothing changed'); setDrawer(null); return; }
            await patchConn(c.id, body); say('Connection saved');
          } else {
            const provider = f.provider;
            if (!provider) throw new Error('pick a provider first');
            const body = { id:'conn-' + Math.random().toString(36).slice(2, 10), provider,
              name: f.name.trim() || ((meta(provider).name || provider) + ' account'), models, enabled:true };
            if (f.key.trim()) body.api_key = f.key.trim();
            if (f.base.trim()) body.base_url = f.base.trim();
            else if (isCompat(provider) || meta(provider).customKind) {
              // Backend does not inherit a sibling's base_url for compat
              // providers, so copy it (and models if blank) from the
              // provider setup/existing account or the account is unreachable.
              const grp = groups.find((g) => g.id === provider);
              const donor = grp && (grp.conns.find((x) => !x.enabled && !x.hasKey && cBase(x))
                || grp.conns.find((x) => cBase(x)));
              if (donor) { body.base_url = cBase(donor);
                if (!models.length && cModels(donor).length) body.models = cModels(donor); }
            }
            if (meta(provider).customKind) body.custom_kind = meta(provider).customKind;
            if (f.apitype.trim()) body.api_type = f.apitype.trim();
            if (f.proxy.trim()) body.proxy_url = f.proxy.trim();
            await api('/v1/provider-connections', { method:'POST',
              headers:{ 'content-type':'application/json' }, body: JSON.stringify(body) });
            say('Connection saved');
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
                  <dt>Protocol</dt><dd>${protocolOf(f.provider)}</dd></dl>
                <span class="ui-small ui-muted">Every key below becomes a separate account on this provider.</span>`
              : html`<${Field} id="pv2-bulk-prov" label="Service (provider)" help=${"The service these keys belong to. Protocol: " + protocolOf(f.provider) + ". Every key below becomes a separate account on it."}>
                <select class="ui-select" id="pv2-bulk-prov" value=${f.provider}
                  onChange=${(e) => set('provider', e.currentTarget.value)}>
                  ${data.catalog.slice().sort((a, b) => String(a.name).localeCompare(String(b.name)))
                    .map((p) => html`<option value=${p.id}>${p.name}${p.deprecated ? ' (deprecated)' : ''}</option>`)}
                </select><//>`}
              <${BatchAdd} provider=${f.provider} reload=${() => { load(); }} />
            </div>` : html`<div class="pv2-stack">
            <fieldset class="pv2-adv"><legend>Account — a key on a provider</legend><div class="pv2-stack">
              ${(dr.provider || isEdit) ? html`<dl class="pv2-facts">
                  <dt>Provider</dt><dd>${meta(f.provider).name || f.provider}</dd>
                  <dt>Protocol</dt><dd>${protocolOf(f.provider, c)}</dd></dl>`
              : html`<${Field} id="pv2-prov" label="Service (provider)"
                help=${'The service this key belongs to. Protocol: ' + protocolOf(f.provider, c) + '. To create a new custom provider, use Add provider on the providers list.'}>
                <select class="ui-select" id="pv2-prov" value=${f.provider}
                  onChange=${(e) => set('provider', e.currentTarget.value)}>
                  ${data.catalog.slice().sort((a, b) => String(a.name).localeCompare(String(b.name)))
                    .map((p) => html`<option value=${p.id}>${p.name}${p.deprecated ? ' (deprecated)' : ''}</option>`)}
                </select><//>`}
              <${Field} id="pv2-name" label="Account name — your label for this key"
                help="Only for telling your keys apart, e.g. main, backup-2, personal. Shown in account lists, logs and quota. It does not change the provider or model ids, and many accounts can share one provider.">
                <input class="ui-input" id="pv2-name" value=${f.name} placeholder="e.g. main"
                  onInput=${(e) => set('name', e.currentTarget.value)} /><//>
            </div></fieldset>
            <fieldset class="pv2-adv"><legend>Credentials</legend><div class="pv2-stack">
              <${Field} id="pv2-key" label="API key"
                help="Stored 0600 in provider-connections.json; this list only ever shows a mask.">
                <input class="ui-input" id="pv2-key" type="password" autocomplete="off" spellcheck="false"
                  placeholder=${isEdit ? 'unchanged — leave blank to keep' : 'sk-…'} value=${f.key}
                  onInput=${(e) => set('key', e.currentTarget.value)} /><//>
            </div></fieldset>
            <details class="pv2-adv"><summary>Advanced account overrides — base URL, API type, models</summary>
              <div class="pv2-stack" style="margin-top:var(--sp-3)">
              <span class="ui-small ui-muted">Provider settings live in Edit provider. These override them for this account alone; leave blank to inherit.</span>
              <${Field} id="pv2-base" label="Base URL override"
                help="Empty means the provider default.">
                <input class="ui-input" id="pv2-base" value=${f.base} placeholder="inherit provider default"
                  spellcheck="false" onInput=${(e) => set('base', e.currentTarget.value)} /><//>
              <${Field} id="pv2-apitype" label="API type override" help="Forces the upstream wire format for this account alone.">
                <input class="ui-input" id="pv2-apitype" value=${f.apitype} placeholder="optional — e.g. responses"
                  spellcheck="false" onInput=${(e) => set('apitype', e.currentTarget.value)} /><//>
              <${Field} id="pv2-models" label="Models"
                help="Manual models win over synced ones. Pull the upstream list from Models.">
                <textarea class="ui-textarea" id="pv2-models" rows="3"
                  placeholder="comma or newline separated — optional" value=${f.models}
                  onInput=${(e) => set('models', e.currentTarget.value)} /><//>
              </div></details>
            <fieldset class="pv2-adv"><legend>Egress</legend><div class="pv2-stack">
              <${Field} id="pv2-proxy" label="Proxy URL"
                help="One proxy per account: every request on this credential leaves from that exit. Sticky until redistributed or edited.">
                <input class="ui-input" id="pv2-proxy" value=${f.proxy} autocomplete="off" spellcheck="false"
                  placeholder=${c && cProxy(c) ? 'configured (' + cProxy(c) + ') — leave blank to keep' : 'none — socks5://host:1080'}
                  onInput=${(e) => set('proxy', e.currentTarget.value)} /><//>
              ${c && cProxy(c) && html`<label class="pv2-check"><input type="checkbox" checked=${f.proxyClear}
                onChange=${(e) => set('proxyClear', e.currentTarget.checked)} />Remove the proxy from this account</label>`}
              ${isEdit ? html`<${Field} id="pv2-pin" label="Pinned pool exit for this account"
                help=${'Pin one exit from the proxy pool to this account alone — relay exits have no URL to type above, so this is how they stick to an account. '
                  + 'Order of who wins: a Proxy URL typed above beats the pin; the pin beats the provider assignment; then the global chain. '
                  + 'Saves immediately when changed, separately from Save changes.'
                  + (cProxy(c) ? ' This account has its own Proxy URL right now, so a pin would sit overridden until that URL is removed.' : '')}>
                <select class="ui-select" id="pv2-pin" disabled=${!pin || pinBusy}
                  value=${pin ? pin.value : ''}
                  onChange=${async (e) => { const v = e.currentTarget.value; setPinBusy(true);
                    try { await api('/v1/proxies/account/' + encodeURIComponent(c.id),
                        { method:'PUT', headers:{ 'content-type':'application/json' },
                          body: JSON.stringify({ proxy_id: v || null }) });
                      setPin((s) => ({ ...s, value: v }));
                      say(v ? 'Account pinned to ' + (((pin.list.find((x) => x.id === v) || {}).name) || v)
                        : 'Account pin cleared — provider assignment / chain applies again');
                      load(); }
                    catch (err) { say((err && err.message) || 'Pin change failed', false); }
                    setPinBusy(false); }}>
                  <option value="">${!pin ? 'Reading the pool…'
                    : pin.failed ? 'Pool unavailable — cannot read the pin'
                    : 'No pin — use the provider assignment / global chain'}</option>
                  ${pin && pin.list.map((x) => html`<option value=${x.id} disabled=${x.enabled === false}>
                    ${x.name || x.id} · ${x.kind}${x.enabled === false ? ' (disabled)' : ''}</option>`)}
                </select><//>`
              : html`<span class="ui-small ui-muted">A pool exit (including a relay) can be pinned to this account after it is saved — open Edit account → Egress.</span>`}
            </div></fieldset>
            ${isEdit && html`<details class="pv2-adv"><summary>Advanced — headers, timeout, probe</summary>
              <${Advanced} conn=${c} /></details>`}
            ${isEdit && html`<div><div class="ui-eyebrow">This connection</div>
              <dl class="pv2-facts">
                <dt>Connection id</dt><dd class="ui-mono">${c.id}</dd>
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
          const v = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/extras',
            { method:'PUT', headers:{ 'content-type':'application/json' },
              body: JSON.stringify({ headers, timeoutMs: t === '' ? null : Math.max(0, Math.round(Number(t) || 0)) || null }) });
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
            help="Values are write-only and shown masked. Save replaces the whole list and cannot preserve a masked value, so re-enter each kept header's value, or tick Remove. Nothing is sent while a kept value is blank.">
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
            help="Milliseconds; blank inherits the global ceiling (1s floor applies).">
            <input class="ui-input" id="pv2-timeout" type="number" min="0" step="500" value=${x.timeoutMs}
              placeholder="inherit global" onInput=${(e) => setX((s) => ({ ...s, timeoutMs:e.currentTarget.value }))} /><//>
          <div class="pv2-bulk">
            <${Button} variant="ghost" sm icon="sync" disabled=${busy === 'sync'} onClick=${() => act('sync', async () => {
              const r = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/sync-models', { method:'POST' });
              say(r && r.ok ? (r.synced || 0) + ' models synced' : ((r && r.detail) || 'Sync failed'), !!(r && r.ok)); load(); })}>${busy === 'sync' ? 'Syncing…' : 'Sync models'}<//>
            <${Button} variant="ghost" sm icon="save" disabled=${busy === 'extras'} onClick=${saveX}>Save headers & timeout<//>
          </div>
          <${Field} label="Connection probe"
            help="Models listing first, then the optional chat verdict — distinguishes a dead base URL/key from broken chat.">
            <label class="pv2-check"><input type="checkbox" checked=${x.chat}
              onChange=${(e) => setX((s) => ({ ...s, chat:e.currentTarget.checked }))} />
              Also run a chat probe (costs one upstream completion)</label>
            <${Button} variant="ghost" sm icon="network_check" disabled=${x.probing} onClick=${probe}>
              ${x.probing ? 'Probing…' : 'Probe connection'}<//>
          <//>
          ${v && html`<div class="pv2-verdict" role="status">
            <div><${Badge} tone=${v.reachable ? 'ok' : 'err'} dot>${v.reachable ? 'reachable' : 'unreachable'}<//>
              <span class="ui-muted"> ${num(v.latency_ms)} ms · ${num(v.model_count)} models</span></div>
            ${v.error && html`<div class="ui-error">${v.error}</div>`}
            ${arr(v.sample_models).length ? html`<div class="ui-mono ui-small">${arr(v.sample_models).join(', ')}</div>` : null}
            ${v.chat && html`<div>Chat probe: <${Badge} tone=${v.chat.ok ? 'ok' : 'err'} dot>${v.chat.ok ? 'ok' : 'failed'}<//>
              <span class="ui-mono ui-small"> ${v.chat.model || ''}</span>
              <span class="ui-muted"> ${num(v.chat.latency_ms)} ms</span>
              <div class="ui-small ui-muted">${v.chat.detail || ''}</div></div>`}
          </div>`}
        </div>`;
      }

      function ModelsDrawer({ conn: c }) {
        const [m, setM] = useState({ q:'', vis:'all', price:'all', sort:'name', view:null, error:null, add:'', testing:false });
        const loadM = async () => { setM((s) => ({ ...s, view:null, error:null }));
          try { const view = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/models');
            setM((s) => ({ ...s, view })); }
          catch (e) { setM((s) => ({ ...s, error:(e && e.message) || 'Could not load models' })); } };
        useEffect(() => { loadM(); }, []);
        const view = m.view;
        const provFree = !!(meta(c.provider) && meta(c.provider).freeTier);
        const isFree = (x) => provFree || /[:\-_/]free($|[:\-_/])/.test(x.model.toLowerCase()) || x.free === true;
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
          await batchVisibility(action, models, { connection_ids:[c.id] });
          if (action === 'hide' && models.length > 1) {
            say(models.length + ' models hidden — they leave /v1/models and routing',
              true, 'Undo', () => patchHidden('show', models));
          }
          loadM(); load(); });
        const testOne = async (x) => {
          const v = await api('/v1/provider-connections/' + encodeURIComponent(c.id) + '/test',
            { method:'POST', headers:{ 'content-type':'application/json' }, body: JSON.stringify({ model:x.model }) });
          return v; };
        const testable = cards.filter((y) => !y.hidden);
        const testAll = async () => {
          if (m.testing || !testable.length) return;
          if (!await window.uiConfirmDialog('Test visible models',
            'Test ' + testable.length + ' visible model' + (testable.length === 1 ? '' : 's')
            + '? Each test sends one upstream request, run sequentially — this can take a while and may cost quota.', 'Test')) return;
          setM((s) => ({ ...s, testing:true }));
          let ok = 0, fail = 0;
          for (const x of testable) {
            try { const v = await testOne(x); v && v.ok ? ok++ : fail++; } catch (e) { fail++; } }
          setM((s) => ({ ...s, testing:false }));
          say('Tested ' + (ok + fail) + ' models · ' + ok + ' ok' + (fail ? ' · ' + fail + ' failed' : ''), !fail); };
        const fmtCtx = (n) => n >= 1000000 ? (n / 1000000).toFixed(n % 1000000 ? 1 : 0) + 'M'
          : n >= 1000 ? Math.round(n / 1000) + 'K' : String(n);
        return html`<${Drawer} open title=${(c.name || c.id) + ' · models'} onClose=${() => setDrawer(null)}
          footer=${html`<${Button} variant="ghost" onClick=${() => setDrawer(null)}>Close<//>`}>
          ${m.error ? html`<${ErrorBox} message=${m.error} onRetry=${loadM} />`
          : !view ? html`<${Skeleton} rows=${3} label="Loading models" />`
          : html`<div class="pv2-stack">
            <p class="ui-small ui-muted" style="margin:0">Hidden models are removed from
              <span class="ui-mono">/v1/models</span> and from routing for this account.
              Tags show direction: image-in understands pictures, image-out creates them;
              audio-in transcribes, audio-out speaks. Inferred tags are labelled.</p>
            <${Toolbar} label="Model filters" wrap>
              <div class="pv2-search"><${Search} label="Filter models" placeholder="Filter models…"
                value=${m.q} onInput=${(v) => setM((s) => ({ ...s, q:v }))} /></div>
              <${Segmented} label="Model visibility" value=${m.vis}
                onChange=${(v) => setM((s) => ({ ...s, vis:v }))}
                options=${[{ value:'all', label:'All' }, { value:'visible', label:'Visible' },
                  { value:'hidden', label:'Hidden' }]} />
              <${Segmented} label="Model price" value=${m.price}
                onChange=${(v) => setM((s) => ({ ...s, price:v }))}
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
                say(r && r.ok ? (r.synced || 0) + ' models synced' : ((r && r.detail) || 'Sync failed'), !!(r && r.ok));
                loadM(); load(); })}>${busy === 'sync' ? 'Syncing…' : 'Sync'}<//>
              <${Button} variant="ghost" sm icon="play_arrow" disabled=${m.testing || !testable.length} onClick=${testAll}>
                ${m.testing ? 'Testing…' : 'Test visible (' + testable.length + ')'}<//>
              <${Button} variant="ghost" sm icon="visibility" onClick=${() => patchHidden('show', arr(view.hidden))}>Show all<//>
              <${Button} variant="ghost" sm icon="visibility_off"
                onClick=${() => patchHidden('hide', all.map((x) => x.model))}>Hide all<//>
              <span class="ui-small ui-muted">${all.filter((x) => !x.hidden).length}/${all.length} visible
                · synced ${rel(view.syncedAtMs)}</span>
            </div>
            ${cards.length ? html`<div class="pv2-mgrid">${cards.map((x) => {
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
              </article>`; })}</div>`
            : html`<${Empty} icon="search_off" text="No model matches this filter." />`}
            <${Field} id="pv2-m-add" label="Add a model by id"
              help="Hand-added models survive every sync; delete one with the card action.">
              <div class="pv2-bulk"><input class="ui-input pv2-grow" id="pv2-m-add"
                placeholder="e.g. claude-sonnet-4-5" spellcheck="false" value=${m.add}
                onInput=${(e) => setM((s) => ({ ...s, add:e.currentTarget.value }))} />
                <${Button} variant="ghost" sm icon="add" onClick=${() => { const model = m.add.trim();
                  if (!model) return;
                  const manual = arr(view.manual).slice();
                  if (manual.includes(model)) { say('Model already listed'); return; }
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
        const [f0] = useState(f);
        const set = (k, v) => setF((s) => ({ ...s, [k]: v }));
        const toggleInput = (m) => setF((s) => ({ ...s, inputTouched: true,
          input: s.input.includes(m) ? s.input.filter((x) => x !== m) : [...s.input, m] }));
        const toggleOutput = (m) => setF((s) => ({ ...s, outputTouched: true,
          output: s.output.includes(m) ? s.output.filter((x) => x !== m) : [...s.output, m] }));
        // The override POST replaces the whole stored row, so saving only
        // the fields changed in this drawer would silently drop every
        // override field set earlier. Read the stored row first and merge:
        // unchanged stored fields ride along, a field cleared back to
        // blank/inferred is removed from the row, and clearing the last
        // field deletes the row instead of posting an empty override.
        const [stored, setStored] = useState(undefined); // undefined=loading
        const [storedErr, setStoredErr] = useState('');
        useEffect(() => { let alive = true;
          api('/v1/model-capability-overrides').then((d) => { if (!alive) return;
            const rows = arr(d && d.overrides);
            const exact = rows.find((r) => r.provider === dr.provider && r.model === dr.model);
            const wild = rows.find((r) => (r.provider === '*' || !r.provider) && r.model === dr.model);
            setStored({ exact: exact || null, base: exact || wild || null });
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
        const save = async () => {
          if (!stored) return;
          const body = { provider: dr.provider, model: dr.model,
            ...storedFields(stored.base) };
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
              if (stored.exact) {
                await api('/v1/model-capability-overrides', { method:'DELETE',
                  headers:{ 'content-type':'application/json' },
                  body: JSON.stringify({ provider: dr.provider, model: dr.model }) });
                say('Override removed — inferred details apply again');
              } else say('Nothing to save — no manual detail is set');
              setDrawer(null); load(); setBusy2(false); return;
            }
            await api('/v1/model-capability-overrides', { method:'POST',
              headers:{ 'content-type':'application/json' }, body: JSON.stringify(body) });
            say('Model details saved for ' + dr.model);
            setDrawer(null); load();
          } catch (e) { say((e && e.message) || 'Save failed', false); }
          setBusy2(false);
        };
        const clear = async () => {
          setBusy2(true);
          try {
            await api('/v1/model-capability-overrides', { method:'DELETE',
              headers:{ 'content-type':'application/json' },
              body: JSON.stringify({ provider: dr.provider, model: dr.model }) });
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
        const [kind, setKind] = useState('');
        const applyKind = (k) => { setKind(k[0]);
          setF((s) => ({ ...s, input:k[2].filter((m) => ['text','image','pdf','audio','video'].includes(m)),
            inputTouched:true, output:k[3].slice(), outputTouched:true })); };
        return html`<${Drawer} open title=${'Edit details · ' + dr.model}
          onClose=${() => setDrawer(null)}
          footer=${html`<span class="pv2-bulk">
            <${Button} variant="ghost" disabled=${busy2 || !stored || !stored.exact}
              title=${stored && !stored.exact ? 'No stored override for this provider and model' : ''}
              onClick=${clear}>Remove override<//>
            <${Button} variant="ghost" onClick=${() => setDrawer(null)}>Cancel<//>
            <${Button} variant="primary" disabled=${busy2 || !stored} onClick=${save}>Save details<//></span>`}>
          <div class="pv2-stack">
            <p class="ui-small ui-muted" style="margin:0">Manual details for
              <span class="ui-mono"> ${dr.provider}/${dr.model}</span> override the catalogue
              and name-inferred tags everywhere. Blank fields stay inferred.
              Pick a kind to fill the matrix in one click, then tweak exceptions.</p>
            ${stored === undefined && html`<p class="ui-small ui-muted" style="margin:0">
              Reading the stored override…</p>`}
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
              <span class="ui-small ui-muted">Both columns save as a manual override and drive
                directional tags (image-in = vision, audio-in = transcription, audio-out = voice).
                Untouched columns stay catalogue/inferred; unknown output is never guessed.</span>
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
        const [json, setJson] = useState(''); const [out, setOut] = useState(null); const [busy2, setBusy2] = useState(false);
        const go = async () => { let parsed;
          try { parsed = JSON.parse(json); } catch (e) { say('That is not valid JSON', false); return; }
          const list = Array.isArray(parsed) ? parsed : (parsed && parsed.connections);
          if (!Array.isArray(list) || !list.length) { say('No connections in that JSON', false); return; }
          setBusy2(true); setOut({ text:'Importing ' + list.length + '…', errs:[] });
          try { const r = await api('/v1/provider-connections/import', { method:'POST',
              headers:{ 'content-type':'application/json' }, body: JSON.stringify({ connections:list }) });
            const errs = arr(r && r.errors), imported = num(r && r.imported);
            say(imported + ' imported' + (errs.length ? ', ' + errs.length + ' errors' : ''), !errs.length);
            if (errs.length) { setOut({ text: imported + ' imported · ' + errs.length
              + ' rejected — fix these entries and import again:', errs }); load(); }
            else { setDrawer(null); load(); }
          } catch (e) { setOut({ text:'Import failed: ' + ((e && e.message) || 'unknown error'), errs:[] });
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
              <textarea class="ui-textarea" id="pv2-i-json" rows="10" spellcheck="false"
                placeholder='[{"provider":"openai","name":"main","api_key":"sk-..."}]' value=${json}
                onInput=${(e) => setJson(e.currentTarget.value)} /><//>
            <${Button} variant="ghost" sm icon="download" onClick=${() => {
              const blob = new Blob([JSON.stringify([{ provider:'openai', name:'main', api_key:'sk-...', base_url:'', models:[] }], null, 2)],
                { type:'application/json' });
              const a = document.createElement('a'); a.href = URL.createObjectURL(blob);
              a.download = 'providers-template.json'; a.click();
              setTimeout(() => URL.revokeObjectURL(a.href), 4000); }}>Template<//>
            ${out && html`<div class="ui-small" role="status">${out.text}
              ${out.errs.length ? html`<ul>${out.errs.map((e) => html`<li key=${e.index}>
                Entry ${num(e.index) + 1} (index ${e.index}): ${e.error || e.message || 'rejected'}</li>`)}</ul>` : null}
            </div>`}
          </div>
        <//>`;
      }
    }
    render(html`<${App} />`, host);
  }

  PAGES.providers = {
    title: 'Providers',
    body() { return '<div id="pv-root"><div class="ui-page"><div class="ui-skel" style="height:22px;width:40%"></div></div></div>'; },
    after() { const host = document.getElementById('pv-root'); if (host) mount(host); },
  };
})();
