// pages/home.js — Gateway Overview, Preact + htm (the one component model).
//
// Home is a live cockpit + money/quota board: usage summary up top, traffic
// right now, per-account quota windows with reset countdowns, OpenCode
// subscription, cache/compression savings, burn forecast, and what needs
// attention. Historical analytics lives on Usage; recent requests are
// demoted to a recent-errors strip.
//
// Exposure: /v1/account-quotas, /v1/opencode-usage, /v1/opencode-free,
// /v1/quotas (free/subscription lanes) and /v1/cache/health were returned
// by the backend and fetched by no page; they render here. Credential
// fingerprints, cache file paths and upstream URLs are never shown.
//
// Data honesty: /v1/stats has no today-window/tokens/latency fields in
// production, so "today" KPIs come from the analytics dailyTrend's latest
// bucket and are labelled with that date; latency/error detail comes from
// the /v1/history sample and is labelled as a sample. Nothing is invented:
// a missing field renders "—" with the reason in the sub-label.
//
// NOTE: this file must be added to the dashboard.rs embed list or
// production 404s it and falls back to legacy home (preview harness masks
// this by serving from disk).

import {
  html, useState, useEffect, useRef,
  PageHeader, Card, Button, Badge, DataTable, Empty, ErrorBox, Skeleton,
  Icon, Kpi, ShareBar, BarChart, CompactStat, CompactStatSection,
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
  const req = numOr(r.requests, 0), err = numOr(r.errors, 0);
  // A keyless-but-connected provider (local/base-url connection) is not
  // disabled, and neither is one that has actually served traffic in the
  // window; only a no-key, unconnected, idle row is.
  if (r.enabled === false || r.active === false) return 'disabled';
  if ((r.hasKey === false || r.has_key === false) && r.connected !== true && req === 0) {
    return 'disabled';
  }
  if (numOr(r.cooldownMs ?? r.cooldown_ms, 0) > 0) return 'cooldown';
  // /v1/stats/providers reports an errors count, not last_error: a provider
  // whose every request failed is erroring, not "active".
  if (r.last_error || r.error || r.health === 'error' || r.connected === false ||
      r.status === 'error' || r.status === 'failed' || (req > 0 && err >= req)) return 'error';
  // No traffic in the window proves configuration, not activity.
  return req > 0 ? 'ok' : 'configured';
};
const STATUS_ORDER = { error: 0, cooldown: 1, ok: 2, configured: 2, disabled: 3 };
const STATUS_TONE = { error: 'err', cooldown: 'warn', ok: 'ok', configured: '', disabled: '' };
const STATUS_LABEL = { error: 'error', cooldown: 'cooldown', ok: 'active', configured: 'configured', disabled: 'disabled' };

const fmtDur = (ms) => {
  const v = numOr(ms);
  if (v == null) return '—';
  if (v <= 0) return 'now';
  const s = Math.round(v / 1000);
  if (s < 60) return s + 's';
  if (s < 3600) return Math.round(s / 60) + 'm';
  if (s < 86400) return Math.floor(s / 3600) + 'h ' + Math.floor((s % 3600) / 60) + 'm';
  return Math.floor(s / 86400) + 'd ' + Math.floor((s % 86400) / 3600) + 'h';
};
const untilLabel = (ts) => {
  const t = numOr(ts);
  return t == null ? 'no reset reported' : 'resets in ' + fmtDur(t - Date.now());
};
const money = (v, cur) => {
  const n = numOr(v);
  if (n == null) return null;
  return (cur ? cur + ' ' : '') + n.toLocaleString('en-US', { maximumFractionDigits: 2 });
};

const quotaTone = (left) => left == null ? '' : left < 10 ? 'err' : left < 25 ? 'warn' : '';
const fmtN = (v) => { const n = numOr(v); return n == null ? '—'
  : n.toLocaleString('en-US', { maximumFractionDigits: 2 }); };
/* One window as the backend seam states it. Remaining percent only
   when reported (never derived from a learned floor or a ceiling);
   a reported ceiling shows used/ceiling with remaining unknown; a
   floor shows ≥floor. Anything else is unknown and collapses. */
const windowDisplay = (w) => {
  const name = w.name || '';
  const kindLabel = { rpm: 'req/min', tpm: 'tok/min', rph: 'req/hour',
    tph: 'tok/hour', rpd: 'req/day', tpd: 'tok/day', rpw: 'req/week',
    tpw: 'tok/week', rp_month: 'req/month', tp_month: 'tok/month',
    rps: 'req/sec', tps: 'tok/sec' }[name] || w.kind || name || 'window';
  const resets = w.resetsAtMs ?? w.resetAtMs;
  // G4-01: learned interval is provider-model pooled (intervalScope),
  // not this account's ceiling — never render it as the account's own.
  const pooled = w.learned === true && w.intervalScope === 'provider-model';
  const limit = pooled ? null : numOr(w.limit), used = numOr(w.used);
  const remaining = numOr(w.remaining), floor = numOr(w.limitLower);
  const floorOnly = floor != null && limit == null && numOr(w.limitUpper) == null;
  let pct = floorOnly ? null : numOr(w.remainingPercent);
  if (pct == null && !floorOnly && remaining != null && limit) {
    pct = Math.min(100, Math.max(0, remaining / limit * 100));
  }
  if (pct != null) return { kind: kindLabel, left: pct, resets,
    rank: 0, text: null,
    note: remaining != null && limit != null
      ? fmtN(remaining) + ' / ' + fmtN(limit) + (w.unit ? ' ' + w.unit : '') + ' left'
      : null };
  if (limit != null) return { kind: kindLabel, left: null, resets,
    rank: 1, text: (used != null ? fmtN(used) + ' / ' : '') + fmtN(limit),
    note: 'ceiling reported · remaining not reported' };
  if (floorOnly) return { kind: kindLabel, left: null, resets,
    rank: 2, text: '≥' + fmtN(floor),
    note: 'learned floor · no ceiling known' };
  if (pooled && used != null) return { kind: kindLabel, left: null,
    resets: w.resetsAtMs, rank: 1, text: fmtN(used),
    note: 'used · own ceiling unknown (provider ceiling is shared)' };
  if (remaining != null) return { kind: kindLabel, left: null,
    resets, rank: 1, text: fmtN(remaining),
    note: (w.unit ? w.unit + ' ' : '') + 'left · no total reported' };
  return { kind: kindLabel, left: null, resets, rank: 3,
    text: null, note: 'unknown' };
};
/* Lead with the binding window: lowest reported percent, then a
   reported ceiling, then learned rpm/tpm floors. Unknown windows
   collapse into one line instead of a wall of "— left". */
