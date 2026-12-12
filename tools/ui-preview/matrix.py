#!/usr/bin/env python3
"""Screenshot + measurement matrix for the OmniRoute dashboard preview.

Drives a headless Chrome over CDP, walks every sidebar entry
(`a[data-page]` inside the running app, so the list is the app's, not a
hardcoded copy), and for each entry:

  * screenshots `#page` at 1440x1000 and 390x844 into ~/bench/ui/matrix/
  * measures the things catchup/UI-PLAN.md makes contractual:
      toolbar rows (<=1), pill walls (0), primary buttons (==1),
      the four list states (loading/empty/error/populated),
      horizontal overflow at 390, table row height (40px), and
      contrast of muted/secondary text on its actual background
      (>=4.5:1 body, >=3:1 for >=18px)
  * collects console errors, page exceptions and failed requests

It starts nothing but the browser and its own CDP connection: point it at a
preview server that is already running.

    python3 tools/ui-preview/serve.py --port 20316 &
    python3 tools/ui-preview/matrix.py --port 20316
    python3 tools/ui-preview/matrix.py --port 20316 --keyboard
    python3 tools/ui-preview/matrix.py --port 20316 --only providers,logs

Outputs: PNGs + matrix.json + SUMMARY.md in --out (default ~/bench/ui/matrix).
Exit code is 0 unless the harness itself failed; look at the report for verdicts.

Note on deep links: the static preview server 404s `/dashboard/<page>`, so the
matrix navigates the way a user does, by clicking the sidebar anchor. That also
exercises the router.
"""
from __future__ import annotations

import argparse
import asyncio
import base64
import json
import os
import re
import shutil
import statistics
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

try:
    import websockets
except ImportError:  # pragma: no cover
    sys.exit("needs the `websockets` python package (pip install websockets)")

WIDTHS = [(1440, 1000), (390, 844)]

MUTED = (161, 161, 170)      # --color-muted / #a1a1aa
SURFACE = (22, 27, 34)       # --color-surface / #161b22
INK = (230, 230, 239)
COPPER = (229, 172, 130)     # --color-primary / #e5ac82


# ───────────────────────── CDP client ─────────────────────────
class CDP:
    def __init__(self, ws_url: str):
        self.ws_url = ws_url
        self.ws = None
        self.next_id = 0
        self.pending: dict[int, asyncio.Future] = {}
        self.events: list[dict] = []
        self.reader: asyncio.Task | None = None

    async def __aenter__(self):
        self.ws = await websockets.connect(self.ws_url, max_size=64 * 1024 * 1024)
        self.reader = asyncio.create_task(self._read_loop())
        return self

    async def __aexit__(self, *exc):
        if self.reader:
            self.reader.cancel()
        await self.ws.close()

    async def _read_loop(self):
        try:
            async for raw in self.ws:
                msg = json.loads(raw)
                if "id" in msg:
                    fut = self.pending.pop(msg["id"], None)
                    if fut and not fut.done():
                        if "error" in msg:
                            fut.set_exception(RuntimeError(str(msg["error"])))
                        else:
                            fut.set_result(msg.get("result", {}))
                else:
                    self.events.append(msg)
        except (asyncio.CancelledError, websockets.ConnectionClosed):
            pass

    async def call(self, method: str, **params):
        self.next_id += 1
        mid = self.next_id
        fut = asyncio.get_event_loop().create_future()
        self.pending[mid] = fut
        await self.ws.send(json.dumps({"id": mid, "method": method, "params": params}))
        return await asyncio.wait_for(fut, timeout=30)

    async def js(self, expr: str, timeout: float = 20.0):
        """Evaluate `expr` (a function body or expression) and return its value."""
        res = await asyncio.wait_for(
            self.call(
                "Runtime.evaluate",
                expression=expr,
                returnByValue=True,
                awaitPromise=True,
                userGesture=True,
            ),
            timeout=timeout,
        )
        if "exceptionDetails" in res:
            det = res["exceptionDetails"]
            txt = (det.get("exception") or {}).get("description") or det.get("text")
            raise RuntimeError(f"JS failed: {txt}")
        return (res.get("result") or {}).get("value")

    def take_events(self) -> list[dict]:
        out, self.events = self.events, []
        return out


