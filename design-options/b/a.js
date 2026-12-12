// Option B — owner: agent a. Dense dashboard + providers list.
// Screens: `dashboard` (six stat tiles, traffic panel, recent requests) and
// `providers` (dense table, per-row sparkline, right-hand drawer).
import {
  html, useState, useEffect, useRef, PageHeader, Card, Toolbar, Search, Segmented,
  Spacer, Button, Chip, DataTable, Empty, ErrorBox, Skeleton, Popover, compact,
} from '../shared/kit.js';

/* The preview server does not ship the Material Symbols font, so the kit's
   ligature icons would render as words. Local 16px inline SVGs instead. */
const ICONS = {
  refresh: 'M13.2 8A5.2 5.2 0 1 1 11.6 4.2M13.4 2.2v2.6h-2.6',
  plus: 'M8 2.8v10.4M2.8 8h10.4',
  filter: 'M2.4 3.4h11.2L9.4 8.5v4.3L6.6 11.4V8.5z',
  close: 'M4 4l8 8M12 4l-8 8',
  pause: 'M6.1 3.4v9.2M9.9 3.4v9.2',
  play: 'M5.6 3.4 12 8l-6.4 4.6z',
  edit: 'M2.9 13.1h2.4L13 5.4 10.6 3 2.9 10.7zM9.4 4.2l2.4 2.4',
};

const Ico = ({ name, size = 16 }) => html`
  <svg class="ico" width=${size} height=${size} viewBox="0 0 16 16" fill="none"
    stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"
    aria-hidden="true" focusable="false">
    <path d=${ICONS[name]} fill=${name === 'play' ? 'currentColor' : 'none'} />
  </svg>`;

/* The toolbar clips its overflow, so an anchored popover would be cut off.
   Open it in a fixed layer under the button instead. */
const FilterButton = ({ count = 0, children }) => {
  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState({ top: 0, left: 0 });
  const toggle = (e) => {
    const r = e.currentTarget.getBoundingClientRect();
    setPos({ top: Math.round(r.bottom + 6), left: Math.round(Math.min(r.left, innerWidth - 276)) });
    setOpen((v) => !v);
  };
  return html`
    <span class="pop-anchor" onMouseDown=${(e) => e.stopPropagation()}>
      <${Button} variant="ghost" onClick=${toggle}>
        <${Ico} name="filter" /><span class="lbl">Filters${count ? ` (${count})` : ''}</span><//>
      ${open ? html`<span class="pop-fixed" style=${`top:${pos.top}px;left:${pos.left}px`}>
        <${Popover} open=${true} onClose=${() => setOpen(false)}>${children}<//>
      </span>` : null}
    </span>`;
};

/* ══ mock data ═════════════════════════════════════════════════════════════ */

const mulberry32 = (seed) => () => {
  seed |= 0; seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};

const RAW_P = [
  ['openai-main', 'openai', 'api_key'],
  ['openai-eu', 'openai', 'api_key'],
  ['anthropic-primary', 'anthropic', 'api_key'],
  ['anthropic-bedrock', 'anthropic', 'aws_sigv4'],
  ['gemini-flash', 'gemini', 'api_key'],
  ['vertex-eu', 'gemini', 'oauth'],
  ['mistral-large', 'mistral', 'api_key'],
  ['groq-llama', 'groq', 'api_key'],
  ['together-mix', 'together', 'api_key'],
  ['deepseek-v3', 'deepseek', 'api_key'],
  ['fireworks-8b', 'fireworks', 'api_key'],
  ['xai-grok', 'xai', 'api_key'],
  ['perplexity-sonar', 'perplexity', 'api_key'],
  ['cerebras-fast', 'cerebras', 'api_key'],
  ['nebius-eu', 'nebius', 'oauth'],
  ['azure-sweden', 'azure', 'oauth'],
  ['openrouter-pool', 'openrouter', 'api_key'],
  ['ollama-local', 'local', 'none'],
  ['vllm-3090', 'local', 'none'],
  ['llamacpp-m2', 'local', 'none'],
];

