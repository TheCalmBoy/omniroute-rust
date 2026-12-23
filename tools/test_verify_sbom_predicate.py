#!/usr/bin/env python3
"""Fixture tests for tools/verify_sbom_predicate.py.

Run: python3 tools/test_verify_sbom_predicate.py
"""

import hashlib
import importlib.util
import json
import pathlib
import subprocess
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location(
    "verify_sbom_predicate", HERE / "verify_sbom_predicate.py"
)
predicate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(predicate)

SBOM = {"bomFormat": "CycloneDX", "components": [{"name": "leaf"}]}
PKG_SHA = hashlib.sha256(b"package-bytes").hexdigest()


def gh_output(predicate_doc, subject_sha=PKG_SHA, predicate_type=None):
    # Shape of `gh attestation verify --format json`.
    return [
        {
            "attestation": {"bundle": {}},
            "verificationResult": {
                "statement": {
                    "subject": [
                        {"name": "pkg", "digest": {"sha256": subject_sha}}
                    ],
                    "predicateType": predicate_type
                    or predicate.PREDICATE_TYPE,
                    "predicate": predicate_doc,
                }
            },
        }
    ]


class VerifySbomPredicateTest(unittest.TestCase):
    def test_exact_predicate_passes(self):
        self.assertEqual(
            predicate.validate(gh_output(SBOM), PKG_SHA, SBOM), []
        )

    def test_different_predicate_fails(self):
        other = {"bomFormat": "CycloneDX", "components": []}
        errors = predicate.validate(gh_output(other), PKG_SHA, SBOM)
        self.assertTrue(any("canonical sha256" in e for e in errors), errors)

    def test_wrong_subject_fails(self):
        errors = predicate.validate(
            gh_output(SBOM, subject_sha="0" * 64), PKG_SHA, SBOM
        )
        self.assertTrue(any("subject digest" in e for e in errors), errors)

    def test_provenance_only_fails(self):
        errors = predicate.validate(
            gh_output(
                {"buildDefinition": {}},
                predicate_type="https://slsa.dev/provenance/v1",
            ),
            PKG_SHA,
            SBOM,
        )
        self.assertTrue(errors)

    def test_cli(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = pathlib.Path(tmp)
            (base / "pkg").write_bytes(b"package-bytes")
            (base / "sbom.json").write_text(json.dumps(SBOM))
            (base / "gh.json").write_text(json.dumps(gh_output(SBOM)))
            ok = subprocess.run(
                [
                    sys.executable,
                    str(HERE / "verify_sbom_predicate.py"),
                    str(base / "gh.json"),
                    str(base / "pkg"),
                    str(base / "sbom.json"),
                ],
                capture_output=True,
                text=True,
            )
            self.assertEqual(ok.returncode, 0, ok.stderr)
            (base / "sbom.json").write_text(json.dumps({"other": 1}))
            bad = subprocess.run(
                [
                    sys.executable,
                    str(HERE / "verify_sbom_predicate.py"),
                    str(base / "gh.json"),
                    str(base / "pkg"),
                    str(base / "sbom.json"),
                ],
                capture_output=True,
                text=True,
            )
            self.assertEqual(bad.returncode, 1)


if __name__ == "__main__":
    unittest.main()
