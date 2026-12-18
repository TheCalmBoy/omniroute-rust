// pages/home.js — Gateway Overview, Preact + htm (the one component model).
//
// Home answers three questions: is it healthy, how much is it being used,
// what needs attention? Recent requests are demoted to a recent-errors
// strip; the full log lives on the logs page.
//
// Data honesty: /v1/stats has no today-window/tokens/latency fields in
// production, so "today" KPIs come from the analytics dailyTrend's latest
// bucket and are labelled with that date; latency/error detail comes from
// the /v1/history sample and is labelled as a sample. Nothing is invented:
// a missing field renders "—" with the reason in the sub-label.
//
// NOTE for eris: this file must be added to the dashboard.rs embed list or
// production 404s it and falls back to legacy home (preview harness masks
// this by serving from disk).

import {
  html, useState, useApi, useApiOptional,
  PageHeader, Card, Button, Badge, DataTable, Empty, ErrorBox, Skeleton,
  Icon, Kpi, ShareBar, Sparkline, BarChart,
  fmtCompact, fmtExact, fmtPct,
} from '../ui/kit.js';

const arr = (v) => (Array.isArray(v) ? v : []);
const numOr = (v, d = null) => (v != null && Number.isFinite(Number(v)) ? Number(v) : d);
const go = (path) => () => { location.pathname = path; };
const msLabel = (n) => {
  const v = numOr(n);
  if (v == null) return '—';
  return v >= 1000 ? (v / 1000).toFixed(2) + 's' : Math.round(v) + ' ms';
};
const agoLabel = (ts) => {
  const t = numOr(ts);
  if (t == null) return '—';
  const s = Math.max(0, (Date.now() - (t < 1e12 ? t * 1000 : t)) / 1000);
  if (s < 60) return Math.round(s) + 's ago';
  if (s < 3600) return Math.round(s / 60) + 'm ago';
  if (s < 86400) return Math.round(s / 3600) + 'h ago';
  return Math.round(s / 86400) + 'd ago';
};
const percentile = (sorted, p) => {
  if (!sorted.length) return null;
  return sorted[Math.min(sorted.length - 1, Math.floor((p / 100) * sorted.length))];
};

const providerStatus = (r) => {
  if (r.enabled === false || r.active === false || r.hasKey === false || r.has_key === false) return 'disabled';
  if (numOr(r.cooldownMs ?? r.cooldown_ms, 0) > 0) return 'cooldown';
  if (r.last_error || r.error || r.health === 'error' || r.connected === false ||
      r.status === 'error' || r.status === 'failed') return 'error';
  return 'ok';
};
const STATUS_ORDER = { error: 0, cooldown: 1, ok: 2, disabled: 3 };
const STATUS_TONE = { error: 'err', cooldown: 'warn', ok: 'ok', disabled: '' };
const STATUS_LABEL = { error: 'error', cooldown: 'cooldown', ok: 'active', disabled: 'disabled' };

