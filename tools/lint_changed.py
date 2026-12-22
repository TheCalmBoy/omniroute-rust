#!/usr/bin/env python3
"""Diff-scoped fmt/clippy gate.

The tree is not rustfmt-clean (136 of 152 .rs files fail
`rustfmt --check` at the time of writing) and clippy prints
pre-existing warnings, so whole-tree `-D warnings` / `fmt --check`
gates would be red on day one and stay red until a mass reformat
nobody wants. This gate instead ratchets:

* fmt: a changed .rs file fails only if it was rustfmt-clean at
  the diff base and is dirty at head, or is a new file and dirty.
  Already-dirty files may stay dirty (fix-when-touching), they
  just cannot be joined by newly-dirtied ones.
* clippy: warnings fail only when their primary span lands on a
  line the diff added/changed. Compile errors fail anywhere
  (the tree must build; the test job gates that too).
* The dirty-file count is reported, not gated, so the ratchet
  progress is visible without a baseline file to keep in sync.

Usage (CI): lint_changed.py --base <sha> [--head <sha>]
            [--clippy-json <path>] [--skip-fmt] [--skip-clippy]
Local:      lint_changed.py --self-test
"""

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile

HUNK_RE = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@")


def parse_diff_ranges(diff_text):
    """Map path -> set of added/changed line numbers (new side)."""
    ranges = {}
    current = None
    for line in diff_text.splitlines():
        if line.startswith("+++ "):
            path = line[4:].strip()
            if path == "/dev/null":
                current = None
            else:
                current = path[2:] if path.startswith("b/") else path
                ranges.setdefault(current, set())
        elif current is not None:
            m = HUNK_RE.match(line)
            if m:
                start = int(m.group(1))
                count = int(m.group(2)) if m.group(2) is not None else 1
                ranges[current].update(range(start, start + count))
    return ranges


def fmt_fails(exists_at_base, dirty_at_base, dirty_at_head):
    """Ratchet decision for one changed .rs file."""
    if not dirty_at_head:
        return False
    if not exists_at_base:
        return True  # new files start clean
    return not dirty_at_base  # clean -> dirty is a regression


def clippy_failures(json_lines, changed_ranges):
    """Return (errors_anywhere, warnings_on_changed_lines) as strings."""
    errors, warnings = [], []
    for raw in json_lines:
        raw = raw.strip()
        if not raw.startswith("{"):
            continue
        try:
            entry = json.loads(raw)
        except json.JSONDecodeError:
            continue
        if entry.get("reason") != "compiler-message":
            continue
        msg = entry.get("message") or {}
        level = msg.get("level", "")
        text = msg.get("message", "")
        code = (msg.get("code") or {}).get("code")
        label = f"{code}: {text}" if code else text
        spans = [s for s in msg.get("spans", []) if s.get("is_primary")]
        if level.startswith("error"):
            where = ""
            if spans:
                where = f" ({spans[0]['file_name']}:{spans[0]['line_start']})"
            errors.append(label + where)
        elif level == "warning":
            for span in spans:
                path = span["file_name"]
                if path.startswith("./"):
                    path = path[2:]
                if span["line_start"] in changed_ranges.get(path, set()):
                    warnings.append(f"{path}:{span['line_start']}: {label}")
                    break
    # Clippy re-emits the same diagnostic per target; dedupe, keep order.
    return list(dict.fromkeys(errors)), list(dict.fromkeys(warnings))


def run(cmd, **kw):
    return subprocess.run(cmd, capture_output=True, text=True, **kw)


def rustfmt_dirty(path):
    rustfmt = os.environ.get("RUSTFMT", "rustfmt")
    r = run([rustfmt, "--edition", "2021", "--check",
             "--config", "skip_children=true", path])
    return r.returncode != 0


def fmt_gate(base, head, changed_files):
    failures, notices = [], []
    for path in changed_files:
        if not path.endswith(".rs") or not os.path.exists(path):
            continue
        dirty_head = rustfmt_dirty(path)
        base_blob = run(["git", "show", f"{base}:{path}"])
        exists_base = base_blob.returncode == 0
        dirty_base = False
        if exists_base:
            with tempfile.NamedTemporaryFile(
                    "w", suffix=".rs", delete=False) as tmp:
                tmp.write(base_blob.stdout)
                tmp_path = tmp.name
            try:
                dirty_base = rustfmt_dirty(tmp_path)
            finally:
                os.unlink(tmp_path)
        if fmt_fails(exists_base, dirty_base, dirty_head):
            kind = "new file is not rustfmt-clean" if not exists_base \
                else "was rustfmt-clean at base, is dirty now"
            failures.append(f"{path}: {kind} (run rustfmt on this file)")
        elif dirty_head:
            notices.append(f"{path}: still rustfmt-dirty (pre-existing)")
    return failures, notices