const R1 = mulberry32(0xb01);
const PROVIDERS = RAW_P.map(([name, provider, auth_kind], i) => {
  const r = R1();
  const hot = i < 4;
  const requests = Math.round((hot ? 13000 : 500) + r * (hot ? 19000 : 5200));
  const bad = i === 4 || i === 9;
  const errors = Math.round(requests * (bad ? 0.07 + r * 0.08 : r * 0.011));
  const p95 = Math.round(230 + r * 780 + (bad ? 820 : 0));
  return {
    id: name,
    name,
    provider,
    auth_kind,
    active: i !== 11,
    models: 2 + Math.floor(r * 38),
    requests,
    errors,
    p95,
    last_error: bad
      ? (i === 4 ? '429 quota · retry 22s' : '502 upstream reset')
      : (i % 7 === 3 ? '429 burst limit' : null),
    spark: Array.from({ length: 18 }, () => 0.25 + R1()),
  };
}).sort((a, b) => b.requests - a.requests);

const MODELS = ['gpt-4o-mini', 'gpt-4o', 'claude-3-5-sonnet', 'gemini-1.5-flash',
  'llama-3.3-70b', 'deepseek-chat', 'mistral-large', 'grok-2'];
const COMBOS = ['fast-default', 'cheap-first', 'vision', 'long-context', 'fallback-safe'];
const R2 = mulberry32(0xb02);

const ctx = (i) => {
  const r = R2();
  const p = PROVIDERS[Math.floor(r * PROVIDERS.length)];
  const status = r > 0.955 ? 503 : r > 0.9 ? 500 : r > 0.84 ? 429 : r > 0.82 ? 400 : 200;
  return {
    id: 'r' + i,
    p,
    status,
    model: MODELS[Math.floor(R2() * MODELS.length)],
    combo: COMBOS[Math.floor(R2() * COMBOS.length)],
    latency_ms: Math.round(120 + R2() * (status === 200 ? 1500 : 4200)),
    prompt_tokens: 240 + Math.round(R2() * 6800),
    completion_tokens: 40 + Math.round(R2() * 860),
    stream: R2() > 0.42,
  };
};

const REQUESTS = Array.from({ length: 20 }, (_, i) => {
  const c = ctx(i);
  const s = 14 * 3600 + 2 * 60 + 41 - i * (7 + (i % 6) * 5);
  const hh = String(Math.floor(s / 3600) % 24).padStart(2, '0');
  const mm = String(Math.floor((s % 3600) / 60)).padStart(2, '0');
  const ss = String(s % 60).padStart(2, '0');
  return {
    id: c.id, time: `${hh}:${mm}:${ss}`, status: c.status, provider: c.p.name,
    model: c.model, latency_ms: c.latency_ms, prompt_tokens: c.prompt_tokens,
    completion_tokens: c.completion_tokens, combo: c.combo, stream: c.stream,
  };
});

/* ── traffic series (deterministic per range) ────────────────────────────── */

const RANGE_CFG = {
  '1h': { n: 20, base: 560, errb: 9, cacheb: 170, seed: 11, note: '5 min buckets',
    xlab: ['13:05', '13:20', '13:35', '13:50', '14:00'], p50: 380, p95: 1020 },
  '24h': { n: 24, base: 4700, errb: 58, cacheb: 1180, seed: 22, note: '1 h buckets',
    xlab: ['00:00', '04:00', '08:00', '12:00', '16:00', '20:00', '24:00'], p50: 412, p95: 1240 },
  '7d': { n: 28, base: 4400, errb: 62, cacheb: 1120, seed: 33, note: '6 h buckets',
    xlab: ['Fri', 'Sat', 'Sun', 'Mon', 'Tue', 'Wed', 'Thu'], p50: 428, p95: 1310 },
};

const serie = (n, seed, base, wobble, spike) => {
  const r = mulberry32(seed);
  let v = base;
  return Array.from({ length: n }, (_, i) => {
    v += (r() - 0.48) * base * wobble + Math.sin(i / 2.7) * base * 0.14;
    const jolt = spike && r() > 0.86 ? base * spike : 0;
    return Math.max(base * 0.28, v) + jolt;
  });
};

