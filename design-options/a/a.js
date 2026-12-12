// Option A — "Linear calm": dashboard + providers. Owner: agent a.
// Consumes ../shared/kit.js only; every override lives in ./a.css.
// Class prefix `ax-` keeps these rules off b.js (settings/gallery) selectors.
import {
  html, useState,
  PageHeader, Card, Toolbar, Search, Segmented, Spacer, Button, IconButton,
  Chip, DataTable, Empty, Icon, Field, Popover, Drawer, compact,
} from '../shared/kit.js';

const cx = (...p) => p.filter(Boolean).join(' ');
const num = (n) => Number(n).toLocaleString('en-US');

/* ── mock gateway data ────────────────────────────────────────────────────── */
// Shapes mirror the Rust gateway JSON: providers as the admin endpoint returns
// them, requests as the proxy log returns them.

const PROVIDERS = [
  { id: 'p-openai',    name: 'openai-main',       provider: 'OpenAI',     auth_kind: 'api_key', active: true,  models_count: 14, requests: 8412, last_error: null,                        base: 'https://api.openai.com/v1',             weight: 100 },
  { id: 'p-azure',     name: 'azure-eu',          provider: 'Azure',      auth_kind: 'oauth',   active: true,  models_count: 9,  requests: 3120, last_error: '429 rate limit — 2m ago',   base: 'https://eu.openai.azure.com',           weight: 80 },
  { id: 'p-anthropic', name: 'anthropic-primary', provider: 'Anthropic',  auth_kind: 'api_key', active: true,  models_count: 7,  requests: 5204, last_error: null,                        base: 'https://api.anthropic.com/v1',          weight: 90 },
  { id: 'p-groq',      name: 'groq-fast',         provider: 'Groq',       auth_kind: 'api_key', active: true,  models_count: 5,  requests: 9981, last_error: null,                        base: 'https://api.groq.com/openai/v1',        weight: 100 },
  { id: 'p-google',    name: 'gemini-flash',      provider: 'Google',     auth_kind: 'oauth',   active: true,  models_count: 11, requests: 2210, last_error: '503 upstream — 14m ago',    base: 'https://generativelanguage.googleapis.com', weight: 70 },
  { id: 'p-mistral',   name: 'mistral-small',     provider: 'Mistral',    auth_kind: 'api_key', active: true,  models_count: 6,  requests: 1180, last_error: null,                        base: 'https://api.mistral.ai/v1',             weight: 50 },
  { id: 'p-deepseek',  name: 'deepseek-reason',   provider: 'DeepSeek',   auth_kind: 'api_key', active: false, models_count: 4,  requests: 640,  last_error: 'quota exhausted — 1h ago',  base: 'https://api.deepseek.com/v1',           weight: 40 },
  { id: 'p-router',    name: 'openrouter-pool',   provider: 'OpenRouter', auth_kind: 'api_key', active: true,  models_count: 62, requests: 4402, last_error: null,                        base: 'https://openrouter.ai/api/v1',          weight: 60 },
  { id: 'p-together',  name: 'together-llama',    provider: 'Together',   auth_kind: 'api_key', active: true,  models_count: 8,  requests: 720,  last_error: 'timeout after 30s — 3h ago', base: 'https://api.together.xyz/v1',          weight: 30 },
  { id: 'p-fireworks', name: 'fireworks',         provider: 'Fireworks',  auth_kind: 'api_key', active: true,  models_count: 6,  requests: 413,  last_error: 'upstream 502 — 6h ago',     base: 'https://api.fireworks.ai/inference/v1', weight: 20 },
  { id: 'p-ollama',    name: 'ollama-local',      provider: 'Ollama',     auth_kind: 'none',    active: true,  models_count: 3,  requests: 88,   last_error: null,                        base: 'http://127.0.0.1:11434/v1',             weight: 10 },
  { id: 'p-xai',       name: 'xai-grok',          provider: 'xAI',        auth_kind: 'api_key', active: false, models_count: 2,  requests: 0,    last_error: 'key revoked — 2d ago',      base: 'https://api.x.ai/v1',                   weight: 0 },
];

