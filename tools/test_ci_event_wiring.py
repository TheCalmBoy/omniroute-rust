#!/usr/bin/env python3
"""Regression test: ci.yml job wiring per event type.

Bug (2026-12-26, runs 51977589490 / 51976131754): the `changes`
classifier job ran only on pull_request, so on push to catchup/main
it was skipped. Jobs whose `if:` has no status-check function get an
implicit `success() &&`, which is false when a needed job (directly,
or transitively through a job that ran via `!cancelled()`) was
skipped. Result on every main push: test shards and the perf gate
skipped, then the "Test suite" aggregator honestly failed with
build=success shards=skipped. PR-head CI was green, so it merged.

This simulates GitHub's job scheduling for each event type against
the real ci.yml and asserts which jobs run. No YAML dependency:
job-level `if:`/`needs:` lines are parsed directly (the workflow
keeps them on single lines at job indent).
"""

import re
import sys
from pathlib import Path

CI = Path(__file__).resolve().parent.parent / ".github/workflows/ci.yml"

STATUS_FUNCS = ("always()", "cancelled()", "success()", "failure()")


def parse_jobs(text):
    jobs = {}
    current = None
    in_jobs = False
    for line in text.splitlines():
        if re.match(r"^jobs:\s*$", line):
            in_jobs = True
            continue
        if not in_jobs:
            continue
        m = re.match(r"^  ([a-z_][a-z0-9_-]*):\s*$", line)
        if m:
            current = m.group(1)
            jobs[current] = {"if": None, "needs": []}
            continue
        if current is None:
            continue
        m = re.match(r"^    if:\s*(.+?)\s*$", line)
        if m and jobs[current]["if"] is None:
            jobs[current]["if"] = m.group(1)
            continue
        m = re.match(r"^    needs:\s*(.+?)\s*$", line)
        if m:
            raw = m.group(1).strip("[]")
            jobs[current]["needs"] = [n.strip() for n in raw.split(",") if n.strip()]
    return jobs


def eval_if(expr, event, ref, results, docs_only):
    """Evaluate a job-level if: with GitHub semantics (subset used here)."""
    if expr is None:
        expr = "success()"
    e = expr
    if e.startswith("${{") and e.endswith("}}"):
        e = e[3:-2].strip()
    has_status = any(f in e for f in STATUS_FUNCS)
    # success(): all direct needs succeeded and no transitive need was
    # skipped (observed 2026-12-26: shards skipped on push although
    # their only direct need, test_build, succeeded via !cancelled()
    # while its own need, changes, was skipped).
    transitive = results.get("__transitive_skipped__", set())
    success = all(results.get(n) == "success" for n in results.get("__needs__", [])) \
        and not transitive
    e = e.replace("!cancelled()", "True")
    e = e.replace("cancelled()", "False")
    e = e.replace("always()", "True")
    e = e.replace("success()", repr(success))
    e = e.replace("failure()", "False")
    e = re.sub(r"startsWith\(github\.ref,\s*'([^']+)'\)",
               lambda m: repr(ref.startswith(m.group(1))), e)
    e = e.replace("github.event_name", repr(event))
    e = re.sub(r"needs\.([a-z_]+)\.outputs\.docs_only", repr(docs_only), e)
    e = re.sub(r"needs\.([a-z_]+)\.result",
               lambda m: repr(results.get(m.group(1), "")), e)
    e = e.replace("&&", " and ").replace("||", " or ")
    e = re.sub(r"!(?!=)", " not ", e)
    if not has_status:
        return success and bool(eval(e, {"__builtins__": {}}, {}))  # noqa: S307
    return bool(eval(e, {"__builtins__": {}}, {}))  # noqa: S307


def simulate(jobs, event, ref, docs_only_value):
    """Return {job: 'success'|'skipped'} assuming every job that runs passes."""
    results = {}
    # docs_only output: only meaningful if changes runs; '' if skipped.
    pending = dict(jobs)
    while pending:
        progressed = False
        for name, spec in list(pending.items()):
            if not all(n in results for n in spec["needs"]):
                continue
            # transitive skipped ancestors
            seen, stack = set(), list(spec["needs"])
            while stack:
                n = stack.pop()
                if n in seen:
                    continue
                seen.add(n)
                stack.extend(jobs[n]["needs"])
            ctx = dict(results)
            ctx["__needs__"] = spec["needs"]
            ctx["__transitive_skipped__"] = {
                n for n in seen if results.get(n) == "skipped"
            }
            docs_only = docs_only_value if results.get("changes") == "success" else ""
            if name == "changes":
                docs_only = ""
            run = eval_if(spec["if"], event, ref, ctx, docs_only)
            results[name] = "success" if run else "skipped"
            del pending[name]
            progressed = True
        if not progressed:
            raise AssertionError(f"unresolvable needs: {list(pending)}")
    return results


def main():
    jobs = parse_jobs(CI.read_text())
    assert "changes" in jobs and "test_shard" in jobs, jobs.keys()
    failures = []

    def check(label, event, ref, docs_only, expect_run, expect_skip):
        r = simulate(jobs, event, ref, docs_only)
        for j in expect_run:
            if r[j] != "success":
                failures.append(f"{label}: {j} should run, got {r[j]}")
        for j in expect_skip:
            if r[j] != "skipped":
                failures.append(f"{label}: {j} should skip, got {r[j]}")
        print(f"{label}: " + ", ".join(f"{j}={r[j]}" for j in sorted(r)))

    heavy = ["test_build", "test_shard", "test", "lint", "cross_check",
             "release_build", "perf_gate", "supply_chain"]
    # The bug: main push must run shards + perf + gate.
    check("push catchup/main", "push", "refs/heads/catchup/main", "false",
          heavy + ["changes", "cargo_audit"],
          ["arch_bin", "arch_gui", "pair_install_proof", "publish-arch-release"])
    check("PR code", "pull_request", "refs/pull/1/merge", "false",
          heavy + ["changes", "cargo_audit"], ["arch_bin", "arch_gui"])
    check("PR docs-only", "pull_request", "refs/pull/1/merge", "true",
          ["changes", "test", "cargo_audit"],
          ["test_build", "test_shard", "lint", "cross_check",
           "release_build", "perf_gate", "supply_chain"])
    # Dispatch/tag publish path needs test+perf success, so they must run.
    check("workflow_dispatch", "workflow_dispatch", "refs/heads/catchup/main",
          "false", heavy + ["arch_bin", "arch_gui", "pair_install_proof"],
          ["publish-arch-release"])
    check("push tag v1", "push", "refs/tags/v1.2.3", "false",
          heavy + ["arch_bin", "arch_gui", "pair_install_proof",
                   "publish-arch-release"], [])
    check("schedule", "schedule", "refs/heads/catchup/main", "false",
          ["cargo_audit"],
          ["test_build", "test_shard", "test", "lint", "perf_gate"])

    if failures:
        print("\nFAIL:")
        for f in failures:
            print(" -", f)
        return 1
    print("\nPASS: ci.yml event wiring")
    return 0


if __name__ == "__main__":
    sys.exit(main())
