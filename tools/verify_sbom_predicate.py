#!/usr/bin/env python3
"""Prove an SBOM attestation's predicate IS the release SBOM.

`gh attestation verify --predicate-type https://cyclonedx.org/bom`
alone proves only that *some* CycloneDX predicate was attested for
the package by the signer. This tool takes that command's
--format json output (the verified statements) plus the package
and the release SBOM file, and requires:

- at least one verified statement with the CycloneDX predicate
  type whose subject digest is the package's SHA-256, and
- every such statement's predicate hashes (canonical JSON) to
  exactly the release SBOM's canonical hash.

Usage: verify_sbom_predicate.py <gh-verify.json> <package>
       <sbom.cdx.json>
"""

import argparse
import hashlib
import importlib.util
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location(
    "generate_sbom", HERE / "generate_sbom.py"
)
generate_sbom = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(generate_sbom)

PREDICATE_TYPE = "https://cyclonedx.org/bom"


def _statements(node, found):
    """Collect in-toto statements wherever gh nests them
    (verificationResult.statement in --format json output)."""
    if isinstance(node, dict):
        if "predicateType" in node and "predicate" in node:
            found.append(node)
        for value in node.values():
            _statements(value, found)
    elif isinstance(node, list):
        for value in node:
            _statements(value, found)
    return found


def canonical_hash(doc):
    return hashlib.sha256(
        generate_sbom.canonical_json(doc).encode("utf-8")
    ).hexdigest()


def validate(verify_doc, package_sha256, sbom_doc):
    errors = []
    statements = [
        statement
        for statement in _statements(verify_doc, [])
        if statement.get("predicateType") == PREDICATE_TYPE
    ]
    if not statements:
        return [f"no verified {PREDICATE_TYPE} statement in gh output"]
    matching = []
    for statement in statements:
        subjects = statement.get("subject", [])
        digests = [
            subject.get("digest", {}).get("sha256")
            for subject in subjects
            if isinstance(subject, dict)
        ]
        if package_sha256 in digests:
            matching.append(statement)
    if not matching:
        errors.append(
            "no CycloneDX statement subject digest matches the "
            f"package sha256 {package_sha256}"
        )
        return errors
    expected = canonical_hash(sbom_doc)
    for statement in matching:
        actual = canonical_hash(statement["predicate"])
        if actual != expected:
            errors.append(
                "attested SBOM predicate canonical sha256 "
                f"{actual} != release SBOM {expected}"
            )
    return errors


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gh_verify_json")
    parser.add_argument("package")
    parser.add_argument("sbom")
    args = parser.parse_args(argv)
    try:
        verify_doc = json.loads(
            Path(args.gh_verify_json).read_text(encoding="utf-8")
        )
        sbom_doc = json.loads(Path(args.sbom).read_text(encoding="utf-8"))
        package_sha256 = hashlib.sha256(
            Path(args.package).read_bytes()
        ).hexdigest()
    except (OSError, json.JSONDecodeError) as exc:
        print(f"verify_sbom_predicate: {exc}", file=sys.stderr)
        return 2
    errors = validate(verify_doc, package_sha256, sbom_doc)
    if errors:
        for error in errors:
            print(f"verify_sbom_predicate: {error}", file=sys.stderr)
        return 1
    print(
        f"SBOM predicate OK: {args.package} attests exactly "
        f"{args.sbom} (canonical sha256 {canonical_hash(sbom_doc)})"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
