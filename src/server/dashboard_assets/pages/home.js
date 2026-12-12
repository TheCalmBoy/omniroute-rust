// pages/home.js — the Gateway Overview page, rebuilt in Preact + htm.
//
// This is the reference implementation for the post-migration pages: it shows
// the shape every other page follows — PageHeader, a single toolbar row, cards
// with real data, and the four mandatory states (loading / empty / error /
// populated).
//
// Loaded as an ES module (type="module" in index.html), so it registers through
// window.registerPage, which the classic boot script exposes.

import {
  html, useState, useEffect, useApi,
  PageHeader, Card, Toolbar, Search, Segmented, Spacer, Button, IconButton,
  Chip, DataTable, Empty, ErrorBox, Skeleton, Icon, compact,
} from '../ui/kit.js';

const pct = (n) => (n == null || !Number.isFinite(Number(n)) ? '—' : Number(n).toFixed(1) + '%');
const ms = (n) => (n == null || !Number.isFinite(Number(n)) ? '—' : Math.round(Number(n)) + ' ms');

const Kpi = ({ label, value, hint, tone }) => html`
  <div class="ui-card" style="padding:14px 16px">
    <div class="ui-eyebrow">${label}</div>
    <div style="display:flex;align-items:baseline;gap:8px;margin-top:6px">
      <div class="ui-num" style="font-size:22px;font-weight:650;letter-spacing:-.01em">${value}</div>
      ${hint ? html`<${Chip} tone=${tone}>${hint}</${Chip}>` : null}
    </div>
  </div>`;

/** Accepts the several shapes the gateway has used for provider rows. */
const providerRows = (providers, connections) => {
  const list = Array.isArray(providers) ? providers : providers?.providers || [];
  const conns = Array.isArray(connections) ? connections : connections?.connections || [];
  if (list.length) return list;
  return conns;
};

// The catalogue is unbounded (hundreds of providers on a real install), so the
// overview shows a worst-first slice and expands on request — never the whole list.
const PROVIDER_CAP = 12;
const ACTIVITY_CAP = 8;

/** One status per row, in the order the overview should show it. */
const providerStatus = (r) => {
  if (r.enabled === false || r.active === false || r.hasKey === false) return 'disabled';
  if (r.last_error || r.error || r.health === 'error' || Number(r.error_count ?? r.errors ?? 0) > 0) return 'error';
  if (Number(r.cooldownMs ?? r.cooldown_ms ?? 0) > 0 || r.cooldown_until || r.status === 'cooldown') return 'cooldown';
  if (r.connected === false || r.status === 'error' || r.status === 'failed') return 'error';
  return 'ok';
};

const STATUS_ORDER = { error: 0, cooldown: 1, ok: 2, disabled: 3 };
const STATUS_TONE = { error: 'err', cooldown: 'warn', ok: 'ok', disabled: '' };
const STATUS_LABEL = { error: 'error', cooldown: 'cooldown', ok: 'active', disabled: 'disabled' };

/** Worst-status-first, stable inside a status. */
const byWorstStatus = (rows) => rows
  .map((row, i) => ({ row, i, status: providerStatus(row) }))
  .sort((a, b) => (STATUS_ORDER[a.status] - STATUS_ORDER[b.status]) || (a.i - b.i));

/** Footer for a capped list: "showing 12 of 413 providers" + an in-place toggle. */
const Pager = ({ shown, total, noun, expanded, onToggle }) => html`
  <div style="display:flex;align-items:center;justify-content:space-between;gap:8px">
    <span>showing ${shown} of ${total} ${noun}</span>
    <${Button} variant="ghost" icon=${expanded ? 'expand_less' : 'expand_more'} onClick=${onToggle}>
      ${expanded ? 'Show less' : 'Show all'}
    </${Button}>
  </div>`;

