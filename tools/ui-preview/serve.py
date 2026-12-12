#!/usr/bin/env python3
"""Static preview server for the dashboard assets, with a stub /v1 API.

The dashboard is embedded into the binary at compile time, so iterating on it
normally needs a cargo build. This serves `src/server/dashboard_assets` straight
off disk and answers every `/v1/*` call with a fixture (or `{}`), so a page can
be opened in a browser, screenshotted and diffed without touching the build.

Usage:
    python3 tools/ui-preview/serve.py [--port 20310] [--fixtures path.json]

Unknown API paths are appended to <tmp>/ui-preview-missing.log so we learn what
a page actually asks for before writing its fixture.
"""
import argparse
import json
import os
import sys
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
ASSETS = ROOT / "src" / "server" / "dashboard_assets"
MISSING_LOG = Path(os.environ.get("TMPDIR", "/tmp")) / "ui-preview-missing.log"
FIXTURES = Path(__file__).resolve().parent / "fixtures.json"

FALLBACK = {}


class Handler(SimpleHTTPRequestHandler):
    fixtures: dict = {}

    def __init__(self, *a, **kw):
        super().__init__(*a, directory=str(ASSETS), **kw)

    # ---- helpers -------------------------------------------------------
    def _json(self, obj, code=200):
        body = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.send_header("cache-control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def _fixture(self, path):
        """Longest-prefix match, so /v1/logs?x=1 and /v1/logs/42 both hit."""
        clean = path.split("?")[0].rstrip("/")
        if clean in self.fixtures:
            return self.fixtures[clean]
        best, best_len = None, -1
        for key, val in self.fixtures.items():
            if clean.startswith(key) and len(key) > best_len:
                best, best_len = val, len(key)
        return best

    # ---- routes --------------------------------------------------------
    def do_GET(self):
        path = self.path.split("?")[0]
        if path in ("/healthz", "/api/health", "/v1/health"):
            return self._json({"ok": True, "status": "ok"})
        if path in ("/", "/dashboard", "/dashboard/"):
            self.path = "/index.html"
            return super().do_GET()
        if path.startswith("/dashboard/"):
            rel = path[len("/dashboard/"):]
            # A real asset serves from disk; anything else is a client route, and
            # the real server answers deep links with the shell so the JS router
            # can resolve them. Without this a deep link 404s and every audit
            # has to click through the sidebar instead of navigating.
            if (ASSETS / rel).is_file():
                self.path = "/" + rel
            else:
                self.path = "/index.html"
            return super().do_GET()
        if path.startswith("/v1/") or path.startswith("/api/"):
            if path == "/v1/auth/me":
                return self._json({"id": "preview", "email": "preview@localhost",
                                   "role": "admin", "password_change_required": False})
            hit = self._fixture(path)
            if hit is not None:
                return self._json(hit)
            with MISSING_LOG.open("a") as fh:
                fh.write(f"GET {path}\n")
            return self._json(FALLBACK)
        return super().do_GET()

    def do_POST(self):
        path = self.path.split("?")[0]
        length = int(self.headers.get("content-length") or 0)
        if length:
            self.rfile.read(length)
        if path == "/v1/auth/login":
            return self._json({"token": "preview-token", "ok": True})
        if path.startswith("/v1/"):
            hit = self._fixture(path)
            if hit is not None:
                return self._json(hit)
            with MISSING_LOG.open("a") as fh:
                fh.write(f"POST {path}\n")
            return self._json({"ok": True})
        self._json({"ok": True})

    def do_PATCH(self):
        self.do_POST()

    def do_PUT(self):
        self.do_POST()

    def do_DELETE(self):
        self.do_POST()

    def end_headers(self):
        # No-store on every response: the browser's heuristic caching of
        # dashboard_assets made a fixed bug look unfixed for an hour.
        self.send_header("Cache-Control", "no-store, must-revalidate")
        super().end_headers()

    def log_message(self, fmt, *args):
        sys.stderr.write("%s %s\n" % (self.command, self.path))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=20310)
    ap.add_argument("--fixtures", default=str(FIXTURES))
    args = ap.parse_args()

    fx = Path(args.fixtures)
    merged = {}
    # One fixtures file per lane keeps parallel workers from editing the same
    # file; merge them here so a single preview instance renders every page with
    # data. An explicit --fixtures path wins over the merge.
    for path in sorted(fx.parent.glob("fixtures*.json")):
        if path == fx and fx.exists():
            continue
        try:
            merged.update(json.loads(path.read_text()))
        except json.JSONDecodeError as exc:
            print(f"skipping {path.name}: {exc}")
    if fx.exists():
        merged.update(json.loads(fx.read_text()))
    Handler.fixtures = merged
    MISSING_LOG.write_text("")

    srv = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    print(f"assets:   {ASSETS}")
    print(f"fixtures: {fx} ({len(Handler.fixtures)} keys)")
    print(f"missing:  {MISSING_LOG}")
    print(f"open:     http://127.0.0.1:{args.port}/dashboard")
    srv.serve_forever()


if __name__ == "__main__":
    main()
