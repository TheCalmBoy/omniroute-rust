/* omniroute-rust dashboard — sidebar mirroring the original
 * src/shared/constants/sidebarVisibility/sections.ts (v3.8.x). */
const $ = (id) => document.getElementById(id);
// Storage can throw on access (blocked cookies, private mode, quota).
// Every boot-path read/write goes through these so a storage failure
// degrades to "no saved preference", never a blank page.
const storeGet = (k) => { try { return localStorage.getItem(k); } catch (e) { return null; } };
const storeSet = (k, v) => { try { localStorage.setItem(k, v); } catch (e) {} };
const storeRemove = (k) => { try { localStorage.removeItem(k); } catch (e) {} };
// Cookie-only JS auth: the HttpOnly session cookie rides same-origin
// fetches automatically. Older builds also stored the token in
// localStorage, where any XSS could exfiltrate a 7-day operator session;
// purge that copy on boot and never write it again.
storeRemove('omniroute_session');
// Boot fetches (auth check, English pack) must not hang the first paint:
// abort after `ms` and let the caller's fallback run. The deadline covers
// the body read too — the timer is deliberately not cleared when headers
// arrive, or a server that stalls mid-body hangs the caller forever. A
// caller-supplied signal is combined with the deadline, never a reason to
// drop it. Aborting after the body is fully read is a no-op.
const fetchTimed = (url, opts = {}, ms = 4000) => {
  if (typeof AbortController === 'undefined') return fetch(url, opts);
  const ctl = new AbortController();
  const caller = opts.signal;
  if (caller) {
    if (caller.aborted) ctl.abort(caller.reason);
    else caller.addEventListener('abort', () => ctl.abort(caller.reason), { once: true });
  }
  if (ms > 0) setTimeout(() => ctl.abort(), ms);
  return fetch(url, { ...opts, signal: ctl.signal });
};
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
// Payload guards: API responses are not trusted to match the documented
// shape (the preview harness answers {} for unknown endpoints, and a
// partial/error payload must render an empty state, not throw a TypeError
// that blanks the page). arr()/obj() coerce anything unexpected to the
// empty value the renderers already handle.
const arr = (v) => (Array.isArray(v) ? v : []);
const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});
// Catalog website URLs land in href="...", where esc() does not stop a
// javascript: URL. Only http(s) links render.
const safeHttpUrl = (v) => {
  try { const u = new URL(String(v || '')); return (u.protocol === 'http:' || u.protocol === 'https:') ? u.href : ''; }
  catch { return ''; }
};
// Server/upstream error text is operator-useful but untrusted: it can echo
// filesystem paths, IPs, or credential-shaped strings. Scrub those shapes
// before any detail string reaches the page (esc() still applies on top).
const scrubDetail = (v) => String(v ?? '')
  .replace(/\bBearer\s+\S+/gi, 'Bearer ••••')
  .replace(/\bsk-[A-Za-z0-9_-]{8,}\b/g, 'sk-••••')
  .replace(/\b(?:\d{1,3}\.){3}\d{1,3}(?::\d+)?\b/g, '•••.•••.•••.•••')
  .replace(/[A-Za-z]:\\(?:[^\\\s]+\\)+[^\\\s]*/g, '•••')
  .replace(/(?:\/[\w.@~-]+){2,}/g, '/•••');
// Upstream failures often arrive as a raw JSON envelope inside a detail
// string ({"errors":[{"code":7001,"message":"..."}]}). Showing that
// verbatim tells the operator nothing: pull the human message out,
// keep any plain prefix ("Sync failed: {...}"), scrub, and cap length.
const plainErrorText = (v, depth = 0) => {
  // Every composed string (prefix included) is scrubbed and capped.
  const finish = (t) => {
    let clean = scrubDetail(t).replace(/\s+/g, ' ').trim();
    // Raw JS failures and leaked function source are never the message.
    if (/\b\w+ is not defined\b|TypeError|ReferenceError|=>\s*\{/.test(clean)) {
      return 'Something went wrong in the dashboard. Reload the page and try again.';
    }
    // Serde/serde_json jargon never reaches the operator: keep the
    // field/option name (that part is useful), drop the parser phrasing
    // and the line/column tail.
    clean = clean
      .replace(/\s+at line \d+ column \d+/gi, '')
      .replace(/\bmissing field [`'"]([^`'"]+)[`'"]/gi, 'Missing the \u201c$1\u201d field')
      .replace(/\bduplicate field [`'"]([^`'"]+)[`'"]/gi, 'The \u201c$1\u201d field was sent twice')
      .replace(/\bunknown field [`'"]([^`'"]+)[`'"](?:,? expected [^.]+)?/gi,
        '\u201c$1\u201d is not a recognised field')
      .replace(/\bunknown variant [`'"]([^`'"]+)[`'"](?:,? expected [^.]+)?/gi,
        '\u201c$1\u201d is not a recognised option')
      .replace(/\bunknown field\b/gi, 'An unrecognised field was sent')
      .replace(/\binvalid type: [^,]+, expected [^,.]+/gi,
        'One value has the wrong kind \u2014 check the form and try again')
      .replace(/\binvalid value: [^,]+, expected [^,.]+/gi,
        'One value is not allowed \u2014 check the form and try again')
      .replace(/\binvalid length \d+, expected [^,.]+/gi,
        'One value has the wrong length \u2014 check the form and try again')
      .replace(/\b(?:trailing characters|expected value|key must be a string|control character \([^)]*\) found while parsing a string|EOF while parsing[^.]*|data did not match any variant of untagged enum[^.]*)/gi,
        'That was not valid JSON \u2014 check it and try again')
      .replace(/password must be 1\.\.=1024 chars/gi, 'Enter your password')
      .replace(/\binvalid password\b/gi, "That password didn't match. Check it and try again")
      .replace(/\bbaseUrl\b|\bbase_url\b/g, 'Base URL')
      .replace(/\ballow_internal\b|\ballowInternal\b/g, '“Allow local/private addresses”')
      .replace(/\binsufficient_quota\b/g, 'quota limit reached')
      .replace(/^invalid Base URL:/i, "That Base URL won't work:")
      .replace(/set “Allow local\/private addresses” to reach it deliberately/gi,
        'turn on “Allow local/private addresses” if this is your own local service');
    // One fact once: drop "(HTTP 502)" / bare "HTTP 502" when a human
    // sentence already carries it, and collapse repeated clauses.
    if (clean.replace(/\(?HTTP \d{3}\)?/g, '').trim().length > 12) {
      clean = clean.replace(/\s*\(?HTTP \d{3}\)?\.?/g, '').trim();
    }
    const seen = new Set();
    clean = clean.split(/(?<=[.!?])\s+/).filter((part) => {
      const key = part.toLowerCase().replace(/[^a-z0-9]+/g, ' ').trim();
      if (!key || seen.has(key)) return false;
      seen.add(key); return true;
    }).join(' ');
    clean = clean.replace(/^(Request failed)[:.]\s*\1[:.]?\s*/i, '$1. ')
      .replace(/[:\-\s]+$/, '').trim();
    if (/^request failed$/i.test(clean) || /^HTTP \d{3}$/i.test(clean)) {
      clean = 'Request failed. Try again.';
    }
    return clean.length > 240 ? clean.slice(0, 237).trimEnd() + '…' : clean;
  };
  if (v && typeof v === 'object') {
    const o = obj(v);
    const first = arr(o.errors)[0];
    if (first && typeof first === 'object' && first.message && depth < 5) {
      const m = plainErrorText(first.message, depth + 1);
      return m && first.code ? finish(`${m} (code ${first.code})`) : m;
    }
    const inner = (typeof first === 'string' ? first : '')
      || obj(o.error).message || (typeof o.error === 'string' ? o.error : '')
      || o.message || o.detail || '';
    return inner && depth < 5 ? plainErrorText(inner, depth + 1) : '';
  }
  const s = String(v ?? '').trim();
  if (!s) return '';
  const start = s.search(/[{[]/);
  if (start >= 0) {
    try {
      const end = s.lastIndexOf(s[start] === '{' ? '}' : ']');
      const inner = plainErrorText(JSON.parse(s.slice(start, end + 1)), depth + 1);
      const prefix = s.slice(0, start).replace(/[:\-\s]+$/, '').trim();
      if (inner) return finish(prefix ? prefix + ': ' + inner : inner);
      // Parsed as JSON but holds no human message: never show the
      // envelope, prefixed or not.
      return finish(prefix
        ? prefix + ': the provider returned an error with no explanation.'
        : 'The provider returned an error with no explanation.');
    } catch { /* not JSON; plain text below */ }
  }
  return finish(s);
};
window.plainErrorText = plainErrorText;
// ApiError renders {error:{message,type,code}}; some handlers return
// {detail}/{message}. Pull whichever detail exists instead of "HTTP 400".
const errorDetailFrom = (j, status) => {
  const o = obj(j);
  const detail = obj(o.error).message || o.detail || o.message || (typeof o.error === 'string' ? o.error : '');
  const clean = plainErrorText(detail);
  // Strict-DTO 400s name the offending field; keep it verbatim even
  // when it arrives beside (not inside) the message.
  const field = obj(o.error).field || obj(o.error).param || o.field || o.param || '';
  if (clean) return clean;
  const plainField = String(field)
    .replace(/baseUrl|base_url/g, 'Base URL')
    .replace(/allow_internal|allowInternal/g, 'Allow local/private addresses')
    .replace(/[_-]+/g, ' ').trim();
  if (plainField) return `Check the ${plainField} field and try again.`;
  const byStatus = {
    400: "That request wasn't accepted. Check the values and try again.",
    401: 'You need to sign in, or the key was not accepted.',
    403: 'That is not allowed with the current sign-in or key.',
    404: 'That was not found. It may have been deleted or renamed.',
    409: 'That conflicts with what is already saved. Refresh and try again.',
    422: "Some values weren't accepted. Check the form and try again.",
    429: 'Too many requests just now. Wait a moment and try again.',
    502: 'The provider did not answer properly. Try again, or pick another model.',
    503: 'The service is unavailable right now. Try again in a moment.',
    504: 'That took too long and timed out. Try again.',
  };
  return byStatus[status] || 'Something went wrong. Try again.';
};
window.errorDetailFrom = errorDetailFrom;
// Some endpoints answer 200 with an error envelope ({error:{message}} or
// {error:"…"}) instead of a failure status. Treating that as data turned it
// into an empty list ("No proxies yet") with the reason discarded. Only a
// bare envelope counts: a payload carrying real data beside an `error`
// field (a key-test verdict {ok:false, valid:false, error}) is data the
// caller renders, not an envelope to throw.
const errorEnvelope = (j) => {
  const o = obj(j);
  const err = o.error;
  const has = (typeof err === 'string' && err.trim()) || (err && typeof err === 'object' && err.message);
  if (!has) return false;
  const meta = new Set(['error', 'detail', 'message', 'code', 'type', 'field', 'param', 'status', 'ok']);
  return Object.keys(o).every((k) => meta.has(k));
};
window.errorEnvelope = errorEnvelope;
// Like api(), but preserves the server's error detail. api() throws only
// "path: HTTP n", which discards exactly the reason an operator needs.
async function apiDetailed(path, opts = {}) {
  // Same cache contract as api(): a write invalidates cached GETs, or the
  // refresh after it repaints pre-write state (the proxies master switch
  // appeared to snap back off because its PUT went through here).
  if (opts.method && opts.method !== 'GET' && window.__apiCache) window.__apiCache.clear();
  const headers = Object.assign({}, opts.headers || {});
  const timedOut = () => new Error('Request timed out — outcome unknown, check before retrying.');
  const r = await fetchTimed(path, { ...opts, headers }, 30000)
    .catch((e) => { throw e && e.name === 'AbortError' && !(opts.signal && opts.signal.aborted)
      ? timedOut() : new Error((e && e.message) || 'Network error'); });
  if (opts.method && opts.method !== 'GET' && window.__apiCache) window.__apiCache.clear();
  // The fetchTimed deadline still runs during the body read; an abort here
  // is a timeout (or the caller's own abort), not an empty body.
  const text = await r.text().catch((e) => {
    if (e && e.name === 'AbortError' && !(opts.signal && opts.signal.aborted)) throw timedOut();
    throw e;
  });
  let j = null;
  try { j = text ? JSON.parse(text) : null; } catch { /* plain-text body */ }
  if (!r.ok || errorEnvelope(j)) {
    if (r.status === 401) showLogin(true);
    throw new Error(j ? errorDetailFrom(j, r.status) : scrubDetail(text).trim().slice(0, 300) || ('HTTP ' + r.status));
  }
  return j;
}

// ── English messages pack lookup (English-only, Pedro 2026-12-22) ──
// The pack supplies page copy via T(); navigation wording comes from
// NAV itself (see label()), never from the pack's stale sidebar.*
// strings. Boot fetches the pack only after auth is settled, so the
// ~770KB pack never blocks the login screen.
let PACK = null;
let BASE_PACK = null;
async function loadEnglishPack() {
  if (BASE_PACK) { PACK = BASE_PACK; return true; }
  try {
    const r = await fetchTimed('/dashboard/locales/en.json');
    if (r.ok) { PACK = await r.json(); BASE_PACK = PACK; return true; }
  } catch {}
  return false;
}
function lookup(pack, key) {
  if (!pack) return null;
  let cur = pack;
  for (const seg of key.split('.')) {
    cur = cur && cur[seg];
    if (!cur) return null;
  }
  return cur;
}
// The pack generator leaves this marker on a value it has not translated yet.
// It signals "needs work" to anyone grepping the locales; it is not a
// translation, so it must never reach the page (the traffic-inspector page
// rendered the literal `__MISSING__:Inspect request…`).
const MISSING_MARK = '__MISSING__:';
const isTranslated = (v) => typeof v === 'string' && v && !v.startsWith(MISSING_MARK);
// Last resort: show the wording without the marker rather than the marker.
const withoutMark = (v) => {
  if (typeof v !== 'string' || !v.startsWith(MISSING_MARK)) return v || null;
  const rest = v.slice(MISSING_MARK.length).replace(/^\s+/, '');
  return rest || null;
};
function T(key) {
  const v = lookup(PACK, key);
  if (isTranslated(v)) return v;
  const b = lookup(BASE_PACK, key);
  if (isTranslated(b)) return b;
  return withoutMark(b) || withoutMark(v);
}
// NAV is the authority for nav labels/subs: the pack's sidebar.* copy is
// stale upstream wording ("API Keys" for API Manager, "Radar Catalog",
// "Connection Resilience", subtitles describing another product) and
// used to override the settled NAV text wherever both existed. The pack
// is only a fallback when NAV carries no wording (and, with an empty
// fallback, a search synonym in buildSidebar's filter).
const label = (k, fallback) => fallback || T('sidebar.' + k) || '';
const subLabel = (k, fallback, keyOverride) =>
  fallback || (keyOverride ? T(keyOverride) : null)
  || (k ? T('sidebar.' + k + 'Subtitle') : null) || '';

// ── durable history first ──
// Every request is persisted to $DATA_DIR/history.db (SQLite); /v1/history
// queries it and survives a restart, while /v1/logs is a 500-entry ring
// that forgets everything on boot. Anything that shows request rows goes
// through here, so a restart no longer empties KPIs, combo detail or export.
// An empty history is not proof of an idle gateway (the writer flushes on an
// interval), so fall back to the ring rather than showing a blank page.
async function readLogs({ limit = 200, days = 1, qs = '', cache } = {}) {
  const extra = qs ? '&' + qs : '';
  const opts = cache === false ? { cache: false } : {};
  let historyError = null;
  try {
    const h = await api('/v1/history?limit=' + limit + '&days=' + days + extra, opts);
    const rows = arr(obj(h).entries);
    if (rows.length) return { logs: rows, source: 'durable', total: h.total ?? rows.length };
  } catch (e) { historyError = (e && e.message) || 'history unavailable'; }
  const r = await api('/v1/logs?limit=' + limit + extra, opts);
  const rows = arr(obj(r).logs);
  // Ring data after a history failure must not pose as the durable answer:
  // carry the failure so callers can label the source honestly.
  return { logs: rows, source: 'ring', total: rows.length, historyError };
}

// Shared GET cache (also used by ui/kit.js useApi): in-flight dedupe plus
// a short TTL, so home/quota/providers navigating between each other do
// not refetch identical payloads. Any write clears it.
window.__apiCache = window.__apiCache || new Map();
const API_CACHE_TTL_MS = 10000;
const API_CACHE_MAX = 64;
// Distinct URLs are unbounded (log searches, cursor pages), so expired
// entries must actually leave and the map needs a hard cap — otherwise
// a long-lived tab retains every payload it ever fetched. Map order is
// insertion order: re-inserting on a hit makes eviction least-recently-used.
function pruneApiCache() {
  const now = Date.now();
  for (const [k, v] of window.__apiCache) {
    if (now - v.at >= API_CACHE_TTL_MS) window.__apiCache.delete(k);
  }
  while (window.__apiCache.size > API_CACHE_MAX) {
    window.__apiCache.delete(window.__apiCache.keys().next().value);
  }
}

async function api(path, opts = {}) {
  const isGet = !opts.method || opts.method === 'GET';
  if (!isGet) window.__apiCache.clear();
  if (!isGet) return apiUncached(path, opts);
  // The shared GET promise must not bake in one caller's signal or
  // headers: aborting caller #1 used to kill caller #2's identical GET,
  // and a header variant could be served another variant's payload. The
  // underlying fetch runs detached (its own timeout still applies);
  // each caller gets a view that honours only its own signal. Headers
  // are part of the cache key for the same reason.
  const headerKey = opts.headers && Object.keys(opts.headers).length
    ? '\n' + JSON.stringify(Object.entries(opts.headers).sort(([a], [b]) => a < b ? -1 : 1))
    : '';
  const key = path + headerKey;
  const view = (promise) => {
    if (!opts.signal) return promise;
    if (opts.signal.aborted) return Promise.reject(opts.signal.reason || new DOMException('aborted', 'AbortError'));
    return Promise.race([promise, new Promise((_, rej) => {
      opts.signal.addEventListener('abort',
        () => rej(opts.signal.reason || new DOMException('aborted', 'AbortError')), { once: true });
    })]);
  };
  if (opts.signal && opts.signal.aborted) return view(Promise.resolve());
  if (opts.cache !== false) {
    const hit = window.__apiCache.get(key);
    if (hit && Date.now() - hit.at < API_CACHE_TTL_MS) {
      window.__apiCache.delete(key);
      window.__apiCache.set(key, hit);
      return view(hit.promise);
    }
    if (hit) window.__apiCache.delete(key);
  }
  const { signal, ...detached } = opts;
  const promise = apiUncached(path, detached);
  // A cache:false caller bypasses the read but its fresh result still
  // replaces the entry, so the next caller is not served pre-refresh data.
  window.__apiCache.set(key, { at: Date.now(), promise });
  promise.catch(() => {
    const cur = window.__apiCache.get(key);
    if (cur && cur.promise === promise) window.__apiCache.delete(key);
  });
  pruneApiCache();
  return view(promise);
}

async function apiUncached(path, opts = {}) {
  const headers = Object.assign({}, opts.headers || {});
  const { timeoutMs, cache, signal: callerSignal, ...rest } = opts;
  if (typeof cache === 'string') rest.cache = cache;
  const isGet = !rest.method || rest.method === 'GET' || rest.method === 'HEAD';
  // Reads 20s, writes 30s by default: a hung endpoint must surface as an
  // error, not an eternal busy Save. timeoutMs 0 disables the deadline;
  // a caller signal is combined with it, never a reason to drop it. The
  // deadline covers the body read, not just the headers.
  const limit = timeoutMs !== undefined ? timeoutMs : (isGet ? 20000 : 30000);
  const attempt = async () => {
    let timedOut = false;
    let signal = callerSignal;
    let timer = null;
    if (typeof AbortController !== 'undefined' && (limit > 0 || callerSignal)) {
      const ctl = new AbortController();
      signal = ctl.signal;
      if (callerSignal) {
        if (callerSignal.aborted) ctl.abort(callerSignal.reason);
        else callerSignal.addEventListener('abort', () => ctl.abort(callerSignal.reason), { once: true });
      }
      if (limit > 0) timer = setTimeout(() => { timedOut = true; ctl.abort(); }, limit);
    }
    try {
      const r = await fetch(path, { ...rest, headers, signal });
      const text = await r.text();
      let j = null;
      try { j = text ? JSON.parse(text) : null; } catch { /* plain-text body */ }
      return { r, text, j };
    } catch (e) {
      if (e && e.name === 'AbortError') {
        if (timedOut) {
          throw new Error(isGet
            ? path + ': timed out after ' + (limit >= 1000 ? Math.round(limit / 1000) + 's' : limit + 'ms')
            : 'Request timed out — outcome unknown, check before retrying.');
        }
        // The caller's own abort keeps its name/reason so callers can
        // tell "I cancelled" from "the gateway hung".
        throw e;
      }
      throw e;
    } finally { if (timer) clearTimeout(timer); }
  };
  const settle = ({ r, text, j }) => {
    if (!r.ok || errorEnvelope(j)) {
      throw new Error(j ? errorDetailFrom(j, r.status)
        : scrubDetail(text).trim().slice(0, 300) || (path + ': HTTP ' + r.status));
    }
    return j;
  };
  const first = await attempt();
  if (first.r.status === 401) {
    // Never replay a write: the first attempt may have landed, and a
    // blind replay duplicates creates. Reads retry once (cookie-only
    // auth means no stale Bearer <redacted> suppress the cookie anymore).
    // Either way the server's reason is kept, not replaced by a bare 401.
    const detail = first.j ? errorDetailFrom(first.j, 401) : '';
    let me = null;
    try { me = await fetchTimed('/v1/auth/me').then((x) => x.json()); } catch { /* logged out */ }
    if (!me || !me.authenticated) { showLogin(true); throw new Error(detail || path + ': 401'); }
    if (!isGet) {
      throw new Error((detail || path + ': 401') + ' — not retried, check before resending.');
    }
    return settle(await attempt());
  }
  const out = settle(first);
  // Clear again after a write resolves: clearing only before let a
  // concurrent GET re-cache pre-write state for the TTL window.
  if (!isGet) window.__apiCache.clear();
  return out;
}

// ── backend-owned dashboard preferences ──
// Only appearance (theme/accent/density/layout) and the session token
// live in this browser. Everything else — compression presets, hidden
// and pinned nav items, log page size, token breakdown, default combo
// — is stored on the gateway (settings.ui) so the web
// dashboard and the desktop GUI share one copy. Values left in
// localStorage by older builds migrate up on first load, then the
// local copies are removed. (Language is not among them: English-only.)
window.__backendUi = (() => {
  let cache = null;
  let loading = null;
  let generation = 0;
  // Every write runs through this queue, in call order: two patches in
  // flight used to resolve out of order and the older response won.
  let queue = Promise.resolve();
  const localJson = (k) => { try { return JSON.parse(storeGet(k) || 'null'); } catch { return null; } };
  // Gateway defaults (settings.rs UiPreferences::default). Migration
  // only fills a field the gateway still holds at its default / empty:
  // a non-default gateway value was set by some client already, and a
  // stale browser's local copy must not overwrite or resurrect it.
  // (A value deliberately set back to the default is indistinguishable
  // without a server-side migrated marker — flagged for eris.)
  const isDefault = {
    log_page_size: (v) => !v || v === 50,
    show_token_breakdown: (v) => v === undefined || v === true,
    default_combo: (v) => !v,
    compression_presets: (v) => !Array.isArray(v) || !v.length,
    hidden_nav: (v) => !Array.isArray(v) || !v.length,
    shell_pins: (v) => !Array.isArray(v) || !v.length,
  };
  // Legacy local data can exceed the gateway caps (50 presets, 60-char
  // names, 16 KiB settings, 200 ids of 1-128 chars). Sending it raw
  // made the one migration PATCH fail validation forever; trim to what
  // the gateway accepts and report what was dropped so the local copy
  // is kept for recovery instead of silently deleted. Built-in preset
  // names (Off/Safe/Balanced/Strong/Max) and names with control or
  // bidi-override characters (gateway validate_stored_name) drop the
  // same way: the gateway rejects them, and the kept local copy stays
  // recoverable. Lone surrogates drop too, wherever they hide (preset
  // name, deep in preset settings keys/values, nav ids, default
  // combo): JSON.parse of the local copy preserves them and
  // JSON.stringify re-emits the \udXXX escape, but the gateway's
  // serde_json body parse rejects it, failing the whole migration
  // PATCH on every load. A valid surrogate pair (emoji) and the
  // literal text "\ud800" are fine and must be kept. Preset settings
  // nested deeper than the gateway's serde_json recursion limit
  // (128 containers in the whole PATCH body, wrapper included) drop
  // the same way: a few hundred bytes of nested objects passed the
  // size check, then the body parse rejected the migration PATCH
  // on every load. Real preset settings are near-flat; 120 leaves
  // margin under the limit for the {ui:{presets:[{settings}]}} wrap.
  const settingsTooDeep = (value) => {
    const stack = [[value, 1]];
    while (stack.length) {
      const [v, depth] = stack.pop();
      if (depth > 120) return true;
      if (Array.isArray(v)) {
        for (const item of v) stack.push([item, depth + 1]);
      } else if (v && typeof v === 'object') {
        for (const k of Object.keys(v)) stack.push([v[k], depth + 1]);
      }
    }
    return false;
  };
  const hasLoneSurrogate = (value) => {
    const stack = [value];
    while (stack.length) {
      const v = stack.pop();
      if (typeof v === 'string') {
        for (let i = 0; i < v.length; i += 1) {
          const c = v.charCodeAt(i);
          if (c >= 0xd800 && c <= 0xdbff) {
            const n = v.charCodeAt(i + 1);
            if (!(n >= 0xdc00 && n <= 0xdfff)) return true;
            i += 1;
          } else if (c >= 0xdc00 && c <= 0xdfff) return true;
        }
      } else if (Array.isArray(v)) {
        for (const item of v) stack.push(item);
      } else if (v && typeof v === 'object') {
        for (const k of Object.keys(v)) { stack.push(k); stack.push(v[k]); }
      }
    }
    return false;
  };
  const cleanIds = (list, cap) => {
    const out = []; const seen = new Set(); let dropped = 0;
    for (const raw of Array.isArray(list) ? list : []) {
      const id = typeof raw === 'string' ? raw : '';
      if (!id || [...id].length > 128 || hasLoneSurrogate(id)
          || seen.has(id) || out.length >= cap) { dropped += 1; continue; }
      seen.add(id); out.push(id);
    }
    return { out, dropped };
  };
  const cleanPresets = (list) => {
    const out = []; const seen = new Set(); let dropped = 0;
    for (const x of Array.isArray(list) ? list : []) {
      const name = x && typeof x.name === 'string' ? x.name.trim() : '';
      const settings = x && x.settings && typeof x.settings === 'object' && !Array.isArray(x.settings)
        ? x.settings : null;
      let bytes = Infinity;
      try { bytes = settings ? new TextEncoder().encode(JSON.stringify(settings)).length : Infinity; } catch {}
      if (!name || [...name].length > 60 || !settings || bytes > 16384
          || hasLoneSurrogate(name) || hasLoneSurrogate(settings)
          || settingsTooDeep(settings)
          || /[\u0000-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/.test(name)
          || ['off', 'safe', 'balanced', 'strong', 'max'].includes(name.toLowerCase())
          || seen.has(name.toLowerCase()) || out.length >= 50) { dropped += 1; continue; }
      seen.add(name.toLowerCase()); out.push({ name, settings });
    }
    return { out, dropped };
  };
  const patchRaw = async (partial) => {
    const saved = await api('/v1/settings', { method: 'PATCH',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ ui: partial }) });
    if (saved && saved.ui) cache = saved.ui;
    else if (cache) cache = { ...cache, ...partial };
    return cache;
  };
  const enqueue = (fn) => {
    const run = queue.then(fn, fn);
    queue = run.then(() => {}, () => {});
    return run;
  };
  const load = () => {
    if (cache) return Promise.resolve(cache);
    if (!loading) {
      const gen = generation;
      loading = api('/v1/settings/document', { cache: false })
        .then(async (doc) => {
          const ui = (doc && doc.ui) || {};
          const migrated = await migrate(ui);
          // Cache is set only after migration succeeds: a failed
          // migration PATCH must not poison the cache and strand the
          // local copies with no retry on the next load.
          if (gen !== generation) return migrated;
          cache = migrated;
          try { buildSidebar(($('nav-search') || {}).value || ''); } catch {}
          return cache;
        })
        .catch((e) => { if (gen === generation) loading = null; throw e; })
        .then((ui) => { if (gen === generation) loading = null; return ui; });
    }
    return loading;
  };
  const migrate = async (ui) => {
    const partial = {};
    const keepLocal = new Set();
    const presets = localJson('omniroute_compression_presets_v1');
    if (Array.isArray(presets) && presets.length && isDefault.compression_presets(ui.compression_presets)) {
      const { out, dropped } = cleanPresets(presets);
      if (out.length) partial.compression_presets = out;
      if (dropped) keepLocal.add('omniroute_compression_presets_v1');
    }
    for (const [key, field, cap] of [['omniroute_hidden_nav', 'hidden_nav', 200],
        ['omniroute_shell_pins', 'shell_pins', 12]]) {
      const local = localJson(key);
      if (Array.isArray(local) && local.length && isDefault[field](ui[field])) {
        const { out, dropped } = cleanIds(local, cap);
        if (out.length) partial[field] = out;
        if (dropped) keepLocal.add(key);
      }
    }
    const prefs = localJson('omniroute_ui_prefs');
    if (prefs && typeof prefs === 'object') {
      if ([25, 50, 100, 200].includes(Number(prefs.log_page_size))
          && isDefault.log_page_size(ui.log_page_size)) {
        partial.log_page_size = Number(prefs.log_page_size);
      }
      if (typeof prefs.show_token_breakdown === 'boolean'
          && isDefault.show_token_breakdown(ui.show_token_breakdown)) {
        partial.show_token_breakdown = prefs.show_token_breakdown;
      }
      if (typeof prefs.default_combo === 'string' && prefs.default_combo
          && isDefault.default_combo(ui.default_combo)) {
        if (hasLoneSurrogate(prefs.default_combo)) keepLocal.add('omniroute_ui_prefs');
        else partial.default_combo = prefs.default_combo;
      }
    }
    // Never PATCH a value the gateway already holds: a no-op write still
    // lands in the audit log as if the operator changed something.
    for (const k of Object.keys(partial)) {
      if (JSON.stringify(partial[k]) === JSON.stringify(ui[k])) delete partial[k];
    }
    let result = ui;
    if (Object.keys(partial).length) {
      // Bypass the queue: load() is what migration runs inside, and a
      // queued patch waiting on load would deadlock. The response is
      // adopted only into the local result — the shared cache is set
      // by load() once migration as a whole has succeeded.
      const saved = await api('/v1/settings', { method: 'PATCH',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ ui: partial }) });
      result = (saved && saved.ui) || { ...ui, ...partial };
    }
    // Migrated (or superseded by a gateway value another client set):
    // remove the local copies so this browser never forks the truth
    // again. Copies that had entries dropped by the caps stay, so the
    // trimmed remainder is recoverable rather than silently lost.
    for (const k of ['omniroute_compression_presets_v1', 'omniroute_hidden_nav',
        'omniroute_shell_pins', 'omniroute_ui_prefs']) {
      if (!keepLocal.has(k)) storeRemove(k);
    }
    return result;
  };
  // Scalar patch. Ensures migration has run first so an early write
  // cannot skip it, and serializes against every other write.
  const patch = (partial) => enqueue(async () => {
    if (!cache) await load();
    const changed = {};
    for (const k of Object.keys(partial || {})) {
      if (JSON.stringify(partial[k]) !== JSON.stringify(cache[k])) changed[k] = partial[k];
    }
    if (!Object.keys(changed).length) return cache;
    return patchRaw(changed);
  });
  // Full-list fields (pins / hidden / presets) must never be written
  // from a stale cache: another tab may have changed the list since
  // this page loaded. Re-read the gateway copy inside the queue and
  // let the caller apply its delta to that fresh list.
  const mutateList = (field, fn) => enqueue(async () => {
    if (!cache) await load();
    const doc = await api('/v1/settings/document', { cache: false });
    const fresh = (doc && doc.ui) || {};
    const current = Array.isArray(fresh[field]) ? fresh[field] : [];
    const next = fn([...current]);
    if (!Array.isArray(next)) throw new Error('mutateList: ' + field + ' must return a list');
    if (JSON.stringify(next) === JSON.stringify(current)) {
      cache = fresh;
      return cache;
    }
    return patchRaw({ [field]: next });
  });
  const invalidate = () => { generation += 1; cache = null; loading = null; };
  const reload = () => { invalidate(); return load(); };
  // Adopt a fresher ui document another path already fetched (Settings
  // save/load). No-op before first load, so migration cannot be skipped.
  const adopt = (ui) => {
    if (!cache || !ui || typeof ui !== 'object') return false;
    cache = { ...cache, ...ui };
    return true;
  };
  return { load, patch, mutateList, invalidate, reload, adopt,
    get cache() { return cache; } };
})();

// ── icon accents: one accent only (UI-PLAN design contract). The old
// deterministic rainbow hash gave every sidebar/combo/key icon its own hue,
// which read as confetti and failed contrast in the light theme. The
// signature stays so call sites do not change.
function iconAccent(_itemId) {
  return 'var(--color-primary)';
}

// ── accent theme ── apply the stored accent choice before paint so there is no flash.
try {
  const accent = storeGet('omniroute_accent');
  if (accent === 'copper' || accent === 'red') {
    document.documentElement.dataset.accent = accent;
  }
} catch (e) { /* storage blocked: keep the default copper */ }

function setAccent(accent) {
  const root = document.documentElement;
  root.dataset.accent = accent === 'red' ? 'red' : 'copper';
  storeSet('omniroute_accent', accent);
}

// ── sidebar tree: 1:1 port of src/shared/constants/sidebarVisibility/sections.ts ──
const NAV = [
  { hideTitle: true, items: [
    { id: 'home', p: 'home', k: 'home', icon: 'home', label: 'Home', sub: 'Gateway status' },
  ]},
  // Setup-first order (Pedro 2026-12-22, reorder only — no entry merged
  // or hidden): add a provider, create a client key, then connect.
  { title: 'Gateway', k: 'gatewaySection', items: [
    { id: 'providers', p: 'providers', k: 'providers', icon: 'dns', label: 'Providers', sub: 'Connections · catalog' },
    { id: 'api-manager', p: 'apikeys', k: 'apiManager', icon: 'vpn_key', label: 'API Manager', sub: 'Client API keys' },
    { id: 'endpoints', p: 'endpoints', k: 'endpoints', icon: 'api', label: 'Endpoints', sub: 'Served AI surface · connect a client' },
    { id: 'combos', p: 'combos', k: 'combos', icon: 'layers', label: 'Combos', sub: 'Routing chains · live cascade' },
    { id: 'proxies', p: 'proxies', k: 'proxies', icon: 'lan', label: 'Proxies', sub: 'Egress pool' },
    { id: 'context-settings', p: 'compression', k: 'compressionMerged', icon: 'compress', label: 'Compression', sub: 'Modes, engines & savings' },
  ]},
  { title: 'Quota & cost', k: 'quotaCostSection', items: [
    { id: 'quota', p: 'quota', k: 'quotaMerged', icon: 'tune', label: 'Quota', sub: 'Provider quota · limits · sharing' },
    { id: 'costs-free-tiers', p: 'freetiers', k: 'costsFreeTiers', icon: 'request_quote', label: 'Free Tier Catalog', sub: 'Free providers to add' },
  ]},
  { title: 'Observe', k: 'observeSection', items: [
    { id: 'analytics', p: 'usage', k: 'usage', icon: 'analytics', label: 'Usage', sub: 'Analytics · providers · combos · cache' },
    { id: 'logs', p: 'logs', k: 'logs', icon: 'description', label: 'Logs', sub: 'Requests · export' },
    { id: 'audit', p: 'audit', k: 'auditLog', icon: 'policy', label: 'Audit log', sub: 'Management actions' },
    { id: 'radar', p: 'routingtrace', k: 'radar', icon: 'radar', label: 'Radar', sub: 'Routing decisions', pending: true },
  ]},
  { title: 'System', k: 'systemSection', items: [
    { id: 'health', p: 'health', k: 'health', icon: 'health_and_safety', label: 'Health', sub: 'Probes' },
    { id: 'runtime', p: 'runtime', k: 'runtime', icon: 'bolt', label: 'Runtime', sub: 'Process & RSS' },
    { id: 'resilience-connections', p: 'resilience', k: 'resilienceConnections', icon: 'shield', label: 'Resilience', sub: 'Cooldowns' },
  ]},
  { title: 'Tools', k: 'toolsSection', items: [
    { id: 'playground', p: 'playground', k: 'playground', icon: 'science', label: 'Playground', sub: 'Send a request · translator probe' },
    { id: 'batch', p: 'batch', k: 'batch', icon: 'view_list', label: 'Batch', sub: 'Jobs · upload files' },
  ]},
  { title: 'Settings', k: 'settingsSection', items: [
    { id: 'settings-security', p: 'security', k: 'settingsSecurity', icon: 'shield', label: 'Security', sub: 'Password & auth' },
    { id: 'settings-general', p: 'settings', k: 'settingsGeneral', icon: 'tune', label: 'General', sub: 'Limits, auth, appearance & sidebar' },
    { id: 'settings-storage', p: 'backup', k: 'settingsBackup', icon: 'backup', label: 'Backup & Restore', sub: 'Snapshots, export & restore' },
  ]},
  { title: 'Help', k: 'helpSection', items: [
    { id: 'docs', label: 'Docs', k: 'docs', icon: 'menu_book', sub: 'Upstream docs', href: 'https://github.com/diegosouzapw/OmniRoute' },
    { id: 'issues', label: 'Issues', k: 'issues', icon: 'bug_report', sub: 'Report a bug in this build', href: 'https://github.com/TheCalmBoy/omniroute-rust/issues' },
    { id: 'changelog', label: 'Changelog', k: 'changelog', icon: 'campaign', sub: 'Release notes', href: 'https://github.com/TheCalmBoy/omniroute-rust/releases' },
  ]},
];

// Entries flagged `pending` are built-but-not-implemented features: the route
// and handler exist, but the feature behind them does not yet. They stay out of
// the sidebar, search and quick-jump until the feature ships — drop the flag to
// reveal one. Keeping them here (rather than deleting) is deliberate: the NAV
// entry is the reminder that the work is outstanding.
const navVisible = (it) => !it.pending;
const visibleItems = (sec) => (sec.pending ? [] : sec.items.filter(navVisible));

const EXPANDED_KEY = 'sidebar-expanded-sections';
let expandedSections = null;
function loadExpanded() {
  if (expandedSections) return expandedSections;
  try { expandedSections = new Set(JSON.parse(storeGet(EXPANDED_KEY) || '[]')); } catch { expandedSections = new Set(); }
  // the original defaults every section to expanded
  if (!storeGet(EXPANDED_KEY)) NAV.forEach((sec, i) => { if (sec.title) expandedSections.add(i); });
  return expandedSections;
}
function saveExpanded() {
  storeSet(EXPANDED_KEY, JSON.stringify([...expandedSections]));
}

function buildSidebar(filter) {
  const nav = $('sidebar-nav');
  const q = (filter ?? '').toLowerCase().trim();
  nav.innerHTML = '';
  const expanded = loadExpanded();
  const hiddenIds = (window.__backendUi && window.__backendUi.cache
    && window.__backendUi.cache.hidden_nav) || [];
  let anyItem = false;
  NAV.forEach((sec, si) => {
    const items = visibleItems(sec)
      .filter((it) => it.id === 'home' || it.id === 'settings-general' || !hiddenIds.includes(it.id))
      .filter((it) => !q || (it.label + ' ' + (it.sub || '') + ' ' + (label(it.k, ''))).toLowerCase().includes(q));
    if (!items.length) return;
    anyItem = true;
    const isExp = q ? true : (sec.hideTitle ? true : expanded.has(si));
    if (sec.title) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'grp-toggle';
      btn.setAttribute('aria-expanded', isExp ? 'true' : 'false');
      btn.setAttribute('aria-controls', 'grp-items-' + si);
      btn.innerHTML = `<span class="dotmark"></span><span>${esc(label(sec.k, sec.title))}</span><span class="material-symbols-outlined" aria-hidden="true">${isExp ? 'keyboard_arrow_up' : 'keyboard_arrow_down'}</span>`;
      btn.addEventListener('click', () => {
        if (isExp) expanded.delete(si); else expanded.add(si);
        saveExpanded();
        buildSidebar(($('nav-search') || {}).value || '');
      });
      nav.appendChild(btn);
    }
    const wrap = document.createElement('div');
    wrap.id = 'grp-items-' + si;
    wrap.className = 'grp-items' + (isExp ? '' : ' collapsed');
    for (const it of items) {
      if (it.grp) {
        // in-section group caption (styled by the existing #sidebar-nav .grp rule)
        const gh = document.createElement('div');
        gh.className = 'grp';
        gh.textContent = label(it.k, it.title) || it.title || '';
        wrap.appendChild(gh);
        continue;
      }
      const a = document.createElement('a');
      if (it.href) { a.target = '_blank'; a.rel = 'noopener noreferrer'; a.href = it.href; }
      else { a.href = itemPath(it.id); a.dataset.page = it.p; a.dataset.itemId = it.id; }
      const l = label(it.k, it.label);
      const sub = subLabel(it.k, it.sub) || it.sub;
      const icon = it.icon ? `<span class="material-symbols-outlined" aria-hidden="true" style="color:${iconAccent(it.id)}">${esc(it.icon)}</span>` : '';
      a.innerHTML = icon + `<span class="txt"><div>${esc(l)}</div>` + (it.href ? '' : `<span title="${esc(sub)}">${esc(sub)}</span>`) + '</span>';
      if (!it.href) {
        if (CURRENT_ITEM ? it.id === CURRENT_ITEM : it.p === CURRENT_PAGE) {
          a.classList.add('active');
          a.setAttribute('aria-current', 'page');
        }
        a.addEventListener('click', (e) => {
          // Ctrl/Cmd/Shift/Alt/middle click means "open in a new tab or
          // window": let the browser follow the real href instead of
          // hijacking it into an in-page navigation.
          if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) return;
          e.preventDefault();
          nav.querySelectorAll('a').forEach((x) => { x.classList.remove('active'); x.removeAttribute('aria-current'); });
          a.classList.add('active');
          a.setAttribute('aria-current', 'page');
          CURRENT_ITEM = it.id;
          window.__quotaTab = null; window.__logsTab = null; window.__analyticsSection = null; window.__hostTab = {};
          setPage(it.p, { itemId: it.id, push: true });
        });
      }
      wrap.appendChild(a);
    }
    nav.appendChild(wrap);
  });
  if (q && !anyItem) {
    const none = document.createElement('div');
    none.className = 'grp';
    none.setAttribute('role', 'status');
    none.textContent = 'No pages match \u201c' + filter.trim() + '\u201d';
    nav.appendChild(none);
  }
}


// Upstream path for every sidebar entry, matching Next.js's file tree so a URL
// copied from the original OmniRoute works here. Keyed by nav item id.
const ITEM_PATH = {
  home: '/home',
  endpoints: '/dashboard/endpoint',
  'api-manager': '/dashboard/api-manager',
  providers: '/dashboard/providers',
  proxies: '/dashboard/proxies',
  'embedded-services': '/dashboard/providers/services',
  combos: '/dashboard/combos',
  'combos-live': '/dashboard/combos/live',
  combostudio: '/dashboard/combos/live',
  quota: '/dashboard/quota',
  limits: '/dashboard/limits',
  'costs-quota-share': '/dashboard/costs/quota-share',
  'context-settings': '/dashboard/context/settings',
  'context-combos': '/dashboard/context/combos',
  'context-caveman': '/dashboard/context/caveman',
  'context-rtk': '/dashboard/context/rtk',
  'context-headroom': '/dashboard/context/headroom',
  'context-session-dedup': '/dashboard/context/session-dedup',
  'context-ccr': '/dashboard/context/ccr',
  'context-llmlingua': '/dashboard/context/llmlingua',
  'context-lite': '/dashboard/context/lite',
  'context-aggressive': '/dashboard/context/aggressive',
  'context-ultra': '/dashboard/context/ultra',
  'context-omniglyph': '/dashboard/context/omniglyph',
  'compression-studio': '/dashboard/compression/studio',
  'compression-exclusions': '/dashboard/compression/exclusions',
  'cli-code': '/dashboard/cli-code',
  'traffic-inspector': '/dashboard/logs/traffic-inspector',
  'log-export': '/dashboard/log-export',
  analytics: '/dashboard/analytics',
  'analytics-combo-health': '/dashboard/analytics/combo-health',
  'analytics-utilization': '/dashboard/analytics/utilization',
  cache: '/dashboard/cache',
  'analytics-compression': '/dashboard/analytics/compression',
  'provider-stats': '/dashboard/provider-stats',
  'costs-free-tiers': '/dashboard/free-tiers',
  radar: '/dashboard/radar',
  activity: '/dashboard/logs/activity',
  logs: '/dashboard/logs',
  audit: '/dashboard/audit',
  health: '/dashboard/health',
  runtime: '/dashboard/runtime',
  'resilience-connections': '/dashboard/resilience/connections',
  translator: '/dashboard/translator',
  playground: '/dashboard/playground',
  batch: '/dashboard/batch',
  'batch-files': '/dashboard/batch/files',
  'settings-general': '/dashboard/settings/general',
  'settings-storage': '/dashboard/backup',
  backup: '/dashboard/backup',
  'settings-appearance': '/dashboard/settings/appearance',
  'settings-resilience': '/dashboard/settings/resilience',
  'settings-security': '/dashboard/settings/security',
  'settings-sidebar': '/dashboard/settings/sidebar',
  changelog: '/dashboard/changelog',
};
// Path for a nav item, falling back to `/dashboard/<id>`.
function itemPath(id) {
  return ITEM_PATH[id] || ('/dashboard/' + id);
}
// Analytics consolidation: the five thin analytics pages are sections of
// Usage now (in-page tabs), not sidebar entries. Old page ids and deep
// links alias to the matching section so bookmarks keep working. Hidden-nav
// ids for the removed entries stay harmless: sidebar settings preserves
// unknown ids, and buildSidebar simply never matches them.
const ANALYTICS_SECTION_BY_PAGE = {
  combohealth: 'combos', providerstats: 'providers',
  compressionstats: 'compression-cache', cachehealth: 'compression-cache',
  utilization: 'utilization',
};
const ANALYTICS_SECTION_BY_PATH = {
  '/dashboard/analytics/combo-health': 'combos',
  '/dashboard/provider-stats': 'providers',
  '/dashboard/analytics/compression': 'compression-cache',
  '/dashboard/cache': 'compression-cache',
  '/dashboard/analytics/utilization': 'utilization',
};
const ANALYTICS_SECTION_PATH = {
  overview: '/dashboard/analytics', providers: '/dashboard/provider-stats',
  combos: '/dashboard/analytics/combo-health',
  'compression-cache': '/dashboard/analytics/compression',
  utilization: '/dashboard/analytics/utilization',
};

// Reverse lookup: which nav item owns this path?
function itemFromPath(pathname) {
  const clean = pathname.replace(/\/+$/, '') || '/home';
  // Upstream splits cooldowns into its own page; this fork folds it into the
  // single Resilience page, so that upstream URL resolves to the Resilience
  // entry instead of falling through to Home.
  if (clean === '/dashboard/resilience/cooldowns') {
    for (const sec of NAV) for (const it of sec.items) if (it.id === 'resilience-connections') return it;
  }
  // IA dedupe: old duplicate entries alias to the one canonical entry.
  // (Sidebar visibility prefs may still hold the removed ids; harmless.)
  const PATH_ALIAS = {
    '/dashboard/limits': 'quota', '/dashboard/costs/quota-share': 'quota',
    '/dashboard/context/combos': 'context-settings', '/dashboard/context/caveman': 'context-settings',
    '/dashboard/context/rtk': 'context-settings', '/dashboard/context/headroom': 'context-settings',
    '/dashboard/context/session-dedup': 'context-settings', '/dashboard/context/ccr': 'context-settings',
    '/dashboard/context/llmlingua': 'context-settings', '/dashboard/context/lite': 'context-settings',
    '/dashboard/context/aggressive': 'context-settings', '/dashboard/context/ultra': 'context-settings',
    '/dashboard/context/omniglyph': 'context-settings', '/dashboard/compression/studio': 'context-settings',
    '/dashboard/compression/exclusions': 'context-settings',
    '/dashboard/logs/traffic-inspector': 'logs', '/dashboard/log-export': 'logs',
    '/dashboard/logs/activity': 'logs', '/dashboard/combos/live': 'combos',
    '/dashboard/settings/resilience': 'resilience-connections',
    '/dashboard/cli-code': 'endpoints', '/dashboard/translator': 'playground',
    '/dashboard/batch/files': 'batch', '/dashboard/settings/appearance': 'settings-general',
    '/dashboard/settings/sidebar': 'settings-general', '/dashboard/providers/services': 'providers',
    // Plausible typed/bookmarked names for pages whose canonical path
    // differs; without these they fell through to Home silently.
    '/dashboard/usage': 'analytics', '/dashboard/settings': 'settings-general',
    '/dashboard/security': 'settings-security', '/dashboard/resilience': 'resilience-connections',
    '/dashboard/home': 'home', '/dashboard/compression': 'context-settings',
    '/dashboard/free-tiers': 'costs-free-tiers', '/dashboard/endpoints': 'endpoints',
    '/dashboard/api-keys': 'api-manager',
  };
  if (PATH_ALIAS[clean]) {
    for (const sec of NAV) for (const it of sec.items) if (it.id === PATH_ALIAS[clean]) return it;
  }
  for (const sec of NAV) {
    for (const it of sec.items) {
      if (it.href) continue;
      if (ITEM_PATH[it.id] === clean) return it;
    }
  }
  // Exact paths only: a prefix fallback silently landed typo'd subpaths
  // (/dashboard/logs/anything, /dashboard/settings/general/typo) on the
  // parent page and rewrote the URL, hiding the mistake. The one real
  // sub-route is a provider detail, /dashboard/providers/<id>.
  if (/^\/dashboard\/providers\/[^/]+$/.test(clean)) {
    for (const sec of NAV) for (const it of sec.items) if (it.id === 'providers') return it;
  }
  return null;
}

// ── page registry ──
// The Backup & Restore page shipped as PAGES.storage; /dashboard/backup is the
// route this fork's nav exposes for it, so alias rather than duplicate ~290 lines.
const PAGES = {};
let CURRENT_PAGE = 'home';
// Boot renders exactly once. registerPage (module load), boot.js
// re-dispatch and post-auth each used to call setPage, mounting
// the landing page 3-4x and refetching every endpoint each time — home
// alone fired ~48 API calls. Until BOOT_READY, setPage only records the
// target; the boot sequence flips it and renders once.
let BOOT_READY = false;
let resolveHomeModule = null;
window.__homeModuleReady = new Promise((r) => { resolveHomeModule = r; });
window.__pageRegistered = (id) => { if (id === 'home' && resolveHomeModule) resolveHomeModule(); };
// The specific sidebar entry the user landed on, when one is known. Needed
// because several entries share one page (three '#logs' items); highlighting by
// page id alone lights up all of them.
let CURRENT_ITEM = null;
let HOME_TIMER = null;
function stopHomePolling() {
  if (HOME_TIMER) { clearInterval(HOME_TIMER); HOME_TIMER = null; }
}
function navItemFor(pageId, preferId) {
  // Several sidebar entries can share one page (three 'logs' items: traffic
  // inspector, activity, logs). Prefer the entry whose own id matches the hash
  // that was navigated to, so the title/sub match what the user clicked.
  let firstMatch = null;
  for (const sec of NAV) {
    for (const it of sec.items) {
      if (it.p !== pageId) continue;
      if (preferId && it.id === preferId) return it;
      if (!firstMatch) firstMatch = it;
    }
  }
  return firstMatch;
}
// ── page URL sync ────────────────────────────────────────────────────────
// Pages are client-side views of one document, so the URL must carry the
// current page or a refresh/deep-link always boots to 'home'. Log pages and
// the like are reached by opening the sidebar link, so the hash is the
// natural target: /dashboard#logs, /dashboard#traffic-inspector.
// Real paths instead of fragments: `/dashboard/<section>[/<item>]` mirrors
// upstream's Next.js file tree (`dashboard/logs/activity/page.tsx`). The path
// segment IS the sidebar entry, so three 'logs' pages stay distinguishable.
//
// NOTE: `setPage` takes the page id, not the item id. The URL is derived from
// the item the user clicked, then the path is parsed back on refresh/deep link.
// A ?tab= value is only honoured when the page actually has that tab.
// Storing garbage rendered the default tab while syncPath wrote
// ?tab=garbage back into the URL forever. HOST_TABS is defined below;
// this is only called after the script has fully loaded.
function validTabFor(pageId, tab) {
  if (!tab || typeof tab !== 'string') return null;
  if (pageId === 'quota') return ['overview', 'limits', 'share'].includes(tab) ? tab : null;
  if (pageId === 'logs') return ['requests', 'export'].includes(tab) ? tab : null;
  const tabs = HOST_TABS[pageId];
  return tabs && tabs.some(([tid]) => tid === tab) ? tab : null;
}
function pageFromPath() {
  if (location.pathname === '/home' || location.pathname === '/dashboard' || location.pathname === '/dashboard/') return 'home';
  const section = ANALYTICS_SECTION_BY_PATH[location.pathname.replace(/\/+$/, '')];
  if (section) { window.__analyticsSection = section; return 'usage'; }
  const cleanPath = location.pathname.replace(/\/+$/, '');
  if (cleanPath === '/dashboard/limits') { window.__quotaTab = 'limits'; return 'quota'; }
  if (cleanPath === '/dashboard/costs/quota-share') { window.__quotaTab = 'share'; return 'quota'; }
  if (cleanPath === '/dashboard/log-export') { window.__logsTab = 'export'; return 'logs'; }
  if (cleanPath === '/dashboard/combos/live') return 'combostudio';
  const tabParam = new URLSearchParams(location.search).get('tab');
  const HOST_BY_PATH = { '/dashboard/cli-code': ['endpoints', 'connect'],
    '/dashboard/translator': ['playground', 'translator'],
    '/dashboard/batch/files': ['batch', 'files'],
    '/dashboard/settings/appearance': ['settings', 'appearance'],
    '/dashboard/settings/sidebar': ['settings', 'sidebar'],
    '/dashboard/providers/services': ['providers', 'main'] };
  if (HOST_BY_PATH[cleanPath]) { const [host, tab] = HOST_BY_PATH[cleanPath];
    window.__hostTab = { ...(window.__hostTab || {}), [host]: tab }; return host; }
  if (tabParam) {
    if (cleanPath === '/dashboard/quota') window.__quotaTab = validTabFor('quota', tabParam) || 'overview';
    else if (cleanPath === '/dashboard/logs') window.__logsTab = validTabFor('logs', tabParam) || 'requests';
    else { const it0 = itemFromPath(location.pathname);
      if (it0) window.__hostTab = { ...(window.__hostTab || {}), [it0.p]: validTabFor(it0.p, tabParam) }; }
  } else {
    // Back to the bare path means the default tab — clear stale tab state
    // or the page re-canonicalises the URL back to the tab we left.
    if (cleanPath === '/dashboard/quota') window.__quotaTab = 'overview';
    else if (cleanPath === '/dashboard/logs') window.__logsTab = 'requests';
    else { const it0 = itemFromPath(location.pathname);
      if (it0 && window.__hostTab) window.__hostTab = { ...window.__hostTab, [it0.p]: null }; }
  }
  const it = itemFromPath(location.pathname);
  if (it) return it.p;
  // Unknown route: say so and keep the URL the operator typed/bookmarked.
  // Landing on Home and rewriting the URL hid typos and stale bookmarks.
  return 'notfound';
}

// Sync the URL to the entry the user is on, replacing it in place (no history
// bloat from re-renders) and pushing a real entry on actual navigation.
function syncPath(id, itemId, { push = false, search = null } = {}) {
  if (id === 'notfound') return location.pathname + location.search;
  let target = itemId;
  if (!target) {
    const it = navItemFor(id, null);
    target = it ? it.id : id;
  }
  let want = (id === 'usage' && window.__analyticsSection && ANALYTICS_SECTION_PATH[window.__analyticsSection])
    || (id === 'combostudio' ? '/dashboard/combos/live' : itemPath(target));
  const rawTab = id === 'quota' ? window.__quotaTab
    : id === 'logs' ? window.__logsTab
    : (window.__hostTab && window.__hostTab[id]) || null;
  const validTab = validTabFor(id, rawTab);
  const tabQ = validTab && validTab !== 'overview' && validTab !== 'requests' && validTab !== 'main'
    ? validTab : null;
  if (tabQ) want += '?tab=' + encodeURIComponent(tabQ);
  // A provider detail is a sub-route of Providers: re-rendering the page
  // (language switch, refresh) must not rewrite its URL back to the list.
  const searchQ = id === 'providers' ? (search ?? new URLSearchParams(location.search).get('search')) : null;
  if (searchQ && !tabQ) want += '?search=' + encodeURIComponent(searchQ);
  if (!push && id === 'providers' && /^\/dashboard\/providers\/[^/]+\/?$/.test(location.pathname)
      && !location.pathname.endsWith('/services')) want = location.pathname;
  const current = itemFromPath(location.pathname);
  // An alias path for the same entry (/dashboard/usage) is left as typed,
  // unless the URL carries a ?tab= this page does not have — that stale
  // param is canonicalised away instead of preserved forever.
  const staleTab = new URLSearchParams(location.search).has('tab') && !tabQ;
  if ((location.pathname + location.search) !== want
      && (staleTab || !(current && current.id === target && !tabQ && id !== 'combostudio'))) {
    if (push) history.pushState(null, '', want);
    else history.replaceState(history.state, '', want);
  }
  window.__lastDashboardUrl = location.pathname + location.search;
  return want;
}


// ── merged-page host tabs (IA consolidation) ─────────────────────────────
// Thin pages merged into a host as tabs, reusing their existing renderers:
// CLI Code→Endpoints, Translator→Playground, Batch files→Batch,
// Appearance/Sidebar→Settings General. Local providers (Ollama…)
// are normal Providers entries — no separate local tab.
const HOST_TABS = {
  endpoints: [['main', 'Endpoints'], ['connect', 'Connect a client', 'clicode']],
  playground: [['main', 'Playground'], ['translator', 'Translator probe', 'translator']],
  batch: [['main', 'Jobs'], ['files', 'Upload files', 'batchfiles']],
  settings: [['main', 'General'], ['appearance', 'Appearance', 'appearance'], ['sidebar', 'Sidebar', 'sidebarsettings']],
};
function wrapHostTabs(id) {
  const tabs = HOST_TABS[id];
  const page = PAGES[id];
  if (!tabs || !page || page.__hostWrapped) return;
  page.__hostWrapped = true;
  const origBody = page.body.bind(page);
  // Pages that repaint themselves in place (settings paint()) must render the
  // inner body, not page.body() — the wrapped body includes the tab bar, so
  // each repaint nested another copy of it.
  page.__hostInnerBody = origBody;
  const origAfter = page.after ? page.after.bind(page) : null;
  const curTab = () => {
    const t = (window.__hostTab || {})[id];
    return tabs.some(([tid]) => tid === t) ? t : 'main';
  };
  page.body = () => {
    const tab = curTab();
    // Provider detail is a sub-route, not the Providers list: breadcrumb
    // only, no Providers/Local tab header above it.
    const provDetail = id === 'providers' && tab === 'main'
      && (/^\/dashboard\/providers\/[^/]+\/?$/.test(location.pathname)
        && !location.pathname.endsWith('/services') || window.__dashboardProviderDetail);
    const bar = provDetail ? '' : '<div class="ui-tabs" id="ht-bar-' + id + '" role="tablist" aria-label="' + esc(page.title || id) + ' sections">' +
      tabs.map(([tid, label]) => '<button type="button" role="tab" id="ht-' + id + '-' + tid +
        '" aria-selected="' + (tab === tid) + '" aria-controls="ht-section" data-hosttab="' + tid + '">' +
        esc(label) + '</button>').join('') + '</div>';
    const sub = tabs.find(([tid]) => tid === tab);
    const inner = tab !== 'main' && sub[2] && PAGES[sub[2]] ? PAGES[sub[2]].body() : origBody();
    return '<div class="ui-page">' + bar + '<div id="ht-section"' +
      (provDetail ? '' : ' role="tabpanel" aria-labelledby="ht-' + id + '-' + tab + '"') +
      '>' + inner + '</div></div>';
  };
  page.after = async () => {
    document.querySelectorAll('[data-hosttab]').forEach((b) => {
      b.addEventListener('click', () => {
        window.__hostTab = { ...(window.__hostTab || {}), [id]: b.dataset.hosttab === 'main' ? null : b.dataset.hosttab };
        setPage(id, { push: true });
      });
      b.addEventListener('keydown', (e) => {
        if (e.key !== 'ArrowRight' && e.key !== 'ArrowLeft') return;
        e.preventDefault();
        const ids = tabs.map(([tid]) => tid);
        const next = ids[(ids.indexOf(curTab()) + (e.key === 'ArrowRight' ? 1 : ids.length - 1)) % ids.length];
        window.__hostTab = { ...(window.__hostTab || {}), [id]: next === 'main' ? null : next };
        setPage(id, { push: true });
        const btn = document.getElementById('ht-' + id + '-' + next);
        if (btn) btn.focus();
      });
    });
    const tab = curTab();
    const sub = tabs.find(([tid]) => tid === tab);
    if (tab !== 'main' && sub[2] && PAGES[sub[2]]) {
      if (PAGES[sub[2]].after) await PAGES[sub[2]].after();
    } else if (origAfter) await origAfter();
  };
}

// Page lifecycle: mounts register teardown (Preact unmount, listener
// abort, drawer close) here; setPage runs it before wiping #page, or
// pollers/listeners from every visit accumulate forever.
window.__pageCleanups = window.__pageCleanups || [];
window.__pageGen = 0;
function runPageCleanups() {
  const list = window.__pageCleanups.splice(0);
  for (const fn of list) { try { fn(); } catch { /* teardown must not block nav */ } }
  // Body-appended overlays (boot dialogs, select lists, the legacy modal)
  // are not inside #page, so wiping #page alone left them floating over
  // the next page with Escape no longer reaching them.
  if (window.uiCloseDialogs) { try { window.uiCloseDialogs(); } catch { /* noop */ } }
  if (window.uiCloseSelects) { try { window.uiCloseSelects(); } catch { /* noop */ } }
  const legacy = document.getElementById('modal');
  if (legacy) legacy.style.display = 'none';
}
// Error boundary surface: replaces the page (never appends under a
// skeleton or the previous page) and offers in-place retry before the
// nuclear full Reload.
function renderPageError(crumb, id, itemId, e) {
  const host = $('page');
  if (!host) return;
  host.innerHTML = crumb
    + '<div class="ui-card"><div class="ui-card-body">'
    + '<div class="ui-error" role="alert">This page failed to load: '
    + esc(plainErrorText(e && e.message) || 'unknown error') + '</div>'
    + '<p style="margin:var(--sp-3) 0 0;display:flex;gap:var(--sp-2);flex-wrap:wrap">'
    + '<button type="button" class="ui-btn primary" data-page-retry>Retry</button>'
    + '<button type="button" class="ui-btn ghost" data-page-reload>Reload</button>'
    + '</p></div></div>';
  const retry = host.querySelector('[data-page-retry]');
  if (retry) retry.addEventListener('click', () => setPage(id, { itemId }));
  const reload = host.querySelector('[data-page-reload]');
  if (reload) reload.addEventListener('click', () => location.reload());
}
function setPage(id, { sync = true, itemId = null, push = false, search = null } = {}) {
  if (ANALYTICS_SECTION_BY_PAGE[id]) {
    window.__analyticsSection = ANALYTICS_SECTION_BY_PAGE[id];
    id = 'usage'; itemId = 'analytics';
  }
  // IA dedupe: merged pages are tabs of their canonical page now.
  if (id === 'limits' || id === 'quotashare') {
    window.__quotaTab = id === 'limits' ? 'limits' : 'share';
    id = 'quota'; itemId = 'quota';
  }
  if (id === 'logexport') { id = 'logs'; itemId = 'logs'; }
  const MERGED = { clicode: ['endpoints', 'connect', 'endpoints'],
    translator: ['playground', 'translator', 'playground'],
    batchfiles: ['batch', 'files', 'batch'],
    appearance: ['settings', 'appearance', 'settings-general'],
    sidebarsettings: ['settings', 'sidebar', 'settings-general'],
    embeddedservices: ['providers', 'main', 'providers'] };
  if (MERGED[id]) { const [host, tab, item] = MERGED[id];
    window.__hostTab = { ...(window.__hostTab || {}), [host]: tab }; id = host; itemId = item; }
  if (!BOOT_READY) { CURRENT_PAGE = id; if (itemId) CURRENT_ITEM = itemId; return; }
  wrapHostTabs(id);
  const p = PAGES[id];
  if (!p) return;
  // Only a call that actually navigates may consume the current page's
  // teardown. Running cleanups before the BOOT_READY/page-exists checks
  // unmounted a page that stayed on screen (boot render, unknown ids).
  runPageCleanups();
  const gen = ++window.__pageGen;
  if (itemId) CURRENT_ITEM = itemId;
  else if (!itemId && CURRENT_ITEM) {
    // Clicking a different page should drop the old item highlight; a page
    // reached by path without a known item keeps whatever was current.
    const stillThere = NAV.some((s) => s.items.some((i) => i.id === CURRENT_ITEM && i.p === id));
    if (!stillThere) CURRENT_ITEM = null;
  }
  stopHomePolling();
  CURRENT_PAGE = id;
  document.body.classList.remove('page-wide');
  // Resolve the entry from the item we navigated to, else the URL's path
  // segment, else any entry for the page.
  // Exact path lookup first: entries like context-caveman (/dashboard/context/
  // caveman) never match by last segment alone and fell back to the page's
  // first entry, rewriting deep links to it.
  const preferId = itemId || (itemFromPath(location.pathname) || {}).id || (location.pathname.split('/').filter(Boolean).pop() || '');
  const it = navItemFor(id, preferId);
  // The resolved entry is the authority on which sidebar row is current —
  // history restores and deep links never pass an itemId.
  if (it && !it.href) CURRENT_ITEM = it.id;
  $('page-title').textContent = it ? label(it.k, it.label) : p.title;
  document.title = (it ? label(it.k, it.label) : p.title) + ' · OmniRoute';
  $('page-sub').textContent = it ? (subLabel(it.k, it.sub, it.subKey) || it.sub || '') : '';
  $('page-icon').textContent = (it && it.icon) || 'widgets';
  const iconEl = $('page-icon');
  iconEl.style.color = it ? iconAccent(it.id) : 'var(--color-primary)';
  const sectionOf = (() => {
    for (const sec of NAV) for (const it of sec.items) if (it.p === id) return sec;
    return null;
  })();
  const crumbHome = T('sidebar.home') || 'Home';
  const crumbItem = it ? label(it.k, it.label) : p.title;
  const crumbSection = (sectionOf && sectionOf.title) ? label(sectionOf.k, sectionOf.title) : '';
  const crumbParts = [crumbHome,
    ...(crumbSection && crumbSection !== crumbHome && crumbSection !== crumbItem ? [crumbSection] : []),
    ...(crumbItem !== crumbHome ? [crumbItem] : [])];
  const crumb = '<div class="breadcrumb">' + crumbParts.map((part, i) =>
    (i ? '<span class="material-symbols-outlined" aria-hidden="true" style="font-size:14px">chevron_right</span>' : '')
    + (i === 0 ? `<a href="/home">${esc(part)}</a>`
      : i === crumbParts.length - 1 ? `<b>${esc(part)}</b>` : `<span>${esc(part)}</span>`)).join('') + '</div>';
  // Error boundary around body() too: a throwing body used to leave the
  // previous page sitting under the new title. Host-tab bodies call the
  // sub-page body() inside this same expression, so they are covered.
  let bodyFailed = false;
  try {
    $('page').innerHTML = crumb + p.body();
  } catch (e) {
    bodyFailed = true;
    renderPageError(crumb, id, (it && it.id) || itemId, e);
  }
  if (!bodyFailed) {
    $('page').querySelectorAll('[data-goto]').forEach((el) => {
      el.addEventListener('click', () => setPage(el.dataset.goto, { push: true }));
    });
    if (p.after) {
      Promise.resolve().then(() => p.after()).catch((e) => {
        if (gen !== window.__pageGen) return;
        renderPageError(crumb, id, (it && it.id) || itemId, e);
      });
    }
  }
  // Write the URL from the entry we actually resolved (`it`), not the raw
  // argument — on a deep link like /dashboard/logs/activity the caller passes
  // only the page id, and using that would drop the item segment.
  if (sync) syncPath(id, (it && it.id) || itemId, { push, search });
  // The active row lives in the sidebar DOM; rebuild it whenever the
  // current item may have changed (Back/Forward, deep links).
  const nav = document.getElementById('sidebar-nav');
  if (nav) nav.querySelectorAll('a[data-item-id]').forEach((a) => {
    a.classList.toggle('active', a.dataset.itemId === CURRENT_ITEM);
  });
  window.scrollTo(0, 0);
}
function statusBadge(s) { return `<span class="${s < 400 ? 's-ok' : 's-err'}">${s}</span>`; }
function fmtKb(kb) { return kb >= 1048576 ? (kb / 1048576).toFixed(1) + ' GB' : Math.round(kb / 1024) + ' MB'; }
// Single toast owner. boot.js uiToast delegates here; two implementations
// sharing #toast with separate timers let either hide the other's message
// early, and error persistence depended on which dialect a page spoke.
// #toast itself is visual only: flipping role alert<->status on the same
// node after setting text made screen-reader announcement unreliable, so
// announcements go through two persistent live regions (the same ids
// boot.js announce() uses).
function toastLiveRegion(kind) {
  const id = 'ui-live-' + kind;
  let el = document.getElementById(id);
  if (!el) {
    el = document.createElement('div');
    el.id = id;
    el.className = 'sr-only';
    el.setAttribute('role', kind === 'assertive' ? 'alert' : 'status');
    el.setAttribute('aria-live', kind);
    document.body.appendChild(el);
  }
  return el;
}
function toast(msg, ok = true, actionLabel, onAction) {
  const t = $('toast');
  const raw = typeof msg === 'string' ? msg : ((msg && msg.detail) || (msg && msg.ok ? 'saved \u2713' : 'error'));
  const text = ok ? raw : (plainErrorText(raw) || 'Something went wrong.');
  // Same fact twice in a row is noise (and double screen-reader speech):
  // refresh the visible toast instead of re-announcing it.
  const now = Date.now();
  if (!actionLabel && t.__lastText === text && t.__lastOk === ok && now - (t.__lastAt || 0) < 4000
      && t.style.opacity !== '0') {
    t.__lastAt = now;
    clearTimeout(t.__hide);
    t.__hide = setTimeout(() => { t.style.opacity = 0; t.style.pointerEvents = 'none'; }, ok ? 2400 : 8000);
    return;
  }
  t.__lastText = text; t.__lastOk = ok; t.__lastAt = now;
  t.removeAttribute('role');
  t.textContent = text;
  t.style.background = ok ? 'var(--ok)' : 'var(--bad)';
  t.style.pointerEvents = actionLabel ? 'auto' : 'none';
  if (actionLabel && onAction) {
    const b = document.createElement('button');
    b.type = 'button'; b.textContent = actionLabel;
    b.style.cssText = 'margin-left:10px;font:inherit;font-weight:700;background:none;border:0;'
      + 'text-decoration:underline;cursor:pointer;color:inherit;padding:6px 8px;min-height:32px';
    b.addEventListener('click', () => { t.style.opacity = 0; t.style.pointerEvents = 'none'; onAction(); });
    t.appendChild(b);
  }
  const live = toastLiveRegion(ok ? 'polite' : 'assertive');
  live.textContent = '';
  requestAnimationFrame(() => { live.textContent = actionLabel ? text + ' ' + actionLabel : text; });
  t.style.opacity = 1;
  clearTimeout(t.__hide);
  t.__hide = setTimeout(() => { t.style.opacity = 0; t.style.pointerEvents = 'none'; },
    actionLabel ? 8000 : (ok ? 2400 : 8000));
}

// ── pages ──
PAGES.notfound = {
  title: 'Page not found',
  body: () => {
    const path = location.pathname.replace(/\/+$/, '') || location.pathname;
    const changelog = path === '/dashboard/changelog';
    return `<div class="ui-card"><div class="ui-card-body">
      <div class="ui-error" role="alert">${changelog
        ? 'Release notes live on GitHub, not in this dashboard.'
        : `No dashboard page at <code>${esc(path)}</code>. The link may be mistyped or from an older version.`}</div>
      <p style="margin:var(--sp-3) 0 0;display:flex;gap:var(--sp-2);flex-wrap:wrap">
        ${changelog ? '<a class="ui-btn primary" href="https://github.com/TheCalmBoy/omniroute-rust/releases" target="_blank" rel="noopener noreferrer" aria-label="Open release notes (opens in new tab)">Open release notes</a>' : ''}
        <button type="button" class="ui-btn ghost" data-notfound-back>Back</button>
        <button type="button" class="ui-btn${changelog ? ' ghost' : ' primary'}" data-goto="home">Go to Home</button>
      </p></div></div>`;
  },
};
PAGES.notfound.after = () => {
  const back = document.querySelector('[data-notfound-back]');
  if (back) back.addEventListener('click', () => {
    if (history.length > 1) history.back();
    else setPage('home', { push: true });
  });
};
PAGES.home = {
  title: 'Home',
  legacyHome: true,
  body: () => {
    const hw = (k, fb) => T('home.' + k) || fb;
    const cw = (k, fb) => T('common.' + k) || fb;
    const step = (n, icon, color, target, title, desc) => `
      <button type="button" class="qs-step" data-goto="${esc(target)}">
        <span class="material-symbols-outlined" aria-hidden="true" style="color:${color}">${icon}</span>
        <div><b>${esc(title)}</b><span>${desc}</span></div>
      </button>`;
    const base = location.origin + '/v1/';
    // Locale strings carry rich-text tags (<endpoint>\u2026</endpoint>) and a
    // {url} placeholder for the real renderer; the legacy fallback must
    // not flash them verbatim.
    const clean = (s) => esc(String(s).replace(/<\/?[a-z]+>/gi, '').replace('{url}', base));
    return `
      <div class="qs-card">
        <div class="qs-head">
          <div>
            <h3>${esc(hw('quickStart', 'Quick start'))}</h3>
            <p>${esc(hw('quickStartDesc', 'Four steps to connect providers, route models and watch the gateway.'))}</p>
          </div>
          <a class="docs-btn save" href="https://github.com/diegosouzapw/OmniRoute" target="_blank" style="text-decoration:none">
            <span class="material-symbols-outlined" aria-hidden="true" style="font-size:16px;vertical-align:-3px">menu_book</span> ${esc(hw('fullDocs', 'Full docs'))}
          </a>
        </div>
        <div class="qs-grid">
          ${step(1, 'vpn_key', 'var(--color-accent-light)', 'apikeys', hw('step1Title', '1. Create an API key'), clean(hw('step1Desc', 'Go to <endpoint>API Manager</endpoint> and issue one key per environment.')))}
          ${step(2, 'dns', '#38d39f', 'providers', hw('step2Title', '2. Connect a provider'), clean(hw('step2Desc', 'Add an account under Providers — API key, OAuth sign-in where the provider offers it, or a free tier. The built-in OpenCode free lane is separate and stays off until you opt in there.')))}
          ${step(3, 'terminal', '#f59e0b', 'endpoints', hw('step3Title', '3. Configure your client'), clean(hw('step3Desc', 'Point your IDE or API client at <code>' + base + '</code>.')))}
          ${step(4, 'monitoring', 'var(--color-primary)', 'logs', hw('step4Title', '4. Monitor &amp; optimise'), clean(hw('step4Desc', 'Track tokens, cost and errors in the request log and analytics.')))}
        </div>
      </div>
      <div class="panels panels-stack">
        <div class="panel home-topology-panel">
          <h3>${esc(hw('providerTopology', 'Provider topology'))}</h3>
          <div class="panel-sub"><span id="topo-count">…</span></div>
          <div class="legend" style="margin-bottom:12px">
            <span class="l-on"><i></i>${esc(cw('active', 'Active'))}</span>
            <span class="l-recent"><i></i>${esc(hw('topologyLegendRecent', 'Recent'))}</span>
            <span class="l-err"><i></i>${esc(cw('errors', 'Errors'))}</span>
          </div>
          <div class="node-list" id="home-providers"><span class="muted small">${esc(T('common.loading') || 'loading…')}</span></div>
        </div>
        <div class="panel home-recent-panel">
          <h3>${esc(hw('recentRequests', 'Recent Requests'))}</h3>
          <div class="home-log-scroll">
            <table>
              <thead><tr><th>${esc(hw('recentRequestsWhen', 'Time'))}</th><th>${esc(hw('recentRequestsModel', 'Model'))}</th><th>${esc(hw('recentRequestsAccount', 'Account'))}</th><th>${esc(hw('recentRequestsRequester', 'Requester'))}</th><th>${esc(hw('recentRequestsReasoning', 'Reasoning'))}</th><th>${esc(hw('recentRequestsEndpoint', 'Endpoint'))}</th><th>${esc(hw('recentRequestsIp', 'IP'))}</th><th>${esc(hw('recentRequestsTokens', 'In / Out'))}</th></tr></thead>
              <tbody id="home-logs"></tbody>
            </table>
          </div>
        </div>
      </div>`;
  },
  after: async () => {
    const cw = (k, fb) => T('common.' + k) || fb;
    const refresh = async (live = false) => {
      const [providers, logs] = await Promise.all([
        api('/v1/providers', live ? { cache: false } : {}).catch(() => null),
        readLogs({ limit: 60, cache: live ? false : undefined }).catch(() => null),
      ]);
      if (CURRENT_PAGE !== 'home') return;
      drawHomeProviders(providers, cw);
      drawHomeLogs(logs, cw);
    };
    await refresh();
    if (CURRENT_PAGE === 'home') {
      HOME_TIMER = setInterval(() => refresh(true), 3000);
      window.__pageCleanups.push(stopHomePolling);
    }
  },
};

function drawHomeProviders(providers, cw) {
  if (providers) {
    const connected = arr(obj(providers).providers).filter((p) => obj(p).connected === true);
    const on = connected.filter((p) => p.cooldownMs === 0 && (p.hasKey || p.isLocal));
    const err = connected.filter((p) => p.cooldownMs > 0 || (!p.hasKey && !p.isLocal));
    const topoCount = $('topo-count');
    if (!topoCount) return;
    topoCount.textContent = `${on.length} ${cw('active', 'active')} · ${err.length} ${cw('errors', 'errors')}`;
    const list = $('home-providers');
    if (!list) return;
    list.innerHTML = connected.length
      ? `<div class="topology-core"><span class="material-symbols-outlined" aria-hidden="true">route</span><b>OmniRoute</b><span>${on.length} active</span></div><div class="topology-links">${connected.map((p) => {
          const ok = p.cooldownMs === 0 && (p.hasKey || p.isLocal);
          return `<div class="topology-node ${ok ? 'is-ok' : 'is-error'}" data-home-provider="${esc(p.id)}" role="button" tabindex="0" title="Open provider details"><span class="material-symbols-outlined" aria-hidden="true">${ok ? 'check_circle' : 'error'}</span><b>${esc(p.id)}</b><small>${esc(p.format)} · ${p.inFlight} in-flight</small></div>`;
        }).join('')}</div>`
      : `<div class="na-note">${esc(cw('providerTopologyEmpty', 'No providers connected yet'))}</div>`;
    list.querySelectorAll('[data-home-provider]').forEach((node) => {
      const open = () => {
        window.__dashboardProviderDetail = node.dataset.homeProvider;
        setPage('providers', { push: true });
      };
      node.addEventListener('click', open);
      node.addEventListener('keydown', (event) => { if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); open(); } });
    });
  }
}

function drawHomeLogs(logs, cw) {
  const hw = (k, fb) => T('home.' + k) || fb;
  const homeLogs = $('home-logs');
  if (!homeLogs) return;
  if (!logs) {
    // A failed management fetch used to leave the tbody empty with no
    // explanation; surface it instead of looking like "no traffic".
    homeLogs.innerHTML = `<tr><td colspan="8" class="muted small">${esc(T('requestLogger.failedToLoadLogs') || 'failed to load logs')}</td></tr>`;
    return;
  }
  // The cell shows time-of-day only; hover reveals the full date.
  const timeCell = (ts) => `<td class="home-log-time" title="${esc(requestTime(ts, true))}">${esc(requestTime(ts))}</td>`;
  const rows = arr(obj(logs).logs).filter((l) => obj(l).model !== 'connection-test').slice(0, 20);
  homeLogs.innerHTML = rows.length
    ? rows.map((l) => `<tr>
        ${timeCell(l.ts_ms)}
        <td class="home-log-model" title="${esc(l.model)}">${esc(l.model)}</td>
        <td class="home-log-account" title="${esc(l.account || '')}">${esc(l.account || '—')}</td>
        <td class="home-log-requester" title="${esc(l.requester || '')}">${esc(l.requester || '—')}</td>
        <td class="home-log-reasoning">${esc(l.reasoning_effort || '—')}</td>
        <td class="home-log-endpoint"><code>${esc(l.endpoint || '—')}</code></td>
        <td class="home-log-ip">${esc(l.client_ip || '—')}</td>
        <td>${l.prompt_tokens ?? 0} | ${l.completion_tokens ?? 0}</td>
      </tr>`).join('')
    : `<tr><td colspan="8" class="muted small">${esc(hw('recentRequestsEmpty', cw('noData', 'no data')))}</td></tr>`;
}

function requestTime(ts, withDate = false) {
  try {
    const parts = Object.fromEntries(new Intl.DateTimeFormat('en-CA', {
      timeZone: 'UTC', year: 'numeric', month: '2-digit', day: '2-digit',
      hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false,
    }).formatToParts(new Date(ts)).map((part) => [part.type, part.value]));
    const time = `${parts.hour}:${parts.minute}:${parts.second}`;
    return withDate ? `${parts.year}-${parts.month}-${parts.day} ${time}` : time;
  } catch {
    const iso = new Date(ts).toISOString();
    return withDate ? `${iso.slice(0, 10)} ${iso.slice(11, 19)}` : iso.slice(11, 19);
  }
}

// Migrated pages (endpoints, apikeys, providers, combos, quota, usage,
// logs, settings, combostudio) are registered by pages/*.js, which load
// after this file and overwrite PAGES.<id> before first render, so their
// legacy renderers were deleted. Legacy PAGES.home above stays: the
// binary does not embed pages/home.js yet, so production falls back to it.

// ── OmniProxy: quota limits (budgets & enforcement) ───────────────────────
// One page over /v1/quota/{limits,usage,reset}. The document is replace-all:
// every Save PUTs the whole thing, assembled from the last GET plus the row
// that changed, so a half-typed edit in another row is never applied by
// accident. Two rules come straight from src/server/quota_admin.rs:
//   * a blank (or 0) budget means "no limit" — never store a 0;
//   * an account entry that exists IS an override (it replaces the provider
//     default wholesale), so an inheriting account must be left out of the PUT
//     or saving any other row would pin it to an empty, unlimited override.
const LIMIT_FIELDS = [
  ['rps', 'Requests / sec', 'second'], ['tps', 'Tokens / sec', 'second'],
  ['rpm', 'Requests / min', 'minute'], ['tpm', 'Tokens / min', 'minute'],
  ['rph', 'Requests / hour', 'hour'], ['tph', 'Tokens / hour', 'hour'],
  ['rpd', 'Requests / day', 'day'], ['tpd', 'Tokens / day', 'day'],
  ['rpw', 'Requests / week', 'week'], ['tpw', 'Tokens / week', 'week'],
  ['rpMonth', 'Requests / month', 'month'], ['tpMonth', 'Tokens / month', 'month'],
];
// 0 = Sunday .. 6 = Saturday, the engine's anchorWeekday.
const WEEKDAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
// Backend success_rate is already percent (0-100) — never rescale it:
// 1 means 1%, not 100%.
const pctLabel = (v) => { const n = Number(v) || 0; return n.toFixed(1).replace(/\.0$/, '') + '%'; };
const compactNum = (v) => { const n = Number(v) || 0;
  return Math.abs(n) >= 1000 ? n.toLocaleString('en-US', { notation: 'compact', maximumFractionDigits: 1 }) : String(n); };

PAGES.limits = {
  title: 'Limits',
  body: () => {
    // Design-system helpers (ui/boot.js); literal fallbacks keep a cached
    // shell without the newer boot.js rendering identically.
    const U = window.ui || {};
    const addBtn = U.btn ? U.btn('Add provider', { kind: 'primary', icon: 'add', id: 'lm-add-btn' })
      : '<button type="button" class="ui-btn primary" id="lm-add-btn"><span class="material-symbols-outlined" aria-hidden="true">add</span> Add provider</button>';
    const refreshBtn = U.btn ? U.btn('Refresh', { kind: 'ghost', icon: 'refresh', id: 'lm-refresh' })
      : '<button type="button" class="ui-btn ghost" id="lm-refresh"><span class="material-symbols-outlined" aria-hidden="true">refresh</span> Refresh</button>';
    return `
    <div class="lm-page">
    <div class="section-title">
      <h2 style="margin:0">Quota limits</h2>
      <span class="muted small" id="lm-summary" role="status" aria-live="polite">—</span>
    </div>
    <p class="muted small lm-intro">Provider defaults apply to every account that has no override of its own. A blank input means no limit on that window; <b>rolling</b> is a trailing window ending now, <b>fixed</b> snaps to a calendar bucket at the given UTC start. Monthly buckets anchor on a day of month (1–28).</p>
    <div class="lm-toolbar" role="toolbar" aria-label="Quota limits actions">
      <div class="search-wrap lm-add-wrap"><span class="material-symbols-outlined" aria-hidden="true">search</span>
        <input type="search" id="lm-add" list="lm-add-ids" aria-label="Provider id to add a row for" placeholder="Provider id to add a row for" autocomplete="off"></div>
      <datalist id="lm-add-ids"></datalist>
      ${addBtn}
      ${refreshBtn}
    </div>
    <p class="muted small lm-intro">Providers with accounts already have a row; adding one is for a provider you have not connected yet.</p>
    <details class="lm-defaults">
      <summary id="lm-providers-h" class="lm-h">Provider defaults <span class="muted small">— collapsed; expand to edit per-provider budgets</span></summary>
      <div id="lm-providers"></div>
    </details>
    <section aria-labelledby="lm-accounts-h">
      <h3 id="lm-accounts-h" class="lm-h">Accounts</h3>
      <p class="muted small lm-intro">Live counters and the verdict the tracker gives right now. A limit that is not configured has no counter, so it reports 0 rather than invented traffic.</p>
      <div id="lm-accounts"></div>
    </section>
    </div>`;
  },
  after: async () => {
    let DOC = { provider_defaults: {}, windows: {}, accounts: {}, queue_wait_ms: 5000 };
    let USAGE = [];
    // Providers the operator added a blank row for in this visit. A row that is
    // saved blank is dropped by the server (nothing to enforce), so keeping it
    // here is what lets "blank input = no limit" stay visible after a save.
    const ADDED = [];
    // Shared primitives (ui/boot.js). Fallbacks keep the page working if a
    // cached shell ever loads app.js without the newer boot.js.
    const prim = window.uiPrimitives || {};
    const say = (msg, ok) => (prim.toast ? prim.toast(msg, ok !== false) : toast(msg, ok !== false));
    const loadingHTML = (label) => (prim.stateLoading ? prim.stateLoading(label) : '<div class="na-note">loading…</div>');
    const emptyHTML = (icon, text) => (prim.stateEmpty ? prim.stateEmpty(icon, text) : '<div class="na-note">' + esc(text) + '</div>');
    const errorHTML = (text) => (prim.stateError ? prim.stateError(text, 'data-act="retry"') : '<div class="na-note">' + esc(text) + '</div>');
    const idPart = (v) => String(v == null ? '' : v).replace(/[^A-Za-z0-9_-]+/g, '-');

    const hhmm = (m) => {
      const n = Number.isFinite(Number(m)) ? ((Number(m) % 1440) + 1440) % 1440 : 540;
      return String(Math.floor(n / 60)).padStart(2, '0') + ':' + String(n % 60).padStart(2, '0');
    };
    const minuteOf = (v) => {
      const m = /^(\d{1,2}):(\d{2})/.exec(String(v || ''));
      if (!m) return 540;
      return Math.min(1439, Math.max(0, Number(m[1]) * 60 + Number(m[2])));
    };
    const hasBudget = (set) => !!set && Object.keys(set).some((k) => k !== 'windows' && set[k] != null);

    // Twelve cells for one limit set. The anchor control follows the window the
    // engine actually reads: minutes-of-day for s/m/h/d/w buckets, a day of
    // month for monthly ones (anchorMinute.clamp(1,28) in router/quota.rs), and
    // a weekday picker for the weekly pair only.
    const gridHTML = (set, windows, idPrefix) => LIMIT_FIELDS.map(([f, label, kind]) => {
      const win = windows && windows[f] ? windows[f] : null;
      // `typeof` guard: a rolling window is the string "rolling", and
      // `"rolling".fixed` is String.prototype.fixed — a truthy function that
      // would otherwise mark every cell as fixed.
      const fixed = win && typeof win === 'object' && win.fixed ? win.fixed : null;
      const mode = fixed ? 'fixed' : 'rolling';
      const value = set && set[f] != null ? String(set[f]) : '';
      const anchor = fixed && fixed.anchorMinute != null ? Number(fixed.anchorMinute) : 540;
      const numId = 'lm-' + idPart(idPrefix) + '-' + f;
      let anchorInput = '';
      if (kind === 'month') {
        anchorInput = `<label class="lm-anchor-label">Day of month (UTC)<input type="number" class="lm-anchor lm-day" min="1" max="28" value="${Math.min(28, Math.max(1, anchor))}"></label>`;
      } else {
        anchorInput = `<label class="lm-anchor-label">Bucket start (UTC)<input type="time" class="lm-anchor lm-time" value="${hhmm(anchor)}"></label>`;
        if (kind === 'week') {
          anchorInput += `<label class="lm-anchor-label">Weekday<select class="lm-anchor lm-wd">${WEEKDAYS.map((d, i) => `<option value="${i}"${fixed && Number(fixed.anchorWeekday) === i ? ' selected' : ''}>${d}</option>`).join('')}</select></label>`;
        }
      }
      return `
        <div class="lm-cell${fixed ? ' is-fixed' : ''}" data-f="${esc(f)}" data-kind="${esc(kind)}" data-label="${esc(label)}">
          <div class="lm-cell-head">
            <label class="lm-k" for="${esc(numId)}">${label}</label>
            <button type="button" class="lm-mode" data-mode="${esc(mode)}" aria-pressed="${fixed ? 'true' : 'false'}" aria-label="${esc(label)} window mode: ${esc(mode)}. Activate to switch to ${fixed ? 'rolling' : 'fixed'}." title="rolling = trailing window ending now; fixed = calendar bucket">${mode}</button>
          </div>
          <input type="number" id="${esc(numId)}" class="lm-num" min="0" step="1" inputmode="numeric" placeholder="No limit" aria-describedby="${esc(numId)}-help" value="${esc(value)}">
          <span class="sr-only" id="${esc(numId)}-help">Blank means no limit on this window.</span>
          <div class="lm-fixed${fixed ? '' : ' hidden'}">${anchorInput}</div>
        </div>`;
    }).join('');

    // Read a rendered grid back into the document's two parallel halves.
    const collect = (root) => {
      const set = {};
      const windows = {};
      const bad = [];
      root.querySelectorAll('.lm-cell').forEach((cell) => {
        const f = cell.dataset.f;
        const raw = (cell.querySelector('.lm-num').value || '').trim();
        if (!raw) return;
        const n = Number(raw);
        if (!Number.isFinite(n) || n < 0 || Math.floor(n) !== n) { bad.push(cell.dataset.label); return; }
        if (n === 0) return; // 0 is the document's own spelling for "no limit"
        set[f] = n;
        if (cell.querySelector('.lm-mode').dataset.mode !== 'fixed') return;
        const anchorEl = cell.querySelector('.lm-anchor');
        const fixed = {};
        fixed.anchorMinute = cell.dataset.kind === 'month'
          ? Math.min(28, Math.max(1, Number(anchorEl.value) || 1))
          : minuteOf(anchorEl.value);
        if (cell.dataset.kind === 'week') {
          const wd = cell.querySelector('.lm-wd');
          if (wd && wd.value !== '') fixed.anchorWeekday = Number(wd.value);
        }
        windows[f] = { fixed };
      });
      return { set, windows, bad };
    };

    const toggleMode = (btn) => {
      const on = btn.dataset.mode !== 'fixed';
      btn.dataset.mode = on ? 'fixed' : 'rolling';
      btn.textContent = btn.dataset.mode;
      btn.setAttribute('aria-pressed', on ? 'true' : 'false');
      const cellLabel = btn.closest('.lm-cell').dataset.label;
      btn.setAttribute('aria-label', cellLabel + ' window mode: ' + btn.dataset.mode + '. Activate to switch to ' + (on ? 'rolling' : 'fixed') + '.');
      const cell = btn.closest('.lm-cell');
      cell.classList.toggle('is-fixed', on);
      cell.querySelector('.lm-fixed').classList.toggle('hidden', !on);
    };

    const reloadUsage = async () => {
      const use = await api('/v1/quota/usage').catch(() => null);
      USAGE = arr(obj(use).accounts).map(obj);
    };

    // Replace-all save: rebuild the document from state, let the caller mutate
    // the row it owns, PUT, then adopt the server's own view of the result.
    const putDoc = async (mutate) => {
      const next = {
        provider_defaults: JSON.parse(JSON.stringify(obj(DOC.provider_defaults))),
        windows: JSON.parse(JSON.stringify(obj(DOC.windows))),
        accounts: {},
        queue_wait_ms: DOC.queue_wait_ms || 5000,
      };
      Object.entries(obj(DOC.accounts)).forEach(([conn, raw]) => { const a = obj(raw);
        // Omitted means "inherits"; an empty override means "unlimited here".
        if (a.inherits) return;
        next.accounts[conn] = { provider: a.provider || '', limits: a.limits || {}, windows: a.windows || null };
      });
      mutate(next);
      let saved;
      try {
        saved = await api('/v1/quota/limits', { method: 'PUT', headers: { 'content-type': 'application/json' }, body: JSON.stringify(next) });
      } catch (err) {
        say(String((err && err.message) || err), false);
        return false;
      }
      DOC = obj(saved); DOC.provider_defaults = obj(DOC.provider_defaults); DOC.windows = obj(DOC.windows); DOC.accounts = obj(DOC.accounts);
      await reloadUsage();
      drawProviders();
      drawAccounts();
      return true;
    };

    const usageOf = (conn) => USAGE.find((u) => u.connection_id === conn) || null;
    const providerIds = () => {
      const out = [];
      const push = (p) => { if (p && !out.includes(p)) out.push(p); };
      Object.keys(obj(DOC.provider_defaults)).forEach(push);
      Object.values(obj(DOC.accounts)).forEach((a) => push(obj(a).provider));
      USAGE.forEach((u) => push(u.provider));
      ADDED.forEach(push);
      return out.sort();
    };

    const verdictChip = (u) => {
      if (!u) return '<span class="muted small">—</span>';
      const v = String(u.verdict || 'allowed');
      const cls = v === 'allowed' ? 'healthy' : v === 'busy' ? 'warning' : 'critical';
      const text = v.startsWith('exhausted:') ? 'exhausted: ' + v.slice('exhausted:'.length) : v;
      const wait = Number(u.retry_after_ms || 0);
      const title = wait > 0 ? ` title="retry after ${(wait / 1000).toFixed(wait % 1000 ? 1 : 0)}s"` : '';
      return `<span class="status-pill ${cls}"${title}><i aria-hidden="true"></i>${esc(text)}</span>`;
    };

    const drawProviders = () => {
      const box = $('lm-providers');
      const ids = providerIds();
      const configured = Object.keys(obj(DOC.provider_defaults)).length;
      const overrides = Object.values(obj(DOC.accounts)).filter((a) => !obj(a).inherits).length;
      $('lm-summary').textContent = `${configured} provider ${configured === 1 ? 'default' : 'defaults'} · ${overrides} account ${overrides === 1 ? 'override' : 'overrides'} · queue wait ${DOC.queue_wait_ms == null ? 5000 : DOC.queue_wait_ms} ms`;
      const note = configured === 0
        ? `<div class="na-note lm-note"><b>No limits configured — every account is unlimited</b><div class="muted small">A provider row with blank inputs means the same thing: no budget. Nothing is charged against a window until a number is saved.</div></div>`
        : '';
      box.innerHTML = note + (ids.length ? ids.map((p) => {
        const set = obj(DOC.provider_defaults)[p] || null;
        const win = obj(DOC.windows)[p] || null;
        const rows = USAGE.filter((u) => u.provider === p);
        const perMin = rows.reduce((n, u) => n + ((u.requests && u.requests.m) || 0), 0);
        const tokMin = rows.reduce((n, u) => n + ((u.tokens && u.tokens.m) || 0), 0);
        return `
        <article class="lm-row" data-provider="${esc(p)}" aria-label="${esc(p)} provider default limits">
          <div class="lm-row-head">
            <span class="material-symbols-outlined" aria-hidden="true" style="color:${iconAccent(p)}">dns</span>
            <b>${esc(p)}</b>
            ${hasBudget(set) ? '<span class="tag">default</span>' : '<span class="muted small">unconfigured — no limit</span>'}
            ${hasBudget(set) ? `<span class="muted small">${LIMIT_FIELDS.filter(([f]) => set[f] != null).map(([f, label]) => `${esc(label)} ${Number(set[f]).toLocaleString('en-US')}`).join(' · ')}</span>` : ''}
            <span class="muted small">${rows.length} ${rows.length === 1 ? 'account' : 'accounts'} · ${perMin} req/min · ${tokMin} tok/min</span>
            <div class="row-actions">
              <button type="button" class="ui-btn ghost" data-act="reset-provider" aria-label="Reset counters for ${esc(p)}"><span class="material-symbols-outlined" aria-hidden="true">restart_alt</span> Reset counters</button>
              <button type="button" class="ui-btn" data-act="save-provider" aria-label="Save ${esc(p)} provider default limits">Save</button>
            </div>
          </div>
          <div class="lm-grid">${gridHTML(set, win, 'provider-' + p)}</div>
        </article>`;
      }).join('') : emptyHTML('dns', 'No provider accounts yet — add a provider above to give its accounts a budget, or connect one under Providers first.'));
    };

    const drawAccounts = () => {
      const box = $('lm-accounts');
      const conns = Object.keys(obj(DOC.accounts)).sort((a, b) => {
        const pa = obj(obj(DOC.accounts)[a]).provider || '~';
        const pb = obj(obj(DOC.accounts)[b]).provider || '~';
        return pa === pb ? a.localeCompare(b) : pa.localeCompare(pb);
      });
      if (!conns.length) {
        box.innerHTML = emptyHTML('account_circle', 'No provider accounts yet — the provider defaults above apply as soon as one is connected.');
        return;
      }
      box.innerHTML = `<div class="ui-table-wrap" tabindex="0" role="region" aria-label="Account limits table, scrollable">
      <table class="lm-table ui-tbl"><caption class="sr-only">Per-account quota limits, live counters and verdicts</caption><thead><tr>
        <th scope="col">Provider</th><th scope="col">Account</th><th scope="col">Limits</th><th scope="col" class="num">Req/min</th><th scope="col" class="num">Tok/min</th><th scope="col" class="num">Req/month</th><th scope="col">Verdict</th><th scope="col"><span class="sr-only">Actions</span></th>
      </tr></thead><tbody>${conns.map((conn) => {
        const a = obj(obj(DOC.accounts)[conn]);
        const u = usageOf(conn);
        const own = !a.inherits;
        const name = a.name || conn;
        return `
        <tr class="lm-acc-row" data-conn="${esc(conn)}">
          <td>${a.provider ? esc(a.provider) : '<span class="muted small">unknown</span>'}</td>
          <th scope="row"><b>${esc(name)}</b><div class="muted small">${esc(conn)}</div></th>
          <td>${own ? '<span class="tag warn">override</span>' : '<span class="tag">inherits</span>'}</td>
          <td class="num">${u ? (u.requests && u.requests.m) || 0 : '—'}</td>
          <td class="num">${u ? (u.tokens && u.tokens.m) || 0 : '—'}</td>
          <td class="num">${u ? (u.requests && u.requests.month) || 0 : '—'}</td>
          <td>${verdictChip(u)}</td>
          <td class="row-actions lm-acc-actions">
            <button type="button" class="ui-btn ghost" data-act="edit" aria-label="Edit limits for ${esc(name)}">Edit</button>
            <button type="button" class="ui-btn ghost" data-act="reset" aria-label="Reset counters for ${esc(name)}">Reset</button>
          </td>
        </tr>`;
      }).join('')}</tbody></table></div>`;
    };

    // Confirm through the shared modal primitive; never a native popup.
    const confirmAction = (title, text, actionLabel) => new Promise((resolve) => {
      if (!prim.openModal) { resolve(false); return; }
      let settled = false;
      const done = (v) => { if (!settled) { settled = true; resolve(v); } };
      const dlg = prim.openModal({
        title,
        body: `<p class="lm-confirm-text">${esc(text)}</p>`,
        foot: `<button type="button" class="ui-btn ghost" data-confirm="cancel">Cancel</button>
               <button type="button" class="ui-btn danger" data-confirm="ok">${esc(actionLabel)}</button>`,
        initialFocus: '[data-confirm="cancel"]',
        onClose: () => done(false),
        mount: (root) => {
          root.querySelector('[data-confirm="cancel"]').addEventListener('click', () => prim.closeDialog());
          root.querySelector('[data-confirm="ok"]').addEventListener('click', () => { done(true); prim.closeDialog(); });
        },
      });
      return dlg;
    });

    // Account override editor in the shared drawer primitive, replacing the
    // legacy inline edit row (which expanded an 8-column table cell and was
    // unusable at 390px).
    const openAccountDrawer = (conn) => {
      const a = obj(obj(DOC.accounts)[conn]);
      if (!a || !prim.openDrawer) return;
      const own = !a.inherits;
      const dflt = obj(DOC.provider_defaults)[a.provider] || null;
      const name = a.name || conn;
      prim.openDrawer({
        title: 'Limits — ' + name,
        body: `
          <p class="muted small lm-intro">${own
            ? `<b>Own limits.</b> An override replaces ${esc(a.provider || 'the provider')}'s default wholesale — a field left blank here means this account is unlimited on that window, not inherited.`
            : `<b>Inheriting.</b> No override — this account follows ${esc(a.provider || 'the provider')}'s default; fill anything in and Save to create one.`}</p>
          <div class="lm-drawer-actions">
            <button type="button" class="ui-btn ghost" data-act="copy"${hasBudget(dflt) ? '' : ' disabled title="the provider has no default to copy"'}>Copy from provider default</button>
            <button type="button" class="ui-btn ghost" data-act="clear"${own ? '' : ' disabled title="this account already inherits"'}>Inherit provider default</button>
          </div>
          <div class="lm-grid lm-grid-drawer">${gridHTML(a.limits, a.windows, 'account-' + conn)}</div>`,
        foot: `<button type="button" class="ui-btn ghost" data-act="cancel">Cancel</button>
               <button type="button" class="ui-btn primary" data-act="save-account">Save</button>`,
        initialFocus: '.lm-grid .lm-num',
        mount: (root) => {
          root.addEventListener('click', async (e) => {
            const modeBtn = e.target.closest('.lm-mode');
            if (modeBtn) { toggleMode(modeBtn); return; }
            const btn = e.target.closest('[data-act]');
            if (!btn || btn.disabled) return;
            if (btn.dataset.act === 'cancel') { prim.closeDialog(); return; }
            if (btn.dataset.act === 'copy') {
              if (!dflt) return;
              root.querySelector('.lm-grid').innerHTML = gridHTML(dflt, obj(DOC.windows)[a.provider] || null, 'account-' + conn);
              say('copied — Save to make it this account\'s override');
              return;
            }
            if (btn.dataset.act === 'clear') {
              if (!(await confirmAction('Inherit provider default?', 'Remove this account\'s override and go back to the provider default?', 'Inherit default'))) return;
              const ok = await putDoc((next) => { delete next.accounts[conn]; });
              if (ok) { prim.closeDialog(); say('override removed — back to the provider default'); }
              return;
            }
            if (btn.dataset.act === 'save-account') {
              const { set, windows, bad } = collect(root);
              if (bad.length) { say('not a whole number: ' + bad.join(', '), false); return; }
              btn.disabled = true;
              const ok = await putDoc((next) => {
                next.accounts[conn] = { provider: a.provider || '', limits: set, windows: Object.keys(windows).length ? windows : null };
              });
              btn.disabled = false;
              if (ok) { prim.closeDialog(); say(`saved ${name}`); }
            }
          });
        },
      });
    };

    const refresh = async () => {
      $('lm-providers').innerHTML = loadingHTML('Loading provider defaults');
      $('lm-accounts').innerHTML = loadingHTML('Loading accounts');
      const lim = await api('/v1/quota/limits').catch(() => null);
      if (!lim) {
        $('lm-providers').innerHTML = errorHTML('Quota limits unavailable — check the dashboard session.');
        $('lm-accounts').innerHTML = '';
        $('lm-summary').textContent = 'unavailable';
        return;
      }
      DOC = obj(lim); DOC.provider_defaults = obj(DOC.provider_defaults); DOC.windows = obj(DOC.windows); DOC.accounts = obj(DOC.accounts);
      await reloadUsage();
      drawProviders();
      drawAccounts();
    };

    // ── provider rows ──
    $('lm-providers').addEventListener('click', async (e) => {
      const modeBtn = e.target.closest('.lm-mode');
      if (modeBtn) { toggleMode(modeBtn); return; }
      const btn = e.target.closest('[data-act]');
      if (!btn) return;
      const row = btn.closest('.lm-row');
      if (!row) return;
      const provider = row.dataset.provider;
      const act = btn.dataset.act;
      if (act === 'reset-provider') {
        if (!(await confirmAction('Reset counters?', `Zero the recorded quota counters for ${provider}? Limits themselves are unchanged.`, 'Reset counters'))) return;
        btn.disabled = true;
        try {
          const r = await api('/v1/quota/reset', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ provider }) });
          say(`reset ${r.reset == null ? 0 : r.reset} counter${r.reset === 1 ? '' : 's'} for ${provider}`);
          await reloadUsage();
          drawProviders();
          drawAccounts();
        } catch (err) { say(String((err && err.message) || err), false); }
        finally { btn.disabled = false; }
        return;
      }
      if (act === 'save-provider') {
        const { set, windows, bad } = collect(row);
        if (bad.length) { say('not a whole number: ' + bad.join(', '), false); return; }
        const ok = await putDoc((next) => {
          if (Object.keys(set).length) next.provider_defaults[provider] = set;
          else delete next.provider_defaults[provider];
          if (Object.keys(windows).length) next.windows[provider] = windows;
          else delete next.windows[provider];
        });
        if (ok) say(`saved ${provider}${Object.keys(set).length ? '' : ' — no limits, unlimited'}`);
      }
    });

    // ── account rows ──
    $('lm-accounts').addEventListener('click', async (e) => {
      const btn = e.target.closest('[data-act]');
      if (!btn || btn.disabled) return;
      if (btn.dataset.act === 'retry') { refresh(); return; }
      const row = btn.closest('tr');
      const conn = row && row.dataset.conn;
      if (!conn) return;
      const a = obj(DOC.accounts)[conn];
      if (!a) return;
      if (btn.dataset.act === 'edit') { openAccountDrawer(conn); return; }
      if (btn.dataset.act === 'reset') {
        const name = a.name || conn;
        if (!(await confirmAction('Reset counters?', `Zero the recorded quota counters for ${name}? Limits themselves are unchanged.`, 'Reset counters'))) return;
        btn.disabled = true;
        try {
          const r = await api('/v1/quota/reset', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ connection_id: conn }) });
          say(`reset ${r.reset == null ? 0 : r.reset} counter${r.reset === 1 ? '' : 's'}`);
          await reloadUsage();
          drawProviders();
          drawAccounts();
        } catch (err) { say(String((err && err.message) || err), false); }
        finally { btn.disabled = false; }
      }
    });
    // Retry button in the providers error state.
    $('lm-providers').addEventListener('click', (e) => {
      const btn = e.target.closest('[data-act="retry"]');
      if (btn) refresh();
    });

    // ── chrome ──
    $('lm-refresh').addEventListener('click', () => { refresh(); });
    const addProvider = () => {
      const id = ($('lm-add').value || '').trim();
      if (!id) return;
      if (!ADDED.includes(id)) ADDED.push(id);
      $('lm-add').value = '';
      drawProviders();
      say('added a blank row for ' + id);
      const row = document.querySelector('.lm-row[data-provider="' + CSS.escape(id) + '"] .lm-num');
      if (row) row.focus();
    };
    $('lm-add-btn').addEventListener('click', addProvider);
    $('lm-add').addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); addProvider(); } });
    // The catalog is the only place that knows provider ids before a connection
    // exists; a datalist keeps the 350-odd entries out of the page until typed.
    fetch('/dashboard/providers.json').then((r) => (r.ok ? r.json() : [])).then((list) => {
      const dl = $('lm-add-ids');
      if (dl && Array.isArray(list)) dl.innerHTML = list.map((p) => `<option value="${esc(p.id)}">${esc(p.name || p.id)}</option>`).join('');
    }).catch(() => {});

    await refresh();
  },
};

// ── Compression settings ──
// Migrated onto the shared primitives (ui/boot.js): one toolbar row with
// Save as the sole primary (the LRC save is ghost), h2 -> h3 -> h4 heading
// order, labelled switches/selects/inputs, and loading / empty / error
// states. Endpoints, posted bodies, and settings values are unchanged.
// Fourteen sidebar entries route to this one page (shell.js collapses them
// into a group); the entry the user arrived from highlights its engine row
// or section instead of every entry landing on an identical page top.
// Per-engine switches were display-only in the legacy page (no handler, and
// POST /v1/compression has no per-engine field), so they are disabled with
// a note rather than pretending to persist.
PAGES.compression = {
  title: 'Compression Settings',
  body: () => {
    const pw = (k, fb) => T('sidebar.' + k) || fb;
    const cw = (k, fb) => T('common.' + k) || fb;
    const prim = window.uiPrimitives;
    return `
    <div class="cp-page">
    <div class="section-title">
      <h2 style="margin:0">${esc(pw('contextSettings', 'Prompt compression'))}</h2>
      <span class="muted small" id="cp-summary" role="status" aria-live="polite">—</span>
    </div>
    <div class="cp-toolbar" role="toolbar" aria-label="${esc(pw('contextSettings', 'Prompt compression'))}">
      <label class="ui-switch cp-switch"><input type="checkbox" id="c-enabled"> <span>${esc(cw('enabled', 'Compression enabled'))}</span></label>
      <span id="c-msg" class="small" role="status" aria-live="polite"></span>
      <button type="button" class="ui-btn primary" id="c-save">${esc(cw('save', 'Save'))}</button>
    </div>
    <div id="cp-state">${prim ? prim.stateLoading('Loading compression settings') : ''}</div>
    <div id="cp-content" hidden>
    <section class="section-card cp-card" id="cp-pipeline-card" aria-labelledby="cp-pipeline-h">
      <h3 id="cp-pipeline-h">Compression preset</h3>
      <p class="muted small cp-note">Rewriting cached history can cost more than it saves.</p>
      <div class="cp-presets" id="c-presets" role="radiogroup" aria-label="Compression preset"></div>
      <div class="cp-custom-preset">
        <label for="cp-custom-name">Save current settings as a preset</label>
        <input type="text" id="cp-custom-name" maxlength="60" placeholder="My preset" autocomplete="off">
        <button type="button" class="ui-btn ghost" id="cp-custom-save">Save preset</button>
        <span class="muted small">Saved on the gateway — shared by web and desktop.</span>
      </div>
      <p class="muted small" id="c-preset-state" role="status" aria-live="polite"></p>
    </section>
    <section class="section-card cp-card" id="cp-engines-card" aria-labelledby="cp-engines-h">
      <h3 id="cp-engines-h">Engine</h3>
      <p class="muted small cp-note">Presets set these for you. Changing them makes a custom mix.</p>
      <div id="c-engines"></div>
    </section>
    <section class="section-card cp-card" id="cp-preview-card" aria-labelledby="cp-preview-h">
      <h3 id="cp-preview-h">Try it on a sample</h3>
      <div class="cp-field"><label for="cp-preview-engine">What to preview</label>
        <select id="cp-preview-engine">
          <option value="current" selected>Current stack</option>
          <option value="lrc">Old history (LRC) alone</option>
          <option value="standard">Filler words (Caveman) alone</option>
          <option value="rtk">Tool output (RTK) alone</option>
          <option value="off">Off</option>
        </select>
        <span class="muted small" id="cp-preview-stack-note">Preview only — nothing is saved or sent.</span></div>
      <div class="cp-field"><label for="cp-preview-text">Sample conversation (edit freely)</label>
        <textarea id="cp-preview-text" rows="12" spellcheck="false"></textarea></div>
      <div class="cp-actions">
        <button type="button" class="ui-btn primary" id="cp-preview-run">Run preview</button>
        <button type="button" class="ui-btn ghost" id="cp-preview-reset">Restore sample</button>
        <button type="button" class="ui-btn ghost" id="cp-preview-fixture">Load and run gateway sample</button>
        <span class="muted small" id="cp-preview-out" role="status" aria-live="polite"></span>
      </div>
      <div id="cp-preview-result"></div>
    </section>
    <section class="section-card cp-card" id="cp-runtime-card" aria-labelledby="cp-runtime-h">
      <details>
      <summary><h3 id="cp-runtime-h" style="display:inline">Advanced</h3></summary>
      <div class="metric-grid cp-grid">
        <div class="cp-field"><label for="cp-auto-tokens">Use stronger compression for prompts over (tokens, 0 = never)</label>
          <input type="number" id="cp-auto-tokens" min="0" step="1000" inputmode="numeric"></div>
        <div class="cp-field"><label for="cp-auto-mode">Engine for very large prompts</label>
          <select id="cp-auto-mode">${[['off','Off — no stronger engine'],['standard','Caveman — strip filler words'],['rtk','RTK — cut command output'],['lrc','LRC — shrink old history']].map(([m,label]) => `<option value="${m}">${label}</option>`).join('')}</select>
          <span class="muted small" id="cp-auto-note" role="status" aria-live="polite"></span></div>
        <div class="cp-field"><label for="cp-minlen">Leave messages shorter than (characters)</label>
          <input type="number" id="cp-minlen" min="0" inputmode="numeric"></div>
        <div class="cp-field"><label class="ui-switch cp-switch"><input type="checkbox" id="cp-preserve"> <span>Never compress the system prompt</span></label></div>
      </div>
      <details style="margin-top:12px"><summary class="muted small">Gateway-only values (not editable here)</summary>
      <dl class="metric-grid cp-grid" id="c-values" style="margin-top:12px"></dl></details>
      </details>
    </section>
    </div>
    </div>`;
  },
  after: async () => {
    const cw = (k, fb) => T('common.' + k) || fb;
    const prim = window.uiPrimitives;
    const notify = (msg, ok = true) => { if (prim) prim.toast(msg, ok); else toast(msg, ok); };
    let c = null;
    // Removed after audit: lite/aggressive/ultra engines and caveman
    // full/ultra. The backend maps legacy names (lite->rtk,
    // aggressive->lrc:aggressive, ultra->lrc:extreme, caveman->lite); the UI
    // only offers surviving engines and normalises old saved values the same way.
    const validCaveman = () => 'lite';
    const LEGACY_MODE = { lite: 'rtk', aggressive: 'lrc', ultra: 'lrc', caveman: 'standard' };
    const LEGACY_PROFILE = { aggressive: 'aggressive', ultra: 'extreme' };
    const validMode = (v, fb) => LEGACY_MODE[v] || (['off','standard','rtk','lrc'].includes(v) ? v : fb);
    const validAutoMode = (v) => validMode(v, 'lrc');
    // Re-entering the page re-runs after(); only the newest
    // listener may act, or a stale closure repaints preset state
    // from the previous visit's config.
    const formEditToken = (window.__cpFormEditToken = (window.__cpFormEditToken || 0) + 1);
    const onFormEdit = (e) => {
      if (window.__cpFormEditToken !== formEditToken) return;
      const el = e.target;
      if (!el || !/^(c-enabled|cp-)/.test(el.id || '')) return;
      // A hand edit makes the DOM the truth again: the explicit draft
      // a preset/custom click installed no longer overrides it.
      if (el.dataset && (el.dataset.lrc || el.dataset.lrcBool || el.dataset.lrcText)) lrcDraftOverride = null;
      if (el.id === 'cp-rtk-lines') scalarDraft.rtkLines = el.value === '' ? null : Number(el.value);
      if (el.id === 'cp-lrc-profile') scalarDraft.lrcProfile = el.value;
      try { refreshPresetState(); } catch (_) {}
    };
    // Registered teardown: these document listeners used to accumulate
    // one pair per visit, kept alive by their closures forever.
    const formEditAbort = new AbortController();
    document.addEventListener('input', onFormEdit, { signal: formEditAbort.signal });
    document.addEventListener('change', onFormEdit, { signal: formEditAbort.signal });
    window.__pageCleanups.push(() => formEditAbort.abort());

    const summary = () => {
      if (!c) return;
      const saved = c.enabled ? cw('enabled', 'enabled') : cw('disabled', 'disabled');
      const formOn = ($('c-enabled') || {}).checked;
      const formStack = pipelineOrder.length ? pipelineOrder.join(' \u2192 ') : 'no stages';
      // Live vs draft: the switch is draft-only until Save, so name
      // both when they disagree instead of showing only the saved half.
      $('cp-summary').textContent = formOn === !!c.enabled
        ? saved
        : `saved: ${saved} \u00b7 form: ${formOn ? 'on' : 'off'} (${formStack}), not saved yet`;
    };

    // Named presets over existing backend fields. Applying one fills
    // the form; Save persists.
    // A preset is the whole recipe, not just the headline fields:
    // clicking one also resets the auto-trigger, RTK cap, minimum
    // length, system-prompt protection and every LRC override back
    // to the gateway defaults, so "Matches the Balanced preset"
    // never describes a stack still running yesterday's tuning.
    const NO_LRC_OVERRIDES = { lrc_schema: null, lrc_reasoning: null, lrc_filter: null,
      lrc_recent_turns: null, lrc_args_min_tokens: null, lrc_text_min_tokens: null,
      lrc_head_lines: null, lrc_tail_lines: null, lrc_retire_args: null,
      lrc_dedupe_results: null, lrc_trim_assistant_text: null, lrc_dump: null,
      lrc_dump_dir: null };
    const presetRecipe = (profile) => ({ enabled: true, autoTokens: 0, autoMode: 'lrc',
      mode: 'lrc', engines: ['lrc'], lrcProfile: profile, minLen: 50, rtkLines: 120,
      preserve: true, caveman: 'lite', lrcOverrides: { ...NO_LRC_OVERRIDES } });
    const PRESETS = [
      ['off', 'Off', 'Send prompts unchanged.',
        { enabled: false, autoTokens: 0, autoMode: 'lrc', mode: 'off', engines: [],
          lrcProfile: 'balanced', minLen: 50, rtkLines: 120, preserve: true,
          caveman: 'lite', lrcOverrides: { ...NO_LRC_OVERRIDES } }],
      ['safe', 'Safe', 'Lightly shrinks old history.', presetRecipe('conservative')],
      ['balanced', 'Balanced', 'Shrinks old history. Recommended.', presetRecipe('balanced')],
      ['strong', 'Strong', 'Shrinks old history, including old assistant messages.', presetRecipe('aggressive')],
      ['max', 'Max', 'Shrinks old history the most. Can remove needed details.', presetRecipe('extreme')],
    ];
    const LRC_KEYS = Object.keys(NO_LRC_OVERRIDES);
    // Explicit LRC draft installed by a preset/custom click. It is
    // what Save/preview send when the LRC fields are not in the DOM
    // (engine off), and what the fields render from until a hand
    // edit hands truth back to the DOM. null = no explicit draft.
    let lrcDraftOverride = null;
    // RTK cap / LRC profile drafts for when their inputs are not
    // rendered (engine off): a preset click still resets them, and
    // toggling the engine on later shows the reset value, not the
    // stale saved one.
    let scalarDraft = {};
    let formInit = false;
    const lrcDraft = () => {
      const els = document.querySelectorAll('[data-lrc],[data-lrc-bool],[data-lrc-text]');
      const out = {};
      if (els.length) {
        els.forEach((el) => {
          const k = el.dataset.lrc || el.dataset.lrcBool || el.dataset.lrcText;
          if (k === 'lrc_profile') return;
          if (el.dataset.lrcBool) {
            // At its preset value = no override; dump is a plain
            // toggle, where off is the default (null clears it too).
            out[k] = k === 'lrc_dump' ? (el.checked ? true : null)
              : (el.checked === (el.dataset.lrcPreset === '1') ? null : el.checked);
          } else if (el.dataset.lrcText) {
            out[k] = el.value.trim() === '' ? null : el.value.trim();
          } else if (el.type === 'number') {
            if (el.value === '') { out[k] = null; return; }
            const lo = el.min === '' ? -Infinity : Number(el.min);
            const hi = el.max === '' ? Infinity : Number(el.max);
            out[k] = Math.min(hi, Math.max(lo, Number(el.value)));
          } else {
            out[k] = el.value === 'preset' || el.value === '' ? null : el.value;
          }
        });
        LRC_KEYS.forEach((k) => { if (!(k in out)) out[k] = null; });
        return out;
      }
      if (lrcDraftOverride) return { ...NO_LRC_OVERRIDES, ...lrcDraftOverride };
      LRC_KEYS.forEach((k) => {
        const v = c ? c[k] : null;
        out[k] = v == null || v === 'preset' || v === '' || (k === 'lrc_dump' && !v) ? null : v;
      });
      return out;
    };
    const lrcOverrideCount = (draft) => Object.values(draft || lrcDraft())
      .filter((v) => v !== null && v !== undefined).length;
    // Preset is chosen by clicking its card — no separate Default mode select. Held in closure state,
    // persisted as default_mode on Save.
    let activeMode = null;
    let engineSet = null;
    let pipelineOrder = [];
    let autoDirty = false;
    let expandedEngines = new Set();
    let basePreset = null;
    const customPresets = () => {
      const raw = (window.__backendUi.cache || {}).compression_presets;
      return Array.isArray(raw) ? raw.filter((x) => x && x.name && x.settings && typeof x.settings === 'object') : [];
    };
    // Delta write against a fresh gateway list, not the page-load
    // cache: a preset saved in another tab must survive this save.
    const mutateCustomPresets = async (fn) => {
      try { await window.__backendUi.mutateList('compression_presets', fn); return true; }
      catch (_) { return false; }
    };
    const numOrNull = (v) => { const n = Number(v); return v === '' || v == null || !Number.isFinite(n) ? null : n; };
    const currentSettings = () => ({ enabled: $('c-enabled').checked, mode: activeMode, engines: [...pipelineOrder],
      autoTokens: numOrNull(($('cp-auto-tokens') || {}).value), autoMode: ($('cp-auto-mode') || {}).value,
      caveman: validCaveman(), minLen: numOrNull(($('cp-minlen') || {}).value),
      // Absent input (engine off) reads the draft/saved value, never
      // Number(undefined)=NaN, which could never match a preset.
      rtkLines: $('cp-rtk-lines') ? numOrNull($('cp-rtk-lines').value)
        : ('rtkLines' in scalarDraft ? scalarDraft.rtkLines
          : (c ? c.rtk_max_lines : null) ?? 120),
      preserve: ($('cp-preserve') || {}).checked,
      lrcProfile: ($('cp-lrc-profile') || {}).value || scalarDraft.lrcProfile
        || (c && c.lrc_profile) || 'balanced',
      lrcOverrides: lrcDraft() });
    const applySettings = (set) => {
      if (set.enabled !== undefined) $('c-enabled').checked = !!set.enabled;
      if (set.mode) activeMode = validMode(set.mode, activeMode);
      pipelineOrder = (Array.isArray(set.engines) ? set.engines : (set.mode ? [set.mode] : []))
        .map((m) => validMode(String(m).split(':')[0], null)).filter((m, i, a) => m && m !== 'off' && a.indexOf(m) === i);
      engineSet = new Set(pipelineOrder);
      expandedEngines = new Set(engineSet);
      // null is a captured cleared field, not "leave it": applying a
      // preset saved with a cleared numeric must clear it again, or
      // the form never matches its own preset.
      const put = (id, v) => { const el = $(id); if (el && v !== undefined) el.value = v === null ? '' : v; };
      put('cp-auto-tokens', set.autoTokens);
      if (set.autoMode !== undefined) put('cp-auto-mode', validAutoMode(set.autoMode));
      put('cp-minlen', set.minLen);
      put('cp-rtk-lines', set.rtkLines);
      put('cp-lrc-profile', set.lrcProfile || LEGACY_PROFILE[set.mode]);
      if (set.rtkLines !== undefined) scalarDraft.rtkLines = set.rtkLines;
      const prof = set.lrcProfile || LEGACY_PROFILE[set.mode];
      if (prof) scalarDraft.lrcProfile = prof;
      if (set.preserve !== undefined && $('cp-preserve')) $('cp-preserve').checked = !!set.preserve;
      // Older custom presets never captured LRC tuning; applying
      // one must not keep a previous preset's explicit draft.
      lrcDraftOverride = set.lrcOverrides ? { ...set.lrcOverrides } : null;
      // A preset/custom click owns the auto-trigger too: Save must
      // rewrite (or clear) the saved auto pipeline to match.
      autoDirty = true;
    };
    const allPresets = () => [...PRESETS,
      ...customPresets().map((x) => ['custom:' + x.name, x.name,
        'Your saved settings.', x.settings])];
    // Preset diff / Custom detection: compare the live form against each
    // preset's fields; exact match highlights it, otherwise "Custom" with
    // the closest preset and what differs.
    const presetDiff = (set) => {
      const cur = currentSettings();
      const labels = { enabled: 'enabled', mode: 'active mode', autoTokens: 'auto-trigger tokens',
        autoMode: 'auto-trigger mode', caveman: 'caveman intensity', minLen: 'min message length',
        rtkLines: 'RTK max lines',
        preserve: 'preserve system prompt', lrcProfile: 'LRC profile', engines: 'engines' };
      const norm = (v) => v === undefined || (typeof v === 'number' && !Number.isFinite(v)) ? null : v;
      const out = [];
      for (const k of Object.keys(set)) {
        if (k === 'engines') {
          // Stage order is behaviour, so it is part of the match.
          if ((cur.engines || []).join(',') !== (set.engines || []).join(',')) {
            out.push(`engines: ${(cur.engines || []).join(',') || 'none'} (preset ${(set.engines || []).join(',') || 'none'})`);
          }
        } else if (k === 'lrcOverrides') {
          const want = { ...NO_LRC_OVERRIDES, ...(set.lrcOverrides || {}) };
          const differing = LRC_KEYS.filter((key) => norm(cur.lrcOverrides[key]) !== norm(want[key]));
          if (differing.length) {
            const n = lrcOverrideCount(cur.lrcOverrides);
            out.push(n && !lrcOverrideCount(want)
              ? `LRC overrides: ${n} custom (${differing.join(', ')})`
              : `LRC overrides differ (${differing.join(', ')})`);
          }
        } else if (String(norm(cur[k])) !== String(norm(set[k]))) {
          out.push(`${labels[k] || k}: ${cur[k]} (preset ${set[k]})`);
        }
      }
      return out;
    };
    const refreshPresetState = () => {
      const box = $('c-presets'); const out = $('c-preset-state');
      if (!box || !out) return;
      let best = null;
      for (const p of allPresets()) { const d = presetDiff(p[3]);
        const score = d.length - ((p[3].mode && activeMode === p[3].mode) ? 0.5 : 0);
        if (!best || score < best.score) best = { p, d, score }; }
      box.querySelectorAll('[data-preset]').forEach((el) => {
        const on = best && best.d.length === 0 && el.dataset.preset === best.p[0];
        el.classList.toggle('is-on', !!on);
        el.setAttribute('aria-checked', on ? 'true' : 'false');
        const wrap = el.closest('[data-preset-wrap]');
        if (wrap) wrap.classList.toggle('is-on', !!on);
      });
      if (best && best.d.length === 0) basePreset = best.p[1];
      // Preset + tool-output trim is a real, nameable state, not a
      // generic "Custom": everything else matches the preset and
      // RTK is stacked on top. The pair was never measured together.
      let plusRtk = null;
      if (best && best.d.length) {
        const cur = currentSettings();
        for (const preset of PRESETS) {
          if (!preset[3].engines.length) continue;
          const trial = { ...preset[3], engines: cur.engines, rtkLines: cur.rtkLines };
          if (cur.engines.includes('rtk')
              && cur.engines.filter((m) => m !== 'rtk').join(',') === preset[3].engines.join(',')
              && presetDiff(trial).length === 0) { plusRtk = preset; break; }
        }
      }
      out.textContent = !best ? '' : best.d.length === 0
        ? `Matches the ${best.p[1]} preset.`
        : plusRtk
          ? `${plusRtk[1]} + tool-output trim (RTK keeps at most ${currentSettings().rtkLines} lines per tool result). This stacked pair has not been measured together.`
          : `Custom \u2014 differs in ${best.d.join('; ')}.`;
      const profile = ($('cp-lrc-profile') || {}).value || scalarDraft.lrcProfile || (c && c.lrc_profile) || 'balanced';
      const autoTokens = Number(($('cp-auto-tokens') || {}).value) || 0;
      const autoMode = validAutoMode(($('cp-auto-mode') || {}).value);
      const autoNote = $('cp-auto-note');
      if (autoNote) {
        autoNote.textContent = autoTokens <= 0
          ? 'Never fires while the token limit above is 0.'
          : autoMode === 'off'
            ? `Never fires: the limit is ${autoTokens.toLocaleString()} tokens but the engine is Off. Pick an engine or set the limit to 0.`
            : pipelineOrder.includes(autoMode)
              ? `Already in your stack, so prompts over ${autoTokens.toLocaleString()} tokens get the same compression, not stronger.`
              : `Prompts over ${autoTokens.toLocaleString()} tokens switch to ${autoMode === 'lrc' ? 'LRC (' + profile + ')' : autoMode} instead of the stack above.`;
      }
      const stackNote = $('cp-preview-stack-note');
      if (stackNote) {
        const stages = (pipelineOrder || []).map((m) => m === 'lrc' ? 'lrc:' + profile : m);
        const extras = [];
        if (pipelineOrder.includes('rtk')) extras.push(`RTK keeps at most ${currentSettings().rtkLines} lines per tool result`);
        if (autoTokens > 0 && autoMode !== 'off') extras.push(`prompts over ${autoTokens.toLocaleString()} tokens use ${autoMode} instead`);
        stackNote.textContent = 'Preview only \u2014 nothing is saved or sent. Current stack: '
          + (stages.length ? stages.join(' \u2192 ') : 'no stages on')
          + (extras.length ? ' (' + extras.join('; ') + ')' : '')
          + (($('c-enabled') || {}).checked ? '' : ' (compression is off)') + '.';
      }
      summary();
    };
    const render = () => {
      const active = c.enabled;
      if (!formInit) $('c-enabled').checked = active;
      summary();
      if (activeMode === null) activeMode = validMode(c.default_mode, 'lrc');
      if (engineSet === null) {
        const stages = (Array.isArray(c.pipeline) ? c.pipeline : [])
          .flatMap((x) => String(x).split(/[+,]/)).map((x) => validMode(x.trim().split(':')[0], null))
          .filter((m, i, a) => m && m !== 'off' && a.indexOf(m) === i);
        pipelineOrder = stages.length ? stages : (active && activeMode !== 'off' ? [activeMode] : []);
        engineSet = new Set(pipelineOrder); expandedEngines = new Set(engineSet);
        if (pipelineOrder.length) activeMode = pipelineOrder[0];
      }
      $('c-presets').innerHTML = allPresets().map(([id, label, desc]) => {
        const custom = id.startsWith('custom:');
        const card = `
        <span class="cp-preset-main">
          <b>${esc(label)}</b>${custom ? ' <span class="tag">custom</span>' : ''}
          <span class="muted small">${esc(desc)}</span>
        </span>`;
        return custom
          ? `<div class="cp-preset cp-preset-custom" data-preset-wrap="${esc(id)}">
              <button type="button" role="radio" aria-checked="false" class="cp-preset-apply" data-preset="${esc(id)}"
                aria-label="Apply custom preset ${esc(label)}">${card}</button>
              <button type="button" class="ui-btn ghost sm" data-delpreset="${esc(label)}"
                aria-label="Delete custom preset ${esc(label)}">Delete</button>
            </div>`
          : `<button type="button" role="radio" aria-checked="false" class="cp-preset" data-preset="${esc(id)}">${card}</button>`;
      }).join('');
      $('c-presets').querySelectorAll('[data-preset]').forEach((b) => b.addEventListener('click', () => {
        const preset = allPresets().find(([id]) => id === b.dataset.preset);
        if (!preset) return;
        basePreset = preset[1];
        lrcKeep = {};
        applySettings(preset[3]);
        if (typeof renderEngines === 'function') { renderEngines(); applySettings(preset[3]); renderEngines(); }
        notify(`${preset[1]} preset applied to the form — Save to persist`);
        refreshPresetState();
      }));
      $('c-presets').querySelectorAll('[data-delpreset]').forEach((b) => b.addEventListener('click', async () => {
        const name = b.dataset.delpreset;
        if (!window.uiArmConfirm(b)) return;
        if (!await mutateCustomPresets((list) => list.filter((x) => x.name !== name))) {
          notify('Could not delete preset on the gateway', false); return;
        }
        notify(`Custom preset ${name} deleted`);
        if (window.__cpFormEditToken === formEditToken) render();
      }));
      const customSave = $('cp-custom-save');
      if (customSave && !customSave.dataset.wired) {
        customSave.dataset.wired = '1';
        $('cp-custom-name').addEventListener('input', () => {
          delete customSave.dataset.arm;
          customSave.textContent = 'Save preset';
        });
        customSave.addEventListener('click', async () => {
          const name = ($('cp-custom-name').value || '').trim();
          if (!name) { notify('Name your preset first', false); $('cp-custom-name').focus(); return; }
          if (PRESETS.some((p) => p[1].toLowerCase() === name.toLowerCase())) {
            notify(`“${name}” is a built-in preset name — pick another`, false); return;
          }
          if (/[\u0000-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/.test(name)) {
            notify('Preset names must not contain control characters — pick another', false); return;
          }
          const existing = customPresets().some((x) => x.name.toLowerCase() === name.toLowerCase());
          const saveBtn = $('cp-custom-save');
          if (existing && saveBtn.dataset.arm !== name.toLowerCase()) {
            saveBtn.dataset.arm = name.toLowerCase();
            saveBtn.textContent = 'Replace preset';
            notify(`A custom preset named \u201c${name}\u201d already exists \u2014 click Replace preset to overwrite it`, false);
            return;
          }
          delete saveBtn.dataset.arm;
          saveBtn.textContent = 'Save preset';
          const settings = currentSettings();
          if (!await mutateCustomPresets((list) => [...list.filter(
              (x) => x.name.toLowerCase() !== name.toLowerCase()), { name, settings }])) {
            notify('Could not save preset on the gateway', false); return;
          }
          if (window.__cpFormEditToken !== formEditToken) return;
          $('cp-custom-name').value = '';
          notify(`Custom preset ${name} saved`);
          render();
        });
      }
      const ENGINES = [
        ['Filler words (Caveman)', 'standard', 'Removes filler words from normal text.',
          ''],
        ['Tool output (RTK)', 'rtk', 'Cuts long tool results down to a line limit.',
          `<div class="cp-field"><label for="cp-rtk-lines">Keep at most this many lines per tool result</label>
             <input type="number" id="cp-rtk-lines" min="10" max="5000" inputmode="numeric">
             <span class="muted small">Lower saves more but can hide the line you needed. Default: 120.</span></div>`],
        ['Old history (LRC)', 'lrc', 'Shrinks older parts of the conversation.',
          `<div class="cp-field"><label for="cp-lrc-profile">How hard LRC works</label>
             <select id="cp-lrc-profile" data-lrc="lrc_profile">${['conservative','balanced','aggressive','extreme'].map((x) => `<option value="${x}">${x}</option>`).join('')}</select>
             <span class="muted small">Balanced suits most people.</span></div>
           <div class="metric-grid cp-grid" id="c-lrc-values"></div>`],
      ];
      // Unsaved LRC field edits, kept across engine re-renders: renderEngines
      // recreates the (empty) #c-lrc-values host, so snapshot before it does
      // and refill from here in renderLrcFields.
      let lrcKeep = {};
      let dropPresetBools = false;
      const snapshotLrc = () => {
        if (lrcDraftOverride) return;
        const host = $('c-lrc-values'); if (!host) return;
        host.querySelectorAll('[data-lrc],[data-lrc-bool],[data-lrc-text]').forEach((el) => {
          const k = el.dataset.lrc || el.dataset.lrcBool || el.dataset.lrcText;
          // On a profile change, a checkbox sitting at the old preset
          // is not an override: drop it so the new profile's preset
          // renders instead of pinning the old value.
          if (dropPresetBools && el.type === 'checkbox' && k !== 'lrc_dump'
              && el.checked === (el.dataset.lrcPreset === '1')) { delete lrcKeep[k]; return; }
          lrcKeep[k] = el.type === 'checkbox' ? el.checked : el.value;
        });
      };
      const renderEngines = () => {
        snapshotLrc();
        const keep = {};
        ['cp-rtk-lines','cp-lrc-profile'].forEach((id) => {
          const el = $(id); if (el && el.value !== '') keep[id] = el.value;
        });
        const engineRow = ([label, mode, desc, config]) => {
          const on = engineSet.has(mode);
          const stageIdx = pipelineOrder.indexOf(mode);
          const expanded = on && expandedEngines.has(mode);
          return `
          <div class="engine-row" id="cp-engine-${esc(mode)}">
            <div class="engine-main">
              <h4 class="engine-title">${esc(label)}
                ${on ? `<span class="tag">stage ${stageIdx + 1} of ${pipelineOrder.length}</span>` : ''}</h4>
              <div class="muted small">${esc(desc)}</div>
              ${expanded ? `<div class="cp-engine-config">${config}</div>` : ''}
            </div>
            <div class="engine-controls">
              <label class="ui-switch cp-switch"><input type="checkbox" data-engine="${esc(mode)}" ${on ? 'checked' : ''}
                aria-label="Toggle ${esc(label)} engine in this preset"> <span>${on ? 'On' : 'Off'}</span></label>
              ${on && stageIdx > 0 ? `<button type="button" class="cp-detail" data-move="${esc(mode)}:-1"
                aria-label="Move ${esc(label)} earlier in the pipeline">Earlier</button>` : ''}
              ${on && stageIdx >= 0 && stageIdx < pipelineOrder.length - 1 ? `<button type="button" class="cp-detail" data-move="${esc(mode)}:1"
                aria-label="Move ${esc(label)} later in the pipeline">Later</button>` : ''}
            </div>
          </div>`;
        };
        $('c-engines').innerHTML = ENGINES.map(engineRow).join('');
        // restore config values after re-render
        const vals = { 'cp-rtk-lines': ('rtkLines' in scalarDraft
            ? scalarDraft.rtkLines ?? '' : c.rtk_max_lines ?? 120),
          'cp-lrc-profile': scalarDraft.lrcProfile || c.lrc_profile || 'balanced' };
        // keep unsaved edits: only fill when empty-ish first render handled by tune init below
        for (const [id, v] of Object.entries(vals)) { const el = $(id); if (!el) continue;
          const want = keep[id] !== undefined ? keep[id] : v;
          el.value = want;
          if (el.tagName === 'SELECT' && el.value !== String(want)) el.value = v; }
        $('c-engines').querySelectorAll('[data-engine]').forEach((box) => box.addEventListener('change', () => {
          const mode = box.dataset.engine;
          if (box.checked) {
            engineSet.add(mode); expandedEngines.add(mode);
            if (!pipelineOrder.includes(mode)) pipelineOrder.push(mode);
            $('c-enabled').checked = true;
            activeMode = pipelineOrder[0] || mode;
            notify(pipelineOrder.length > 1
              ? `${mode} added as stage ${pipelineOrder.length} — stages run in order: ${pipelineOrder.join(' → ')}. Save to persist.`
              : `${mode} engine on — config below, defaults applied. Save to persist.`);
          } else {
            engineSet.delete(mode); expandedEngines.delete(mode);
            pipelineOrder = pipelineOrder.filter((m) => m !== mode);
            activeMode = pipelineOrder[0] || 'off';
            if (!engineSet.size) $('c-enabled').checked = false;
          }
          renderEngines(); renderLrcFields(); refreshPresetState();
        }));
        $('c-engines').querySelectorAll('[data-move]').forEach((b) => b.addEventListener('click', () => {
          const [mode, d] = b.dataset.move.split(':');
          const i = pipelineOrder.indexOf(mode); const j = i + Number(d);
          if (i < 0 || j < 0 || j >= pipelineOrder.length) return;
          [pipelineOrder[i], pipelineOrder[j]] = [pipelineOrder[j], pipelineOrder[i]];
          activeMode = pipelineOrder[0];
          notify(`Pipeline order: ${pipelineOrder.join(' → ')}. Save to persist.`);
          renderEngines(); refreshPresetState();
        }));
        const lrcEngineSel = $('cp-lrc-profile');
        if (lrcEngineSel) lrcEngineSel.addEventListener('change', () => {
          dropPresetBools = true; renderLrcFields(); dropPresetBools = false;
        });
        // Refill the recreated LRC host on every engine render (toggle,
        // Make-main, preset click) so the fields never vanish.
        renderLrcFields();
      };
      renderEngines(); renderLrcFields();
      // Advanced fields (all backend-honoured). Only the first
      // render (or the render right after Save) fills them from the
      // saved config; later re-renders keep the user's draft.
      if (!formInit) {
        $('cp-auto-tokens').value = c.auto_trigger_tokens ?? (c.defaults || {}).auto_trigger_tokens ?? 0;
        $('cp-auto-mode').value = validAutoMode(c.auto_trigger_mode);
        $('cp-minlen').value = c.min_message_length ?? (c.effective || {}).min_message_length ?? (c.defaults || {}).min_message_length ?? 50;
        if ($('cp-rtk-lines')) $('cp-rtk-lines').value = scalarDraft.rtkLines ?? c.rtk_max_lines ?? (c.effective || {}).rtk_max_lines ?? (c.defaults || {}).rtk_max_lines ?? 120;
        $('cp-preserve').checked = c.preserve_system_prompt !== false;
      }
      formInit = true;
      ['cp-auto-tokens','cp-auto-mode'].forEach((id) => { const el = $(id);
        if (el && !el.dataset.autodirty) { el.dataset.autodirty = '1';
          el.addEventListener('input', () => { autoDirty = true; });
          el.addEventListener('change', () => { autoDirty = true; }); } });
      refreshPresetState();
      const SAMPLE = [
        '[system] You are a helpful assistant. Answer clearly and briefly.',
        '[user] We are planning a three-day trip to the coast next month. Could you help us work out what to pack, where to eat, and how to get around without a car? We would really appreciate a simple plan for each day.',
        '[assistant reasoning] The user wants a three-day coastal trip plan covering packing, food and transport without a car. I should ask about the season, then suggest layers, waterproofs, local buses and a few restaurants near the harbour.',
        '[tool result] $ ls packing-list\nraincoat.txt\nwalking-shoes.txt\nswimsuit.txt\nsunscreen.txt\n$ cat weather.txt\nFriday: sunny, 21C\nSaturday: light rain, 17C\nSunday: sunny, 20C',
        '[assistant] Pack layers and a raincoat for Saturday. Buses run from the station to the harbour every twenty minutes, and the seafood places on the front are a short walk from the stop.',
        '[user] Thanks. What should we do on the rainy day?',
        '[assistant] Visit the maritime museum in the morning, then the covered market for lunch. Both are near the bus station.',
        '[user] Perfect, please put that into a day-by-day plan.',
      ].join('\n\n');
      const pv = $('cp-preview-text');
      if (pv && !pv.dataset.wired) {
        pv.dataset.wired = '1';
        // Default to the gateway sample: its long tool output and
        // later turns actually trigger RTK/LRC, so the first preview
        // demonstrates savings. The short built-in SAMPLE sits under
        // every engine's threshold (recent-turns window, tool-output
        // minimums) and previews an honest but useless 0 — it stays
        // only as a fallback for older gateways that send no sample.
        const defaultSample = (typeof c.preview_sample === 'string' && c.preview_sample) ? c.preview_sample : SAMPLE;
        pv.value = defaultSample;
        const engSel = $('cp-preview-engine');
        if (engSel) engSel.value = 'current';
        $('cp-preview-reset').addEventListener('click', () => { pv.value = defaultSample; $('cp-preview-result').innerHTML = ''; $('cp-preview-out').textContent = ''; });
        const ENGINE_LABEL = { current: 'Current stack', lrc: 'History (LRC) alone', standard: 'Caveman alone', rtk: 'RTK alone', off: 'Off (baseline)' };
        // The config the page would Save: pipeline stage specs when stages
        // are stacked, else the single default mode, auto-trigger included.
        // A current-stack preview must run this, not one isolated engine.
        const previewConfig = () => {
          const profile = ($('cp-lrc-profile') || {}).value || scalarDraft.lrcProfile || c.lrc_profile || 'balanced';
          const spec = (m) => m === 'lrc' ? 'lrc:' + profile : m;
          const autoTokens = Number(($('cp-auto-tokens') || {}).value) || 0;
          const autoMode = validAutoMode(($('cp-auto-mode') || {}).value);
          // Same reading of the form as Save: a cleared auto-trigger
          // is 0 (never), a cleared min-length/RTK cap leaves the
          // saved value in force, and an out-of-range value is the
          // same error Save would give — preview must not quietly
          // run a different config than the one Save would persist.
          const numField = (id) => { const el = $(id);
            if (!el || el.value.trim() === '') return undefined;
            const v = Number(el.value); return Number.isFinite(v) ? Math.round(v) : undefined; };
          const rangeCheck = (label, v, lo, hi) => {
            if (v !== undefined && (v < lo || v > hi)) {
              throw new Error(`${label} must be between ${lo} and ${hi} — fix it to preview or save`);
            }
          };
          rangeCheck('Auto-trigger tokens', numField('cp-auto-tokens'), 0, 10000000);
          rangeCheck('Minimum message length', numField('cp-minlen'), 0, 1000000);
          // The RTK input is absent while its engine is off; a
          // preset-captured draft value is what would be sent.
          rangeCheck('RTK max lines', numField('cp-rtk-lines')
            ?? ('rtkLines' in scalarDraft && !$('cp-rtk-lines') ? scalarDraft.rtkLines ?? undefined : undefined),
            10, 5000);
          const config = {
            enabled: $('c-enabled').checked,
            default_mode: activeMode || c.default_mode || 'off',
            pipeline: pipelineOrder.map(spec),
            auto_trigger_tokens: autoTokens,
            auto_trigger_mode: autoMode,
            lrc_profile: profile,
            caveman_intensity: validCaveman(),
            rtk_max_lines: numField('cp-rtk-lines')
              ?? ('rtkLines' in scalarDraft && !$('cp-rtk-lines') ? scalarDraft.rtkLines : undefined)
              ?? c.rtk_max_lines ?? 120,
            min_message_length: numField('cp-minlen')
              ?? c.min_message_length ?? (c.effective || {}).min_message_length
              ?? (c.defaults || {}).min_message_length ?? 50,
            preserve_system_prompt: $('cp-preserve').checked,
          };
          // Same auto pipeline Save would write, when the draft
          // touched it (preset click included): without this a saved
          // auto pipeline stayed in the preview base even after
          // drafting auto off. Untouched, the saved pipeline stands.
          if (autoDirty) {
            config.auto_trigger_pipeline = autoTokens > 0 && autoMode !== 'off'
              ? [spec(autoMode)] : [];
          }
          // The exact LRC draft Save sends: null clears an override
          // back to the profile preset, including when the LRC
          // fields are not rendered (engine off after a preset).
          const draft = lrcDraft();
          LRC_KEYS.forEach((k) => {
            if (k !== 'lrc_dump' && k !== 'lrc_dump_dir') config[k] = draft[k];
          });
          return config;
        };
        const renderPreview = (r, mode, banner) => {
          const out = $('cp-preview-out'); const host = $('cp-preview-result');
          if (!r || typeof r.after !== 'string' || r.before_tokens == null || r.after_tokens == null) {
            throw new Error('preview endpoint not available on this gateway');
          }
          const before = String(r.before ?? pv.value); const after = r.after;
          const bt = Number(r.before_tokens); const at = Number(r.after_tokens);
          const saved = bt - at;
          const pct = bt ? Math.round((saved / bt) * 1000) / 10 : 0;
          out.textContent = `${ENGINE_LABEL[mode] || mode}: ~${bt.toLocaleString()} → ~${at.toLocaleString()} tokens (${saved >= 0 ? saved.toLocaleString() + ' saved, ' + pct + '% smaller' : Math.abs(saved).toLocaleString() + ' added, ' + Math.abs(pct) + '% larger'}) · dry-run, nothing saved`;
          const stages = arr(r.stages);
          const notes = arr(r.warnings).filter(Boolean);
          host.innerHTML = `
            ${banner || ''}
            ${r.sample_source === 'backend-fixture' ? '<div class="ui-error" role="note"><b>Gateway sample used.</b> The sample box was empty, so these numbers are for the gateway\u2019s built-in text, not yours.</div>' : ''}
            ${before === after ? '<div class="muted small" role="note">No change on this sample \u2014 the stack left it exactly as-is.</div>' : ''}
            ${stages.length ? `<table class="ui-tbl"><caption class="muted small" style="text-align:left">Per-stage breakdown${r.source ? ' · source: ' + esc(r.source) : ''}</caption>
              <thead><tr><th>Stage</th><th class="num">Before</th><th class="num">After</th><th class="num">Saved</th><th>Notes</th></tr></thead>
              <tbody>${stages.map((st) => { const sb = Number(st.before_tokens) || 0; const sa = Number(st.after_tokens) || 0;
                const flags = [st.reverted ? 'reverted (would have grown)' : '', st.skipped_idempotent ? 'skipped (already compressed)' : ''].filter(Boolean).join(' · ');
                return `<tr><td>${esc(st.stage || '—')}</td><td class="num">~${sb.toLocaleString()}</td><td class="num">~${sa.toLocaleString()}</td><td class="num">${(sb - sa).toLocaleString()}</td><td>${esc(flags)}</td></tr>`; }).join('')}</tbody></table>`
              : (mode === 'current' ? '<div class="muted small" role="note">This gateway did not report a per-stage breakdown.</div>' : '')}
            ${notes.length ? `<ul class="muted small">${notes.map((n) => `<li>${esc(n)}</li>`).join('')}</ul>` : ''}
            <div class="metric-grid cp-grid">
              <div class="cp-field"><label>Before</label><textarea rows="12" readonly>${esc(before)}</textarea></div>
              <div class="cp-field"><label>After — ${esc(ENGINE_LABEL[mode] || mode)}</label><textarea rows="12" readonly>${esc(after)}</textarea></div></div>
            ${arr(r.rules_fired).length ? `<p class="muted small">What changed: ${esc(arr(r.rules_fired).join(' · '))}</p>` : ''}`;
        };
        const fixtureBtn = $('cp-preview-fixture');
        if (fixtureBtn) fixtureBtn.addEventListener('click', async () => {
          const out = $('cp-preview-out'); const host = $('cp-preview-result');
          const mode = engSel.value || 'current';
          out.textContent = 'Running on the gateway…'; host.innerHTML = '';
          try {
            // #168 sends the gateway sample with GET /v1/compression;
            // load that exact text so the textarea and the preview
            // agree. Older gateways: ask the preview endpoint for it.
            const gatewaySample = typeof c.preview_sample === 'string' && c.preview_sample ? c.preview_sample : null;
            const r = await api('/v1/compression/preview', { method: 'POST', headers: { 'content-type': 'application/json' },
              body: JSON.stringify(gatewaySample
                ? { engine: mode, config: previewConfig(), sample: gatewaySample }
                : { engine: mode, config: previewConfig(), use_sample: true }) });
            if (gatewaySample) pv.value = gatewaySample;
            else if (r && typeof r.sample === 'string') pv.value = r.sample;
            renderPreview(r, mode, '');
          } catch (e) {
            out.textContent = '';
            host.innerHTML = `<div class="ui-error" role="alert"><b>Gateway sample unavailable on this gateway.</b> <span class="muted small">(${esc(String((e && e.message) || e).slice(0, 200))})</span></div>`;
          }
        });
        $('cp-preview-run').addEventListener('click', async () => {
          const out = $('cp-preview-out'); const host = $('cp-preview-result');
          const mode = engSel.value || 'current';
          if (!pv.value.trim()) {
            out.textContent = '';
            host.innerHTML = '<div class="ui-error" role="alert"><b>Sample is empty.</b> Paste a conversation to preview, or use Load and run gateway sample.</div>';
            pv.focus();
            return;
          }
          if (new Blob([pv.value]).size > 512 * 1024) {
            out.textContent = '';
            host.innerHTML = '<div class="ui-error" role="alert"><b>Sample too large.</b> Preview accepts at most 512 KiB of sample text.</div>';
            return;
          }
          out.textContent = 'Running on the gateway…'; host.innerHTML = '';
          const run = (engine) => api('/v1/compression/preview', { method: 'POST', headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ engine, config: previewConfig(), sample: pv.value }) });
          try {
            renderPreview(await run(mode), mode, '');
          } catch (e) {
            const msg = String((e && e.message) || e || '');
            // Older gateways only preview one engine at a time and reject
            // engine:"current". Say so plainly and fall back to isolating
            // the first stage — never present that as the whole stack.
            if (mode === 'current' && /unknown engine/i.test(msg)) {
              const first = pipelineOrder[0] || (activeMode && activeMode !== 'off' ? activeMode : null);
              const banner = '<div class="ui-error" role="note"><b>Current-stack preview is pending on this gateway</b> — its preview endpoint does not accept <code>engine: "current"</code> yet, so it cannot run the whole configured pipeline.'
                + (first ? ' Showing <b>' + esc(ENGINE_LABEL[first] || first) + '</b> instead: one stage in isolation, which is not the stack result.' : ' Turn a stage on to preview it in isolation meanwhile.')
                + '</div>';
              if (!first) { out.textContent = ''; host.innerHTML = banner; return; }
              try { renderPreview(await run(first), first, banner); return; }
              catch (e2) { out.textContent = ''; host.innerHTML = banner
                + `<div class="ui-error" role="alert"><b>Preview failed.</b> <span class="muted small">(${esc(String((e2 && e2.message) || e2).slice(0, 200))})</span></div>`; return; }
            }
            out.textContent = '';
            const pending = /404|not available|not found/i.test(msg);
            host.innerHTML = `<div class="ui-error" role="alert"><b>${pending ? 'Preview unavailable — this gateway has no preview endpoint yet.' : 'Preview failed.'}</b>
              No result is shown until the gateway returns a real transform; nothing is approximated here.
              ${msg ? `<span class="muted small">(${esc(msg.slice(0, 200))})</span>` : ''}</div>`;
          }
        });
      }
      $('c-values').innerHTML = Object.entries({
        'message types compressed': arr(c.compress_roles).join(', ') || '—',
        'skip rules': arr(c.skip_rules).join(', ') || 'none',
      }).map(([k, v]) => `<div><dt class="muted small">${esc(k)}</dt><dd><b>${esc(v === undefined || v === null || v === '' ? '—' : String(v))}</b></dd></div>`).join('');
      // ---- LRC fields (inside the LRC engine dropdown) -------------------
      // What each profile actually sets (src/compression/lrc/mod.rs preset()).
      function renderLrcFields() {
        const LRC_PRESET = {
          conservative: { lrc_schema: 'spec', lrc_reasoning: 'off', lrc_filter: 'light' },
          balanced: { lrc_schema: 'spec', lrc_reasoning: 'auto', lrc_filter: 'full' },
          aggressive: { lrc_schema: 'stub', lrc_reasoning: 'auto', lrc_filter: 'full' },
          extreme: { lrc_schema: 'prune', lrc_reasoning: 'on', lrc_filter: 'full' },
        };
        const LRC_OPT_LABEL = {
          off: 'Off — leave it alone',
          spec: 'Spec — shorten tool descriptions, keep every tool',
          stub: 'Stub — replace tool descriptions with short placeholders',
          prune: 'Prune — drop descriptions of tools not used yet',
          auto: 'Auto — trim old reasoning unless signed reasoning is present',
          on: 'On — always trim old reasoning',
          light: 'Light — trim only the longest tool output',
          full: 'Full — trim tool output to the useful lines',
        };
        snapshotLrc();
        const host = $('c-lrc-values'); if (!host) return;
        const keep = { ...lrcKeep };
        const profile = ($('cp-lrc-profile') || {}).value || c.lrc_profile || 'balanced';
        // Backend is the source of truth for preset values (#168):
        // GET /v1/compression carries lrc_preset_defaults for every
        // profile plus defaults/effective for the saved one. The
        // hardcoded tables below are only a fallback for older
        // gateways that do not send them.
        const backendPreset = (c.lrc_preset_defaults && c.lrc_preset_defaults[profile])
          || (profile === c.lrc_profile ? c.defaults : null) || {};
        const presetVal = (k, fb) => backendPreset[k] !== undefined && backendPreset[k] !== null
          ? backendPreset[k] : fb;
        const val = (k, fb) => {
          if (keep[k] !== undefined) return keep[k];
          if (lrcDraftOverride && k in lrcDraftOverride) {
            const v = lrcDraftOverride[k];
            return v === null || v === undefined ? fb : v;
          }
          return c[k] ?? fb;
        };
        const sel = (k, label, opts, brief) => {
          const rawV = val(k, 'preset'); const v = opts.includes(rawV) ? rawV : 'preset';
          const resolved = presetVal(k, (LRC_PRESET[profile] || LRC_PRESET.balanced)[k]);
          return `<div class="cp-field"><label for="cp-${k}">${label}</label>
            <select id="cp-${k}" data-lrc="${k}">${opts.map((o) => `<option value="${o}" ${o === v ? 'selected' : ''}>${o === 'preset' ? esc(LRC_OPT_LABEL[resolved]) + ' (from ' + esc(profile) + ')' : esc(LRC_OPT_LABEL[o] || o)}</option>`).join('')}</select>
            <span class="muted small">${brief}</span></div>`;
        };
        const numF = (k, label, lo, hi, brief, placeholder) => `<div class="cp-field"><label for="cp-${k}">${label}</label>
          <input type="number" id="cp-${k}" data-lrc="${k}" min="${lo}" max="${hi}" step="1" inputmode="numeric" value="${esc(String(val(k, '')))}"${placeholder != null ? ` placeholder="${esc(String(placeholder))} (preset default)"` : ''}>
          <span class="muted small">${brief}</span></div>`;
        // Empty numeric field = use the preset value shown as the
        // placeholder, from the backend defaults above when present.
        const NUM_DEFAULT = {
          conservative: { lrc_recent_turns: 3, lrc_head_lines: 12, lrc_tail_lines: 8, lrc_args_min_tokens: 48, lrc_text_min_tokens: 400 },
          balanced: { lrc_recent_turns: 3, lrc_head_lines: 12, lrc_tail_lines: 8, lrc_args_min_tokens: 48, lrc_text_min_tokens: 400 },
          aggressive: { lrc_recent_turns: 3, lrc_head_lines: 12, lrc_tail_lines: 8, lrc_args_min_tokens: 48, lrc_text_min_tokens: 400 },
          extreme: { lrc_recent_turns: 2, lrc_head_lines: 30, lrc_tail_lines: 20, lrc_args_min_tokens: 48, lrc_text_min_tokens: 400 },
        };
        const numDefault = (k) => presetVal(k, (NUM_DEFAULT[profile] || NUM_DEFAULT.balanced)[k]);
        // Preset defaults (lrc/mod.rs preset()): retire/dedupe on except
        // conservative, trim-assistant on for aggressive/extreme. A null
        // override must render the preset value — rendering unchecked and
        // saving sent false, silently disabling the defaults.
        const BOOL_PRESET = {
          conservative: { lrc_retire_args: false, lrc_dedupe_results: false, lrc_trim_assistant_text: false },
          balanced: { lrc_retire_args: true, lrc_dedupe_results: true, lrc_trim_assistant_text: false },
          aggressive: { lrc_retire_args: true, lrc_dedupe_results: true, lrc_trim_assistant_text: true },
          extreme: { lrc_retire_args: true, lrc_dedupe_results: true, lrc_trim_assistant_text: true },
        };
        const boolF = (k, label, brief) => {
          const preset = presetVal(k, (BOOL_PRESET[profile] || BOOL_PRESET.balanced)[k]);
          const current = val(k, preset === undefined ? false : preset);
          return `<div class="cp-field"><label class="switch cp-switch"><input type="checkbox" data-lrc-bool="${k}" data-lrc-preset="${preset ? '1' : '0'}" ${current ? 'checked' : ''}> <span>${label}</span></label>
          <span class="muted small">${brief}</span></div>`;
        };
        const textF = (k, label, brief, placeholder) => `<div class="cp-field"><label for="cp-${k}">${label}</label>
          <input type="text" id="cp-${k}" data-lrc-text="${k}" value="${esc(String(val(k, '')))}" placeholder="${esc(placeholder || '')}">
          <span class="muted small">${brief}</span></div>`;
        host.innerHTML = [
          sel('lrc_schema', 'Tool descriptions', ['preset', 'off', 'spec', 'stub', 'prune'],
            'Shortening saves tokens; pruning risks the model forgetting a tool exists.'),
          sel('lrc_reasoning', 'Old reasoning', ['preset', 'off', 'auto', 'on'],
            'Signed reasoning must stay untouched or some providers reject the request — Auto handles that.'),
          sel('lrc_filter', 'Old tool output', ['preset', 'off', 'light', 'full'],
            'Trimming can remove a detail the model later needs.'),
          numF('lrc_recent_turns', 'Keep last turns untouched', 0, 50,
            'Counted in assistant turns: everything from that many assistant messages back stays word for word. 0 removes the protection entirely \u2014 even the newest turn can be shrunk. Higher is safer, saves less. Empty uses the ' + profile + ' default (' + numDefault('lrc_recent_turns') + '); range 0\u201350.',
            numDefault('lrc_recent_turns')),
          numF('lrc_args_min_tokens', 'Only shrink tool calls over (tokens)', 0, 4096,
            'Empty uses the ' + profile + ' default (' + numDefault('lrc_args_min_tokens') + ').',
            numDefault('lrc_args_min_tokens')),
          numF('lrc_text_min_tokens', 'Only shrink messages over (tokens)', 0, 8192,
            'Empty uses the ' + profile + ' default (' + numDefault('lrc_text_min_tokens') + ').',
            numDefault('lrc_text_min_tokens')),
          numF('lrc_head_lines', 'Keep first lines of tool output', 0, 500,
            'Empty uses the ' + profile + ' default (' + numDefault('lrc_head_lines') + '); range 0–500. 0 keeps none of the opening.',
            numDefault('lrc_head_lines')),
          numF('lrc_tail_lines', 'Keep last lines of tool output', 0, 500,
            'Errors and final results usually live here. Empty uses the ' + profile + ' default (' + numDefault('lrc_tail_lines') + ' lines); range 0–500.',
            numDefault('lrc_tail_lines')),
          boolF('lrc_retire_args', 'Shorten old tool-call arguments',
            'The model cannot re-read the original.'),
          boolF('lrc_dedupe_results', 'Remove duplicate tool results',
            'Keep one copy of a repeated result.'),
          boolF('lrc_trim_assistant_text', 'Trim old assistant messages',
            'Can lose nuance.'),
          boolF('lrc_dump', 'Save removed content to disk',
            'Uses disk space.'),
          textF('lrc_dump_dir', 'Removed-content folder',
            'Empty uses the gateway data folder.', 'lrc-dumps'),
        ].join('');
      }
      renderLrcFields();
    };

    const load = async () => {
      // Leaving and re-entering runs after() again and bumps the
      // token; an older load resolving last must not render its
      // config into the new visit.
      const stale = () => window.__cpFormEditToken !== formEditToken;
      const state = $('cp-state');
      const content = $('cp-content');
      state.innerHTML = prim ? prim.stateLoading('Loading compression settings') : '';
      content.hidden = true;
      let data;
      try {
        [data] = await Promise.all([api('/v1/compression').then(obj),
          window.__backendUi.load().catch(() => null)]);
      } catch (e) {
        if (stale()) return;
        c = null;
        $('cp-summary').textContent = cw('unavailable', 'unavailable');
        state.innerHTML = prim
          ? prim.stateError(cw('compressionUnavailable', 'Compression settings unavailable.'), 'id="cp-retry"')
          : `<div class="ui-error" role="alert">${esc(cw('compressionUnavailable', 'Compression settings unavailable.'))}</div>`;
        const retry = $('cp-retry');
        if (retry) retry.addEventListener('click', load);
        return;
      }
      if (stale()) return;
      if (!Object.keys(data).length) {
        c = null;
        $('cp-summary').textContent = cw('unavailable', 'unavailable');
        state.innerHTML = prim
          ? prim.stateEmpty('compress', cw('compressionEmpty', 'No compression settings returned.'), '<button type="button" class="ui-btn ghost" id="cp-retry">Retry</button>')
          : '';
        const retry = $('cp-retry');
        if (retry) retry.addEventListener('click', load);
        return;
      }
      c = data;
      lrcDraftOverride = null;
      scalarDraft = {};
      autoDirty = false;
      formInit = false;
      state.innerHTML = '';
      content.hidden = false;
      render();
    };

    // The enabled switch is part of the form, like every other
    // control here: it applies on Save. Posting {enabled} alone the
    // moment it flipped turned the OLD saved mode/pipeline back on
    // while the form showed Off or an unsaved custom mix.
    $('c-enabled').addEventListener('change', () => {
      const box = $('c-enabled');
      $('c-msg').innerHTML = `<span class="muted small">${box.checked
        ? 'Compression will turn on when you Save.'
        : 'Compression will turn off when you Save.'}</span>`;
      refreshPresetState();
    });
    let saving = false;
    $('c-save').addEventListener('click', async () => {
      if (!c || saving) return;
      // Empty means "not set here", never 0: Number('') is 0, which
      // silently saved min-length 0 / auto-trigger off when a field
      // was cleared. Ranges match the gateway validation.
      const num = (id) => { const el = $(id); if (!el || el.value.trim() === '') return undefined;
        const v = Number(el.value); return Number.isFinite(v) ? Math.round(v) : undefined; };
      const rangeError = (label, v, lo, hi) => v !== undefined && (v < lo || v > hi)
        ? `${label} must be between ${lo} and ${hi}` : null;
      const bad = rangeError('Auto-trigger tokens', num('cp-auto-tokens'), 0, 10000000)
        || rangeError('Minimum message length', num('cp-minlen'), 0, 1000000)
        || rangeError('RTK max lines', num('cp-rtk-lines')
          ?? ('rtkLines' in scalarDraft && !$('cp-rtk-lines') ? scalarDraft.rtkLines ?? undefined : undefined),
          10, 5000);
      if (bad) {
        $('c-msg').innerHTML = `<span class="s-err">${esc(bad)}</span>`;
        notify(bad, false);
        return;
      }
      const body = {
        enabled: $('c-enabled').checked,
        default_mode: activeMode || c.default_mode,
        lrc_profile: ($('cp-lrc-profile') || {}).value || scalarDraft.lrcProfile || c.lrc_profile || 'balanced',
        // Clearing auto-trigger means never (its documented 0);
        // clearing min-length/RTK leaves the saved value alone.
        auto_trigger_tokens: num('cp-auto-tokens') ?? 0,
        auto_trigger_mode: validAutoMode($('cp-auto-mode').value),
        caveman_intensity: validCaveman(),
        min_message_length: num('cp-minlen'),
        rtk_max_lines: num('cp-rtk-lines') ?? scalarDraft.rtkLines ?? c.rtk_max_lines,
        preserve_system_prompt: $('cp-preserve').checked,
        pipeline: pipelineOrder.length > 1
          ? pipelineOrder.map((m) => m === 'lrc'
              ? 'lrc:' + (($('cp-lrc-profile') || {}).value || c.lrc_profile || 'balanced') : m)
          : [],
        ...(autoDirty ? { auto_trigger_pipeline: Number($('cp-auto-tokens').value) > 0
          && validAutoMode($('cp-auto-mode').value) !== 'off'
          ? [validAutoMode($('cp-auto-mode').value) === 'lrc'
              ? 'lrc:' + (($('cp-lrc-profile') || {}).value || c.lrc_profile || 'balanced')
              : validAutoMode($('cp-auto-mode').value)] : [] } : {}),
      };
      // The whole LRC draft, even when the fields are not rendered
      // (Off preset): explicit null clears a stored override back
      // to the profile preset; omitting the key would keep it.
      // lrc_dump is a plain toggle, so cleared means false, and an
      // empty dump folder clears to the gateway default.
      const draft = lrcDraft();
      LRC_KEYS.forEach((k) => {
        body[k] = k === 'lrc_dump' ? draft[k] === true
          : k === 'lrc_dump_dir' ? (draft[k] || '')
          : draft[k];
      });
      // Freeze the form while the save is in flight (Settings already
      // does this): edits made mid-save were wiped by the completion
      // re-render, and a double-click fired two POSTs.
      saving = true;
      const frozen = [...document.querySelectorAll(
        '.cp-page input, .cp-page select, .cp-page textarea, .cp-page button')];
      frozen.forEach((el) => { el.disabled = true; });
      try {
        await apiDetailed('/v1/compression', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
        c.enabled = body.enabled;
        c.default_mode = body.default_mode;
        c.lrc_profile = body.lrc_profile;
        // Advanced fields re-render from `c`; without this the form
        // snapped back to the pre-save auto/min-length/preserve/RTK
        // values even though the save persisted the new ones.
        c.auto_trigger_tokens = body.auto_trigger_tokens;
        c.auto_trigger_mode = body.auto_trigger_mode;
        if (body.min_message_length !== undefined) c.min_message_length = body.min_message_length;
        if (body.rtk_max_lines !== undefined) c.rtk_max_lines = body.rtk_max_lines;
        c.preserve_system_prompt = body.preserve_system_prompt;
        // Reflect cleared/set LRC overrides locally, or a later profile
        // change would resurrect the pre-save override from stale `c`.
        Object.keys(body).filter((k) => k.startsWith('lrc_') && k !== 'lrc_profile')
          .forEach((k) => { c[k] = body[k] === null && /^lrc_(schema|reasoning|filter)$/.test(k) ? 'preset' : body[k]; });
        c.pipeline = body.pipeline;
        if (body.auto_trigger_pipeline) c.auto_trigger_pipeline = body.auto_trigger_pipeline;
        autoDirty = false;
        lrcDraftOverride = null;
        scalarDraft = {};
        formInit = false;
        if (window.__cpFormEditToken !== formEditToken) return;
        summary(); render();
        $('c-msg').innerHTML = `<span class="s-ok">${esc(cw('saved', 'saved'))}</span> <span class="muted small">${esc(cw('persistedTo', 'persisted to'))} <code>${esc((c.persisted_path || 'omniroute.toml'))}</code></span>`;
        if (prim) prim.announce(cw('saved', 'saved'));
      } catch (e) {
        if (window.__cpFormEditToken !== formEditToken) return;
        const detail = String((e && e.message) || '').slice(0, 240);
        $('c-msg').innerHTML = `<span class="s-err">${esc(cw('saveFailed', 'save failed'))}${detail ? ' — ' + esc(detail) : ''}</span>`;
        notify(cw('saveFailed', 'save failed'), false);
      } finally {
        saving = false;
        frozen.forEach((el) => { if (el.isConnected) el.disabled = false; });
      }
    });

    await load();
  },
};


// ── Storage: import / export / backup ──
//
// Mirrors upstream's Storage tab (export, import with dry-run + confirm, saved
// snapshots, maintenance) using the /v1/backup surface. Deliberately built here
// rather than in Settings: the document set (7 JSON files, 0600, $DATA_DIR/
// backups) is a data-safety concern, and restoring it rewrites live state, so it
// wants to sit where a change is a visible, scoped action rather than buried
// among rate limits and theme picks.
PAGES.storage = {
  title: 'Settings · Storage',
  body: () => {
    const sw = (k, fb) => T('settings.' + k) || fb;
    const cw = (k, fb) => T('common.' + k) || fb;
    return `
    <div class="st-page">
    <div class="section-title">
      <h2 style="margin:0">${esc(T('sidebar.settingsStorage') || sw('storageTitle', 'Settings · Storage'))}</h2>
      <span class="muted small" id="st2-summary-line" role="status" aria-live="polite">—</span>
    </div>
    <p class="muted small st-intro">${esc(sw('storageIntro', 'Back up or restore. Secrets are left out unless you include them.'))}</p>
    <div class="st-toolbar" role="toolbar" aria-label="${esc(sw('backupActions', 'Backup actions'))}">
      <button type="button" class="ui-btn ghost" id="st2-snap-refresh" aria-label="${esc(sw('refreshSnapshots', 'Refresh snapshots'))}"><span class="material-symbols-outlined" aria-hidden="true">refresh</span> ${esc(sw('refresh', 'Refresh'))}</button>
      <button type="button" class="ui-btn primary" id="st2-snap-create"><span class="material-symbols-outlined" aria-hidden="true">backup</span> ${esc(sw('snapshotNow', 'Snapshot now'))}</button>
    </div>

    <div id="st2-status"></div>
    <div id="st2-result" aria-live="polite"></div>

    <section class="ui-card st-card" aria-labelledby="st2-export-h">
      <div class="ui-card-head"><h2 id="st2-export-h">${esc(sw('exportBackup', 'Export'))}</h2></div>
      <div class="ui-card-body">
        <p class="muted small st-note">Choose what to include. Restoring only rewrites the selected items.</p>
        <div class="st-export-groups">
          <fieldset class="st-export-group"><legend>Configuration</legend>
            <label class="st-export-doc"><input type="checkbox" data-export-doc="settings.json" data-secret="1" checked><span><b>Gateway settings</b><small>settings.json · contains secrets</small></span></label>
            <label class="st-export-doc"><input type="checkbox" data-export-doc="secret-redaction.json" checked><span><b>Secret redaction</b><small>secret-redaction.json · config and counters only, no vault</small></span></label>
            <label class="st-export-doc"><input type="checkbox" data-export-doc="custom-system-prompt.txt" checked><span><b>Custom system prompt</b><small>custom-system-prompt.txt · exactly as written</small></span></label>
            <label class="st-export-doc"><input type="checkbox" data-export-doc="model-aliases.json" checked><span><b>Model aliases</b><small>model-aliases.json</small></span></label>
            <label class="st-export-doc"><input type="checkbox" data-export-doc="model-capability-overrides.json" checked><span><b>Capability overrides</b><small>model-capability-overrides.json</small></span></label>
          </fieldset>
          <fieldset class="st-export-group"><legend>Routing &amp; quota</legend>
            <label class="st-export-doc"><input type="checkbox" data-export-doc="combos.json" checked><span><b>Combos</b><small>combos.json</small></span></label>
            <label class="st-export-doc"><input type="checkbox" data-export-doc="quotas.json" checked><span><b>Quota overrides</b><small>quotas.json</small></span></label>
            <label class="st-export-doc"><input type="checkbox" data-export-doc="quota-limits.json" checked><span><b>Quota limits</b><small>quota-limits.json</small></span></label>
            <label class="st-export-doc"><input type="checkbox" data-export-doc="free-catalog-local.json" checked><span><b>Free catalog local data</b><small>free-catalog-local.json</small></span></label>
            <label class="st-export-doc"><input type="checkbox" data-export-doc="free-catalog-onboarding.json" checked><span><b>Free catalog onboarding</b><small>free-catalog-onboarding.json</small></span></label>
          </fieldset>
          <fieldset class="st-export-group"><legend>Providers &amp; proxies</legend>
            <label class="st-export-doc"><input type="checkbox" data-export-doc="provider-connections.json" data-secret="1" checked><span><b>Provider accounts</b><small>provider-connections.json · contains secrets</small></span></label>
            <label class="st-export-doc"><input type="checkbox" data-export-doc="provider-connection-extras.json" data-secret="1" checked><span><b>Connection extras</b><small>provider-connection-extras.json · contains secrets</small></span></label>
            <label class="st-export-doc"><input type="checkbox" data-export-doc="proxies.json" data-secret="1" checked><span><b>Proxies</b><small>proxies.json · contains secrets</small></span></label>
            <label class="st-export-doc"><input type="checkbox" data-export-doc="provider-prefixes.json" checked><span><b>Provider prefixes</b><small>provider-prefixes.json</small></span></label>
          </fieldset>
          <fieldset class="st-export-group"><legend>Access</legend>
            <label class="st-export-doc"><input type="checkbox" data-export-doc="api-keys.json" data-secret="1" checked><span><b>API keys</b><small>api-keys.json · contains secrets</small></span></label>
            <label class="st-export-doc"><input type="checkbox" data-export-doc="dashboard-auth.json" data-secret="1" checked><span><b>Dashboard password</b><small>dashboard-auth.json · contains secrets</small></span></label>
            <label class="st-export-doc"><input type="checkbox" data-export-doc="history.db" data-secret="1" checked><span><b>Usage &amp; audit history</b><small>history.db · contains requester names and client IPs</small></span></label>
          </fieldset>
        </div>
        <label class="st-check st-include-secrets" for="st2-include-secrets">
          <input type="checkbox" id="st2-include-secrets">
          <span><b>Include secrets</b><small>Off leaves secret items out. On includes them as stored.</small></span>
        </label>
        <div class="st-actions">
          <button type="button" class="ui-btn ghost" id="st2-export-all">Select all</button>
          <button type="button" class="ui-btn ghost" id="st2-export-none">Clear</button>
          <span class="muted small" id="st2-export-summary" role="status" aria-live="polite"></span>
          <button type="button" class="ui-btn primary" id="st2-dl-filtered"><span class="material-symbols-outlined" aria-hidden="true">download</span> Download selected</button>
        </div>
      </div>
    </section>

    <section class="ui-card st-card" aria-labelledby="st2-import-h">
      <div class="ui-card-head"><h2 id="st2-import-h">${esc(sw('importBackup', 'Restore from file'))}</h2></div>
      <div class="ui-card-body">
        <div class="ui-field">
          <label for="st2-file">${esc(sw('backupFile', 'Backup file'))}</label>
          <input type="file" id="st2-file" class="st-file" accept=".json,.sqlite,.db,application/json,application/octet-stream" aria-describedby="st2-import-note">
          <span class="ui-help" id="st2-import-note">${esc(sw('importNote', 'JSON backup or TypeScript storage.sqlite. Nothing is written until you confirm.'))}</span>
        </div>
        <div id="st2-summary" class="small st-summary" aria-live="polite"></div>
        <div id="st2-actions" class="st-actions" hidden>
          <button type="button" class="ui-btn ghost" id="st2-dry">${esc(sw('importDryRun', 'Preview (dry run)'))}</button>
          <button type="button" class="ui-btn danger" id="st2-apply">${esc(sw('importConfirm', 'Restore now'))}</button>
          <button type="button" class="ui-btn ghost" id="st2-cancel">${esc(cw('cancel', 'Cancel'))}</button>
        </div>
        <div id="st2-sqlite-options" hidden>
          <p class="muted small st-note">TypeScript database detected. Preview lets you untick any part.</p>
          <div class="st-sqlite-grid">
          <div class="ui-field">
            <label for="st2-sqlite-key">Storage encryption key <span class="muted">(if credentials are encrypted)</span></label>
            <input type="password" id="st2-sqlite-key" autocomplete="off" spellcheck="false" placeholder="STORAGE_ENCRYPTION_KEY value" aria-describedby="st2-sqlite-key-note">
            <span class="ui-help" id="st2-sqlite-key-note">Sent in a header for this import only, never stored. Leave empty if preview says it is not needed.</span>
          </div>
          <div class="ui-field">
            <label for="st2-sqlite-env">…or pick server.env / .env <span class="muted">(optional)</span></label>
            <input type="file" id="st2-sqlite-env" class="st-file" accept=".env,text/plain" aria-describedby="st2-sqlite-env-note">
            <span class="ui-help" id="st2-sqlite-env-note">The gateway reads <code>STORAGE_ENCRYPTION_KEY</code> out of it and does not store the file.</span>
          </div>
        </div>
        <fieldset class="st-export-group st-sqlite-mode">
          <legend>How to combine with what is already here</legend>
          <label class="st-export-doc"><input type="radio" name="st2-sqlite-mode" value="merge" checked><span><b>Merge</b><small>Imported items are added or updated. Anything not in the file stays.</small></span></label>
          <label class="st-export-doc"><input type="radio" name="st2-sqlite-mode" value="replace"><span><b>Replace</b><small>Imported items replace the current ones. Extras are removed.</small></span></label>
        </fieldset>
        <label class="st-check st-include-secrets" id="st2-sqlite-without-wrap" for="st2-sqlite-without" hidden>
          <input type="checkbox" id="st2-sqlite-without">
          <span><b>Import without credentials</b><small>Encrypted credentials that cannot be decrypted will be left behind. Accounts may arrive without usable keys and need keys re-entered.</small></span>
        </label>
        <div id="st2-upload-progress" hidden><progress id="st2-upload-bar" max="100" value="0" style="width:100%"></progress><span class="muted small" id="st2-upload-label" role="status" aria-live="polite"></span></div>
        <div class="st-actions">
          <button type="button" class="ui-btn ghost" id="st2-sqlite-preview" disabled>Preview</button>
          <button type="button" class="ui-btn danger" id="st2-sqlite-apply" disabled>Restore now</button>
          <button type="button" class="ui-btn ghost" id="st2-sqlite-cancel">${esc(cw('cancel', 'Cancel'))}</button>
          <span class="muted small" id="st2-sqlite-hint" role="status" aria-live="polite"></span>
        </div>
        </div>
        <div id="st2-sqlite-result" aria-live="polite"></div>
        <div id="st2-restart" class="ui-error st-restart" role="alert" hidden>${esc(sw('restartRequired', 'Restore applied. Restart the service for running connections to pick up the new configuration.'))}</div>
      </div>
    </section>


    <section class="ui-card st-card" aria-labelledby="st2-snapshots-h">
      <div class="ui-card-head"><h2 id="st2-snapshots-h">${esc(sw('snapshots', 'Saved snapshots'))}</h2></div>
      <div class="ui-card-body">
        <p class="muted small st-note">${esc(sw('snapshotsNote', 'Snapshots are kept on this gateway. A full-mode snapshot carries secrets as stored, so restoring one can recover credentials; a redacted one carries placeholders instead. This list does not report whether history is inside a snapshot — preview one to see what it would write. Treat a downloaded full snapshot like a secrets file.'))}</p>
        <div id="st2-snap-list"></div>
        <p class="muted small st-note st-keep">${esc(sw('snapshotKeepNote', 'Older snapshots are deleted past the keep limit.'))}</p>
      </div>
    </section>

    <section class="ui-card st-card" aria-labelledby="st2-maintenance-h">
      <div class="ui-card-head"><h2 id="st2-maintenance-h">${esc(sw('maintenance', 'Maintenance'))}</h2></div>
      <div class="ui-card-body">
        <label class="st-check" for="st2-allow-redacted"><input type="checkbox" id="st2-allow-redacted" aria-describedby="st2-maintenance-note"> ${esc(sw('allowRedacted', 'Allow restoring redacted backups'))}</label>
        <p class="muted small st-note" id="st2-maintenance-note">${esc(sw('maintenanceNote', 'Only enable this to restore a redacted backup. Placeholder secrets are disabled or cleared on restore, and the dashboard password stays locked until reset.'))}</p>
        <div class="st-actions"><button type="button" class="ui-btn danger" id="st2-quit">${esc(sw('stop', 'Stop service'))}</button></div>
      </div>
    </section>
    <div id="st2-msg" class="small st-msg" aria-live="polite"></div>
    </div>`;
  },
  after: async () => {
    const sw = (k, fb) => T('settings.' + k) || fb;
    const cw = (k, fb) => T('common.' + k) || fb;
    // Shared primitives (ui/boot.js), with legacy fallbacks for a cached
    // shell that predates them — same pattern as the limits page.
    const prim = window.uiPrimitives || {};
    const say = (msg, ok) => (prim.toast ? prim.toast(msg, ok !== false) : toast(msg, ok !== false));
    const loadingHTML = (label) => (prim.stateLoading ? prim.stateLoading(label) : '<div class="na-note">loading…</div>');
    const emptyHTML = (icon, text) => (prim.stateEmpty ? prim.stateEmpty(icon, text) : '<div class="na-note">' + esc(text) + '</div>');
    const errorHTML = (text, act) => (prim.stateError ? prim.stateError(text, 'data-act="' + act + '"') : '<div class="na-note">' + esc(text) + '</div>');
    const fmtBytes = (b) => {
      const n = Number(b);
      if (!Number.isFinite(n) || n <= 0) return '0 B';
      if (n < 1024) return n + ' B';
      if (n < 1048576) return (n / 1024).toFixed(1) + ' KB';
      if (n < 1073741824) return (n / 1048576).toFixed(2) + ' MB';
      return (n / 1073741824).toFixed(2) + ' GB';
    };
    const fmtWhen = (ms) => {
      const n = Number(ms);
      if (!Number.isFinite(n) || n <= 0) return '—';
      const s = new Date(n).toLocaleString();
      const age = Date.now() - n;
      if (age < 60000) return s + ' (just now)';
      if (age < 86400000) return s + ` (${Math.round(age / 60000)}m ago)`;
      return s + ` (${Math.round(age / 86400000)}d ago)`;
    };

    // Confirm through the shared modal primitive; never a native popup.
    const confirmAction = (title, text, actionLabel) => new Promise((resolve) => {
      if (!prim.openModal) { resolve(false); return; }
      let settled = false;
      const done = (v) => { if (!settled) { settled = true; resolve(v); } };
      prim.openModal({
        title,
        body: `<p class="st-confirm-text">${esc(text)}</p>`,
        foot: `<button type="button" class="ui-btn ghost" data-confirm="cancel">${esc(cw('cancel', 'Cancel'))}</button>
               <button type="button" class="ui-btn danger" data-confirm="ok">${esc(actionLabel)}</button>`,
        initialFocus: '[data-confirm="cancel"]',
        onClose: () => done(false),
        mount: (root) => {
          root.querySelector('[data-confirm="cancel"]').addEventListener('click', () => prim.closeDialog());
          root.querySelector('[data-confirm="ok"]').addEventListener('click', () => { done(true); prim.closeDialog(); });
        },
      });
    });

    // `allow_redacted` is a UI-only preference for this page: it gates the
    // restore call, not the endpoint. A redacted restore over live secrets is
    // the one destructive accident here, so the checkbox must be explicit.
    let allowRedacted = false;
    const setAllowRedacted = (v) => {
      allowRedacted = !!v;
      $('st2-allow-redacted').checked = allowRedacted;
    };
    setAllowRedacted(false);
    $('st2-allow-redacted').addEventListener('change', () => setAllowRedacted($('st2-allow-redacted').checked));

    const msg = (kind, text) => {
      const el = $('st2-msg');
      if (el) el.innerHTML = `<span class="${kind === 'ok' ? 's-ok' : 's-err'}">${esc(text)}</span>`;
      say(text, kind === 'ok');
    };

    const authHeader = () => ({}); // cookie-only auth

    // fetch() variant that keeps the server's error detail ({error:{message}})
    // instead of collapsing every failure to a bare "HTTP n".
    const fetchChecked = async (url, opts = {}) => {
      const r = await fetch(url, opts);
      if (!r.ok) {
        let j = null;
        try { j = await r.clone().json(); } catch { /* non-JSON error body */ }
        throw new Error(errorDetailFrom(j, r.status));
      }
      return r;
    };

    // Restore/dry-run truth from backup_admin: a real restore returns
    // {ok, restart_required, report:{written[], skipped_absent[], unchanged[]}};
    // a dry run returns {dry_run, would_restore|mode, format_version?,
    // created_at_ms, documents} (upload) or {dry_run, id, mode, ...} (saved).
    // Either may also carry complete/history_included/omissions/warnings/
    // pre_restore_snapshot_id (top level or inside report). Render
    // whichever arrived — never invent fields the payload lacks.
    const docNames = (v) => arr(v).map((x) => String(x)).filter(Boolean);
    // Completeness truth, when the gateway sends it: complete /
    // history_included / omissions / warnings / pre_restore_snapshot_id
    // may ride on inspect, preview, restore, export or snapshot-create
    // payloads, and are shown verbatim-in-substance when present. Absent
    // fields stay absent — mode alone never proves completeness or
    // history (the snapshot list carries only mode/redacted/documents),
    // so nothing here invents them.
    const namedFacts = (v) => arr(v).map((x) => {
      if (typeof x === 'string') return x;
      const o = obj(x);
      return [o.name || o.document || o.item || o.kind || o.message, o.reason]
        .filter(Boolean).join(' \u2014 ');
    }).filter(Boolean);
    const backupTruth = (src) => {
      const o = obj(src);
      const facts = [];
      if (o.complete === true) facts.push('complete');
      else if (o.complete === false) facts.push('incomplete');
      if (o.history_included === true) facts.push('history included');
      else if (o.history_included === false) facts.push('history not included');
      const omissions = namedFacts(o.omissions);
      if (omissions.length) facts.push('omitted: ' + omissions.join(', '));
      const warnings = namedFacts(o.warnings);
      if (warnings.length) facts.push('warnings: ' + warnings.join('; '));
      if (o.pre_restore_snapshot_id) {
        facts.push('pre-restore snapshot ' + o.pre_restore_snapshot_id + ' (restore it to undo)');
      }
      return facts;
    };
    const backupTruthHTML = (src) => {
      const facts = backupTruth(src);
      return facts.length ? `<p class="small st-note">${esc(facts.join(' \u00b7 '))}</p>` : '';
    };
    const reportSummary = (j) => {
      const rep = obj(obj(j).report);
      return `${docNames(rep.written).length} written · ${docNames(rep.skipped_absent).length} skipped (absent) · ${docNames(rep.unchanged).length} unchanged`;
    };
    const showBackupResult = (title, j, dry) => {
      const box = $('st2-result');
      if (!box) return;
      const o = obj(j);
      let rows = '';
      if (dry || o.dry_run) {
        const mode = o.would_restore || o.mode;
        const facts = [
          mode ? `${sw('importSummaryMode', 'mode')}: ${mode}` : '',
          o.format_version != null ? `format v${o.format_version}` : '',
          o.created_at_ms ? `${sw('when', 'when')}: ${fmtWhen(o.created_at_ms)}` : '',
          o.documents != null ? `${o.documents} ${cw('items', 'items')}` : '',
          ...backupTruth(o),
        ].filter(Boolean);
        const wouldWrite = docNames(o.would_write);
        rows = `<p class="muted small st-note">${esc(sw('dryRunNote', 'Preview only \u2014 nothing was written.'))}</p>`
          + (facts.length ? `<p class="small">${esc(facts.join(' \u00b7 '))}</p>` : '')
          + (wouldWrite.length ? `<div class="small"><b>Would write (${wouldWrite.length})</b><ul class="small st-doc-list">${wouldWrite.map((n) => `<li>${esc(n)}</li>`).join('')}</ul></div>` : '')
          + (o.history_db_pending_restart ? '<p class="muted small st-note">History database would replace the current one on restart.</p>' : '');
      } else {
        const rep = obj(o.report);
        const group = (label, names) => `
          <div class="small"><b>${esc(label)} (${names.length})</b>${names.length
            ? `<ul class="small st-doc-list">${names.map((n) => `<li>${esc(n)}</li>`).join('')}</ul>`
            : ` <span class="muted">—</span>`}</div>`;
        rows = group(sw('restoreWritten', 'written'), docNames(rep.written))
          + group(sw('restoreSkippedAbsent', 'skipped (absent in backup)'), docNames(rep.skipped_absent))
          + group(sw('restoreUnchanged', 'unchanged'), docNames(rep.unchanged))
          + backupTruthHTML({ ...rep, ...o })
          + (o.restart_required ? `<p class="muted small st-note">${esc(sw('restartRequired', 'Restore applied. Restart the service for running connections to pick up the new configuration.'))}</p>` : '');
      }
      box.innerHTML = `<section class="ui-card st-card" aria-label="${esc(title)}">
        <div class="ui-card-head"><h2>${esc(title)}</h2></div>
        <div class="ui-card-body">${rows}</div></section>`;
    };

    // ── snapshot list ──
    const loadSnapshots = async () => {
      const box = $('st2-snap-list');
      box.innerHTML = loadingHTML(sw('storageLoading', 'loading…'));
      try {
        const v = await apiDetailed('/v1/backup');
        const snaps = arr(obj(v).snapshots).map(obj);
        if (!snaps.length) {
          box.innerHTML = emptyHTML('backup', sw('noSnapshots', 'no snapshots yet'));
          return;
        }
        const rows = snaps.map((s) => {
          const when = fmtWhen(s.created_at_ms);
          const label = s.id || when;
          const truth = backupTruth(s);
          return `
          <tr data-snap="${esc(s.id)}" data-label="${esc(label)}" data-mode="${esc(s.mode)}" data-redacted="${s.redacted ? '1' : '0'}" data-history="${s.history_included === true ? '1' : s.history_included === false ? '0' : ''}">
            <th scope="row"><b>${esc(when)}</b></th>
            <td>${window.ui && window.ui.badge ? window.ui.badge(s.mode, s.mode === 'redacted' ? 'warn' : '') : `<span class="ui-chip${s.mode === 'redacted' ? ' warn' : ''}">${esc(s.mode)}</span>`}${truth.length ? `<div class="muted small">${esc(truth.join(' \u00b7 '))}</div>` : ''}</td>
            <td class="num">${esc(s.documents)} items</td>
            <td class="num">${esc(fmtBytes(s.bytes))}</td>
            <td><span class="muted small">${esc(s.app_version)}</span></td>
            <td><div class="st-row-actions">
              <button type="button" class="ui-btn ghost" data-act="restore" aria-label="${esc(sw('restore', 'Restore'))} ${esc(label)}">${esc(sw('restore', 'Restore'))}</button>
              <button type="button" class="ui-btn ghost" data-act="restore-dry" aria-label="${esc(sw('dryRun', 'Preview'))} ${esc(label)}">${esc(sw('dryRun', 'Preview'))}</button>
              <button type="button" class="ui-btn ghost" data-act="download" aria-label="${esc(sw('download', 'Download'))} ${esc(label)}">${esc(sw('download', 'Download'))}</button>
              <button type="button" class="ui-btn danger" data-act="delete" aria-label="${esc(cw('delete', 'Delete'))} ${esc(label)}">${esc(cw('delete', 'Delete'))}</button>
            </div></td>
          </tr>`;
        });
        box.innerHTML = `<div class="ui-table-wrap" tabindex="0" role="region" aria-label="${esc(sw('snapshotsTable', 'Saved snapshots table, scrollable'))}">
          <table class="ui-tbl st-table"><caption class="sr-only">${esc(sw('snapshots', 'Saved snapshots'))}</caption>
          <thead><tr><th scope="col">${esc(sw('when', 'when'))}</th><th scope="col">${esc(sw('mode', 'mode'))}</th>
          <th scope="col" class="num">${esc(sw('items', 'items'))}</th><th scope="col" class="num">${esc(sw('size', 'size'))}</th><th scope="col">${esc(sw('version', 'version'))}</th><th scope="col"><span class="sr-only">${esc(sw('actions', 'actions'))}</span></th></tr></thead>
          <tbody>${rows.join('')}</tbody></table></div>`;
        box.querySelectorAll('tr[data-snap]').forEach((tr) => {
          const id = tr.dataset.snap;
          tr.querySelectorAll('button[data-act]').forEach((b) =>
            b.addEventListener('click', async () => {
              const act = b.dataset.act;
              const allBtns = [...box.querySelectorAll('button[data-act]')];
              allBtns.forEach((x) => { x.disabled = true; });
              try {
                if (act === 'delete') {
                  if (!(await confirmAction(cw('delete', 'Delete'), `Delete snapshot ${tr.dataset.label || id}? This cannot be undone.`, cw('delete', 'Delete')))) return;
                  b.disabled = true;
                  await fetchChecked('/v1/backup/' + encodeURIComponent(id), { method: 'DELETE', headers: authHeader() });
                  msg('ok', sw('snapshotDeleted', 'snapshot deleted'));
                  await loadSnapshots();
                  await loadStatus();
                  return;
                }
                // Only a redacted snapshot needs the opt-in; a full one
                // restores without it (the server refuses redacted
                // restores unless allow_redacted=1 is sent).
                if (act === 'restore' && tr.dataset.redacted === '1' && !allowRedacted) {
                  msg('err', sw('allowRedactedNeeded', 'tick "allow restoring redacted backups" to restore a redacted file'));
                  return;
                }
                const historyClaim = tr.dataset.history === '1' ? ', history included'
                  : tr.dataset.history === '0' ? ', history not included'
                  : ', whether history is inside is not reported in this list';
                if (act === 'restore' && !(await confirmAction(sw('restore', 'Restore'),
                  `Restore snapshot ${tr.dataset.label || id} (${tr.dataset.mode || 'full'}${tr.dataset.redacted === '1' ? ', redacted \u2014 placeholder secrets are disabled/cleared, password locked until reset' : ', full mode: secrets as stored'}${historyClaim})? This rewrites current state, including the dashboard password and API keys if they are in the snapshot.`,
                  sw('restore', 'Restore')))) return;
                b.disabled = true;
                if (act === 'download') {
                  if (tr.dataset.redacted !== '1' && !(await confirmAction(sw('download', 'Download'),
                    `Snapshot ${tr.dataset.label || id} is full mode, so it contains live secrets as stored${tr.dataset.history === '1' ? ' and history' : tr.dataset.history === '0' ? '; history is not included' : '; whether history is inside is not reported in this list'}. Download it only to a place you trust.`,
                    sw('download', 'Download')))) return;
                  const r = await fetchChecked('/v1/backup/' + encodeURIComponent(id)
                    + (tr.dataset.redacted === '1' ? '?redacted=1' : '?full=1'), { headers: authHeader() });
                  const blob = await r.blob();
                  const a = document.createElement('a');
                  a.href = URL.createObjectURL(blob);
                  a.download = id;
                  a.click();
                  URL.revokeObjectURL(a.href);
                  b.disabled = false;
                  return;
                }
                const dry = act === 'restore-dry';
                const q = dry ? '?dry_run=1&allow_redacted=1' : (allowRedacted ? '?allow_redacted=1' : '');
                const r = await fetchChecked('/v1/backup/' + encodeURIComponent(id) + '/restore' + q, {
                  method: 'POST', headers: authHeader(),
                });
                const j = await r.json().catch(() => ({}));
                if (obj(j).restart_required) $('st2-restart').hidden = false;
                showBackupResult(dry ? sw('dryRunResult', 'Restore preview') : sw('restoreResult', 'Restore report'), j, dry);
                msg('ok', dry
                  ? `${sw('dryRunOk', 'preview — nothing was written')}${obj(j).documents != null ? ` · ${obj(j).documents} ${cw('items', 'items')}` : ''}${obj(j).mode ? ` · ${obj(j).mode}` : ''}`
                  : `${sw('restored', 'restored')} — ${reportSummary(j)}`);
                if (!dry) {
                  if (window.__backendUi) window.__backendUi.reload().catch(() => {});
                  await loadSnapshots();
                }
              } catch (err) {
                msg('err', String(err.message || err));
              } finally {
                allBtns.forEach((x) => { if (x.isConnected) x.disabled = false; });
              }
            })
          );
        });
      } catch (e) {
        box.innerHTML = errorHTML(String(e.message || e), 'retry-snapshots');
      }
    };
    $('st2-snap-list').addEventListener('click', (e) => {
      if (e.target.closest('[data-act="retry-snapshots"]')) loadSnapshots();
    });

    // ── status + export ──
    const loadStatus = async () => {
      const box = $('st2-status');
      box.innerHTML = loadingHTML(sw('storageLoading', 'loading…'));
      try {
        const v = await apiDetailed('/v1/backup');
        const s = arr(obj(v).snapshots).map(obj);
        const redacted = s.filter((x) => x.redacted || x.mode === 'redacted').length;
        $('st2-summary-line').textContent = `${s.length} ${sw('snapshots', 'Snapshots')} · ${fmtBytes(obj(v).total_bytes || 0)}${obj(v).format_version != null ? ` · format v${obj(v).format_version}` : ''}`;
        box.innerHTML = `
          <dl class="st-stats">
            <div class="st-stat"><dt>${esc(sw('snapshots', 'Snapshots'))}</dt><dd>${s.length}</dd></div>
            <div class="st-stat"><dt>${esc(sw('stored', 'Stored'))}</dt><dd>${fmtBytes(obj(v).total_bytes || 0)}</dd></div>
            <div class="st-stat"><dt>${esc(sw('snapshotModes', 'full / redacted'))}</dt><dd>${s.length - redacted} / ${redacted}</dd></div>
            <div class="st-stat"><dt>${esc(sw('dataDir', 'data dir'))}</dt><dd class="st-stat-path">on this gateway (path hidden)</dd></div>
            <div class="st-stat"><dt>${esc(sw('formatVersion', 'format'))}</dt><dd>v${esc(obj(v).format_version)}</dd></div>
          </dl>`;
      } catch (e) {
        $('st2-summary-line').textContent = sw('unavailable', 'unavailable');
        box.innerHTML = errorHTML(String(e.message || e), 'retry-status');
      }
    };
    $('st2-status').addEventListener('click', (e) => {
      if (e.target.closest('[data-act="retry-status"]')) loadStatus();
    });

    // Filtered export, filtered on the gateway: `documents=` means an
    // unselected secret-bearing document (or the history snapshot) is
    // never transferred to the browser to be dropped here. When
    // secrets are off, secret-bearing documents are excluded entirely
    // rather than saved with masked placeholders, and the export runs
    // redacted so no secret value reaches the browser at all.
    const exportDocs = [...document.querySelectorAll('[data-export-doc]')];
    const includeSecrets = $('st2-include-secrets');
    const exportButton = $('st2-dl-filtered');
    const effectiveExportDocs = () => exportDocs.filter((box) =>
      box.checked && (includeSecrets.checked || box.dataset.secret !== '1'));
    const updateExportSummary = () => {
      const effective = effectiveExportDocs();
      const excludedSecrets = exportDocs.filter((box) =>
        box.checked && box.dataset.secret === '1' && !includeSecrets.checked).length;
      $('st2-export-summary').textContent = effective.length
        ? `${effective.length} item${effective.length === 1 ? '' : 's'} selected for download`
          + (excludedSecrets ? ` · ${excludedSecrets} secret-bearing left out` : '')
        : 'Choose at least one item that can be included.';
      exportDocs.forEach((box) => {
        const excluded = box.checked && box.dataset.secret === '1' && !includeSecrets.checked;
        const label = box.closest('label');
        if (label) {
          label.style.opacity = excluded ? '0.55' : '';
          label.style.textDecoration = excluded ? 'line-through' : '';
          label.title = excluded ? 'Left out while Include secrets is off' : '';
        }
      });
      exportButton.disabled = !effective.length;
      exportButton.classList.toggle('danger', includeSecrets.checked
        && effective.some((box) => box.dataset.secret === '1'));
      exportButton.classList.toggle('primary', !(includeSecrets.checked
        && effective.some((box) => box.dataset.secret === '1')));
    };
    exportDocs.forEach((box) => box.addEventListener('change', updateExportSummary));
    includeSecrets.addEventListener('change', updateExportSummary);
    $('st2-export-all').addEventListener('click', () => {
      exportDocs.forEach((box) => { box.checked = true; });
      updateExportSummary();
    });
    $('st2-export-none').addEventListener('click', () => {
      exportDocs.forEach((box) => { box.checked = false; });
      updateExportSummary();
    });
    updateExportSummary();

    exportButton.addEventListener('click', async () => {
      const effective = effectiveExportDocs();
      if (!effective.length) return;
      const secretDocs = effective.filter((box) => box.dataset.secret === '1');
      if (secretDocs.length && !(await confirmAction(
        'Download with secrets',
        `This file will contain real secrets from ${secretDocs.length} selected item${secretDocs.length === 1 ? '' : 's'}. Store it accordingly?`,
        sw('download', 'Download')))) return;
      exportButton.disabled = true;
      try {
        const wanted = new Set(effective.map((box) => box.dataset.exportDoc));
        const url = '/v1/backup/export?documents='
          + encodeURIComponent([...wanted].join(','))
          + (secretDocs.length ? '&full=1' : '&redacted=1');
        const r = await fetchChecked(url, { headers: authHeader() });
        const backup = await r.json();
        if (!backup || !Array.isArray(backup.files)) throw new Error('Export returned an unexpected shape.');
        // Verify the gateway honoured the selection exactly: every
        // wanted document present, nothing extra, history only when
        // ticked. Mode stays as the gateway labelled it — a
        // secrets-off export is redacted, not relabelled full.
        // present:false placeholders and history_db:null mean the item
        // does not exist on the gateway yet — they are not in the file
        // in any usable form, so they count as missing, never as got.
        const got = new Set(backup.files.filter((file) => file.present).map((file) => file.name));
        if (backup.history_db) got.add('history.db');
        const missing = [...wanted].filter((name) => !got.has(name));
        const extra = [...got].filter((name) => !wanted.has(name));
        if (extra.length) throw new Error('Export contained unselected documents: ' + extra.join(', '));
        const blob = new Blob([JSON.stringify(backup, null, 2)], { type: 'application/json' });
        const a = document.createElement('a');
        a.href = URL.createObjectURL(blob);
        a.download = secretDocs.length
          ? 'omniroute-backup-selected-with-secrets.json'
          : 'omniroute-backup-selected.json';
        a.click();
        URL.revokeObjectURL(a.href);
        const truth = backupTruth(backup);
        if (missing.length) {
          msg('err', `Export downloaded, but ${missing.length} selected item${missing.length === 1 ? ' is' : 's are'} not on the gateway yet and not in the file: ${missing.join(', ')}`
            + (truth.length ? ' \u00b7 ' + truth.join(' \u00b7 ') : ''));
        } else if (backup.complete === false) {
          msg('err', 'Export downloaded, but the gateway reports it incomplete'
            + (truth.length ? ' \u2014 ' + truth.join(' \u00b7 ') : ''));
        } else {
          msg('ok', sw('exportDownloaded', 'export downloaded')
            + (truth.length ? ' \u2014 ' + truth.join(' \u00b7 ') : ''));
        }
      } catch (err) {
        msg('err', String(err.message || err));
      } finally {
        updateExportSummary();
      }
    });

    // ── import / restore ──
    let pending = null; // { name, text, value }
    let pendingSqliteFile = null;
    // keepFile: a file was just picked — resetting the input would make the
    // native picker read "no file selected" while the summary below names
    // the file, and hiding the sqlite options would strand the flow with
    // no key field or Preview button. Only Cancel/apply clear everything.
    const clearRestore = (keepFile) => {
      pending = null;
      pendingSqliteFile = null;
      previewedRestoreKey = null;
      const s = $('st2-summary');
      const a = $('st2-actions');
      if (s) s.innerHTML = '';
      if (a) a.hidden = true;
      const r = $('st2-sqlite-result');
      if (r) r.innerHTML = '';
      if (!keepFile) {
        const f = $('st2-file');
        if (f) f.value = '';
        const so = $('st2-sqlite-options');
        if (so) so.hidden = true;
      }
    };

    // Secret-bearing documents: restoring one from a redacted backup
    // writes masked placeholders, so apply needs the explicit opt-in
    // only when one of these is ticked.
    const SECRET_DOCS = ['settings.json', 'provider-connections.json',
      'provider-connection-extras.json', 'api-keys.json',
      'dashboard-auth.json', 'proxies.json'];
    const selectedRestoreDocs = () => [...document.querySelectorAll('[data-restore-doc]:checked')]
      .map((box) => box.dataset.restoreDoc);
    // Restore now unlocks only for the exact selection that was
    // previewed; changing a tick re-locks it.
    let previewedRestoreKey = null;
    const restoreKey = () => pending
      ? pending.name + '|' + selectedRestoreDocs().slice().sort().join(',') : null;
    const syncRestoreGate = () => {
      const apply = $('st2-apply');
      if (!apply) return;
      const ready = !!pending && previewedRestoreKey !== null
        && previewedRestoreKey === restoreKey() && selectedRestoreDocs().length > 0;
      apply.disabled = !ready;
      apply.title = ready ? '' : 'Preview (dry run) this exact selection first';
    };
    $('st2-summary').addEventListener('change', (e) => {
      if (e.target && e.target.matches && e.target.matches('[data-restore-doc]')) syncRestoreGate();
    });
    const showSummary = (name, text, value) => {
      pending = { name, text, value, mode: '' };
      previewedRestoreKey = null;
      $('st2-restart').hidden = true;
      $('st2-actions').hidden = false;
      try {
        const j = JSON.parse(text);
        pending.mode = j.mode || '';
        const docs = arr(obj(j).documents).map(obj);
        const present = docs.filter((d) => d.present);
        const absent = docs.length - present.length;
        const facts = [
          fmtWhen(j.created_at_ms || 0),
          j.format_version ? 'format v' + j.format_version : '',
          j.app_version ? 'app ' + j.app_version : '',
          `${present.length} ${cw('items', 'items')}${absent ? ` (${absent} absent)` : ''}`,
          j.total_bytes != null ? fmtBytes(j.total_bytes) : '',
        ].filter(Boolean);
        $('st2-summary').innerHTML = `
          <div><b>${esc(name)}</b> <span class="muted small">${esc(facts.join(' · '))}</span></div>
          <div class="small muted st-summary-mode">
            ${esc(sw('importSummaryMode', 'mode'))}: <span class="ui-chip${j.mode === 'redacted' ? ' warn' : ''}">${esc(j.mode)}</span>${j.mode === 'redacted' ? ' — secret-bearing documents carry masked placeholders; untick them or allow redacted restores in Maintenance' : ''}
          </div>
          ${backupTruthHTML(j)}
          <fieldset class="st-export-group">
            <legend>What to restore — untick a document to leave it untouched</legend>
            ${docs.map((d) => d.present
              ? `<label class="st-export-doc"><input type="checkbox" data-restore-doc="${esc(d.name)}" checked><span><b>${esc(d.name)}</b><small>${esc(fmtBytes(d.bytes))}${SECRET_DOCS.includes(d.name) ? ' · contains secrets' : ''}</small></span></label>`
              : `<div class="small muted">${esc(d.name)} — absent in this backup</div>`).join('')}
            ${j.history_db_bytes != null ? `<label class="st-export-doc"><input type="checkbox" data-restore-doc="history.db" checked><span><b>history.db</b><small>${esc(fmtBytes(j.history_db_bytes))} · usage &amp; audit history, replaces on restart</small></span></label>` : ''}
          </fieldset>`;
      } catch {
        pending = null;
        $('st2-actions').hidden = true;
        $('st2-summary').innerHTML = `<span class="s-err" role="alert">${esc(name)} isn't a backup this gateway can read. Pick an OmniRoute JSON backup or a TypeScript storage.sqlite file. Nothing was written.</span>`;
      }
      syncRestoreGate();
    };

    let restoreGen = 0; // stale inspect responses must not overwrite a newer pick
    const onRestoreFile = async () => {
      const gen = ++restoreGen;
      const f = $('st2-file').files[0];
      if (!f) return;
      // A key/env picked for the previous file must not ride along
      // with a different database.
      const keyEl = $('st2-sqlite-key'); if (keyEl) keyEl.value = '';
      const envEl = $('st2-sqlite-env'); if (envEl) envEl.value = '';
      // Format detection mirrors the gateway: SQLite magic shows the
      // database options in this same card; anything else is a JSON backup.
      const head = new Uint8Array(await f.slice(0, 16).arrayBuffer());
      const isSqlite = new TextDecoder().decode(head) === 'SQLite format 3\0';
      clearRestore(true);
      $('st2-sqlite-options').hidden = !isSqlite;
      if (isSqlite) {
        pendingSqliteFile = f;
        $('st2-summary').innerHTML = `<b>${esc(f.name)}</b> <span class="muted small">${esc(fmtBytes(f.size))} · TypeScript database</span>`;
        sqlInvalidate();
        return;
      }
      if (f.size > 512 * 1024 * 1024) {
        $('st2-summary').innerHTML = `<span class="s-err">${esc(f.name)} is ${esc(fmtBytes(f.size))} and is not a SQLite database — JSON backups are limited to 512 MB. Check the file; a TypeScript storage.sqlite is detected automatically.</span>`;
        return;
      }
      const fileEl = $('st2-file');
      const showFileError = (detail) => {
        if (gen !== restoreGen) return;
        pending = null;
        $('st2-actions').hidden = true;
        $('st2-summary').innerHTML = `<span class="s-err" role="alert">${esc(detail)}</span>`;
        if (fileEl) {
          fileEl.setAttribute('aria-invalid', 'true');
          fileEl.setAttribute('aria-describedby', 'st2-import-note st2-summary');
        }
      };
      let text;
      try { text = await f.text(); } catch {
        showFileError(`Couldn't read “${f.name}”. Pick the backup file again. Nothing was written.`);
        return;
      }
      if (gen !== restoreGen) return;
      // Reject a corrupt/wrong file here, visibly, instead of silence:
      // the gateway inspect below still has the final say on format.
      let parsed = null;
      try { parsed = JSON.parse(text); } catch { /* handled below */ }
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
        showFileError(`“${f.name}” isn't a backup this gateway can read: it isn't valid JSON. Pick an OmniRoute JSON backup or a TypeScript storage.sqlite file. Nothing was written.`);
        return;
      }
      if (fileEl) fileEl.removeAttribute('aria-invalid');
      if ($('st2-result')) $('st2-result').innerHTML = '';
      $('st2-summary').innerHTML = loadingHTML(sw('inspecting', 'Inspecting backup file'));
      try {
        // Inspect writes nothing, so a redacted backup inspects
        // cleanly and the summary can warn per document; the apply
        // itself stays gated by the Maintenance opt-in.
        const r = await fetchChecked('/v1/backup/inspect?allow_redacted=1', {
          method: 'POST', headers: { ...authHeader(), 'content-type': 'application/json' }, body: text,
        });
        const j = await r.json();
        if (gen !== restoreGen) return;
        showSummary(f.name, JSON.stringify(j), text);
      } catch (e) {
        showFileError(`Couldn't use “${f.name}” as a backup: ${plainErrorText(e && e.message) || 'the gateway rejected it.'} Nothing was written.`);
      }
    };
    // Any unexpected throw in the pick handler must still land as a
    // visible, named error — silence on this surface reads as success.
    $('st2-file').addEventListener('change', () => {
      onRestoreFile().catch(() => {
        const f = $('st2-file').files[0];
        pending = null;
        $('st2-actions').hidden = true;
        $('st2-summary').innerHTML = `<span class="s-err" role="alert">${f ? esc(f.name) + ' ' : ''}couldn't be read as a backup. Pick an OmniRoute JSON backup or a TypeScript storage.sqlite file. Nothing was written.</span>`;
        $('st2-file').setAttribute('aria-invalid', 'true');
      });
    });

    const doRestore = async (dry, btn) => {
      if (!pending) return;
      const docs = selectedRestoreDocs();
      if (!docs.length) {
        msg('err', 'Tick at least one document to restore.');
        return;
      }
      // Capture the exact file+selection at dispatch. The gate key
      // used to be recomputed at completion, so changing ticks (or
      // picking another file) while a preview was in flight unlocked
      // Restore for a selection that was never previewed. Freeze the
      // inputs for the duration as well.
      const pendingRef = pending;
      const dispatchedKey = restoreKey();
      const frozen = [$('st2-file'), $('st2-dry'), $('st2-apply'), $('st2-cancel'),
        ...document.querySelectorAll('[data-restore-doc]')].filter(Boolean);
      frozen.forEach((el) => { el.disabled = true; });
      try {
        // Preview writes nothing, so it may preview a redacted
        // selection; apply sends the operator's actual opt-in.
        const r = await fetchChecked('/v1/backup/restore?dry_run=' + (dry ? '1' : '0')
          + '&allow_redacted=' + (dry || allowRedacted ? '1' : '0')
          + '&documents=' + encodeURIComponent(docs.join(',')), {
          method: 'POST', headers: { ...authHeader(), 'content-type': 'application/json' }, body: pendingRef.value,
        });
        const j = await r.json().catch(() => ({}));
        showBackupResult(dry ? sw('dryRunResult', 'Restore preview') : sw('restoreResult', 'Restore report'), j, dry);
        if (dry) {
          // Unlock only the selection that was actually previewed,
          // and only if it is still the current one.
          previewedRestoreKey = pending === pendingRef && restoreKey() === dispatchedKey
            ? dispatchedKey : null;
          syncRestoreGate();
          msg('ok', `${sw('dryRunOk', 'preview — nothing was written')}${obj(j).documents != null ? ` · ${obj(j).documents} ${cw('items', 'items')}` : ''}${obj(j).would_restore ? ` · ${obj(j).would_restore}` : ''}`);
          return;
        }
        $('st2-restart').hidden = false;
        $('st2-actions').hidden = true;
        // A file picked while apply ran is not the file that was
        // restored; only clear when it is still the same pick.
        if (pending === pendingRef) clearRestore();
        // Restored settings.json may carry different dashboard prefs.
        if (window.__backendUi) window.__backendUi.reload().catch(() => {});
        msg('ok', `${sw('restored', 'restored — restart to apply')} · ${reportSummary(j)}`);
        await loadSnapshots();
        await loadStatus();
      } catch (e) {
        msg('err', String(e.message || e));
      } finally {
        frozen.forEach((el) => { if (el.isConnected) el.disabled = false; });
        syncRestoreGate();
      }
    };
    $('st2-dry').addEventListener('click', (e) => doRestore(true, e.currentTarget));
    $('st2-apply').addEventListener('click', async (e) => {
      if (!pending) return;
      const docs = selectedRestoreDocs();
      if (!docs.length) { msg('err', 'Tick at least one document to restore.'); return; }
      if (previewedRestoreKey !== restoreKey()) {
        msg('err', 'Preview (dry run) this exact selection first, then Restore now unlocks.');
        syncRestoreGate();
        return;
      }
      const redactedSecrets = pending.mode === 'redacted'
        && docs.some((name) => SECRET_DOCS.includes(name));
      if (redactedSecrets && !allowRedacted) {
        msg('err', sw('allowRedactedNeeded', 'tick "allow restoring redacted backups" in Maintenance to restore secret-bearing documents from a redacted backup — or untick them'));
        return;
      }
      const sensitive = docs.filter((name) => ['dashboard-auth.json', 'api-keys.json', 'settings.json'].includes(name));
      const text = (redactedSecrets
        ? 'This backup is redacted. Restoring it disables placeholder keys, clears placeholder secrets, and locks the dashboard password until reset. '
        : '')
        + `Restore these ${docs.length} document${docs.length === 1 ? '' : 's'} over the live ones: ${docs.join(', ')}. Unticked documents stay untouched.`
        + (sensitive.length
          ? ` This replaces ${sensitive.join(', ')} \u2014 the dashboard password and API keys in the backup become the live ones, so make sure you can still log in.`
          : '');
      const keyAtConfirm = restoreKey();
      const pendingAtConfirm = pending;
      if (!(await confirmAction(sw('importConfirm', 'Restore now'), text, sw('importConfirm', 'Restore now')))) return;
      if (pending !== pendingAtConfirm || restoreKey() !== keyAtConfirm
          || previewedRestoreKey !== keyAtConfirm) {
        msg('err', 'The selection changed — preview (dry run) this exact selection first.');
        syncRestoreGate();
        return;
      }
      doRestore(false, e.currentTarget);
    });
    $('st2-cancel').addEventListener('click', () => clearRestore(false));


    // ── TypeScript storage.sqlite import ──
    // Contract: POST /v1/backup/import-sqlite?dry_run&mode&
    // allow_without_credentials, raw sqlite bytes, key/env in headers.
    // Secrets live only in these inputs until apply, then are cleared;
    // nothing is written to localStorage. Preview is invalidated by any
    // input change so Apply always matches what was previewed.
    const sqlFile = $('st2-file');
    const sqlKey = $('st2-sqlite-key');
    const sqlEnv = $('st2-sqlite-env');
    const sqlPreviewBtn = $('st2-sqlite-preview');
    const sqlApplyBtn = $('st2-sqlite-apply');
    const sqlHint = $('st2-sqlite-hint');
    const sqlResult = $('st2-sqlite-result');
    const sqlWithoutWrap = $('st2-sqlite-without-wrap');
    const sqlWithout = $('st2-sqlite-without');
    let sqlPreview = null; // last preview payload; null = Apply locked
    const sqlMode = () => (document.querySelector('input[name="st2-sqlite-mode"]:checked') || {}).value || 'merge';
    const sqlCountLabels = [
      ['provider_connections', 'provider accounts'], ['provider_nodes', 'provider nodes'],
      ['combos', 'combos'], ['api_keys', 'API keys'], ['settings', 'settings'],
      ['proxies', 'proxies'], ['proxy_assignments', 'proxy assignments'],
      ['model_aliases', 'model aliases'], ['custom_models', 'custom models'],
      ['usage_history', 'usage rows'],
    ];
    // Selective import (#237): preview lists every part the file carries;
    // unticking one leaves it out entirely — it cannot block on encrypted
    // credentials, delete anything in replace mode, or write. Selection is
    // sent as ?categories= on preview and apply; null = everything.
    const sqlCategoryMeta = {
      accounts: ['Provider accounts', 'Accounts and their keys, including custom provider definitions'],
      combos: ['Combos', 'Routing combos and their steps'],
      api_keys: ['API keys', 'Keys callers use to reach this gateway'],
      usage: ['Usage history', 'Past request rows for the usage and logs pages'],
      proxies: ['Proxies & assignments', 'Pool exits plus provider/account assignments, including relay pins'],
      settings: ['Settings', 'Gateway settings from the file'],
      aliases: ['Model aliases', 'Short names that route to a real model'],
      models: ['Custom models', 'Manual model lists, hidden flags and capability hints on accounts'],
      compression: ['Compression', 'Compression on/off and default strength'],
    };
    let sqlSelection = null; // Set of category names, or null = all
    let sqlSelectionDirty = false; // selection changed since last preview
    const sqlUpdateButtons = () => {
      const hasFile = !!pendingSqliteFile;
      const noneSelected = !!(sqlSelection && sqlSelection.size === 0);
      sqlPreviewBtn.disabled = !hasFile || noneSelected;
      const blocked = !!(sqlPreview && sqlPreview.blocked);
      sqlWithoutWrap.hidden = !blocked;
      if (!blocked) sqlWithout.checked = false;
      sqlApplyBtn.disabled = !(hasFile && sqlPreview && !noneSelected && (!blocked || sqlWithout.checked));
      sqlHint.textContent = !hasFile ? 'Pick a backup file to preview.'
        : noneSelected ? 'Tick at least one part to import — with nothing ticked there is nothing to preview or apply.'
        : sqlSelectionDirty ? 'Selection changed — preview again so Apply matches exactly what you ticked. Nothing is written by preview.'
        : !sqlPreview ? 'Preview first — nothing is written by preview.'
        : blocked && !sqlWithout.checked ? 'Blocked: add the encryption key or server.env above, preview again — or explicitly import without credentials. Unticking the part that holds the encrypted credentials also unblocks the rest.'
        : blocked ? 'Ready to apply without undecryptable credentials.'
        : 'Preview looks good. Apply writes the ticked parts at once; a restart is needed after.';
    };
    let sqlGen = 0; // in-flight previews for stale inputs are discarded
    const sqlInvalidate = () => { sqlGen += 1; sqlPreview = null; sqlUpdateButtons(); };
    [sqlFile, sqlKey, sqlEnv].forEach((el) => el.addEventListener('change', sqlInvalidate));
    sqlKey.addEventListener('input', sqlInvalidate);
    document.querySelectorAll('input[name="st2-sqlite-mode"]').forEach((el) => el.addEventListener('change', sqlInvalidate));
    sqlWithout.addEventListener('change', sqlUpdateButtons);
    sqlFile.addEventListener('change', () => { sqlSelection = null; sqlSelectionDirty = false; });

    const sqlRender = (j, applied) => {
      const o = obj(j);
      const counts = obj(o.counts);
      const imported = obj(o.imported);
      const cred = obj(o.credentials);
      const categories = arr(o.categories).map(obj).filter((c) => c.name);
      // With selective import the honest tile is what the ticked parts
      // would write (imported), not everything found in the file (counts).
      const tiles = sqlCountLabels.map(([k, label]) => {
        const n = (applied || categories.length) && imported[k] != null ? imported[k] : counts[k];
        return n == null ? '' : `<div class="st-stat"><dt>${esc(label)}</dt><dd>${esc(n)}</dd></div>`;
      }).filter(Boolean).join('');
      const catBoxes = categories.length && !applied ? `
        <fieldset class="st-export-group st-sqlite-categories">
          <legend>What to import — untick a part to leave it out entirely</legend>
          <p class="muted small st-note">An unticked part is not written, cannot block the rest on encrypted credentials, and deletes nothing in replace mode. Changing ticks needs a fresh preview.</p>
          ${categories.map((c) => {
            const meta = sqlCategoryMeta[c.name] || [c.name, ''];
            const n = Number(c.count) || 0;
            const checked = sqlSelection ? sqlSelection.has(c.name) : c.selected !== false;
            return `<label class="st-export-doc"><input type="checkbox" data-sql-cat="${esc(c.name)}"
              ${checked ? 'checked' : ''} ${n === 0 ? 'disabled' : ''}>
              <span><b>${esc(meta[0])}</b><small>${esc(n)} in file${meta[1] ? ' · ' + esc(meta[1]) : ''}${n === 0 ? ' · nothing to import' : ''}</small></span></label>`;
          }).join('')}
        </fieldset>` : '';
      const factLine = (src, verb) => sqlCountLabels
        .filter(([k]) => Number(obj(src)[k]) > 0)
        .map(([k, label]) => `${obj(src)[k]} ${label}`).join(', ');
      const deleteFacts = !applied && o.mode === 'replace' ? factLine(o.will_delete) : '';
      const createdFacts = factLine(o.imported_created);
      const updatedFacts = factLine(o.imported_updated);
      const credFacts = [
        ['encrypted_fields', 'encrypted'], ['decrypted_fields', 'decrypted with key'],
        ['plaintext_fields', 'already plaintext'], ['undecryptable_fields', 'cannot decrypt'],
        ['legacy_fields', 'legacy format'],
      ].filter(([k]) => Number(cred[k]) > 0)
        .map(([k, label]) => `${cred[k]} ${label}`).join(' · ');
      const skipped = arr(o.skipped).map(obj);
      const skippedTotal = Number(o.skipped_total) || skipped.length;
      const warnings = arr(o.warnings).map((w) => String(w)).filter(Boolean);
      sqlResult.innerHTML = `
        ${o.blocked ? `<div class="ui-error st-sqlite-blocked" role="alert"><b>Credentials are encrypted and cannot be read yet.</b>
          ${esc(o.block_reason || 'Add the STORAGE_ENCRYPTION_KEY value or pick the server.env/.env file above, then preview again.')}
          Nothing has been imported.</div>` : ''}
        <p class="small st-note">${applied ? 'Import applied.' : 'Preview only — nothing was written.'}
          Mode: <b>${esc(o.mode || sqlMode())}</b>${o.restart_required ? ' · restart required after applying' : ''}
          ${categories.length ? ` · numbers below are the ticked parts only` : ''}</p>
        ${catBoxes}
        ${tiles ? `<dl class="st-stats st-sqlite-stats">${tiles}</dl>` : ''}
        ${(createdFacts || updatedFacts) ? `<p class="small st-note">${createdFacts ? `New here: ${esc(createdFacts)}. ` : ''}${updatedFacts ? `Already here, will update: ${esc(updatedFacts)}.` : ''}</p>` : ''}
        ${deleteFacts ? `<p class="small st-note"><b>Replace will delete</b> what is here now and not in the ticked parts: ${esc(deleteFacts)}.</p>` : ''}
        ${credFacts ? `<p class="small st-note">Credential fields: ${esc(credFacts)}.</p>` : ''}
        ${warnings.length ? `<div class="small"><b>Notes from the file (${warnings.length})</b>
          <p class="muted small st-note">Grouped by the gateway: rebuildable caches, secrets that never import, and settings with no equivalent here are named, not silently dropped.</p>
          <ul class="small st-doc-list">${warnings.map((w) => `<li>${esc(w)}</li>`).join('')}</ul></div>` : ''}
        ${skipped.length ? `<div class="small"><b>Skipped (${skippedTotal})</b>
          <ul class="small st-doc-list">${skipped.slice(0, 50).map((x) =>
            `<li>${esc([x.kind, x.name].filter(Boolean).join(' · '))}${Number(x.count) > 1 ? ` ×${esc(x.count)}` : ''}${x.reason ? ' — ' + esc(x.reason) : ''}</li>`).join('')}</ul>
          ${skipped.length > 50 ? `<p class="muted small st-note">…and ${skipped.length - 50} more skipped groups.</p>` : ''}</div>` : ''}`;
      sqlResult.querySelectorAll('input[data-sql-cat]').forEach((box) => {
        box.addEventListener('change', () => {
          if (!sqlSelection) {
            sqlSelection = new Set(categories.filter((c) => c.selected !== false).map((c) => c.name));
          }
          if (box.checked) sqlSelection.add(box.dataset.sqlCat);
          else sqlSelection.delete(box.dataset.sqlCat);
          // Apply must match a preview of exactly this selection.
          sqlGen += 1;
          sqlPreview = null;
          sqlSelectionDirty = true;
          sqlUpdateButtons();
        });
      });
    };

    const sqlSend = async (dry) => {
      const file = pendingSqliteFile;
      if (!file) throw new Error('Pick a backup file first.');
      const headers = { ...authHeader(), 'content-type': 'application/octet-stream' };
      const key = sqlKey.value.trim();
      if (key && /[^\x21-\x7e]/.test(key)) {
        throw new Error('The storage encryption key contains spaces or non-ASCII characters — paste only the STORAGE_ENCRYPTION_KEY value, or pick the server.env file instead.');
      }
      if (key) headers['x-omniroute-storage-key'] = key;
      const envFile = sqlEnv.files && sqlEnv.files[0];
      if (envFile && envFile.size > 1024 * 1024) {
        throw new Error('That env file is over 1 MB — pick the server.env/.env text file, not a database or archive.');
      }
      if (envFile) {
        const bytes = new TextEncoder().encode(await envFile.text());
        let bin = '';
        bytes.forEach((b) => { bin += String.fromCharCode(b); });
        headers['x-omniroute-storage-env'] = btoa(bin);
      }
      if (sqlSelection && sqlSelection.size === 0) {
        throw new Error('Tick at least one part to import first.');
      }
      const q = `?dry_run=${dry ? '1' : '0'}&mode=${encodeURIComponent(sqlMode())}`
        + `&allow_without_credentials=${!dry && sqlWithout.checked ? '1' : '0'}`
        + (sqlSelection ? `&categories=${encodeURIComponent([...sqlSelection].join(','))}` : '');
      // XHR for upload progress; body: file streams from disk, while
      // arrayBuffer() would load gigabytes into RAM and die as "Load failed".
      const prog = $('st2-upload-progress'), bar = $('st2-upload-bar'), label = $('st2-upload-label');
      // Server-side progress (#237): once the upload lands, the gateway
      // reads/maps/writes for a while on a big file. Poll its phase + row
      // counts so the bar says what is actually happening instead of
      // sitting at "Uploading 100%". Older gateways 404 here — ignore.
      const phaseLabel = { reading: 'Reading database', mapping_usage: 'Mapping usage rows',
        writing_config: 'Writing accounts & settings', writing_usage: 'Writing usage history',
        done: 'Finishing' };
      let uploaded = false;
      const poll = setInterval(async () => {
        if (!prog || prog.hidden) return;
        try {
          const r = await fetch('/v1/backup/import-progress', { headers: authHeader() });
          if (!r.ok) return;
          const p = obj(await r.json().catch(() => null));
          if (!p.active && p.phase !== 'done') return;
          if (!uploaded && p.phase === 'idle') return;
          const done = Number(p.done) || 0, total = Number(p.total) || 0;
          if (total > 0) bar.value = Math.min(100, Math.round((done / total) * 100));
          else bar.removeAttribute('value');
          label.textContent = `${phaseLabel[p.phase] || p.phase || 'Importing'}`
            + (total > 0 ? ` · ${done.toLocaleString()} / ${total.toLocaleString()} rows` : '…')
            + (p.dry_run ? ' · preview, nothing written yet' : '');
        } catch { /* progress is best-effort; the request itself is truth */ }
      }, 700);
      // Leaving the page stops the progress poll; the upload itself is
      // the gateway's business and its result is read on return.
      window.__pageCleanups.push(() => clearInterval(poll));
      const { status, j } = await new Promise((resolve, reject) => {
        const xhr = new XMLHttpRequest();
        xhr.open('POST', '/v1/backup/restore' + q);
        Object.entries(headers).forEach(([k, v]) => xhr.setRequestHeader(k, v));
        if (prog) { prog.hidden = false; bar.value = 0; label.textContent = 'Uploading 0%'; }
        xhr.upload.onprogress = (ev) => {
          if (!prog || !ev.lengthComputable) return;
          const pct = Math.round((ev.loaded / ev.total) * 100);
          if (pct >= 100) uploaded = true;
          bar.value = pct;
          label.textContent = `Uploading ${pct}% · ${fmtBytes(ev.loaded)} / ${fmtBytes(ev.total)}`
            + (pct >= 100 ? ' · reading database…' : '');
        };
        xhr.onload = () => {
          clearInterval(poll);
          if (prog) prog.hidden = true;
          let parsed = null;
          try { parsed = JSON.parse(xhr.responseText); } catch { /* handled below */ }
          resolve({ status: xhr.status, j: parsed });
        };
        xhr.onerror = () => {
          clearInterval(poll);
          if (prog) prog.hidden = true;
          reject(new Error(`Upload of ${file.name} (${fmtBytes(file.size)}) never reached the gateway. `
            + 'Check the gateway is still running and on the same version, then preview again — nothing was written.'));
        };
        xhr.send(file);
      });
      const r = { ok: status >= 200 && status < 300, status };
      if (!r.ok) {
        // Blocked apply returns the preview-shaped body; render it so the
        // key prompt shows instead of a bare error.
        if (j && (j.blocked || j.counts)) { sqlPreview = j; sqlRender(j, false); sqlUpdateButtons(); return null; }
        if (r.status === 404) throw new Error('Restore endpoint not found — update the gateway, then try again.');
        throw new Error(errorDetailFrom(j, r.status));
      }
      return j || {};
    };

    sqlPreviewBtn.addEventListener('click', async () => {
      const gen = sqlGen;
      sqlPreviewBtn.disabled = true;
      sqlApplyBtn.disabled = true;
      sqlResult.innerHTML = loadingHTML('Reading database…');
      try {
        const j = await sqlSend(true);
        // Inputs changed mid-preview: this result describes the old
        // file/key/mode/selection and must not unlock Apply.
        if (gen !== sqlGen) { sqlResult.innerHTML = ''; return; }
        if (j) { sqlPreview = j; sqlSelectionDirty = false; sqlRender(j, false); }
      } catch (e) {
        if (gen !== sqlGen) return;
        sqlPreview = null;
        sqlResult.innerHTML = `<span class="s-err">${esc(String(e.message || e))}</span>`;
      } finally { sqlUpdateButtons(); }
    });

    sqlApplyBtn.addEventListener('click', async () => {
      if (!sqlPreview) return;
      const counts = obj(sqlPreview.imported && arr(sqlPreview.categories).length
        ? sqlPreview.imported : sqlPreview.counts);
      const summary = sqlCountLabels.filter(([k]) => Number(counts[k]) > 0)
        .map(([k, label]) => `${counts[k]} ${label}`).join(', ');
      const mode = sqlMode();
      const parts = sqlSelection
        ? ' Only these ticked parts import: '
          + [...sqlSelection].map((n) => (sqlCategoryMeta[n] || [n])[0]).join(', ') + '.'
        : '';
      const text = (mode === 'replace'
        ? `Replace the ticked parts with the imported ones (${summary})? Extras already here in those parts are removed; unticked parts stay untouched.`
        : `Merge the imported data (${summary}) into what is already here? Existing extras stay.`)
        + parts
        + (sqlPreview.blocked && sqlWithout.checked
          ? ' Encrypted credentials that cannot be decrypted will be left behind.' : '')
        + ' A restart is needed afterwards.';
      if (!(await confirmAction('Restore now', text, 'Restore now'))) return;
      sqlApplyBtn.disabled = true;
      sqlPreviewBtn.disabled = true;
      try {
        const j = await sqlSend(false);
        if (!j) return; // blocked body already rendered
        sqlRender(j, true);
        if (obj(j).restart_required) $('st2-restart').hidden = false;
        // Clear secrets and the picked files once applied.
        sqlKey.value = '';
        sqlFile.value = '';
        sqlEnv.value = '';
        sqlPreview = null;
        sqlSelection = null;
        sqlSelectionDirty = false;
        pendingSqliteFile = null;
        $('st2-sqlite-options').hidden = true;
        $('st2-summary').innerHTML = '';
        if (window.__backendUi) window.__backendUi.reload().catch(() => {});
        msg('ok', 'restore applied — restart to pick it up');
        await loadSnapshots();
        await loadStatus();
      } catch (e) {
        msg('err', String(e.message || e));
      } finally { sqlUpdateButtons(); }
    });
    sqlUpdateButtons();
    $('st2-cancel').addEventListener('click', () => {
      sqlKey.value = '';
      sqlEnv.value = '';
      sqlInvalidate();
    });
    $('st2-sqlite-cancel').addEventListener('click', () => {
      sqlKey.value = '';
      sqlEnv.value = '';
      sqlSelection = null;
      sqlSelectionDirty = false;
      clearRestore(false);
      sqlInvalidate();
      syncRestoreGate();
    });

    // ── stop ──
    $('st2-quit').addEventListener('click', async (e) => {
      if (!(await confirmAction(sw('stop', 'Stop service'), sw('confirmStop', 'Stop this gateway? The service will exit.'), sw('stop', 'Stop service')))) return;
      const btn = e.currentTarget;
      btn.disabled = true;
      try {
        const r = await api('/v1/admin/service/stop', { method: 'POST' });
        msg('ok', sw('stopped', 'stopping…'));
        if (r && r.restart_required) $('st2-restart').hidden = false;
      } catch (err) {
        msg('err', String(err.message || err));
        btn.disabled = false;
      }
    });

    // A snapshot is a recovery point kept on the gateway itself
    // (0600, beside the documents it copies), so it is requested full
    // (?full=1): a redacted snapshot could not restore credentials and
    // its restore would write placeholders. Completeness/history are
    // only claimed when the response fields prove them (backupTruth).
    // Downloads are the redacted-by-default path, not snapshots.
    $('st2-snap-create').addEventListener('click', async () => {
      const btn = $('st2-snap-create');
      btn.disabled = true;
      try {
        const snap = obj(await apiDetailed('/v1/backup?full=1', { method: 'PUT' }));
        const facts = [
          snap.mode || '',
          snap.documents != null ? `${snap.documents} ${cw('items', 'items')}` : '',
          snap.bytes != null ? fmtBytes(snap.bytes) : '',
          snap.app_version ? 'app ' + snap.app_version : '',
          snap.created_at_ms ? fmtWhen(snap.created_at_ms) : '',
          ...backupTruth(snap),
        ].filter(Boolean);
        msg(snap.complete === false ? 'err' : 'ok',
          sw('snapshotCreated', 'snapshot created') + (facts.length ? ' — ' + facts.join(' · ') : ''));
        await loadSnapshots();
        await loadStatus();
      } catch (e) {
        msg('err', String(e.message || e));
      } finally {
        btn.disabled = false;
      }
    });
    $('st2-snap-refresh').addEventListener('click', async () => { await loadSnapshots(); await loadStatus(); });
    await loadSnapshots();
    await loadStatus();
  },
};
// The nav entry for this page is `{ id: 'settings-storage', p: 'backup' }` and its
// path is /dashboard/backup, but the page object above is registered as `storage`.
// Without this alias setPage('backup') finds no PAGES entry and returns before
// rendering, so the sidebar row and the deep link both land on a blank page.
PAGES.backup = Object.assign({}, PAGES.storage, { title: 'Settings · Backup & Restore' });

// ── Analytics: combo health ──
PAGES.combohealth = {
  title: 'Combo Health',
  body: () => {
    const aw = (k, fb) => T('analytics.' + k) || fb;
    const prim = window.uiPrimitives;
    return `
    <div class="ch-page">
    <div class="section-title">
      <h2 style="margin:0">${esc(T('sidebar.analyticsComboHealth') || aw('comboHealthTitle', 'Combo Health'))}</h2>
      <span class="muted small" id="ch-summary" role="status" aria-live="polite">—</span>
    </div>
    <p class="muted small ch-intro">${esc(aw('comboHealthSubtitle', 'Success rate and latency per routing chain, from the durable request history'))}</p>
    <div class="ch-toolbar" role="toolbar" aria-label="${esc(aw('comboHealthTitle', 'Combo Health'))}">
      <label for="ch-select">${esc(aw('comboHealthSelect', 'combo'))}</label>
      <select id="ch-select" disabled></select>
      <span id="ch-hint" class="muted small">${esc(aw('comboHealthSelectHint', 'pick a combo to break its traffic down'))}</span>
      <button type="button" class="ui-btn primary" id="ch-refresh">${esc(T('common.refresh') || 'Refresh')}</button>
    </div>
    <div id="ch-state">${prim ? prim.stateLoading('Loading combo health') : ''}</div>
    <div id="ch-content" hidden>
      <section class="section-card ch-card" aria-labelledby="ch-overview-h">
        <h3 id="ch-overview-h">${esc(aw('comboHealthOverview', 'All combos'))}</h3>
        <div class="ch-tbl-wrap" tabindex="0" role="region" aria-label="${esc(aw('comboHealthOverview', 'All combos'))}">
        <table class="ui-tbl"><caption class="ch-caption">${esc(aw('comboHealthSubtitle', 'Success rate and latency per routing chain, from the durable request history'))}</caption>
        <thead><tr><th scope="col">${esc(aw('comboHealthCombo', 'combo'))}</th><th scope="col">${esc(aw('comboHealthStrategy', 'strategy'))}</th><th scope="col">${esc(aw('comboHealthMembers', 'members'))}</th><th scope="col" class="num">${esc(aw('comboHealthRequests', 'requests'))}</th><th scope="col" class="num">${esc(aw('comboHealthErrors', 'errors'))}</th><th scope="col" class="num">${esc(aw('comboHealthSuccess', 'success'))}</th><th scope="col" class="num">${esc(aw('comboHealthAvgMs', 'avg ms'))}</th></tr></thead>
        <tbody id="ch-rows"></tbody></table>
        </div>
      </section>
      <div id="ch-detail" hidden>
        <section class="section-card ch-card" aria-labelledby="ch-detail-h">
          <h3 id="ch-detail-h"></h3>
          <dl class="metric-grid ch-grid" id="ch-cards"></dl>
        </section>
        <div id="ch-status"></div>
        <div id="ch-bymodel"></div>
        <div id="ch-recent"></div>
      </div>
    </div>
    </div>`;
  },
  after: async () => {
    const aw = (k, fb) => T('analytics.' + k) || fb;
    const lw = (k, fb) => T('logs.' + k) || fb;
    const cw = (k, fb) => T('common.' + k) || fb;
    const prim = window.uiPrimitives;
    const num = (v) => (Number.isFinite(+v) ? +v : 0);
    let combos = [];
    let renderGen = 0;

    const tblWrap = (label, head, rows) => `
      <div class="ch-tbl-wrap" tabindex="0" role="region" aria-label="${esc(label)}">
      <table class="ui-tbl"><caption class="ch-caption">${esc(label)}</caption>
      <thead><tr>${head}</tr></thead><tbody>${rows}</tbody></table></div>`;
    const th = (label, numeric) => `<th scope="col"${numeric ? ' class="num"' : ''}>${esc(label)}</th>`;

    async function render(name) {
      const mine = ++renderGen;
      const combo = combos.find((c) => c.combo === name);
      if (!combo || !$('ch-detail')) return;
      $('ch-detail').hidden = false;
      $('ch-hint').textContent = '';
      $('ch-detail-h').textContent = combo.combo;
      $('ch-rows').querySelectorAll('[data-ch-pick]').forEach((b) => {
        const active = b.dataset.chPick === name;
        b.toggleAttribute('aria-current', active);
        if (active) b.setAttribute('aria-current', 'true');
        b.closest('tr').classList.toggle('ch-selected', active);
      });

      const reachable = combo.members_available == null ? null : combo.members_available;
      const status = arr(combo.model_status).map(obj);
      const nReach = reachable == null ? status.filter((m) => m.reachable).length : reachable;
      const kpis = [
        [num(combo.requests), aw('comboHealthTotalRequests', 'combo requests')],
        [arr(combo.by_model).length || arr(combo.resolved).length || arr(combo.members).length, aw('comboHealthRoutedModels', 'routed models')],
        [`${nReach}/${status.length || nReach}`, aw('comboHealthMembersAvailable', 'reachable models')],
        [num(combo.errors), aw('comboHealthErrors', 'errors')],
        [pctLabel(combo.success_rate), aw('comboHealthSuccess', 'success')],
        [`${num(combo.avg_latency_ms)}ms`, aw('comboHealthAvgMs', 'avg ms')],
      ];
      $('ch-cards').innerHTML = kpis.map(([v, l]) =>
        `<div><dt class="muted small">${esc(l)}</dt><dd class="ch-kpi">${esc(String(v))}</dd></div>`).join('')
        + (arr(combo.resolved).length
          ? `<div><dt class="muted small">${esc(aw('comboHealthResolved', 'resolved chain'))}</dt><dd class="muted small">${esc(arr(combo.resolved).join(' → '))}</dd></div>` : '')
        + (combo.sampled != null
          ? `<div><dt class="muted small">${esc(aw('comboHealthSampled', 'sampled requests'))}</dt><dd class="ch-kpi">${compactNum(combo.sampled)}</dd></div>` : '');

      // model state — the answer to "can this combo still land anywhere"
      $('ch-status').innerHTML = status.length ? `
        <section class="section-card ch-card" aria-labelledby="ch-status-h">
        <h3 id="ch-status-h">${esc(aw('comboHealthModelStatus', 'model status'))}</h3>
        ${tblWrap(aw('comboHealthModelStatus', 'model status'),
          th(aw('comboHealthModel', 'model')) + th(aw('comboHealthState', 'state')) + th(aw('comboHealthRemaining', 'retry in')),
          status.map((m) => {
            const cls = m.state === 'available' ? 's-ok' : m.state === 'cooldown' ? 'badge' : 's-err';
            const rm = m.remaining_ms > 0 ? Math.ceil(m.remaining_ms / 1000) + 's' : '—';
            return `<tr><td>${esc(m.model)}</td><td><span class="${cls}">${esc(m.state)}</span></td><td class="muted small">${rm}</td></tr>`;
          }).join(''))}
        </section>` : '';

      const byModel = arr(combo.by_model).map(obj);
      const maxN = Math.max(1, ...byModel.map((m) => num(m.requests)));
      $('ch-bymodel').innerHTML = byModel.length ? `
        <section class="section-card ch-card" aria-labelledby="ch-bymodel-h">
        <h3 id="ch-bymodel-h">${esc(aw('comboHealthByModel', 'requests by routed model'))}</h3>
        ${tblWrap(aw('comboHealthByModel', 'requests by routed model'),
          th(aw('comboHealthModel', 'model')) + th(aw('comboHealthRequests', 'requests'), 1) + th(aw('comboHealthErrors', 'errors'), 1) + th(aw('comboHealthAvgMs', 'avg ms'), 1),
          byModel.map((m) => `<tr>
            <td>${esc(m.model)}</td>
            <td class="num">${num(m.requests)}<span class="ch-bar" aria-hidden="true"><span style="width:${Math.round((num(m.requests) / maxN) * 100)}%"></span></span></td>
            <td class="num ${num(m.errors) ? 's-err' : ''}">${num(m.errors)}</td>
            <td class="num">${num(m.avg_latency_ms)}</td></tr>`).join(''))}
        </section>` : '';

      // recent requests for exactly this combo
      let recent = null;
      try {
        // Narrow by combo on the server: taking the newest rows gateway-wide
        // and filtering in the browser let unrelated traffic push this combo's
        // rows out of the window, so a combo with traffic read "no requests
        // recorded yet" while its own KPIs counted them.
        const { logs, historyError } = await readLogs({ limit: 200, qs: 'combo=' + encodeURIComponent(name) });
        recent = logs.filter((l) => l.combo === name);
        // Durable history failed and the ring has nothing for this combo:
        // that is unknown, not empty — fall through to the alert below.
        // Ring rows that do exist still show.
        if (historyError && !recent.length) recent = null;
      } catch { recent = null; }
      if (mine !== renderGen || !$('ch-recent')) return; // a newer selection superseded this one
      const recentLabel = aw('comboHealthRecentLog', 'recent requests');
      $('ch-recent').innerHTML = `
        <section class="section-card ch-card" aria-labelledby="ch-recent-h">
        <h3 id="ch-recent-h">${esc(recentLabel)}</h3>
        ${recent === null
          ? `<div class="ui-error" role="alert">${esc(aw('comboHealthRecentError', 'Recent requests could not be loaded — this combo’s traffic is unknown, not empty.'))}</div>`
          : recent.length ? tblWrap(recentLabel,
          th(lw('time', 'time')) + th(lw('model', 'model')) + th(lw('provider', 'provider')) +
          th(lw('account', 'account')) + th(aw('comboHealthRequester', 'requester')) +
          th(cw('status', 'status')) + th(T('health.latency') || 'ms', 1) + th(T('cache.tokensSaved') || 'saved', 1),
          recent.map((l) => `<tr><td>${new Date(l.ts_ms).toLocaleTimeString()}</td>
            <td>${esc(l.routed_model || l.model)}</td><td>${esc(l.provider || '-')}</td>
            <td title="${esc(l.account || '')}">${esc(l.account || '-')}</td>
            <td title="${esc(l.requester || '')}">${esc(l.requester || '-')}</td>
            <td>${statusBadge(l.status)}</td><td class="num">${num(l.latency_ms)}</td><td class="num">${num(l.tokens_saved)}</td></tr>`).join(''))
        : (prim ? prim.stateEmpty('inbox', T('requestLogger.noLogs', 'no requests recorded yet')) : `<p class="muted small">${esc(T('requestLogger.noLogs', 'no requests recorded yet'))}</p>`)}
        </section>`;
    }

    async function load() {
      const state = $('ch-state');
      if (!state) return;
      state.innerHTML = prim ? prim.stateLoading('Loading combo health') : '';
      $('ch-content').hidden = true;
      let v;
      try {
        v = await api('/v1/combo-health');
      } catch (e) {
        if (!$('ch-state')) return;
        state.innerHTML = prim
          ? prim.stateError('Could not load combo health. ' + (e && e.message ? e.message : ''), 'id="ch-retry"')
          : '';
        const retry = $('ch-retry');
        if (retry) retry.addEventListener('click', load);
        $('ch-summary').textContent = '—';
        return;
      }
      if (!$('ch-state')) return;
      combos = arr(obj(v).combos).map(obj);
      const sel = $('ch-select');
      sel.innerHTML = combos.map((c) => `<option value="${esc(c.combo)}">${esc(c.combo)}</option>`).join('');
      sel.disabled = !combos.length;
      $('ch-summary').textContent = combos.length
        ? `${combos.length} ${aw('comboHealthCombo', 'combo')}${combos.length === 1 ? '' : 's'} · ${compactNum(combos.reduce((a, c) => a + num(c.requests), 0))} ${aw('comboHealthRequests', 'requests')}`
        : '—';
      if (!combos.length) {
        state.innerHTML = prim
          ? prim.stateEmpty('monitor_heart', T('combos.noCombosYet', 'no combos configured'))
          : `<p class="muted small">${esc(T('combos.noCombosYet', 'no combos configured'))}</p>`;
        return;
      }
      state.innerHTML = '';
      $('ch-content').hidden = false;
      $('ch-rows').innerHTML = combos.map((c) => `<tr>
          <td><button type="button" class="ch-pick" data-ch-pick="${esc(c.combo)}" aria-label="${esc(c.combo)} — ${esc(aw('comboHealthSelectHint', 'pick a combo to break its traffic down'))}">${esc(c.combo)}</button></td>
          <td><span class="badge">${esc(c.strategy)}</span></td>
          <td class="muted small">${esc(arr(c.members).join(' → '))}</td>
          <td class="num">${num(c.requests)}</td><td class="num ${num(c.errors) ? 's-err' : ''}">${num(c.errors)}</td>
          <td class="num ${num(c.success_rate) >= 99 ? 's-ok' : num(c.success_rate) > 0 ? '' : 'muted'}">${pctLabel(c.success_rate)}</td>
          <td class="num">${num(c.avg_latency_ms)}</td></tr>`).join('');
      $('ch-rows').querySelectorAll('[data-ch-pick]').forEach((b) => b.addEventListener('click', () => {
        sel.value = b.dataset.chPick;
        render(sel.value);
      }));
      render(sel.value || combos[0].combo);
    }

    $('ch-select').addEventListener('change', (e) => render(e.target.value));
    $('ch-refresh').addEventListener('click', load);
    await load();
  },
};

// ── Analytics: utilization (rate-limit windows) ──
PAGES.utilization = {
  title: 'Utilization',
  body: () => {
    const aw = (k, fb) => T('analytics.' + k) || fb;
    return `
    <h2>${esc(T('sidebar.analyticsUtilization') || aw('utilization', 'Utilization'))}</h2>
    <p class="muted small">${esc(aw('utilizationSubtitle', 'Per-provider rate-limit window usage and concurrency'))}</p>
    <div class="ch-tbl-wrap" tabindex="0" role="region" aria-label="${esc(aw('utilization', 'Utilization'))}"><table class="ui-tbl"><thead><tr><th scope="col">${esc(T('logs.provider') || 'provider')}</th><th scope="col" class="num">${esc(aw('utilizationWindowHits', 'window hits'))}</th><th scope="col" class="num">${esc(aw('utilizationBudget', 'budget / min'))}</th><th scope="col">${esc(aw('utilizationUsed', 'used'))}</th><th scope="col" class="num">${esc(aw('utilizationInFlight', 'in-flight'))}</th><th scope="col" class="num">${esc(T('providers.cooldown') || 'cooldown')}</th></tr></thead><tbody id="ut-rows"></tbody></table></div>
    <p class="muted small" id="ut-note"></p>`;
  },
  after: async () => {
    const rowsEl = $('ut-rows'); if (!rowsEl) return;
    let v;
    try { v = obj(await api('/v1/quotas')); }
    catch (e) {
      rowsEl.innerHTML = `<tr><td colspan="6" class="s-err">${esc(T('common.unavailable') || 'unavailable')} — ${esc(e && e.message || '')}</td></tr>`;
      return;
    }
    const quotas = arr(v.quotas).map(obj).sort((a, b) =>
      ((b.rpmBudget ? b.rpmWindowHits / b.rpmBudget : 0) - (a.rpmBudget ? a.rpmWindowHits / a.rpmBudget : 0)));
    rowsEl.innerHTML = quotas.length ? quotas.map((q) => {
      const pct = q.rpmBudget ? Math.min(100, Math.round((q.rpmWindowHits / q.rpmBudget) * 100)) : 0;
      return `<tr><td>${esc(q.provider)}</td><td class="num" title="${q.rpmWindowHits}">${compactNum(q.rpmWindowHits)}</td><td class="num" title="${q.rpmBudget}">${compactNum(q.rpmBudget)}</td>
        <td><div style="background:var(--color-bg-alt);border-radius:4px;height:7px;width:130px;display:inline-block;vertical-align:middle" role="img" aria-label="${pct}% of budget used">
          <div style="height:7px;border-radius:4px;width:${pct}%;background:${pct > 80 ? 'var(--bad)' : 'var(--color-accent)'}"></div></div>
        <span class="muted small"> ${pct}%</span></td>
        <td class="num">${compactNum(q.concurrent)}</td>
        <td class="num">${q.cooldownMs > 0 ? `<span class="s-err">${Math.ceil(q.cooldownMs / 1000)}s</span>` : '—'}</td></tr>`;
    }).join('') : `<tr><td colspan="6" class="muted small">${esc(T('usage.noDataYet', 'no requests recorded yet'))}</td></tr>`;
    const note = $('ut-note');
    if (note) note.textContent = quotas.length
      ? `${quotas.length} providers · ${compactNum(quotas.reduce((a, q) => a + (q.concurrent || 0), 0))} in-flight now · sorted by budget used`
      : '';
  },
};

// ── Analytics: compression savings ──
PAGES.compressionstats = {
  title: 'Compression Analytics',
  body: () => {
    const aw = (k, fb) => T('analytics.' + k) || fb;
    return `
    <h2>${esc(T('sidebar.analyticsCompression') || aw('compressionAnalyticsTitle', 'Compression'))}</h2>
    <p class="muted small">${esc(aw('compressionSubtitle', 'Tokens saved by compression over all retained request history, imported rows included'))}</p>
    <div class="cards" id="cs-cards"></div>
    <table><thead><tr><th>${esc(aw('compressionEngineCol', 'model'))}</th><th>${esc(aw('compressionAnalyticsTotalRequests', 'requests'))}</th><th>${esc(aw('compressionSaved', 'saved'))}</th></tr></thead><tbody id="cs-rows"></tbody></table>`;
  },
  after: async () => {
    const aw = (k, fb) => T('analytics.' + k) || fb;
    const cards = $('cs-cards'); const rows = $('cs-rows');
    if (!cards || !rows) return;
    // Durable-history aggregate: the old readLogs sample covered only
    // the last day / in-memory ring, so imported history read as zero.
    const [health, cfg] = await Promise.all([
      api('/v1/cache/health').catch(() => null),
      api('/v1/compression').catch(() => null),
    ]);
    if (!cards.isConnected || !rows.isConnected) return; // tab switched mid-load
    const comp = obj(obj(health).compression);
    const healthKnown = !!health;
    const n = (v) => (Number.isFinite(+v) ? +v : 0);
    const compressed = n(comp.requestsCompressed);
    const total = n(comp.totalRequests);
    const saved = n(comp.tokensSaved);
    cards.innerHTML = [
      [healthKnown ? compactNum(compressed) : '—', aw('compressionRequestsWith', 'requests with compression')],
      [healthKnown ? compactNum(total) : '—', aw('compressionSampled', 'requests in history')],
      [healthKnown ? compactNum(saved) : '—', aw('compressionSaved', 'tokens saved')],
      [healthKnown && compressed ? compactNum(Math.round(saved / compressed)) : '—', aw('compressionAvgSaved', 'avg saved / request')],
      [healthKnown && total ? Math.round((compressed / total) * 100) + '%' : '—', aw('compressionShare', 'requests compressed')],
      [obj(cfg).default_mode || (cfg ? '—' : 'unavailable'), aw('compressionCurrentEngine', 'current default engine')],
    ].map(([n, l]) => `<div class="card"><div class="n">${esc(String(n))}</div><div class="l">${esc(l)}</div></div>`).join('');
    const byModel = arr(comp.byModel).map(obj);
    rows.innerHTML = !healthKnown
      ? `<tr><td colspan="3" class="s-err"><span role="alert">${esc(aw('compressionLoadError', 'Compression stats could not be loaded — request history is unknown, not empty.'))}</span></td></tr>`
      : byModel.length
      ? byModel.map((m) => `<tr><td>${esc(m.model)}</td><td title="${n(m.requests)}">${compactNum(m.requests)}</td><td title="${n(m.tokensSaved)}">${compactNum(m.tokensSaved)}</td></tr>`).join('')
      : `<tr><td colspan="3" class="muted small">${esc(total
          ? aw('compressionNoCompressed', 'no compressed requests in retained history')
          : aw('compressionNoHistory', 'no request history yet — stats appear after traffic or a backup import'))}</td></tr>`;
  },
};

// ── Analytics: provider stats (backend aggregates) ──
PAGES.providerstats = {
  title: 'Provider Stats',
  body: () => {
    const pw = (k, fb) => T('providerStats.' + k) || fb;
    const aw2 = (k, fb) => T('analytics.' + k) || fb;
    return `
    <h2>${esc(T('sidebar.providerStats') || 'Provider Stats')}</h2>
    <p class="muted small">${esc(pw('subtitle', 'Latency, errors and tokens per provider, from the durable request history'))}</p>
    <table><thead><tr><th>${esc(pw('provider', 'provider'))}</th><th>${esc(pw('format', 'format'))}</th><th>${esc(pw('requests', 'requests'))}</th><th>${esc(T('common.errors') || pw('success', 'errors'))}</th><th>${esc(pw('rate', 'success'))}</th><th>${esc(pw('avgLatency', 'avg ms'))}</th><th>${esc(pw('tokensIn', 'tokens in'))} / ${esc(pw('tokensOut', 'out'))}</th><th class="num">${esc(aw2('utilizationInFlight', 'in-flight'))}</th><th>${esc(T('providers.cooldown') || 'cooldown')}</th></tr></thead><tbody id="ps-rows"></tbody></table>
    <p class="muted small" id="ps-note"></p>`;
  },
  after: async () => {
    const pw = (k, fb) => T('providerStats.' + k) || fb;
    const rowsEl = $('ps-rows');
    if (!rowsEl) return;
    const raw = await api('/v1/stats/providers').catch(() => null);
    const v = obj(raw);
    if (!rowsEl.isConnected) return; // tab switched mid-load; host was replaced
    const providers = arr(v.providers).map(obj);
    rowsEl.innerHTML = !raw
      ? `<tr><td colspan="9" class="s-err"><span role="alert">${esc(pw('loadError', 'Provider stats could not be loaded — request history is unknown, not empty.'))}</span></td></tr>`
      : providers.length
      ? providers.map((p) => `<tr>
          <td>${esc(p.provider)}${p.has_key ? '' : ` <span class="badge">${esc(T('common.noKey', 'no key'))}</span>`}</td>
          <td class="muted small">${esc(p.format)}</td><td title="${p.requests}">${compactNum(p.requests)}</td>
          <td class="num ${p.errors ? 's-err' : ''}" title="${p.errors}">${compactNum(p.errors)}</td>
          <td class="${p.success_rate >= 99 ? 's-ok' : ''}">${pctLabel(p.success_rate)}</td>
          <td class="num" title="${p.avg_latency_ms}ms">${compactNum(p.avg_latency_ms)}ms</td>
          <td class="muted small" title="${p.prompt_tokens} / ${p.completion_tokens}">${compactNum(p.prompt_tokens)} / ${compactNum(p.completion_tokens)}</td>
          <td class="num">${compactNum(p.in_flight)}</td>
          <td class="num">${p.cooldown_ms > 0 ? `<span class="s-err">${Math.ceil(p.cooldown_ms / 1000)}s</span>` : '—'}</td></tr>`).join('')
      : `<tr><td colspan="9" class="muted small">${esc(T('providerStats.noProviderData', 'no requests recorded yet'))}</td></tr>`;
    const note = $('ps-note');
    if (note) note.textContent = providers.length
      ? `${providers.length} providers${v.sampled != null ? ` · ${compactNum(v.sampled)} sampled requests` : ''} · ${compactNum(providers.reduce((a, p) => a + (p.in_flight || 0), 0))} in-flight now`
      : '';
  },
};

// ── Tools: playground (real chat call through the gateway) ──
// Migrated onto the shared primitives (ui/boot.js). The wire behaviour is
// unchanged: GET /v1/models fills the picker, POST /v1/chat/completions
// sends {model, messages:[system?, user], stream} with the session bearer
// and the optional x-omniroute-compression header, exactly as legacy did.
// What changed is presentation: streamed SSE frames are parsed into the
// assistant text (raw frames only as a fallback when nothing parses),
// status is announced instead of the output region spamming a live region
// per token, and the model list gets loading/empty/error states instead of
// silently collapsing every failure into "no models".
PAGES.playground = {
  title: 'Playground',
  body: () => {
    const gw = (k, fb) => T('playground.' + k) || fb;
    const prim = window.uiPrimitives;
    return `
    <div class="pg-page">
    <div class="section-title">
      <h2 style="margin:0">${esc(gw('title', 'Playground'))}</h2>
      <span class="muted small" id="pg-summary" role="status" aria-live="polite">—</span>
    </div>
    <p class="muted small pg-intro">${esc(gw('description', 'Send a real request through this gateway. It goes to whichever provider serves the model you pick — including the built-in free lane if you pick one of its models.'))}</p>
    <div id="pg-state">${prim ? prim.stateLoading('Loading models') : ''}</div>
    <div class="pg-toolbar" role="toolbar" aria-label="${esc(gw('title', 'Playground'))}">
      <label for="pg-model">${esc(gw('model', 'model'))}</label>
      <select id="pg-model" disabled></select>
      <label for="pg-stream">${esc(gw('stream', 'stream'))}</label>
      <select id="pg-stream"><option value="false">${esc(T('common.no') || 'no')}</option><option value="true">${esc(T('common.yes') || 'yes')}</option></select>
      <label for="pg-comp">${esc(gw('compressionLabel', 'compression'))}</label>
      <select id="pg-comp"><option value="">default</option><option value="off">off — no compression</option><option value="lrc">lrc — light squeeze</option><option value="standard">standard</option><option value="rtk">rtk — trims tool logs</option></select>
      <button type="button" class="ui-btn primary" id="pg-send" disabled><span class="material-symbols-outlined" aria-hidden="true">send</span> ${esc(gw('send', 'Send'))}</button>
    </div>
    <p class="muted small pg-caps" id="pg-caps" aria-live="polite" aria-label="${esc(gw('modelCapabilities', 'Selected model capabilities'))}"></p>
    <section class="section-card pg-card" aria-labelledby="pg-request-h">
      <h3 id="pg-request-h">${esc(gw('request', 'Request'))}</h3>
      <div class="pg-field">
        <label for="pg-system">${esc(gw('systemPrompt', 'system'))}</label>
        <input type="text" id="pg-system" placeholder="${esc(gw('systemPromptPlaceholder', '(optional)'))}" autocomplete="off">
      </div>
      <div class="pg-field">
        <label for="pg-prompt">${esc(gw('promptLabel', 'prompt'))}</label>
        <textarea id="pg-prompt" rows="5" aria-describedby="pg-hint"></textarea>
        <p class="muted small pg-hint" id="pg-hint">Ctrl+Enter (or Cmd+Enter) sends. Enter adds a new line.</p>
      </div>
    </section>
    <section class="section-card pg-card" aria-labelledby="pg-response-h">
      <div class="pg-response-head">
        <h3 id="pg-response-h">${esc(gw('response', 'Response'))}</h3>
        <span class="muted small" id="pg-status" role="status" aria-live="polite"></span>
        <button type="button" class="ui-btn ghost" id="pg-clear" disabled>${esc(T('common.clear') || 'Clear')}</button>
      </div>
      <pre id="pg-out" class="pg-out" tabindex="0" role="region" aria-label="${esc(gw('response', 'Response'))}" aria-busy="false">—</pre>
      <p class="muted small pg-meta" id="pg-meta"></p>
    </section>
    </div>`;
  },
  after: async () => {
    const gw = (k, fb) => T('playground.' + k) || fb;
    const prim = window.uiPrimitives;
    const modelSel = $('pg-model');
    const sendBtn = $('pg-send');
    const out = $('pg-out');
    const status = $('pg-status');
    const meta = $('pg-meta');
    let busy = false;
    let models = [];

    $('pg-prompt').value = 'Reply with exactly: pong';

    function setStatus(text) {
      status.textContent = text || '';
      if (prim && text) prim.announce(text);
    }
    const promptBlank = () => !$('pg-prompt').value.trim();
    function syncSend() {
      sendBtn.disabled = busy || !models.length || promptBlank();
      sendBtn.title = promptBlank() ? 'Write a prompt first' : '';
    }
    function setBusy(on) {
      busy = on;
      syncSend();
      out.setAttribute('aria-busy', on ? 'true' : 'false');
    }

    // Capability line for the selected model, from the full /v1/models row
    // (models.rs): contextLength/contextWindow, maxOutputTokens/maxTokens,
    // supportsReasoning + thinkingLevels/reasoningEfforts + compat,
    // supportsVision/supportsPdf, modalities/input, free/freeLane, isCombo.
    // Only fields actually present render — combos lack free/freeLane/api,
    // plain models lack isCombo.
    function capabilityText(m) {
      if (!m) return '';
      const parts = [];
      const num = (v) => (Number.isFinite(Number(v)) && Number(v) > 0 ? Number(v).toLocaleString('en-US') : '');
      const ctx = num(m.contextLength ?? m.contextWindow);
      if (ctx) parts.push(`context ${ctx}`);
      const maxOut = num(m.maxOutputTokens ?? m.maxTokens);
      if (maxOut) parts.push(`max output ${maxOut}`);
      const reasoning = m.supportsReasoning ?? m.reasoning ?? m.supportsThinking;
      if (typeof reasoning === 'boolean') {
        const efforts = arr(m.thinkingLevels).map(String).filter(Boolean);
        const effortKeys = efforts.length ? efforts : Object.keys(obj(m.reasoningEfforts));
        const compat = obj(m.compat);
        parts.push(reasoning
          ? `reasoning${effortKeys.length ? ' (' + effortKeys.join('/') + ')' : ''}${compat.thinkingFormat ? ' · ' + compat.thinkingFormat : ''}`
          : 'no reasoning');
      }
      if (typeof m.supportsVision === 'boolean') parts.push(m.supportsVision ? 'vision' : 'no vision');
      if (typeof m.supportsPdf === 'boolean') parts.push(m.supportsPdf ? 'pdf' : 'no pdf');
      const mods = arr(m.modalities).length ? arr(m.modalities) : arr(m.input);
      if (mods.length) parts.push('input: ' + mods.map(String).join('+'));
      if (window.modelTagLabel) { const tl = window.modelTagLabel(m); if (tl) parts.push(tl); }
      if (m.freeLane) parts.push('built-in free lane — your prompt goes to that provider, not a local test');
      else if (m.free) parts.push('free model');
      if (m.isCombo) parts.push('combo — routes across providers, served-by shown after send');
      if (m.api) parts.push(String(m.api) + ' format');
      return parts.join(' · ');
    }
    function drawCaps() {
      const el = $('pg-caps');
      if (!el) return;
      const row = models.find((m) => m.id === modelSel.value) || null;
      el.textContent = row ? capabilityText(row) : '';
    }
    modelSel.addEventListener('change', drawCaps);
    $('pg-prompt').addEventListener('input', syncSend);

    async function loadModels() {
      const state = $('pg-state');
      if (!state) return;
      state.innerHTML = prim ? prim.stateLoading('Loading models') : '';
      modelSel.disabled = true;
      sendBtn.disabled = true;
      let v;
      try {
        v = await api('/v1/models');
      } catch (e) {
        if (!$('pg-state')) return;
        models = [];
        modelSel.innerHTML = `<option value="">${esc(gw('noModels', 'no models'))}</option>`;
        drawCaps();
        $('pg-summary').textContent = '—';
        state.innerHTML = prim
          ? prim.stateError('Could not load models. ' + (e && e.message ? e.message : ''), 'id="pg-retry"')
          : '';
        const retry = $('pg-retry');
        if (retry) retry.addEventListener('click', loadModels);
        return;
      }
      if (!$('pg-state')) return;
      // Keep the full rows: the capability line reads context/reasoning/
      // vision/modalities off the selected row, not just its id.
      const mockish0 = (m) => /(^|[-_/])(mock|test|echo|error|400|500)([-_/]|$)/i.test(m.id);
      const rank0 = (m) => mockish0(m) ? 3 : m.isCombo ? 0 : (m.freeLane || m.free) ? 1 : 2;
      models = arr(obj(v).data).map(obj).filter((m) => m.id)
        .sort((a, b) => rank0(a) - rank0(b) || a.id.localeCompare(b.id));
      modelSel.innerHTML = models.map((m) => `<option value="${esc(m.id)}">${esc(m.id)}</option>`).join('')
        || `<option value="">${esc(gw('noModels', 'no models'))}</option>`;
      // Default pick: the operator's default combo first, then any combo,
      // then a free-lane model, then the first model that does not look
      // like a test/mock fixture. Alphabetical-first used to land on
      // mock-400, so the first Send always errored.
      let pickNote = '';
      try {
        const prefs = await window.__backendUi.load().catch(() => null);
        const wanted = prefs && prefs.default_combo;
        const mockish = (m) => /(^|[-_/])(mock|test|echo|error|400|500)([-_/]|$)/i.test(m.id);
        const pick = (wanted && models.find((m) => m.id === wanted))
          || models.find((m) => m.isCombo && !mockish(m))
          || models.find((m) => m.freeLane && !mockish(m))
          || models.find((m) => m.free && !mockish(m))
          || models.find((m) => !mockish(m))
          || models[0];
        if (pick) {
          modelSel.value = pick.id;
          pickNote = 'default: ' + pick.id + (pick.isCombo ? ' (combo)'
            : pick.freeLane ? ' (built-in free lane)' : pick.free ? ' (free)' : '');
        }
      } catch (e) {}
      drawCaps();
      modelSel.disabled = !models.length;
      drawCaps();
      syncSend();
      const nCombos = models.filter((m) => m.isCombo).length;
      const nFree = models.filter((m) => !m.isCombo && m.freeLane).length;
      $('pg-summary').textContent = models.length
        ? `${models.length} model ids (${nCombos} combos · ${nFree} built-in free lane · ${models.length - nCombos - nFree} provider models)${pickNote ? ' · ' + pickNote : ''}`
        : '—';
      state.innerHTML = models.length ? '' : (prim
        ? prim.stateEmpty('science', gw('noModels', 'no models') + ' — connect a provider first.')
        : `<p class="muted small">${esc(gw('noModels', 'no models'))}</p>`);
    }

    // Extract assistant text from one parsed SSE chunk, in the shapes the
    // gateway emits: OpenAI delta, final message, or plain text parts.
    function chunkText(j) {
      const c = obj(arr(obj(j).choices)[0]);
      const delta = obj(c.delta);
      const msg = obj(c.message);
      const part = delta.content != null ? delta.content : (msg.content != null ? msg.content : c.text);
      if (typeof part === 'string') return part;
      if (Array.isArray(part)) return part.map((p) => obj(p).text || '').join('');
      return '';
    }

    async function send() {
      if (busy || !modelSel.value) return;
      if (promptBlank()) { setStatus('Write a prompt first.'); $('pg-prompt').focus(); return; }
      const body = {
        model: modelSel.value,
        messages: [
          ...($('pg-system').value ? [{ role: 'system', content: $('pg-system').value }] : []),
          { role: 'user', content: $('pg-prompt').value },
        ],
        stream: $('pg-stream').value === 'true',
      };
      const headers = { 'content-type': 'application/json' };
      if ($('pg-comp').value) headers['x-omniroute-compression'] = $('pg-comp').value;
      setBusy(true);
      $('pg-clear').disabled = true;
      out.textContent = '…';
      meta.textContent = '';
      setStatus(body.stream ? 'Streaming response…' : 'Sending…');
      const t0 = performance.now();
      const finishMeta = (usage, comp, routing, headers) => {
        const ri = obj(routing);
        const provider = ri.provider
          || (headers && headers.get('x-omniroute-serving-provider')) || null;
        const fbRaw = ri.is_fallback != null ? ri.is_fallback
          : (headers ? headers.get('x-omniroute-is-fallback') : null);
        const isFallback = fbRaw === true || fbRaw === 'true' ? true
          : fbRaw === false || fbRaw === 'false' ? false : null;
        const u = obj(usage);
        const tok = (v) => (Number.isFinite(Number(v)) && v != null
          ? Number(v).toLocaleString('en-US') : null);
        const usageText = usage
          ? [tok(u.prompt_tokens ?? u.input_tokens) != null
              ? tok(u.prompt_tokens ?? u.input_tokens) + ' in' : null,
             tok(u.completion_tokens ?? u.output_tokens) != null
              ? tok(u.completion_tokens ?? u.output_tokens) + ' out' : null,
             tok(u.total_tokens) != null ? tok(u.total_tokens) + ' total' : null]
              .filter(Boolean).join(' · ') || 'usage reported without token counts'
          : 'usage not reported';
        meta.textContent = [
          provider ? 'served by ' + provider
            + (ri.model ? ' · ' + ri.model : '')
            + (isFallback === true ? ' · fallback' : isFallback === false ? ' · first candidate' : '')
            : 'serving provider not reported',
          Math.round(performance.now() - t0) + 'ms',
          usageText + ' tokens',
          'compression ' + (comp || 'not reported'),
          'sent as dashboard session (no API key)',
        ].join(' · ');
      };
      try {
        const r = await fetch('/v1/chat/completions', { method: 'POST', headers, body: JSON.stringify(body) });
        if (body.stream && r.ok && r.body) {
          const reader = r.body.getReader();
          const dec = new TextDecoder();
          let raw = '';
          let text = '';
          let usage = null;
          let routing = null;
          let pending = '';
          const feed = (chunk) => {
            raw += chunk;
            pending += chunk;
            const lines = pending.split('\n');
            pending = lines.pop();
            for (const line of lines) {
              const t = line.trim();
              if (!t.startsWith('data:')) continue;
              const payload = t.slice(5).trim();
              if (!payload || payload === '[DONE]') continue;
              try {
                const j = JSON.parse(payload);
                if (obj(j).usage) usage = j.usage;
                if (obj(j).routing_info) routing = j.routing_info;
                text += chunkText(j);
              } catch { /* non-JSON frame: raw fallback below */ }
            }
            // Parsed text once any arrives; raw frames until then, capped
            // at the same tail legacy showed.
            out.textContent = text || raw.slice(-4000);
          };
          for (;;) {
            const { done, value } = await reader.read();
            if (done) break;
            feed(dec.decode(value, { stream: true }));
          }
          feed(dec.decode());
          if (pending.trim()) feed('\n');
          out.textContent = text || raw.slice(-4000) || '—';
          finishMeta(usage, r.headers.get('x-omniroute-compression'), routing, r.headers);
          setStatus('Response complete.');
        } else {
          const rawText = await r.text();
          let j = null;
          try { j = JSON.parse(rawText); } catch { /* plain-text body */ }
          if (!r.ok) {
            const detail = j ? errorDetailFrom(j, r.status)
              : (plainErrorText(rawText) || errorDetailFrom(null, r.status));
            out.textContent = `Request failed. ${detail} Check the model/provider and try again.`;
            setStatus('Request failed.');
            finishMeta(null, r.headers.get('x-omniroute-compression'), null, r.headers);
          } else if (j) {
            const txt = j?.choices?.[0]?.message?.content ?? JSON.stringify(j, null, 2);
            out.textContent = txt;
            finishMeta(j.usage, r.headers.get('x-omniroute-compression'),
              j.routing_info, r.headers);
            setStatus('Response complete.');
          } else {
            out.textContent = rawText || '—';
            finishMeta(null, r.headers.get('x-omniroute-compression'), null, r.headers);
            setStatus('Response complete.');
          }
        }
      } catch (e) {
        out.textContent = 'Request failed. ' + (plainErrorText(e && e.message)
          || 'The gateway could not be reached.') + ' Check the gateway is running and try again.';
        setStatus('Request failed.');
      } finally {
        setBusy(false);
        $('pg-clear').disabled = false;
      }
    }

    sendBtn.addEventListener('click', send);
    for (const id of ['pg-prompt', 'pg-system']) {
      $(id).addEventListener('keydown', (e) => {
        if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) { e.preventDefault(); send(); }
      });
    }
    $('pg-clear').addEventListener('click', () => {
      out.textContent = '—';
      meta.textContent = '';
      status.textContent = '';
      $('pg-clear').disabled = true;
      $('pg-prompt').focus();
    });

    await loadModels();
  },
};

// ── Configuration: sidebar visibility ──
// Migrated onto the shared primitives (ui/boot.js). Persistence is
// backend-owned: settings.ui.hidden_nav on the gateway, exactly as
// buildSidebar() reads it. Unknown ids in
// a stored array are preserved on toggle; only "Show all" clears the list.
// Home and Settings-General (hosts Sidebar settings) are always shown by
// buildSidebar(), so their toggles are disabled rather
// than pretending to hide it.
PAGES.sidebarsettings = {
  title: 'Settings · Sidebar',
  body: () => {
    const sw = (k, fb) => T('settings.' + k) || fb;
    const prim = window.uiPrimitives;
    return `
    <div class="sv-page">
    <div class="section-title">
      <h2 style="margin:0">${esc(T('sidebar.settingsSidebar') || 'Settings · Sidebar')}</h2>
      <span class="muted small" id="sv-summary" role="status" aria-live="polite">—</span>
    </div>
    <p class="muted small sv-intro">${esc(sw('sidebarDesc', 'Sections and items shown in the navigation (saved on the gateway)'))}</p>
    <div class="sv-toolbar" role="toolbar" aria-label="Sidebar visibility actions">
      <div class="search-wrap sv-search-wrap"><span class="material-symbols-outlined" aria-hidden="true">search</span>
        <input type="search" id="sv-filter" aria-label="Filter navigation items" placeholder="Filter items" autocomplete="off"></div>
      <button type="button" class="ui-btn primary" id="sv-show-all"><span class="material-symbols-outlined" aria-hidden="true">visibility</span> Show all</button>
    </div>
    <div id="sv-toggles">${prim ? prim.stateLoading('Loading navigation items') : ''}</div>
    </div>`;
  },
  after: async () => {
    const prim = window.uiPrimitives;
    const box = $('sv-toggles');
    const summary = $('sv-summary');
    const readHidden = () => new Set(arr((window.__backendUi.cache || {}).hidden_nav));
    // Delta against a fresh gateway list: writing the whole set from
    // this page's cache would undo hides/unhides made in another tab,
    // and rapid toggles used to read the same base set.
    const writeHiddenDelta = async (id, hide) => {
      await window.__backendUi.mutateList('hidden_nav', (list) => {
        const set = new Set(list);
        if (hide) set.add(id); else set.delete(id);
        return [...set];
      });
      buildSidebar(($('nav-search') || {}).value || '');
    };
    const writeHiddenAll = async () => {
      await window.__backendUi.mutateList('hidden_nav', () => []);
      buildSidebar(($('nav-search') || {}).value || '');
    };
    const notify = (msg) => { if (prim) prim.toast(msg); else toast(msg); };

    const render = () => {
      let hidden;
      try {
        hidden = readHidden();
      } catch {
        summary.textContent = 'unavailable';
        box.innerHTML = prim
          ? prim.stateError('Sidebar preferences unavailable.', 'id="sv-retry"')
          : '<div class="ui-error" role="alert">Sidebar preferences unavailable.</div>';
        const retry = $('sv-retry');
        if (retry) retry.addEventListener('click', render);
        return;
      }
      const sections = [];
      let total = 0;
      let shown = 0;
      NAV.forEach((sec) => {
        if (sec.grp || sec.pending) return;
        const items = sec.items.filter((it) => it.grp || (it.p && !it.pending));
        if (!items.some((it) => !it.grp)) return;
        const rows = [];
        let secTotal = 0;
        let secShown = 0;
        items.forEach((it) => {
          if (it.grp) {
            rows.push(`<h3 class="sv-group">${esc(label(it.k, it.title) || it.title || '')}</h3>`);
            return;
          }
          const always = it.id === 'home' || it.id === 'settings-general';
          const on = always || !hidden.has(it.id);
          secTotal += 1;
          if (on) secShown += 1;
          const name = label(it.k, it.label);
          const sub = subLabel(it.k, it.sub) || it.sub || '';
          const inputId = 'sv-nav-' + it.id;
          rows.push(`<div class="sv-item" data-search="${esc((name + ' ' + sub + ' ' + it.id).toLowerCase())}">
            <input type="checkbox" id="${esc(inputId)}" data-nav-id="${esc(it.id)}" ${on ? 'checked' : ''}${always ? ' disabled aria-describedby="' + esc(inputId) + '-note"' : ''}>
            <label for="${esc(inputId)}">${esc(name)}${sub ? `<span class="muted small sv-sub">${esc(sub)}</span>` : ''}${always ? `<span class="muted small sv-sub" id="${esc(inputId)}-note">Always shown</span>` : ''}</label>
          </div>`);
        });
        total += secTotal;
        shown += secShown;
        const secName = label(sec.k, sec.title) || 'Main';
        sections.push(`<fieldset class="ui-card sv-card" data-section>
          <legend class="sv-legend">${esc(secName)} <span class="muted small" data-sec-count>${secShown}/${secTotal} shown</span></legend>
          <div class="sv-grid">${rows.join('')}</div>
        </fieldset>`);
      });
      box.innerHTML = sections.join('') +
        `<div id="sv-empty" hidden>${prim ? prim.stateEmpty('search_off', 'No navigation items match the filter.', '<button type="button" class="ui-btn ghost" id="sv-clear-filter">Clear filter</button>') : ''}</div>`;
      const updateSummary = () => {
        summary.textContent = `${shown} of ${total} items shown${total - shown ? ` · ${total - shown} hidden` : ''}`;
      };
      updateSummary();

      box.querySelectorAll('input[data-nav-id]').forEach((cb) => cb.addEventListener('change', async () => {
        try {
          await writeHiddenDelta(cb.dataset.navId, !cb.checked);
        } catch {
          cb.checked = !cb.checked;
          if (prim) prim.toast('Could not save sidebar preferences on the gateway', false);
          else toast('Could not save sidebar preferences', false);
          return;
        }
        shown += cb.checked ? 1 : -1;
        const card = cb.closest('[data-section]');
        if (card) {
          const boxes = [...card.querySelectorAll('input[data-nav-id]')];
          card.querySelector('[data-sec-count]').textContent =
            `${boxes.filter((b) => b.checked).length}/${boxes.length} shown`;
        }
        updateSummary();
        buildSidebar($('nav-search') ? $('nav-search').value : '');
        notify('sidebar updated');
      }));

      const filter = $('sv-filter');
      const applyFilter = () => {
        const q = filter.value.toLowerCase().trim();
        let anyVisible = false;
        box.querySelectorAll('[data-section]').forEach((card) => {
          let cardVisible = false;
          card.querySelectorAll('.sv-item').forEach((row) => {
            const match = !q || row.dataset.search.includes(q);
            row.hidden = !match;
            if (match) cardVisible = true;
          });
          card.querySelectorAll('.sv-group').forEach((g) => { g.hidden = !cardVisible; });
          card.hidden = !cardVisible;
          if (cardVisible) anyVisible = true;
        });
        $('sv-empty').hidden = anyVisible;
      };
      filter.addEventListener('input', applyFilter);
      const clear = $('sv-clear-filter');
      if (clear) clear.addEventListener('click', () => { filter.value = ''; applyFilter(); filter.focus(); });
      if (filter.value) applyFilter();
    };

    $('sv-show-all').addEventListener('click', async () => {
      try {
        await writeHiddenAll();
      } catch {
        if (prim) prim.toast('Could not save sidebar preferences on the gateway', false);
        else toast('Could not save sidebar preferences', false);
        return;
      }
      buildSidebar($('nav-search') ? $('nav-search').value : '');
      render();
      notify('sidebar updated');
    });
    window.__backendUi.load().then(render).catch(render);
  },
};

// ── Configuration: resilience (live rate limits) ──

// ── Cache health ──
PAGES.cachehealth = {
  title: 'Cache Health',
  body: () => {
    return `
    <h2>${esc(T('sidebar.cache') || 'Cache health')}</h2>
    <div class="cards" id="ch2-cards"></div>
    <div id="ch2-note" class="na-note" style="margin-top:12px"></div>`;
  },
  after: async () => {
    const cards = $('ch2-cards'); const note = $('ch2-note');
    if (!cards || !note) return;
    const v = obj(await api('/v1/cache/health').catch(() => null));
    if (!cards.isConnected || !note.isConnected) return; // tab switched mid-load
    if (!v.promptCache && !v.compression) {
      cards.innerHTML = `<div class="na-note">${esc(T('common.unavailable') || 'unavailable')}</div>`;
      return;
    }
    const pc = obj(v.promptCache);
    const readReq = Number(pc.readRequests) || 0;
    const total = Number(obj(v.compression).totalRequests) || 0;
    cards.innerHTML = [
      [compactNum(readReq), T('cache.cacheHits') || 'requests with cache reads'],
      [compactNum(pc.readTokens), 'cache-read tokens'],
      [pc.promptTokens ? (Number(pc.reuseRatioPct) || 0) + '%' : '—', T('cache.hitRate') || 'cache reuse of prompt tokens'],
      [compactNum(pc.writeTokens), 'cache-write tokens'],
    ].map(([n, l]) => `<div class="card"><div class="n">${esc(String(n))}</div><div class="l">${esc(l)}</div></div>`).join('');
    note.textContent = total ? '' : 'No request history yet.';
  },
};


// ── Tools: CLI Code (static parity of the original cli-code page — the
// upstream CLI tool catalog, filtered to code tools with base-URL support;
// detection/profile-sync hooks are upstream-only) ──
// Migrated onto the shared primitives (ui/boot.js): one toolbar row with
// filter + copy-base-URL as the sole primary, heading order h2 -> h3, one
// copper accent for every tool icon, and loading / empty / error states.
// The catalog is static, so there is no endpoint; copy failures surface as
// an announced error toast. No keys are shown or copied here — only the
// gateway base URL, exactly as the legacy page displayed it.
PAGES.clicode = {
  title: 'CLI Code',
  body: () => {
    const base = location.origin + '/v1';
    const prim = window.uiPrimitives;
    return `
    <div class="cc-page">
    <div class="section-title">
      <h2 style="margin:0">CLI Code</h2>
      <span class="muted small" id="cc-summary" role="status" aria-live="polite">—</span>
    </div>
    <p class="muted small cc-intro">Point any OpenAI- or Anthropic-compatible coding CLI at this gateway's base URL and authenticate with a key from the API Manager tab. Exact env vars differ per tool — each card below links the vendor docs.</p>
    <div class="cc-toolbar" role="toolbar" aria-label="CLI code actions">
      <div class="search-wrap cc-search-wrap"><span class="material-symbols-outlined" aria-hidden="true">search</span>
        <input type="search" id="cc-filter" aria-label="Filter coding tools" placeholder="Filter tools" autocomplete="off"></div>
      <code class="cc-base" id="cc-base">${esc(base)}</code>
      <button type="button" class="ui-btn primary" id="cc-copy-base"><span class="material-symbols-outlined" aria-hidden="true">content_copy</span> Copy base URL</button>
    </div>
    <div id="cc-tools">${prim ? prim.stateLoading('Loading coding tools') : ''}</div>
    </div>`;
  },
  after: async () => {
    const prim = window.uiPrimitives;
    const box = $('cc-tools');
    const summary = $('cc-summary');
    const base = location.origin + '/v1';
    // code-category tools with baseUrlSupport !== 'none' (upstream CLI_TOOLS catalog)
    const tools = [
      ['Claude Code', 'Anthropic', 'full', 'ANTHROPIC_BASE_URL points at the gateway', 'https://docs.anthropic.com/en/docs/claude-code/overview'],
      ['OpenAI Codex CLI', 'OpenAI', 'full', 'OpenAI-compatible base URL targets the gateway', 'https://github.com/openai/codex'],
      ['Factory Droid', 'Factory AI', 'partial', 'BYOK assistant with configurable endpoint', 'https://docs.factory.ai'],
      ['Cline', 'OSS', 'full', 'VS Code coding agent with OpenAI-compatible base URL', 'https://docs.cline.bot/'],
      ['Kilo Code', 'Kilo-Org', 'full', 'VS Code AI assistant with custom base URL support', 'https://github.com/Kilo-Org/kilocode'],
      ['Continue', 'continue.dev', 'full', 'Open-source AI coding assistant with full provider config', 'https://docs.continue.dev/'],
      ['GitHub Copilot', 'GitHub / Microsoft', 'full', 'COPILOT_PROVIDER_BASE_URL support in Chat', 'https://code.visualstudio.com/docs/copilot/overview'],
      ['OpenCode', 'Anomaly', 'full', 'Terminal coding agent, multi-provider', 'https://github.com/anomalyco/opencode'],
      ['Qwen Code', 'Alibaba', 'full', 'OpenAI-compatible model provider via the gateway', 'https://qwenlm.github.io/qwen-code-docs/en/users/configuration/model-providers/'],
    ];
    const notify = (msg, ok = true) => { if (prim) prim.toast(msg, ok); else toast(msg, ok); };

    // Clipboard with a non-secure-context fallback (same pattern as
    // pages/keys.js); failure is announced, never thrown into the console.
    const copyBase = async () => {
      try {
        if (navigator.clipboard && navigator.clipboard.writeText) {
          await navigator.clipboard.writeText(base);
          notify('Base URL copied');
          return;
        }
        throw new Error('no clipboard');
      } catch (e) { /* denied or unavailable: try the legacy path */ }
      try {
        const ta = document.createElement('textarea');
        ta.value = base;
        ta.setAttribute('readonly', '');
        ta.style.position = 'fixed';
        ta.style.top = '-1000px';
        ta.style.opacity = '0';
        document.body.appendChild(ta);
        ta.focus();
        ta.select();
        const ok = document.execCommand('copy');
        ta.remove();
        if (ok) { notify('Base URL copied'); return; }
      } catch (e) { /* fall through to the error toast */ }
      notify('Copy failed — select the base URL and copy it manually', false);
      const code = $('cc-base');
      if (code) {
        const range = document.createRange();
        range.selectNodeContents(code);
        const sel = window.getSelection();
        sel.removeAllRanges();
        sel.addRange(range);
      }
    };
    $('cc-copy-base').addEventListener('click', copyBase);

    const card = ([name, vendor, support, desc, docs]) => `
      <article class="ui-card cc-card" data-search="${esc((name + ' ' + vendor + ' ' + support + ' ' + desc).toLowerCase())}">
        <div class="ui-card-body cc-card-body">
          <div class="cc-card-head">
            <span class="plogo cc-icon"><span class="material-symbols-outlined" aria-hidden="true">terminal</span></span>
            <div class="cc-card-title">
              <h3>${esc(name)}</h3>
              <div class="muted small">vendor: ${esc(vendor)}</div>
            </div>
            <span class="tag${support === 'full' ? '' : ' warn'}">base URL: ${esc(support)}</span>
          </div>
          <p class="muted small cc-desc">${esc(desc)}</p>
          <a class="ui-btn ghost cc-docs" href="${esc(docs)}" target="_blank" rel="noopener noreferrer" aria-label="${esc(name)} docs (opens in new tab)">docs <span aria-hidden="true">↗</span></a>
        </div>
      </article>`;

    const render = () => {
      try {
        box.innerHTML = `<div class="cc-grid">${tools.map(card).join('')}</div>` +
          `<div id="cc-empty" hidden>${prim ? prim.stateEmpty('search_off', 'No coding tools match the filter.', '<button type="button" class="ui-btn ghost" id="cc-clear-filter">Clear filter</button>') : ''}</div>`;
      } catch (e) {
        summary.textContent = 'unavailable';
        box.innerHTML = prim
          ? prim.stateError('Coding tool catalog unavailable.', 'id="cc-retry"')
          : '<div class="ui-error" role="alert">Coding tool catalog unavailable.</div>';
        const retry = $('cc-retry');
        if (retry) retry.addEventListener('click', render);
        return;
      }
      const filter = $('cc-filter');
      const applyFilter = () => {
        const q = filter.value.toLowerCase().trim();
        let visible = 0;
        box.querySelectorAll('.cc-card').forEach((el) => {
          const match = !q || el.dataset.search.includes(q);
          el.hidden = !match;
          if (match) visible += 1;
        });
        $('cc-empty').hidden = visible > 0;
        summary.textContent = q
          ? `${visible} of ${tools.length} tools match`
          : `${tools.length} coding tools`;
      };
      filter.addEventListener('input', applyFilter);
      const clear = $('cc-clear-filter');
      if (clear) clear.addEventListener('click', () => { filter.value = ''; applyFilter(); filter.focus(); });
      applyFilter();
    };
    render();
  },
};

// Changelog migrated to Preact in pages/settings.js (legacy-final).

// ── health polling ──
// Visible text beside the dot carries the state ("Unknown" in
// index.html until the first poll answers); colour alone never does.
function paintHealth(kind, text, title) {
  const dot = $('health-dot');
  if (dot) { dot.className = 'dot' + (kind === 'ok' ? ' ok' : kind === 'unknown' ? ' unknown' : ''); dot.title = title; }
  const label = $('health-text');
  if (label) label.textContent = text;
  const wrap = $('health');
  if (wrap) wrap.setAttribute('aria-label', 'Service health: ' + text.toLowerCase());
}
let __healthInFlight = false;
let __healthSeq = 0;
async function pollHealth() {
  if (__healthInFlight || document.hidden) return;
  __healthInFlight = true;
  const seq = ++__healthSeq;
  try {
    const r = await fetchTimed('/healthz', {}, 4000);
    if (seq !== __healthSeq) return;
    paintHealth(r.ok ? 'ok' : 'bad',
      r.ok ? 'Healthy' : 'Unhealthy',
      r.ok ? 'gateway responding' : 'HTTP ' + r.status);
  } catch {
    if (seq !== __healthSeq) return;
    paintHealth('bad', 'Unreachable', 'unreachable');
  } finally { __healthInFlight = false; }
}

// Chrome inputs are created only when the app is actually shown (and the
// banner only when the default password is active), and removed again on
// logout. The login DOM therefore carries no hidden search/password
// fields for password managers or assistive tech to trip over; the
// containers in index.html stay empty until then.
function ensureNavSearch() {
  if ($('nav-search')) return;
  const host = document.querySelector('.sb-search');
  if (!host) return;
  const inp = document.createElement('input');
  inp.type = 'search';
  inp.id = 'nav-search';
  inp.setAttribute('aria-label', 'Search navigation');
  inp.placeholder = T('common.search') || 'Search';
  inp.autocomplete = 'off';
  inp.addEventListener('input', () => buildSidebar(inp.value));
  host.appendChild(inp);
}
function ensureDefaultBanner() {
  const banner = $('default-pw-banner');
  if (!banner || $('pw-change')) return;
  banner.innerHTML = '<span aria-hidden="true">\u26a0</span> The default admin password is still active \u2014 '
    + '<label class="sr-only" for="cur-pw">Current admin password</label>'
    + '<input type="password" id="cur-pw" placeholder="current password" autocomplete="current-password" style="width:min(170px,calc(100vw - 32px))"> '
    + '<label class="sr-only" for="new-pw">New admin password (minimum 8 characters)</label>'
    + '<input type="password" id="new-pw" placeholder="new password (min 8)" autocomplete="new-password" aria-describedby="pw-msg" style="width:min(190px,calc(100vw - 32px));margin:0 8px"> '
    + '<button id="pw-change" class="mini">change now</button> '
    + '<span id="pw-msg" role="status" aria-live="polite"></span>';
  $('pw-change').addEventListener('click', async () => {
    const np = $('new-pw').value;
    if (np.length < 8) {
      $('pw-msg').innerHTML = '<span class="s-err">Use at least 8 characters.</span>';
      $('new-pw').setAttribute('aria-invalid', 'true');
      $('new-pw').focus();
      return;
    }
    $('new-pw').removeAttribute('aria-invalid');
    // The server checks the *current* password before accepting a change
    // (admin::change_password validates it against the stored hash), so the
    // form must send what was actually typed. Hardcoding 'CHANGEME' here made
    // the button untestable by design: it could only ever fail with 401.
    const cur = ($('cur-pw') && $('cur-pw').value) || '';
    if (!cur) { $('pw-msg').innerHTML = '<span class="s-err">enter the current password first</span>'; return; }
    try {
      const r = await fetchTimed('/v1/auth/change-password', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ current_password: cur, new_password: np }),
      }, 30000);
      if (r.ok) { showDefaultBanner(false); toast('admin password changed'); $('new-pw').value = ''; if ($('cur-pw')) $('cur-pw').value = ''; }
      else {
        const v = await r.json().catch(() => null);
        $('pw-msg').innerHTML = '<span class="s-err">change failed: '
          + esc(v ? errorDetailFrom(v, r.status) : 'HTTP ' + r.status) + '</span>';
      }
    } catch (e) {
      $('pw-msg').innerHTML = '<span class="s-err">change failed: '
        + esc(plainErrorText(e && e.message) || 'network error') + '</span>';
    }
  });
}
function pruneChromeInputs() {
  const nav = $('nav-search');
  if (nav) nav.remove();
  const banner = $('default-pw-banner');
  if (banner) banner.innerHTML = '';
}
function showLogin(need) {
  if (need) pruneChromeInputs(); else ensureNavSearch();
  $('login-screen').style.display = need ? 'flex' : 'none';
  $('app').style.display = need ? 'none' : 'flex';
  $('logout').classList.toggle('hidden', need);
}
function showDefaultBanner(need) {
  if (need) ensureDefaultBanner();
  $('default-pw-banner').style.display = need ? 'flex' : 'none';
}
// Re-read auth state and repaint only the banner. Used after login:
// bootAuth ran before login (using_default_password is false then), so
// without this the default-password warning missed the first login and
// only appeared after a reload. A failed re-check keeps the app shown —
// the login just succeeded; never bounce back to the login screen here.
async function refreshDefaultBanner() {
  try {
    const r = await fetchTimed('/v1/auth/me', {}, 6000);
    if (!r.ok) return;
    const me = await r.json();
    showDefaultBanner(me.using_default_password === true);
  } catch { /* keep current banner state */ }
}

// ── auth boot (single writer of the login overlay) ──
// The session cookie (Path=/) rides along automatically; the stored Bearer
// token is sent as well so a refresh keeps the login (original parity).
async function bootAuth() {
  try {
    const r = await fetchTimed('/v1/auth/me', {}, 6000);
    const me = await r.json();
    showLogin(me.login_required === true);
    showDefaultBanner(me.using_default_password === true);
    return me.authenticated === true;
  } catch { showLogin(true); return false; }
}

(async () => {
  // Auth-first boot: login handlers (and the synchronous chrome wiring
  // below) are attached before any fetch is awaited, then bootAuth()
  // decides login-vs-app, and only then is the English pack fetched.
  // The pack is ~770KB (~221KB gzipped); awaiting it first left the
  // login button dead for the whole download+parse on a slow link.
  // Service worker registration is likewise deferred until auth
  // succeeds, so an unauthenticated visit installs nothing.
  let swRegistered = false;
  const registerServiceWorker = () => {
    if (swRegistered || !('serviceWorker' in navigator)) return;
    swRegistered = true;
    navigator.serviceWorker.register('/dashboard/sw.js')
      .catch(() => { swRegistered = false; });
  };
  // login handlers
  let loginLockUntil = 0;
  let loginLockTimer = null;
  let loginBusy = false;
  const fmtWait = (sec) => sec >= 3600
    ? Math.floor(sec / 3600) + 'h ' + Math.ceil((sec % 3600) / 60) + 'm'
    : sec >= 120 ? Math.ceil(sec / 60) + 'm' : sec + 's';
  // Single writer of the login controls' disabled state: the countdown
  // interval and the submit handler's finally used to race each other.
  const paintLoginLock = () => {
    const left = Math.max(0, Math.ceil((loginLockUntil - Date.now()) / 1000));
    $('login-btn').disabled = loginBusy || left > 0;
    $('login-password').disabled = left > 0;
    $('login-show').disabled = left > 0;
    if (left > 0) {
      $('login-error').textContent = 'Too many failed attempts \u2014 try again in ' + fmtWait(left) + '.';
      if (!loginLockTimer) loginLockTimer = setInterval(paintLoginLock, 500);
    } else if (loginLockTimer) {
      clearInterval(loginLockTimer); loginLockTimer = null;
      $('login-error').textContent = '';
    }
  };
  // Retry-After is seconds (or an HTTP date) by spec, and the gateway
  // sends exactly that. Body fields are only trusted with explicit units:
  // *Seconds is seconds, *Ms is milliseconds, a bare retry_after is
  // seconds. Never guess the unit from magnitude — a legitimate
  // 10800s lockout rendered as 11s and re-enabled into another 429.
  const loginWaitSeconds = async (r) => {
    const header = r.headers.get('retry-after');
    if (header) {
      const secs = Number(header);
      if (Number.isFinite(secs) && secs > 0) return Math.ceil(secs);
      const when = Date.parse(header);
      if (Number.isFinite(when) && when > Date.now()) return Math.ceil((when - Date.now()) / 1000);
    }
    const v = await r.json().catch(() => null);
    const o = obj(v);
    const secField = Number(o.retryAfterSeconds ?? o.retry_after_seconds ?? o.retryAfter ?? o.retry_after);
    if (Number.isFinite(secField) && secField > 0) return Math.ceil(secField);
    const msField = Number(o.retryAfterMs ?? o.retry_after_ms);
    if (Number.isFinite(msField) && msField > 0) return Math.ceil(msField / 1000);
    return 60;
  };
  $('login-form').addEventListener('submit', (e) => e.preventDefault());
  $('login-btn').addEventListener('click', async () => {
    if (loginBusy || Date.now() < loginLockUntil) return;
    loginBusy = true;
    paintLoginLock();
    try {
      const r = await fetchTimed('/v1/auth/login', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ password: $('login-password').value }) }, 30000);
      if (r.ok) {
        const v = await r.json();
        // Cookie-only: ignore v.token, never store it in localStorage.
        if (window.__apiCache) window.__apiCache.clear();
        $('login-error').textContent = '';
        $('login-password').removeAttribute('aria-invalid');
        showLogin(false);
        registerServiceWorker();
        await refreshDefaultBanner();
        await window.__backendUi.reload().catch(() => null);
        setPage(pageFromPath() || 'home', { sync: false });
      } else if (r.status === 429) {
        loginLockUntil = Date.now() + (await loginWaitSeconds(r)) * 1000;
      } else {
        const v = await r.json().catch(() => null);
        $('login-error').textContent = !$('login-password').value
          ? 'Enter your password.'
          : r.status === 401 ? "That password didn't match. Check it and try again — repeated failures lock login for a while."
          : (v ? errorDetailFrom(v, r.status) : errorDetailFrom(null, r.status));
        $('login-password').setAttribute('aria-invalid', 'true');
        $('login-password').focus();
      }
    } catch (e) { $('login-error').textContent = plainErrorText(e && e.message) || 'Could not reach the gateway. Check it is running and try again.'; }
    finally { loginBusy = false; paintLoginLock(); }
  });
  $('login-password').addEventListener('keydown', (e) => { if (e.key === 'Enter') $('login-btn').click(); });
  $('login-show').addEventListener('click', () => {
    const input = $('login-password');
    const show = input.type === 'password';
    input.type = show ? 'text' : 'password';
    $('login-show').textContent = show ? 'Hide' : 'Show';
    $('login-show').setAttribute('aria-pressed', show ? 'true' : 'false');
    input.focus();
  });
  $('login-password').addEventListener('input', () => {
    $('login-password').removeAttribute('aria-invalid');
    if (!loginLockUntil || Date.now() >= loginLockUntil) $('login-error').textContent = '';
  });
  $('logout').classList.add('hidden');
  $('logout').addEventListener('click', async () => {
    try { await fetch('/v1/auth/logout', { method: 'POST' }); } catch {}
    // Purge any service-worker cache so authenticated shell state does
    // not persist past logout on a shared browser.
    try { const ks = await caches.keys(); await Promise.all(ks.filter((k) => k.startsWith('omniroute-dashboard-')).map((k) => caches.delete(k))); } catch {}
    if (window.__apiCache) window.__apiCache.clear();
    if (window.__backendUi) window.__backendUi.invalidate();
    showDefaultBanner(false);
    if ($('cur-pw')) $('cur-pw').value = '';
    if ($('new-pw')) $('new-pw').value = '';
    showLogin(true);
  });
  $('sidebar-toggle').addEventListener('click', () => { $('sidebar').classList.toggle('hidden'); });
  // Chrome labels are plain English literals (English-only); the pack
  // is page copy, not chrome wording. buildSidebar reads NAV labels.
  const applyChromeLabels = () => {
    try {
      $('svc-restart-label').textContent = 'Restart';
      $('svc-stop-label').textContent = 'Stop';
      $('quick-nav-label').textContent = 'Quick navigation';
      if ($('nav-search')) $('nav-search').placeholder = 'Search';
    } catch {}
    buildSidebar($('nav-search') ? $('nav-search').value : '');
  };

  // ── chrome wiring: theme, quick nav, service actions ──
  // (sidebar search is wired in ensureNavSearch, at creation time)
  // One truth for theme: omniroute_theme_pref (system|dark|light, the
  // Appearance select) plus omniroute_theme (the resolved value).
  // The topbar toggle used to write only the resolved value, so after
  // choosing System in Appearance and toggling here, a reload showed
  // a theme the Appearance select did not claim.
  const applyTheme = (pref) => {
    const resolved = pref === 'system'
      ? (matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark')
      : pref === 'light' ? 'light' : 'dark';
    document.documentElement.dataset.theme = resolved;
    $('theme-icon').textContent = resolved === 'light' ? 'dark_mode' : 'light_mode';
    storeSet('omniroute_theme', resolved);
    storeSet('omniroute_theme_pref', pref === 'system' ? 'system' : resolved);
  };
  applyTheme(storeGet('omniroute_theme_pref') || storeGet('omniroute_theme') || 'dark');
  try {
    matchMedia('(prefers-color-scheme: light)').addEventListener('change', () => {
      if (storeGet('omniroute_theme_pref') === 'system') applyTheme('system');
    });
  } catch {}
  $('theme-toggle').addEventListener('click', () => {
    applyTheme(document.documentElement.dataset.theme === 'light' ? 'dark' : 'light');
  });
  // Palette input exists only while the palette is open: created here,
  // removed (with the results) on close, never left in the hidden modal.
  let paletteOpen = false;
  const closePalette = () => {
    if (!paletteOpen) return;
    paletteOpen = false;
    $('modal').style.display = 'none';
    $('modal-card').innerHTML = '';
  };
  const openPalette = () => {
    if (window.uiOverlay && window.uiOverlay.depth() > 0) return;
    if ($('login-screen').style.display !== 'none') return;
    paletteOpen = true;
    $('modal-card').innerHTML = `<h2 style="text-transform:none;letter-spacing:0;font-size:15px;color:var(--color-text-main)">${esc(T('common.quickNavigation') || 'Quick navigation')}</h2>`;
    const inp = document.createElement('input');
    inp.type = 'text';
    inp.setAttribute('aria-label', 'Search pages (quick navigation)');
    inp.autocomplete = 'off';
    inp.placeholder = T('common.search') || 'Search';
    inp.style.width = '100%';
    const box = document.createElement('div');
    box.style.cssText = 'max-height:60vh;overflow:auto;margin-top:10px';
    const items = [];
    for (const sec of NAV) for (const it of visibleItems(sec)) if (!it.grp && !it.href) items.push({ it, sec });
    const render = (q) => {
      box.innerHTML = '';
      let shown = 0;
      for (const { it, sec } of items) {
        const l = label(it.k, it.label);
        if (q && !(l + ' ' + (it.sub || '')).toLowerCase().includes(q)) continue;
        const row = document.createElement('a');
        row.style.cssText = 'display:flex;gap:10px;align-items:center;padding:7px 10px;border-radius:8px;cursor:pointer';
        row.innerHTML = `<span class="material-symbols-outlined" aria-hidden="true" style="font-size:17px;color:${iconAccent(it.id)}">${esc(it.icon || 'widgets')}</span>` +
          `<b style="font-weight:500">${esc(l)}</b><span class="muted small" style="margin-left:auto">${esc(sec.title ? label(sec.k, sec.title) : '')}</span>`;
        row.addEventListener('click', () => { closePalette(); setPage(it.p, { push: true }); });
        box.appendChild(row);
        shown += 1;
      }
      if (q && !shown) {
        const none = document.createElement('div');
        none.className = 'muted small';
        none.style.cssText = 'padding:10px 12px';
        none.setAttribute('role', 'status');
        none.textContent = 'No pages match \u201c' + q + '\u201d';
        box.appendChild(none);
      }
    };
    inp.addEventListener('input', () => render(inp.value.toLowerCase().trim()));
    $('modal-card').appendChild(inp);
    $('modal-card').appendChild(box);
    render('');
    $('modal').style.display = 'flex';
    inp.focus();
  };
  $('quick-nav').addEventListener('click', openPalette);
  document.addEventListener('keydown', (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') { e.preventDefault(); openPalette(); }
    if (e.key === 'Escape' && !(window.uiOverlay && window.uiOverlay.depth() > 0)) { if (paletteOpen) closePalette(); else $('modal').style.display = 'none'; }
  });
  const serviceAction = async (action, btn) => {
    const which = action === 'restart' ? 'Restart service' : 'Stop service';
    const verb = action === 'restart' ? 'Restart service' : 'Stop service';
    const consequence = action === 'restart'
      ? 'Restart the gateway? Requests in flight will be cut off, then the gateway comes back on its own.'
      : 'Stop the gateway? Requests in flight will be cut off and nothing will answer until you start it again (desktop app, service, or `omniroute serve`).';
    const ok = typeof window.uiConfirmDialog === 'function'
      ? await window.uiConfirmDialog(verb + '?', consequence, verb)
      : window.uiArmConfirm(btn, 'Confirm ' + (action === 'restart' ? 'restart' : 'stop'));
    if (!ok) return;
    try {
      const r = await fetchTimed('/v1/admin/service/' + action, { method: 'POST' }, 30000);
      if (r.ok) toast(which + ' \u2026', true);
      else {
        const v = await r.json().catch(() => null);
        toast(v ? errorDetailFrom(v, r.status) : errorDetailFrom(null, r.status), false);
      }
    } catch (e) { toast((e && e.message) || String(e), false); }
  };
  $('svc-restart').addEventListener('click', (e) => serviceAction('restart', e.currentTarget));
  $('svc-stop').addEventListener('click', (e) => serviceAction('stop', e.currentTarget));
  $('power-btn').addEventListener('click', (e) => serviceAction('restart', e.currentTarget));

  // Auth first: handlers/chrome above are wired synchronously, so the
  // login screen bootAuth reveals is immediately usable. The English
  // pack and gateway prefs load only after auth is settled; a login
  // submitted while they load still works (setPage records its target
  // until BOOT_READY, and the render below picks it up).
  const authed = await bootAuth();
  if (authed) registerServiceWorker();
  // Sidebar (NAV labels need no pack) and health polling start now,
  // not after the pack download.
  buildSidebar('');
  pollHealth();
  setInterval(pollHealth, 5000);
  await loadEnglishPack();
  applyChromeLabels();
  if (authed && !window.__backendUi.cache) {
    await window.__backendUi.load().catch(() => null);
  }
  const target = pageFromPath() || 'home';
  // Remember the exact entry the path names (/dashboard/logs/activity) so the
  // sidebar highlights that one, not the page's first entry.
  CURRENT_ITEM = (() => {
    const seg = (location.pathname.match(/^\/dashboard\/(.+)$/) || [])[1];
    const last = seg ? seg.split('/').filter(Boolean).pop() : '';
    const exact = itemFromPath(location.pathname);
    if (exact && exact.p === target) return exact.id;
    for (const sec of NAV) for (const it of sec.items) if (it.p === target && it.id === last) return it.id;
    // A section path (/dashboard/settings, /dashboard/logs) has no last-segment
    // item; land on that section's first entry so the sidebar highlights a real
    // row instead of nothing.
    if (last) {
      for (const sec of NAV) for (const it of sec.items) if (it.p === target && it.id !== 'home') return it.id;
    }
    return null;
  })();
  // Seed CURRENT_PAGE from the deep link before the first render, so
  // boot never forces 'home' over the URL the operator opened. A login
  // completed during the pack fetch already recorded its page; keep it.
  if (authed || $('login-screen').style.display !== 'none') CURRENT_PAGE = target;
  buildSidebar($('nav-search') ? $('nav-search').value : '');
  // Home is a deferred module: rendering the legacy fallback first and
  // remounting when it registers flashes the old page (raw {url} and
  // all) and refetches everything. Give the module a short window;
  // the legacy page remains the fallback if it never arrives.
  const signedIn = authed || $('login-screen').style.display === 'none';
  if (signedIn && CURRENT_PAGE === 'home' && PAGES.home && PAGES.home.legacyHome) {
    await Promise.race([window.__homeModuleReady,
      new Promise((r) => setTimeout(r, 1000))]);
  }
  BOOT_READY = true;
  if (signedIn) setPage(CURRENT_PAGE);
  // Back/forward re-resolves the page from the path. `/dashboard` itself is a
  // client route now, so refresh and deep links land exactly where intended.
  let lastDashboardUrl = window.__lastDashboardUrl || (location.pathname + location.search);
  window.addEventListener('popstate', async () => {
    lastDashboardUrl = window.__lastDashboardUrl || lastDashboardUrl;
    const poppedUrl = location.pathname + location.search;
    // Back/Forward must not bypass the unsaved-changes guard.
    if (poppedUrl !== lastDashboardUrl
        && typeof window.__omniSettingsDirty === 'function'
        && window.__omniSettingsDirty()) {
      const ask = typeof window.__omniConfirmLeave === 'function'
        ? window.__omniConfirmLeave('You have unsaved settings changes. Leave without saving them?')
        : Promise.resolve(window.confirm('You have unsaved settings changes. Leave without saving them?'));
      if (!(await ask)) {
        history.pushState(null, '', lastDashboardUrl);
        return;
      }
    }
    lastDashboardUrl = poppedUrl; window.__lastDashboardUrl = poppedUrl;
    // Combo editor entries carry ?edit=; landing on one via Forward shows
    // the list, so canonicalise the URL instead of claiming an editor.
    if (new URLSearchParams(location.search).has('edit')) {
      history.replaceState(history.state, '', location.pathname);
      lastDashboardUrl = location.pathname;
    }
    const target = pageFromPath();
    if (target) setPage(target, { sync: false });
  });
  try { const h = await api('/api/health'); const v = $('sidebar-ver'); v.textContent = 'v' + (h.version || '?') + (h.build ? '+' + h.build : ''); v.title = 'version ' + (h.version || '?') + (h.build ? ' · build ' + h.build : ''); } catch {}
})().catch((e) => {
  console.error('dashboard boot failed', e);
  try {
    if ($('app').style.display === 'none' && $('login-screen').style.display === 'none') {
      showLogin(true);
      $('login-error').textContent = 'The dashboard did not finish loading. Reload the page; if it keeps happening, check the gateway logs.';
    }
  } catch (_) {}
}).finally(() => { BOOT_READY = true; });