const TRAFFIC = Object.fromEntries(
  Object.entries(RANGE_CFG).map(([k, c]) => [k, {
    req: serie(c.n, c.seed, c.base, 0.22),
    cache: serie(c.n, c.seed + 1, c.cacheb, 0.18),
    err: serie(c.n, c.seed + 2, c.errb, 0.5, 0.9),
  }]));

const sum = (a) => a.reduce((x, y) => x + y, 0);
/** Round an axis top to 1/2/2.5/5 x 10^n so the gridline labels stay readable. */
const niceMax = (v) => {
  if (!(v > 0)) return 1;
  const p = 10 ** Math.floor(Math.log10(v));
  const n = v / p;
  return p * (n <= 1 ? 1 : n <= 2 ? 2 : n <= 2.5 ? 2.5 : n <= 5 ? 5 : 10);
};
const pct = (part, all) => (all ? (part / all) * 100 : 0);

const fmtMs = (ms) => (ms >= 1000 ? (ms / 1000).toFixed(2) + 's' : Math.round(ms) + 'ms');
const bucket = (s) => (s < 300 ? '2xx' : s < 500 ? '4xx' : '5xx');

const tilesFor = (range) => {
  const t = TRAFFIC[range];
  const req = sum(t.req);
  const err = sum(t.err);
  const tok = Math.round(req * 76.4);
  const cost = (req / 1000) * 0.33;
  return [
    { k: 'Requests', v: compact(Math.round(req)), d: '+12.3%', up: 1, good: 1, spark: t.req, tone: 'acc' },
    { k: 'Tokens', v: compact(tok), d: '+8.1%', up: 1, good: 1, spark: t.req.map((x) => x * 0.93), tone: 'acc' },
    { k: 'Cost', v: '$' + cost.toFixed(2), d: '−3.4%', up: 0, good: 1, spark: t.cache.map((x) => x * 1.2), tone: 'acc' },
    { k: 'Error rate', v: pct(err, req).toFixed(2) + '%', d: '+0.42 pp', up: 1, good: 0, spark: t.err, tone: 'err' },
    { k: 'p50 latency', v: fmtMs(RANGE_CFG[range].p50), d: '−6.2%', up: 0, good: 1, spark: t.req.map((x) => 1.4e6 / Math.max(400, x)), tone: 'acc' },
    { k: 'p95 latency', v: fmtMs(RANGE_CFG[range].p95), d: '+2.1%', up: 1, good: 0, spark: t.req.map((x) => 9e5 / Math.max(400, x)), tone: 'mut' },
  ];
};

/* ══ primitives ════════════════════════════════════════════════════════════ */

/** Points -> path in a 0..100 box. */
const pathOf = (vals, { min, max, pad = 4 } = {}) => {
  const lo = min == null ? Math.min(...vals) : min;
  const hi = max == null ? Math.max(...vals) : max;
  const span = hi - lo || 1;
  return vals.map((v, i) => {
    const x = (i / (vals.length - 1)) * 100;
    const y = 100 - pad - ((v - lo) / span) * (100 - pad * 2);
    return `${i ? 'L' : 'M'}${x.toFixed(2)} ${y.toFixed(2)}`;
  }).join('');
};

const Spark = ({ data, tone = 'acc', h = 24, area = true }) => {
  const d = pathOf(data, { pad: 3 });
  return html`
    <svg class=${'spark s-' + tone} viewBox="0 0 100 100" preserveAspectRatio="none"
      aria-hidden="true" focusable="false">
      ${area ? html`<path class="spark-a" d=${d + 'L100 100 L0 100Z'} />` : null}
      <path class="spark-l" d=${d} vector-effect="non-scaling-stroke" />
    </svg>`;
};

