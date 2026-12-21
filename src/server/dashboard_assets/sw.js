/* omniroute-rust dashboard service worker — network-first with cached shell */
const CACHE = "omniroute-dashboard-v153";
// The whole shell index.html pulls in, not just app.js/app.css: precaching
// four files left an offline reload with HTML that 404s its page modules,
// vendor imports and icon font. Every path here is served by dashboard.rs.
const SHELL = [
  "/dashboard",
  "/dashboard/app.css",
  "/dashboard/app.js",
  "/dashboard/ui/ui.css",
  "/dashboard/ui/boot.js",
  "/dashboard/ui/kit.js",
  "/dashboard/pages/providers.js",
  "/dashboard/pages/proxies.js",
  "/dashboard/pages/quota.js",
  "/dashboard/pages/settings.js",
  "/dashboard/pages/combos.js",
  "/dashboard/pages/keys.js",
  "/dashboard/pages/observability.js",
  "/dashboard/pages/shell.js",
  "/dashboard/pages/home.js",
  "/dashboard/vendor/preact.mjs",
  "/dashboard/vendor/hooks.mjs",
  "/dashboard/vendor/htm.mjs",
  "/dashboard/vendor/preact-htm.js",
  "/dashboard/fonts/material-symbols-outlined.woff2",
  "/dashboard/icon.svg",
  "/dashboard/manifest.webmanifest",
  "/dashboard/languages.json",
  "/dashboard/locales/en.json",
  "/dashboard/locales/zh-CN.json",
  "/dashboard/providers.json",
];

self.addEventListener("install", (e) => {
  // Per-file precache: addAll is atomic, so one 404 silently froze the
  // whole offline shell. Cache what succeeds; the rest stays network-only.
  e.waitUntil(caches.open(CACHE)
    .then((c) => Promise.allSettled(SHELL.map((u) => c.add(u))))
    .then(() => self.skipWaiting()));
});

self.addEventListener("activate", (e) => {
  e.waitUntil(
    caches.keys().then((keys) => Promise.all(keys.filter((k) => k.startsWith("omniroute-dashboard-") && k !== CACHE).map((k) => caches.delete(k)))).then(() => self.clients.claim())
  );
});

self.addEventListener("fetch", (e) => {
  const url = new URL(e.request.url);
  // Allowlist, not denylist: only dashboard shell assets are cached.
  // /healthz, /api/health, /v1, /mcp and every other API/health path must
  // hit the network, or a dead gateway replays as healthy offline and
  // authenticated responses persist past logout.
  if (e.request.method !== "GET" || url.origin !== self.location.origin
      || !(url.pathname === "/dashboard" || url.pathname.startsWith("/dashboard/"))) return;
  e.respondWith(
    fetch(e.request)
      .then((r) => {
        // Only cache successful responses: caching a 404/500 (or a login
        // redirect body) poisoned the offline shell until the next
        // CACHE version bump.
        if (r.ok) {
          const copy = r.clone();
          caches.open(CACHE).then((c) => c.put(e.request, copy));
        }
        return r;
      })
      .catch(() => caches.match(e.request).then((r) => r
        // The HTML shell is only a valid fallback for navigations; handing
        // it to a failed script/style request surfaces as a syntax error.
        || (e.request.mode === "navigate" ? caches.match("/dashboard") : Response.error())))
  );
});
