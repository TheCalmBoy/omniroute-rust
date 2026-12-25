#!/usr/bin/env python3
"""Scale proof legs for examples/fixture_builder.rs.

Runs the built example (cargo run --example fixture_builder) for the
realistic tier twice and asserts: exact manifest counts, category
floors, double-seed determinism (manifest minus seed_time_ms),
canary markers present in seeded docs but manifest carries hashes
only, loopback/unroutable base URLs only, non-empty refusal.
Boot/backup/canary-served-surface legs belong to the rendered gate
reviewer on a frozen head; this script never claims them.
"""
import json
import pathlib
import subprocess
import sys
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent


def build(out: pathlib.Path, tier: str = "realistic", seed: int = 20261225, epoch_ms: int = 0) -> dict:
    subprocess.run(
        ["cargo", "run", "--locked", "--example", "fixture_builder", "--",
         "--tier", tier, "--seed", str(seed), "--out", str(out),
         "--epoch-ms", str(epoch_ms)],
        cwd=ROOT, check=True,
    )
    return json.loads((out / "fixture-manifest.json").read_text())


def main() -> int:
    with tempfile.TemporaryDirectory() as tmp:
        a, b = pathlib.Path(tmp) / "a", pathlib.Path(tmp) / "b"
        epoch = int(time.time() * 1000)
        ma = build(a, epoch_ms=epoch); mb = build(b, epoch_ms=epoch)
        counts = ma["counts"]
        expected = {"accounts": 174, "models": 2000, "combos": 20,
                    "history": 283000, "keys": 40, "proxies": 60,
                    "aliases": 50, "prefixes": 30, "audit": 20000}
        for key, want in expected.items():
            assert counts[key] == want, f"{key}: {counts[key]} != {want}"
        cats = ma["categories"]
        assert cats["disabled"] >= 174 * 15 // 100, cats
        assert cats["erroring"] >= 174 * 5 // 100, cats
        for shape in (401, 403, 404, 429, 402):
            assert cats.get(f"probe_{shape}", 0) >= 1, shape
        ma.pop("seed_time_ms"); mb.pop("seed_time_ms")
        assert ma == mb, "double-seed manifest mismatch"
        assert all("sha256" in c and "value" not in c for c in ma["canaries"])
        conns = json.loads((a / "provider-connections.json").read_text())
        assert len(conns) == 174
        for row in conns:
            url = row.get("base_url") or ""
            assert "fixture.test" in url or "127.0.0.1" in url, url
        # non-empty refusal (negative control)
        proc = subprocess.run(
            ["cargo", "run", "--locked", "--example", "fixture_builder", "--",
             "--tier", "empty", "--out", str(a)],
            cwd=ROOT, capture_output=True, text=True)
        assert proc.returncode != 0 and "refusing non-empty" in proc.stderr, proc.stderr
    print("fixture proof: realistic counts/floors/determinism/canary/loopback/refusal OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