const Panel = ({ p, onClose }) => {
  const box = useRef(null);
  useEffect(() => {
    const onKey = (e) => { if (e.key === 'Escape') onClose(); };
    addEventListener('keydown', onKey);
    return () => removeEventListener('keydown', onKey);
  }, [p]);

  // land focus on the close control as the sheet appears
  const grab = (el) => {
    if (!el || box.current === el) return;
    box.current = el;
    setTimeout(() => {
      const b = el.querySelector('button');
      if (b) b.focus();
    }, 10);
  };

  const row = (k, v) => html`<dt>${k}</dt><dd>${v}</dd>`;
  const keys = [
    { name: 'primary', key: 'sk-live-…8f2c', status: p.active ? 'ok' : 'err', used: '12s ago' },
    { name: 'backup', key: 'sk-live-…1a04', status: 'ok', used: '3h ago' },
  ];

  return html`
    <div class="scrim dscrim" onClick=${(e) => { if (e.target === e.currentTarget) onClose(); }}>
      <aside class="dpanel" role="dialog" aria-modal="true" aria-labelledby="dp-title"
        tabindex="-1" ref=${grab}>
        <header class="d-h">
          <i class=${'sd ' + (p.active ? (p.last_error ? 'warn' : 'ok') : 'off')}></i>
          <h2 id="dp-title">${p.name}</h2>
          <span class="mono dim small">${p.provider}</span>
          <${Spacer} />
          <button type="button" class="icon-btn" title="Close" aria-label="Close"
            onClick=${onClose}><${Ico} name="close" /></button>
        </header>
        <div class="d-b">
          <dl class="kv">
            ${row('Endpoint', html`<span class="mono">127.0.0.1:20320/v1/${p.name}</span>`)}
            ${row('Auth', html`<span class="mono">${p.auth_kind}</span>`)}
            ${row('Share', html`<span class="num">${pct(p.requests, sum(PROVIDERS.map((x) => x.requests))).toFixed(1)}%</span> of requests`)}
            ${row('Requests', html`<span class="num">${compact(p.requests)}</span>`)}
            ${row('Errors', html`<span class=${'num ' + (p.errors ? 'bad-num' : '')}>${compact(p.errors)}</span>`)}
            ${row('p95', html`<span class="num">${fmtMs(p.p95)}</span>`)}
            ${row('Last error', p.last_error
              ? html`<span class="errtxt">${p.last_error}</span>`
              : html`<span class="dim">none in window</span>`)}
          </dl>

          <div class="d-sec"><span class="eyebrow">Keys</span><${Spacer} />
            <span class="small dim">${keys.length} active</span></div>
          <table class="tbl d-tbl">
            <thead><tr><th>Key</th><th>Status</th><th class="num">Last used</th></tr></thead>
            <tbody>
              ${keys.map((k) => html`
                <tr>
                  <td class="mono">${k.key}</td>
                  <td><${Chip} status=${k.status}>${k.status === 'ok' ? 'active' : 'revoked'}<//></td>
                  <td class="num dim">${k.used}</td>
                </tr>`)}
            </tbody>
          </table>
          <div class="small dim">Cooldown 1.5s · max 3 attempts · weight 1.0</div>
        </div>
        <footer class="d-f">
          <${Button} variant="ghost">Test connection<//>
          <${Button} variant="primary" onClick=${onClose}>Edit provider<//>
        </footer>
      </aside>
    </div>`;
};

/* ══ chart ═════════════════════════════════════════════════════════════════ */

const SERIES = [
  { key: 'req', label: 'Requests', tone: 'acc', fill: true },
  { key: 'cache', label: 'Cached', tone: 'mut', fill: false },
  { key: 'err', label: 'Errors', tone: 'err', axis: 'right' },
];

const TrafficChart = ({ range }) => {
  const t = TRAFFIC[range];
  const cfg = RANGE_CFG[range];
  const top = niceMax(Math.max(...t.req, ...t.cache) * 1.06);
  const topErr = niceMax(Math.max(...t.err) * 1.15);
  const grid = [0, 0.25, 0.5, 0.75, 1].map((f) => top * (1 - f));
  const gridErr = [0, 0.5, 1].map((f) => topErr * (1 - f));

  return html`
    <div class="chart">
      <div class="cy" aria-hidden="true">
        ${grid.map((v) => html`<span>${compact(Math.round(v))}</span>`)}
      </div>
      <div class="cplot">
        <svg class="csvg" viewBox="0 0 100 100" preserveAspectRatio="none" role="img"
          aria-label=${`Requests, cached and errors over the last ${range}`}>
          ${grid.map((_, i) => html`
            <line class="gl" x1="0" x2="100" y1=${i * 25} y2=${i * 25}
              vector-effect="non-scaling-stroke" />`)}
          <path class="carea s-acc"
            d=${pathOf(t.req, { max: top, pad: 4 }) + 'L100 100 L0 100Z'} />
          ${SERIES.map((s) => html`
            <path class=${'cline s-' + s.tone + (s.axis ? ' thin' : '')}
              d=${pathOf(t[s.key], { max: s.axis === 'right' ? topErr : top, pad: 4 })}
              vector-effect="non-scaling-stroke" />`)}
        </svg>
      </div>
      <div class="cyr" aria-hidden="true">
        ${gridErr.map((v) => html`<span>${compact(Math.round(v))}</span>`)}
      </div>
      <div class="cx" aria-hidden="true">
        ${cfg.xlab.map((l) => html`<span>${l}</span>`)}
      </div>
    </div>`;
};

