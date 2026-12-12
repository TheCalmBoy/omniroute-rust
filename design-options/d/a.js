// Option D — "Copper control room": dashboard + providers.
//
// The page keeps one shape at every size: a register on the left, the record on
// the right. Master–detail never becomes a drawer. Status rides a 3 px rail on
// the row's left edge instead of a badge; copper is reserved for rules, the
// open-row rail, the focus ring and the single primary action per screen.
import {
  html, useState, useEffect, useRef,
  PageHeader, Card, Toolbar, Search, Segmented, Spacer, Button,
  Chip, Empty, ErrorBox, Skeleton, Popover, compact,
} from '../shared/kit.js';

/* ── helpers ─────────────────────────────────────────────────────────────── */

const RAIL = { ok: 'ok', cooldown: 'warn', error: 'err', disabled: 'off', pending: 'warn' };
const railOf = (s) => RAIL[s] || 'off';
const int = (n) => (Number.isFinite(Number(n)) ? Number(n).toLocaleString('en-US') : '—');
const msTxt = (n) => (n == null ? '—' : `${int(n)} ms`);

const STATES = [['populated', 'Populated'], ['loading', 'Loading'], ['empty', 'Empty'], ['error', 'Error']];

function StateSwitch({ value, onChange }) {
  return html`
    <label class="cr-state">
      <span>State</span>
      <select class="select" aria-label="Preview state" value=${value}
        onInput=${(e) => onChange(e.currentTarget.value)}>
        ${STATES.map(([v, l]) => html`<option value=${v}>${l}</option>`)}
      </select>
    </label>`;
}

function Kpis({ items, size }) {
  return html`
    <div class=${'cr-kpis' + (size ? ' ' + size : '')}>
      ${items.map((it) => html`
        <div class="cr-kpi" key=${it.k}>
          <div class="cr-k">${it.k}</div>
          <div class="cr-v num">${it.v}${it.u ? html`<span class="cr-u">${it.u}</span>` : null}</div>
          ${it.d ? html`<div class=${'cr-d' + (it.tone ? ' cr-' + it.tone : '')}>${it.d}</div>` : null}
        </div>`)}
    </div>`;
}

function FilterBtn({ count, open, onClick }) {
  return html`
    <button type="button" class="btn ghost cr-fbtn" aria-expanded=${open ? 'true' : 'false'}
      onMouseDown=${(e) => e.stopPropagation()} onClick=${onClick}>
      Filters${count ? ` (${count})` : ''}<span class="cr-caret" aria-hidden="true">▾</span>
    </button>`;
}

/** Arrow keys walk the list. The list itself holds focus; rows carry aria-selected. */
function useRailKeys({ items, selected, setSelected, onOpen }) {
  const ref = useRef(null);
  const onKeyDown = (e) => {
    const n = items.length;
    if (!n) return;
    const i = items.findIndex((x) => x.id === selected);
    let next = null;
    if (e.key === 'ArrowDown') next = i < 0 ? 0 : Math.min(i + 1, n - 1);
    else if (e.key === 'ArrowUp') next = i <= 0 ? n - 1 : i - 1;
    else if (e.key === 'Home') next = 0;
    else if (e.key === 'End') next = n - 1;
    else if (e.key === 'Escape') { e.preventDefault(); setSelected(null); return; }
    else if (e.key === 'Enter') {
      if (i < 0) return;
      e.preventDefault();
      if (onOpen) onOpen(items[i]);
      return;
    }
    if (next == null) return;
    e.preventDefault();
    const item = items[next];
    setSelected(item.id);
    const box = ref.current;
    const node = box && box.querySelector(`[data-id="${item.id}"]`);
    if (node && node.scrollIntoView) node.scrollIntoView({ block: 'nearest' });
  };
  return { ref, onKeyDown };
}

/* ── mock data ───────────────────────────────────────────────────────────── */