const REQUESTS = [
  { id: 'r01', time: '14:38:41', status: 'ok',    provider: 'groq-fast',         model: 'llama-3.3-70b',          latency_ms: 412,   prompt_tokens: 812,  completion_tokens: 196,  combo: 'fast-tier' },
  { id: 'r02', time: '14:38:12', status: 'ok',    provider: 'openai-main',       model: 'gpt-4o-mini',            latency_ms: 638,   prompt_tokens: 1284, completion_tokens: 341,  combo: 'fast-tier' },
  { id: 'r03', time: '14:37:55', status: 'error', provider: 'deepseek-reason',   model: 'deepseek-r1',            latency_ms: 3021,  prompt_tokens: 640,  completion_tokens: 0,    combo: 'reasoning' },
  { id: 'r04', time: '14:37:40', status: 'ok',    provider: 'anthropic-primary', model: 'claude-3.5-sonnet',      latency_ms: 1102,  prompt_tokens: 2104, completion_tokens: 812,  combo: 'balanced' },
  { id: 'r05', time: '14:36:58', status: 'warn',  provider: 'groq-fast',         model: 'llama-3.1-8b',           latency_ms: 899,   prompt_tokens: 402,  completion_tokens: 88,   combo: 'fast-tier' },
  { id: 'r06', time: '14:36:31', status: 'ok',    provider: 'openai-main',       model: 'gpt-4o',                 latency_ms: 1420,  prompt_tokens: 3201, completion_tokens: 1204, combo: 'balanced' },
  { id: 'r07', time: '14:35:04', status: 'error', provider: 'azure-eu',          model: 'gpt-4o-mini',            latency_ms: 2004,  prompt_tokens: 980,  completion_tokens: 0,    combo: 'fast-tier' },
  { id: 'r08', time: '14:34:47', status: 'ok',    provider: 'gemini-flash',      model: 'gemini-2.0-flash',       latency_ms: 388,   prompt_tokens: 1512, completion_tokens: 402,  combo: 'fast-tier' },
  { id: 'r09', time: '14:33:59', status: 'ok',    provider: 'openrouter-pool',   model: 'llama-3.3-70b',          latency_ms: 764,   prompt_tokens: 720,  completion_tokens: 164,  combo: 'cheap' },
  { id: 'r10', time: '14:33:12', status: 'ok',    provider: 'mistral-small',     model: 'mistral-nemo',           latency_ms: 512,   prompt_tokens: 640,  completion_tokens: 210,  combo: 'cheap' },
  { id: 'r11', time: '14:32:40', status: 'ok',    provider: 'anthropic-primary', model: 'claude-3-haiku',         latency_ms: 421,   prompt_tokens: 1180, completion_tokens: 268,  combo: 'fast-tier' },
  { id: 'r12', time: '14:31:18', status: 'error', provider: 'fireworks',         model: 'llama-3.1-70b',          latency_ms: 30000, prompt_tokens: 512,  completion_tokens: 0,    combo: 'cheap' },
  { id: 'r13', time: '14:30:02', status: 'ok',    provider: 'ollama-local',      model: 'qwen2.5-7b',             latency_ms: 1680,  prompt_tokens: 402,  completion_tokens: 118,  combo: 'local' },
  { id: 'r14', time: '14:28:44', status: 'ok',    provider: 'openai-main',       model: 'text-embedding-3-small', latency_ms: 92,    prompt_tokens: 2048, completion_tokens: 0,    combo: 'embeddings' },
  { id: 'r15', time: '14:27:31', status: 'warn',  provider: 'together-llama',    model: 'llama-3.1-8b',           latency_ms: 1210,  prompt_tokens: 512,  completion_tokens: 96,   combo: 'cheap' },
  { id: 'r16', time: '14:26:05', status: 'ok',    provider: 'azure-eu',          model: 'gpt-4.1-mini',           latency_ms: 690,   prompt_tokens: 1420, completion_tokens: 388,  combo: 'balanced' },
];

/* ── local primitives ─────────────────────────────────────────────────────── */

const STATES = [
  { value: 'populated', label: 'Data' },
  { value: 'loading', label: 'Loading' },
  { value: 'empty', label: 'Empty' },
  { value: 'error', label: 'Error' },
];