function Overview() {
  const stats = useApi('/v1/stats');
  const providers = useApi('/v1/providers');
  const connections = useApi('/v1/provider-connections');
  const logs = useApi('/v1/logs?limit=8');

  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState('all');
  const [showAllProviders, setShowAllProviders] = useState(false);
  const [showAllActivity, setShowAllActivity] = useState(false);

  const allRows = byWorstStatus(providerRows(providers.data, connections.data));
  // Cap by worst status first, so the slice always leads with what is broken.
  const rows = showAllProviders ? allRows.map((x) => x.row) : allRows.slice(0, PROVIDER_CAP).map((x) => x.row);
  const activeCount = allRows.filter((x) => x.status === 'ok' || x.status === 'cooldown').length;
  const requests = stats.data?.requests_today ?? stats.data?.requests ?? stats.data?.total_requests;
  const tokens = stats.data?.tokens_today ?? stats.data?.tokens ?? stats.data?.total_tokens;
  const errors = stats.data?.errors_today ?? stats.data?.errors;
  const latency = stats.data?.avg_latency_ms ?? stats.data?.p50_ms ?? stats.data?.latency_ms;

  const logRows = (() => {
    const d = logs.data;
    const arr = Array.isArray(d) ? d : d?.logs || d?.entries || d?.requests || [];
    return arr.filter((l) => {
      const text = `${l.provider || ''} ${l.model || ''} ${l.path || ''}`.toLowerCase();
      if (query && !text.includes(query.toLowerCase())) return false;
      if (filter === 'errors') return Number(l.status) >= 400;
      if (filter === 'ok') return Number(l.status) < 400;
      return true;
    });
  })();

  // Traffic grows without bound too: the gateway can answer /v1/logs with a long
  // history no matter what limit was asked for, so the slice is capped here.
  const visibleLogs = showAllActivity ? logRows : logRows.slice(0, ACTIVITY_CAP);

  const loadingAny = stats.loading || providers.loading || connections.loading;
  const errorAny = stats.error || providers.error || connections.error;

  return html`
    <div class="ui-page">
      <${PageHeader}
        crumbs=${[{ label: 'Home', href: '/home' }, { label: 'Overview' }]}
        title="Overview"
        sub="Gateway health, traffic and routing state at a glance"
        actions=${html`
          <${Button} icon="refresh" onClick=${() => { stats.reload(); providers.reload(); connections.reload(); logs.reload(); }}>Refresh</${Button}>
          <${Button} variant="primary" icon="play_arrow" onClick=${() => { location.hash = ''; location.pathname = '/dashboard/playground'; }}>Send a test</${Button}>`}
      />

      ${errorAny
        ? html`<${ErrorBox} message=${stats.error || providers.error || connections.error}
            onRetry=${() => { stats.reload(); providers.reload(); connections.reload(); }} />`
        : null}

      <div style="display:grid;grid-template-columns:repeat(auto-fit,minmax(148px,1fr));gap:12px">
        ${loadingAny
          ? html`<${Skeleton} rows=${1} /><${Skeleton} rows=${1} /><${Skeleton} rows=${1} /><${Skeleton} rows=${1} />`
          : html`
            <${Kpi} label="Requests today" value=${compact(requests)} />
            <${Kpi} label="Tokens today" value=${compact(tokens)} />
            <${Kpi} label="Errors" value=${compact(errors)}
              hint=${Number(errors) > 0 ? 'needs a look' : 'clean'} tone=${Number(errors) > 0 ? 'err' : 'ok'} />
            <${Kpi} label="Median latency" value=${ms(latency)} />`}
      </div>

      <${Card} title="Providers"
        chip=${html`<${Chip}>${loadingAny ? '—' : activeCount} active</${Chip}>`}
        flush
        actions=${html`<${Button} variant="ghost" icon="dns"
          onClick=${() => { location.pathname = '/dashboard/providers'; }}>Manage</${Button}>`}
        footer=${allRows.length > PROVIDER_CAP
          ? html`<${Pager} shown=${rows.length} total=${allRows.length} noun="providers"
              expanded=${showAllProviders} onToggle=${() => setShowAllProviders((v) => !v)} />`
          : null}>
        ${loadingAny
          ? html`<${Skeleton} rows=${4} />`
          : html`<div style="overflow-x:auto"><${DataTable}
              cols=${[
                { key: 'name', label: 'Provider' },
                { key: 'status', label: 'Status' },
                { key: 'models', label: 'Models', align: 'right' },
                { key: 'requests', label: 'Requests', align: 'right' },
                { key: 'error', label: 'Last error' },
              ]}
              rows=${rows}
              rowKey=${(r, i) => r.id || r.provider || i}
              empty=${html`<${Empty} icon="dns" text="No providers configured yet."
                action=${html`<${Button} variant="primary" icon="add"
                  onClick=${() => { location.pathname = '/dashboard/providers'; }}>Add a provider</${Button}>`} />`}
              render=${(r, c) => {
                if (c.key === 'name') {
                  return html`<div style="display:flex;align-items:center;gap:8px">
                    <${Icon} name="dns" /><span>${r.name || r.provider || r.id || '—'}</span>
                    ${r.auth_kind || r.authKind
                      ? html`<${Chip}>${r.auth_kind || r.authKind}</${Chip}>` : null}
                  </div>`;
                }
                if (c.key === 'status') {
                  const s = providerStatus(r);
                  return html`<${Chip} tone=${STATUS_TONE[s]}>${STATUS_LABEL[s]}</${Chip}>`;
                }
                if (c.key === 'models') return html`${compact(r.models_count ?? r.models ?? 0)}`;
                if (c.key === 'requests') return html`${compact(r.requests ?? 0)}`;
                if (c.key === 'error') {
                  const e = r.last_error || r.error;
                  return e
                    ? html`<span class="ui-muted ui-small" title=${String(e)}>${String(e).slice(0, 48)}</span>`
                    : html`<span class="ui-muted ui-small">—</span>`;
                }
                return null;
              }} /></div>`}
      </${Card}>

      <${Card} title="Recent activity" flush
        footer=${logRows.length > ACTIVITY_CAP
          ? html`<${Pager} shown=${visibleLogs.length} total=${logRows.length} noun="events"
              expanded=${showAllActivity} onToggle=${() => setShowAllActivity((v) => !v)} />`
          : null}
        actions=${html`<${Button} variant="ghost" icon="terminal"
          onClick=${() => { location.pathname = '/dashboard/logs/traffic-inspector'; }}>Open logs</${Button}>`}>
        <${Toolbar}>
          <${Search} value=${query} onInput=${setQuery} placeholder="Filter by provider, model or path…" />
          <${Segmented} value=${filter} onChange=${setFilter} options=${[
            { value: 'all', label: 'All' },
            { value: 'ok', label: 'Success' },
            { value: 'errors', label: 'Errors' },
          ]} />
          <${Spacer} />
          <${IconButton} icon="download" title="Export" onClick=${() => { location.pathname = '/dashboard/log-export'; }} />
        </${Toolbar}>
        ${logs.loading
          ? html`<${Skeleton} rows=${5} />`
          : logs.error
            ? html`<${ErrorBox} message=${logs.error} onRetry=${logs.reload} />`
            : html`<div style="overflow-x:auto"><${DataTable}
                cols=${[
                  { key: 'time', label: 'Time', width: '92px' },
                  { key: 'status', label: 'Status', width: '86px' },
                  { key: 'provider', label: 'Provider / model' },
                  { key: 'latency', label: 'Latency', align: 'right', width: '92px' },
                  { key: 'tokens', label: 'Tokens', align: 'right', width: '92px' },
                ]}
                rows=${visibleLogs}
                rowKey=${(r, i) => r.id || i}
                empty=${html`<${Empty} icon="history" text="No requests match this filter." />`}
                render=${(r, c) => {
                  if (c.key === 'time') {
                    const t = r.time || r.created_at || r.ts;
                    const d = t ? new Date(typeof t === 'number' && t < 1e12 ? t * 1000 : t) : null;
                    return html`<span class="ui-mono ui-muted">${d && !isNaN(d) ? d.toLocaleTimeString() : '—'}</span>`;
                  }
                  if (c.key === 'status') {
                    const s = Number(r.status || r.status_code || 0);
                    return html`<${Chip} tone=${s >= 500 ? 'err' : s >= 400 ? 'warn' : 'ok'}>${s || '—'}</${Chip}>`;
                  }
                  if (c.key === 'provider') {
                    const p = r.provider || r.provider_id || '—';
                    const m = r.model || r.model_id || '';
                    return html`<div><div>${p}</div>
                      ${m ? html`<div class="ui-muted ui-small ui-mono">${m}</div>` : null}</div>`;
                  }
                  if (c.key === 'latency') return html`<span class="ui-num">${ms(r.latency_ms ?? r.duration_ms ?? r.ms)}</span>`;
                  if (c.key === 'tokens') {
                    const tin = r.prompt_tokens ?? r.tier_tokens ?? 0;
                    const tout = r.completion_tokens ?? 0;
                    return html`<span class="ui-num">${compact(tin + tout)}</span>`;
                  }
                  return null;
                }} /></div>`}
      </${Card}>
    </div>`;
}

window.registerPage('home', {
  title: 'Overview',
  // The classic router calls body() and drops the string into #page; the Preact
  // page renders itself into a host element in after().
  body: () => '<div id="ui-home-root"></div>',
  after: async () => {
    const { render } = await import('preact');
    const host = document.getElementById('ui-home-root');
    if (!host) return;
    render(html`<${Overview} />`, host);
  },
});