const REQUESTS = [
  { id: 'req_01HXR8QK4M2V', time: '14:32:07', created: 1765553527, status: 'ok', code: '200 ok',
    provider: 'anthropic-main', model: 'claude-sonnet-4.5', latency: 412, fallback: false,
    timing: [['queue', 18], ['upstream', 341], ['stream', 53]], tokens: { in: 1284, out: 642 },
    prompt: 'Summarise the incident thread into a status update for the on-call channel.',
    answer: 'Three regions recovered at 14:20. One provider is still out of rotation; the chain fell through as designed and no request failed.' },

  { id: 'req_01HXR8P2T9KD', time: '14:31:52', created: 1765553512, status: 'ok', code: '200 ok',
    provider: 'openai-eu', model: 'gpt-5-mini', latency: 638, fallback: false,
    timing: [['queue', 11], ['upstream', 596], ['stream', 31]], tokens: { in: 892, out: 311 },
    prompt: 'Rewrite this changelog entry as one sentence for the release notes.',
    answer: 'Provider weights now follow the live health rail instead of the static YAML order.' },

  { id: 'req_01HXR8N7C33Q', time: '14:31:44', created: 1765553504, status: 'cooldown', code: '429 then 200',
    provider: 'openai-eu', model: 'gpt-5-mini', latency: 1884, fallback: true,
    timing: [['queue', 610], ['upstream', 1214], ['stream', 60]], tokens: { in: 2210, out: 118 },
    prompt: 'Extract every error code from the attached log slice as a JSON list.',
    answer: '["429", "429", "529"]',
    note: 'First attempt hit the per-minute ceiling. The key cooled down for 41 s; the retry landed on the secondary connection.' },

  { id: 'req_01HXR8M1F7WA', time: '14:31:41', created: 1765553501, status: 'error', code: '502 refused',
    provider: 'local-vllm', model: 'qwen3-32b', latency: 6, fallback: false,
    timing: [['queue', 6], ['upstream', 0], ['stream', 0]], tokens: { in: 0, out: 0 },
    prompt: 'Classify these support tickets into five buckets.',
    answer: null,
    note: 'connection refused · 127.0.0.1:8000. The probe failed three times; the provider is out of rotation.' },

  { id: 'req_01HXR8K5A2RE', time: '14:31:12', created: 1765553472, status: 'ok', code: '200 ok',
    provider: 'anthropic-main', model: 'claude-haiku-4', latency: 233, fallback: false,
    timing: [['queue', 9], ['upstream', 205], ['stream', 19]], tokens: { in: 64, out: 9 },
    prompt: 'Reply with the single word: pong.',
    answer: 'pong' },

  { id: 'req_01HXR8J9B8NC', time: '14:30:58', created: 1765553458, status: 'ok', code: '200 ok',
    provider: 'anthropic-main', model: 'claude-sonnet-4.5', latency: 507, fallback: false,
    timing: [['queue', 22], ['upstream', 402], ['stream', 83]], tokens: { in: 3142, out: 1204 },
    prompt: 'Draft a migration checklist from the diff between v1.1 and v1.2.',
    answer: 'Nine steps. Two are blocking: the session table rename and the token budget default.' },

  { id: 'req_01HXR8H4D6LM', time: '14:30:31', created: 1765553431, status: 'cooldown', code: '429 then 200',
    provider: 'anthropic-main', model: 'claude-sonnet-4.5', latency: 921, fallback: false,
    timing: [['queue', 340], ['upstream', 512], ['stream', 69]], tokens: { in: 742, out: 208 },
    prompt: 'Turn these six bullet points into a two-paragraph summary.',
    answer: 'The router now treats health as a first-class signal, so a cooling provider stops absorbing traffic before it starts failing.',
    note: 'A burst above the steady rate queued for 340 ms. Under the ceiling again at 14:31:02.' },

  { id: 'req_01HXR8G8E1PV', time: '14:30:07', created: 1765553407, status: 'ok', code: '200 ok',
    provider: 'openai-eu', model: 'gpt-5-mini', latency: 377, fallback: false,
    timing: [['queue', 8], ['upstream', 341], ['stream', 28]], tokens: { in: 486, out: 97 },
    prompt: 'Name this cluster of failed probes in three words.',
    answer: 'DNS, not upstream.' },
];

const KPIS = [
  { k: 'Requests · 24 h', v: '18,432', d: '▲ 6.2% on yesterday', tone: 'ok' },
  { k: 'p95 latency', v: '412', u: ' ms', d: '▼ 38 ms on yesterday', tone: 'ok' },
  { k: 'Error rate', v: '0.42', u: '%', d: '17 of 4,102 today', tone: 'err' },
  { k: 'Spend · 24 h', v: '$4.18', d: '≈ $125 a month at this rate', tone: '' },
];

