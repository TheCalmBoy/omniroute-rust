#!/usr/bin/env python3
"""Fixture tests for tools/generate_sbom.py (stdlib unittest only).

Run: python3 tools/test_generate_sbom.py
"""

import importlib.util
import json
import pathlib
import subprocess
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location(
    "generate_sbom", HERE / "generate_sbom.py"
)
sbom = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sbom)

CHECKSUM_A = "a" * 64
CHECKSUM_B = "b" * 64
CHECKSUM_C = "c" * 64

FIXTURE = f"""
version = 4

[[package]]
name = "dup"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{CHECKSUM_B}"

[[package]]
name = "app"
version = "0.1.0"
dependencies = [
 "dup 1.0.0",
 "dup 2.0.0",
 "leaf",
]

[[package]]
name = "leaf"
version = "3.2.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{CHECKSUM_A}"
dependencies = [
 "dup 2.0.0 (registry+https://github.com/rust-lang/crates.io-index)",
]

[[package]]
name = "dup"
version = "2.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{CHECKSUM_C}"
"""


class GenerateSbomTest(unittest.TestCase):
    def build(self, text=FIXTURE, name="app", version="0.1.0"):
        return sbom.build_sbom(sbom.parse_lock(text), name, version)

    def test_components_sorted_with_checksums_and_purls(self):
        doc = self.build()
        self.assertEqual(doc["bomFormat"], "CycloneDX")
        self.assertEqual(doc["specVersion"], "1.5")
        self.assertEqual(doc["metadata"]["component"]["name"], "app")
        names = [(c["name"], c["version"]) for c in doc["components"]]
        self.assertEqual(
            names, [("dup", "1.0.0"), ("dup", "2.0.0"), ("leaf", "3.2.1")]
        )
        leaf = doc["components"][2]
        self.assertEqual(leaf["purl"], "pkg:cargo/leaf@3.2.1")
        self.assertEqual(
            leaf["hashes"], [{"alg": "SHA-256", "content": CHECKSUM_A}]
        )
        # No license data in a lockfile: none may be invented.
        for component in doc["components"]:
            self.assertNotIn("licenses", component)

    def test_dependency_graph_resolves_versioned_and_bare_names(self):
        doc = self.build()
        graph = {d["ref"]: d["dependsOn"] for d in doc["dependencies"]}
        self.assertEqual(
            graph["pkg:cargo/app@0.1.0"],
            [
                "pkg:cargo/dup@1.0.0",
                "pkg:cargo/dup@2.0.0",
                "pkg:cargo/leaf@3.2.1",
            ],
        )
        self.assertEqual(
            graph["pkg:cargo/leaf@3.2.1"], ["pkg:cargo/dup@2.0.0"]
        )
        self.assertEqual(graph["pkg:cargo/dup@1.0.0"], [])

    def test_deterministic_byte_identical_output(self):
        first = sbom.render(self.build())
        second = sbom.render(self.build())
        self.assertEqual(first, second)
        json.loads(first)

    def test_missing_root_fails_closed(self):
        with self.assertRaises(sbom.SbomError):
            self.build(name="nope")

    def test_bad_checksum_fails_closed(self):
        bad = FIXTURE.replace(CHECKSUM_A, "not-a-checksum")
        with self.assertRaises(sbom.SbomError):
            self.build(bad)

    def test_unresolved_dependency_fails_closed(self):
        bad = FIXTURE.replace('"leaf",', '"ghost",')
        with self.assertRaises(sbom.SbomError):
            self.build(bad)

    def test_empty_lock_fails_closed(self):
        with self.assertRaises(sbom.SbomError):
            sbom.parse_lock("version = 4\n")

    def test_cli_writes_file_and_rejects_bad_lock(self):
        with tempfile.TemporaryDirectory() as tmp:
            lock = pathlib.Path(tmp) / "Cargo.lock"
            lock.write_text(FIXTURE)
            out = pathlib.Path(tmp) / "sbom.cdx.json"
            ok = subprocess.run(
                [
                    sys.executable,
                    str(HERE / "generate_sbom.py"),
                    "--lock",
                    str(lock),
                    "--name",
                    "app",
                    "--version",
                    "0.1.0",
                    "--output",
                    str(out),
                ],
                capture_output=True,
                text=True,
            )
            self.assertEqual(ok.returncode, 0, ok.stderr)
            self.assertEqual(json.loads(out.read_text())["bomFormat"], "CycloneDX")
            lock.write_text("version = 4\n")
            bad = subprocess.run(
                [
                    sys.executable,
                    str(HERE / "generate_sbom.py"),
                    "--lock",
                    str(lock),
                    "--name",
                    "app",
                    "--version",
                    "0.1.0",
                ],
                capture_output=True,
                text=True,
            )
            self.assertEqual(bad.returncode, 2)


if __name__ == "__main__":
    unittest.main()
