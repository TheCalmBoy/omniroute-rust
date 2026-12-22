#!/usr/bin/env python3
"""Heavy-load performance gate for omniroute-rust.

Seeds a throwaway data dir at (above) Pedro scale -- 250 provider
accounts, 10k synced models, 35 combos, 400k history rows -- boots
the real binary against a local mock upstream, then hammers every
dashboard/home endpoint plus chat dispatch (direct, streaming, and
via a combo) concurrently and fails if any p95 exceeds its budget
or peak RSS exceeds the resource budget. Pedro's mandate
2026-12-19: test every feature under heavy load before release,
pass with a breeze on barely any resources; no lags again.

Usage:
  cargo build --release
  python3 tools/load_perf.py [--binary target/release/omniroute]
                             [--accounts 250] [--history 400000]
                             [--concurrency 16] [--rounds 3]
                             [--scale 1.0] [--rss-budget-mb 150]
                             [--json out.json]

Exit 0 = all budgets met. Budgets are p95 milliseconds per endpoint
under concurrent load on CI-class hardware. The original budgets
(200-1000ms) were tightened 2026-12-19 from the first CI
perf-report artifacts (worst observed p95 across four runs:
healthz 40, dashboard 41, stats 39, models 97, providers 46,
provider-connections 73, provider-catalog 56, account-quotas 43,
quotas 33, analytics 29, stats/providers 28, logs 26, combos 26,
settings 25) to roughly 3-4x the worst observed p95 -- still a
breeze, now tight enough to catch a regression long before it
becomes a visible lag. Tighten as fixes land; never loosen to pass.
"""
import argparse
import concurrent.futures
import http.client
import http.server
import json
import os
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time

# endpoint -> p95 budget ms (concurrent, Pedro-scale seed).
# Tightened 2026-12-19 from CI artifacts: after the stampede/RSS
# fixes every p95 measured <=44ms across runs (most <=15ms), so
# budgets sit ~3x the worst observed p95 -- a regression that
# doubles latency fails, CI noise does not.
BUDGETS = {
    "/healthz": 50,
    "/dashboard": 50,
    "/v1/stats": 50,                       # home
    "/v1/provider-quotas": 50,             # home + quota page
    "/v1/combo-health": 60,                # home (35 seeded combos)
    "/v1/cache/health": 50,                # home
    "/v1/history?days=1&limit=500": 150,   # home sample, 400k rows
    "/v1/opencode-usage": 50,              # home
    "/v1/opencode-free": 60,               # home
    "/v1/models": 150,
    "/v1/providers": 80,
    "/v1/provider-connections": 100,        # providers page
    "/v1/provider-catalog": 80,
    "/v1/account-quotas": 60,              # quota page
    "/v1/quotas": 50,
    "/v1/usage/analytics?range=30d": 50,   # usage page
    "/v1/stats/providers": 50,
    "/v1/logs?limit=100": 50,              # logs page
    "/v1/combos": 50,
    "/v1/settings": 50,
}

# Chat dispatch through the mock upstream: label -> (budget ms, body).
# A multi-turn body so translation/compression/history-write costs
# are real, not a one-word toy request.
_CHAT_MESSAGES = [{"role": "system", "content": "You are a load test."}]
for _i in range(12):
    _CHAT_MESSAGES.append(
        {"role": "user", "content": f"turn {_i}: " + "context " * 60})
    _CHAT_MESSAGES.append(
        {"role": "assistant", "content": f"reply {_i}: " + "detail " * 40})
_CHAT_MESSAGES.append({"role": "user", "content": "final question?"})
CHAT_TASKS = {
    "POST /v1/chat/completions": (60, {
        "model": "openai-compatible-loadmock/load-model",
        "messages": _CHAT_MESSAGES, "max_tokens": 16}),
    "POST /v1/chat/completions (stream)": (60, {
        "model": "openai-compatible-loadmock/load-model",
        "messages": _CHAT_MESSAGES, "max_tokens": 16, "stream": True}),
    "POST /v1/chat/completions (combo)": (80, {
        "model": "combo-0",
        "messages": _CHAT_MESSAGES, "max_tokens": 16}),
}