const PROVIDERS = [
  { id: 'anthropic-main', name: 'Anthropic · main', auth: 'OAuth', status: 'ok',
    health: 'serving traffic · weight 52', models: 6, requests: 9421, p95: 412, share: 52,
    connections: [
      { id: 'ac1', account: 'ops@nous.sh', key: 'sk-ant-…f7c2', priority: 1, cooldown: '—', status: 'ok' },
      { id: 'ac2', account: 'research@nous.sh', key: 'sk-ant-…1b90', priority: 2, cooldown: '—', status: 'ok' },
    ] },
  { id: 'openai-eu', name: 'OpenAI · eu-west', auth: 'API key', status: 'cooldown',
    health: 'cooling down · 41 s left', models: 9, requests: 4180, p95: 1884, share: 29,
    connections: [
      { id: 'oc1', account: 'eu-billing@nous.sh', key: 'sk-proj-…8d31', priority: 1, cooldown: '41 s', status: 'cooldown' },
      { id: 'oc2', account: 'eu-spare@nous.sh', key: 'sk-proj-…0ae7', priority: 2, cooldown: '—', status: 'ok' },
      { id: 'oc3', account: 'sandbox@nous.sh', key: 'sk-proj-…77c4', priority: 3, cooldown: '—', status: 'disabled' },
    ] },
  { id: 'local-vllm', name: 'Local vLLM · rack 3', auth: 'Local', status: 'error',
    health: 'connection refused · out of rotation', models: 3, requests: 986, p95: null, share: 11,
    connections: [
      { id: 'lc1', account: 'unix://gpu-3', key: 'no key', priority: 1, cooldown: '—', status: 'error' },
      { id: 'lc2', account: 'unix://gpu-4', key: 'no key', priority: 2, cooldown: '—', status: 'error' },
    ] },
  { id: 'gemini-backup', name: 'Gemini · backup', auth: 'API key', status: 'disabled',
    health: 'disabled by operator · last used 3 days ago', models: 4, requests: 214, p95: null, share: 8,
    connections: [
      { id: 'gc1', account: 'backup@nous.sh', key: 'AIza…9f2e', priority: 1, cooldown: '—', status: 'disabled' },
    ] },
];

const requestText = (r) => JSON.stringify({
  model: r.model, stream: true, temperature: 0.2, max_tokens: 900,
  messages: [{ role: 'user', content: r.prompt }],
}, null, 2);

const responseText = (r) => JSON.stringify(r.status === 'error'
  ? { id: r.id, provider: r.provider, error: { code: 502, message: r.note } }
  : {
      id: r.id, object: 'chat.completion', created: r.created, model: r.model, provider: r.provider,
      choices: [{ index: 0, finish_reason: 'stop', message: { role: 'assistant', content: r.answer } }],
      usage: { prompt_tokens: r.tokens.in, completion_tokens: r.tokens.out, total_tokens: r.tokens.in + r.tokens.out },
    }, null, 2);

/* ── detail pieces ───────────────────────────────────────────────────────── */

function TimingBar({ timing }) {
  const total = timing.reduce((s, [, v]) => s + v, 0) || 1;
  return html`
    <div class="cr-bar" role="img"
      aria-label=${timing.map(([k, v]) => `${k} ${v} milliseconds`).join(', ')}>
      ${timing.map(([k, v], i) => html`
        <i key=${k} class=${'cr-seg s' + i}
          style=${`width:${v === 0 ? 0 : Math.max(2, (v / total) * 100)}%`} />`)}
    </div>`;
}

function Payload({ r }) {
  const [tab, setTab] = useState('request');
  const [copied, setCopied] = useState(false);
  const text = tab === 'request' ? requestText(r) : responseText(r);
  const copy = () => {
    try { navigator.clipboard.writeText(text); } catch (e) { /* clipboard blocked in sandbox */ }
    setCopied(true);
    setTimeout(() => setCopied(false), 1600);
  };
  return html`
    <section class="cr-block">
      <div class="cr-bh">
        <h3 class="cr-h3">Payload</h3>
        <span class="spacer" />
        <${Segmented} value=${tab}
          options=${[{ value: 'request', label: 'Request' }, { value: 'response', label: 'Response' }]}
          onChange=${setTab} />
        <${Button} variant="ghost" onClick=${copy}>${copied ? 'Copied' : 'Copy'}</${Button}>
      </div>
      <pre class="cr-json">${text}</pre>
    </section>`;
}

