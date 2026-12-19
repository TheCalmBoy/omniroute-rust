#!/usr/bin/env python3
"""Heavy-load performance gate for omniroute-rust.

Seeds a throwaway data dir at (above) Pedro scale -- 250 provider
accounts, 10k synced models, 400k history rows -- boots the real
binary, then hammers every dashboard endpoint concurrently and fails
if any p95 exceeds its budget. Pedro's mandate 2026-12-19: test every
feature under heavy load before release; no lags again.

Usage:
  cargo build --release
  python3 tools/load_perf.py [--binary target/release/omniroute]
                             [--accounts 250] [--history 400000]
                             [--concurrency 16] [--rounds 3]
                             [--scale 1.0] [--json out.json]

Exit 0 = all budgets met. Budgets are p95 milliseconds per endpoint
under concurrent load on CI-class hardware; they are deliberately
far below the multi-second lags Pedro saw, with headroom for slow
shared runners. Tighten as fixes land; never loosen to pass.
"""
import argparse
import concurrent.futures
import http.client
import json
import os
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time

# endpoint -> p95 budget ms (concurrent, Pedro-scale seed)
BUDGETS = {
    "/healthz": 200,
    "/dashboard": 500,
    "/v1/stats": 500,                      # home
    "/v1/models": 1000,
    "/v1/providers": 500,
    "/v1/provider-connections": 1000,      # providers page
    "/v1/provider-catalog": 1000,
    "/v1/account-quotas": 1000,            # quota page
    "/v1/quotas": 1000,
    "/v1/usage/analytics?range=30d": 1000,  # usage page
    "/v1/stats/providers": 1000,
    "/v1/logs?limit=100": 1000,            # logs page
    "/v1/combos": 500,
    "/v1/settings": 500,
}


def seed(data_dir, accounts, models_per, history_rows):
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
    with open(os.path.join(data_dir, "provider-connections.json"), "w") as f:
        json.dump(conns, f)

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
    db.executescript(
        """
        CREATE UNIQUE INDEX history_boot_seq ON history (boot, seq);
        CREATE INDEX history_ts ON history (ts_ms);
        CREATE INDEX history_provider_ts ON history (provider, ts_ms);
        CREATE INDEX history_combo_ts ON history (combo, ts_ms);
        CREATE INDEX audit_ts ON audit (ts_ms);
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


def request(port, path, cookie=None, method="GET", body=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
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
    return resp.status, elapsed, len(data), set_cookie


def p95(values):
    values = sorted(values)
    return values[min(len(values) - 1, int(len(values) * 0.95))]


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
    ap.add_argument("--json", default=None)
    args = ap.parse_args()

    if not os.path.exists(args.binary):
        print(f"binary not found: {args.binary} (cargo build --release)",
              file=sys.stderr)
        return 2

    data_dir = tempfile.mkdtemp(prefix="omniroute-load-")
    print(f"seeding {args.accounts} accounts, "
          f"{args.accounts * args.models_per_account} models, "
          f"{args.history} history rows -> {data_dir}")
    seed(data_dir, args.accounts, args.models_per_account, args.history)

    port = free_port()
    env = dict(os.environ, OMNIROUTE_DATA_DIR=data_dir)
    proc = subprocess.Popen(
        [args.binary, "serve", "--port", str(port), "--no-open"],
        env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    try:
        deadline = time.time() + 60
        while True:
            if proc.poll() is not None:
                print(proc.stdout.read().decode(errors="replace")[-4000:])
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

        endpoints = list(BUDGETS)
        # warm-up (JIT-free binary, but caches/pools should be hot --
        # Pedro's lags were warm-state, so gate warm-state)
        for ep in endpoints:
            request(port, ep, cookie)

        results = {ep: [] for ep in endpoints}
        errors = {ep: 0 for ep in endpoints}

        def worker(_):
            for _ in range(args.rounds):
                for ep in endpoints:
                    try:
                        status, ms, _, _ = request(port, ep, cookie)
                        if status >= 400:
                            errors[ep] += 1
                        results[ep].append(ms)
                    except OSError:
                        errors[ep] += 1

        start = time.perf_counter()
        with concurrent.futures.ThreadPoolExecutor(
                max_workers=args.concurrency) as pool:
            list(pool.map(worker, range(args.concurrency)))
        wall = time.perf_counter() - start

        failures = []
        report = {}
        print(f"\n{'endpoint':38} {'p50':>8} {'p95':>8} {'max':>8} "
              f"{'budget':>8}  errors")
        for ep in endpoints:
            vals = results[ep]
            budget = BUDGETS[ep] * args.scale
            med = sorted(vals)[len(vals) // 2] if vals else float("inf")
            hi = p95(vals) if vals else float("inf")
            mx = max(vals) if vals else float("inf")
            report[ep] = {"p50_ms": med, "p95_ms": hi, "max_ms": mx,
                          "budget_ms": budget, "errors": errors[ep],
                          "samples": len(vals)}
            flag = ""
            if hi > budget or errors[ep]:
                flag = "  FAIL"
                failures.append(ep)
            print(f"{ep:38} {med:8.0f} {hi:8.0f} {mx:8.0f} "
                  f"{budget:8.0f}  {errors[ep]}{flag}")
        total = sum(len(v) for v in results.values())
        print(f"\n{total} requests in {wall:.1f}s "
              f"({total / wall:.0f} req/s), concurrency {args.concurrency}")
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


if __name__ == "__main__":
    sys.exit(main())