const tileWindows = (windows) => {
  const all = arr(windows).map(windowDisplay);
  const known = all.filter((w) => w.rank < 3).sort((a, b) =>
    a.rank - b.rank || ((a.left ?? 101) - (b.left ?? 101)));
  const unknown = all.length - known.length;
  return { shown: known.slice(0, 3), unknown,
    hiddenKnown: Math.max(0, known.length - 3) };
};
const QuotaWindow = ({ kind, left, resets, text, note }) => {
  const v = numOr(left);
  const tone = quotaTone(v);
  return html`<div class="ui-quota-window">
    <div class="ui-quota-kind">${kind}</div>
    <div class=${'ui-quota-left' + (tone ? ' ' + tone : '')}>${v != null
      ? html`${fmtPct(v, 0)}<small> left</small>` : (text || '—')}</div>
    ${v != null ? html`<div class="ui-quota-meter" role="img"
      aria-label=${kind + ' ' + fmtPct(v, 0) + ' left'}>
      <div class=${tone} style=${'width:' + Math.max(0, Math.min(100, v)) + '%'}></div>
    </div>` : null}
    ${note ? html`<div class="ui-quota-reset">${note}</div>` : null}
    <div class="ui-quota-reset">${untilLabel(resets)}</div>
  </div>`;
};
const QuotaTile = ({ title, meta, badge, error, windows }) => {
  const { shown, unknown, hiddenKnown } = tileWindows(windows);
  const worst = shown.map((w) => numOr(w.left)).filter((v) => v != null).sort((a, b) => a - b)[0] ?? null;
  const tone = quotaTone(worst);
  return html`<article class=${'ui-quota-tile' + (tone ? ' ' + tone : '')}>
    <div class="ui-quota-head"><span class="ui-quota-name" title=${title}>${title}</span>${badge || null}</div>
    ${meta ? html`<div class="ui-quota-meta">${meta}</div>` : null}
    ${error ? html`<div class="ui-quota-meta">${String(error).slice(0, 96)}</div>` : null}
    ${shown.length
      ? html`<div class="ui-quota-windows">${shown.map((w, i) => html`<${QuotaWindow} key=${w.kind + i} ...${w} />`)}</div>`
      : html`<div class="ui-quota-meta">no quota reading yet — unknown, not zero</div>`}
    ${unknown || hiddenKnown ? html`<div class="ui-quota-meta">${[
      hiddenKnown ? '+' + hiddenKnown + ' more window' + (hiddenKnown === 1 ? '' : 's') : null,
      unknown ? unknown + ' window' + (unknown === 1 ? '' : 's') + ' unknown' : null,
    ].filter(Boolean).join(' · ')} — see Quota</div>` : null}
  </article>`;
};

/* Home data hook. kit's useApi has no timeout and treats an HTTP 200
   {"error": ...} compute-failure body as data, so a hung endpoint stacked
   a new fetch every 30s tick and a failed compute rendered as an empty
   gateway. This hook stays in this file (kit is shared): 20s abort,
   one in-flight request per endpoint (reload while loading is a no-op),
   error bodies and malformed payloads land in the error state, and the
   previous data is kept so stale sections stay visible under the banner. */
const HOME_TIMEOUT_MS = 20000;
function useHomeApi(path, validate) {
  const [state, setState] = useState({ data: null, error: null, loading: true });
  const inFlight = useRef(false);
  const seq = useRef(0);
  const load = () => {
    if (inFlight.current) return;
    inFlight.current = true;
    const my = ++seq.current;
    setState((st) => ({ ...st, loading: true }));
    const ctl = typeof AbortController !== 'undefined' ? new AbortController() : null;
    const timer = ctl ? setTimeout(() => ctl.abort(), HOME_TIMEOUT_MS) : null;
    fetch(path, {
      signal: ctl ? ctl.signal : undefined,
    }).then(async (r) => {
      const data = await r.json().catch(() => null);
      // Keep the server's reason: "400 Bad Request" alone throws away
      // exactly what the operator needs (errorDetail, same fields
      // app.js errorDetailFrom reads).
      const errorDetail = data && (typeof data.error === 'string' ? data.error
        : (data.error && data.error.message) || data.detail || data.message);
      if (!r.ok) throw new Error(errorDetail ? `${errorDetail} (HTTP ${r.status})`
        : `HTTP ${r.status}${r.statusText ? ' ' + r.statusText : ''}`);
      // A 200 compute-failure body is an error, not empty data; a
      // bare detail/message on a successful payload is not.
      if (data && (data.error || data.ok === false) && errorDetail) {
        throw new Error(String(errorDetail));
      }
      return data;
    }).then((data) => {
      const bad = validate ? validate(data) : null;
      if (bad) throw new Error(bad);
      if (my === seq.current) setState({ data, error: null, loading: false });
    }).catch((e) => {
      const msg = e && e.name === 'AbortError'
        ? 'timed out after ' + (HOME_TIMEOUT_MS / 1000) + 's'
        : (e && e.message) || 'request failed';
      if (my === seq.current) {
        setState((st) => ({ data: st.data, error: msg, loading: false }));
      }
    }).finally(() => {
      if (timer) clearTimeout(timer);
      if (my === seq.current) inFlight.current = false;
    });
  };
  useEffect(() => { load(); return () => { seq.current += 1; inFlight.current = false; }; }, []);
  return { ...state, failed: !!state.error, reload: load };
}
const needEntries = (d) => (d && Array.isArray(d.entries) ? null : 'history unavailable');
const needAnalytics = (d) => (d && (Array.isArray(d.dailyTrend) ||
  (d.summary && typeof d.summary === 'object')) ? null : 'analytics unavailable');
const needQuotaSummary = (d) => (d && (Array.isArray(d.accounts) ||
  (d.summary && typeof d.summary === 'object') ||
  (d.totals && typeof d.totals === 'object')) ? null : 'provider quotas unavailable');
const needAccountQuotas = (d) => (d && Array.isArray(d.groups)
  ? null : 'account quotas unavailable');