function EmptyPane({ title, text, action }) {
  return html`
    <div class="cr-empty">
      <span class="cr-emptyrule" aria-hidden="true" />
      <h2>${title}</h2>
      <p>${text}</p>
      <div class="cr-keys">
        <span><kbd>↑</kbd><kbd>↓</kbd> move</span>
        <span><kbd>↵</kbd> open</span>
        <span><kbd>esc</kbd> clear</span>
      </div>
      ${action ? html`<div class="cr-emptyact">${action}</div>` : null}
    </div>`;
}

function BackLink({ label, onClick }) {
  return html`
    <button type="button" class="cr-back" onClick=${onClick}>
      <span class="cr-arrow" aria-hidden="true">←</span>${label}
    </button>`;
}

function RequestDetail({ r, onClear, onBack }) {
  const total = r.tokens.in + r.tokens.out;
  return html`
    <${BackLink} label="Activity" onClick=${onBack} />
    <header class="cr-dhead">
      <div class="cr-dhead-main">
        <div class="cr-eyebrow">${r.probe ? 'Probe · just now' : 'Request · ' + r.time}</div>
        <h2 class="mono">${r.id}</h2>
        <div class="cr-route">
          <span class="mono">${r.provider}</span><span class="sep">·</span>
          <span class="mono">${r.model}</span><span class="sep">·</span>
          <span>${msTxt(r.latency)} total</span>
          ${r.fallback ? html`<span class="sep">·</span><span class="cr-flag">fallback used</span>` : null}
        </div>
      </div>
      <span class=${'cr-status cr-' + railOf(r.status)}><i />${r.code}</span>
      <button type="button" class="cr-x" title="Clear selection" aria-label="Clear selection"
        onClick=${onClear}>×</button>
    </header>

    <div class="cr-dbody">
      ${r.note ? html`
        <div class=${'cr-note ' + (r.status === 'error' ? 'cr-err' : r.status === 'cooldown' ? 'cr-warn' : '')}>
          <span>${r.note}</span>
        </div>` : null}

      <section class="cr-block">
        <div class="cr-bh">
          <h3 class="cr-h3">Timing</h3>
          <span class="spacer" />
          <span class="cr-total num">${msTxt(r.latency)} total</span>
        </div>
        <${TimingBar} timing=${r.timing} />
        <ul class="cr-legend">
          ${r.timing.map(([k, v], i) => html`
            <li key=${k}><span class=${'cr-dot s' + i} aria-hidden="true" />
              <span class="cr-lk">${k}</span><span class="num">${v} ms</span></li>`)}
        </ul>
      </section>

      <section class="cr-block">
        <div class="cr-bh">
          <h3 class="cr-h3">Tokens</h3>
          <span class="spacer" />
          <span class="cr-total num">${compact(total)} total</span>
        </div>
        <div class="cr-tok">
          <div><div class="cr-k">prompt</div><div class="cr-v num">${int(r.tokens.in)}</div></div>
          <div><div class="cr-k">completion</div><div class="cr-v num">${int(r.tokens.out)}</div></div>
          <div><div class="cr-k">total</div><div class="cr-v num">${int(total)}</div></div>
        </div>
      </section>

      <${Payload} key=${r.id} r=${r} />
    </div>`;
}

/* ── screen 1: dashboard ─────────────────────────────────────────────────── */