/** Compact preview switch — sits top-right on every owned screen. */
const StateSwitch = ({ value, onChange }) => html`
  <div class="ax-state" title="Preview a data state">
    <span class="eyebrow">state</span>
    <${Segmented} value=${value} options=${STATES} onChange=${onChange} />
  </div>`;

/** Inline SVG sparkline. Stroke and fill both derive from currentColor. */
const Spark = ({ pts, tone }) => {
  const w = 104, h = 26, pad = 3;
  const clean = pts.length ? pts : [0, 0];
  const min = Math.min(...clean), max = Math.max(...clean);
  const span = max - min || 1;
  const xy = clean.map((v, i) => [
    (i / Math.max(1, clean.length - 1)) * w,
    h - pad - ((v - min) / span) * (h - pad * 2),
  ]);
  const flat = xy.map((p) => `${p[0].toFixed(1)},${p[1].toFixed(1)}`).join(' ');
  return html`
    <svg class=${cx('ax-spark', tone)} viewBox=${`0 0 ${w} ${h}`} width=${w} height=${h}
      aria-hidden="true" focusable="false" preserveAspectRatio="none">
      <polygon class="ax-spark-a" points=${`0,${h} ${flat} ${w},${h}`} />
      <polyline class="ax-spark-l" points=${flat} />
    </svg>`;
};

const StatTile = ({ k, v, unit, delta, dir, spark, busy }) => html`
  <div class=${cx('stat', 'ax-tile')} aria-busy=${busy ? 'true' : null}>
    <div class="k">${k}</div>
    ${busy
      ? html`<div class="skel ax-tile-skel" />`
      : html`<div class="v num">${v}${unit ? html`<span class="ax-unit">${unit}</span>` : null}</div>`}
    <div class="ax-tile-foot">
      <span class="ax-d">
        ${delta
          ? html`<span class=${cx('ax-delta', dir)}>${delta}</span> <span class="dim">vs yesterday</span>`
          : html`<span class="dim">no baseline yet</span>`}
      </span>
      <${Spark} pts=${spark} tone=${dir === 'down' ? 'ok' : dir === 'up' ? 'acc' : 'flat'} />
    </div>
  </div>`;

/** Three-checkbox filter popover — extra filters never become a pill wall. */
const FilterPop = ({ open, onToggle, onClose, items, value, onChange, onClear }) => {
  const count = items.filter((i) => value[i.key]).length;
  return html`
    <div class="ax-pop-wrap">
      <${Button} variant="ghost" icon="filter_alt" onClick=${onToggle}>
        Filters${count ? ` (${count})` : ''}
      <//>
      <${Popover} open=${open} onClose=${onClose}>
        <div class="ax-pop-h eyebrow">Refine</div>
        ${items.map((i) => html`
          <label>
            <input type="checkbox" checked=${!!value[i.key]}
              onChange=${(e) => onChange(i.key, e.currentTarget.checked)} />
            <span>${i.label}</span>
          </label>`)}
        <div class="ax-pop-f">
          <button type="button" class="btn ghost ax-pop-clear" onClick=${onClear}>Clear all</button>
        </div>
      <//>
    </div>`;
};

/* ── Dashboard ────────────────────────────────────────────────────────────── */

const SPARKS = {
  req: [12, 14, 11, 16, 18, 15, 19, 22, 18, 24, 21, 26],
  tok: [8, 9, 12, 10, 13, 15, 14, 18, 17, 19, 22, 21],
  err: [3.1, 2.8, 3.4, 2.6, 2.9, 2.2, 2.4, 1.9, 2.1, 1.7, 1.9, 1.8],
  lat: [612, 640, 601, 688, 664, 702, 691, 720, 708, 736, 729, 742],
};

const REQ_FILTERS = [
  { key: 'retried', label: 'Retried requests' },
  { key: 'slow', label: 'Latency over 1s' },
  { key: 'heavy', label: 'Response over 2k tokens' },
];

const REQ_COLS = [
  { key: 'time', label: 'Time', width: '88px' },
  { key: 'status', label: 'Status', width: '100px' },
  { key: 'req', label: 'Provider / model' },
  { key: 'latency', label: 'Latency', align: 'right', width: '92px' },
  { key: 'tokens', label: 'Tokens', align: 'right', width: '96px' },
];