def find_chrome() -> str:
    for cand in (
        os.environ.get("CHROME"),
        "/usr/sbin/chromium",
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
        "/usr/bin/chromium",
    ):
        if not cand:
            continue
        p = shutil.which(cand) if not cand.startswith("/") else (cand if Path(cand).exists() else None)
        if p:
            return p
    sys.exit("no chromium/chrome binary found; set CHROME=/path/to/chrome")


def launch_chrome(port: int, user_data_dir: Path) -> subprocess.Popen:
    user_data_dir.mkdir(parents=True, exist_ok=True)
    args = [
        find_chrome(),
        "--headless=new",
        f"--remote-debugging-port={port}",
        f"--user-data-dir={user_data_dir}",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-gpu",
        "--disable-dev-shm-usage",
        # The default command line hangs in this container: chrome blocks on the
        # freedesktop secret service (no keyring), and the renderer never ACKs a
        # navigation, so Page.navigate and Runtime.evaluate both time out.
        "--password-store=basic",
        "--disable-background-networking",
        "--disable-component-update",
        "--disable-default-apps",
        "--disable-sync",
        "--disable-features=Translate",
        "--ozone-platform=headless",
        "--ozone-override-screen-size=1440,1000",
        # a system proxy would make 127.0.0.1 hang too
        "--no-proxy-server",
        "--proxy-bypass-list=*",
        "--hide-scrollbars",
        "--force-device-scale-factor=1",
        "about:blank",
    ]
    return subprocess.Popen(args, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


async def wait_cdp(port: int, timeout: float = 20.0) -> str:
    """Return the websocket URL of a *page* target (the browser target has no
    Page/Runtime domains)."""
    deadline = time.time() + timeout
    list_url = f"http://127.0.0.1:{port}/json/list"
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(list_url, timeout=1) as fh:
                targets = json.loads(fh.read())
            for t in targets:
                if t.get("type") == "page" and t.get("webSocketDebuggerUrl"):
                    return t["webSocketDebuggerUrl"]
        except Exception:
            pass
        await asyncio.sleep(0.25)
    raise RuntimeError(f"CDP on :{port} never came up")


# ───────────────────────── measurement JS ─────────────────────────
PROBE_JS = r"""
(() => {
  const root = document.querySelector('#page');
  if (!root) return {error: 'no #page'};
  const vis = (el) => {
    const r = el.getBoundingClientRect();
    const cs = getComputedStyle(el);
    return r.width > 1 && r.height > 1 && cs.visibility !== 'hidden' &&
           cs.display !== 'none' && Number(cs.opacity) > 0.05;
  };
  const parse = (c) => {
    if (!c) return null;
    const m = c.match(/rgba?\(([^)]+)\)/);
    if (!m) return null;
    const p = m[1].split(/[\s,\/]+/).filter(Boolean).map(Number);
    if (p.length < 3 || p.some(n => Number.isNaN(n))) return null;
    return {r: p[0], g: p[1], b: p[2], a: p.length > 3 ? p[3] : 1};
  };
  const lum = (c) => {
    const f = (v) => { v /= 255; return v <= 0.03928 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4); };
    return 0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b);
  };
  const ratio = (a, b) => {
    const l1 = lum(a), l2 = lum(b);
    return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
  };
  const over = (top, bot) => ({
    r: top.r * top.a + bot.r * (1 - top.a),
    g: top.g * top.a + bot.g * (1 - top.a),
    b: top.b * top.a + bot.b * (1 - top.a),
    a: 1,
  });
  const hex = (h) => {
    h = h.replace('#', '');
    if (h.length === 3) h = h.split('').map(c => c + c).join('');
    if (h.length !== 6) return null;
    return {r: parseInt(h.slice(0, 2), 16), g: parseInt(h.slice(2, 4), 16), b: parseInt(h.slice(4, 6), 16), a: 1};
  };
  // First paint stop of a gradient, so a copper/violet filled button is not
  // measured against the card behind it (that produced 1.07:1 false alarms).
  const gradColor = (cs) => {
    const gi = cs.backgroundImage;
    if (!gi || gi === 'none' || !/gradient/.test(gi)) return null;
    const m = gi.match(/rgba?\([^)]+\)|#[0-9a-fA-F]{3,8}/g);
    if (!m || !m.length) return null;
    const raw = m[0];
    return raw[0] === '#' ? hex(raw) : parse(raw);
  };
  const rootBg = parse(getComputedStyle(document.body).backgroundColor) || {r: 11, g: 14, b: 20, a: 1};
  const bgCache = new Map();
  const bgOf = (el) => {
    if (bgCache.has(el)) return bgCache.get(el);
    const stack = [];
    for (let n = el; n && n !== document.documentElement; n = n.parentElement) {
      const cs = getComputedStyle(n);
      const c = parse(cs.backgroundColor);
      if (c && c.a > 0.02) stack.push(c);
      else {
        const g = gradColor(cs);
        if (g && g.a > 0.02) stack.push({...g, a: 1});
      }
      if (stack.length && stack[stack.length - 1].a >= 0.99) break;
    }
    let acc = rootBg.a >= 0.99 ? rootBg : {r: 11, g: 14, b: 20, a: 1};
    for (let i = stack.length - 1; i >= 0; i--) acc = over(stack[i], acc);
    bgCache.set(el, acc);
    return acc;
  };
  const sel = (el) => {
    let s = el.tagName.toLowerCase();
    if (el.id) s += '#' + el.id;
    if (el.classList && el.classList.length) s += '.' + [...el.classList].slice(0, 3).join('.');
    return s;
  };

  // ---- controls and their rows -------------------------------------
  const controls = [...root.querySelectorAll('button, input, select, textarea, [role=button], a[href], summary')]
    .filter(vis);
  const bands = [];
  for (const c of controls) {
    const r = c.getBoundingClientRect();
    const mid = r.top + r.height / 2;
    let b = bands.find(b => Math.abs(b.mid - mid) <= 8);
    if (!b) { b = {mid, top: r.top, items: []}; bands.push(b); }
    b.items.push(c);
  }
  bands.sort((a, b) => a.top - b.top);
  // First real content block: everything above it is the page header/toolbar.
  const contentMarks = [...root.querySelectorAll(
      'table, tbody, ul, ol, .card, .ui-card, .panel, [class*=panel], [class*=list], [class*=table]')]
    .filter(vis).map(e => e.getBoundingClientRect().top).filter(t => t > 30);
  const contentTop = contentMarks.length ? Math.min(...contentMarks) : Infinity;
  // No content block at all (pure empty-state page): count the control rows in
  // the top 600 px, which is where a toolbar would be.
  const headerBands = bands.filter(
    b => b.items.length >= 2 && b.top < (contentTop === Infinity ? 600 : contentTop - 2)
  );

  const pillSel = '[class*=pill], [class*=chip], [class*=tag]:not(td), [class*=filter-btn], ' +
                  'button[aria-pressed], .segmented > *, [data-pill]';
  const pills = [...root.querySelectorAll(pillSel)].filter(vis);
  const pillRowMax = Math.max(0, ...bands.map(b => b.items.filter(i => i.matches(pillSel)).length));
  const emptyEl = [...root.querySelectorAll('[class*=empty]')].filter(vis)[0] || null;
  const rounded = controls.filter(c => {
    const cs = getComputedStyle(c);
    const r = c.getBoundingClientRect();
    const rad = parseFloat(cs.borderTopLeftRadius) || 0;
    return rad >= Math.min(r.height / 2, 999) - 0.5 && rad >= 10 && r.width < 220;
  });
  const maxBand = Math.max(0, ...bands.map(b => b.items.length));

  // ---- primary buttons: filled accent -------------------------------
  // "One primary button per view, copper fill". Measure the fill of every
  // button-ish control: solid background or gradient, excluding surfaces,
  // borderless ghost buttons and text-only links.
  const isCopper = (c) => c && c.a > 0.5 && c.r > 200 && c.g > 140 && c.g < 200 && c.b > 95 && c.b < 160;
  const toHex = (c) => '#' + [c.r, c.g, c.b].map(v => Math.round(v).toString(16).padStart(2, '0')).join('');
  const fillOf = (el) => {
    const cs = getComputedStyle(el);
    const bg = parse(cs.backgroundColor);
    if (bg && bg.a > 0.15) return {c: bg, kind: 'solid'};
    const g = gradColor(cs);
    if (g) return {c: {...g, a: 1}, kind: 'gradient'};
    return null;
  };
  const buttonish = [...root.querySelectorAll('button, a[href], [role=button]')].filter(vis)
    .filter(c => !c.matches('[class*=tag], [class*=pill], [class*=chip], [class*=badge]'));
  const filledButtons = buttonish
    .map(c => ({el: c, fill: fillOf(c)}))
    .filter(x => x.fill && (x.el.textContent || '').trim().length > 0);
  const filled = filledButtons
    .filter(x => !(x.fill.c.r < 30 && x.fill.c.g < 34 && x.fill.c.b < 44))  // bg/surface fills are not accents
    .map(x => ({label: (x.el.textContent || '').trim().slice(0, 30), hex: toHex(x.fill.c), copper: isCopper(x.fill.c), kind: x.fill.kind}));
  const primary = filled.filter(f => f.copper);

  // ---- states -------------------------------------------------------
  const stateProbe = {
    skeleton: !!root.querySelector('[class*=skeleton], [class*=shimmer], [class*=loading], [aria-busy=true], [class*=spinner]'),
    empty: !!root.querySelector('[class*=empty], [class*=na-note], [class*=placeholder]'),
    error: !!root.querySelector('[class*=error], [class*=s-err], [role=alert], [class*=fail]'),
    retry: [...root.querySelectorAll('button, a')].some(b => /retry|try again|reload/i.test(b.textContent || '')),
    rows: root.querySelectorAll('table tbody tr').length,
    cards: root.querySelectorAll('.card, .ui-card').length,
    items: root.querySelectorAll('li, [class*=row]').length,
  };

  // ---- table row heights -------------------------------------------
  const trs = [...root.querySelectorAll('table tbody tr')].filter(vis);
  const heights = trs.map(t => t.getBoundingClientRect().height).filter(h => h > 0);
  const rowHeight = heights.length ? Math.round(statistics_median(heights)) : null;
  function statistics_median(a) { const s = [...a].sort((x, y) => x - y); const m = Math.floor(s.length / 2);
    return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2; }

  // ---- contrast -----------------------------------------------------
  const textEls = [...root.querySelectorAll('*')].filter(el => {
    if (!vis(el)) return false;
    const direct = [...el.childNodes].some(n => n.nodeType === 3 && n.textContent.trim().length > 1);
    return direct;
  });
  const samples = [];
  for (const el of textEls) {
    const cs = getComputedStyle(el);
    const fg = parse(cs.color);
    if (!fg) continue;
    const bg = bgOf(el);
    const size = parseFloat(cs.fontSize) || 14;
    const bold = Number(cs.fontWeight) >= 600;
    const need = size >= 24 || (size >= 18.66 && bold) ? 3.0 : 4.5;
    const r = ratio(fg, bg);
    const isMuted = Math.abs(fg.r - 161) < 6 && Math.abs(fg.g - 161) < 6 && Math.abs(fg.b - 170) < 6;
    samples.push({
      sel: sel(el),
      text: (el.textContent || '').trim().slice(0, 60),
      fg: `rgb(${Math.round(fg.r)},${Math.round(fg.g)},${Math.round(fg.b)})`,
      bg: `rgb(${Math.round(bg.r)},${Math.round(bg.g)},${Math.round(bg.b)})`,
      size, ratio: Math.round(r * 100) / 100, need,
      muted: isMuted,
      fail: r + 1e-9 < need,
    });
  }
  const worst = samples.slice().sort((a, b) => a.ratio - b.ratio).slice(0, 5);
  const fails = samples.filter(s => s.fail);
  const mutedSamples = samples.filter(s => s.muted);
  const mutedMin = mutedSamples.length ? Math.min(...mutedSamples.map(s => s.ratio)) : null;

  const cs0 = getComputedStyle(root);
  return {
    page_title: (document.querySelector('#page-title') || {}).textContent || '',
    page_sub: (document.querySelector('#page-sub') || {}).textContent || '',
    page_bytes: root.innerHTML.length,
    page_height: Math.round(root.getBoundingClientRect().height),
    doc_scroll_w: document.documentElement.scrollWidth,
    inner_w: window.innerWidth,
    overflow_px: document.documentElement.scrollWidth - window.innerWidth,
    page_overflow_px: root.scrollWidth - root.clientWidth,
    overflow_els: [...root.querySelectorAll('*')].filter(e => {
      const r = e.getBoundingClientRect();
      return r.right > window.innerWidth + 1 && r.width > 0;
    }).slice(0, 6).map(e => ({sel: sel(e), right: Math.round(e.getBoundingClientRect().right)})),
    controls: controls.length,
    control_bands: bands.length,
    control_bands_desc: bands.slice(0, 6).map(b => ({
      top: Math.round(b.top), n: b.items.length,
      labels: b.items.slice(0, 6).map(i => (i.textContent || i.value || i.getAttribute('aria-label') || i.tagName).trim().slice(0, 24)),
    })),
    header_bands: headerBands.length,
    header_bands_desc: headerBands.slice(0, 8).map(b => ({
      top: Math.round(b.top), n: b.items.length,
      labels: b.items.slice(0, 8).map(i => (i.textContent || i.value || i.getAttribute('aria-label') || i.tagName).trim().slice(0, 20)),
    })),
    content_top: contentTop === Infinity ? null : Math.round(contentTop),
    toolbar_candidate_bands: bands.filter(b => b.items.length >= 2).length,
    pills: pills.length,
    pills_in_one_row: pillRowMax,
    small_rounded_controls: rounded.length,
    max_controls_in_band: maxBand,
    primary_buttons: primary.length,
    primary_labels: primary.map(p => p.label),
    filled_buttons: filled.length,
    filled_buttons_desc: filled.slice(0, 8),
    empty_state_height: emptyEl ? Math.round(emptyEl.getBoundingClientRect().height) : null,
    panels: root.querySelectorAll('.panel, .ui-card, .card, .qs-card').length,
    states: stateProbe,
    row_height: rowHeight,
    table_rows_measured: heights.length,
    contrast: {
      sampled: samples.length,
      fails: fails.length,
      muted_min: mutedMin,
      worst: worst.map(w => ({...w, text: w.text})),
      failing: fails.slice(0, 8).map(f => ({sel: f.sel, text: f.text, ratio: f.ratio, need: f.need, fg: f.fg, bg: f.bg, size: f.size})),
    },
    body_pad: cs0.padding,
  };
})()
"""

NAV_JS = r"""
(() => [...document.querySelectorAll('a[data-page]')].map(a => ({
  page: a.dataset.page,
  item: a.dataset.itemId || '',
  href: a.getAttribute('href') || '',
  label: (a.textContent || '').trim().replace(/\s+/g, ' '),
  visible: a.getBoundingClientRect().width > 1,
})))()
"""

CLICK_JS = r"""
(() => {
  const id = %s;
  const a = document.querySelector('a[data-page][data-item-id="' + id + '"]');
  if (!a) return false;
  a.click();
  return true;
})()
"""

SETTLE_JS = r"""
(() => {
  const p = document.querySelector('#page');
  return p ? p.innerHTML.length : -1;
})()
"""


def slug(s: str) -> str:
    return re.sub(r"[^a-z0-9._-]+", "-", s.lower()).strip("-") or "page"


async def settle(cdp: CDP, expect_title: str | None = None, timeout: float = 8.0):
    """Wait until #page stops changing, then a beat for async() fills."""
    deadline = time.time() + timeout
    last = None
    stable = 0
    while time.time() < deadline:
        try:
            n = await cdp.js(SETTLE_JS)
        except Exception:
            n = -1
        title = await cdp.js("(document.querySelector('#page-title')||{}).textContent||''")
        if n == last and n and n > 0:
            stable += 1
            if stable >= 2:
                break
        else:
            stable = 0
        last = n
        await asyncio.sleep(0.15)
    await asyncio.sleep(0.35)


def summarize_console(events: list[dict]) -> list[str]:
    out = []
    for ev in events:
        m = ev.get("method")
        p = ev.get("params", {})
        if m == "Runtime.consoleAPICalled" and p.get("type") == "error":
            args = " ".join(
                str(a.get("value", a.get("description", a.get("type", "")))) for a in p.get("args", [])
            )
            out.append(f"console.error: {args[:300]}")
        elif m == "Runtime.exceptionThrown":
            d = p.get("exceptionDetails", {})
            out.append("exception: " + str((d.get("exception") or {}).get("description") or d.get("text"))[:300])
        elif m == "Log.entryAdded":
            e = p.get("entry", {})
            if e.get("level") == "error":
                out.append(f"{e.get('source')}: {e.get('text', '')[:200]} {e.get('url', '')}".strip())
    # de-dupe, keep order
    seen, uniq = set(), []
    for e in out:
        if e not in seen:
            seen.add(e)
            uniq.append(e)
    return uniq


async def goto_home(cdp: CDP, base: str, width: int, height: int):
    await cdp.call(
        "Emulation.setDeviceMetricsOverride",
        width=width, height=height, deviceScaleFactor=1, mobile=(width < 600),
    )
    await cdp.call("Page.navigate", url=f"{base}/dashboard")
    await asyncio.sleep(0.2)
    # app boots async; wait for #page to have content
    deadline = time.time() + 12
    while time.time() < deadline:
        try:
            ok = await cdp.js("!!(document.querySelector('#page') && document.querySelector('#page').innerHTML.length > 40)")
        except Exception:
            ok = False
        if ok:
            break
        await asyncio.sleep(0.2)
    await settle(cdp)


async def shoot(cdp: CDP, path: Path) -> int:
    res = await cdp.call("Page.captureScreenshot", format="png", captureBeyondViewport=False)
    data = base64.b64decode(res["data"])
    path.write_bytes(data)
    return len(data)


async def keyboard_pass(cdp: CDP, pages: list[dict], out: dict):
    """Tab order, focus visibility, Esc, Ctrl-K, trap detection."""
    report = {"pages": {}, "ctrl_k": None, "esc": None}

    async def press(key: str, code: str, vk: int, mods: int = 0):
        for typ in ("rawKeyDown", "keyUp"):
            await cdp.call("Input.dispatchKeyEvent", type=typ, key=key, code=code,
                           windowsVirtualKeyCode=vk, nativeVirtualKeyCode=vk, modifiers=mods)
        await asyncio.sleep(0.05)

    async def active():
        return await cdp.js(r"""
        (() => {
          const el = document.activeElement;
          if (!el || el === document.body) return {tag: 'body'};
          const cs = getComputedStyle(el);
          const r = el.getBoundingClientRect();
          return {
            tag: el.tagName.toLowerCase(),
            id: el.id || '',
            cls: (el.className && typeof el.className === 'string') ? el.className.slice(0, 60) : '',
            label: (el.textContent || el.getAttribute('aria-label') || el.placeholder || '').trim().slice(0, 40),
            in_page: !!el.closest('#page'),
            in_sidebar: !!el.closest('#sidebar'),
            in_topbar: !!el.closest('#topbar'),
            outline: cs.outlineStyle + ' ' + cs.outlineWidth + ' ' + cs.outlineColor,
            shadow: cs.boxShadow,
            focus_visible: el.matches(':focus-visible'),
            w: Math.round(r.width), h: Math.round(r.height), top: Math.round(r.top),
          };
        })()
        """)

    for pg in pages:
        await cdp.js(CLICK_JS % json.dumps(pg["item"]))
        await settle(cdp)
        await cdp.js("document.activeElement && document.activeElement.blur(); 1")
        seq = []
        for _ in range(45):
            await press("Tab", "Tab", 9)
            seq.append(await active())
        # control ordering: a focus stop is "logical" if it does not jump backwards
        # between regions (sidebar -> topbar -> page) more than twice
        regions = [("sidebar" if s.get("in_sidebar") else "topbar" if s.get("in_topbar") else
                    "page" if s.get("in_page") else "other") for s in seq]
        flips = sum(1 for a, b in zip(regions, regions[1:]) if a != b)
        no_ring = [s for s in seq if s.get("tag") not in ("body",) and
                   (s.get("outline", "").startswith("none") or s.get("outline", "").endswith("0px"))
                   and s.get("shadow", "none") == "none"]
        seen = []
        for s in seq:
            key = (s.get("tag"), s.get("id"), s.get("cls"), s.get("label"))
            if not seen or seen[-1] != key:
                seen.append(key)
        report["pages"][pg["page"] + "/" + pg["item"]] = {
            "stops": len([s for s in seq if s.get("tag") != "body"]),
            "region_flips": flips,
            "regions": "".join(r[0].upper() for r in regions),
            "no_focus_ring": len(no_ring),
            "no_focus_ring_samples": no_ring[:5],
            "trail": [f"{s.get('tag')}#{s.get('id')}.{s.get('cls','')[:18]}" for s in seq[:22]],
        }

    # Esc closes an open overlay: use the command palette, which every page has.
    # The palette is its own overlay (not #modal), so measure the element the
    # palette actually mounts: its input, then the container it sits in.
    # The palette stays mounted but collapses to 0x0 when dismissed, so the
    # input's box is the open/closed signal (its wrapper's display never changes).
    pal_state = """(() => {
      const inp = document.querySelector('#shell-pal-input, [class*=pal] input');
      if (!inp) return 'absent';
      const r = inp.getBoundingClientRect();
      return r.height > 2 && r.width > 2 ? 'open' : 'closed';
    })()"""
    await press("k", "KeyK", 75, mods=2)
    await asyncio.sleep(0.6)
    before = await cdp.js(pal_state)
    await press("Escape", "Escape", 27)
    await asyncio.sleep(0.5)
    after = await cdp.js(pal_state)
    report["esc"] = {"overlay": "command palette", "before": before, "after": after,
                     "closed": before == "open" and after == "closed"}

    # Ctrl-K opens the palette
    await press("Escape", "Escape", 27)
    await cdp.js("document.activeElement && document.activeElement.blur(); 1")
    before_count = await cdp.js("document.querySelectorAll('[role=dialog], #modal, .palette, #palette').length")
    await press("k", "KeyK", 75, mods=2)  # 2 = ctrl
    await asyncio.sleep(0.6)
    state = await cdp.js(r"""
    (() => {
      const m = document.querySelector('#modal');
      const dlg = document.querySelector('[role=dialog], .palette, #palette, .cmdk');
      return {
        modal_display: m ? getComputedStyle(m).display : 'missing',
        has_dialog: !!dlg,
        has_input: !!(dlg && dlg.querySelector('input')),
        active: document.activeElement ? document.activeElement.tagName + '#' + document.activeElement.id : '',
      };
    })()
    """)
    state = state or {}
    report["ctrl_k"] = {"before_overlays": before_count, **state,
                        "opens": state.get("modal_display") not in ("none", "missing") or state.get("has_dialog")}
    out["keyboard"] = report


async def run(args):
    base = f"http://127.0.0.1:{args.port}"
    outdir = Path(os.path.expanduser(args.out))
    outdir.mkdir(parents=True, exist_ok=True)

    proc = None
    cdp_port = args.cdp_port
    ws_url = None
    if cdp_port:
        try:
            ws_url = await wait_cdp(cdp_port, timeout=2)
        except Exception:
            ws_url = None
    if ws_url is None:
        cdp_port = args.cdp_port or 20933
        proc = launch_chrome(cdp_port, Path(os.path.expanduser("~/.hermes/cache/scratch/matrix-chrome")))
        ws_url = await wait_cdp(cdp_port)

    async with CDP(ws_url) as cdp:
        await cdp.call("Page.enable")
        await cdp.call("Runtime.enable")
        await cdp.call("Log.enable")
        await cdp.call("Network.enable")
        await cdp.call(
            "Emulation.setDeviceMetricsOverride",
            width=1440, height=1000, deviceScaleFactor=1, mobile=False,
        )
        await cdp.call("Page.navigate", url=f"{base}/dashboard")
        await asyncio.sleep(1.0)
        await cdp.js("localStorage.setItem('omniroute_session', 'preview-token'); 1")
        await cdp.call("Page.navigate", url=f"{base}/dashboard")
        await asyncio.sleep(1.5)

        nav = await cdp.js(NAV_JS) or []
        nav = [n for n in nav if n.get("page") and n.get("item")]
        # de-dupe entries that point at the same item id
        seen, pages = set(), []
        for n in nav:
            if n["item"] in seen:
                continue
            seen.add(n["item"])
            pages.append(n)
        if args.only:
            want = {w.strip() for w in args.only.split(",") if w.strip()}
            pages = [p for p in pages if p["page"] in want or p["item"] in want]

        head = await cdp.js("(() => { try { return document.title; } catch(e) { return ''; } })()")
        results = []
        if args.keyboard_only:
            pages = pages
        for i, pg in enumerate([] if args.keyboard_only else pages, 1):
            rec = {"page": pg["page"], "item": pg["item"], "label": pg["label"],
                   "path": pg["href"], "shots": {}, "m": {}, "errors": {}}
            for (w, h) in WIDTHS:
                await goto_home(cdp, base, w, h)
                cdp.take_events()  # drop boot noise, keep what the page itself logs
                clicked = await cdp.js(CLICK_JS % json.dumps(pg["item"]))
                await settle(cdp)
                metrics = await cdp.js(PROBE_JS)
                await asyncio.sleep(0.25)
                events = cdp.take_events()
                errs = summarize_console(events)
                shot = outdir / f"{slug(pg['page'])}-{slug(pg['item'])}-{w}x{h}.png"
                size = await shoot(cdp, shot)
                rec["shots"][f"{w}x{h}"] = {"file": str(shot), "bytes": size}
                rec["m"][f"{w}x{h}"] = metrics
                rec["errors"][f"{w}x{h}"] = errs
            results.append(rec)
            m1 = rec["m"].get("1440x1000") or {}
            m2 = rec["m"].get("390x844") or {}
            print(
                f"{i:2d}/{len(pages)} {pg['page'][:14]:14s} {pg['item'][:20]:20s} "
                f"{str((rec['shots']['1440x1000']['bytes'] // 1024)) + 'k':>5s} "
                f"bytes={m1.get('page_bytes', 0):>6} "
                f"tb={m1.get('header_bands', '?')} pill={m1.get('pills', '?')} "
                f"pri={m1.get('primary_buttons', '?')} ovf390={m2.get('overflow_px', '?')} "
                f"err={len(rec['errors']['1440x1000']) + len(rec['errors']['390x844'])}",
                flush=True,
            )

        keyboard = {}
        if args.keyboard or args.keyboard_only:
            await goto_home(cdp, base, 1440, 1000)
            kv = dict(results=results)
            await keyboard_pass(cdp, pages[:args.kb_pages], kv)
            keyboard = kv.get("keyboard", {})

    if proc:
        proc.terminate()

    payload = {
        "generated": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "base": base,
        "widths": WIDTHS,
        "git_head": args.head or "",
        "nav_entries": len(nav),
        "pages": results,
        "keyboard": keyboard,
    }
    (outdir / "matrix.json").write_text(json.dumps(payload, indent=1))
    (outdir / "SUMMARY.md").write_text(render_markdown(payload))
    print(f"\nwrote {outdir/'matrix.json'}, {outdir/'SUMMARY.md'}, {len(results)*2} screenshots")
    return payload


def render_markdown(p: dict) -> str:
    lines = [f"# UI matrix — {p['generated']}", "",
             f"nav entries: {p['nav_entries']}, distinct items: {len(p['pages'])}", "",
             "| page | item | path | 1440 png | 390 png | bytes | toolbar rows | pills | primary | 390 ovf | errs | contrast min |",
             "|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for r in p["pages"]:
        a = r["m"].get("1440x1000", {})
        b = r["m"].get("390x844", {})
        cmin = min([x for x in (a.get("contrast", {}).get("muted_min"), b.get("contrast", {}).get("muted_min")) if x] or [0])
        errs = len(r["errors"].get("1440x1000", [])) + len(r["errors"].get("390x844", []))
        lines.append(
            f"| {r['page']} | {r['item']} | `{r['path']}` | {r['shots']['1440x1000']['bytes']//1024}K | "
            f"{r['shots']['390x844']['bytes']//1024}K | {a.get('page_bytes', 0)} | {a.get('header_bands', '?')} | "
            f"{a.get('pills', '?')} | {a.get('primary_buttons', '?')} | {b.get('overflow_px', '?')} | {errs} | "
            f"{cmin:.2f} |"
        )
    return "\n".join(lines) + "\n"


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--port", type=int, default=20316, help="preview server port (serve.py)")
    ap.add_argument("--out", default="~/bench/ui/matrix", help="output directory")
    ap.add_argument("--only", default="", help="comma separated page ids or item ids")
    ap.add_argument("--cdp-port", type=int, default=0, help="attach to an existing chrome CDP port")
    ap.add_argument("--keyboard", action="store_true", help="also run the keyboard/focus pass")
    ap.add_argument("--keyboard-only", action="store_true", help="skip the screenshot matrix, run only the keyboard pass")
    ap.add_argument("--kb-pages", type=int, default=4, help="how many pages the keyboard pass walks")
    ap.add_argument("--head", default="", help="git HEAD sha to record")
    args = ap.parse_args()
    asyncio.run(run(args))


if __name__ == "__main__":
    main()