function Dashboard() {
  const [demo, setDemo] = useState('populated');
  const [rows, setRows] = useState(REQUESTS);
  const [q, setQ] = useState('');
  const [tone, setTone] = useState('all');
  const [flt, setFlt] = useState({ slow: false, errors: false, fallback: false });
  const [pop, setPop] = useState(false);
  const [sel, setSel] = useState(REQUESTS[0].id);
  const [open, setOpen] = useState(false);
  const probes = useRef(0);

  const pool = demo === 'empty' ? [] : rows;
  const needle = q.trim().toLowerCase();
  const list = pool.filter((r) => {
    if (tone !== 'all' && r.status !== tone) return false;
    if (flt.errors && r.status !== 'error') return false;
    if (flt.slow && !(r.latency > 800)) return false;
    if (flt.fallback && !r.fallback) return false;
    if (needle && !`${r.provider} ${r.model} ${r.id}`.toLowerCase().includes(needle)) return false;
    return true;
  });
  const fCount = (flt.slow ? 1 : 0) + (flt.errors ? 1 : 0) + (flt.fallback ? 1 : 0);
  const cur = list.find((r) => r.id === sel) || null;
  const slowest = list.slice().sort((a, b) => (b.latency || 0) - (a.latency || 0))[0];

  const pick = (id) => { setSel(id); setOpen(true); };
  const keys = useRailKeys({ items: list, selected: sel, setSelected: setSel, onOpen: () => setOpen(true) });
  const clearFilters = () => {
    setQ(''); setTone('all');
    setFlt({ slow: false, errors: false, fallback: false });
  };

  const testRequest = () => {
    probes.current += 1;
    const n = probes.current;
    const d = new Date();
    const time = [d.getHours(), d.getMinutes(), d.getSeconds()]
      .map((x) => String(x).padStart(2, '0')).join(':');
    const row = {
      id: `req_probe${String(n).padStart(3, '0')}`, time, created: Math.floor(d.getTime() / 1000),
      status: 'ok', code: '200 ok', provider: 'anthropic-main', model: 'claude-haiku-4',
      latency: 187 + n * 11, fallback: false, probe: true,
      timing: [['queue', 11], ['upstream', 150 + n * 11], ['stream', 26]],
      tokens: { in: 64, out: 9 },
      prompt: 'Reply with the single word: pong.', answer: 'pong',
    };
    setRows((prev) => [row, ...prev]);
    setDemo('populated');
    pick(row.id);
  };

  const listBody = demo === 'loading'
    ? html`<div class="cr-pad"><${Skeleton} rows=${6} /></div>`
    : demo === 'error'
      ? html`<div class="cr-pad"><${ErrorBox} message="Control plane unreachable · 502 from /v1/requests"
          onRetry=${() => setDemo('populated')} /></div>`
      : list.length
        ? html`
          <div class="cr-list" role="listbox" tabindex="0" aria-label="Request log"
            aria-activedescendant=${cur ? 'cr-req-' + cur.id : null}
            ref=${keys.ref} onKeyDown=${keys.onKeyDown}>
            ${list.map((r) => html`
              <div key=${r.id} id=${'cr-req-' + r.id} data-id=${r.id} role="option"
                aria-selected=${r.id === sel ? 'true' : 'false'}
                class="cr-row" onClick=${() => pick(r.id)}>
                <span class=${'cr-rail cr-' + railOf(r.status)} aria-hidden="true" />
                <span class="cr-t num">${r.time}</span>
                <span class="cr-main">
                  <span class="cr-l1">${r.provider}</span>
                  <span class="cr-l2 mono">${r.model}</span>
                </span>
                <span class="cr-end">
                  <span class="cr-n num">${r.latency == null ? '—' : int(r.latency)}<span class="cr-u"> ms</span></span>
                  <span class="cr-l2 num">${compact(r.tokens.in + r.tokens.out)} tok</span>
                </span>
              </div>`)}
          </div>`
        : html`<${Empty} icon="search_off"
            text=${demo === 'empty' ? 'No requests in this window.' : 'No request matches this filter.'}
            action=${html`<${Button} variant="ghost" onClick=${clearFilters}>Clear filters</${Button}>`} />`;

  const detailBody = demo === 'loading'
    ? html`<div class="cr-dbody"><${Skeleton} rows=${5} /></div>`
    : demo === 'error'
      ? html`<div class="cr-dbody"><${ErrorBox} message="Request record failed to load · 502"
          onRetry=${() => setDemo('populated')} /></div>`
      : cur
        ? html`<${RequestDetail} r=${cur} onClear=${() => setSel(null)} onBack=${() => setOpen(false)} />`
        : html`<${EmptyPane}
            title=${demo === 'empty' ? 'Nothing to open' : 'No request selected'}
            text=${demo === 'empty'
              ? 'This window holds no traffic. Test a request to put one row in the register — the record lands here.'
              : 'Selection is empty. Click a row, or walk the register with the arrow keys. The record never covers the list.'}
            action=${slowest ? html`<${Button} variant="ghost"
              onClick=${() => pick(slowest.id)}>Open the slowest · ${msTxt(slowest.latency)}</${Button}>` : null} />`;

  return html`
    <div class=${'cr-page' + (open ? ' is-detail' : '')}>
      <${PageHeader} title="Dashboard"
        sub="Every request, the provider that served it, and what it cost. The record stays open beside the register."
        actions=${html`<${Button} variant="primary" onClick=${testRequest}>Test a request</${Button}>`} />

      <${Kpis} items=${KPIS} />

      <div class="cr-md">
        <div class="cr-listcard">
          <${Card} title="Activity" flush
            chip=${html`<span class="cr-count num">${list.length} of ${pool.length}</span>`}
            actions=${html`<${StateSwitch} value=${demo} onChange=${setDemo} />`}
            footer=${html`<span class="cr-hint"><kbd>↑</kbd><kbd>↓</kbd> select · <kbd>esc</kbd> clear · left rail = status</span>`}>
            <${Toolbar}>
              <${Search} value=${q} onInput=${setQ} placeholder="Provider, model or id" />
              <${Segmented} value=${tone}
                options=${[
                  { value: 'all', label: 'All' },
                  { value: 'ok', label: 'Ok' },
                  { value: 'cooldown', label: 'Cool' },
                  { value: 'error', label: 'Err' },
                ]}
                onChange=${setTone} />
              <span class="spacer" />
              <div class="cr-fwrap">
                <${FilterBtn} count=${fCount} open=${pop} onClick=${() => setPop((v) => !v)} />
                <${Popover} open=${pop} onClose=${() => setPop(false)}>
                  <label><input type="checkbox" checked=${flt.slow}
                    onInput=${(e) => setFlt({ ...flt, slow: e.currentTarget.checked })} /> Slower than 800 ms</label>
                  <label><input type="checkbox" checked=${flt.errors}
                    onInput=${(e) => setFlt({ ...flt, errors: e.currentTarget.checked })} /> Failed only</label>
                  <label><input type="checkbox" checked=${flt.fallback}
                    onInput=${(e) => setFlt({ ...flt, fallback: e.currentTarget.checked })} /> Used the fallback</label>
                </${Popover}>
              </div>
            </${Toolbar}>
            ${listBody}
          </${Card}>
        </div>

        <section class="cr-detail" aria-label="Request record">${detailBody}</section>
      </div>
    </div>`;
}