const STATUS_LABEL = { ok: 'ok', error: 'error', warn: 'retried' };

const reqMatch = (r, f) =>
  (!f.retried || r.status === 'warn') &&
  (!f.slow || r.latency_ms > 1000) &&
  (!f.heavy || r.prompt_tokens + r.completion_tokens > 2000);

export function Dashboard() {
  const [state, setState] = useState('populated');
  const [q, setQ] = useState('');
  const [tab, setTab] = useState('all');
  const [pop, setPop] = useState(false);
  const [f, setF] = useState({ retried: false, slow: false, heavy: false });
  const [probe, setProbe] = useState({ busy: false, ms: null });

  const searched = REQUESTS.filter((r) => {
    const s = q.trim().toLowerCase();
    return !s || `${r.provider} ${r.model} ${r.combo} ${r.status}`.toLowerCase().includes(s);
  });
  const filtered = searched.filter((r) => reqMatch(r, f));
  const rows = state === 'empty' ? [] : filtered.filter((r) =>
    tab === 'all' ? true : tab === 'ok' ? r.status === 'ok' : r.status !== 'ok');

  const onTab = (v) => setTab(v);
  const setFilter = (k, v) => setF((s) => ({ ...s, [k]: v }));
  const clearFilters = () => setF({ retried: false, slow: false, heavy: false });

  const refresh = () => {
    if (state !== 'populated') { setState('populated'); return; }
    setState('loading');
    setTimeout(() => setState('populated'), 750);
  };

  const testRequest = () => {
    if (probe.busy) return;
    setProbe({ busy: true, ms: null });
    setTimeout(() => setProbe({ busy: false, ms: 412 }), 900);
  };

  const render = (r, c) => {
    if (c.key === 'time') return html`<span class="mono dim ax-time">${r.time}</span>`;
    if (c.key === 'status') return html`<${Chip} status=${r.status === 'warn' ? 'cooldown' : r.status}>${STATUS_LABEL[r.status]}<//>`;
    if (c.key === 'req') return html`
      <div class="ax-2line">
        <span class="ax-strong ax-trunc">${r.provider}</span>
        <span class="small dim ax-trunc mono">${r.model}</span>
      </div>`;
    if (c.key === 'latency') return html`<span class=${cx('num', r.latency_ms > 2000 && 'dim')}>${num(r.latency_ms)}<span class="ax-unit">ms</span></span>`;
    if (c.key === 'tokens') return html`
      <span class="num" title=${`${num(r.prompt_tokens)} prompt · ${num(r.completion_tokens)} completion`}>
        ${compact(r.prompt_tokens + r.completion_tokens)}
      </span>`;
    return r[c.key];
  };

  const errCount = searched.filter((r) => r.status !== 'ok').length;

  return html`
    <div class="ax-head">
      <${PageHeader} title="Overview"
        sub="Traffic, latency and provider health across the gateway — rolling 24 hours."
        actions=${html`
          <${StateSwitch} value=${state} onChange=${setState} />
          ${probe.ms ? html`<${Chip} tone="ok">200 · ${probe.ms} ms<//>` : null}
          <${Button} variant="ghost" icon="refresh" onClick=${refresh}>Refresh<//>
          <${Button} variant="primary" icon="bolt" onClick=${testRequest} disabled=${probe.busy}>
            ${probe.busy ? 'Testing…' : 'Test a request'}
          <//>`} />
    </div>

    <div class="ax-stats">
      <${StatTile} k="Requests today" v="18,402" delta="+12.4%" dir="up" spark=${SPARKS.req} busy=${state === 'loading'} />
      <${StatTile} k="Tokens today" v="4.8" unit="M" delta="+8.1%" dir="up" spark=${SPARKS.tok} busy=${state === 'loading'} />
      <${StatTile} k="Error rate" v="1.8" unit="%" delta="−0.6 pts" dir="down" spark=${SPARKS.err} busy=${state === 'loading'} />
      <${StatTile} k="Median latency" v="742" unit="ms" delta="+38 ms" dir="up" spark=${SPARKS.lat} busy=${state === 'loading'} />
    </div>

    <${Card} title="Recent requests" flush
      chip=${html`<${Chip}>${state === 'loading' ? 'loading…' : state === 'error' ? 'failed' : `${rows.length} shown`}<//>`}>
      <${Toolbar}>
        <${Search} value=${q} onInput=${(v) => { setQ(v); }} placeholder="Provider or model…" />
        <${Segmented} value=${tab} onChange=${onTab} options=${[
          { value: 'all', label: 'All', count: searched.length },
          { value: 'ok', label: 'Success', count: searched.length - errCount },
          { value: 'errors', label: 'Errors', count: errCount },
        ]} />
        <${FilterPop} open=${pop} onToggle=${() => setPop((o) => !o)} onClose=${() => setPop(false)}
          items=${REQ_FILTERS} value=${f} onChange=${setFilter} onClear=${clearFilters} />
        <${Spacer} />
        <span class="small dim ax-hide-sm">live · last 15 min</span>
      <//>
      <div class="ax-scroll ax-t-requests">
        <${DataTable} cols=${REQ_COLS} rows=${rows} rowKey=${(r) => r.id} render=${render}
          loading=${state === 'loading'}
          error=${state === 'error' ? 'GET /v1/logs failed — 503 Service Unavailable' : null}
          onRetry=${() => { setState('loading'); setTimeout(() => setState('populated'), 700); }}
          empty=${html`<${Empty} icon="bolt" text="No requests match these filters."
            action=${html`<${Button} variant="ghost" onClick=${() => { setQ(''); setTab('all'); clearFilters(); setState('populated'); }}>Reset filters<//>`} />`} />
      </div>
    <//>

    <${Card} title="Provider health" flush
      chip=${html`<${Chip} tone="ok"><span class="dot"></span>${PROVIDERS.filter((p) => p.active).length} active<//>`}
      footer="Sorted by weight. A provider leaves rotation after three consecutive failures.">
      <ul class="ax-health">
        ${PROVIDERS.map((p) => html`
          <li class=${cx('ax-health-row', !p.active && 'is-off')}>
            <span class="ax-health-name">
              <span class=${cx('ax-dot', p.active ? (p.last_error ? 'warn' : 'ok') : 'off')} aria-hidden="true"></span>
              <span class="ax-strong">${p.name}</span>
              <span class="small dim ax-hide-xs">${p.provider}</span>
            </span>
            <${Chip} tone=${p.active ? (p.last_error ? 'warn' : 'ok') : 'err'}>
              ${p.active ? (p.last_error ? 'degraded' : 'healthy') : 'disabled'}
            <//>
            <span class="num small muted ax-hc">${p.models_count} models</span>
            <span class=${cx('small ax-health-err', p.last_error ? 'muted' : 'dim')}>
              ${p.last_error || 'no errors in 24h'}
            </span>
          </li>`)}
      </ul>
    <//>`;
}

/* ── Providers ────────────────────────────────────────────────────────────── */

const PROV_FILTERS = [
  { key: 'errors', label: 'Has a recorded error' },
  { key: 'disabled', label: 'Disabled only' },
  { key: 'oauth', label: 'OAuth credentials' },
];

const PROVIDER_COLS = [
  { key: 'name', label: 'Provider' },
  { key: 'status', label: 'Status', width: '112px' },
  { key: 'models', label: 'Models', align: 'right', width: '84px' },
  { key: 'requests', label: 'Requests', align: 'right', width: '96px' },
  { key: 'last_error', label: 'Last error' },
  { key: 'acts', label: '', align: 'right', width: '104px' },
];

const AUTH_LABEL = { api_key: 'api key', oauth: 'oauth', none: 'none' };

const Sel = ({ value, options, onChange, ariaLabel }) => html`
  <select class="select" value=${value} aria-label=${ariaLabel}
    onChange=${(e) => onChange(e.currentTarget.value)}>
    ${options.map((o) => html`<option value=${o.value}>${o.label}</option>`)}
  </select>`;

const Toggle = ({ on, onChange, ariaLabel }) => html`
  <button type="button" class=${cx('ax-switch', on && 'on')} role="switch"
    aria-checked=${on ? 'true' : 'false'} aria-label=${ariaLabel}
    onClick=${() => onChange(!on)}>
    <span class="ax-knob"></span>
  </button>`;

export function Providers() {
  const [state, setState] = useState('populated');
  const [list, setList] = useState(PROVIDERS);
  const [q, setQ] = useState('');
  const [tab, setTab] = useState('all');
  const [pop, setPop] = useState(false);
  const [f, setF] = useState({ errors: false, disabled: false, oauth: false });
  const [selId, setSelId] = useState(null);
  const [draft, setDraft] = useState(null);
  const [isNew, setIsNew] = useState(false);
  const [savedAt, setSavedAt] = useState(null);
  const [tested, setTested] = useState({});

  const sel = list.find((p) => p.id === selId) || null;

  const searched = list.filter((p) => {
    const s = q.trim().toLowerCase();
    return !s || `${p.name} ${p.provider} ${p.auth_kind} ${p.base}`.toLowerCase().includes(s);
  });

  const passes = (p) =>
    (!f.errors || !!p.last_error) && (!f.disabled || !p.active) && (!f.oauth || p.auth_kind === 'oauth');

  const activeCount = searched.filter((p) => p.active).length;
  const errorCount = searched.filter((p) => !!p.last_error).length;

  const rows = state === 'empty' ? [] : searched.filter(passes).filter((p) =>
    tab === 'all' ? true : tab === 'active' ? p.active : !!p.last_error);

  const openP = (id) => {
    const p = list.find((x) => x.id === id);
    if (!p) return;
    setDraft({ ...p });
    setSavedAt(null);
    setIsNew(false);
    setSelId(id);
  };
  const addNew = () => {
    setDraft({
      id: '', name: '', provider: 'OpenAI', auth_kind: 'api_key', active: true,
      models_count: 0, requests: 0, last_error: null, base: 'https://', weight: 50,
    });
    setSelId(null);
    setSavedAt(null);
    setIsNew(true);
  };
  const closeP = () => { setSelId(null); setDraft(null); setSavedAt(null); setIsNew(false); };
  const set = (k, v) => setDraft((d) => ({ ...d, [k]: v }));
  const dirty = !!(draft && (isNew
    ? !!(draft.name.trim() && draft.base.trim())
    : sel && ['name', 'base', 'weight', 'auth_kind', 'active'].some((k) => draft[k] !== sel[k])));

  const save = () => {
    if (!draft) return;
    if (isNew) {
      const id = 'p-' + Date.now().toString(36);
      setList((ls) => [...ls, { ...draft, id, last_error: null }]);
      setIsNew(false);
      setSelId(id);
      setDraft({ ...draft, id, last_error: null });
    } else {
      setList((ls) => ls.map((p) => (p.id === draft.id ? { ...draft } : p)));
    }
    setSavedAt(new Date().toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit' }));
  };
  const discard = () => {
    if (isNew) setDraft((d) => ({ ...d, name: '', base: 'https://' }));
    else if (sel) setDraft({ ...sel });
  };

  const runTest = (id) => {
    const ms = 180 + ((id.length * 97) % 480);
    setTested((t) => ({ ...t, [id]: ms }));
    openP(id);
  };
  const removeP = (id) => {
    setList((ls) => ls.filter((p) => p.id !== id));
    if (selId === id) closeP();
  };

  const exportJson = () => {
    const blob = new Blob([JSON.stringify(list, null, 2)], { type: 'application/json' });
    const a = document.createElement('a');
    a.href = URL.createObjectURL(blob);
    a.download = 'providers.json';
    a.click();
    URL.revokeObjectURL(a.href);
  };

  const onTableClick = (e) => {
    if (e.target.closest('.row-acts')) return;
    const tr = e.target.closest('tbody tr');
    const hit = tr && tr.querySelector('[data-pid]');
    if (hit) openP(hit.dataset.pid);
  };

  const render = (p, c) => {
    if (c.key === 'name') return html`
      <button type="button" class="ax-plink" data-pid=${p.id} aria-label=${`Open ${p.name}`}>
        <span class="ax-pico" aria-hidden="true"><${Icon} name="dns" size=${15} /></span>
        <span class="ax-2line">
          <span class="ax-strong ax-trunc">${p.name}</span>
          <span class="ax-auth small dim">${AUTH_LABEL[p.auth_kind] || p.auth_kind}</span>
        </span>
      </button>`;
    if (c.key === 'status') return html`
      <span class="ax-status">
        <span class=${cx('ax-dot', !p.active ? 'off' : p.last_error ? 'warn' : 'ok')} aria-hidden="true"></span>
        <span class="small">${!p.active ? 'disabled' : p.last_error ? 'degraded' : 'active'}</span>
      </span>`;
    if (c.key === 'models') return html`<span class="num muted">${p.models_count}</span>`;
    if (c.key === 'requests') return html`
      <span class="num" title=${num(p.requests)}>${compact(p.requests)}</span>`;
    if (c.key === 'last_error') return html`
      <span class=${cx('small ax-trunc ax-lasterr', p.last_error ? 'muted' : 'dim')}>
        ${p.last_error || '—'}
      </span>`;
    if (c.key === 'acts') return html`
      <span class="row-acts">
        <${IconButton} icon="bolt" title=${`Test ${p.name}`}
          onClick=${(e) => { e.stopPropagation(); runTest(p.id); }} />
        <${IconButton} icon="edit" title=${`Edit ${p.name}`}
          onClick=${(e) => { e.stopPropagation(); openP(p.id); }} />
        <${IconButton} icon="delete" title=${`Delete ${p.name}`}
          onClick=${(e) => { e.stopPropagation(); removeP(p.id); }} />
      </span>`;
    return p[c.key];
  };

  return html`
    <div class="ax-head">
      <${PageHeader} title="Providers"
        sub="Upstream accounts in rotation, their credentials and failure state."
        actions=${html`
          <${StateSwitch} value=${state} onChange=${setState} />
          <${Button} variant="primary" icon="add" onClick=${addNew}>Add provider<//>`} />
    </div>

    <${Card} flush
      footer=${`${rows.length} of ${list.length} providers shown · ${list.filter((p) => p.active).length} in rotation`}>
      <${Toolbar}>
        <${Search} value=${q} onInput=${setQ} placeholder="Name, provider or base URL…" />
        <${Segmented} value=${tab} onChange=${setTab} options=${[
          { value: 'all', label: 'All', count: searched.length },
          { value: 'active', label: 'Active', count: activeCount },
          { value: 'error', label: 'Error', count: errorCount },
        ]} />
        <${FilterPop} open=${pop} onToggle=${() => setPop((o) => !o)} onClose=${() => setPop(false)}
          items=${PROV_FILTERS} value=${f}
          onChange=${(k, v) => setF((s) => ({ ...s, [k]: v }))}
          onClear=${() => setF({ errors: false, disabled: false, oauth: false })} />
        <${Spacer} />
        <${IconButton} icon="download" title="Export providers as JSON" onClick=${exportJson} />
      <//>
      <div class="ax-scroll ax-t-providers" onClick=${onTableClick}>
        <${DataTable} cols=${PROVIDER_COLS} rows=${rows} rowKey=${(p) => p.id} render=${render}
          loading=${state === 'loading'}
          error=${state === 'error' ? 'GET /v1/providers failed — connection refused on 127.0.0.1:8080' : null}
          onRetry=${() => { setState('loading'); setTimeout(() => setState('populated'), 700); }}
          empty=${html`<${Empty} icon="dns" text="No providers connected yet."
            action=${html`<${Button} variant="ghost" icon="add" onClick=${addNew}>Add provider<//>`} />`} />
      </div>
    <//>

    <${Drawer} open=${!!draft} title=${isNew ? 'New provider' : sel ? sel.name : ''} onClose=${closeP}
      footer=${draft ? html`
        <div class="ax-savebar">
          <span class=${cx('ax-sb-note', dirty && 'is-dirty')}>
            <span class="ax-dot acc" aria-hidden="true"></span>
            ${dirty ? (isNew ? 'Not saved yet' : 'Unsaved changes') : savedAt ? `Saved ${savedAt}` : 'No changes'}
          </span>
          <${Spacer} />
          <button type="button" class="btn ghost" onClick=${discard} disabled=${!dirty}>Discard</button>
          <button type="button" class="btn primary" onClick=${save} disabled=${!dirty}>
            ${isNew ? 'Create provider' : 'Save provider'}
          </button>
        </div>` : null}>

      ${draft ? html`
        <div class="ax-drawer-head">
          <span class="ax-pico lg" aria-hidden="true"><${Icon} name="dns" size=${17} /></span>
          <div class="ax-2line">
            <span class="ax-strong">${isNew ? draft.provider : sel.provider}</span>
            <span class="small dim mono">${isNew ? 'new connection' : sel.id}</span>
          </div>
          <span class="spacer"></span>
          ${isNew
            ? html`<${Chip} tone="acc">draft<//>`
            : html`<${Chip} tone=${!sel.active ? 'err' : sel.last_error ? 'warn' : 'ok'}>
                ${!sel.active ? 'disabled' : sel.last_error ? 'degraded' : 'active'}
              <//>`}
        </div>

        <div class="ax-drawer-form">
          <${Field} label="Display name" help="Shown in logs and combo rules.">
            <input class="input" type="text" value=${draft.name} aria-label="Display name"
              placeholder="anthropic-eu" onInput=${(e) => set('name', e.currentTarget.value)} />
          <//>
          <${Field} label="Base URL" help="Requests are rewritten to this origin before sending.">
            <input class="input mono" type="text" value=${draft.base} aria-label="Base URL"
              onInput=${(e) => set('base', e.currentTarget.value)} />
          <//>
          <div class="grid2">
            <${Field} label="Auth kind" help=${draft.auth_kind === 'oauth' ? 'Tokens refresh automatically.' : 'Sent as a bearer header.'}>
              <${Sel} value=${draft.auth_kind} ariaLabel="Auth kind"
                options=${[
                  { value: 'api_key', label: 'API key' },
                  { value: 'oauth', label: 'OAuth' },
                  { value: 'none', label: 'None (local)' },
                ]}
                onChange=${(v) => set('auth_kind', v)} />
            <//>
            <${Field} label="Weight" help="Share of traffic, 0 to 100.">
              <input class="input" type="number" min="0" max="100" value=${draft.weight}
                aria-label="Weight" onInput=${(e) => set('weight', Number(e.currentTarget.value))} />
            <//>
          </div>
          <${Field} label="Enabled" help="Disabled providers stay configured but skip rotation.">
            <div class="ax-sw-row">
              <${Toggle} on=${draft.active} ariaLabel="Enabled" onChange=${(v) => set('active', v)} />
              <span class="small muted">${draft.active ? 'In rotation' : 'Paused'}</span>
            </div>
          <//>
        </div>

        ${isNew ? html`
          <div class="ax-meta">
            <div class="ax-meta-row"><span class="eyebrow">Status</span>
              <span class="small dim">Not connected until the key is verified</span></div>
            <div class="ax-meta-row"><span class="eyebrow">Rotation</span>
              <span class="small dim">Joins the pool after the first 200 response</span></div>
          </div>`
        : html`
          <div class="ax-meta">
            <div class="ax-meta-row"><span class="eyebrow">Models</span><span class="num">${sel.models_count}</span></div>
            <div class="ax-meta-row"><span class="eyebrow">Requests</span><span class="num">${num(sel.requests)}</span></div>
            <div class="ax-meta-row"><span class="eyebrow">Weight</span><span class="num">${sel.weight}</span></div>
            <div class="ax-meta-row"><span class="eyebrow">Last error</span>
              <span class=${cx('small ax-trunc', sel.last_error ? 'muted' : 'dim')}>${sel.last_error || 'none in 24h'}</span></div>
            ${tested[sel.id] ? html`
              <div class="ax-meta-row"><span class="eyebrow">Last test</span>
                <span class="ax-testok"><span class="ax-dot ok" aria-hidden="true"></span>200 · ${tested[sel.id]} ms</span></div>` : null}
          </div>`}` : null}
    <//>`;
}

export const screens = { dashboard: Dashboard, providers: Providers };