/* ══ dashboard ═════════════════════════════════════════════════════════════ */

const STATES = [
  { value: 'populated', label: 'Data' },
  { value: 'loading', label: 'Load' },
  { value: 'empty', label: 'Empty' },
  { value: 'error', label: 'Error' },
];

const StateSwitch = ({ value, onChange }) => html`
  <span class="st-sw" title="Preview a data state">
    <span class="st-lbl">state</span>
    <${Segmented} value=${value} onChange=${onChange} options=${STATES} />
  </span>`;

function Dashboard() {
  const [range, setRange] = useState('24h');
  const [state, setState] = useState('populated');
  const [q, setQ] = useState('');
  const [status, setStatus] = useState('all');
  const [fErr, setFErr] = useState(false);
  const [fSlow, setFSlow] = useState(false);
  const [live, setLive] = useState(true);

  const retry = () => setState('populated');
  const tiles = tilesFor(range);
  const cfg = RANGE_CFG[range];
  const counts = { all: REQUESTS.length };
  counts['2xx'] = REQUESTS.filter((r) => bucket(r.status) === '2xx').length;
  counts['4xx'] = REQUESTS.filter((r) => bucket(r.status) === '4xx').length;
  counts['5xx'] = REQUESTS.filter((r) => bucket(r.status) === '5xx').length;

  let rows = REQUESTS.filter((r) => status === 'all' || bucket(r.status) === status);
  if (fErr) rows = rows.filter((r) => r.status !== 200);
  if (fSlow) rows = rows.filter((r) => r.latency_ms > 1000);
  const ql = q.trim().toLowerCase();
  if (ql) rows = rows.filter((r) => (r.provider + ' ' + r.model + ' ' + r.combo).toLowerCase().includes(ql));
  const nFilters = [fErr, fSlow].filter(Boolean).length;

  const topP = PROVIDERS.slice(0, 6);
  const topTotal = sum(topP.map((p) => p.requests));
  const allTotal = sum(PROVIDERS.map((p) => p.requests));

  const tile = (s) => html`
    <div class="stat tile">
      <div class="k">${s.k}</div>
      ${state === 'loading'
        ? html`<div class="skel tv-skel"></div><div class="skel sp-skel"></div>`
        : state !== 'populated'
          ? html`<div class="v dim">—</div><div class="d dim">no data</div>`
          : html`
            <div class="v">${s.v}</div>
            <div class=${'d ' + (s.good ? 'good' : 'bad')}>
              <span class="ar">${s.up ? '▲' : '▼'}</span>${s.d}
            </div>
            <span class="tsp"><${Spark} data=${s.spark} tone=${s.tone} /></span>`}
    </div>`;

  const trafficBody = state === 'loading'
    ? html`<${Skeleton} rows=${4} />`
    : state === 'error'
      ? html`<${ErrorBox} message="GET /v1/stats/traffic failed · 502 Bad Gateway" onRetry=${retry} />`
      : state === 'empty'
        ? html`<${Empty} text=${`No traffic in the last ${range}.`} />`
        : html`<${TrafficChart} range=${range} />`;

  const topRows = topP.map((p) => ({
    ...p,
    share: pct(p.requests, topTotal),
    ofAll: pct(p.requests, allTotal),
    bar: pct(p.requests, topP[0].requests),
  }));

  const topCols = [
    { key: 'name', label: 'Provider' },
    { key: 'bar', label: 'Share' },
    { key: 'share', label: '%', align: 'right', width: '44px' },
    { key: 'requests', label: 'Requests', align: 'right', width: '58px' },
  ];

  const recentCols = [
    { key: 'time', label: 'Time', width: '64px' },
    { key: 'status', label: 'Status', width: '60px' },
    { key: 'provider', label: 'Provider', width: '108px' },
    { key: 'model', label: 'Model' },
    { key: 'latency_ms', label: 'Latency', align: 'right', width: '86px' },
    { key: 'tokens', label: 'Tokens', align: 'right', width: '92px' },
    { key: 'combo', label: 'Combo', width: '112px' },
  ];

  return html`
    <${PageHeader} title="Dashboard"
      sub="Live gateway traffic, spend and latency. Every number is a rolling window."
      actions=${html`
        <${StateSwitch} value=${state} onChange=${setState} />
        <${Segmented} value=${range} onChange=${setRange}
          options=${[{ value: '1h', label: '1h' }, { value: '24h', label: '24h' }, { value: '7d', label: '7d' }]} />
        <${Button} variant="primary" onClick=${retry}><${Ico} name="refresh" />Refresh<//>`} />

    <div class="tiles">${tiles.map((s) => tile(s))}</div>

    <div class="panels">
      <${Card} title="Traffic" flush
        chip=${html`<span class="small dim">${cfg.note} · ${range}</span>`}
        actions=${html`<div class="legend">
          ${SERIES.map((s) => html`<span><i class=${'lg s-' + s.tone}></i>${s.label}${s.axis ? ' (right)' : ''}</span>`)}
        </div>`}>
        <div class="card-b">${trafficBody}</div>
      <//>

      <${Card} title="Top providers" flush
        chip=${html`<span class="small dim">share of ${compact(allTotal)} req</span>`}>
        <div class="card-b mini">
          ${state === 'loading'
            ? html`<${Skeleton} rows=${6} />`
            : state === 'error'
              ? html`<${ErrorBox} message="GET /v1/providers failed · 502" onRetry=${retry} />`
              : state === 'empty'
                ? html`<${Empty} text="No providers reported traffic." />`
                : html`<${DataTable} cols=${topCols} rows=${topRows} rowKey=${(r) => r.id}
                    render=${(r, c) => {
                      if (c.key === 'name') return html`<span class="tp-nm">${r.name}</span>`;
                      if (c.key === 'bar') return html`<span class="bar"><i style=${'width:' + r.bar.toFixed(1) + '%'}></i></span>`;
                      if (c.key === 'share') return html`<span class="num">${r.share.toFixed(1)}</span>`;
                      return html`<span class="num">${compact(r.requests)}</span>`;
                    }} />`}
        </div>
      <//>
    </div>

    <${Card} flush>
      <${Toolbar}>
        <${Search} value=${q} onInput=${setQ} placeholder="Search model, provider, combo…" />
        <${Segmented} value=${status} onChange=${setStatus}
          options=${[
            { value: 'all', label: 'All', count: counts.all },
            { value: '2xx', label: '2xx', count: counts['2xx'] },
            { value: '4xx', label: '4xx', count: counts['4xx'] },
            { value: '5xx', label: '5xx', count: counts['5xx'] },
          ]} />
        <${FilterButton} count=${nFilters}>
          <div class="pop-t">Refine rows</div>
          <label><input type="checkbox" checked=${fErr} onChange=${(e) => setFErr(e.currentTarget.checked)} /> Failures only</label>
          <label><input type="checkbox" checked=${fSlow} onChange=${(e) => setFSlow(e.currentTarget.checked)} /> Slower than 1s</label>
          <label class="off"><input type="checkbox" disabled /> Streamed only</label>
        <//>
        <${Spacer} />
        <span class="small dim hide-sm">${rows.length}/${REQUESTS.length} rows</span>
        <button type="button" class=${'live' + (live && state === 'populated' ? ' on' : '')}
          role="switch" aria-checked=${live ? 'true' : 'false'}
          onClick=${() => setLive((v) => !v)}>
          <span class="lp"></span>${live ? 'Live' : 'Paused'}
        </button>
      <//>
      ${state === 'loading'
        ? html`<${Skeleton} rows=${8} />`
        : state === 'error'
          ? html`<div class="pad"><${ErrorBox} message="GET /v1/requests failed · 502 Bad Gateway" onRetry=${retry} /></div>`
          : state === 'empty'
            ? html`<${Empty} text="No requests recorded in this window." />`
            : !rows.length
              ? html`<${Empty} icon="search" text="No request matches these filters." />`
              : html`<div class="tbl-wrap">
                  <${DataTable} cols=${recentCols} rows=${rows} rowKey=${(r) => r.id}
                    render=${(r, c) => {
                      if (c.key === 'time') return html`<span class="mono dim">${r.time}</span>`;
                      if (c.key === 'status') return html`<${Chip} tone=${r.status === 200 ? 'ok' : r.status < 500 ? 'warn' : 'err'}>${r.status}<//>`;
                      if (c.key === 'provider') return html`<span class="nowrap">${r.provider}</span>`;
                      if (c.key === 'model') return html`<span class="mono dim">${r.model}</span>`;
                      if (c.key === 'latency_ms') return html`<span
                        class=${'latcell' + (r.latency_ms > 2000 ? ' slow' : r.latency_ms > 1000 ? ' mid' : '')}
                        style=${'--bar:' + Math.min(100, Math.round(r.latency_ms / 40)) + '%'}>
                        ${fmtMs(r.latency_ms)}</span>`;
                      if (c.key === 'tokens') return html`<span class="num dim">${compact(r.prompt_tokens)}→${compact(r.completion_tokens)}</span>`;
                      return html`<${Chip}>${r.combo}<//>`;
                    }} />
                </div>`}
    <//>`;
}