/* ── screen 2: providers ─────────────────────────────────────────────────── */

function ProviderDetail({ p, rows, confirm, note, onConfirm, onCancel, onRemove, onAdd, onClear, onBack }) {
  const live = rows.filter((c) => c.status === 'ok').length;
  return html`
    <${BackLink} label="Providers" onClick=${onBack} />
    <header class="cr-dhead">
      <div class="cr-dhead-main">
        <div class="cr-eyebrow">Provider</div>
        <div class="cr-htitle">
          <h2>${p.name}</h2>
          <${Chip} tone="acc">${p.auth}</${Chip}>
          <span class=${'cr-status cr-' + railOf(p.status)}><i />${p.status}</span>
        </div>
        <div class="cr-route">
          <span class="mono">${p.id}</span><span class="sep">·</span><span>${p.health}</span>
        </div>
      </div>
      <button type="button" class="cr-x" title="Clear selection" aria-label="Clear selection"
        onClick=${onClear}>×</button>
    </header>

    <div class="cr-dbody">
      <${Kpis} size="sm" items=${[
        { k: 'Models', v: int(p.models) },
        { k: 'Requests · 24 h', v: int(p.requests) },
        { k: 'p95', v: p.p95 == null ? '—' : int(p.p95), u: p.p95 == null ? '' : ' ms' },
        { k: 'Traffic share', v: int(p.share), u: '%' },
      ]} />

      <section class="cr-block">
        <div class="cr-bh">
          <h3 class="cr-h3">Connections</h3>
          <span class="spacer" />
          <span class="cr-total num">${live} of ${rows.length} keys live</span>
        </div>

        ${note ? html`<div class="cr-note cr-ok"><span>${note}</span></div>` : null}

        <div class="cr-cscroll">
          <table class="tbl cr-ctbl">
            <thead><tr>
              <th>Account</th><th>Key</th><th class="num">Priority</th><th>Cooldown</th>
              <th style="width:74px"></th>
            </tr></thead>
            <tbody>
              ${rows.flatMap((c) => [
                html`<tr key=${c.id}>
                  <td>
                    <span class=${'cr-rail-in cr-' + railOf(c.status)} aria-hidden="true" />
                    <span class="cr-acct">${c.account}</span>
                    ${c.status === 'pending' ? html`<span class="cr-pend">pending</span>` : null}
                  </td>
                  <td class="mono cr-key">${c.key}</td>
                  <td class="num"><span class="cr-mlabel">Priority </span>${c.priority}</td>
                  <td class=${'num ' + (c.cooldown !== '—' ? 'cr-cool' : 'muted')}>
                    <span class="cr-mlabel">Cooldown </span>${c.cooldown}</td>
                  <td><button type="button" class="cr-x cr-x-txt" title=${'Remove ' + c.key}
                    onClick=${() => onConfirm(c.id)}>Remove</button></td>
                </tr>`,
                confirm === c.id ? html`<tr key=${c.id + '-cf'} class="cr-cfrow">
                  <td colSpan="5">
                    <div class="cr-cf">
                      <span class="cr-warnmark" aria-hidden="true">!</span>
                      <span>Remove <b class="mono">${c.key}</b> from ${p.name}? In-flight requests finish; new ones skip this key.</span>
                      <span class="spacer" />
                      <button type="button" class="btn danger" onClick=${() => onRemove(c.id)}>Remove</button>
                      <button type="button" class="btn ghost" onClick=${onCancel}>Cancel</button>
                    </div>
                  </td>
                </tr>` : null,
              ])}
            </tbody>
          </table>
        </div>

        <div class="cr-panefoot">
          <span class="cr-help">Keys are encrypted at rest. Priority 1 is tried first.</span>
          <span class="spacer" />
          <${Button} variant="primary" onClick=${onAdd}>Add connection</${Button}>
        </div>
      </section>
    </div>`;
}