function Overview() {
  const analytics = useHomeApi('/v1/usage/analytics', needAnalytics);
  const stats = useHomeApi('/v1/stats');
  const providerStats = useHomeApi('/v1/stats/providers?range=7');
  const providers = useHomeApi('/v1/providers');
  const quotas = useHomeApi('/v1/provider-quotas', needQuotaSummary);
  const accountQuotas = useHomeApi('/v1/account-quotas', needAccountQuotas);
  const opencodeUsage = useHomeApi('/v1/opencode-usage');
  const opencodeFree = useHomeApi('/v1/opencode-free');
  const lanes = useHomeApi('/v1/quotas');
  const cacheHealth = useHomeApi('/v1/cache/health');
  const comboHealth = useHomeApi('/v1/combo-health');
  const authMe = useHomeApi('/v1/auth/me');
  const gatewaySettings = useHomeApi('/v1/settings');
  /* days counts whole UTC days (1 = today UTC): east of UTC the last
     hour of traffic is still "yesterday" for the first hours after local
     midnight, so days=1 read zero every night. Fetch 2 UTC days and let
     the client-side time filters below pick the real windows; the
     500-row newest-first cap is unchanged. */
  const history = useHomeApi('/v1/history?days=2&limit=500', needEntries);
  const [showAllProviders, setShowAllProviders] = useState(false);
  const [showAllQuota, setShowAllQuota] = useState(false);
  const [updatedAt, setUpdatedAt] = useState(0);
  const parts = [analytics, stats, providerStats, providers, quotas,
    accountQuotas, opencodeUsage, opencodeFree, lanes, cacheHealth,
    comboHealth, history, authMe, gatewaySettings];
  const anyLoading = parts.some((r) => r.loading);
  const reloadAll = () => { parts.forEach((r) => r.reload()); };
  /* The stamp advances when a load cycle settles with at least the core
     usage/history data fresh — never at reload start, and never when
     everything failed (the banner says unknown instead). */
  const wasLoading = useRef(true);
  useEffect(() => {
    if (wasLoading.current && !anyLoading && (!analytics.error || !history.error)) {
      setUpdatedAt(Date.now());
    }
    wasLoading.current = anyLoading;
  }, [anyLoading]);
  /* Home is a live board: refresh every 30s while visible instead of
     silently going stale until a manual Refresh. reload() bypasses the
     10s client cache, so each tick is a real fetch. */
  useEffect(() => {
    const t = setInterval(() => {
      if (!document.hidden) reloadAll();
    }, 30000);
    return () => clearInterval(t);
  }, []);

  const trend = arr(analytics.data?.dailyTrend);
  const today = trend[trend.length - 1] || null;
  const entries = arr(history.data?.entries);
  const writer = history.data?.writer || null;
  const latencies = entries.map((e) => numOr(e.latency_ms)).filter((v) => v != null)
    .sort((a, b) => a - b);
  const p50 = percentile(latencies, 50), p95 = percentile(latencies, 95);

  // Live rates from the history sample. If the 500-row sample is full and
  // spans less than the window, the rate is a floor and labelled "≥".
  const rate = (windowMin) => {
    const cutoff = Date.now() - windowMin * 60000;
    const rows = entries.filter((e) => numOr(e.ts_ms, 0) >= cutoff);
    if (!rows.length) return { req: 0, tok: 0, err: 0, rows: 0, floor: false };
    const oldest = Math.min(...rows.map((e) => numOr(e.ts_ms, Date.now())));
    const spanMin = Math.max(1, (Date.now() - oldest) / 60000);
    const denom = entries.length >= 500 ? Math.min(windowMin, spanMin) : windowMin;
    const tok = rows.reduce((s, e) => s + numOr(e.prompt_tokens, 0) + numOr(e.completion_tokens, 0), 0);
    return {
      req: rows.length / denom, tok: tok / denom,
      err: rows.filter((e) => numOr(e.status, 0) >= 400).length,
      rows: rows.length, floor: entries.length >= 500 && spanMin < windowMin,
    };
  };
  const live15 = rate(15), live60 = rate(60);
  const errRate60 = live60.rows ? (live60.err / live60.rows) * 100 : null;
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
  const todayStart = (() => { const d = new Date(); d.setHours(0, 0, 0, 0); return d.getTime(); })();
  const todayCount = entries.filter((e) => numOr(e.ts_ms, 0) >= todayStart).length;
  const sampleCacheRead = entries.reduce((s, e) => s + numOr(e.cache_read_tokens, 0), 0);
  const sampleSaved = entries.reduce((s, e) => s + numOr(e.tokens_saved, 0), 0);
  const sampleCompressed = entries.filter((e) => e.compressed).length;

  const statRows = arr(providerStats.data?.providers);
  const listRows = arr(providers.data?.providers || providers.data);
  /* Idle-but-configured providers have no 7d traffic row; keep them
     visible instead of silently dropping them from health. */
  const statNames = new Set(statRows.map((r) => r.provider || r.name || r.id));
  const idleRows = statRows.length
    ? listRows.filter((r) => !statNames.has(r.provider || r.name || r.id)) : [];
  const healthRows = (statRows.length ? statRows.concat(idleRows) : listRows)
    .map((r) => ({ ...r, _status: providerStatus(r) }))
    .sort((a, b) => STATUS_ORDER[a._status] - STATUS_ORDER[b._status] ||
      (numOr(b.requests, 0) - numOr(a.requests, 0)));
  const visibleProviders = showAllProviders ? healthRows : healthRows.slice(0, 6);
  const activeCount = healthRows.filter((r) => r._status === 'ok').length;
  const configuredCount = healthRows.filter((r) => r._status === 'configured').length;
  const cooldownCount = healthRows.filter((r) => r._status === 'cooldown').length;
  const errorCount = healthRows.filter((r) => r._status === 'error').length;
  const disabledCount = healthRows.filter((r) => r._status === 'disabled').length;
  const isFreeLaneRow = (r) => ['opencode', 'opencode-zen'].includes(r.provider || r.id || r.name);
  const healthFromList = !statRows.length && listRows.length > 0;
  const inFlight = healthRows.reduce((s, r) =>
    s + numOr(r.in_flight ?? r.inFlight ?? r.concurrent, 0), 0);
  /* A failed load with no earlier data is unknown, never empty/zero:
     stale data from an earlier successful load still renders. */
  const unknownSource = (r) => r.failed && !r.data;
  const providerUnknown = !healthRows.length &&
    (unknownSource(providerStats) || unknownSource(providers));
  const inFlightUnknown = providerUnknown;

  // Per-credential quota windows (never fetched before this slice).
  const accountRows = arr(accountQuotas.data?.groups).flatMap((g) =>
    arr(g.accounts).map((a) => ({
      label: arr(a.accounts).map((x) => x.account).filter(Boolean).join(', ') ||
        arr(a.providers).join(', ') || 'account',
      providers: arr(a.providers).join(', '),
      windows: arr(a.windows).concat(
        a.freeRequests && !arr(a.windows).some((w) => w && w.name === 'free models')
          ? [{ kind: 'daily', name: 'free models', unit: 'requests',
              used: a.freeRequests.used, limit: a.freeRequests.limit,
              remaining: a.freeRequests.remaining }] : [],
        (a.limit != null || a.limitRemaining != null)
          && !arr(a.windows).some((w) => w && w.name === 'key limit')
          ? [{ kind: a.limitReset || 'cap', name: 'key limit',
              unit: String(a.currency || 'usd').toLowerCase(),
              limit: a.limit, remaining: a.limitRemaining,
              used: a.limit != null && a.limitRemaining != null
                ? Math.max(0, a.limit - a.limitRemaining) : null }] : []),
      source: a.source, error: a.error,
      balance: money(a.balance ?? a.manualBalance, a.currency),
      manual: a.balance == null && a.manualBalance != null,
      fetchedAtMs: numOr(a.fetchedAtMs),
    })));
  // A window whose reset instant already passed is history, not a
  // current reading: its percent must not drive the lowest-remaining
  // badge/attention line. No reset reported = unknown expiry, stays
  // eligible — expiry is never invented.
  const windowCurrent = (w) => { const raw = w && (w.resetsAtMs ?? w.resetAtMs);
    const reset = typeof raw === 'boolean' ? null : numOr(raw);
    return !(reset != null && reset > 0 && reset <= Date.now()); };
  const lowestRemaining = accountRows.flatMap((a) => a.windows)
    .filter(windowCurrent)
    .map((w) => windowDisplay(w).left).filter((v) => v != null)
    .sort((a, b) => a - b)[0] ?? null;

  const sub = opencodeUsage.data?.usage || lanes.data?.opencodeSubscription || null;
  const subWindows = ['rolling', 'weekly', 'monthly']
    .map((kind) => {
      const w = sub?.[kind];
      if (!w) return null;
      return { kind, used: numOr(w.used_percent ?? w.usedPercent),
        resets: numOr(w.resets_at_ms ?? w.resetsAtMs), status: w.status };
    }).filter(Boolean);
  const gatedMs = numOr(opencodeUsage.data?.gatedForMs ?? sub?.gatedForMs, 0);

  const free = opencodeFree.data || null;
  const freeCreds = arr(free?.budget?.credentials);
  const freeExhausted = freeCreds.filter((c) => c.exhausted).length;

  const dedup = cacheHealth.data?.dedup || null;
  const historyUnknown = !!history.error && !history.data;
  const savingsUnknown = !dedup && historyUnknown;
  const quotaSummary = quotas.data?.summary || quotas.data?.totals || null;
  const degradedCombos = arr(comboHealth.data?.combos).filter((c) => {
    if (c.healthy === false) return true;
    const members = arr(c.model_status);
    return members.length && members.some((m) => m.reachable === false);
  });

  /* First-run setup state. Each flag is only true on a known reading:
     a failed/loading fetch is unknown, never "fine" and never "broken".
     api_auth 'open' means no enabled key and no env key, and inference
     is refused (401) in that state. The built-in OpenCode free lane is
     seeded, not a provider the user added. */
  const builtInIds = new Set(listRows
    .filter((r) => (r.keyless === true || r.builtIn === true) && r.hasKey !== true)
    .map((r) => r.id || r.provider || r.name));
  // Traffic rows carry no keyless flag, so match them by provider id too.
  const isBuiltInLane = (r) => r.hasKey !== true
    && (r.keyless === true || r.builtIn === true
      || builtInIds.has(r.id || r.provider || r.name));
  const builtInRows = listRows.filter(isBuiltInLane);
  const ownProviders = listRows.filter((r) => !isBuiltInLane(r));
  const defaultPassword = authMe.data?.using_default_password === true;
  const noApiKey = gatewaySettings.data?.api_auth === 'open';
  const noOwnProvider = !!providers.data && ownProviders.length === 0;
  const setupNeeded = defaultPassword || noApiKey || noOwnProvider;
  const setupChecking = !setupNeeded && [authMe, gatewaySettings, providers]
    .some((r) => r.loading && !r.data && !r.error);

  const attention = [];
  if (defaultPassword) {
    attention.push({ tone: 'err', icon: 'lock',
      text: 'The default admin password is still active',
      sub: 'change it before anyone else can reach this dashboard',
      action: { label: 'Change password', path: '/dashboard/settings/security' } });
  }
  if (noOwnProvider) {
    attention.push({ tone: 'err', icon: 'dns',
      text: 'No provider of your own yet',
      sub: builtInRows.length
        ? 'only the built-in OpenCode free lane is available — add a provider account to use your own models'
        : 'add a provider account so the gateway has models to call',
      action: { label: 'Add a provider', path: '/dashboard/providers' } });
  }
  if (noApiKey) {
    attention.push({ tone: 'err', icon: 'key',
      text: 'Inference is refused — no API key yet',
      sub: 'model calls get 401 until you create an API key',
      action: { label: 'Create an API key', path: '/dashboard/api-manager' } });
  }
  for (const r of healthRows) {
    if (r._status === 'cooldown') {
      attention.push({ tone: 'warn', icon: 'schedule',
        text: `${r.provider || r.name || r.id} in cooldown`,
        sub: `${fmtDur(numOr(r.cooldownMs ?? r.cooldown_ms, 0))} remaining` });
    } else if (r._status === 'error') {
      attention.push({ tone: 'err', icon: 'error',
        text: `${r.provider || r.name || r.id} erroring`,
        sub: String(r.last_error || r.error ||
          (numOr(r.errors, 0) > 0
            ? `${fmtExact(r.errors)} of ${fmtExact(r.requests)} requests failed`
            : 'see providers')).slice(0, 64) });
    }
  }
  if (lowestRemaining != null && lowestRemaining < 25) {
    attention.push({ tone: lowestRemaining < 10 ? 'err' : 'warn', icon: 'speed',
      text: `Lowest account quota ${fmtPct(lowestRemaining, 0)} remaining`,
      sub: 'see Quota' });
  }
  if (gatedMs > 0) {
    attention.push({ tone: 'warn', icon: 'pause_circle',
      text: 'OpenCode subscription quota gated',
      sub: `parked for ${fmtDur(gatedMs)}` });
  }
  if (freeExhausted) {
    attention.push({ tone: 'warn', icon: 'battery_alert',
      text: `${freeExhausted} free-lane credential${freeExhausted === 1 ? '' : 's'} exhausted`,
      sub: free?.budget?.windowResetAtMs
        ? 'window ' + untilLabel(free.budget.windowResetAtMs) : 'see quota page' });
  }
  if (writer && numOr(writer.dropped, 0) > 0) {
    attention.push({ tone: 'err', icon: 'history',
      text: `History dropped ${fmtExact(writer.dropped)} records`,
      sub: 'history is incomplete' });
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
      sub: `${fmtExact(live60.err)} errors — open logs` });
  }

  /* Optional endpoints that failed: their sections are unknown, not
     healthy/clear. Name them instead of rendering empty-as-good. */
  const failedParts = [
    ['gateway stats', stats], ['provider traffic (7d)', providerStats],
    ['provider list', providers], ['provider quotas', quotas],
    ['account quotas', accountQuotas], ['OpenCode usage', opencodeUsage],
    ['OpenCode free lane', opencodeFree], ['quota lanes', lanes],
    ['cache health', cacheHealth], ['combo health', comboHealth],
    ['recent history', history], ['sign-in state', authMe],
    ['gateway settings', gatewaySettings],
  ].filter(([, r]) => r.failed).map(([name]) => name);
  const attentionUnknown = failedParts.length > 0;
  /* First paint is not an all-clear: while a part has neither data nor
     an error yet, attention is still being checked. A refresh that
     already has data keeps the settled verdict instead of flickering. */
  const attentionLoading = parts.some((r) => r.loading && !r.data && !r.error);
  /* Backend totals have no unknown bucket (unknown-severity accounts
     increment only total), so derive it; never let the badges sum to
     less than the account count or wear green at zero. */
  const quotaUnknown = quotaSummary
    ? Math.max(0, numOr(quotaSummary.total, 0) - numOr(quotaSummary.critical, 0)
      - numOr(quotaSummary.warning, 0) - numOr(quotaSummary.healthy, 0))
    : 0;
  const quotaAccountRows = arr(quotas.data?.accounts);
  const quotaDisabled = quotaAccountRows.filter((a) => a
    && (a.enabled === false || a.hasKey === false
      || ['disabled', 'no-credential', 'not-connected'].includes(a.verdict))).length;
  const quotaStatusReason = [...new Set(arr(quotas.data?.accounts)
    .map((a) => a && typeof a.quotaStatus === 'string' ? a.quotaStatus.trim() : '')
    .filter(Boolean))][0] || null;

  const summary = analytics.data?.summary || {};
  /* Analytics defaults to range=all: the "window" figures below are
     all retained history unless the response says otherwise. Name
     the scope instead of a bare "window". */
  const usageScope = (() => {
    const range = analytics.data?.range;
    if (range === 'all') {
      const days = numOr(analytics.data?.source?.retentionDays);
      return 'all retained history' + (days ? ` · ${fmtExact(days)}d retention` : '');
    }
    if (!range) return 'window';
    if (range === '24h' || range === '1d') return 'last 24 hours';
    return 'last ' + String(range).replace(/d$/, ' days');
  })();
  const usageScopeShort = usageScope.startsWith('all retained')
    ? 'all retained' : usageScope;
  const periodTokens = trend.reduce((s2, d) => s2 + numOr(d.totalTokens, 0), 0);
  const periodReqs = trend.reduce((s2, d) => s2 + numOr(d.requests, 0), 0);
  const periodIn = trend.reduce((s2, d) => s2 + numOr(d.promptTokens ?? d.inputTokens, 0), 0);
  const periodOut = trend.reduce((s2, d) => s2 + numOr(d.completionTokens ?? d.outputTokens, 0), 0);
  // dailyTrend buckets carry no errors or cache-token fields. Window errors
  // derive from the analytics summary (same window); cache reads only exist
  // per history entry, so they stay in the labelled sample figure below.
  const summaryReqs = numOr(summary.totalRequests);
  const summaryOk = numOr(summary.successfulRequests);
  const periodErrs = summaryReqs != null && summaryOk != null
    ? Math.max(0, summaryReqs - summaryOk) : null;
  const topProvider = arr(analytics.data?.byProvider).slice()
    .sort((a, b) => numOr(b.totalTokens, 0) - numOr(a.totalTokens, 0))[0] || null;
  const topModels = arr(analytics.data?.byModel)
    .slice().sort((a, b) => numOr(b.totalTokens, 0) - numOr(a.totalTokens, 0)).slice(0, 5);
  const modelTotal = arr(analytics.data?.byModel).reduce((s, m) => s + numOr(m.totalTokens, 0), 0);
  const uptime = numOr(stats.data?.uptime_s);
  const loadingMain = analytics.loading && !analytics.data;
  const copyEndpoint = async () => {
    const url = location.origin + '/v1';
    let copied = false;
    try { await navigator.clipboard.writeText(url); copied = true; } catch (e) { copied = false; }
    if (typeof window.toast === 'function') {
      window.toast(copied ? 'endpoint copied: ' + url
        : 'could not copy — endpoint is ' + url, copied);
    }
  };
  const grid2 = 'display:grid;grid-template-columns:repeat(auto-fit,minmax(min(340px,100%),1fr));gap:12px';

  const attentionCard = html`
    <${Card} title="Needs attention"
      chip=${attention.length
        ? html`<${Badge} tone="warn">${attention.length}</${Badge}>`
        : attentionUnknown
          ? html`<${Badge} tone="warn">unknown</${Badge}>`
          : attentionLoading
            ? html`<${Badge}>checking</${Badge}>`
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
                <span style="margin-left:auto;display:flex;gap:8px;align-items:center">
                  ${a.action ? html`<${Button} variant="ghost" sm
                    onClick=${go(a.action.path)}>${a.action.label}</${Button}>` : null}
                  <${Badge} tone=${a.tone}>${a.tone === 'err' ? 'error' : 'warning'}</${Badge}>
                </span>
              </div>`)}
            ${attention.length > 6
              ? html`<div class="ui-small ui-muted">+${fmtExact(attention.length - 6)} more</div>`
              : null}
          </div>`
        : attentionUnknown
          ? html`<${Empty} icon="help"
              text=${'Could not check everything — ' + failedParts.join(', ') + ' failed to load — showing last loaded values where available.'} />`
          : attentionLoading
            ? html`<${Empty} icon="hourglass_top"
                text="Checking providers, quotas and recent errors…" />`
            : html`<${Empty} icon="check_circle"
                text="Nothing needs attention." />`}
    </${Card}>`;

  return html`
    <div class="ui-page" aria-busy=${parts.some((x) => x.loading) ? 'true' : 'false'}>
      <${PageHeader} title="Overview"
        sub=${[(updatedAt ? `updated ${new Date(updatedAt).toLocaleTimeString()}${failedParts.length ? ' (partial)' : ''} · auto-refresh 30s` : 'auto-refresh 30s'),
          (uptime != null ? `up ${Math.floor(uptime / 3600)}h ${Math.floor((uptime % 3600) / 60)}m since restart` : null),
          (today ? `${fmtCompact(today.requests)} requests, ${fmtCompact(today.totalTokens)} tokens on ${today.date} UTC` : null)]
          .filter(Boolean).join(' · ') || null}
        actions=${html`
          <${Button} icon="refresh" onClick=${reloadAll}>Refresh</${Button}>
          ${setupNeeded
            ? html`<${Button} variant="primary"
                icon=${noOwnProvider ? 'add' : noApiKey ? 'key' : 'lock'}
                onClick=${go(noOwnProvider ? '/dashboard/providers'
                  : noApiKey ? '/dashboard/api-manager'
                  : '/dashboard/settings/security')}>
                ${noOwnProvider ? 'Add a provider'
                  : noApiKey ? 'Create an API key' : 'Change password'}
              </${Button}>`
            : html`<${Button} variant="primary" icon="play_arrow"
                disabled=${setupChecking || null}
                onClick=${go('/dashboard/playground')}>
                ${setupChecking ? 'Checking setup…' : 'Send a test'}
              </${Button}>`}`} />

      ${analytics.error
        ? html`<${ErrorBox} message=${'Could not load usage — ' + analytics.error}
            onRetry=${analytics.reload} />`
        : null}

      ${failedParts.length
        ? html`<${ErrorBox}
            message=${'Some data could not load (' + failedParts.join(', ') +
              ') — those sections are unknown, not clear.'}
            onRetry=${reloadAll} />`
        : null}

      ${setupNeeded ? attentionCard : null}

      <div class="ui-kpi-grid" aria-label="Live traffic">
        ${history.loading && !history.data
          ? html`<${Skeleton} rows=${2} /><${Skeleton} rows=${2} /><${Skeleton} rows=${2} /><${Skeleton} rows=${2} />`
          : history.error && !history.data
            ? html`<${Empty} icon="error" text="Live traffic unavailable — recent history failed to load." />`
          : html`
            <${Kpi} icon="compare_arrows" label="Requests / min"
              value=${(live15.floor ? '≥' : '') + (live15.req < 10 ? live15.req.toFixed(1) : fmtCompact(Math.round(live15.req)))}
              sub=${`avg over last 15 min · ${fmtExact(live15.rows)} request${live15.rows===1?'':'s'}`} />
            <${Kpi} icon="token" label="Tokens / min"
              value=${(live15.floor ? '≥' : '') + fmtCompact(Math.round(live15.tok))}
              title=${fmtExact(Math.round(live15.tok))}
              sub=${live15.floor ? 'avg over last 15 min · sample-capped floor' : 'avg over last 15 min'} />
            <${Kpi} icon="error" label="Error rate · 1h"
              value=${errRate60 != null ? fmtPct(errRate60) : '—'}
              tone=${errRate60 != null && errRate60 >= 5 ? 'err' : errRate60 != null && errRate60 >= 2 ? 'warn' : null}
              sub=${`${fmtExact(live60.err)} errors · ${fmtExact(live60.rows)} requests`} />
            <${Kpi} icon="timer" label="Latency p50"
              value=${msLabel(p50)}
              sub=${p95 != null
                ? `p95 ${msLabel(p95)} · ${inFlightUnknown ? 'in flight unknown' : fmtExact(inFlight) + ' in flight'}`
                : 'no requests yet'} />`}
      </div>

      <${Card} title="Usage"
        chip=${html`<${Badge}>${usageScope}</${Badge}>`}
        actions=${html`<${Button} variant="ghost" sm icon="analytics"
          onClick=${go('/dashboard/analytics')}>Full usage</${Button}>`}>
        ${loadingMain
          ? html`<${Skeleton} rows=${3} />`
          : trend.length
            ? html`<div class="ui-stack">
                <div class="ui-kpi-grid" aria-label="Usage summary">
                  <${Kpi} icon="token" label=${today ? `Tokens · ${today.date} UTC` : 'Tokens'}
                    value=${fmtCompact(today?.totalTokens)} title=${fmtExact(today?.totalTokens)}
                    sub=${`${fmtCompact(periodTokens)} in ${usageScope} · in ${fmtCompact(periodIn)} · out ${fmtCompact(periodOut)}`}
                    spark=${trend.map((d) => numOr(d.totalTokens, 0))} />
                  <${Kpi} icon="compare_arrows" label=${today ? `Requests · ${today.date} UTC` : 'Requests'}
                    value=${fmtCompact(today?.requests)} title=${fmtExact(today?.requests)}
                    sub=${`${fmtCompact(periodReqs)} in ${usageScope}${summary.successRatePct != null ? ' · ' + fmtPct(summary.successRatePct) + ' success' : ''}`}
                    spark=${trend.map((d) => numOr(d.requests, 0))} />
                  <${Kpi} icon="error" label=${'Errors · ' + usageScopeShort}
                    value=${fmtCompact(periodErrs)} title=${fmtExact(periodErrs)}
                    tone=${summaryReqs && periodErrs != null && periodErrs / summaryReqs >= 0.05 ? 'err' : null}
                    sub=${periodErrs == null ? 'error count not reported'
                      : summaryReqs ? fmtPct((periodErrs / summaryReqs) * 100) + ' of requests in ' + usageScope
                      : 'no requests in ' + usageScope} />
                  <${Kpi} icon="check_circle" label=${'Success · ' + usageScopeShort}
                    value=${summary.successRatePct != null && summaryReqs ? fmtPct(summary.successRatePct) : '—'}
                    sub=${summary.successfulRequests != null && summaryReqs
                      ? `${fmtExact(summary.successfulRequests)} of ${fmtExact(summaryReqs)} requests`
                      : 'success count not reported'} />
                </div>
                <${CompactStatSection} title="Highlights">
                  <div class="ui-stat-grid">
                    <${CompactStat} icon="model_training" label="Top model"
                      value=${topModels[0] ? `${topModels[0].model} · ${fmtCompact(topModels[0].totalTokens)}` : '—'}
                      title=${topModels[0] ? fmtExact(topModels[0].totalTokens) + ' tokens' : null} />
                    <${CompactStat} icon="dns" label="Top provider"
                      value=${topProvider ? `${topProvider.provider || topProvider.name} · ${fmtCompact(topProvider.totalTokens)}` : '—'}
                      title=${topProvider ? fmtExact(topProvider.totalTokens) + ' tokens' : null} />
                    <${CompactStat} icon="timer" label="Avg latency"
                      value=${summary.avgLatencyMs != null ? msLabel(summary.avgLatencyMs) : '—'} />
                  </div>
                </${CompactStatSection}>
              </div>`
            : html`<${Empty} icon="analytics"
                text=${analytics.error ? 'Usage unavailable — analytics failed to load.'
                  : setupNeeded
                    ? 'No usage yet — finish setup above first.'
                      + (noApiKey ? ' Inference is refused until an API key exists.' : '')
                    : 'No usage yet.'} />`}
      </${Card}>

      <div style=${grid2}>
        <${Card} title="Account quotas"
          chip=${lowestRemaining != null
            ? html`<${Badge} tone=${lowestRemaining < 10 ? 'err' : lowestRemaining < 25 ? 'warn' : 'ok'}>
                lowest ${fmtPct(lowestRemaining, 0)} left</${Badge}>` : null}
          actions=${html`<${Button} variant="ghost" sm icon="speed"
            onClick=${go('/dashboard/quota')}>Quota</${Button}>`}>
          ${accountQuotas.loading && !accountQuotas.data
            ? html`<${Skeleton} rows=${4} />`
            : (accountRows.length || subWindows.length)
              ? html`<div class="ui-quota-grid">
                  ${accountRows.slice()
                    .sort((a, b) => {
                      const rank = (x) => Math.min(...x.windows.filter(windowCurrent).map((w) => {
                        const d = windowDisplay(w);
                        return d.rank * 1000 + (d.left ?? 500);
                      }), 9999);
                      return rank(a) - rank(b);
                    })
                    .slice(0, showAllQuota ? accountRows.length : 6).map((a) => html`
                    <${QuotaTile} key=${a.label + a.providers} title=${a.label}
                      meta=${[a.providers, a.balance ? a.balance + (a.manual ? ' (manual)' : '') : null,
                        a.fetchedAtMs ? 'read ' + agoLabel(a.fetchedAtMs) : null].filter(Boolean).join(' · ')}
                      badge=${a.source && a.source !== 'upstream'
                        ? html`<${Badge} tone=${a.source === 'error' ? 'err' : 'warn'}>${{ learned: 'learned ceiling', observed: 'observed floor', unknown: 'no reading', error: 'read failed' }[a.source] || a.source}</${Badge}>` : null}
                      error=${a.error}
                      windows=${a.windows.filter(windowCurrent)} />`)}
                  ${subWindows.length ? html`
                    <${QuotaTile} title="OpenCode · subscription"
                      meta=${sub?.fetchedAtMs || sub?.fetched_at_ms
                        ? 'read ' + agoLabel(sub.fetchedAtMs ?? sub.fetched_at_ms) : null}
                      badge=${gatedMs > 0 ? html`<${Badge} tone="warn">gated ${fmtDur(gatedMs)}</${Badge}>` : null}
                      windows=${subWindows.filter((w) => !(w.resets > 0 && w.resets <= Date.now())).map((w) => ({ kind: w.kind,
                        remainingPercent: w.used == null ? null : 100 - w.used,
                        resetsAtMs: w.resets }))} />` : null}
                </div>
                <div class="ui-quota-meta" style="margin-top:8px;display:flex;gap:8px;align-items:center;flex-wrap:wrap">
                  <span>${showAllQuota || accountRows.length <= 6
                    ? 'all ' + fmtExact(accountRows.length) + ' accounts with quota rows'
                    : '6 most binding of ' + fmtExact(accountRows.length) + ' accounts with quota rows'}${quotaAccountRows.length
                      ? ' · ' + fmtExact(quotaAccountRows.length) + ' configured accounts total'
                        + (quotaDisabled ? ', incl. ' + fmtExact(quotaDisabled) + ' disabled/no credential (no reading rows)' : '')
                      : ''}</span>
                  ${accountRows.length > 6 ? html`<${Button} variant="ghost" sm
                    icon=${showAllQuota ? 'expand_less' : 'expand_more'}
                    onClick=${() => setShowAllQuota((v) => !v)}>${showAllQuota ? 'Show less' : 'Show all ' + fmtExact(accountRows.length)}</${Button}>` : null}
                </div>`
              : html`<${Empty} icon="speed"
                    text=${accountQuotas.error
                      ? 'Account quota readings unavailable — that source failed to load.'
                      : accountQuotas.loading
                        ? 'Reading account quotas…'
                        : setupNeeded
                          ? 'No account quota readings yet — add a provider account first.'
                          : 'No account quota readings yet.'} />`}
          ${quotaSummary ? html`<div class="ui-quota-severity" aria-label="Local window severity">
            <${Badge} tone=${numOr(quotaSummary.critical,0) ? 'err' : ''}>${fmtExact(quotaSummary.critical)} critical</${Badge}>
            <${Badge} tone=${numOr(quotaSummary.warning,0) ? 'warn' : ''}>${fmtExact(quotaSummary.warning)} warning</${Badge}>
            <${Badge} tone=${numOr(quotaSummary.healthy,0) ? 'ok' : ''}>${fmtExact(quotaSummary.healthy)} healthy</${Badge}>
            ${quotaUnknown ? html`<${Badge}>${fmtExact(quotaUnknown)} unknown</${Badge}>` : null}
            <${Badge}>${fmtExact(quotaSummary.total)} accounts${quotaDisabled
              ? ' incl. ' + fmtExact(quotaDisabled) + ' disabled/no credential' : ''}</${Badge}>
          </div>
          <div class="ui-small ui-muted" style="margin-top:4px">Severity is the local cutoff only — requests in the last minute vs your per-account cutoff. Learned ceilings/floors do not mint healthy or critical.</div>
          ${quotaStatusReason ? html`<div class="ui-small ui-muted" style="margin-top:8px"
              title=${quotaStatusReason}>${quotaStatusReason}</div>` : null}` : null}
        </${Card}>

      </div>

      <div style=${grid2}>
        <${Card} title="Savings & burn"
          actions=${html`<${Button} variant="ghost" sm icon="compress"
            onClick=${go('/dashboard/context/settings')}>Compression</${Button}>`}>
          <div class="ui-stack">
            <div class="ui-kpi-grid" aria-label="Savings and burn">
              <${Kpi} icon="savings" label="Tokens saved"
                value=${savingsUnknown ? '—' : fmtCompact(dedup?.tokensSaved ?? sampleSaved)}
                title=${savingsUnknown ? null : fmtExact(dedup?.tokensSaved ?? sampleSaved)}
                sub=${savingsUnknown ? 'unknown — history failed to load'
                  : dedup ? 'all retained history · compression + dedup'
                  : `last ${fmtExact(entries.length)} sampled requests`} />
              <${Kpi} icon="compress" label="Requests compressed"
                value=${savingsUnknown ? '—' : fmtCompact(dedup?.requestsCompressed ?? sampleCompressed)}
                title=${savingsUnknown ? null : fmtExact(dedup?.requestsCompressed ?? sampleCompressed)}
                sub=${savingsUnknown ? 'unknown — history failed to load'
                  : dedup ? 'all retained history'
                  : `of last ${fmtExact(entries.length)} sampled requests`} />
              <${Kpi} icon="cached" label="Cache read"
                value=${historyUnknown ? '—' : fmtCompact(sampleCacheRead)}
                title=${historyUnknown ? null : fmtExact(sampleCacheRead)}
                sub=${historyUnknown ? 'unknown — history failed to load'
                  : `last ${fmtExact(entries.length)} sampled requests`} />
              <${Kpi} icon="local_fire_department" label="Burn"
                value=${historyUnknown ? '—' : fmtCompact(Math.round(live15.tok)) + '/min'}
                title=${historyUnknown ? null : fmtExact(Math.round(live15.tok)) + ' tokens/min'}
                sub=${historyUnknown ? 'unknown — history failed to load'
                  : live15.floor ? 'last 15 min · sample-capped floor' : 'last 15 min'} />
              <${Kpi} icon="trending_up" label="Projected next 24h"
                value=${historyUnknown ? '—' : fmtCompact(live15.tok * 1440)}
                title=${historyUnknown ? null : fmtExact(Math.round(live15.tok * 1440))}
                sub=${historyUnknown ? 'unknown — history failed to load'
                  : 'estimate if the last 15 min continued'} />
            </div>
            ${dedup?.savedRatioPct != null
              ? html`<${ShareBar} label="Saved ratio"
                  value=${fmtPct(dedup.savedRatioPct) + ' saved vs prompt + saved (estimate)'}
                  pct=${numOr(dedup.savedRatioPct, 0)} />`
              : null}
          </div>
        </${Card}>

        ${setupNeeded ? null : attentionCard}
      </div>

      <${Card} title="Quick actions">
        <div style="display:flex;flex-wrap:wrap;gap:8px">
          <${Button} icon="add" onClick=${go('/dashboard/providers')}>Add provider</${Button}>
          <${Button} icon="hub" onClick=${go('/dashboard/combos')}>Create combo</${Button}>
          <${Button} icon="key" onClick=${go('/dashboard/api-manager')}>API keys</${Button}>
          <${Button} icon="content_copy" onClick=${copyEndpoint}>Copy endpoint</${Button}>
          <${Button} icon="terminal" onClick=${go('/dashboard/logs')}>Logs</${Button}>
          <${Button} icon="analytics" onClick=${go('/dashboard/analytics')}>Usage</${Button}>
          <${Button} icon="speed" onClick=${go('/dashboard/quota')}>Quota</${Button}>
        </div>
      </${Card}>

      <div style=${grid2}>
        <${Card} title="Throughput today"
          actions=${html`<${Button} variant="ghost" sm icon="analytics"
            onClick=${go('/dashboard/analytics')}>Usage</${Button}>`}>
          ${history.loading && !history.data
            ? html`<${Skeleton} rows=${3} />`
            : todayCount
              ? html`<${BarChart} bars=${hourBars} height=${110}
                  label=${`requests per hour today, last ${fmtExact(entries.length)} requests`} />
                <div class="ui-small ui-muted" style="display:flex;justify-content:space-between">
                  <span>00:00</span><span>${fmtExact(todayCount)} today · last ${fmtExact(entries.length)} requests${entries.length >= 500
                    ? ' (sample cap — earlier hours may be missing)' : ''}</span><span>23:00</span>
                </div>`
              : html`<${Empty} icon="bar_chart"
                  text=${history.error ? 'Throughput unavailable — recent history failed to load.'
                    : 'No requests today yet.'} />`}
        </${Card}>

        <${Card} title="Top models"
          actions=${html`<${Button} variant="ghost" sm icon="analytics"
            onClick=${go('/dashboard/analytics')}>Usage</${Button}>`}>
          ${loadingMain
            ? html`<${Skeleton} rows=${4} />`
            : topModels.length
              ? html`<div class="ui-stack">
                  ${topModels.map((m) => html`
                    <${ShareBar} key=${(m.provider || '') + '/' + m.model} label=${m.model}
                      value=${`${fmtCompact(m.totalTokens)} · ${modelTotal ? fmtPct((numOr(m.totalTokens, 0) / modelTotal) * 100, 0) : '—'}`}
                      pct=${modelTotal ? (numOr(m.totalTokens, 0) / modelTotal) * 100 : 0} />`)}
                </div>`
              : html`<${Empty} icon="model_training"
                  text=${analytics.error ? 'Model usage unavailable — analytics failed to load.'
                    : 'No model usage yet.'} />`}
          ${topModels.length ? html`<div class="ui-small ui-muted" style="margin-top:8px">
            top ${topModels.length} models · share of all model tokens in ${usageScope}</div>` : null}
        </${Card}>
      </div>

      <${Card} title="Provider health · last 7 days" flush
        chip=${(providerStats.loading || providers.loading) && !healthRows.length
          ? html`<${Badge}>checking</${Badge}>`
          : providerUnknown
            ? html`<${Badge} tone="warn">unknown</${Badge}>`
            : noOwnProvider && builtInRows.length
              ? html`<${Badge} tone="warn">built-in free lane only · no provider of your own</${Badge}>`
              : html`<${Badge}>${activeCount} active${configuredCount ? ` · ${configuredCount} configured, no traffic` : ''}${errorCount ? ` · ${errorCount} erroring` : ''}${cooldownCount ? ` · ${cooldownCount} cooldown` : ''}${disabledCount ? ` · ${disabledCount} disabled/no key` : ''} · of ${healthRows.length} providers listed</${Badge}>`}
        actions=${html`<${Button} variant="ghost" sm icon="dns"
          onClick=${go('/dashboard/providers')}>Manage</${Button}>`}
        footer=${healthRows.length > 6
          ? html`<div style="display:flex;align-items:center;justify-content:space-between;gap:8px">
              <span>showing ${visibleProviders.length} of ${healthRows.length} configured providers with health rows, worst first</span>
              <${Button} variant="ghost" sm icon=${showAllProviders ? 'expand_less' : 'expand_more'}
                onClick=${() => setShowAllProviders((v) => !v)}>
                ${showAllProviders ? 'Show less' : 'Show all'}
              </${Button}>
            </div>`
          : null}>
        ${healthFromList
          ? html`<div class="ui-small ui-muted" style="padding:8px 14px">
              Traffic stats unavailable — showing configured providers, not 7-day traffic.</div>`
          : null}
        ${(providerStats.loading || providers.loading) && !healthRows.length
          ? html`<${Skeleton} rows=${4} />`
          : html`<${DataTable}
              caption="Provider health over the last 7 days, worst first"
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
              empty=${html`<${Empty} icon="dns"
                text=${providerUnknown
                  ? 'Provider health unavailable — provider data failed to load.'
                  : 'No providers configured yet.'}
                action=${providerUnknown ? null
                  : html`<${Button} variant="primary" icon="add"
                      onClick=${go('/dashboard/providers')}>Add a provider</${Button}>`} />`}
              render=${(r, c) => {
                if (c.key === 'name') return html`
                  <div style="display:flex;align-items:center;gap:8px;min-width:0">
                    <${Icon} name="dns" />
                    <span>${r.name || r.provider || r.id || '—'}</span>
                    ${(isBuiltInLane(r) || isFreeLaneRow(r))
                      ? html`<${Badge} tone="warn">built-in free lane</${Badge}>` : null}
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
                if (c.key === 'latency') {
                  return numOr(r.requests, 0) > 0 || r.requests == null
                    ? msLabel(r.avg_latency_ms ?? r.avgLatencyMs) : '—';
                }
                if (c.key === 'detail') {
                  if (r._status === 'cooldown') {
                    return html`<span class="ui-small ui-muted">
                      ${fmtDur(numOr(r.cooldownMs ?? r.cooldown_ms, 0))} cooldown</span>`;
                  }
                  const e = r.last_error || r.error;
                  if (e) return html`<span class="ui-small ui-muted" title=${String(e)}>${String(e).slice(0, 48)}</span>`;
                  if (numOr(r.errors, 0) > 0) {
                    return html`<span class="ui-small ui-muted">${fmtExact(r.errors)} of ${fmtExact(r.requests)} failed</span>`;
                  }
                  if (r._status === 'disabled') {
                    return html`<span class="ui-small ui-muted">${r.hasKey === false || r.has_key === false ? 'no key configured' : 'disabled'}</span>`;
                  }
                  if (isBuiltInLane(r)) {
                    return html`<span class="ui-small ui-muted">built-in free lane — not your provider</span>`;
                  }
                  return html`<span class="ui-small ui-muted">${r._status === 'configured'
                    ? 'configured — no traffic in window' : 'ready'}</span>`;
                }
                return null;
              }} />`}
      </${Card}>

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
                { key: 'requester', label: 'API key' },
                { key: 'latency', label: 'Latency', align: 'right', width: '92px' },
              ]}
              rows=${recentErrors}
              rowKey=${(r) => `${r.boot ?? ''}-${r.seq ?? r.ts_ms ?? ''}`}
              render=${(r, c) => {
                if (c.key === 'when') return html`<span class="ui-muted">${agoLabel(r.ts_ms)}</span>`;
                if (c.key === 'status') return html`
                  <${Badge} tone=${numOr(r.status, 0) >= 500 ? 'err' : 'warn'}>${r.status}</${Badge}>`;
                if (c.key === 'model') return html`
                  <div style="min-width:0">
                    <div class="ui-mono" style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap"
                      title=${r.model || ''}>${r.model || '—'}</div>
                    <div class="ui-small ui-muted">${(r.routing_info && r.routing_info.provider) || r.provider || '—'}${r.account ? ' · ' + r.account : ''}${r.combo ? ' · ' + r.combo : ''}${(r.is_fallback ?? (r.routing_info && r.routing_info.is_fallback)) === true ? ' · fallback' : ''}</div>
                  </div>`;
                if (c.key === 'requester') return html`
                  <span class="ui-small" title=${r.requester || ''}>${r.requester || '—'}</span>`;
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
    (window.__pageCleanups = window.__pageCleanups || []).push(() => render(null, host));
  },
});