function Overview() {
  const analytics = useApi('/v1/usage/analytics');
  const stats = useApiOptional('/v1/stats');
  const providerStats = useApiOptional('/v1/stats/providers');
  const providers = useApiOptional('/v1/providers');
  const quotas = useApiOptional('/v1/provider-quotas');
  const comboHealth = useApiOptional('/v1/combo-health');
  const history = useApiOptional('/v1/history?days=1&limit=500');
  const [showAllProviders, setShowAllProviders] = useState(false);
  const reloadAll = () => {
    analytics.reload(); stats.reload(); providerStats.reload(); providers.reload();
    quotas.reload(); comboHealth.reload(); history.reload();
  };

  const trend = arr(analytics.data?.dailyTrend);
  const today = trend[trend.length - 1] || null;
  const yesterday = trend[trend.length - 2] || null;
  const delta = (cur, prev) => {
    const c = numOr(cur), p = numOr(prev);
    if (c == null || !p) return null;
    const pct = ((c - p) / p) * 100;
    return { text: `${pct >= 0 ? '▲' : '▼'} ${Math.abs(pct).toFixed(0)}% vs yesterday`,
      tone: pct >= 0 ? 'up' : 'down' };
  };
  const reqDelta = today && yesterday ? delta(today.requests, yesterday.requests) : null;
  const tokDelta = today && yesterday ? delta(today.totalTokens, yesterday.totalTokens) : null;

  const entries = arr(history.data?.entries);
  // dailyTrend buckets carry no errors field, so the error rate comes from
  // the last hour of the history sample and is labelled as a sample (the
  // cockpit slice in #23 keeps this errRate60 derivation).
  const rows60 = entries.filter((e) => numOr(e.ts_ms, 0) >= Date.now() - 3600000);
  const err60 = rows60.filter((e) => numOr(e.status, 0) >= 400).length;
  const errRate60 = rows60.length ? (err60 / rows60.length) * 100 : null;
  const latencies = entries.map((e) => numOr(e.latency_ms)).filter((v) => v != null)
    .sort((a, b) => a - b);
  const p50 = percentile(latencies, 50), p95 = percentile(latencies, 95);
  const hourBars = (() => {
    const bars = Array.from({ length: 24 }, (_, h) => ({ label: `${h}:00`, value: 0, errValue: 0 }));
    const start = new Date(); start.setHours(0, 0, 0, 0);
    for (const e of entries) {
      const t = numOr(e.ts_ms);
      if (t == null || t < start.getTime()) continue;
      const h = new Date(t).getHours();
      bars[h].value += 1;
      if (numOr(e.status, 0) >= 400) bars[h].errValue += 1;
    }
    return bars;
  })();
  const recentErrors = entries.filter((e) => numOr(e.status, 0) >= 400).slice(0, 5);

  const statRows = arr(providerStats.data?.providers);
  const listRows = arr(providers.data?.providers || providers.data);
  const healthRows = (statRows.length ? statRows : listRows)
    .map((r) => ({ ...r, _status: providerStatus(r) }))
    .sort((a, b) => STATUS_ORDER[a._status] - STATUS_ORDER[b._status] ||
      (numOr(b.requests, 0) - numOr(a.requests, 0)));
  const visibleProviders = showAllProviders ? healthRows : healthRows.slice(0, 6);
  const activeCount = healthRows.filter((r) => r._status === 'ok' || r._status === 'cooldown').length;

  const quotaRows = arr(quotas.data?.accounts)
    .map((a) => ({ ...a, pct: numOr(a.cutoff) ? (numOr(a.windowHits, 0) / a.cutoff) * 100 : null }))
    .sort((a, b) => (b.pct ?? -1) - (a.pct ?? -1));
  const degradedCombos = arr(comboHealth.data?.combos).filter((c) => {
    if (c.healthy === false) return true;
    const members = arr(c.model_status);
    return members.length && members.some((m) => m.reachable === false);
  });

  const attention = [];
  for (const r of healthRows) {
    if (r._status === 'cooldown') {
      attention.push({ tone: 'warn', icon: 'schedule',
        text: `${r.provider || r.name || r.id} in cooldown`,
        sub: `${Math.ceil(numOr(r.cooldownMs ?? r.cooldown_ms, 0) / 1000)}s remaining` });
    } else if (r._status === 'error') {
      attention.push({ tone: 'err', icon: 'error',
        text: `${r.provider || r.name || r.id} erroring`,
        sub: String(r.last_error || r.error || 'see providers').slice(0, 64) });
    }
  }
  for (const q of quotaRows) {
    if (q.severity === 'critical' || q.severity === 'warning') {
      attention.push({ tone: q.severity === 'critical' ? 'err' : 'warn', icon: 'speed',
        text: `Quota ${q.severity}: ${q.provider}`,
        sub: q.pct != null ? `${q.pct.toFixed(0)}% of window cutoff` : 'window hits near cutoff' });
    }
  }
  for (const c of degradedCombos) {
    const members = arr(c.model_status);
    const down = members.filter((m) => m.reachable === false).length;
    attention.push({ tone: 'warn', icon: 'hub',
      text: `Combo ${c.combo || c.name} degraded`,
      sub: members.length ? `${members.length - down}/${members.length} members reachable` : 'unhealthy' });
  }
  if (errRate60 != null && errRate60 >= 5) {
    attention.push({ tone: 'err', icon: 'trending_up',
      text: `Error rate ${fmtPct(errRate60)} in the last hour`,
      sub: `${fmtExact(err60)} errors in sample — open logs` });
  }

  const topModels = arr(analytics.data?.byModel)
    .slice().sort((a, b) => numOr(b.totalTokens, 0) - numOr(a.totalTokens, 0)).slice(0, 5);
  const modelTotal = topModels.reduce((s, m) => s + numOr(m.totalTokens, 0), 0);
  const uptime = numOr(stats.data?.uptime_s);
  const loadingMain = analytics.loading && !analytics.data;

  return html`
    <div class="ui-page">
      <${PageHeader} title="Overview"
        sub=${'Gateway health, usage and what needs attention' +
          (uptime != null ? ` · up ${Math.floor(uptime / 3600)}h ${Math.floor((uptime % 3600) / 60)}m` : '')}
        actions=${html`
          <${Button} icon="refresh" onClick=${reloadAll}>Refresh</${Button}>
          <${Button} variant="primary" icon="play_arrow" onClick=${go('/dashboard/playground')}>
            Send a test
          </${Button}>`} />

      ${analytics.error
        ? html`<${ErrorBox} message=${'Could not load usage from /v1/usage/analytics — ' + analytics.error}
            onRetry=${analytics.reload} />`
        : null}

      <div class="ui-kpi-grid" aria-label="Today at a glance">
        ${loadingMain
          ? html`<${Skeleton} rows=${2} /><${Skeleton} rows=${2} /><${Skeleton} rows=${2} /><${Skeleton} rows=${2} />`
          : html`
            <${Kpi} icon="swap_horiz" label=${today ? `Requests · ${today.date}` : 'Requests'}
              value=${fmtCompact(today?.requests ?? stats.data?.requests)}
              title=${fmtExact(today?.requests ?? stats.data?.requests)}
              sub=${today ? 'latest analytics day' : 'lifetime (no daily analytics)'}
              delta=${reqDelta?.text} deltaTone=${reqDelta?.tone}
              spark=${trend.length > 1
                ? html`<${Sparkline} values=${trend.map((d) => d.requests)} label="requests per day trend" />`
                : null} />
            <${Kpi} icon="token" label=${today ? `Tokens · ${today.date}` : 'Tokens'}
              value=${fmtCompact(today?.totalTokens ?? stats.data?.tokens)}
              title=${fmtExact(today?.totalTokens ?? stats.data?.tokens)}
              sub=${today
                ? `in ${fmtCompact(today.promptTokens)} · out ${fmtCompact(today.completionTokens)}`
                : 'lifetime (no daily analytics)'}
              delta=${tokDelta?.text} deltaTone=${tokDelta?.tone}
              spark=${trend.length > 1
                ? html`<${Sparkline} values=${trend.map((d) => d.totalTokens)} label="tokens per day trend" />`
                : null} />
            <${Kpi} icon="error" label="Error rate · 1h"
              value=${errRate60 != null ? fmtPct(errRate60) : '—'}
              tone=${errRate60 != null && errRate60 >= 5 ? 'err' : errRate60 != null && errRate60 >= 2 ? 'warn' : null}
              sub=${rows60.length
                ? `${fmtExact(err60)} errors · ${fmtExact(rows60.length)} sampled`
                : 'no history sample in the last hour'} />
            <${Kpi} icon="timer" label="Latency p50"
              value=${msLabel(p50)}
              sub=${p95 != null
                ? `p95 ${msLabel(p95)} · ${fmtExact(entries.length)}-request sample`
                : 'no history sample yet'} />`}
      </div>

      <div style="display:grid;grid-template-columns:repeat(auto-fit,minmax(min(340px,100%),1fr));gap:12px">
        <${Card} title="Throughput today" sub="Requests per hour · errors at the base"
          actions=${html`<${Button} variant="ghost" sm icon="analytics"
            onClick=${go('/dashboard/analytics')}>Usage</${Button}>`}>
          ${history.loading && !history.data
            ? html`<${Skeleton} rows=${3} />`
            : entries.length
              ? html`<${BarChart} bars=${hourBars} height=${110}
                  label=${`requests per hour today, ${fmtExact(entries.length)} sampled requests`} />
                <div class="ui-small ui-muted" style="display:flex;justify-content:space-between">
                  <span>00:00</span><span>sample of last ${fmtExact(entries.length)} requests</span><span>23:00</span>
                </div>`
              : html`<${Empty} icon="bar_chart" text="No requests in today's history sample yet." />`}
        </${Card}>

        <${Card} title="Needs attention"
          chip=${attention.length
            ? html`<${Badge} tone="warn">${attention.length}</${Badge}>`
            : html`<${Badge} tone="ok">clear</${Badge}>`}>
          ${attention.length
            ? html`<div class="ui-stack">
                ${attention.slice(0, 6).map((a, i) => html`
                  <div key=${i} style="display:flex;gap:8px;align-items:flex-start">
                    <${Icon} name=${a.icon} />
                    <div style="min-width:0">
                      <div>${a.text}</div>
                      <div class="ui-small ui-muted">${a.sub}</div>
                    </div>
                    <span style="margin-left:auto"><${Badge} tone=${a.tone}>${a.tone === 'err' ? 'error' : 'warning'}</${Badge}></span>
                  </div>`)}
              </div>`
            : html`<${Empty} icon="check_circle"
                text="Nothing needs attention — no cooldowns, quota warnings or degraded combos." />`}
        </${Card}>
      </div>

      <${Card} title="Provider health" flush
        chip=${html`<${Badge}>${activeCount} active</${Badge}>`}
        actions=${html`<${Button} variant="ghost" sm icon="dns"
          onClick=${go('/dashboard/providers')}>Manage</${Button}>`}
        footer=${healthRows.length > 6
          ? html`<div style="display:flex;align-items:center;justify-content:space-between;gap:8px">
              <span>showing ${visibleProviders.length} of ${healthRows.length} providers, worst first</span>
              <${Button} variant="ghost" sm icon=${showAllProviders ? 'expand_less' : 'expand_more'}
                onClick=${() => setShowAllProviders((v) => !v)}>
                ${showAllProviders ? 'Show less' : 'Show all'}
              </${Button}>
            </div>`
          : null}>
        ${(providerStats.loading || providers.loading) && !healthRows.length
          ? html`<${Skeleton} rows=${4} />`
          : html`<${DataTable}
              caption="Provider health, worst first"
              cols=${[
                { key: 'name', label: 'Provider' },
                { key: 'status', label: 'Status' },
                { key: 'requests', label: 'Requests', align: 'right' },
                { key: 'tokens', label: 'Tokens', align: 'right' },
                { key: 'latency', label: 'Avg latency', align: 'right' },
                { key: 'detail', label: 'Detail' },
              ]}
              rows=${visibleProviders}
              rowKey=${(r) => r.provider || r.id || r.name}
              empty=${html`<${Empty} icon="dns" text="No providers configured yet."
                action=${html`<${Button} variant="primary" icon="add"
                  onClick=${go('/dashboard/providers')}>Add a provider</${Button}>`} />`}
              render=${(r, c) => {
                if (c.key === 'name') return html`
                  <div style="display:flex;align-items:center;gap:8px;min-width:0">
                    <${Icon} name="dns" />
                    <span>${r.name || r.provider || r.id || '—'}</span>
                    ${numOr(r.in_flight ?? r.inFlight, 0) > 0
                      ? html`<${Badge} tone="accent">${r.in_flight ?? r.inFlight} in flight</${Badge}>` : null}
                  </div>`;
                if (c.key === 'status') return html`
                  <${Badge} tone=${STATUS_TONE[r._status]} dot>${STATUS_LABEL[r._status]}</${Badge}>`;
                if (c.key === 'requests') return html`
                  <span title=${fmtExact(r.requests)}>${fmtCompact(r.requests)}</span>`;
                if (c.key === 'tokens') {
                  const t = numOr(r.prompt_tokens ?? r.promptTokens, 0) +
                    numOr(r.completion_tokens ?? r.completionTokens, 0);
                  return html`<span title=${fmtExact(t)}>${t ? fmtCompact(t) : '—'}</span>`;
                }
                if (c.key === 'latency') return msLabel(r.avg_latency_ms ?? r.avgLatencyMs);
                if (c.key === 'detail') {
                  if (r._status === 'cooldown') {
                    return html`<span class="ui-small ui-muted">
                      ${Math.ceil(numOr(r.cooldownMs ?? r.cooldown_ms, 0) / 1000)}s cooldown</span>`;
                  }
                  const e = r.last_error || r.error;
                  return e
                    ? html`<span class="ui-small ui-muted" title=${String(e)}>${String(e).slice(0, 48)}</span>`
                    : html`<span class="ui-small ui-muted">ready</span>`;
                }
                return null;
              }} />`}
      </${Card}>

      <div style="display:grid;grid-template-columns:repeat(auto-fit,minmax(min(300px,100%),1fr));gap:12px">
        <${Card} title="Top models" sub="By tokens, analytics window"
          actions=${html`<${Button} variant="ghost" sm icon="analytics"
            onClick=${go('/dashboard/analytics')}>Usage</${Button}>`}>
          ${loadingMain
            ? html`<${Skeleton} rows=${4} />`
            : topModels.length
              ? html`<div class="ui-stack">
                  ${topModels.map((m) => html`
                    <${ShareBar} key=${m.model} label=${m.model}
                      value=${`${fmtCompact(m.totalTokens)} · ${modelTotal ? fmtPct((numOr(m.totalTokens, 0) / modelTotal) * 100, 0) : '—'}`}
                      pct=${modelTotal ? (numOr(m.totalTokens, 0) / modelTotal) * 100 : 0} />`)}
                </div>`
              : html`<${Empty} icon="model_training" text="No model usage in the analytics window yet." />`}
        </${Card}>

        <${Card} title="Quota headroom" sub="Window hits against cutoff"
          actions=${html`<${Button} variant="ghost" sm icon="speed"
            onClick=${go('/dashboard/quota')}>Quota</${Button}>`}>
          ${quotas.loading && !quotas.data
            ? html`<${Skeleton} rows=${4} />`
            : quotaRows.length
              ? html`<div class="ui-stack">
                  ${quotaRows.slice(0, 5).map((q) => html`
                    <${ShareBar} key=${q.provider} label=${q.provider}
                      value=${q.pct != null
                        ? `${fmtExact(q.windowHits)} / ${fmtExact(q.cutoff)} · ${q.pct.toFixed(0)}%`
                        : `${fmtExact(q.windowHits)} hits · no cutoff`}
                      pct=${q.pct ?? 0}
                      tone=${q.severity === 'critical' ? 'err' : q.severity === 'warning' ? 'warn' : null} />`)}
                </div>`
              : html`<${Empty} icon="speed" text="No provider quotas reported." />`}
        </${Card}>
      </div>

      ${recentErrors.length
        ? html`<${Card} title="Recent errors" flush
            chip=${html`<${Badge} tone="err">${recentErrors.length} shown</${Badge}>`}
            actions=${html`<${Button} variant="ghost" sm icon="terminal"
              onClick=${go('/dashboard/logs')}>Open logs</${Button}>`}>
            <${DataTable} caption="Recent errors" dense
              cols=${[
                { key: 'when', label: 'When', width: '92px' },
                { key: 'status', label: 'Status', width: '86px' },
                { key: 'model', label: 'Model / provider' },
                { key: 'latency', label: 'Latency', align: 'right', width: '92px' },
              ]}
              rows=${recentErrors}
              rowKey=${(r, i) => r.seq ?? i}
              render=${(r, c) => {
                if (c.key === 'when') return html`<span class="ui-muted">${agoLabel(r.ts_ms)}</span>`;
                if (c.key === 'status') return html`
                  <${Badge} tone=${numOr(r.status, 0) >= 500 ? 'err' : 'warn'}>${r.status}</${Badge}>`;
                if (c.key === 'model') return html`
                  <div style="min-width:0">
                    <div class="ui-mono" style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap"
                      title=${r.model || ''}>${r.model || '—'}</div>
                    <div class="ui-small ui-muted">${r.provider || '—'}${r.combo ? ' · ' + r.combo : ''}</div>
                  </div>`;
                if (c.key === 'latency') return msLabel(r.latency_ms);
                return null;
              }} />
          </${Card}>`
        : null}
    </div>`;
}

window.registerPage('home', {
  title: 'Overview',
  // The classic router calls body() and drops the string into #page; the
  // Preact page renders itself into a host element in after(). Legacy home
  // in app.js remains the fallback until this file is embedded + verified.
  body: () => '<div id="ui-home-root"></div>',
  after: async () => {
    const { render } = await import('preact');
    const host = document.getElementById('ui-home-root');
    if (!host) return;
    render(html`<${Overview} />`, host);
  },
});