function Providers() {
  const [demo, setDemo] = useState('populated');
  const [q, setQ] = useState('');
  const [kind, setKind] = useState('all');
  const [flt, setFlt] = useState({ cooling: false, failing: false });
  const [pop, setPop] = useState(false);
  const [sel, setSel] = useState(PROVIDERS[0].id);
  const [open, setOpen] = useState(false);
  const [conns, setConns] = useState(() => Object.fromEntries(PROVIDERS.map((p) => [p.id, p.connections])));
  const [confirm, setConfirm] = useState(null);
  const [note, setNote] = useState(null);
  const seq = useRef(0);

  useEffect(() => {
    if (!note) return undefined;
    const t = setTimeout(() => setNote(null), 4200);
    return () => clearTimeout(t);
  }, [note]);

  const pool = demo === 'empty' ? [] : PROVIDERS;
  const needle = q.trim().toLowerCase();
  const list = pool.filter((p) => {
    if (kind === 'cloud' && p.auth === 'Local') return false;
    if (kind === 'local' && p.auth !== 'Local') return false;
    if (flt.cooling && p.status !== 'cooldown') return false;
    if (flt.failing && p.status !== 'error') return false;
    if (needle && !`${p.name} ${p.id} ${p.auth}`.toLowerCase().includes(needle)) return false;
    return true;
  });
  const fCount = (flt.cooling ? 1 : 0) + (flt.failing ? 1 : 0);
  const cur = list.find((p) => p.id === sel) || null;
  const rowsOf = (p) => conns[p.id] || [];
  const keys = useRailKeys({ items: list, selected: sel, setSelected: setSel, onOpen: () => setOpen(true) });

  const pick = (id) => { setSel(id); setConfirm(null); setOpen(true); };
  const clearFilters = () => { setQ(''); setKind('all'); setFlt({ cooling: false, failing: false }); };

  const refresh = () => {
    setDemo('loading');
    setTimeout(() => setDemo('populated'), 700);
  };

  const addConn = (p) => {
    seq.current += 1;
    const row = {
      id: `${p.id}-new${seq.current}`, account: 'new-key@nous.sh', key: 'sk-… pending',
      priority: rowsOf(p).length + 1, cooldown: '—', status: 'pending',
    };
    setConns((c) => ({ ...c, [p.id]: [...(c[p.id] || []), row] }));
    setNote('Connection added · run a probe before it takes traffic');
  };

  const removeConn = (p, id) => {
    setConns((c) => ({ ...c, [p.id]: (c[p.id] || []).filter((x) => x.id !== id) }));
    setConfirm(null);
    setNote('Connection removed · in-flight requests were allowed to finish');
  };

  const listBody = demo === 'loading'
    ? html`<div class="cr-pad"><${Skeleton} rows=${5} /></div>`
    : demo === 'error'
      ? html`<div class="cr-pad"><${ErrorBox} message="Control plane unreachable · 502 from /v1/providers"
          onRetry=${() => setDemo('populated')} /></div>`
      : list.length
        ? html`
          <div class="cr-list" role="listbox" tabindex="0" aria-label="Provider list"
            aria-activedescendant=${cur ? 'cr-prov-' + cur.id : null}
            ref=${keys.ref} onKeyDown=${keys.onKeyDown}>
            ${list.map((p) => html`
              <div key=${p.id} id=${'cr-prov-' + p.id} data-id=${p.id} role="option"
                aria-selected=${p.id === sel ? 'true' : 'false'}
                class="cr-row cr-prow" onClick=${() => pick(p.id)}>
                <span class=${'cr-rail cr-' + railOf(p.status)} aria-hidden="true" />
                <span class="cr-main">
                  <span class="cr-l1">${p.name}</span>
                  <span class="cr-l2">${p.auth.toLowerCase()} · ${p.models} models</span>
                </span>
                <span class="cr-end">
                  <span class="cr-n num">${int(p.requests)}</span>
                  <span class="cr-l2">req · 24 h</span>
                </span>
              </div>`)}
          </div>`
        : html`<${Empty} icon="dns"
            text=${demo === 'empty' ? 'No providers registered.' : 'No provider matches this filter.'}
            action=${html`<${Button} variant="ghost" onClick=${clearFilters}>Clear filters</${Button}>`} />`;

  const detailBody = demo === 'loading'
    ? html`<div class="cr-dbody"><${Skeleton} rows=${5} /></div>`
    : demo === 'error'
      ? html`<div class="cr-dbody"><${ErrorBox} message="Provider record failed to load · 502"
          onRetry=${() => setDemo('populated')} /></div>`
      : cur
        ? html`<${ProviderDetail} p=${cur} rows=${rowsOf(cur)} confirm=${confirm} note=${note}
            onConfirm=${setConfirm} onCancel=${() => setConfirm(null)}
            onRemove=${(id) => removeConn(cur, id)} onAdd=${() => addConn(cur)}
            onClear=${() => setSel(null)} onBack=${() => setOpen(false)} />`
        : html`<${EmptyPane}
            title=${demo === 'empty' ? 'No providers' : 'No provider selected'}
            text=${demo === 'empty'
              ? 'Nothing is registered. Add a provider to give the router somewhere to send traffic.'
              : 'Selection is empty. Pick a provider to see its keys, priority order and cooldown.'}
            action=${html`<${Button} variant="ghost"
              onClick=${() => setSel(list[0] ? list[0].id : null)}>Select the first provider</${Button}>`} />`;
  return html`
    <div class=${'cr-page' + (open ? ' is-detail' : '')}>
      <${PageHeader} title="Providers"
        sub="Health is a rail, not a badge. Select a provider to read its keys, priority order and cooldown."
        actions=${html`<${Button} variant="ghost" onClick=${refresh}>Refresh</${Button}>`} />

      <div class="cr-md">
        <div class="cr-listcard">
          <${Card} title="Registered" flush
            chip=${html`<span class="cr-count num">${list.length} of ${pool.length}</span>`}
            actions=${html`<${StateSwitch} value=${demo} onChange=${setDemo} />`}
            footer=${html`<span class="cr-hint"><kbd>↑</kbd><kbd>↓</kbd> select · <kbd>esc</kbd> clear · left rail = health</span>`}>
            <${Toolbar}>
              <${Search} value=${q} onInput=${setQ} placeholder="Name or auth" />
              <${Segmented} value=${kind}
                options=${[
                  { value: 'all', label: 'All' },
                  { value: 'cloud', label: 'Cloud' },
                  { value: 'local', label: 'Local' },
                ]}
                onChange=${setKind} />
              <span class="spacer" />
              <div class="cr-fwrap">
                <${FilterBtn} count=${fCount} open=${pop} onClick=${() => setPop((v) => !v)} />
                <${Popover} open=${pop} onClose=${() => setPop(false)}>
                  <label><input type="checkbox" checked=${flt.cooling}
                    onInput=${(e) => setFlt({ ...flt, cooling: e.currentTarget.checked })} /> Cooling down</label>
                  <label><input type="checkbox" checked=${flt.failing}
                    onInput=${(e) => setFlt({ ...flt, failing: e.currentTarget.checked })} /> Failing</label>
                </${Popover}>
              </div>
            </${Toolbar}>
            ${listBody}
          </${Card}>
        </div>

        <section class="cr-detail" aria-label="Provider record">${detailBody}</section>
      </div>
    </div>`;
}

export const screens = { dashboard: Dashboard, providers: Providers };