def seed(data_dir, accounts, models_per, history_rows, mock_port):
    conns = []
    for i in range(accounts):
        conns.append({
            "id": f"conn-{i}",
            "provider": f"loadprov-{i % 40}",
            "name": f"account-{i}",
            "api_key": f"sk-load-{i}",
            "baseUrl": "https://api.load.test/v1",
            "models": [f"model-{i}-{j}" for j in range(models_per // 2)],
            "synced_models": [f"synced-{i}-{j}" for j in range(models_per // 2)],
            "enabled": True,
            "priority": i % 10,
        })
    # The one account chat dispatch actually lands on: a local mock
    # upstream, so the gate measures gateway dispatch cost, never a
    # real provider. Every other account stays unreachable-by-design
    # (background sync is disabled in the gate env, so nothing dials
    # api.load.test).
    conns.append({
        "id": "conn-loadmock",
        "provider": "openai-compatible-loadmock",
        "name": "loadmock",
        "api_key": "sk-load-mock",
        "baseUrl": f"http://127.0.0.1:{mock_port}/v1",
        # Explicit internal opt-in: legacy records pointing at a
        # loopback/LAN base without it are disabled at load
        # (R27-A), which 404'd every chat task at warm-up.
        "allowInternal": True,
        "models": ["load-model"],
        "synced_models": [],
        "enabled": True,
        "priority": 0,
    })
    with open(os.path.join(data_dir, "provider-connections.json"), "w") as f:
        json.dump(conns, f)

    # 35 managed combos matching the combo names in the seeded
    # history, so /v1/combo-health resolves real members instead of
    # answering an empty list. combo-0's first member is the mock,
    # which is what the combo chat task dispatches through.
    combos = [{
        "id": f"combo-id-{i}",
        "name": f"combo-{i}",
        "strategy": "priority",
        "providers": [
            "openai-compatible-loadmock/load-model",
            f"loadprov-{i % 40}/model-{i}-0",
        ],
        "models": [],
        "enabled": True,
    } for i in range(35)]
    with open(os.path.join(data_dir, "combos.json"), "w") as f:
        json.dump(combos, f)

    db = sqlite3.connect(os.path.join(data_dir, "history.db"))
    db.executescript(
        """
        PRAGMA journal_mode=WAL;
        CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
        INSERT INTO meta VALUES ('schema_version', '1');
        CREATE TABLE history (id INTEGER PRIMARY KEY);
        CREATE TABLE audit (id INTEGER PRIMARY KEY, ts_ms INTEGER NOT NULL,
                            action TEXT NOT NULL, detail TEXT NOT NULL,
                            ok INTEGER NOT NULL);
        """
    )
    cols = [
        ("v", "INTEGER NOT NULL DEFAULT 1"), ("seq", "INTEGER NOT NULL"),
        ("boot", "INTEGER NOT NULL"), ("ts_ms", "INTEGER NOT NULL"),
        ("model", "TEXT NOT NULL"), ("combo", "TEXT"),
        ("combo_known", "INTEGER NOT NULL DEFAULT 0"),
        ("routed_model", "TEXT"), ("provider", "TEXT"), ("account", "TEXT"),
        ("requester", "TEXT"), ("endpoint", "TEXT NOT NULL DEFAULT ''"),
        ("reasoning_effort", "TEXT"), ("client_ip", "TEXT"),
        ("status", "INTEGER NOT NULL"),
        ("latency_ms", "INTEGER NOT NULL DEFAULT 0"),
        ("tokens_saved", "INTEGER NOT NULL DEFAULT 0"),
        ("compressed", "INTEGER NOT NULL DEFAULT 0"),
        ("prompt_tokens", "INTEGER NOT NULL DEFAULT 0"),
        ("completion_tokens", "INTEGER NOT NULL DEFAULT 0"),
        ("cache_read_tokens", "INTEGER NOT NULL DEFAULT 0"),
        ("cache_write_tokens", "INTEGER NOT NULL DEFAULT 0"),
        ("reasoning_tokens", "INTEGER NOT NULL DEFAULT 0"),
        ("neurons", "REAL NOT NULL DEFAULT 0"),
        ("stream", "INTEGER NOT NULL DEFAULT 0"),
        ("selection_reason", "TEXT"), ("source_key", "TEXT"),
    ]
    for name, decl in cols:
        db.execute(f"ALTER TABLE history ADD COLUMN {name} {decl}")
    now_ms = int(time.time() * 1000)
    rows = []
    for i in range(history_rows):
        rows.append((
            i, 1, now_ms - (i % (30 * 24 * 3600)) * 1000,
            f"model-{i % 500}", f"combo-{i % 35}" if i % 3 else None,
            f"loadprov-{i % 40}", f"account-{i % accounts}",
            "/v1/chat/completions", 200 if i % 17 else 429,
            100 + i % 3000, i % 500, 1 if i % 4 else 0,
            1000 + i % 8000, 200 + i % 2000, i % 4000, 0, i % 900,
        ))
    db.executemany(
        "INSERT INTO history (seq, boot, ts_ms, model, combo, provider,"
        " account, endpoint, status, latency_ms, tokens_saved, compressed,"
        " prompt_tokens, completion_tokens, cache_read_tokens,"
        " cache_write_tokens, reasoning_tokens)"
        " VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)", rows)
    # Full production schema, not a subset: the gate measures
    # warm steady state, and seeding without the newer indexes /
    # log_facets made boot run one-time migrations (index builds
    # + facet backfill over 400k rows) whose retained arena
    # inflated warm RSS by ~60MB.
    db.executescript(
        """
        CREATE UNIQUE INDEX history_boot_seq ON history (boot, seq);
        CREATE INDEX history_ts ON history (ts_ms);
        CREATE INDEX history_provider_ts ON history (provider, ts_ms);
        CREATE INDEX history_combo_ts ON history (combo, ts_ms);
        CREATE INDEX history_status_ts ON history (status, ts_ms);
        CREATE INDEX history_endpoint_ts ON history (endpoint, ts_ms);
        CREATE INDEX history_log_facets_v2
            ON history (provider, combo, endpoint, status, stream,
                        routed_model, model, account, requester,
                        ts_ms, latency_ms);
        CREATE INDEX history_ts_cursor
            ON history (ts_ms DESC,
                        (coalesce(source_key, boot || '-' || seq)) DESC);
        CREATE UNIQUE INDEX history_source_key
            ON history (source_key) WHERE source_key IS NOT NULL;
        CREATE INDEX audit_ts ON audit (ts_ms);
        CREATE INDEX audit_action_ts ON audit (action, ts_ms);
        CREATE TABLE log_facet_counts (
            dim TEXT NOT NULL, value TEXT NOT NULL, n INTEGER NOT NULL,
            PRIMARY KEY (dim, value));
        INSERT INTO log_facet_counts
            SELECT 'provider', coalesce(nullif(provider,''),'(unrouted)'), COUNT(*) FROM history GROUP BY 2
            UNION ALL SELECT 'combo', coalesce(nullif(combo,''),'(none)'), COUNT(*) FROM history GROUP BY 2
            UNION ALL SELECT 'endpoint', coalesce(nullif(endpoint,''),'(unknown)'), COUNT(*) FROM history GROUP BY 2
            UNION ALL SELECT 'status_class', (status/100)||'xx', COUNT(*) FROM history GROUP BY 2
            UNION ALL SELECT 'stream', CASE WHEN stream!=0 THEN 'true' ELSE 'false' END, COUNT(*) FROM history GROUP BY 2
            UNION ALL SELECT 'model', coalesce(nullif(routed_model,''),nullif(model,''),'(none)'), COUNT(*) FROM history GROUP BY 2
            UNION ALL SELECT 'account', coalesce(nullif(account,''),'(none)'), COUNT(*) FROM history GROUP BY 2
            UNION ALL SELECT 'api_key', coalesce(nullif(requester,''),'(no key)'), COUNT(*) FROM history GROUP BY 2;
        CREATE VIRTUAL TABLE history_search USING fts5(
            model, routed_model, provider, combo, account, requester,
            endpoint, status, content='history', content_rowid='id',
            tokenize='trigram');
        INSERT INTO history_search(history_search) VALUES ('rebuild');
        INSERT INTO meta VALUES ('history_search_v1', '1');
        """
    )
    db.commit()
    db.close()


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


class MockUpstream(http.server.ThreadingHTTPServer):
    """Instant OpenAI-compatible upstream. Zero artificial latency:
    the gate budgets gateway overhead, and any p95 breach is ours."""

    daemon_threads = True
    # socketserver's default listen backlog is 5: at 16 concurrent
    # chat dispatches the excess SYNs waited for the 1s TCP
    # retransmit, which looked exactly like a gateway stall
    # (chat p95 1023ms, p50 6ms). Backlog + HTTP/1.1 keep-alive
    # (Content-Length is always set) make the mock invisible.
    request_queue_size = 128
    allow_reuse_address = True

    def __init__(self):
        self.hits = 0
        self._lock = threading.Lock()
        super().__init__(("127.0.0.1", 0), self._handler())

    def _handler(self):
        mock = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def setup(self):
                super().setup()
                # Small JSON replies + Nagle + delayed ACK = 40ms
                # stalls that are the mock's, not the gateway's.
                self.connection.setsockopt(
                    socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

            def log_message(self, *args):
                pass

            def _send(self, status, body, content_type="application/json"):
                data = body.encode() if isinstance(body, str) else body
                self.send_response(status)
                self.send_header("Content-Type", content_type)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def do_GET(self):
                self._send(200, json.dumps(
                    {"data": [{"id": "load-model"}]}))

            def do_POST(self):
                length = int(self.headers.get("Content-Length") or 0)
                raw = self.rfile.read(length) if length else b"{}"
                try:
                    body = json.loads(raw)
                except ValueError:
                    body = {}
                with mock._lock:
                    mock.hits += 1
                model = body.get("model", "load-model")
                if body.get("stream"):
                    chunks = [
                        {"id": "chatcmpl-load", "object":
                         "chat.completion.chunk", "created": 1,
                         "model": model, "choices": [{
                             "index": 0, "finish_reason": None,
                             "delta": {"role": "assistant",
                                       "content": "LOAD"}}]},
                        {"id": "chatcmpl-load", "object":
                         "chat.completion.chunk", "created": 1,
                         "model": model, "choices": [{
                             "index": 0, "finish_reason": "stop",
                             "delta": {}}],
                         "usage": {"prompt_tokens": 100,
                                   "completion_tokens": 5}},
                    ]
                    payload = "".join(
                        f"data: {json.dumps(c)}\n\n" for c in chunks)
                    payload += "data: [DONE]\n\n"
                    self._send(200, payload, "text/event-stream")
                else:
                    self._send(200, json.dumps({
                        "id": "chatcmpl-load", "object": "chat.completion",
                        "created": 1, "model": model,
                        "choices": [{"index": 0, "finish_reason": "stop",
                                     "message": {"role": "assistant",
                                                 "content": "LOAD-OK"}}],
                        "usage": {"prompt_tokens": 100,
                                  "completion_tokens": 5,
                                  "total_tokens": 105},
                    }))

        return Handler


def rss_mb(pid):
    try:
        with open(f"/proc/{pid}/status") as f:
            for line in f:
                if line.startswith("VmRSS:"):
                    return int(line.split()[1]) / 1024.0
    except (OSError, ValueError, IndexError):
        return None
    return None


def request(port, path, cookie=None, method="GET", body=None, timeout=30):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    headers = {}
    if cookie:
        headers["Cookie"] = cookie
    if body is not None:
        headers["Content-Type"] = "application/json"
    start = time.perf_counter()
    conn.request(method, path, body=body, headers=headers)
    resp = conn.getresponse()
    data = resp.read()
    elapsed = (time.perf_counter() - start) * 1000
    set_cookie = resp.getheader("Set-Cookie")
    conn.close()
    return resp.status, elapsed, data, set_cookie


def p95(values):
    values = sorted(values)
    return values[min(len(values) - 1, int(len(values) * 0.95))]


def import_scenario(port, cookie, rows):
    """TS sqlite import at Pedro scale: preview + apply of `rows` usage
    rows against the already-seeded history. Returns (preview_s,
    apply_s, imported). The 2026-12-20 profile: per-row index/trigger
    maintenance made apply ~20s+ at 283k rows; deferred indexes +
    batched inserts bring the pair under the budget below."""
    fd, path = tempfile.mkstemp(suffix=".sqlite")
    os.close(fd)
    try:
        conn = sqlite3.connect(path)
        conn.execute(
            "CREATE TABLE provider_connections (id TEXT PRIMARY KEY, "
            "provider TEXT, name TEXT, api_key TEXT)")
        conn.execute(
            "INSERT INTO provider_connections VALUES "
            "('imp-1','anthropic','Import','sk-import')")
        conn.execute(
            "CREATE TABLE usage_history (id INTEGER PRIMARY KEY, "
            "timestamp TEXT, provider TEXT, model TEXT, "
            "requested_model TEXT, combo_name TEXT, connection_id TEXT, "
            "endpoint TEXT, status INTEGER, latency_ms INTEGER, "
            "tokens_input INTEGER, tokens_output INTEGER, "
            "tokens_cache_read INTEGER, tokens_cache_creation INTEGER, "
            "tokens_reasoning INTEGER, tokens_compressed INTEGER)")
        conn.executemany(
            "INSERT INTO usage_history VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            [(i, f"2026-12-{(i % 28) + 1:02d}T{(i % 24):02d}:{(i % 60):02d}:00Z",
              f"prov-{i % 20}", f"model-{i % 50}", f"model-{i % 50}",
              None, f"acct-{i % 174}", "/v1/chat/completions", 200, 500,
              1000, 500, 200, 0, 0, 0) for i in range(rows)])
        conn.commit()
        conn.close()
        with open(path, "rb") as f:
            payload = f.read()
    finally:
        os.unlink(path)
    timings = []
    imported = 0
    for path_q in ("/v1/backup/inspect", "/v1/backup/restore?mode=merge"):
        start = time.perf_counter()
        status, _, data, _ = request(port, path_q, cookie, "POST", payload, timeout=300)
        timings.append(time.perf_counter() - start)
        if status != 200:
            raise RuntimeError(
                f"import {path_q} -> {status}: {data[:400]!r}")
        imported = json.loads(data).get("imported", {}).get(
            "usage_history", imported)
    return timings[0], timings[1], imported


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--binary", default="target/release/omniroute")
    ap.add_argument("--accounts", type=int, default=250)
    ap.add_argument("--models-per-account", type=int, default=40)
    ap.add_argument("--history", type=int, default=400_000)
    ap.add_argument("--concurrency", type=int, default=16)
    ap.add_argument("--rounds", type=int, default=3,
                    help="requests per endpoint per worker")
    ap.add_argument("--scale", type=float, default=1.0,
                    help="budget multiplier for slow runners")
    ap.add_argument("--rss-budget-mb", type=float, default=150.0,
                    help="peak RSS budget (Pedro resource mandate)")
    ap.add_argument("--json", default=None)
    ap.add_argument("--import-rows", type=int, default=283_166,
                    help="usage rows in the TS-import scenario")
    ap.add_argument("--import-budget-s", type=float, default=30.0,
                    help="preview+apply budget seconds (x --scale)")
    args = ap.parse_args()

    if not os.path.exists(args.binary):
        print(f"binary not found: {args.binary} (cargo build --release)",
              file=sys.stderr)
        return 2

    mock = MockUpstream()
    mock_thread = threading.Thread(target=mock.serve_forever, daemon=True)
    mock_thread.start()
    mock_port = mock.server_address[1]

    data_dir = tempfile.mkdtemp(prefix="omniroute-load-")
    print(f"seeding {args.accounts} accounts, "
          f"{args.accounts * args.models_per_account} models, "
          f"35 combos, {args.history} history rows -> {data_dir}")
    seed(data_dir, args.accounts, args.models_per_account, args.history,
         mock_port)

    port = free_port()
    # Rate pacing is policy, not performance: raise it so chat
    # dispatch measures gateway cost instead of queueing behind the
    # default 60rpm/350ms/6-concurrent limiter. Background auto-
    # updates are off so the gate is deterministic and dials nothing
    # but the mock (seeded models/quotas are already in place; the
    # opencode endpoints serve their snapshots).
    env = dict(
        os.environ,
        OMNIROUTE_DATA_DIR=data_dir,
        OMNIROUTE_REQUESTS_PER_MINUTE="1000000",
        OMNIROUTE_MIN_TIME_BETWEEN_REQUESTS_MS="0",
        OMNIROUTE_CONCURRENT_REQUESTS="1024",
        OMNIROUTE_MODEL_CATALOG_AUTOUPDATE="false",
        OMNIROUTE_OPENCODE_FREE_AUTOUPDATE="false",
        OMNIROUTE_OPENCODE_QUOTA_AUTOUPDATE="false",
        OMNIROUTE_PROVIDER_SYNC_AUTOUPDATE="false",
        OMNIROUTE_ARTIFICIAL_ANALYSIS_AUTOUPDATE="false",
    )
    # Gateway logs go to a file, never an undrained PIPE: the
    # per-request INFO log fills a 64KB pipe buffer a few hundred
    # requests into the hammer phase, after which every gateway
    # thread blocks writing its log line and the gate measures a
    # pipe deadlock instead of the gateway (2026-12-22: perf job
    # hit its 20m timeout twice on the Roxy3 integration head).
    log_path = os.path.join(data_dir, "gateway.log")
    log_file = open(log_path, "wb")
    proc = subprocess.Popen(
        [args.binary, "serve", "--port", str(port), "--no-open"],
        env=env, stdout=log_file, stderr=subprocess.STDOUT)
    try:
        deadline = time.time() + 60
        while True:
            if proc.poll() is not None:
                log_file.flush()
                with open(log_path, "rb") as f:
                    print(f.read().decode(errors="replace")[-4000:])
                return 2
            try:
                status, *_ = request(port, "/healthz")
                if status == 200:
                    break
            except OSError:
                pass
            if time.time() > deadline:
                print("gateway did not become healthy in 60s", file=sys.stderr)
                return 2
            time.sleep(0.2)

        status, _, _, set_cookie = request(
            port, "/v1/auth/login", method="POST",
            body=json.dumps({"password": "CHANGEME"}))
        if status != 200 or not set_cookie:
            print(f"login failed: {status}", file=sys.stderr)
            return 2
        cookie = set_cookie.split(";")[0]

        # (label, method, path, body, budget_ms)
        tasks = [(ep, "GET", ep, None, budget)
                 for ep, budget in BUDGETS.items()]
        tasks += [(label, "POST", "/v1/chat/completions",
                   json.dumps(body), budget)
                  for label, (budget, body) in CHAT_TASKS.items()]

        # Warm-up (JIT-free binary, but caches/pools should be hot --
        # Pedro's lags were warm-state, so gate warm-state). A warm-up
        # error means the seed/harness is broken, not a perf breach:
        # fail loudly with the body instead of counting it as load.
        rss_before_warm = rss_mb(proc.pid)
        for label, method, path, body, _ in tasks:
            status, _, data, _ = request(port, path, cookie, method, body)
            if status >= 400:
                print(f"warm-up failed: {label} -> {status}: "
                      f"{data[:500].decode(errors='replace')}",
                      file=sys.stderr)
                return 2
            rss_now = rss_mb(proc.pid)
            if rss_now and rss_before_warm:
                print(f"  warm {label:42} {len(data):>9} B  "
                      f"RSS {rss_now:.0f} MB (+{rss_now - rss_before_warm:.0f})")
                rss_before_warm = rss_now
        rss_warm = rss_mb(proc.pid)

        results = {label: [] for label, *_ in tasks}
        errors = {label: 0 for label, *_ in tasks}
        sizes = {label: 0 for label, *_ in tasks}

        def worker(_):
            for _ in range(args.rounds):
                for label, method, path, body, _ in tasks:
                    try:
                        status, ms, data, _ = request(
                            port, path, cookie, method, body)
                        if status >= 400:
                            errors[label] += 1
                        elif label.startswith("POST") and \
                                b"LOAD" not in data:
                            errors[label] += 1
                        sizes[label] = max(sizes[label], len(data))
                        results[label].append(ms)
                    except OSError:
                        errors[label] += 1

        # Peak-RSS sampler for the hammer phase.
        rss_peak = [rss_warm or 0.0]
        stop_sampling = threading.Event()

        def sampler():
            while not stop_sampling.wait(0.05):
                value = rss_mb(proc.pid)
                if value and value > rss_peak[0]:
                    rss_peak[0] = value

        sampler_thread = threading.Thread(target=sampler, daemon=True)
        sampler_thread.start()
        start = time.perf_counter()
        try:
            with concurrent.futures.ThreadPoolExecutor(
                    max_workers=args.concurrency) as pool:
                list(pool.map(worker, range(args.concurrency)))
        finally:
            wall = time.perf_counter() - start
            stop_sampling.set()
            sampler_thread.join(timeout=2)
        rss_after = rss_mb(proc.pid)
        if rss_after and rss_after > rss_peak[0]:
            rss_peak[0] = rss_after
        # Allocator arenas purge on a delay; settled RSS distinguishes
        # retained working set from transient hammer allocations.
        time.sleep(3)
        rss_settled = rss_mb(proc.pid)

        failures = []
        report = {}
        print(f"\n{'endpoint':42} {'p50':>8} {'p95':>8} {'max':>8} "
              f"{'budget':>8}  errors")
        for label, _, _, _, raw_budget in tasks:
            vals = results[label]
            budget = raw_budget * args.scale
            med = sorted(vals)[len(vals) // 2] if vals else float("inf")
            hi = p95(vals) if vals else float("inf")
            mx = max(vals) if vals else float("inf")
            report[label] = {"p50_ms": med, "p95_ms": hi, "max_ms": mx,
                             "budget_ms": budget, "errors": errors[label],
                             "samples": len(vals),
                             "max_response_bytes": sizes[label]}
            flag = ""
            if hi > budget or errors[label]:
                flag = "  FAIL"
                failures.append(label)
            print(f"{label:42} {med:8.0f} {hi:8.0f} {mx:8.0f} "
                  f"{budget:8.0f}  {errors[label]}{flag}")
        total = sum(len(v) for v in results.values())
        print(f"\n{total} requests in {wall:.1f}s "
              f"({total / wall:.0f} req/s), concurrency {args.concurrency}")

        # Chat must provably reach the mock: warm-up + every sample.
        chat_samples = sum(len(results[label]) for label in CHAT_TASKS)
        expected_hits = chat_samples + len(CHAT_TASKS)
        print(f"mock upstream hits: {mock.hits} "
              f"(expected >= {expected_hits})")
        if mock.hits < expected_hits:
            failures.append("mock-upstream-hits")

        rss_report = {"warm_mb": rss_warm, "peak_mb": rss_peak[0] or None,
                      "after_mb": rss_after, "settled_mb": rss_settled,
                      "budget_mb": args.rss_budget_mb}
        report["_rss"] = rss_report
        report["_mock_hits"] = mock.hits
        if rss_peak[0]:
            flag = ""
            if rss_peak[0] > args.rss_budget_mb:
                flag = "  FAIL"
                failures.append("rss")
            fmt = lambda v: f"{v:.0f}" if v else "?"
            print(f"RSS warm {fmt(rss_warm)} MB, "
                  f"peak {rss_peak[0]:.0f} MB, after {fmt(rss_after)} MB, "
                  f"settled {fmt(rss_settled)} MB "
                  f"(budget {args.rss_budget_mb:.0f} MB){flag}")
        else:
            # /proc unavailable (non-Linux): say so, never fake a pass
            # number. CI is Linux, where this always measures.
            print("RSS: unavailable on this platform (no /proc)")

        # Import scenario last: it mutates history (283k more rows),
        # which must not pollute the endpoint budgets above.
        try:
            preview_s, apply_s, imported = import_scenario(
                port, cookie, args.import_rows)
            total_s = preview_s + apply_s
            budget_s = args.import_budget_s * args.scale
            flag = ""
            if total_s > budget_s or imported != args.import_rows:
                flag = "  FAIL"
                failures.append("sqlite-import")
            print(f"sqlite import {args.import_rows} usage rows: "
                  f"preview {preview_s:.1f}s + apply {apply_s:.1f}s "
                  f"= {total_s:.1f}s (budget {budget_s:.0f}s), "
                  f"imported {imported}{flag}")
            report["_import"] = {"rows": args.import_rows,
                                 "preview_s": preview_s,
                                 "apply_s": apply_s,
                                 "budget_s": budget_s,
                                 "imported": imported}
        except Exception as e:
            print(f"sqlite import scenario failed: {e}", file=sys.stderr)
            failures.append("sqlite-import")

        if args.json:
            with open(args.json, "w") as f:
                json.dump(report, f, indent=2)
        if failures:
            print("PERF GATE FAILED: " + ", ".join(failures))
            return 1
        print("PERF GATE PASSED")
        return 0
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
        mock.shutdown()
        log_file.close()
        shutil.rmtree(data_dir, ignore_errors=True)

if __name__ == "__main__":
    sys.exit(main())