def self_test():
    diff = (
        "diff --git a/src/a.rs b/src/a.rs\n"
        "--- a/src/a.rs\n+++ b/src/a.rs\n"
        "@@ -10,2 +10,3 @@ fn x()\n ctx\n+new\n+new2\n"
        "@@ -30 +31 @@\n-old\n+changed\n"
        "diff --git a/src/b.rs b/src/b.rs\n"
        "--- /dev/null\n+++ b/src/b.rs\n"
        "@@ -0,0 +1,2 @@\n+one\n+two\n"
        "diff --git a/src/c.rs b/src/c.rs\n"
        "--- a/src/c.rs\n+++ /dev/null\n"
        "@@ -1,2 +0,0 @@\n-gone\n-gone2\n"
    )
    ranges = parse_diff_ranges(diff)
    assert ranges["src/a.rs"] == {10, 11, 12, 31}, ranges
    assert ranges["src/b.rs"] == {1, 2}, ranges
    assert "src/c.rs" not in ranges, ranges

    assert fmt_fails(False, False, True) is True    # new + dirty
    assert fmt_fails(False, False, False) is False  # new + clean
    assert fmt_fails(True, False, True) is True     # clean -> dirty
    assert fmt_fails(True, True, True) is False     # dirty -> dirty
    assert fmt_fails(True, True, False) is False    # dirty -> clean
    assert fmt_fails(True, False, False) is False   # clean -> clean

    def diag(level, path, line, code="clippy::x", text="msg"):
        return json.dumps({
            "reason": "compiler-message",
            "message": {"level": level, "message": text,
                        "code": {"code": code} if code else None,
                        "spans": [{"is_primary": True, "file_name": path,
                                   "line_start": line}]}})

    lines = [
        "not json at all",
        json.dumps({"reason": "build-script-executed"}),
        diag("warning", "src/a.rs", 11),          # changed line: fail
        diag("warning", "src/a.rs", 11),          # duplicate: deduped
        diag("warning", "src/a.rs", 99),          # untouched line: ok
        diag("warning", "src/other.rs", 11),      # untouched file: ok
        diag("error", "src/other.rs", 1, code=None, text="boom"),
    ]
    errors, warnings = clippy_failures(lines, ranges)
    assert len(errors) == 1 and "boom" in errors[0], errors
    assert warnings == ["src/a.rs:11: clippy::x: msg"], warnings
    print("lint_changed self-test: ok")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base")
    ap.add_argument("--head", default="HEAD")
    ap.add_argument("--clippy-json")
    ap.add_argument("--skip-fmt", action="store_true")
    ap.add_argument("--skip-clippy", action="store_true")
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args()

    if args.self_test:
        self_test()
        return 0
    if not args.base:
        ap.error("--base is required (or --self-test)")

    diff = run(["git", "diff", "-U0", "--no-color",
                f"{args.base}...{args.head}"])
    if diff.returncode != 0:
        print(f"git diff failed: {diff.stderr}", file=sys.stderr)
        return 2
    ranges = parse_diff_ranges(diff.stdout)
    changed = sorted(ranges)
    failures = []

    if not args.skip_fmt:
        fmt_failures, notices = fmt_gate(args.base, args.head, changed)
        for notice in notices:
            print(f"notice: {notice}")
        failures += [f"fmt: {f}" for f in fmt_failures]

    if not args.skip_clippy:
        if not args.clippy_json or not os.path.exists(args.clippy_json):
            print("clippy json missing; run cargo clippy "
                  "--message-format=json first", file=sys.stderr)
            return 2
        with open(args.clippy_json) as fh:
            errors, warnings = clippy_failures(fh, ranges)
        failures += [f"clippy error: {e}" for e in errors]
        failures += [f"clippy warning on changed line: {w}" for w in warnings]

    if failures:
        print(f"\nlint gate FAILED ({len(failures)}):")
        for failure in failures:
            print(f"  {failure}")
        return 1
    print(f"lint gate ok: {len(changed)} changed file(s), "
          "no new fmt dirt, no clippy warnings on changed lines")
    return 0


if __name__ == "__main__":
    sys.exit(main())