/* ══ providers ═════════════════════════════════════════════════════════════ */

const KINDS = [
  { value: 'all', label: 'All' },
  { value: 'api_key', label: 'Key' },
  { value: 'oauth', label: 'OAuth' },
  { value: 'none', label: 'Local' },
];

function Providers() {
  const [state, setState] = useState('populated');
  const [q, setQ] = useState('');
  const [kind, setKind] = useState('all');
  const [dense, setDense] = useState('compact');
  const [fActive, setFActive] = useState(false);
  const [fErr, setFErr] = useState(false);
  const [open, setOpen] = useState(null);
  const [list, setList] = useState(PROVIDERS);

  const retry = () => setState('populated');
  const toggle = (id) => setList((l) => l.map((p) => (p.id === id ? { ...p, active: !p.active } : p)));

  const ql = q.trim().toLowerCase();
  const rows = list.filter((p) => {
    if (ql && !(p.name + ' ' + p.provider + ' ' + p.auth_kind).toLowerCase().includes(ql)) return false;
    if (kind !== 'all' && p.auth_kind !== kind) return false;
    if (fActive && !p.active) return false;
    if (fErr && !p.errors) return false;
    return true;
  });
  const nFilters = [fActive, fErr].filter(Boolean).length;
  const totalReq = sum(list.map((p) => p.requests));

  const head = html`
    <thead><tr>
      <th class="c-nm">Provider</th>
      <th class="c-kind">Auth</th>
      <th class="num c-mod">Models</th>
      <th class="num c-req">Requests</th>
      <th class="num c-err">Errors</th>
      <th class="num c-p95">p95</th>
      <th class="c-spk">Trend</th>
      <th class="c-last">Last error</th>
      <th class="c-act"><span class="sr-only">Actions</span></th>
    </tr></thead>`;

  const body = html`
    <div class="tbl-wrap wide">
      <table class=${'tbl ptbl ' + dense}>
        ${head}
        <tbody>
          ${rows.map((p) => html`
            <tr class="prow" onClick=${() => setOpen(p)}>
              <td class="c-nm">
                <span class="nm">
                  <i class=${'sd ' + (p.active ? (p.last_error ? 'warn' : 'ok') : 'off')}
                    title=${p.active ? (p.last_error ? 'degraded' : 'active') : 'disabled'}></i>
                  <button type="button" class="lnk"
                    onClick=${(e) => { e.stopPropagation(); setOpen(p); }}>${p.name}</button>
                  ${p.name.startsWith(p.provider) ? null
                    : html`<span class="mono dim fam">${p.provider}</span>`}
                </span>
              </td>
              <td class="c-kind"><span class="mono dim">${p.auth_kind}</span></td>
              <td class="num c-mod">${p.models}</td>
              <td class="num c-req">${compact(p.requests)}</td>
              <td class=${'num c-err' + (p.errors > p.requests * 0.02 ? ' bad-num' : '')}>
                ${p.errors ? compact(p.errors) : html`<span class="dim">0</span>`}
              </td>
              <td class="num c-p95">${fmtMs(p.p95)}</td>
              <td class="c-spk"><span class="rsp"><${Spark} data=${p.spark}
                tone=${p.active ? (p.last_error ? 'warn' : 'acc') : 'mut'} area=${false} /></span></td>
              <td class="c-last">${p.last_error
                ? html`<span class="errtxt" title=${p.last_error}>${p.last_error}</span>`
                : html`<span class="dim">—</span>`}</td>
              <td class="c-act">
                <span class="row-acts" onClick=${(e) => e.stopPropagation()}>
                  <button type="button" class="icon-btn"
                    title=${p.active ? 'Disable ' + p.name : 'Enable ' + p.name}
                    aria-label=${p.active ? 'Disable ' + p.name : 'Enable ' + p.name}
                    onClick=${() => toggle(p.id)}>
                    <${Ico} name=${p.active ? 'pause' : 'play'} />
                  </button>
                  <button type="button" class="icon-btn" title=${'Edit ' + p.name}
                    aria-label=${'Edit ' + p.name} onClick=${() => setOpen(p)}>
                    <${Ico} name="edit" />
                  </button>
                </span>
              </td>
            </tr>`)}
        </tbody>
      </table>
    </div>`;

  return html`
    <${PageHeader} title="Providers"
      sub=${`${list.filter((p) => p.active).length} active · ${list.length} configured · ${compact(totalReq)} requests in 24h`}
      actions=${html`
        <${StateSwitch} value=${state} onChange=${setState} />
        <${Button} variant="primary"><${Ico} name="plus" />Add provider<//>`} />

    <${Card} flush
      footer=${html`<div class="legrow">
        <span><i class="sd ok"></i>active</span>
        <span><i class="sd warn"></i>degraded</span>
        <span><i class="sd off"></i>disabled</span>
        <${Spacer} />
        <span class="dim">Click a row for endpoint and keys</span>
      </div>`}>
      <${Toolbar}>
        <${Search} value=${q} onInput=${setQ} placeholder="Search providers…" />
        <${Segmented} value=${kind} onChange=${setKind} options=${KINDS} />
        <${FilterButton} count=${nFilters}>
          <div class="pop-t">Refine providers</div>
          <label><input type="checkbox" checked=${fActive} onChange=${(e) => setFActive(e.currentTarget.checked)} /> Active only</label>
          <label><input type="checkbox" checked=${fErr} onChange=${(e) => setFErr(e.currentTarget.checked)} /> Has errors</label>
          <label class="off"><input type="checkbox" disabled /> Over quota</label>
        <//>
        <${Spacer} />
        <span class="small dim hide-sm">${rows.length}/${list.length}</span>
        <span class="dense-sw" title="Row height">
          <${Segmented} value=${dense} onChange=${setDense}
            options=${[{ value: 'compact', label: 'Dense' }, { value: 'cozy', label: 'Cozy' }]} />
        </span>
      <//>

      ${state === 'loading'
        ? html`<${Skeleton} rows=${8} />`
        : state === 'error'
          ? html`<div class="pad"><${ErrorBox} message="GET /v1/providers failed · 502 Bad Gateway" onRetry=${retry} /></div>`
          : state === 'empty'
            ? html`<${Empty} text="No providers connected yet."
                action=${html`<${Button} variant="ghost"><${Ico} name="plus" />Add provider<//>`} />`
            : !rows.length
              ? html`<${Empty} icon="search" text="No provider matches these filters." />`
              : body}
    <//>

    ${open ? html`<${Panel} p=${open} onClose=${() => setOpen(null)} />` : null}`;
}

export const screens = { dashboard: Dashboard, providers: Providers };
